//! Receptor: o lado de quem assiste no app nativo (Linux), espelho do [`Transmissor`].
//!
//! ```text
//! UDP (um socket) ─▶ str0m (recvonly: H.264 + Opus estéreo + microfone)
//!     vídeo ─▶ appsrc ─▶ h264parse ─▶ decodificador ─▶ videoconvert ─▶ NV12 ─▶ appsink ─▶ quadros()
//!     áudio ─▶ appsrc ─▶ opusdec ─▶ level (VU) ─▶ volume ─▶ saída de som
//!               (sem `use-inband-fec`: o opusdec põe 120 ms de latência com ele ligado)
//!     microfone ─▶ appsrc ─▶ opusdec ─▶ level ─▶ volume ─▶ saída de som
//! ```
//!
//! # Rede (sem TURN, sem porta aberta)
//!
//! Como no transmissor: candidato host do socket e srflx descoberto por STUN pelo
//! MESMO socket ([`crate::stun`]); se o srflx chegar depois da oferta, ele vai por
//! trickle ([`EventoReceptor::CandidatoLocal`] e [`Receptor::candidatos_locais`]).
//!
//! # Decodificador
//!
//! [`melhor_decodificador`] testa de verdade, na ordem `nvh264dec`, `vah264dec`,
//! `vaapih264dec`, `avdec_h264` (e `openh264dec` por último): o que existir E
//! decodificar uma amostra H.264 embutida (128×96) até NV12 vence. O resultado fica
//! guardado para o processo todo ([`preparar`] adianta o teste).
//!
//! O quadro sai em NV12 (o que o decodificador já entrega): converter para RGBA na CPU
//! custava uns 5 ms por quadro 1080p e 2,7 vezes mais bytes para a GPU, que faz essa conta
//! de graça no shader do tile.
//!
//! # Sincronia de áudio e vídeo
//!
//! Cada quadro ganha um instante de captura no relógio do emissor: o tempo RTP
//! convertido pelo último Sender Report (RTCP SR: par NTP ↔ RTP de cada faixa). As
//! duas faixas do mesmo emissor dividem o mesmo relógio NTP, então o mesmo atraso de
//! reprodução `D` posto sobre os dois deixa som e imagem alinhados. `D` é o maior
//! trânsito (chegada − captura) dos últimos 2 s mais uma margem pequena: sobe na hora
//! quando a rede piora e desce devagar (0,05 ms por pacote) quando melhora; se sobrou
//! mais de 0,3 s (uma travada da rede), salta de volta ao vivo em vez de levar minutos.
//! Antes do
//! primeiro SR, a chegada faz o papel da captura. A pipeline usa o relógio monotônico
//! do sistema (o mesmo de [`crate::agora_ns`]), então o `PTS` dado ao GStreamer é
//! "captura + D" em tempo de execução da pipeline, e os sinks (com `sync=true`) tocam
//! cada coisa na hora certa.
//!
//! # Quadro-chave
//!
//! O vídeo só entra no decodificador a partir de um quadro-chave. PLI (RTCP) é pedido
//! ao conectar, enquanto não chega quadro-chave (no máximo um a cada 300 ms), quando
//! um quadro chega fora de sequência, quando o decodificador reclama (aviso no bus ou
//! evento de quadro-chave para cima) e por [`Receptor::pedir_chave`].

use std::collections::{HashMap, VecDeque};
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app as gst_app;
use gstreamer_video as gst_video;
use gstreamer_video::VideoFrameExt;
use str0m::change::{SdpAnswer, SdpPendingOffer};
use str0m::media::{Direction, KeyframeRequestKind, MediaData, MediaKind, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};

use crate::codificador::definir;
use crate::envio::rtc_config;
use crate::transmissor::endereco_host;
use crate::{agora_ns, h264, opus, stun, ControleCodificador, Erro, QuadroCodificado, TipoMidia};

/// Tamanho máximo de um SDP aceito.
const SDP_MAX: usize = 32 * 1024;
/// Candidatos remotos aceitos por conexão.
const MAX_CANDIDATOS: usize = 24;
/// Tamanho máximo de uma linha de candidato.
const CANDIDATO_MAX: usize = 512;
/// Fila de eventos (cheia = eventos novos se perdem, com aviso no log).
const FILA_EVENTOS: usize = 1024;
/// Quem não conectar (ICE + DTLS) neste prazo cai.
const PRAZO_CONECTAR: Duration = Duration::from_secs(30);
/// Intervalo mínimo entre dois PLI.
const PLI_MIN: Duration = Duration::from_millis(300);
/// Janela do maior trânsito (para o atraso de reprodução).
const JANELA_TRANSITO_NS: u64 = 2_000_000_000;
/// Margem sobre o maior trânsito.
const MARGEM_NS: i64 = 5_000_000;
/// Quanto o atraso de reprodução desce por pacote quando a rede melhora.
const DESCIDA_NS: i64 = 50_000;
/// Sobra de atraso que não vale a pena descer devagar: salta (perde-se esse pedaço).
const SALTO_NS: i64 = 300_000_000;
/// Ordem de preferência dos decodificadores H.264.
pub const DECODIFICADORES: [&str; 6] = [
    "nvh264dec",
    "vah264dec",
    "vaapih264dec",
    "d3d11h264dec",
    "avdec_h264",
    "openh264dec",
];
/// Amostra H.264 (um IDR 128×96, baseline) para testar decodificadores.
const AMOSTRA_H264: &[u8] = include_bytes!("amostra-128x96.h264");

/// Configuração do receptor.
#[derive(Debug, Clone)]
pub struct ConfigReceptor {
    /// Endereço do socket UDP. Padrão `0.0.0.0:0`.
    pub udp: SocketAddr,
    /// Servidores STUN (`stun:host:porta`), normalmente os do `bemvindo`.
    pub stun: Vec<String>,
    /// Fábrica GStreamer do decodificador; `None` = melhor disponível.
    pub decodificador: Option<String>,
}

impl Default for ConfigReceptor {
    fn default() -> Self {
        Self {
            udp: SocketAddr::from(([0, 0, 0, 0], 0)),
            stun: Vec::new(),
            decodificador: None,
        }
    }
}

/// Como o YUV do quadro vira RGB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CorYuv {
    /// BT.709 (vídeo HD); senão, BT.601.
    pub bt709: bool,
    /// Faixa completa (0–255); senão, a de vídeo (16–235).
    pub completa: bool,
}

/// Um quadro decodificado.
#[derive(Clone)]
pub struct QuadroVideo {
    pub largura: u32,
    pub altura: u32,
    /// NV12 contíguo: o plano Y (`largura` bytes por linha) e depois o UV
    /// (`2 * largura.div_ceil(2)` bytes por linha, `altura.div_ceil(2)` linhas).
    pub nv12: Arc<[u8]>,
    pub cor: CorYuv,
    /// Instante de captura estimado no relógio monotônico desta máquina
    /// ([`crate::agora_ns`]); vem do relógio do emissor pelo RTCP SR (entre máquinas,
    /// tão bom quanto o acerto dos relógios). Antes do primeiro SR, a chegada.
    pub pts_ns: u64,
}

