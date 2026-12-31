//! # bifrost-win
//!
//! Captura de tela, áudio (do sistema, por programa e microfone) e codificação H.264 por
//! hardware no Windows 10 2004+ e Windows 11, usando só APIs do sistema pelo crate oficial
//! `windows` (windows-rs). Em outras plataformas a crate compila vazia.
//!
//! - Tela: Windows.Graphics.Capture (WGC), movida pelo evento `FrameArrived` (nunca por
//!   timer), com cursor e sem a borda amarela quando o Windows deixa. Os quadros ficam na GPU
//!   como `ID3D11Texture2D`.
//! - Áudio: WASAPI. Loopback do sistema todo, loopback por processo (só um programa e seus
//!   filhos, ou tudo menos um programa e seus filhos) e microfone. Saída sempre 48 kHz
//!   estéreo f32 em blocos de 10 ms com instante do QueryPerformanceCounter.
//! - Codificação: Media Foundation, encoder H.264 de hardware (NVENC/QSV/AMF expostos como
//!   MFT), entrada NV12 convertida na própria GPU, baixa latência, sem quadros B, CBR,
//!   quadro-chave sob pedido. Reserva: encoder de software da Microsoft.
//!
//! ## Threads e COM
//!
//! Tudo aqui roda no apartamento multithread (MTA) do COM. As funções públicas chamam
//! [`garantir_mta`] (que mantém o MTA vivo pelo processo inteiro com `CoIncrementMTAUsage`),
//! então threads que nunca chamaram `CoInitializeEx` passam a ser MTA implícito. Não chame
//! estas APIs da thread da interface gráfica se ela for STA (o winit/iced inicializam OLE em
//! STA na thread principal): use uma thread de trabalho.
//!
//! ## Relógio
//!
//! Quadros de tela ([`Quadro::tempo_100ns`]) e blocos de áudio ([`BlocoPcm::tempo_100ns`])
//! usam o mesmo relógio: QueryPerformanceCounter convertido para unidades de 100 ns.
//! [`agora_100ns`] lê esse relógio.

#[cfg(any(windows, test))]
mod annexb;
#[cfg(any(windows, test))]
mod fila;
#[cfg(any(windows, test))]
mod montador;

#[cfg(windows)]
mod audio;
#[cfg(windows)]
mod codificador;
#[cfg(windows)]
mod com;
#[cfg(windows)]
mod gpu;
#[cfg(windows)]
mod icone;
#[cfg(windows)]
mod miniatura;
#[cfg(windows)]
mod tela;

#[cfg(windows)]
pub use audio::{
    listar_processos, listar_programas_com_audio, nome_do_processo, pid_por_nome, CapturaAudio,
    ModoAudio, ProgramaComAudio,
};
#[cfg(windows)]
pub use codificador::{Codificador, ConfigCodificador, PerfilH264, TipoEncoder};
#[cfg(windows)]
pub use com::{agora_100ns, agora_ns, garantir_mta, Erro, Resultado};
#[cfg(windows)]
pub use fila::Recebido;
#[cfg(windows)]
pub use gpu::Gpu;
#[cfg(windows)]
pub use icone::{icone_da_janela, opacidade_da_janela, sem_animacoes};
#[cfg(windows)]
pub use miniatura::{miniatura, Miniatura};
#[cfg(windows)]
pub use montador::{BlocoPcm, CANAIS, DURACAO_BLOCO_100NS, QUADROS_POR_BLOCO, TAXA};
#[cfg(windows)]
pub use tela::{
    listar_janelas, listar_monitores, AlvoTela, CapturaTela, Janela, Monitor, OpcoesTela, Quadro,
};
