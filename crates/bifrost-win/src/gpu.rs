//! Dispositivo Direct3D 11 compartilhado entre a captura de tela e o encoder.
//!
//! A textura que o WGC entrega pertence a um dispositivo D3D11; o encoder de hardware e o
//! conversor BGRA→NV12 precisam do MESMO dispositivo para usar essa textura sem cópia para a
//! CPU. Por isso a [`Gpu`] é criada uma vez e passada para os dois.

use windows::Win32::Foundation::{HMODULE, LUID};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_FLAG, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows_core::Interface;

use crate::com::{de_utf16, erro, garantir_mta, Contexto, Resultado};

/// Placa de vídeo e dispositivo D3D11 usados pela captura e pela codificação.
///
/// É barato clonar (só aumenta a contagem de referência dos objetos COM).
#[derive(Clone)]
pub struct Gpu {
    pub(crate) dispositivo: ID3D11Device,
    pub(crate) contexto: ID3D11DeviceContext,
    pub(crate) luid: LUID,
    nome: String,
    suporta_video: bool,
}

impl Gpu {
    /// Cria o dispositivo D3D11 na placa padrão (a mesma que o DWM usa para a tela principal).
    ///
    /// Liga a proteção multithread do contexto imediato: os quadros chegam numa thread do
    /// pool do Windows e o encoder roda em outra, e as duas usam o mesmo contexto.
    pub fn nova() -> Resultado<Gpu> {
        garantir_mta();
        // VIDEO_SUPPORT é necessário para o ID3D11VideoDevice (conversor NV12) e para o MFT de
        // hardware aceitar o dispositivo. Alguns drivers velhos recusam: tentamos sem.
        let com_video = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
        let (dispositivo, contexto, suporta_video) = match criar(com_video) {
            Ok((d, c)) => (d, c, true),
            Err(_) => {
                let (d, c) = criar(D3D11_CREATE_DEVICE_BGRA_SUPPORT)?;
                (d, c, false)
            }
        };

        let mt: ID3D11Multithread = dispositivo
            .cast()
            .ctx("ID3D11Device -> ID3D11Multithread")?;
        // SEGURANÇA: chamada simples num objeto válido; o retorno é o estado anterior.
        let _ = unsafe { mt.SetMultithreadProtected(true) };

        let dxgi: IDXGIDevice = dispositivo.cast().ctx("ID3D11Device -> IDXGIDevice")?;
        // SEGURANÇA: GetAdapter/GetDesc só leem dados do dispositivo válido.
        let desc =
            unsafe { dxgi.GetAdapter().and_then(|a| a.GetDesc()) }.ctx("IDXGIAdapter::GetDesc")?;

        Ok(Gpu {
            dispositivo,
            contexto,
            luid: desc.AdapterLuid,
            nome: de_utf16(&desc.Description),
            suporta_video,
        })
    }

    /// Nome da placa (ex.: "NVIDIA GeForce RTX 3060").
    pub fn nome(&self) -> &str {
        &self.nome
    }

    /// O dispositivo foi criado com `D3D11_CREATE_DEVICE_VIDEO_SUPPORT` (necessário para
    /// codificar por hardware sem passar pela CPU).
    pub fn suporta_video(&self) -> bool {
        self.suporta_video
    }

    /// Dispositivo D3D11 cru, para quem quiser desenhar com ele (ex.: prévia no app).
    pub fn dispositivo(&self) -> &ID3D11Device {
        &self.dispositivo
    }
}

fn criar(flags: D3D11_CREATE_DEVICE_FLAG) -> Resultado<(ID3D11Device, ID3D11DeviceContext)> {
    let niveis: [D3D_FEATURE_LEVEL; 2] = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
    let mut dispositivo = None;
    let mut contexto = None;
    // SEGURANÇA: ponteiros de saída para Options locais; o windows-rs assume a referência
    // devolvida (sem AddRef extra).
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            flags,
            Some(&niveis),
            D3D11_SDK_VERSION,
            Some(&mut dispositivo),
            None,
            Some(&mut contexto),
        )
    }
    .ctx("D3D11CreateDevice")?;
    match (dispositivo, contexto) {
        (Some(d), Some(c)) => Ok((d, c)),
        _ => Err(erro("D3D11CreateDevice não devolveu dispositivo")),
    }
}