impl std::fmt::Debug for QuadroVideo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuadroVideo")
            .field("largura", &self.largura)
            .field("altura", &self.altura)
            .field("bytes", &self.nv12.len())
            .field("pts_ns", &self.pts_ns)
            .finish()
    }
}

/// Estatística de cada segundo.
#[derive(Debug, Clone, PartialEq)]
pub struct EstatisticaReceptor {
    /// Quadros decodificados por segundo.
    pub fps: f32,
    /// Recebido (kbit/s, com cabeçalhos).
    pub kbps: u32,
    pub rtt_ms: Option<f32>,
    /// Perda de pacotes na chegada (0–100).
    pub perda_pct: Option<f32>,
    /// Captura → quadro pronto (média do último segundo), em ms. Depende do acerto
    /// dos relógios entre as máquinas (ver [`QuadroVideo::pts_ns`]).
    pub atraso_ms: Option<f32>,
    /// Fábrica GStreamer do decodificador em uso.
    pub decodificador: String,
    /// Resolução do último quadro.
    pub resolucao: (u32, u32),
}

/// O que o receptor avisa.
#[derive(Debug, Clone, PartialEq)]
pub enum EventoReceptor {
    /// ICE + DTLS prontos.
    Conectado,
    /// A conexão caiu (ICE desconectou, não conectou no prazo ou foi trocada).
    Desconectado,
    /// Primeiro quadro decodificado desde a última oferta.
    PrimeiroQuadro,
    Estatistica(EstatisticaReceptor),
    /// Candidato local novo (srflx que chegou depois da oferta), para trickle.
    CandidatoLocal(String),
    /// Nível do som (0..1, maior pico entre os canais e as duas faixas), para o VU.
    NivelAudio(f32),
}

/// Testa (de verdade) se `fabrica` decodifica H.264 até NV12 nesta máquina.
pub fn testar_decodificador(fabrica: &str) -> bool {
    static CACHE: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(v) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(fabrica) {
        return *v;
    }
    let ok = crate::iniciar_gst().is_ok() && testar_sem_cache(fabrica);
    log::info!(
        "decodificador {fabrica}: {}",
        if ok { "funciona" } else { "não funciona" }
    );
    cache
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(fabrica.to_string(), ok);
    ok
}

fn testar_sem_cache(fabrica: &str) -> bool {
    if gst::ElementFactory::find(fabrica).is_none()
        || !fabrica
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return false;
    }
    let desc = format!(
        "appsrc name=s format=time caps=video/x-h264,stream-format=byte-stream,alignment=au ! \
         h264parse ! {fabrica} ! videoconvert ! video/x-raw,format=NV12 ! \
         appsink name=k sync=false enable-last-sample=false"
    );
    let Ok(p) = gst::parse::launch(&desc) else {
        return false;
    };
    let Ok(p) = p.downcast::<gst::Pipeline>() else {
        return false;
    };
    let (Some(src), Some(sink)) = (
        p.by_name("s")
            .and_then(|e| e.downcast::<gst_app::AppSrc>().ok()),
        p.by_name("k")
            .and_then(|e| e.downcast::<gst_app::AppSink>().ok()),
    ) else {
        return false;
    };
    if p.set_state(gst::State::Playing).is_err() {
        let _ = p.set_state(gst::State::Null);
        return false;
    }
    let mut b = gst::Buffer::from_slice(AMOSTRA_H264);
    if let Some(b) = b.get_mut() {
        b.set_pts(gst::ClockTime::ZERO);
    }
    let _ = src.push_buffer(b);
    let _ = src.end_of_stream();
    let ok = sink
        .try_pull_sample(gst::ClockTime::from_seconds(3))
        .and_then(|s| {
            s.caps()
                .and_then(|c| gst_video::VideoInfo::from_caps(c).ok())
        })
        .is_some_and(|i| i.width() == 128 && i.height() == 96);
    let _ = p.set_state(gst::State::Null);
    ok
}

/// O melhor decodificador H.264 que funciona aqui (testado uma vez por processo).
pub fn melhor_decodificador() -> Option<String> {
    static M: OnceLock<Option<String>> = OnceLock::new();
    M.get_or_init(|| {
        DECODIFICADORES
            .iter()
            .find(|f| testar_decodificador(f))
            .map(|f| f.to_string())
    })
    .clone()
}

/// A saída de som: `BIFROST_SAIDA_SOM` (nome de fábrica) ou a primeira de
/// `pipewiresink`, `pulsesink`, `autoaudiosink` que abre; sem nenhuma, `fakesink`
/// (o som é decodificado e medido, mas não toca).
pub fn saida_de_som() -> String {
    static S: OnceLock<String> = OnceLock::new();
    S.get_or_init(|| {
        if crate::iniciar_gst().is_err() {
            return "fakesink".into();
        }
        let pedida = std::env::var("BIFROST_SAIDA_SOM").ok();
        let candidatas: Vec<String> = pedida
            .into_iter()
            .chain(["pipewiresink", "pulsesink", "wasapi2sink", "autoaudiosink"].map(String::from))
            .collect();
        for c in candidatas {
            let Ok(el) = gst::ElementFactory::make(&c).build() else {
                continue;
            };
            let mut ok = el.set_state(gst::State::Ready).is_ok();
            // O autoaudiosink cai num fakesink quando nada abre: aí não serve.
            if let Some(bin) = el.downcast_ref::<gst::Bin>() {
                let falso = bin.iterate_recurse().into_iter().flatten().any(|e| {
                    e.factory()
                        .is_some_and(|f| f.name() == "fakesink" || f.name() == "fakeaudiosink")
                });
                ok &= !falso;
            }
            let _ = el.set_state(gst::State::Null);
            if ok {
                log::info!("saída de som: {c}");
                return c;
            }
        }
        log::warn!("nenhuma saída de som abriu; o som é decodificado mas não toca");
        "fakesink".into()
    })
    .clone()
}

/// Adianta os testes de decodificador e de saída de som (podem levar ~1 s na
/// primeira vez). Chame fora da thread da interface.
pub fn preparar() {
    let _ = melhor_decodificador();
    let _ = saida_de_som();
}

/// Estado dividido entre o laço, os callbacks do GStreamer e o [`Receptor`].
#[derive(Default)]
struct Comp {
    conectado: AtomicBool,
    /// Quadros decodificados desde o começo.
    quadros: AtomicU64,
    /// Já avisou o primeiro quadro desta oferta.
    primeiro: AtomicBool,
    /// Soma (ns) e contagem do atraso captura → quadro pronto, desde a última estatística.
    atraso_soma: AtomicU64,
    atraso_n: AtomicU64,
    /// Resolução do último quadro (largura << 32 | altura).
    resolucao: AtomicU64,
    /// O decodificador pediu quadro-chave (evento para cima).
    pedir_chave: AtomicBool,
}

