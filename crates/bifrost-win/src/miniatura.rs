//! Foto pequena de um monitor ou janela, por GDI, para a lista de escolha.

use windows::Win32::Foundation::{E_FAIL, HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetDIBits,
    GetMonitorInfoW, ReleaseDC, SelectObject, SetStretchBltMode, StretchBlt, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HALFTONE, HBITMAP, HDC, HMONITOR, MONITORINFO,
    SRCCOPY,
};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsHungAppWindow, IsIconic};

use crate::com::{Contexto, Resultado};
use crate::AlvoTela;

/// RGBA8, linhas contíguas.
#[derive(Clone)]
pub struct Miniatura {
    pub largura: u32,
    pub altura: u32,
    pub rgba: Vec<u8>,
}

/// DC de memória com um bitmap dentro; solta os dois no Drop.
struct Memoria {
    dc: HDC,
    bmp: HBITMAP,
}

impl Memoria {
    fn nova(tela: HDC, l: i32, a: i32) -> Self {
        // SEGURANÇA: `tela` é um DC válido; os dois objetos são nossos até o Drop.
        unsafe {
            let dc = CreateCompatibleDC(Some(tela));
            let bmp = CreateCompatibleBitmap(tela, l, a);
            SelectObject(dc, bmp.into());
            Self { dc, bmp }
        }
    }
}

impl Drop for Memoria {
    fn drop(&mut self) {
        // SEGURANÇA: criados em `nova`. O DC sai primeiro: solta o bitmap selecionado nele.
        unsafe {
            let _ = DeleteDC(self.dc);
            let _ = DeleteObject(self.bmp.into());
        }
    }
}

struct DcTela(HDC);

impl Drop for DcTela {
    fn drop(&mut self) {
        // SEGURANÇA: veio de `GetDC(None)`.
        unsafe { ReleaseDC(None, self.0) };
    }
}

/// `None` quando não há o que mostrar (minimizada, travada, sem tamanho).
pub fn miniatura(alvo: AlvoTela, largura_max: u32) -> Resultado<Option<Miniatura>> {
    // SEGURANÇA: consultas e cópias GDI sobre DCs nossos e handles que o Windows valida.
    unsafe {
        let tela = DcTela(GetDC(None));
        let mut r = RECT::default();
        let janela = match alvo {
            AlvoTela::Janela(h) => {
                let h = HWND(h as _);
                // PrintWindow espera a janela responder: numa travada, para sempre.
                if IsIconic(h).as_bool() || IsHungAppWindow(h).as_bool() {
                    return Ok(None);
                }
                GetWindowRect(h, &mut r).ctx("GetWindowRect")?;
                Some(h)
            }
            AlvoTela::Monitor(m) => {
                let mut i = MONITORINFO {
                    cbSize: size_of::<MONITORINFO>() as u32,
                    ..Default::default()
                };
                GetMonitorInfoW(HMONITOR(m as _), &mut i)
                    .ok()
                    .ctx("GetMonitorInfoW")?;
                r = i.rcMonitor;
                None
            }
            AlvoTela::MonitorPrincipal => return Ok(None),
        };
        let (l, a) = (r.right - r.left, r.bottom - r.top);
        if l <= 0 || a <= 0 {
            return Ok(None);
        }
        let nl = l.min(largura_max as i32);
        let na = (a as i64 * nl as i64 / l as i64).max(1) as i32;

        let pequena = Memoria::nova(tela.0, nl, na);
        SetStretchBltMode(pequena.dc, HALFTONE);
        // Viva até a cópia terminar.
        let cheia;
        let (origem, x, y) = match janela {
            Some(h) => {
                cheia = Memoria::nova(tela.0, l, a);
                // 2 = PW_RENDERFULLCONTENT: sem ele, programas que desenham pela GPU saem pretos.
                PrintWindow(h, cheia.dc, PRINT_WINDOW_FLAGS(2))
                    .ok()
                    .ctx("PrintWindow")?;
                (cheia.dc, 0, 0)
            }
            None => (tela.0, r.left, r.top),
        };
        StretchBlt(pequena.dc, 0, 0, nl, na, Some(origem), x, y, l, a, SRCCOPY)
            .ok()
            .ctx("StretchBlt")?;

        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: nl,
                // negativo: de cima para baixo
                biHeight: -na,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut rgba = vec![0u8; nl as usize * na as usize * 4];
        let n = GetDIBits(
            pequena.dc,
            pequena.bmp,
            0,
            na as u32,
            Some(rgba.as_mut_ptr() as _),
            &mut info,
            DIB_RGB_COLORS,
        );
        if n != na {
            return Err(windows::core::Error::from_hresult(E_FAIL)).ctx("GetDIBits");
        }
        for p in rgba.as_chunks_mut::<4>().0 {
            p.swap(0, 2);
            p[3] = 255;
        }
        Ok(Some(Miniatura {
            largura: nl as u32,
            altura: na as u32,
            rgba,
        }))
    }
}
