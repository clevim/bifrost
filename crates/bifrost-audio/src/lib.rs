//! bifrost-audio: áudio do sistema, por programa e do microfone.
//!
//! A API daqui é só Rust puro e entrega [`BlocoAudio`]s de **10 ms, 48 kHz, estéreo, f32
//! intercalado** (480 quadros × 2 canais), cada um com o instante de captura no relógio
//! monotônico (`CLOCK_MONOTONIC`, o mesmo do relógio de sistema do GStreamer), prontos
//! para o Opus.
//!
//! # Como o Linux é implementado (e por que não com o crate `pipewire`)
//!
//! O crate `pipewire` (pipewire-rs) gera as ligações com o C pelo `bindgen` **em todo
//! build**, e o `bindgen` precisa carregar o libclang do sistema de quem compila; numa
//! atualização parcial do LLVM (ex.: libclang novo procurando um `libLLVM.so` que ainda
//! não chegou) o build quebra. Por isso o caminho padrão não usa esse crate:
//!
//! - o áudio chega por um `pipewiresrc` do GStreamer (o mesmo plugin que já captura a
//!   tela; o `gstreamer-rs` traz as ligações prontas, sem `bindgen`);
//! - o grafo (programas, portas, links) vem do `pw-dump -m`, e os links são feitos com
//!   `pw-link`, ferramentas que vêm em todo PipeWire (pacote `pipewire`).
//!
//! A implementação antiga, direto no pipewire-rs, continua no código atrás da feature
//! opcional `pipewire-nativo` (desligada por padrão; ela precisa de clang/libclang).
//!
//! # Como o áudio por programa é capturado (e por que não pelo monitor)
//!
//! Há dois jeitos de pegar "o som do sistema" no PipeWire:
//!
//! 1. **Monitor da saída padrão** (`stream.capture.sink = true`): pega a mistura final
//!    que vai para a caixa de som. É simples, mas a mistura já está feita: não dá para
//!    tirar o Discord nem o próprio Bifrost dela, e o espectador ouviria o eco de tudo
//!    o que o app tocar.
//! 2. **Sink privado com links** (o que o venmic, usado pelo Vesktop, faz): criamos um
//!    sink virtual nosso (`support.null-audio-sink`, que nunca vira a saída padrão) e
//!    ligamos nós mesmos as portas de saída de cada programa escolhido às entradas dele.
//!    Uma porta de saída no PipeWire pode ter vários links, então o programa continua
//!    tocando normal na caixa de som e, ao mesmo tempo, manda uma cópia só para o nosso
//!    sink, que mistura os links. A captura é o monitor desse sink.
//!
//! Escolhemos o **2**. Ele permite os dois modos pedidos:
//! - [`Selecao::TudoMenos`]: todo programa que toca som, menos a lista de exclusão
//!   (ex.: Discord) e **sempre** menos o próprio processo (sem eco);
//! - [`Selecao::So`]: só os programas escolhidos.
//!
//! Por que um sink separado e não ligar direto num stream de captura com
//! `autoconnect=false`: o `pipewiresrc` só sai do `set_state(Playing)` quando o stream
//! está ligado; sem programa tocando ninguém liga e a abertura travava para sempre. O sink
//! existe antes da captura, é um driver (com a menor prioridade) e a captura do monitor
//! dele é ligada pelo WirePlumber como qualquer gravação: abre na hora, com ou sem som.
//!
//! Qualquer link que chegue no sink sem ter sido escolhido é apagado. Nada sobra no grafo
//! quando o Bifrost fecha (até num travamento): o sink pertence a um `pw-cli` filho que
//! morre junto com o Bifrost, e o PipeWire apaga o sink, e os links dele, com a conexão.
//!
//! Programas que abrem som depois do início são ligados na hora (o `pw-dump -m` avisa
//! cada nó e porta novos). Programas que fecham somem com seus links. Quando nenhum
//! programa escolhido está tocando, saem blocos de silêncio.
//!
//! O microfone é outra faixa ([`Faixa::Microfone`]), num stream separado que se conecta
//! sozinho à entrada padrão (ou à escolhida), com o próprio fatiador de 10 ms.