/// A pipeline de decodificação.
struct Midia {
    pipeline: gst::Pipeline,
    video: gst_app::AppSrc,
    audio: [gst_app::AppSrc; 2],
    volumes: [gst::Element; 2],
    decodificador: String,
    /// `relógio da pipeline − agora_ns()` (≈ 0: os dois são o monotônico).
    desvio_ns: i64,
    /// PTS do vídeo → instante de captura (para o `pts_ns` do quadro).
    capturas: Arc<Mutex<VecDeque<(u64, u64)>>>,
}

impl Midia {
    fn iniciar(
        decodificador: String,
        comp: Arc<Comp>,
        quadros: (flume::Sender<QuadroVideo>, flume::Receiver<QuadroVideo>),
        eventos: flume::Sender<EventoReceptor>,
    ) -> Result<Self, Erro> {
        let som = saida_de_som();
        let ramo_audio = |n: &str| {
            format!(
                "appsrc name={n} format=time is-live=true do-timestamp=false block=false \
                 caps=audio/x-opus,channel-mapping-family=0,channels=2,rate=48000 ! \
                 opusdec plc=true ! audioconvert ! audioresample ! \
                 audio/x-raw,rate=48000,channels=2 ! \
                 level name=nivel_{n} interval=50000000 post-messages=true ! \
                 volume name=vol_{n} ! audioconvert ! {som} name=som_{n} sync=true"
            )
        };
        let desc = format!(
            "appsrc name=v format=time is-live=true do-timestamp=false block=false \
             caps=video/x-h264,stream-format=byte-stream,alignment=au ! \
             h264parse ! {decodificador} name=dec ! videoconvert ! video/x-raw,format=NV12 ! \
             appsink name=quadros sync=true max-buffers=1 drop=true enable-last-sample=false qos=false \
             {} {}",
            ramo_audio("a"),
            ramo_audio("m")
        );
        let pipeline = gst::parse::launch(&desc)?
            .downcast::<gst::Pipeline>()
            .map_err(|_| Erro::Gst("a descrição não virou pipeline".into()))?;
        let pegar = |n: &str| {
            pipeline
                .by_name(n)
                .ok_or_else(|| Erro::Gst(format!("sem o elemento {n}")))
        };
        let appsrc = |n: &str| -> Result<gst_app::AppSrc, Erro> {
            pegar(n)?
                .downcast::<gst_app::AppSrc>()
                .map_err(|_| Erro::Gst(format!("{n} não é appsrc")))
        };
        let video = appsrc("v")?;
        let audio = [appsrc("a")?, appsrc("m")?];
        let volumes = [pegar("vol_a")?, pegar("vol_m")?];
        for s in [&video, &audio[0], &audio[1]] {
            // Fila curta: atraso acumulado é pior que um quadro perdido.
            s.set_property("max-bytes", 4u64 * 1024 * 1024);
            definir(s, "leaky-type", "downstream");
        }
        // Sem preroll: a faixa do microfone pode nunca receber nada, e a pipeline não
        // pode esperar por ela para tocar o resto.
        definir(&pegar("quadros")?, "async", "false");
        for n in ["som_a", "som_m"] {
            let s = pegar(n)?;
            definir(&s, "async", "false");
            // Buffer curto na saída de som (pulsesink e afins; os outros ignoram).
            definir(&s, "buffer-time", "40000");
            definir(&s, "latency-time", "10000");
        }
        let dec = pegar("dec")?;
        // Baixa latência: sem atraso de threads por quadro, sem quadro corrompido na
        // tela, nunca desistir por erro (pede quadro-chave em vez disso).
        definir(&dec, "thread-type", "slice");
        definir(&dec, "output-corrupt", "false");
        definir(&dec, "max-errors", "-1");
        definir(&dec, "discard-corrupted-frames", "true");
        definir(&dec, "automatic-request-sync-points", "true");

        // Pedido de quadro-chave do decodificador sobe até o appsrc: vira PLI.
        if let Some(pad) = video.static_pad("src") {
            let c = comp.clone();
            pad.add_probe(gst::PadProbeType::EVENT_UPSTREAM, move |_, info| {
                if let Some(ev) = info.event() {
                    if gst_video::UpstreamForceKeyUnitEvent::parse(ev).is_ok() {
                        c.pedir_chave.store(true, Ordering::Relaxed);
                    }
                }
                gst::PadProbeReturn::Ok
            });
        }

        let capturas: Arc<Mutex<VecDeque<(u64, u64)>>> = Arc::default();
        let sink = pegar("quadros")?
            .downcast::<gst_app::AppSink>()
            .map_err(|_| Erro::Gst("quadros não é appsink".into()))?;
        {
            let capturas = capturas.clone();
            let (tx, rx_velho) = quadros;
            sink.set_callbacks(
                gst_app::AppSinkCallbacks::builder()
                    .new_sample(move |s| {
                        let amostra = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                        if let Some(q) = quadro_nv12(&amostra, &capturas) {
                            let agora = agora_ns();
                            comp.quadros.fetch_add(1, Ordering::Relaxed);
                            comp.atraso_soma
                                .fetch_add(agora.saturating_sub(q.pts_ns), Ordering::Relaxed);
                            comp.atraso_n.fetch_add(1, Ordering::Relaxed);
                            comp.resolucao.store(
                                (u64::from(q.largura) << 32) | u64::from(q.altura),
                                Ordering::Relaxed,
                            );
                            if !comp.primeiro.swap(true, Ordering::Relaxed) {
                                let _ = eventos.try_send(EventoReceptor::PrimeiroQuadro);
                            }
                            // Só o mais novo importa: com a fila cheia, sai o mais velho.
                            if let Err(flume::TrySendError::Full(q)) = tx.try_send(q) {
                                let _ = rx_velho.try_recv();
                                let _ = tx.try_send(q);
                            }
                        }
                        Ok(gst::FlowSuccess::Ok)
                    })
                    .build(),
            );
        }

        let relogio = gst::SystemClock::obtain();
        pipeline.use_clock(Some(&relogio));
        pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| Erro::Gst(format!("a pipeline do receptor não foi para PLAYING: {e}")))?;
        let desvio_ns = relogio.time().nseconds() as i64 - agora_ns() as i64;
        log::info!("receptor: decodificador {decodificador}, saída de som {som}");
        Ok(Self {
            pipeline,
            video,
            audio,
            volumes,
            decodificador,
            desvio_ns,
            capturas,
        })
    }

    /// Instante monotônico (`agora_ns`) → tempo de execução da pipeline.
    fn tempo_execucao(&self, mono: i64) -> Option<u64> {
        let base = self.pipeline.base_time()?.nseconds() as i64;
        let t = mono + self.desvio_ns - base;
        (t >= 0).then_some(t as u64)
    }
}

