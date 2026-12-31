//! Ícone grande e pequeno de uma janela, tirados do executável, e a preferência de
//! animações do Windows.

use windows::core::PCWSTR;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, GetWindowLongPtrW, LoadImageW, SendMessageW, SetLayeredWindowAttributes,
    SetWindowLongPtrW, SystemParametersInfoW, GWL_EXSTYLE, ICON_BIG, ICON_SMALL, IMAGE_ICON,
    LR_SHARED, LWA_ALPHA, SM_CXICON, SM_CXSMICON, SPI_GETCLIENTAREAANIMATION,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WM_SETICON, WS_EX_LAYERED,
};

/// Número do ícone no recurso do executável (`packaging/windows/bifrost.rc`).
const RECURSO: usize = 1;

/// Põe na janela (`HWND`) o ícone do executável, nos dois tamanhos que o Windows usa: a barra
/// de título e a barra de tarefas. Sem ícone no executável, não muda nada.
pub fn icone_da_janela(hwnd: isize) {
    // SEGURANÇA: consultas simples; LR_SHARED deixa o Windows dono do ícone, e um HWND que
    // já fechou só faz o SendMessageW falhar.
    unsafe {
        let Ok(modulo) = GetModuleHandleW(None) else {
            return;
        };
        for (qual, medida) in [(ICON_BIG, SM_CXICON), (ICON_SMALL, SM_CXSMICON)] {
            let lado = GetSystemMetrics(medida);
            if let Ok(icone) = LoadImageW(
                Some(HINSTANCE(modulo.0)),
                PCWSTR(RECURSO as *const u16),
                IMAGE_ICON,
                lado,
                lado,
                LR_SHARED,
            ) {
                SendMessageW(
                    HWND(hwnd as *mut _),
                    WM_SETICON,
                    Some(WPARAM(qual as usize)),
                    Some(LPARAM(icone.0 as isize)),
                );
            }
        }
    }
}

/// Ajusta a opacidade real da janela no Windows (`WS_EX_LAYERED` + `LWA_ALPHA`),
/// funcionando mesmo com o swapchain opaco DX12/Vulkan do wgpu.
pub fn opacidade_da_janela(hwnd: isize, opacidade: f32) {
    // SEGURANÇA: altera apenas o estilo estendido e o alfa da própria janela; se o HWND
    // já fechou, as chamadas Win32 falham sem efeito colateral.
    unsafe {
        let h = HWND(hwnd as *mut _);
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
        let layered = WS_EX_LAYERED.0 as isize;
        if opacidade >= 0.99 {
            if (ex & layered) != 0 {
                let _ = SetLayeredWindowAttributes(h, COLORREF(0), 255, LWA_ALPHA);
                SetWindowLongPtrW(h, GWL_EXSTYLE, ex & !layered);
            }
        } else {
            if (ex & layered) == 0 {
                SetWindowLongPtrW(h, GWL_EXSTYLE, ex | layered);
            }
            let alfa = (opacidade.clamp(0.2, 1.0) * 255.0).round() as u8;
            let _ = SetLayeredWindowAttributes(h, COLORREF(0), alfa, LWA_ALPHA);
        }
    }
}

/// A pessoa desligou os efeitos de animação do Windows?
pub fn sem_animacoes() -> bool {
    let mut ligadas = windows::core::BOOL(1);
    // SEGURANÇA: esta consulta só escreve um BOOL no ponteiro dado.
    let r = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(std::ptr::from_mut(&mut ligadas).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    r.is_ok() && !ligadas.as_bool()
}
