//! A pipeline GStreamer de envio: vídeo → H.264, áudio (e microfone) → Opus.
//!
//! ```text
//! vídeo:  <fonte> ─(filtro: iguais/limite de fps)→ <conversão> → <codificador> → h264parse
//!                  → video/x-h264,stream-format=byte-stream,alignment=au → appsink
//! áudio:  appsrc (blocos do bifrost-audio) | audiotestsrc → audioconvert → audioresample
//!                  → opusenc (10 ms, FEC, 128 kbit/s) → appsink
//! ```
//!
//! Relógio: a pipeline usa o `GstSystemClock` monotônico; carimbo de saída = `base_time
//! + PTS` = instante de captura em `CLOCK_MONOTONIC`, a mesma base dos blocos de áudio.
//!
//! Captura sem timer: `pipewiresrc` e `v4l2src` soltam um buffer quando o PipeWire/driver
//! entrega um quadro; nada aqui depende do estado da janela do app.

#[cfg(unix)]
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app as gst_app;

use bifrost_audio::BlocoAudio;

use crate::codificador::{self, definir, Codificador};
use crate::{ControleCodificador, Erro, QuadroCodificado, TipoMidia};

/// De onde vem o vídeo.
#[derive(Debug)]
pub enum FonteVideo {
    /// `videotestsrc` ao vivo (para testes). `padrao` é o nick do GStreamer
    /// (`ball` muda todo quadro; `blue`/`white` são parados — o `smpte` tem um trecho de
    /// ruído que muda a cada quadro).
    Teste {
        largura: u32,
        altura: u32,
        fps: u32,
        padrao: String,
    },
    /// Nó do PipeWire vindo do portal (tela ou câmera). O `fd` fica com a pipeline.
    #[cfg(unix)]
    PipeWire { fd: OwnedFd, no: u32 },
    /// Câmera V4L2 (`/dev/videoN`).
    V4l2 { dispositivo: String },
}

/// De onde vem o áudio.
#[derive(Debug)]
pub enum FonteAudio {
    /// Senoide de teste (`audiotestsrc`).
    Teste { frequencia: f64 },
    /// Blocos de 10 ms do `bifrost-audio`.
    Blocos(flume::Receiver<BlocoAudio>),
}

/// Configuração da pipeline.
#[derive(Debug)]
pub struct ConfigPipeline {
    pub video: Option<FonteVideo>,
    pub audio: Option<FonteAudio>,
    pub microfone: Option<FonteAudio>,
    /// `None` = escolhe o melhor que funcionar.
    pub codificador: Option<Codificador>,
    pub bitrate_kbps: u32,
    /// Quadros entre quadros-chave automáticos (GOP longo; o resto é sob pedido).
    pub gop: u32,
    pub opus_kbps: u32,
    /// Limite de fps (quadros mais rápidos que isso são descartados antes do codificador).
    pub fps_max: u32,
    /// Descartar quadros idênticos (memória comum).
    pub deduplicar: bool,
    /// Intervalo do "nada mudou" (ms): mesmo sem mudança, passa um quadro a cada tanto.
    pub manter_vivo: u32,
    /// Deixar o `pipewiresrc` negociar DMA-BUF (sem cópia) quando o codificador aceita.
    /// `false` força memória comum (reserva se a negociação DMA-BUF falhar no driver).
    pub dmabuf: bool,
}

impl Default for ConfigPipeline {
    fn default() -> Self {
        Self {
            video: None,
            audio: None,
            microfone: None,
            codificador: None,
            bitrate_kbps: 6000,
            gop: 600,
            opus_kbps: 128,
            fps_max: 60,
            deduplicar: true,
            manter_vivo: 1000,
            dmabuf: true,
        }
    }
}

/// Contadores da pipeline.
#[derive(Debug, Default)]
pub struct Estatisticas {
    pub quadros_video: AtomicU64,
    pub bytes_video: AtomicU64,
    pub quadros_chave: AtomicU64,
    pub pacotes_audio: AtomicU64,
    /// Quadros descartados por serem iguais ao anterior.
    pub iguais_descartados: AtomicU64,
    /// Quadros descartados pelo limite de fps.
    pub excesso_fps_descartados: AtomicU64,
}