impl Drop for Midia {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

/// Copia a amostra para NV12 contíguo.
fn quadro_nv12(
    amostra: &gst::Sample,
    capturas: &Mutex<VecDeque<(u64, u64)>>,
) -> Option<QuadroVideo> {
    let info = gst_video::VideoInfo::from_caps(amostra.caps()?).ok()?;
    let buf = amostra.buffer()?;
    let pts = buf.pts().map(|p| p.nseconds());
    // O `VideoFrameRef` respeita o `VideoMeta` (passo e posição reais dos planos).
    let quadro = gst_video::VideoFrameRef::from_buffer_ref_readable(buf, &info).ok()?;
    let (l, a) = (info.width(), info.height());
    let (lc, ac) = (l.div_ceil(2) as usize * 2, a.div_ceil(2) as usize);
    let mut nv12 = Vec::with_capacity(l as usize * a as usize + lc * ac);
    for (plano, linha, linhas) in [(0, l as usize, a as usize), (1, lc, ac)] {
        let passo = usize::try_from(*quadro.plane_stride().get(plano as usize)?).ok()?;
        let dados = quadro.plane_data(plano).ok()?;
        if passo == linha {
            nv12.extend_from_slice(dados.get(..linha * linhas)?);
        } else {
            for y in 0..linhas {
                nv12.extend_from_slice(dados.get(y * passo..y * passo + linha)?);
            }
        }
    }
    let cor = info.colorimetry();
    let cor = CorYuv {
        bt709: cor.matrix() == gst_video::VideoColorMatrix::Bt709,
        completa: cor.range() == gst_video::VideoColorRange::Range0_255,
    };
    let pts_ns = {
        let mut c = capturas.lock().unwrap_or_else(|e| e.into_inner());
        let achado = pts.and_then(|p| {
            // Os quadros saem em ordem: tudo antes deste já passou.
            while c.front().is_some_and(|(x, _)| *x < p) {
                c.pop_front();
            }
            c.front().filter(|(x, _)| *x == p).map(|(_, cap)| *cap)
        });
        achado.unwrap_or_else(agora_ns)
    };
    Some(QuadroVideo {
        largura: l,
        altura: a,
        nv12: nv12.into(),
        cor,
        pts_ns,
    })
}

enum Pedido {
    Oferta(flume::Sender<Result<String, Erro>>),
    Resposta(String, flume::Sender<Result<(), Erro>>),
    Candidato(String),
    Chave,
    Stun(SocketAddr),
}

/// Receptor rodando. Soltar = parar (a conexão cai, o som e o vídeo param).
pub struct Receptor {
    pedidos: flume::Sender<Pedido>,
    quadros: flume::Receiver<QuadroVideo>,
    eventos: flume::Receiver<EventoReceptor>,
    candidatos: flume::Receiver<String>,
    comp: Arc<Comp>,
    midia: Arc<Midia>,
    /// Espelho dos pacotes codificados (H.264/Opus) para repassar na árvore P2P sem recodificar.
    repasse: Arc<Mutex<Option<flume::Sender<QuadroCodificado>>>>,
    parar: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    local: SocketAddr,
    host: SocketAddr,
}

impl Receptor {
    /// Sobe o socket, a pipeline de decodificação e o laço.
    pub fn iniciar(cfg: ConfigReceptor) -> Result<Self, Erro> {
        crate::iniciar_gst()?;
        let decodificador = match &cfg.decodificador {
            Some(d) if testar_decodificador(d) => d.clone(),
            Some(d) => return Err(Erro::Gst(format!("o decodificador {d} não funciona aqui"))),
            None => melhor_decodificador().ok_or(Erro::SemDecodificador)?,
        };
        let socket = UdpSocket::bind(cfg.udp)?;
        let local = socket.local_addr()?;
        let host = endereco_host(local, None)?;
        let comp = Arc::new(Comp::default());
        let (tx_q, rx_q) = flume::bounded(2);
        let (tx_ev, rx_ev) = flume::bounded(FILA_EVENTOS);
        let (tx_c, rx_c) = flume::unbounded();
        let (tx_p, rx_p) = flume::unbounded();
        let midia = Arc::new(Midia::iniciar(
            decodificador,
            comp.clone(),
            (tx_q, rx_q.clone()),
            tx_ev.clone(),
        )?);
        let parar = Arc::new(AtomicBool::new(false));
        let repasse = Arc::new(Mutex::new(None));
        let laco = Laco {
            socket,
            host,
            pedidos: rx_p,
            eventos: tx_ev,
            candidatos: tx_c,
            comp: comp.clone(),
            midia: midia.clone(),
            repasse: repasse.clone(),
            con: None,
            stun: Stun::default(),
            sinc: Sincronia::default(),
        };
        let p = parar.clone();
        let thread = std::thread::Builder::new()
            .name("bifrost-receptor".into())
            .spawn(move || {
                if let Err(e) = laco.rodar(&p) {
                    log::error!("receptor terminou: {e}");
                }
            })?;
        log::info!("receptor em udp://{local} (candidato host {host})");
        let r = Self {
            pedidos: tx_p,
            quadros: rx_q,
            eventos: rx_ev,
            candidatos: rx_c,
            comp,
            midia,
            repasse,
            parar,
            thread: Some(thread),
            local,
            host,
        };
        if !cfg.stun.is_empty() {
            r.definir_stun(cfg.stun);
        }
        Ok(r)
    }

    /// SDP offer recvonly (vídeo H.264 + áudio Opus estéreo + microfone), com os
    /// candidatos host e, se já conhecido, srflx. Uma oferta nova troca a conexão
    /// anterior (reconexão).
    pub fn criar_oferta(&self) -> Result<String, Erro> {
        let (tx, rx) = flume::bounded(1);
        self.pedidos
            .send(Pedido::Oferta(tx))
            .map_err(|_| Erro::Terminou)?;
        rx.recv_timeout(Duration::from_secs(5))
            .map_err(|_| Erro::Terminou)?
    }

    /// SDP answer do emissor para a última oferta.
    pub fn aceitar_resposta(&self, sdp_answer: &str) -> Result<(), Erro> {
        if sdp_answer.len() > SDP_MAX {
            return Err(Erro::Rtc("SDP grande demais".into()));
        }
        let (tx, rx) = flume::bounded(1);
        self.pedidos
            .send(Pedido::Resposta(sdp_answer.to_string(), tx))
            .map_err(|_| Erro::Terminou)?;
        rx.recv_timeout(Duration::from_secs(5))
            .map_err(|_| Erro::Terminou)?
    }

    /// Candidato ICE (trickle) do emissor, com ou sem `a=` na frente.
    pub fn candidato_remoto(&self, candidato: &str) {
        let _ = self.pedidos.send(Pedido::Candidato(candidato.to_string()));
    }