//! # Windows
//!
//! O WASAPI (Windows 10 2004+) grava a árvore de processos de um programa por vez; há uma
//! gravação por programa escolhido e a soma é feita aqui (`windows.rs` e `mistura.rs`), com
//! as mesmas regras de seleção.

mod fatiador;
#[cfg(any(windows, test))]
mod mistura;
mod selecao;

// O parser do `pw-dump` também é compilado nos testes de qualquer plataforma.
#[cfg(any(all(target_os = "linux", not(feature = "pipewire-nativo")), test))]
mod grafo;
#[cfg(all(target_os = "linux", not(feature = "pipewire-nativo")))]
mod linux;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use self::windows as plataforma;
#[cfg(target_os = "linux")]
use linux as plataforma;
#[cfg(all(target_os = "linux", feature = "pipewire-nativo"))]
#[path = "nativo.rs"]
mod linux;
// Dependências do caminho padrão, sem uso quando a feature troca a implementação.
#[cfg(all(target_os = "linux", feature = "pipewire-nativo"))]
use {gstreamer as _, gstreamer_app as _, serde_json as _};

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
    #[error("áudio do Windows: {0}")]
    Windows(String),
    #[error("áudio do sistema não suportado nesta plataforma por este crate")]
    NaoSuportado,
    #[error("a captura de áudio terminou")]
    Terminou,
}

/// Relógio monotônico em nanossegundos (`CLOCK_MONOTONIC`; no Windows, o
/// QueryPerformanceCounter, que é o relógio dos carimbos do WASAPI).
///
/// No Linux é o mesmo relógio do `GstSystemClock` (tipo monotônico), então os carimbos
/// daqui e os do GStreamer ficam na mesma base.
pub fn agora_ns() -> u64 {
    #[cfg(unix)]
    {
        let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
    }
    #[cfg(windows)]
    {
        bifrost_win::agora_ns()
    }
    #[cfg(not(any(unix, windows)))]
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
    #[cfg(any(target_os = "linux", windows))]
    interno: plataforma::Controle,
}

impl CapturaAudio {
    /// Captura o som dos programas conforme a seleção (faixa [`Faixa::Sistema`]).
    pub fn programas(selecao: Selecao) -> Result<Self, Erro> {
        #[cfg(any(target_os = "linux", windows))]
        {
            let (tx, rx) = flume::bounded(200);
            let interno = plataforma::iniciar(plataforma::Modo::Programas(selecao), tx)?;
            Ok(Self { rx, interno })
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            let _ = selecao;
            Err(Erro::NaoSuportado)
        }
    }

    /// Captura o microfone (faixa [`Faixa::Microfone`]). `alvo` é o `node.name` da
    /// entrada; `None` = entrada padrão.
    pub fn microfone(alvo: Option<String>) -> Result<Self, Erro> {
        #[cfg(any(target_os = "linux", windows))]
        {
            let (tx, rx) = flume::bounded(200);
            let interno = plataforma::iniciar(plataforma::Modo::Microfone(alvo), tx)?;
            Ok(Self { rx, interno })
        }
        #[cfg(not(any(target_os = "linux", windows)))]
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
        #[cfg(any(target_os = "linux", windows))]
        self.interno.mudar_selecao(selecao);
        #[cfg(not(any(target_os = "linux", windows)))]
        let _ = selecao;
    }
}

/// Lista os programas com saída de som aberta agora.
pub fn listar_programas() -> Result<Vec<Programa>, Erro> {
    #[cfg(any(target_os = "linux", windows))]
    {
        plataforma::listar_programas()
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        Err(Erro::NaoSuportado)
    }
}