/// Filtro antes do codificador: descarta quadros iguais e acima do limite de fps.
///
/// Iguais: hash xxh3 do quadro inteiro em memória comum (≈0,5 ms para 1080p). Em DMA-BUF
/// não compara (seria preciso ler da GPU); confia no dano do compositor.
#[derive(Debug)]
pub struct Deduplicador {
    pub deduplicar: bool,
    pub intervalo_min_ns: u64,
    pub manter_vivo_ns: u64,
    ultimo_hash: Option<u64>,
    ultimo_pts: Option<u64>,
}

/// Decisão do filtro para um quadro.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decisao {
    Passa,
    Igual,
    ExcessoFps,
}

impl Deduplicador {
    pub fn new(deduplicar: bool, fps_max: u32, manter_vivo_ms: u32) -> Self {
        Self {
            deduplicar,
            // 10 % de folga para tremido de quem entrega no limite exato.
            intervalo_min_ns: if fps_max == 0 {
                0
            } else {
                900_000_000 / fps_max as u64
            },
            manter_vivo_ns: manter_vivo_ms as u64 * 1_000_000,
            ultimo_hash: None,
            ultimo_pts: None,
        }
    }

    /// `hash` = `None` quando não dá para comparar (DMA-BUF).
    pub fn decidir(&mut self, pts_ns: u64, hash: Option<u64>) -> Decisao {
        if let Some(ult) = self.ultimo_pts {
            let dt = pts_ns.saturating_sub(ult);
            if dt < self.intervalo_min_ns {
                return Decisao::ExcessoFps;
            }
            if self.deduplicar
                && hash.is_some()
                && hash == self.ultimo_hash
                && dt < self.manter_vivo_ns
            {
                return Decisao::Igual;
            }
        }
        self.ultimo_pts = Some(pts_ns);
        self.ultimo_hash = hash;
        Decisao::Passa
    }
}

struct Interno {
    pipeline: gst::Pipeline,
    codificador: Option<(Codificador, gst::Element)>,
    ultimo_pedido_chave: Mutex<Option<std::time::Instant>>,
}

impl ControleCodificador for Interno {
    fn pedir_quadro_chave(&self) {
        let Some((_, enc)) = &self.codificador else {
            return;
        };
        // No máximo um pedido a cada 250 ms (vários espectadores pedindo ao mesmo tempo
        // viram um IDR só).
        {
            let mut ult = self
                .ultimo_pedido_chave
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let agora = std::time::Instant::now();
            if ult.is_some_and(|t| agora.duration_since(t) < std::time::Duration::from_millis(250))
            {
                return;
            }
            *ult = Some(agora);
        }
        let ev = gstreamer_video::UpstreamForceKeyUnitEvent::builder()
            .all_headers(true)
            .build();
        if let Some(pad) = enc.static_pad("src") {
            if !pad.send_event(ev) {
                log::debug!("codificador recusou o pedido de quadro-chave");
            }
        }
    }

    fn definir_bitrate(&self, kbps: u32) {
        if let Some((c, enc)) = &self.codificador {
            if !c.definir_bitrate(enc, kbps) {
                log::debug!("{} não aceitou bitrate {kbps}", c.fabrica());
            }
        }
    }
}

/// Pipeline rodando. Soltar = parar.
pub struct Pipeline {
    interno: Arc<Interno>,
    pub estatisticas: Arc<Estatisticas>,
    parar: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    erro: Arc<Mutex<Option<String>>>,
    #[cfg(unix)]
    _fd: Option<OwnedFd>,
}

fn fabrica_existe(nome: &str) -> bool {
    gst::ElementFactory::find(nome).is_some()
}

fn ramo_opus(nome: &str, kbps: u32) -> String {
    // frame-size=10 ms; FEC dentro da banda + perda esperada de 10 % (o FEC do Opus
    // só age nos modos SILK/híbrido; em CELT puro de alta taxa ele não tem efeito).
    format!(
        "audioconvert ! audioresample ! audio/x-raw,rate=48000,channels=2 ! \
         opusenc name=opus_{nome} bitrate={} frame-size=10 inband-fec=true packet-loss-percentage=10 \
         audio-type=generic ! appsink name=saida_{nome} sync=false emit-signals=false enable-last-sample=false",
        kbps * 1000
    )
}