    /// Quadros decodificados. Fila de 2: só o mais novo importa, os velhos saem.
    pub fn quadros(&self) -> flume::Receiver<QuadroVideo> {
        self.quadros.clone()
    }

    /// Eventos (um consumidor: o app).
    pub fn eventos(&self) -> flume::Receiver<EventoReceptor> {
        self.eventos.clone()
    }

    /// Candidatos locais para trickle (o `Espectador` do `bifrost-sinal` consome; o
    /// app também os vê em [`EventoReceptor::CandidatoLocal`]).
    pub fn candidatos_locais(&self) -> flume::Receiver<String> {
        self.candidatos.clone()
    }

    /// Volume das duas faixas de som (1.0 = normal; até 4.0).
    pub fn volume(&self, v: f32) {
        let v = f64::from(v.clamp(0.0, 4.0));
        for e in &self.midia.volumes {
            e.set_property("volume", v);
        }
    }

    pub fn mudo(&self, m: bool) {
        for e in &self.midia.volumes {
            e.set_property("mute", m);
        }
    }

    /// Pede quadro-chave ao emissor (PLI por RTCP, direto).
    pub fn pedir_chave(&self) {
        let _ = self.pedidos.send(Pedido::Chave);
    }

    /// Troca os servidores STUN (DNS numa thread à parte).
    pub fn definir_stun(&self, servidores: Vec<String>) {
        let tx = self.pedidos.clone();
        let familia = self.local;
        let r = std::thread::Builder::new()
            .name("bifrost-stun-dns".into())
            .spawn(
                move || match servidores.iter().find_map(|s| stun::resolver(s, familia)) {
                    Some(srv) => {
                        let _ = tx.send(Pedido::Stun(srv));
                    }
                    None => log::warn!(
                        "STUN: nenhum servidor resolveu ({servidores:?}); só candidato host"
                    ),
                },
            );
        if let Err(e) = r {
            log::warn!("STUN: não consegui criar a thread de DNS: {e}");
        }
    }

    /// ICE + DTLS prontos agora?
    pub fn conectado(&self) -> bool {
        self.comp.conectado.load(Ordering::Relaxed)
    }

    /// Quadros decodificados desde o começo.
    pub fn quadros_decodificados(&self) -> u64 {
        self.comp.quadros.load(Ordering::Relaxed)
    }

    /// Fábrica do decodificador em uso.
    pub fn decodificador(&self) -> &str {
        &self.midia.decodificador
    }

    pub fn endereco_local(&self) -> SocketAddr {
        self.local
    }

    pub fn endereco_host(&self) -> SocketAddr {
        self.host
    }

    /// Liga ou desliga o espelho de pacotes codificados (H.264/Opus) recebidos, para
    /// repassar a filhos na árvore P2P sem recodificar.
    pub fn repassar(&self, destino: Option<flume::Sender<QuadroCodificado>>) {
        *self.repasse.lock().unwrap_or_else(|e| e.into_inner()) = destino;
    }

    /// Controle para um [`crate::Transmissor`] alimentado por [`Self::repassar`]: pedidos
    /// de quadro-chave dos filhos viram PLI para o pai/emissor.
    pub fn controle(self: &Arc<Self>) -> Arc<dyn ControleCodificador> {
        Arc::new(ControleReceptor(self.clone()))
    }
}

struct ControleReceptor(Arc<Receptor>);

impl ControleCodificador for ControleReceptor {
    fn pedir_quadro_chave(&self) {
        self.0.pedir_chave();
    }

