//! bifrost-audio: áudio do sistema, por programa e do microfone.
//!
//! No Linux usa o PipeWire direto (crate `pipewire`), sem GStreamer: a API daqui é só
//! Rust puro e entrega [`BlocoAudio`]s de **10 ms, 48 kHz, estéreo, f32 intercalado**
//! (480 quadros × 2 canais), cada um com o instante de captura no relógio monotônico
//! (`CLOCK_MONOTONIC`, o mesmo do relógio de sistema do GStreamer), prontos para o Opus.
//!
//! # Como o áudio por programa é capturado (e por que não pelo monitor)
//!
//! Há dois jeitos de pegar "o som do sistema" no PipeWire:
//!
//! 1. **Monitor da saída padrão** (`stream.capture.sink = true`): pega a mistura final
//!    que vai para a caixa de som. É simples, mas a mistura já está feita: não dá para
//!    tirar o Discord nem o próprio Bifrost dela, e o espectador ouviria o eco de tudo
//!    o que o app tocar.
//! 2. **Captura privada com links** (o que o venmic, usado pelo Vesktop, e o parley fazem):
//!    criamos um nó de captura nosso que **não se conecta sozinho** (`node.autoconnect =
//!    false`) e ligamos nós mesmos as portas de saída de cada programa escolhido às
//!    portas de entrada desse nó. Uma porta de saída no PipeWire pode ter vários links,
//!    então o programa continua tocando normal na caixa de som e, ao mesmo tempo, manda
//!    uma cópia só para nós. As portas de entrada do nosso nó misturam os links.
//!
//! Escolhemos o **2**. Ele permite os dois modos pedidos:
//! - [`Selecao::TudoMenos`]: todo programa que toca som, menos a lista de exclusão
//!   (ex.: Discord) e **sempre** menos o próprio processo (sem eco);
//! - [`Selecao::So`]: só os programas escolhidos.
//!
//! O venmic cria um "null sink" separado porque quer expor um microfone virtual para
//! outros programas (o Discord) gravarem; aqui o áudio só precisa chegar ao nosso
//! processo, então o próprio stream de captura faz o papel do sink privado. Os links são
//! criados com `object.linger = false`: se o Bifrost fechar (até num travamento), o
//! PipeWire apaga os links sozinho, sem sobrar lixo no grafo.
//!
//! Programas que abrem som depois do início são ligados na hora (o registro do PipeWire
//! avisa cada nó e porta novos). Programas que fecham somem com seus links.
//!
//! Limitação conhecida: quando nenhum programa escolhido está tocando, o nó não recebe
//! ciclos e não saem blocos (silêncio = nada enviado). A pipeline de mídia trata isso
//! como pausa de áudio.
//!
//! O microfone é outra faixa ([`Faixa::Microfone`]), num stream separado que se conecta
//! sozinho à entrada padrão (ou à escolhida), com o próprio fatiador de 10 ms.

mod fatiador;
mod selecao;

#[cfg(target_os = "linux")]
mod linux;

pub use fatiador::Fatiador;
pub use selecao::{deve_capturar, Filtro, Selecao};

/// Taxa de amostragem fixa de saída.
pub const TAXA: u32 = 48_000;
/// Canais de saída (estéreo).
pub const CANAIS: usize = 2;
/// Quadros por bloco (10 ms a 48 kHz).
pub const QUADROS_POR_BLOCO: usize = 480;
/// Duração de um bloco em nanossegundos.
pub const DURACAO_BLOCO_NS: u64 = 10_000_000;

/// De qual faixa o bloco veio.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Faixa {
    /// Som dos programas (sistema ou só os escolhidos).
    Sistema,
    /// Microfone.
    Microfone,
}

/// Um bloco de 10 ms de áudio.
#[derive(Debug, Clone, PartialEq)]
pub struct BlocoAudio {
    pub faixa: Faixa,
    /// Amostras f32 intercaladas (E, D, E, D, ...), `QUADROS_POR_BLOCO * CANAIS` valores.
    pub amostras: Vec<f32>,
    /// Instante da **primeira** amostra no relógio monotônico, em nanossegundos.
    pub ts_ns: u64,
    /// `true` quando houve buraco antes deste bloco (xrun, troca de programa...).
    pub descontinuidade: bool,
}