fn fonte_audio_desc(nome: &str, f: &FonteAudio) -> String {
    match f {
        FonteAudio::Teste { frequencia } => format!(
            "audiotestsrc name=fonte_{nome} is-live=true wave=sine freq={frequencia} volume=0.3 samplesperbuffer=480 ! \
             audio/x-raw,format=F32LE,rate=48000,channels=2,layout=interleaved"
        ),
        FonteAudio::Blocos(_) => format!(
            "appsrc name=fonte_{nome} format=time is-live=true do-timestamp=false block=false \
             caps=audio/x-raw,format=F32LE,rate=48000,channels=2,layout=interleaved"
        ),
    }
}

impl Pipeline {
    /// Monta e inicia a pipeline. Os quadros codificados saem pelo `Receiver`.
    pub fn iniciar(cfg: ConfigPipeline) -> Result<(Self, flume::Receiver<QuadroCodificado>), Erro> {
        crate::iniciar_gst()?;
        let mut partes = Vec::new();
        let mut cod_escolhido = None;
        #[cfg(unix)]
        let mut fd_guardado = None;

        if let Some(v) = &cfg.video {
            let cod = codificador::escolher(cfg.codificador).ok_or(Erro::SemCodificador)?;
            log::info!("codificador escolhido: {}", cod.fabrica());
            cod_escolhido = Some(cod);
            let fonte = match v {
                FonteVideo::Teste {
                    largura,
                    altura,
                    fps,
                    padrao,
                } => format!(
                    "videotestsrc name=fonte_video is-live=true pattern={padrao} ! \
                     video/x-raw,width={largura},height={altura},framerate={fps}/1"
                ),
                // Sem DMA-BUF: o filtro `video/x-raw` (sem "memory:DMABuf") força memória comum.
                #[cfg(unix)]
                FonteVideo::PipeWire { .. } if cfg.dmabuf => "pipewiresrc name=fonte_video".into(),
                #[cfg(unix)]
                FonteVideo::PipeWire { .. } => "pipewiresrc name=fonte_video ! video/x-raw".into(),
                FonteVideo::V4l2 { dispositivo } => {
                    format!("v4l2src name=fonte_video device=\"{dispositivo}\" ! videoconvert")
                }
            };
            partes.push(format!(
                "{fonte} ! identity name=filtro_video silent=true ! queue max-size-buffers=2 leaky=downstream ! {} ! \
                 {} name=codificador ! h264parse config-interval=-1 ! \
                 video/x-h264,stream-format=byte-stream,alignment=au ! \
                 appsink name=saida_video sync=false emit-signals=false enable-last-sample=false max-buffers=8 drop=false",
                cod.conversao(),
                cod.fabrica()
            ));
        }
        if let Some(a) = &cfg.audio {
            partes.push(format!(
                "{} ! {}",
                fonte_audio_desc("audio", a),
                ramo_opus("audio", cfg.opus_kbps)
            ));
        }
        if let Some(m) = &cfg.microfone {
            partes.push(format!(
                "{} ! {}",
                fonte_audio_desc("mic", m),
                ramo_opus("mic", cfg.opus_kbps.min(64))
            ));
        }
        if partes.is_empty() {
            return Err(Erro::Gst("pipeline sem fontes".into()));
        }
        if !fabrica_existe("opusenc") && (cfg.audio.is_some() || cfg.microfone.is_some()) {
            return Err(Erro::Gst(
                "falta o elemento opusenc (gst-plugins-base)".into(),
            ));
        }

        let desc = partes.join("  ");
        log::debug!("pipeline: {desc}");
        let pipeline = gst::parse::launch(&desc)?
            .downcast::<gst::Pipeline>()
            .map_err(|_| Erro::Gst("a descrição não virou Pipeline".into()))?;
        pipeline.use_clock(Some(&gst::SystemClock::obtain()));

        let estat = Arc::new(Estatisticas::default());
        let (tx, rx) = flume::bounded::<QuadroCodificado>(1024);

        // Vídeo: configura fonte, codificador e o filtro.
        let mut enc = None;
        if let (Some(v), Some(cod)) = (cfg.video, cod_escolhido) {
            let el = pipeline
                .by_name("codificador")
                .ok_or_else(|| Erro::Gst("sem codificador".into()))?;
            cod.configurar(&el, cfg.bitrate_kbps, cfg.gop);
            enc = Some((cod, el));

            #[cfg(unix)]
            if let FonteVideo::PipeWire { fd, no } = v {
                let src = pipeline
                    .by_name("fonte_video")
                    .ok_or_else(|| Erro::Gst("sem pipewiresrc".into()))?;
                if !definir(&src, "fd", &fd.as_raw_fd().to_string()) {
                    return Err(Erro::Gst("pipewiresrc não aceitou o fd do portal".into()));
                }
                // `path` (id do nó) é o que funciona com o remote do portal.
                if !definir(&src, "path", &no.to_string()) {
                    definir(&src, "target-object", &no.to_string());
                }
                definir(&src, "always-copy", "false");
                // Reenvia o último quadro se o compositor ficar quieto (o "nada mudou").
                definir(&src, "keepalive-time", &cfg.manter_vivo.to_string());
                fd_guardado = Some(fd);
            }

            let filtro = pipeline
                .by_name("filtro_video")
                .ok_or_else(|| Erro::Gst("sem filtro".into()))?;
            let pad = filtro
                .static_pad("sink")
                .ok_or_else(|| Erro::Gst("filtro sem pad".into()))?;
            let dedup = Mutex::new(Deduplicador::new(
                cfg.deduplicar,
                cfg.fps_max,
                cfg.manter_vivo,
            ));
            let e = estat.clone();
            let primeiro = AtomicBool::new(true);
            pad.add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
                let Some(buf) = info.buffer() else {
                    return gst::PadProbeReturn::Ok;
                };
                if primeiro.swap(false, Ordering::Relaxed) {
                    // Mostra se a fonte negociou DMA-BUF (memory:DMABuf) ou memória comum.
                    log::info!(
                        "vídeo da fonte: {}",
                        pad.current_caps()
                            .map(|c| c.to_string())
                            .unwrap_or_default()
                    );
                }
                let pts = buf.pts().map(|t| t.nseconds()).unwrap_or(0);
                // DMA-BUF não é comparado (ler da GPU custaria mais que codificar).
                let memoria_comum = !pad
                    .current_caps()
                    .and_then(|c| c.features(0).map(|f| f.contains("memory:DMABuf")))
                    .unwrap_or(false);
                let precisa_hash = memoria_comum && dedup.lock().is_ok_and(|d| d.deduplicar);
                let hash = if precisa_hash {
                    buf.map_readable()
                        .ok()
                        .map(|m| xxhash_rust::xxh3::xxh3_64(m.as_slice()))
                } else {
                    None
                };
                let decisao = dedup
                    .lock()
                    .map(|mut d| d.decidir(pts, hash))
                    .unwrap_or(Decisao::Passa);
                match decisao {
                    Decisao::Passa => gst::PadProbeReturn::Ok,
                    Decisao::Igual => {
                        e.iguais_descartados.fetch_add(1, Ordering::Relaxed);
                        gst::PadProbeReturn::Drop
                    }
                    Decisao::ExcessoFps => {
                        e.excesso_fps_descartados.fetch_add(1, Ordering::Relaxed);
                        gst::PadProbeReturn::Drop
                    }
                }
            });