    fn definir_bitrate(&self, _kbps: u32) {}
}

impl Drop for Receptor {
    fn drop(&mut self) {
        self.parar.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[derive(Default)]
struct Stun {
    srv: Option<SocketAddr>,
    tid: Option<stun::Transacao>,
    prox: Option<Instant>,
    tentativas: u32,
    publico: Option<SocketAddr>,
}

/// Uma conexão (uma oferta).
struct Conexao {
    rtc: Rtc,
    pendente: Option<SdpPendingOffer>,
    video: Mid,
    audio: Mid,
    microfone: Mid,
    criada: Instant,
    candidatos: usize,
    esperando_chave: bool,
    ultimo_pli: Option<Instant>,
    bytes_ant: Option<(u64, Instant)>,
    quadros_ant: (u64, Instant),
}

/// Atraso de reprodução comum às faixas (ver o topo do módulo).
#[derive(Default)]
struct Sincronia {
    atraso: Option<i64>,
    transitos: VecDeque<(u64, i64)>,
    ultimo_pts: [Option<u64>; 3],
}

impl Sincronia {
    /// Devolve o instante de reprodução (monotônico) para algo capturado em `captura`
    /// que chegou em `chegada`.
    fn reproducao(&mut self, captura: i64, chegada: u64) -> i64 {
        let transito = chegada as i64 - captura;
        self.transitos.push_back((chegada, transito));
        while self
            .transitos
            .front()
            .is_some_and(|(t, _)| chegada.saturating_sub(*t) > JANELA_TRANSITO_NS)
        {
            self.transitos.pop_front();
        }
        let alvo = self
            .transitos
            .iter()
            .map(|(_, x)| *x)
            .max()
            .unwrap_or(transito)
            + MARGEM_NS;
        let d = match self.atraso {
            Some(d) if alvo <= d && d - alvo <= SALTO_NS => d - (d - alvo).min(DESCIDA_NS),
            _ => alvo,
        };
        self.atraso = Some(d);
        captura + d
    }

    /// PTS sempre crescente por faixa.
    fn crescente(&mut self, faixa: usize, pts: u64) -> u64 {
        let p = match self.ultimo_pts[faixa] {
            Some(u) if pts <= u => u + 1,
            _ => pts,
        };
        self.ultimo_pts[faixa] = Some(p);
        p
    }
}

struct Laco {
    socket: UdpSocket,
    host: SocketAddr,
    pedidos: flume::Receiver<Pedido>,
    eventos: flume::Sender<EventoReceptor>,
    candidatos: flume::Sender<String>,
    comp: Arc<Comp>,
    midia: Arc<Midia>,
    repasse: Arc<Mutex<Option<flume::Sender<QuadroCodificado>>>>,
    con: Option<Conexao>,
    stun: Stun,
    sinc: Sincronia,
}

/// Instante monotônico (ns) de um `Instant`.
fn mono_de(t: Instant, agora: Instant, agora_mono: u64) -> u64 {
    if t <= agora {
        agora_mono.saturating_sub(agora.duration_since(t).as_nanos() as u64)
    } else {
        agora_mono + t.duration_since(agora).as_nanos() as u64
    }
}

/// Instante de captura (monotônico, ns) pelo último Sender Report, se houver.
fn captura_por_sr(d: &MediaData) -> Option<i64> {
    let sr = d.last_sender_info?;
    let freq = i64::from(d.time.denom());
    if freq == 0 {
        return None;
    }
    // Diferença RTP em 32 bits (o SR traz o valor cru do cabeçalho).
    let dif = (d.time.numer() as u32).wrapping_sub(sr.rtp_time.numer() as u32) as i32;
    let dif_ns = i64::from(dif) * 1_000_000_000 / freq;
    let agora_sis = SystemTime::now();
    let agora_mono = agora_ns() as i64;
    // captura (relógio do emissor) = NTP do SR + dif; relativo a agora:
    let sr_ate_agora: i64 = match agora_sis.duration_since(sr.ntp_time) {
        Ok(x) => x.as_nanos() as i64,
        Err(e) => -(e.duration().as_nanos() as i64),
    };
    Some(agora_mono - sr_ate_agora + dif_ns)
}

impl Laco {
    fn avisar(&self, e: EventoReceptor) {
        if let Err(flume::TrySendError::Full(e)) = self.eventos.try_send(e) {
            log::debug!("receptor: fila de eventos cheia; perdido {e:?}");
        }
    }

    fn rodar(mut self, parar: &AtomicBool) -> Result<(), Erro> {
        let mut buf = vec![0u8; 2000];
        let bus = self.midia.pipeline.bus();
        while !parar.load(Ordering::Relaxed) {
            while let Ok(p) = self.pedidos.try_recv() {
                self.pedido(p);
            }
            if let Some(b) = &bus {
                while let Some(m) = b.pop() {
                    self.mensagem(&m);
                }
            }
            if self.comp.pedir_chave.swap(false, Ordering::Relaxed) {
                log::debug!("receptor: o decodificador pediu quadro-chave");
                self.pli(true);
            }

            let mut proximo = Instant::now() + Duration::from_millis(50);
            if let Some(t) = self.saida() {
                proximo = proximo.min(t);
            }
            self.vigiar();

            if self.stun.srv.is_some() {
                let prox = *self.stun.prox.get_or_insert_with(Instant::now);
                if Instant::now() >= prox {
                    self.mandar_stun();
                }
                if let Some(p) = self.stun.prox {
                    proximo = proximo.min(p);
                }
            }

            let espera = proximo
                .saturating_duration_since(Instant::now())
                .clamp(Duration::from_micros(500), Duration::from_millis(10));
            self.socket.set_read_timeout(Some(espera))?;
            buf.resize(2000, 0);
            match self.socket.recv_from(&mut buf) {
                Ok((n, origem)) => self.recebido(&buf[..n], origem),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock
                            | std::io::ErrorKind::TimedOut
                            | std::io::ErrorKind::ConnectionRefused
                            // O mesmo aviso, com o nome que o Windows dá.
                            | std::io::ErrorKind::ConnectionReset
                    ) => {}
                Err(e) => return Err(e.into()),
            }
            if let Some(c) = &mut self.con {
                if let Err(e) = c.rtc.handle_input(Input::Timeout(Instant::now())) {
                    log::debug!("receptor: timeout: {e}");
                }
            }
        }
        if let Some(c) = &mut self.con {
            c.rtc.disconnect();
        }
        Ok(())
    }

    /// Conexão morta ou que não conectou no prazo sai.
    fn vigiar(&mut self) {
        let Some(c) = &mut self.con else { return };
        if !self.comp.conectado.load(Ordering::Relaxed) && c.criada.elapsed() > PRAZO_CONECTAR {
            log::info!("receptor: não conectou em {PRAZO_CONECTAR:?}");
            c.rtc.disconnect();
        }
        if !c.rtc.is_alive() {
            self.con = None;
            self.comp.conectado.store(false, Ordering::Relaxed);
            self.avisar(EventoReceptor::Desconectado);
        }
    }

    fn pedido(&mut self, p: Pedido) {
        match p {
            Pedido::Oferta(r) => {
                let _ = r.send(self.oferta());
            }
            Pedido::Resposta(sdp, r) => {
                let res = (|| {
                    let c = self
                        .con
                        .as_mut()
                        .ok_or_else(|| Erro::Rtc("sem oferta pendente".into()))?;
                    let pend = c
                        .pendente
                        .take()
                        .ok_or_else(|| Erro::Rtc("a oferta já foi respondida".into()))?;
                    let answer = SdpAnswer::from_sdp_string(&sdp)
                        .map_err(|e| Erro::Rtc(format!("answer inválido: {e}")))?;
                    c.rtc.sdp_api().accept_answer(pend, answer)?;
                    Ok(())
                })();
                let _ = r.send(res);
            }
            Pedido::Candidato(t) => {
                let Some(c) = &mut self.con else {
                    return;
                };
                let t = t.trim();
                let t = t.strip_prefix("a=").unwrap_or(t);
                if t.is_empty() || t.len() > CANDIDATO_MAX || c.candidatos >= MAX_CANDIDATOS {
                    return;
                }
                match Candidate::from_sdp_string(t) {
                    Ok(x) => {
                        c.candidatos += 1;
                        c.rtc.add_remote_candidate(x);
                    }
                    Err(e) => log::debug!("receptor: candidato ignorado: {e}"),
                }
            }
            Pedido::Chave => self.pli(true),
            Pedido::Stun(srv) => {
                log::info!("receptor: STUN em {srv}");
                self.stun.srv = Some(srv);
                self.stun.tid = None;
                self.stun.tentativas = 0;
                self.stun.prox = Some(Instant::now());
            }
        }
    }

    fn oferta(&mut self) -> Result<String, Erro> {
        if let Some(mut antiga) = self.con.take() {
            antiga.rtc.disconnect();
            if self.comp.conectado.swap(false, Ordering::Relaxed) {
                self.avisar(EventoReceptor::Desconectado);
            }
        }
        let cfg = rtc_config(None).set_stats_interval(Some(Duration::from_secs(1)));
        let mut rtc = cfg.build(Instant::now());
        rtc.add_local_candidate(
            Candidate::host(self.host, "udp").map_err(|e| Erro::Rtc(e.to_string()))?,
        );
        if let Some(p) = self.stun.publico.filter(|p| *p != self.host) {
            if let Ok(c) = Candidate::server_reflexive(p, self.host, "udp") {
                rtc.add_local_candidate(c);
            }
        }
        let mut sdp = rtc.sdp_api();
        let video = sdp.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
        let audio = sdp.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None);
        let microfone = sdp.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None);
        let (oferta, pendente) = sdp
            .apply()
            .ok_or_else(|| Erro::Rtc("oferta vazia".into()))?;
        self.comp.primeiro.store(false, Ordering::Relaxed);
        self.sinc = Sincronia {
            ultimo_pts: self.sinc.ultimo_pts,
            ..Default::default()
        };
        self.con = Some(Conexao {
            rtc,
            pendente: Some(pendente),
            video,
            audio,
            microfone,
            criada: Instant::now(),
            candidatos: 0,
            esperando_chave: true,
            ultimo_pli: None,
            bytes_ant: None,
            quadros_ant: (self.comp.quadros.load(Ordering::Relaxed), Instant::now()),
        });
        Ok(oferta.to_sdp_string())
    }

