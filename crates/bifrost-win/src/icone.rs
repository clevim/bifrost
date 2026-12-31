//! Ícone grande e pequeno de uma janela, tirados do executável, e a preferência de
//! animações do Windows.

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, LoadImageW, SendMessageW, SystemParametersInfoW, ICON_BIG, ICON_SMALL,
    IMAGE_ICON, LR_SHARED, SM_CXICON, SM_CXSMICON, SPI_GETCLIENTAREAANIMATION,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WM_SETICON,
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