            ligar_appsink(
                &pipeline,
                "saida_video",
                TipoMidia::Video,
                tx.clone(),
                estat.clone(),
            )?;
        }

        let parar = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();
        for (nome, tipo, fonte) in [
            ("audio", TipoMidia::Audio, cfg.audio),
            ("mic", TipoMidia::Microfone, cfg.microfone),
        ] {
            let Some(fonte) = fonte else { continue };
            ligar_appsink(
                &pipeline,
                &format!("saida_{nome}"),
                tipo,
                tx.clone(),
                estat.clone(),
            )?;
            if let FonteAudio::Blocos(blocos) = fonte {
                let src = pipeline
                    .by_name(&format!("fonte_{nome}"))
                    .and_then(|e| e.downcast::<gst_app::AppSrc>().ok())
                    .ok_or_else(|| Erro::Gst("sem appsrc".into()))?;
                // Fila curta: atraso de áudio acumulado é pior que um bloco perdido.
                src.set_property("max-bytes", 480u64 * 8 * 10);
                definir(&src, "leaky-type", "downstream");
                let p = pipeline.clone();
                let parar_c = parar.clone();
                threads.push(
                    std::thread::Builder::new()
                        .name(format!("bifrost-appsrc-{nome}"))
                        .spawn(move || alimentar_audio(&p, &src, &blocos, &parar_c))?,
                );
            }
        }

        let erro = Arc::new(Mutex::new(None));
        let bus = pipeline.bus().ok_or_else(|| Erro::Gst("sem bus".into()))?;
        {
            let parar_c = parar.clone();
            let erro_c = erro.clone();
            threads.push(
                std::thread::Builder::new()
                    .name("bifrost-gst-bus".into())
                    .spawn(move || {
                        while !parar_c.load(Ordering::Relaxed) {
                            let Some(msg) = bus.timed_pop_filtered(
                                gst::ClockTime::from_mseconds(100),
                                &[
                                    gst::MessageType::Error,
                                    gst::MessageType::Warning,
                                    gst::MessageType::Eos,
                                ],
                            ) else {
                                continue;
                            };
                            match msg.view() {
                                gst::MessageView::Error(e) => {
                                    let texto = format!(
                                        "{}: {} ({:?})",
                                        msg.src()
                                            .map(|s| s.path_string().to_string())
                                            .unwrap_or_default(),
                                        e.error(),
                                        e.debug()
                                    );
                                    log::error!("pipeline: {texto}");
                                    *erro_c.lock().unwrap_or_else(|e| e.into_inner()) = Some(texto);
                                }
                                gst::MessageView::Warning(w) => {
                                    log::warn!("pipeline: {}", w.error())
                                }
                                gst::MessageView::Eos(_) => log::info!("pipeline: fim do fluxo"),
                                _ => {}
                            }
                        }
                    })?,
            );
        }

        pipeline
            .set_state(gst::State::Playing)
            .map_err(|e| Erro::Gst(format!("não foi para PLAYING: {e}")))?;

        let interno = Arc::new(Interno {
            pipeline,
            codificador: enc,
            ultimo_pedido_chave: Mutex::new(None),
        });
        Ok((
            Self {
                interno,
                estatisticas: estat,
                parar,
                threads,
                erro,
                #[cfg(unix)]
                _fd: fd_guardado,
            },
            rx,
        ))
    }

    /// Controle (quadro-chave, bitrate) para o envio.
    pub fn controle(&self) -> Arc<dyn ControleCodificador> {
        self.interno.clone()
    }

    /// Codificador de vídeo em uso.
    pub fn codificador(&self) -> Option<Codificador> {
        self.interno.codificador.as_ref().map(|(c, _)| *c)
    }

    /// Último erro da pipeline, se houve.
    pub fn erro(&self) -> Option<String> {
        self.erro.lock().ok().and_then(|e| e.clone())
    }

    pub fn pedir_quadro_chave(&self) {
        self.interno.pedir_quadro_chave();
    }

    pub fn definir_bitrate(&self, kbps: u32) {
        self.interno.definir_bitrate(kbps);
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        self.parar.store(true, Ordering::Relaxed);
        let _ = self.interno.pipeline.set_state(gst::State::Null);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

fn ligar_appsink(
    pipeline: &gst::Pipeline,
    nome: &str,
    tipo: TipoMidia,
    tx: flume::Sender<QuadroCodificado>,
    estat: Arc<Estatisticas>,
) -> Result<(), Erro> {
    let sink = pipeline
        .by_name(nome)
        .and_then(|e| e.downcast::<gst_app::AppSink>().ok())
        .ok_or_else(|| Erro::Gst(format!("sem {nome}")))?;
    let p = pipeline.downgrade();
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |s| {
                let amostra = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let Some(buf) = amostra.buffer() else {
                    return Ok(gst::FlowSuccess::Ok);
                };
                let Ok(mapa) = buf.map_readable() else {
                    return Ok(gst::FlowSuccess::Ok);
                };
                let base = p
                    .upgrade()
                    .and_then(|p| p.base_time())
                    .map(|t| t.nseconds())
                    .unwrap_or(0);
                // PTS → tempo de execução pelo segmento (os codificadores deslocam o PTS em
                // 1000 h para não ter DTS negativo; o segmento desfaz isso).
                let rodando = amostra
                    .segment()
                    .and_then(|s| s.downcast_ref::<gst::ClockTime>())
                    .zip(buf.pts())
                    .and_then(|(s, pts)| s.to_running_time(pts))
                    .or(buf.pts())
                    .map(|t| t.nseconds())
                    .unwrap_or(0);
                let pts_ns = base + rodando;
                let chave = !buf.flags().contains(gst::BufferFlags::DELTA_UNIT);
                match tipo {
                    TipoMidia::Video => {
                        estat.quadros_video.fetch_add(1, Ordering::Relaxed);
                        estat
                            .bytes_video
                            .fetch_add(mapa.len() as u64, Ordering::Relaxed);
                        if chave {
                            estat.quadros_chave.fetch_add(1, Ordering::Relaxed);
                        }
                    }
                    _ => {
                        estat.pacotes_audio.fetch_add(1, Ordering::Relaxed);
                    }
                }
                let q = QuadroCodificado {
                    tipo,
                    dados: Arc::from(mapa.as_slice()),
                    pts_ns,
                    duracao_ns: buf.duration().map(|d| d.nseconds()),
                    chave,
                };
                // Ninguém consumindo (fila cheia): descarta em vez de travar a pipeline.
                let _ = tx.try_send(q);
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    Ok(())
}

/// Empurra os blocos do bifrost-audio no appsrc com o PTS certo (instante de captura
/// menos o `base_time` da pipeline = tempo de execução).
fn alimentar_audio(
    p: &gst::Pipeline,
    src: &gst_app::AppSrc,
    blocos: &flume::Receiver<BlocoAudio>,
    parar: &AtomicBool,
) {
    while !parar.load(Ordering::Relaxed) {
        let bloco = match blocos.recv_timeout(std::time::Duration::from_millis(100)) {
            Ok(b) => b,
            Err(flume::RecvTimeoutError::Timeout) => continue,
            Err(flume::RecvTimeoutError::Disconnected) => break,
        };
        let Some(base) = p.base_time().map(|t| t.nseconds()) else {
            continue;
        };
        if bloco.ts_ns < base {
            continue;
        }
        let mut bytes = Vec::with_capacity(bloco.amostras.len() * 4);
        for a in &bloco.amostras {
            bytes.extend_from_slice(&a.to_le_bytes());
        }
        let mut buf = gst::Buffer::from_mut_slice(bytes);
        {
            let b = buf.get_mut().expect("buffer recém-criado é único");
            b.set_pts(gst::ClockTime::from_nseconds(bloco.ts_ns - base));
            b.set_duration(gst::ClockTime::from_nseconds(
                bifrost_audio::DURACAO_BLOCO_NS,
            ));
            if bloco.descontinuidade {
                b.set_flags(gst::BufferFlags::DISCONT);
            }
        }
        if src.push_buffer(buf).is_err() {
            break;
        }
    }
    let _ = src.end_of_stream();
}

#[cfg(test)]
mod testes {
    use super::*;

    const MS: u64 = 1_000_000;

    #[test]
    fn deduplicador() {
        let mut d = Deduplicador::new(true, 60, 1000);
        assert_eq!(d.decidir(0, Some(1)), Decisao::Passa);
        // Rápido demais para 60 fps.
        assert_eq!(d.decidir(5 * MS, Some(2)), Decisao::ExcessoFps);
        // Igual: descarta até dar 1 s.
        assert_eq!(d.decidir(17 * MS, Some(1)), Decisao::Igual);
        assert_eq!(d.decidir(500 * MS, Some(1)), Decisao::Igual);
        assert_eq!(d.decidir(1001 * MS, Some(1)), Decisao::Passa);
        // Mudou: passa.
        assert_eq!(d.decidir(1020 * MS, Some(9)), Decisao::Passa);
        // DMA-BUF (sem hash): só o limite de fps.
        assert_eq!(d.decidir(1040 * MS, None), Decisao::Passa);
        assert_eq!(d.decidir(1060 * MS, None), Decisao::Passa);
    }
}