    /// Esvazia a saída do `Rtc` até o próximo timeout.
    fn saida(&mut self) -> Option<Instant> {
        loop {
            let c = self.con.as_mut()?;
            if !c.rtc.is_alive() {
                return None;
            }
            match c.rtc.poll_output() {
                Ok(Output::Timeout(t)) => {
                    let agora = Instant::now();
                    if t <= agora {
                        if let Err(e) = c.rtc.handle_input(Input::Timeout(agora)) {
                            log::debug!("receptor: timeout: {e}");
                            return Some(agora + Duration::from_millis(1));
                        }
                        continue;
                    }
                    return Some(t);
                }
                Ok(Output::Transmit(t)) => {
                    let _ = self.socket.send_to(&t.contents, t.destination);
                }
                Ok(Output::Event(ev)) => self.evento(ev),
                Err(e) => {
                    log::warn!("receptor: {e}");
                    c.rtc.disconnect();
                }
            }
        }
    }

    fn evento(&mut self, ev: Event) {
        match ev {
            Event::Connected => {
                log::info!("receptor conectado");
                self.comp.conectado.store(true, Ordering::Relaxed);
                self.avisar(EventoReceptor::Conectado);
                self.pli(true);
            }
            Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                log::info!("receptor: ICE desconectou");
                if let Some(c) = &mut self.con {
                    c.rtc.disconnect();
                }
            }
            Event::MediaData(d) => self.midia_chegou(d),
            Event::PeerStats(s) => {
                let Some(c) = &mut self.con else { return };
                let agora = Instant::now();
                let kbps = match c.bytes_ant {
                    Some((b, t)) => {
                        let dt = s.timestamp.saturating_duration_since(t).as_secs_f64();
                        if dt > 0.0 {
                            (s.peer_bytes_rx.saturating_sub(b) as f64 * 8.0 / dt / 1000.0) as u32
                        } else {
                            0
                        }
                    }
                    None => 0,
                };
                c.bytes_ant = Some((s.peer_bytes_rx, s.timestamp));
                let q = self.comp.quadros.load(Ordering::Relaxed);
                let (q0, t0) = c.quadros_ant;
                let dt = agora.saturating_duration_since(t0).as_secs_f32();
                let fps = if dt > 0.0 {
                    q.saturating_sub(q0) as f32 / dt
                } else {
                    0.0
                };
                c.quadros_ant = (q, agora);
                let n = self.comp.atraso_n.swap(0, Ordering::Relaxed);
                let soma = self.comp.atraso_soma.swap(0, Ordering::Relaxed);
                let atraso_ms = (n > 0).then_some(soma as f32 / n as f32 / 1e6);
                let rtt = s
                    .rtt
                    .or_else(|| {
                        s.selected_candidate_pair
                            .as_ref()
                            .and_then(|p| p.current_round_trip_time)
                    })
                    .map(|d| d.as_secs_f32() * 1000.0);
                let r = self.comp.resolucao.load(Ordering::Relaxed);
                log::debug!(
                    "receptor: {fps:.0} qps, {kbps} kbit/s, captura até a tela {atraso_ms:?} ms, \
                     espera {:?} ms, perda {:?}",
                    self.sinc.atraso.map(|d| d / 1_000_000),
                    s.ingress_loss_fraction
                );
                self.avisar(EventoReceptor::Estatistica(EstatisticaReceptor {
                    fps,
                    kbps,
                    rtt_ms: rtt,
                    perda_pct: s
                        .ingress_loss_fraction
                        .map(|f| (f * 100.0).clamp(0.0, 100.0)),
                    atraso_ms,
                    decodificador: self.midia.decodificador.clone(),
                    resolucao: ((r >> 32) as u32, r as u32),
                }));
            }
            _ => {}
        }
    }

    /// PLI no vídeo (com limite de taxa, a menos que `forcar`... ainda limitado a 300 ms).
    fn pli(&mut self, forcar: bool) {
        let Some(c) = &mut self.con else { return };
        if !self.comp.conectado.load(Ordering::Relaxed) {
            return;
        }
        let agora = Instant::now();
        if !forcar && !c.esperando_chave {
            return;
        }
        if c.ultimo_pli
            .is_some_and(|t| agora.saturating_duration_since(t) < PLI_MIN)
        {
            return;
        }
        c.ultimo_pli = Some(agora);
        if let Some(mut w) = c.rtc.writer(c.video) {
            if let Err(e) = w.request_keyframe(None, KeyframeRequestKind::Pli) {
                log::debug!("receptor: PLI não foi: {e}");
            } else {
                log::debug!("receptor: PLI");
            }
        }
    }

    fn midia_chegou(&mut self, d: MediaData) {
        let Some(c) = &mut self.con else { return };
        let agora = Instant::now();
        let agora_mono = agora_ns();
        let chegada = mono_de(d.network_time, agora, agora_mono);
        let captura = captura_por_sr(&d).unwrap_or(chegada as i64);
        let faixa = if d.mid == c.video {
            0
        } else if d.mid == c.audio {
            1
        } else if d.mid == c.microfone {
            2
        } else {
            return;
        };
        let chave = if faixa == 0 {
            let chave = h264::tipos(&d.data).contains(&h264::NAL_IDR);
            if !d.contiguous && !chave && !c.esperando_chave {
                log::debug!("receptor: vídeo fora de sequência; esperando quadro-chave");
                c.esperando_chave = true;
            }
            if c.esperando_chave {
                if !chave {
                    self.pli(false);
                    return;
                }
                c.esperando_chave = false;
            }
            chave
        } else {
            true
        };
        // Espelho para a árvore P2P: repassa os pacotes codificados sem decodificar.
        if let Ok(guard) = self.repasse.lock() {
            if let Some(tx) = guard.as_ref() {
                let tipo = match faixa {
                    0 => TipoMidia::Video,
                    1 => TipoMidia::Audio,
                    _ => TipoMidia::Microfone,
                };
                let duracao_ns = if faixa != 0 {
                    opus::duracao_pacote_us(&d.data).map(|us| u64::from(us) * 1000)
                } else {
                    None
                };
                let _ = tx.try_send(QuadroCodificado {
                    tipo,
                    dados: Arc::<[u8]>::from(&d.data[..]),
                    pts_ns: captura.max(0) as u64,
                    duracao_ns,
                    chave,
                });
            }
        }
        let reproducao = self.sinc.reproducao(captura, chegada);
        let Some(pts) = self.midia.tempo_execucao(reproducao) else {
            log::debug!("receptor: quadro antes do começo da pipeline; descartado");
            return;
        };
        // Som que cai antes do que já foi tocado (salto de volta ao vivo): fica de fora. O
        // vídeo não pode pular quadros (são a referência dos próximos): passa correndo.
        if faixa != 0 && self.sinc.ultimo_pts[faixa].is_some_and(|u| pts <= u) {
            return;
        }
        let pts = self.sinc.crescente(faixa, pts);
        let mut b = gst::Buffer::from_slice(d.data.clone());
        if let Some(bm) = b.get_mut() {
            bm.set_pts(gst::ClockTime::from_nseconds(pts));
            if faixa != 0 {
                if let Some(us) = opus::duracao_pacote_us(&d.data) {
                    bm.set_duration(gst::ClockTime::from_useconds(us as u64));
                }
            }
        }
        let src = match faixa {
            0 => {
                let mut cap = self
                    .midia
                    .capturas
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                cap.push_back((pts, captura.max(0) as u64));
                while cap.len() > 120 {
                    cap.pop_front();
                }
                &self.midia.video
            }
            1 => &self.midia.audio[0],
            _ => &self.midia.audio[1],
        };
        if let Err(e) = src.push_buffer(b) {
            log::debug!("receptor: appsrc recusou: {e:?}");
        }
    }

    fn mensagem(&mut self, m: &gst::Message) {
        match m.view() {
            gst::MessageView::Element(e) => {
                let Some(s) = e.structure() else { return };
                if s.name() != "level" {
                    return;
                }
                // `peak` em dB por canal; vira 0..1.
                let Ok(picos) = s.get::<gst::glib::ValueArray>("peak") else {
                    return;
                };
                let db = picos
                    .iter()
                    .filter_map(|v| v.get::<f64>().ok())
                    .fold(f64::NEG_INFINITY, f64::max);
                let nivel = if db.is_finite() {
                    10f64.powf(db / 20.0).clamp(0.0, 1.0) as f32
                } else {
                    0.0
                };
                self.avisar(EventoReceptor::NivelAudio(nivel));
            }
            gst::MessageView::Warning(w) => {
                log::debug!("receptor: aviso do GStreamer: {}", w.error());
                self.pli(true);
            }
            gst::MessageView::Error(e) => {
                log::warn!(
                    "receptor: erro do GStreamer em {}: {} ({:?})",
                    m.src()
                        .map(|s| s.path_string().to_string())
                        .unwrap_or_default(),
                    e.error(),
                    e.debug()
                );
                self.pli(true);
            }
            _ => {}
        }
    }

    fn mandar_stun(&mut self) {
        let Some(srv) = self.stun.srv else { return };
        let (tid, pedido) = stun::pedido_binding();
        self.stun.tid = Some(tid);
        self.stun.tentativas += 1;
        let agora = Instant::now();
        self.stun.prox = Some(if self.stun.publico.is_none() && self.stun.tentativas < 8 {
            agora
                + (Duration::from_millis(500) * 2u32.pow(self.stun.tentativas - 1))
                    .min(Duration::from_secs(4))
        } else {
            agora + Duration::from_secs(25)
        });
        if let Err(e) = self.socket.send_to(&pedido, srv) {
            log::debug!("receptor: STUN não foi: {e}");
        }
    }

    fn recebido(&mut self, pacote: &[u8], origem: SocketAddr) {
        if let (Some(srv), Some(tid)) = (self.stun.srv, self.stun.tid) {
            if origem == srv && stun::eh_resposta_de(pacote, &tid) {
                self.stun.tid = None;
                self.stun.tentativas = 0;
                self.stun.prox = Some(Instant::now() + Duration::from_secs(25));
                if let Some(novo) = stun::ler_resposta(pacote, &tid) {
                    self.srflx(novo);
                }
                return;
            }
        }
        let Some(c) = &mut self.con else { return };
        let Ok(conteudo) = pacote.try_into() else {
            return;
        };
        let entrada = Input::Receive(
            Instant::now(),
            Receive {
                proto: Protocol::Udp,
                source: origem,
                destination: self.host,
                contents: conteudo,
            },
        );
        if c.rtc.accepts(&entrada) {
            if let Err(e) = c.rtc.handle_input(entrada) {
                log::debug!("receptor: entrada: {e}");
            }
        }
    }

    fn srflx(&mut self, novo: SocketAddr) {
        if self.stun.publico == Some(novo) {
            return;
        }
        log::info!("receptor: endereço público {novo}");
        self.stun.publico = Some(novo);
        if novo == self.host {
            return;
        }
        let Some(c) = &mut self.con else { return };
        if let Ok(cand) = Candidate::server_reflexive(novo, self.host, "udp") {
            let texto = cand.to_sdp_string();
            if c.rtc.add_local_candidate(cand).is_some() {
                let _ = self.candidatos.send(texto.clone());
                self.avisar(EventoReceptor::CandidatoLocal(texto));
            }
        }
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn sincronia_sobe_na_hora_e_desce_devagar() {
        let mut s = Sincronia::default();
        let base = 10_000_000_000u64;
        // Trânsito de 3 ms.
        let r = s.reproducao(base as i64, base + 3_000_000);
        assert_eq!(r, base as i64 + 3_000_000 + MARGEM_NS);
        // Pico de 40 ms: sobe na hora.
        let r = s.reproducao(base as i64 + 10_000_000, base + 50_000_000);
        assert_eq!(r - (base as i64 + 10_000_000), 40_000_000 + MARGEM_NS);
        // 3 s depois (fora da janela), trânsito volta a 3 ms: desce só 0,05 ms.
        let t = base + 3_000_000_000;
        let r = s.reproducao(t as i64, t + 3_000_000);
        assert_eq!(r - t as i64, 40_000_000 + MARGEM_NS - DESCIDA_NS);
        // Travada de 5 s: o atraso sobe junto; passada a janela, volta ao vivo de uma vez.
        let t = base + 10_000_000_000;
        let r = s.reproducao(t as i64, t + 5_000_000_000);
        assert_eq!(r - t as i64, 5_000_000_000 + MARGEM_NS);
        let t = base + 20_000_000_000;
        let r = s.reproducao(t as i64, t + 3_000_000);
        assert_eq!(r - t as i64, 3_000_000 + MARGEM_NS);
        assert_eq!(s.crescente(0, 10), 10);
        assert_eq!(s.crescente(0, 5), 11);
    }

    #[test]
    fn decodificador_de_software_funciona() {
        crate::iniciar_gst().unwrap();
        // avdec_h264 (gst-libav) existe em qualquer máquina com o pacote de plugins;
        // se faltar, ao menos um da lista precisa funcionar.
        assert!(
            melhor_decodificador().is_some(),
            "nenhum decodificador H.264"
        );
        assert!(!testar_decodificador("nao_existe_dec"));
        assert!(!testar_decodificador("x ! fakesink"));
    }
}