/// Um programa que tem uma saída de som aberta no PipeWire (nó `Stream/Output/Audio`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Programa {
    /// Id do nó no PipeWire.
    pub id_no: u32,
    /// `application.name` (ou `node.name` se faltar).
    pub nome: String,
    /// `application.process.binary`.
    pub binario: Option<String>,
    /// `application.process.id`.
    pub pid: Option<u32>,
    /// `application.icon-name` (nome do ícone no tema).
    pub icone: Option<String>,
    /// `node.name`.
    pub nome_no: String,
    /// `media.name` (ex.: título da aba, nome da música).
    pub midia: Option<String>,
}

/// Erros do áudio.
#[derive(Debug, thiserror::Error)]
pub enum Erro {
    #[error("PipeWire: {0}")]
    PipeWire(String),
    #[error("áudio do sistema não suportado nesta plataforma por este crate")]
    NaoSuportado,
    #[error("a captura de áudio terminou")]
    Terminou,
}

/// Relógio monotônico em nanossegundos (`CLOCK_MONOTONIC`).
///
/// É o mesmo relógio do `GstSystemClock` (tipo monotônico), então os carimbos daqui e os
/// do GStreamer ficam na mesma base.
pub fn agora_ns() -> u64 {
    #[cfg(unix)]
    {
        let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
    }
    #[cfg(not(unix))]
    {
        use std::sync::OnceLock;
        use std::time::Instant;
        static INICIO: OnceLock<Instant> = OnceLock::new();
        INICIO.get_or_init(Instant::now).elapsed().as_nanos() as u64
    }
}

/// Uma captura de áudio em andamento. Ao soltar (`drop`), para e limpa os links.
pub struct CapturaAudio {
    rx: flume::Receiver<BlocoAudio>,
    #[cfg(target_os = "linux")]
    interno: linux::Controle,
}

impl CapturaAudio {
    /// Captura o som dos programas conforme a seleção (faixa [`Faixa::Sistema`]).
    pub fn programas(selecao: Selecao) -> Result<Self, Erro> {
        #[cfg(target_os = "linux")]
        {
            let (tx, rx) = flume::bounded(200);
            let interno = linux::iniciar(linux::Modo::Programas(selecao), tx)?;
            Ok(Self { rx, interno })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = selecao;
            Err(Erro::NaoSuportado)
        }
    }

    /// Captura o microfone (faixa [`Faixa::Microfone`]). `alvo` é o `node.name` da
    /// entrada; `None` = entrada padrão.
    pub fn microfone(alvo: Option<String>) -> Result<Self, Erro> {
        #[cfg(target_os = "linux")]
        {
            let (tx, rx) = flume::bounded(200);
            let interno = linux::iniciar(linux::Modo::Microfone(alvo), tx)?;
            Ok(Self { rx, interno })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = alvo;
            Err(Erro::NaoSuportado)
        }
    }

    /// Canal dos blocos: `recv()` bloqueante, `recv_async()`, ou [`Self::stream`].
    pub fn blocos(&self) -> &flume::Receiver<BlocoAudio> {
        &self.rx
    }

    /// Os blocos como `futures::Stream`.
    pub fn stream(&self) -> flume::r#async::RecvStream<'_, BlocoAudio> {
        self.rx.stream()
    }

    /// Troca a seleção de programas sem parar a captura (refaz os links).
    pub fn mudar_selecao(&self, selecao: Selecao) {
        #[cfg(target_os = "linux")]
        self.interno.mudar_selecao(selecao);
        #[cfg(not(target_os = "linux"))]
        let _ = selecao;
    }
}

/// Lista os programas com saída de som aberta agora.
pub fn listar_programas() -> Result<Vec<Programa>, Erro> {
    #[cfg(target_os = "linux")]
    {
        linux::listar_programas()
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(Erro::NaoSuportado)
    }
}
