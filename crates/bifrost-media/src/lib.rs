//! bifrost-media: codificação e envio.
//!
//! - [`codificador`]: escolhe o melhor H.264 por hardware (VA-API novo, VA-API antigo,
//!   NVENC, QSV) com `x264enc` de reserva, configurado para baixa latência.
//! - [`pipeline`]: a pipeline GStreamer (tela/câmera/teste → H.264; áudio → Opus 10 ms
//!   com FEC) que entrega [`QuadroCodificado`]s com carimbo monotônico.
//! - [`envio`]: o envio WebRTC com `str0m` para navegadores (offer → answer, laço UDP)
//!   da prova 1 (página local com POST do SDP).
//! - [`transmissor`]: o caminho real: N espectadores identificados pelo `PeerId` do
//!   `bifrost-server`, oferta/candidatos pela sinalização, STUN (srflx), eventos e
//!   estatísticas por espectador, bitrate pelo menor (TWCC).
//! - [`receptor`]: o lado de quem assiste no app: str0m recvonly, decodificação por
//!   GStreamer (o melhor decodificador que funciona) até NV12, som com volume/mudo e
//!   nível para o VU, sincronia de áudio e vídeo pelo RTCP SR.
//! - [`stun`]: cliente STUN mínimo (Binding) usado pelo transmissor e pelo receptor.
//! - [`h264`] e [`opus`]: utilidades pequenas de bitstream (achar SPS/PPS/IDR, TOC).
//!
//! # Tela que só gasta quando muda
//!
//! 1. O compositor Wayland só manda quadro pelo PipeWire quando há **dano** (algo mudou
//!    na tela). Tela parada = nenhum quadro = nada codificado nem enviado.
//! 2. Alguns produtores mandam quadros iguais mesmo assim (taxa fixa, câmeras virtuais,
//!    `videotestsrc` com padrão parado). Antes do codificador há um filtro
//!    ([`pipeline::Deduplicador`]) que calcula um hash xxh3 do quadro em memória comum e
//!    **descarta quadros idênticos** ao anterior. Em DMA-BUF o hash exigiria trazer o
//!    quadro da GPU (justamente o que queremos evitar), então ali confiamos no dano do
//!    compositor.
//! 3. Para quem assiste não achar que travou, a cada [`pipeline::ConfigPipeline::manter_vivo`]
//!    (1 s) passa **um** quadro mesmo igual (o `pipewiresrc` reenvia o último buffer com
//!    `keepalive-time` quando o compositor fica quieto). O codificador transforma um
//!    quadro igual ao anterior num P-frame só de macroblocos "pulados": dezenas de bytes.
//!    Esse é o "quadro de nada mudou" mínimo.

pub mod codificador;
pub mod envio;
mod faixas;
pub mod h264;
pub mod opus;
pub mod pipeline;
pub mod receptor;
pub mod stun;
pub mod transmissor;

use std::sync::Arc;

pub use codificador::Codificador;
pub use envio::{ConfigEnvio, ServidorWebRtc};
pub use pipeline::{ConfigPipeline, FonteAudio, FonteVideo, Pipeline};
pub use receptor::{
    ConfigReceptor, CorYuv, EstatisticaReceptor, EventoReceptor, QuadroVideo, Receptor,
};
pub use transmissor::{ConfigTransmissor, EstatisticaPeer, EventoTransmissor, PeerId, Transmissor};

/// Qual faixa um quadro codificado carrega.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TipoMidia {
    /// H.264 Annex B, uma unidade de acesso por quadro (com SPS/PPS antes de cada IDR).
    Video,
    /// Opus, um pacote de 10 ms.
    Audio,
    /// Opus do microfone, um pacote de 10 ms.
    Microfone,
}

/// Um quadro codificado pronto para o RTP.
#[derive(Debug, Clone)]
pub struct QuadroCodificado {
    pub tipo: TipoMidia,
    pub dados: Arc<[u8]>,
    /// Instante de captura no relógio monotônico (ns).
    pub pts_ns: u64,
    /// Duração (ns), quando conhecida.
    pub duracao_ns: Option<u64>,
    /// Quadro-chave (IDR) ou pacote de áudio independente.
    pub chave: bool,
}

/// O que o envio pode pedir à pipeline.
pub trait ControleCodificador: Send + Sync {
    /// Força um quadro-chave já (ex.: PLI/FIR do navegador, espectador novo).
    fn pedir_quadro_chave(&self);
    /// Ajusta o bitrate do vídeo em kbit/s, com a pipeline rodando.
    fn definir_bitrate(&self, kbps: u32);
    /// Liga ou pausa a codificação (sem espectadores conectados, economiza CPU e GPU).
    fn definir_ativo(&self, _ativo: bool) {}
}

/// Erros da mídia.
#[derive(Debug, thiserror::Error)]
pub enum Erro {
    #[error("GStreamer: {0}")]
    Gst(String),
    /// A fonte (tela, câmera, som) não abriu ou parou; o texto já é para a pessoa ler.
    #[error("{0}")]
    Captura(String),
    #[error("nenhum codificador H.264 funciona nesta máquina")]
    SemCodificador,
    #[error("nenhum decodificador H.264 funciona nesta máquina")]
    SemDecodificador,
    #[error("WebRTC: {0}")]
    Rtc(String),
    #[error("E/S: {0}")]
    Es(#[from] std::io::Error),
    #[error("o envio terminou")]
    Terminou,
}

impl From<gstreamer::glib::Error> for Erro {
    fn from(e: gstreamer::glib::Error) -> Self {
        Erro::Gst(e.to_string())
    }
}

impl From<gstreamer::glib::BoolError> for Erro {
    fn from(e: gstreamer::glib::BoolError) -> Self {
        Erro::Gst(e.to_string())
    }
}

impl From<str0m::RtcError> for Erro {
    fn from(e: str0m::RtcError) -> Self {
        Erro::Rtc(e.to_string())
    }
}

/// Inicializa o GStreamer (pode chamar várias vezes).
pub fn iniciar_gst() -> Result<(), Erro> {
    gstreamer::init().map_err(Into::into)
}

/// Relógio monotônico em ns (mesma base do `bifrost-audio` e do relógio do GStreamer).
pub fn agora_ns() -> u64 {
    bifrost_audio::agora_ns()
}
