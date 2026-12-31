//! A pipeline GStreamer de envio: vídeo → H.264, áudio (e microfone) → Opus.
//!
//! ```text
//! vídeo:  <fonte> ─(filtro: iguais/limite de fps)→ <conversão> → <codificador> → h264parse
//!                  → video/x-h264,stream-format=byte-stream,alignment=au → appsink
//!          (com `local`: um `tee` logo antes do codificador; o outro ramo, numa fila que
//!           descarta, reduz para RGBA pequeno → appsink: a pessoa vê o que está enviando)
//! áudio:  appsrc (blocos do bifrost-audio) | audiotestsrc → audioconvert → audioresample
//!                  → opusenc (10 ms, FEC, 128 kbit/s) → appsink
//! ```
//!
//! Relógio: a pipeline usa o `GstSystemClock` monotônico; carimbo de saída = `base_time
//! + PTS` = instante de captura em `CLOCK_MONOTONIC`, a mesma base dos blocos de áudio.
//!
//! No Windows o relógio do GStreamer e o `agora_ns` (QPC) podem partir de zeros diferentes;
//! a diferença é medida uma vez, ao iniciar, e descontada nos carimbos.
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
    /// Monitor inteiro no Windows (`HMONITOR`), pelo `d3d11screencapturesrc`.
    Monitor(isize),
    /// Uma janela no Windows (`HWND`), pelo Windows Graphics Capture.
    Janela(isize),
    /// Câmera padrão no Windows (Media Foundation).
    CameraWindows,
}

/// Captura de tela no Windows. `alvo` são as propriedades que escolhem monitor ou janela.
/// A escala fica na GPU e só serve para o tamanho sair par (o H.264 4:2:0 exige): janelas
/// costumam ter lado ímpar.
fn captura_d3d11(alvo: &str, fps: u32) -> String {
    format!(
        "d3d11screencapturesrc name=fonte_video show-cursor=true {alvo} ! \
         video/x-raw(memory:D3D11Memory),framerate={fps}/1 ! d3d11convert ! \
         video/x-raw(memory:D3D11Memory),{TAMANHO_PAR} ! d3d11download"
    )
}

/// Caps que só aceitam largura e altura pares.
const TAMANHO_PAR: &str = "width=[2,8192,2],height=[2,8192,2],pixel-aspect-ratio=1/1";

/// De onde vem o áudio.
#[derive(Debug)]
pub enum FonteAudio {
    /// Senoide de teste (`audiotestsrc`).
    Teste { frequencia: f64 },
    /// Blocos de 10 ms do `bifrost-audio`.
    Blocos(flume::Receiver<BlocoAudio>),
}

/// Um quadro do ramo local (RGBA8, linhas contíguas).
#[derive(Debug)]
pub struct QuadroLocal {
    pub largura: u32,
    pub altura: u32,
    pub rgba: Vec<u8>,
}

/// Ramo local do vídeo: o mesmo quadro que vai para o codificador, reduzido, para a
/// própria pessoa ver a transmissão (ou a câmera) sem passar pela rede.
///
/// Sai de um `tee` **depois** da conversão do codificador: as caps ali já estão fixas
/// (I420/NV12 ou memória VA), então o ramo não muda a negociação nem tira o DMA-BUF do
/// codificador. Ele tem fila própria que descarta (nunca segura o codificador) e, com
/// `ligado` em `false`, os quadros são jogados fora na entrada da fila, sem custo.
pub struct RamoLocal {
    /// Largura do quadro entregue (a altura segue a proporção).
    pub largura: u32,
    /// Limite de quadros por segundo do ramo.
    pub fps: u32,
    /// Pode ser trocado a qualquer momento.
    pub ligado: Arc<AtomicBool>,
    pub entregar: Arc<dyn Fn(QuadroLocal) + Send + Sync>,
}

impl std::fmt::Debug for RamoLocal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RamoLocal")
            .field("largura", &self.largura)
            .field("fps", &self.fps)
            .field("ligado", &self.ligado.load(Ordering::Relaxed))
            .finish()
    }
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
    /// Ramo local (ver a própria transmissão). Só vale com vídeo.
    pub local: Option<RamoLocal>,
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
            local: None,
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

    /// Esquece o último quadro (ao retomar a codificação depois de uma pausa sem
    /// espectadores, o próximo quadro passa na hora mesmo que a tela esteja parada).
    pub fn reiniciar(&mut self) {
        self.ultimo_hash = None;
        self.ultimo_pts = None;
    }
}

/// Intervalo mínimo entre dois quadros-chave pedidos ao codificador.
const CHAVE_MIN: std::time::Duration = std::time::Duration::from_millis(250);

/// O que fazer com um pedido de quadro-chave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PedidoChave {
    /// Manda já.
    Agora,
    /// Dentro do intervalo: manda um só quando ele acabar.
    Depois(std::time::Duration),
    /// Já tem um marcado para o fim do intervalo, que vale por este.
    JaMarcado,
}

/// Junta pedidos de quadro-chave próximos num só, **sem perder o último**.
///
/// Antes o pedido que caía nos 250 ms do anterior era jogado fora. Quando dois
/// espectadores conectam com ~100 ms de diferença (dois apps, ou o emissor voltando
/// para uma sala com gente), o IDR do primeiro sai antes do segundo estar ligado e o
/// pedido do segundo era descartado: ele ficava só com quadros P (sem imagem) até o
/// próximo pedido, 3 s ou mais depois.
#[derive(Debug, Default)]
struct LimiteChave {
    ultimo: Option<std::time::Instant>,
    marcado: bool,
}

impl LimiteChave {
    fn pedir(&mut self, agora: std::time::Instant) -> PedidoChave {
        if self.marcado {
            return PedidoChave::JaMarcado;
        }
        match self.ultimo {
            Some(t) if agora.saturating_duration_since(t) < CHAVE_MIN => {
                self.marcado = true;
                PedidoChave::Depois(CHAVE_MIN - agora.saturating_duration_since(t))
            }
            _ => {
                self.ultimo = Some(agora);
                PedidoChave::Agora
            }
        }
    }

    /// O pedido marcado saiu.
    fn disparou(&mut self, agora: std::time::Instant) {
        self.marcado = false;
        self.ultimo = Some(agora);
    }
}

struct Interno {
    pipeline: gst::Pipeline,
    codificador: Option<(Codificador, gst::Element)>,
    limite_chave: Arc<Mutex<LimiteChave>>,
    /// Codificação ligada (há quem receba) ou pausada (0 espectadores).
    ativo: Arc<AtomicBool>,
    /// Pediu para zerar o deduplicador no próximo quadro (retomada após pausa).
    reiniciar_dedup: Arc<AtomicBool>,
    /// Pediu para marcar DISCONT no próximo bloco de áudio após pausa.
    reiniciar_audio: Arc<AtomicBool>,
}

fn mandar_quadro_chave(enc: &gst::Element) {
    let ev = gstreamer_video::UpstreamForceKeyUnitEvent::builder()
        .all_headers(true)
        .build();
    if let Some(pad) = enc.static_pad("src") {
        if !pad.send_event(ev) {
            log::debug!("codificador recusou o pedido de quadro-chave");
        }
    }
}

impl ControleCodificador for Interno {
    fn pedir_quadro_chave(&self) {
        let Some((_, enc)) = &self.codificador else {
            return;
        };
        // No máximo um a cada 250 ms (vários espectadores pedindo ao mesmo tempo viram
        // um IDR só), mas o que chega dentro do intervalo sai no fim dele.
        let pedido = self
            .limite_chave
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pedir(std::time::Instant::now());
        match pedido {
            PedidoChave::Agora => mandar_quadro_chave(enc),
            PedidoChave::JaMarcado => {}
            PedidoChave::Depois(espera) => {
                let enc_depois = enc.clone();
                let limite = self.limite_chave.clone();
                let r = std::thread::Builder::new()
                    .name("bifrost-quadro-chave".into())
                    .spawn(move || {
                        std::thread::sleep(espera);
                        limite
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .disparou(std::time::Instant::now());
                        mandar_quadro_chave(&enc_depois);
                    });
                if r.is_err() {
                    // Sem thread: manda já (melhor um IDR a mais que um espectador sem
                    // imagem).
                    self.limite_chave
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .disparou(std::time::Instant::now());
                    mandar_quadro_chave(enc);
                }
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

    fn definir_ativo(&self, ativo: bool) {
        let era = self.ativo.swap(ativo, Ordering::Relaxed);
        if ativo != era {
            log::info!(
                "codificação: {}",
                if ativo {
                    "ativa (há espectadores)"
                } else {
                    "em espera (sem espectadores)"
                }
            );
            if ativo {
                self.reiniciar_dedup.store(true, Ordering::Relaxed);
                self.reiniciar_audio.store(true, Ordering::Relaxed);
                self.pedir_quadro_chave();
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
    erro: Arc<Mutex<Option<ErroPipeline>>>,
    /// A fonte de vídeo (ou a pipeline inteira) chegou ao fim (EOS, ex.: janela fechada).
    terminou: Arc<AtomicBool>,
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
        "audioconvert name=conv_{nome} ! audioresample ! audio/x-raw,rate=48000,channels=2 ! \
         opusenc name=opus_{nome} bitrate={} frame-size=10 inband-fec=true packet-loss-percentage=10 \
         audio-type=generic ! appsink name=saida_{nome} sync=false async=false emit-signals=false enable-last-sample=false",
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
                // Sem DMA-BUF (ou com codificador que converte na CPU, ex. NVENC/x264):
                // o filtro `video/x-raw` (sem "memory:DMABuf") força memória comum.
                // Fixar `pixel-aspect-ratio=1/1` evita que o GStreamer escolha o mínimo da
                // faixa do PipeWire (`1/2147483647`), que causa overflow de inteiro no
                // `videoscale` do ramo local e SAR quebrado no H.264.
                #[cfg(unix)]
                FonteVideo::PipeWire { .. } if cfg.dmabuf && cod.aceita_dmabuf() => {
                    "pipewiresrc name=fonte_video".into()
                }
                #[cfg(unix)]
                FonteVideo::PipeWire { .. } => {
                    "pipewiresrc name=fonte_video ! video/x-raw,pixel-aspect-ratio=1/1".into()
                }
                FonteVideo::V4l2 { dispositivo } => {
                    format!("v4l2src name=fonte_video device=\"{dispositivo}\" ! videoconvert")
                }
                // `dmabuf: false` aqui é a reserva: Windows Graphics Capture no lugar da
                // Desktop Duplication, que falha em notebook com duas GPUs.
                FonteVideo::Monitor(h) => captura_d3d11(
                    &format!(
                        "monitor-handle={} capture-api={}",
                        *h as u64,
                        if cfg.dmabuf { "dxgi" } else { "wgc" }
                    ),
                    cfg.fps_max,
                ),
                FonteVideo::Janela(h) => captura_d3d11(
                    &format!("window-handle={} capture-api=wgc", *h as u64),
                    cfg.fps_max,
                ),
                // ponytail: câmera que só entrega MJPEG fica de fora; se aparecer uma, por
                // um `decodebin` no lugar do `videoconvert`.
                FonteVideo::CameraWindows => "mfvideosrc name=fonte_video ! \
                     video/x-raw,width=[1,1920],framerate=[10/1,120/1] ! videoconvert"
                    .into(),
            };
            // Cada ramo do tee precisa da sua fila: sem ela, o primeiro ramo segura o fio
            // do tee e o outro nunca recebe nada (a pipeline nem sai de PAUSED).
            // Em codificadores em memória comum (NVENC/x264), o tee fica ANTES da conversão
            // para NV12/I420: assim a prévia local ("Sua tela") preserva cor 4:4:4 nítida
            // sem passar pelo subsampling 4:2:0. Em VA (DMA-BUF), fica depois do vapostproc.
            let (antes_conv, depois_conv, local) = match &cfg.local {
                Some(l) if cod.aceita_dmabuf() => (
                    "",
                    " ! tee name=tee_video ! queue name=fila_cod max-size-buffers=2 leaky=downstream",
                    ramo_local(cod, l),
                ),
                Some(l) => (
                    " ! tee name=tee_video ! queue name=fila_cod max-size-buffers=2 leaky=downstream",
                    "",
                    ramo_local(cod, l),
                ),
                None => ("", "", String::new()),
            };
            partes.push(format!(
                "{fonte} ! identity name=filtro_video silent=true ! queue max-size-buffers=2 leaky=downstream{antes_conv} ! {}{depois_conv} ! \
                 {} name=codificador ! h264parse config-interval=-1 ! \
                 video/x-h264,stream-format=byte-stream,alignment=au ! \
                 appsink name=saida_video sync=false async=false emit-signals=false enable-last-sample=false max-buffers=8 drop=false{local}",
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

        // `async=false` em todo appsink: sem preroll, um ramo que não recebe nada (a vista
        // própria fechada, um programa em silêncio) não segura os outros em PAUSED.
        let desc = partes.join("  ");
        log::debug!("pipeline: {desc}");
        let pipeline = gst::parse::launch(&desc)?
            .downcast::<gst::Pipeline>()
            .map_err(|_| Erro::Gst("a descrição não virou Pipeline".into()))?;
        let relogio = gst::SystemClock::obtain();
        // ≈ 0 no Linux (os dois são o `CLOCK_MONOTONIC`).
        let desvio_ns = relogio.time().nseconds() as i64 - crate::agora_ns() as i64;
        pipeline.use_clock(Some(&relogio));
        // Daqui em diante qualquer `?` solta a `Montagem`, que leva a pipeline para NULL e
        // espera as threads antes de soltar os elementos (sem isso o GStreamer reclama
        // "Trying to dispose element ..., but it is in READY instead of the NULL state").
        let mut montagem = Montagem {
            pipeline: pipeline.clone(),
            parar: Arc::new(AtomicBool::new(false)),
            threads: Vec::new(),
            pronta: false,
        };

        let estat = Arc::new(Estatisticas::default());
        let (tx, rx) = flume::bounded::<QuadroCodificado>(1024);
        let ativo = Arc::new(AtomicBool::new(true));
        let reiniciar_dedup = Arc::new(AtomicBool::new(false));
        let reiniciar_audio = Arc::new(AtomicBool::new(false));
        let terminou = Arc::new(AtomicBool::new(false));

        // Vídeo: configura fonte, codificador e o filtro.
        let mut enc = None;
        if let (Some(v), Some(cod)) = (cfg.video, cod_escolhido) {
            let el = pipeline
                .by_name("codificador")
                .ok_or_else(|| Erro::Gst("sem codificador".into()))?;
            cod.configurar(&el, cfg.bitrate_kbps, cfg.gop);
            enc = Some((cod, el));

            #[cfg(not(unix))]
            let _ = v; // lá a fonte já vai configurada na descrição
            #[cfg(unix)]
            if let FonteVideo::PipeWire { fd, no } = v {
                let src = pipeline
                    .by_name("fonte_video")
                    .ok_or_else(|| Erro::Gst("sem pipewiresrc".into()))?;
                configurar_pipewiresrc(&src, fd.as_raw_fd(), no, cfg.manter_vivo)?;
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
            let ativo_v = ativo.clone();
            let reiniciar_v = reiniciar_dedup.clone();
            let local_ligado = cfg.local.as_ref().map(|l| l.ligado.clone());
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
                // Deixa ao menos o primeiro quadro passar para provar que a captura e o
                // codificador subiram de verdade; depois disso, sem espectador e sem
                // prévia local ligada, descarta antes do hash e da conversão.
                let ja_iniciou = e.quadros_video.load(Ordering::Relaxed) > 0;
                let cod_ativo = ativo_v.load(Ordering::Relaxed) || !ja_iniciou;
                let local_ativo = local_ligado
                    .as_ref()
                    .is_some_and(|l| l.load(Ordering::Relaxed));
                if !cod_ativo {
                    if local_ativo {
                        // A prévia local está aberta (com seu próprio limite de fps); não
                        // precisa gastar CPU calculando hash aqui.
                        return gst::PadProbeReturn::Ok;
                    }
                    return gst::PadProbeReturn::Handled;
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
                    .map(|mut d| {
                        if reiniciar_v.swap(false, Ordering::Relaxed) {
                            d.reiniciar();
                        }
                        d.decidir(pts, hash)
                    })
                    .unwrap_or(Decisao::Passa);
                // Descartar com `Handled` (o gstreamer-rs solta o buffer): com `Drop` o
                // núcleo do GStreamer tenta soltar de novo um ponteiro já nulo e imprime um
                // GStreamer-CRITICAL a cada quadro descartado (tela parada = dezenas por s).
                match decisao {
                    Decisao::Passa => gst::PadProbeReturn::Ok,
                    Decisao::Igual => {
                        e.iguais_descartados.fetch_add(1, Ordering::Relaxed);
                        gst::PadProbeReturn::Handled
                    }
                    Decisao::ExcessoFps => {
                        e.excesso_fps_descartados.fetch_add(1, Ordering::Relaxed);
                        gst::PadProbeReturn::Handled
                    }
                }
            });
            // EOS na fonte de vídeo (janela compartilhada fechou, câmera desconectou):
            // sinaliza na hora, mesmo que o ramo de som continue vivo e que o bus da
            // pipeline só mande EOS quando todos os sinks acabarem.
            let terminou_v = terminou.clone();
            pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, info| {
                if info
                    .event()
                    .is_some_and(|ev| matches!(ev.view(), gst::EventView::Eos(_)))
                {
                    log::info!("pipeline: fonte de vídeo chegou ao fim (EOS)");
                    terminou_v.store(true, Ordering::Relaxed);
                }
                gst::PadProbeReturn::Ok
            });

            // Quando há prévia local, o ramo do codificador tem uma fila própria depois
            // do tee: sem espectadores, descarta ali para a prévia seguir rodando sem
            // gastar conversão nem H.264.
            if let Some(fila_cod) = pipeline.by_name("fila_cod") {
                if let Some(pad_cod) = fila_cod.static_pad("sink") {
                    let ativo_c = ativo.clone();
                    let e_c = estat.clone();
                    pad_cod.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                        if ativo_c.load(Ordering::Relaxed)
                            || e_c.quadros_video.load(Ordering::Relaxed) == 0
                        {
                            gst::PadProbeReturn::Ok
                        } else {
                            gst::PadProbeReturn::Handled
                        }
                    });
                }
            }

            ligar_appsink(
                &pipeline,
                "saida_video",
                TipoMidia::Video,
                desvio_ns,
                tx.clone(),
                estat.clone(),
                Some(terminou.clone()),
            )?;
            if let Some(l) = cfg.local {
                ligar_local(&pipeline, l)?;
            }
        }

        let parar = montagem.parar.clone();
        for (nome, tipo, fonte) in [
            ("audio", TipoMidia::Audio, cfg.audio),
            ("mic", TipoMidia::Microfone, cfg.microfone),
        ] {
            let Some(fonte) = fonte else { continue };
            ligar_appsink(
                &pipeline,
                &format!("saida_{nome}"),
                tipo,
                desvio_ns,
                tx.clone(),
                estat.clone(),
                None,
            )?;
            // Sem espectadores, descarta antes do audioconvert/opusenc (vale para
            // `audiotestsrc` também).
            if let Some(conv) = pipeline.by_name(&format!("conv_{nome}")) {
                if let Some(pad) = conv.static_pad("sink") {
                    let ativo_a = ativo.clone();
                    pad.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                        if ativo_a.load(Ordering::Relaxed) {
                            gst::PadProbeReturn::Ok
                        } else {
                            gst::PadProbeReturn::Handled
                        }
                    });
                }
            }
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
                let ativo_a = ativo.clone();
                let reiniciar_a = reiniciar_audio.clone();
                montagem.threads.push(
                    std::thread::Builder::new()
                        .name(format!("bifrost-appsrc-{nome}"))
                        .spawn(move || {
                            alimentar_audio(
                                &p,
                                &src,
                                desvio_ns,
                                &blocos,
                                &parar_c,
                                &ativo_a,
                                &reiniciar_a,
                            )
                        })?,
                );
            }
        }

        let erro = Arc::new(Mutex::new(None));
        let bus = pipeline.bus().ok_or_else(|| Erro::Gst("sem bus".into()))?;
        {
            let parar_c = parar.clone();
            let erro_c = erro.clone();
            let terminou_b = terminou.clone();
            montagem.threads.push(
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
                                    log::error!(
                                        "pipeline: {}: {} ({:?})",
                                        msg.src()
                                            .map(|s| s.path_string().to_string())
                                            .unwrap_or_default(),
                                        e.error(),
                                        e.debug()
                                    );
                                    // Fica o primeiro: os seguintes costumam ser consequência
                                    // dele (o "Internal data stream error ... not-negotiated"
                                    // do basesrc vem depois do erro real da fonte).
                                    let mut guardado =
                                        erro_c.lock().unwrap_or_else(|e| e.into_inner());
                                    if guardado.is_none() {
                                        *guardado = Some(explicar_erro(msg.src(), &e.error()));
                                    }
                                }
                                gst::MessageView::Warning(w) => {
                                    log::warn!("pipeline: {}", w.error())
                                }
                                gst::MessageView::Eos(_) => {
                                    log::info!("pipeline: fim do fluxo");
                                    terminou_b.store(true, Ordering::Relaxed);
                                }
                                _ => {}
                            }
                        }
                    })?,
            );
        }

        if let Err(e) = pipeline.set_state(gst::State::Playing) {
            // O porquê vem pelo bus (a thread acima guarda); espera um pouco por ele, que
            // "Element failed to change its state" sozinho não diz nada à pessoa.
            let fim = std::time::Instant::now() + std::time::Duration::from_millis(500);
            let motivo = loop {
                let m = erro.lock().unwrap_or_else(|e| e.into_inner()).clone();
                if m.is_some() || std::time::Instant::now() >= fim {
                    break m;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            };
            return Err(match motivo {
                Some(ErroPipeline {
                    texto,
                    captura: true,
                }) => Erro::Captura(texto),
                Some(ErroPipeline { texto, .. }) => Erro::Gst(texto),
                None => Erro::Gst(format!("não foi para PLAYING: {e}")),
            });
        }
        let threads = montagem.pronta();

        let interno = Arc::new(Interno {
            pipeline,
            codificador: enc,
            limite_chave: Arc::new(Mutex::new(LimiteChave::default())),
            ativo,
            reiniciar_dedup,
            reiniciar_audio,
        });
        Ok((
            Self {
                interno,
                estatisticas: estat,
                parar,
                threads,
                erro,
                terminou,
                #[cfg(unix)]
                _fd: fd_guardado,
            },
            rx,
        ))
    }

    /// Controle (quadro-chave, bitrate, pausa sem espectadores) para o envio.
    pub fn controle(&self) -> Arc<dyn ControleCodificador> {
        self.interno.clone()
    }

    /// Codificador de vídeo em uso.
    pub fn codificador(&self) -> Option<Codificador> {
        self.interno.codificador.as_ref().map(|(c, _)| *c)
    }

    /// Último erro da pipeline, se houve.
    ///
    /// O texto já vem explicado para a pessoa (de onde veio e o que o GStreamer disse);
    /// o detalhe técnico completo vai para o log.
    pub fn erro(&self) -> Option<String> {
        self.erro
            .lock()
            .ok()
            .and_then(|e| e.as_ref().map(|e| e.texto.clone()))
    }

    /// A fonte chegou ao fim (EOS — por exemplo, a janela compartilhada foi fechada ou a
    /// câmera desconectou).
    pub fn terminou(&self) -> bool {
        self.terminou.load(Ordering::Relaxed)
    }

    pub fn pedir_quadro_chave(&self) {
        self.interno.pedir_quadro_chave();
    }

    pub fn definir_bitrate(&self, kbps: u32) {
        self.interno.definir_bitrate(kbps);
    }

    /// Liga ou pausa a codificação (útil em testes ou quando não há espectadores).
    pub fn definir_ativo(&self, ativo: bool) {
        self.interno.definir_ativo(ativo);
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

/// Uma pipeline que ainda está subindo. Se a montagem falhar no meio (`?`), o `Drop`
/// leva a pipeline para NULL e espera as threads; só depois os elementos são soltos.
struct Montagem {
    pipeline: gst::Pipeline,
    parar: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    pronta: bool,
}

impl Montagem {
    /// A pipeline subiu: as threads passam para o [`Pipeline`].
    fn pronta(&mut self) -> Vec<JoinHandle<()>> {
        self.pronta = true;
        std::mem::take(&mut self.threads)
    }
}

impl Drop for Montagem {
    fn drop(&mut self) {
        if self.pronta {
            return;
        }
        self.parar.store(true, Ordering::Relaxed);
        let _ = self.pipeline.set_state(gst::State::Null);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// Erro da pipeline já explicado.
#[derive(Debug, Clone)]
struct ErroPipeline {
    texto: String,
    /// Veio de uma fonte (tela, câmera, som), não do codificador.
    captura: bool,
}

/// Explica o erro pelo elemento que o mandou (os nomes da descrição da pipeline).
fn explicar_erro(origem: Option<&gst::Object>, erro: &gst::glib::Error) -> ErroPipeline {
    let nome = origem.map(|o| o.name().to_string()).unwrap_or_default();
    let fabrica = origem
        .and_then(|o| o.downcast_ref::<gst::Element>())
        .and_then(|e| e.factory())
        .map(|f| f.name().to_string())
        .unwrap_or_default();
    let msg = erro.message();
    let texto = match (nome.as_str(), fabrica.as_str()) {
        ("fonte_video", "pipewiresrc") if msg.contains("alloc buffers") => format!(
            "A captura de vídeo não abriu: o PipeWire não conseguiu combinar os buffers \
             com quem manda a imagem (o compositor ou a câmera). Detalhe: {msg}"
        ),
        ("fonte_video", "pipewiresrc") => format!("A captura de vídeo (PipeWire) falhou: {msg}"),
        ("fonte_video", "v4l2src") => format!("A câmera não abriu: {msg}"),
        ("fonte_video", _) => format!("A fonte de vídeo falhou: {msg}"),
        ("fonte_audio", _) => format!("A captura do som falhou: {msg}"),
        ("fonte_mic", _) => format!("A captura do microfone falhou: {msg}"),
        ("codificador", f) => format!("O codificador {f} falhou: {msg}"),
        ("", _) => msg.to_string(),
        (n, _) => format!("A pipeline falhou em {n}: {msg}"),
    };
    ErroPipeline {
        texto,
        captura: nome.starts_with("fonte_"),
    }
}

/// Liga o `pipewiresrc` ao remote do portal (fd + id do nó).
///
/// `min-buffers=1`: o `pipewiresrc` até a versão 1.4.3 pede `buffers` entre 8 e
/// INT32_MAX (`DEFAULT_MIN_BUFFERS 8`); é o do Ubuntu 24.04 (1.0.5) que vai na AppImage.
/// O KWin 6 oferece entre 2 e 4 (`screencaststream.cpp`, `newStreamParams`) e a
/// câmera do libcamera, 4. Até o PipeWire 1.4 o servidor aceitava a interseção vazia
/// ([8, 4]); desde o 1.5.81/1.6.0 (commit fff8f63c0, "spa: reject impossible ranges
/// after filtering") ela dá `-EINVAL` e o link morre com "error alloc buffers: Invalid
/// argument". Com 1 o intervalo é [1, ∞): cabe em qualquer produtor. É o mesmo valor
/// que o `pipewiresrc` voltou a usar por padrão na 1.4.4 (commit eda42ef2f).
#[cfg(unix)]
fn configurar_pipewiresrc(
    src: &gst::Element,
    fd: std::os::fd::RawFd,
    no: u32,
    manter_vivo_ms: u32,
) -> Result<(), Erro> {
    if !definir(src, "fd", &fd.to_string()) {
        return Err(Erro::Gst("pipewiresrc não aceitou o fd do portal".into()));
    }
    // `path` (id do nó) é o que funciona com o remote do portal.
    if !definir(src, "path", &no.to_string()) {
        definir(src, "target-object", &no.to_string());
    }
    if !definir(src, "min-buffers", "1") {
        log::warn!("pipewiresrc sem min-buffers: a negociação de buffers pode falhar");
    }
    definir(src, "always-copy", "false");
    // Reenvia o último quadro se o compositor ficar quieto (o "nada mudou").
    definir(src, "keepalive-time", &manter_vivo_ms.to_string());
    // Quando a janela compartilhada fecha ou o compositor encerra o stream, envia EOS
    // em vez de ficar congelado no último quadro para sempre (padrão é `none`).
    definir(src, "on-disconnect", "eos");
    Ok(())
}

/// O ramo local na sintaxe do `gst-launch` (começa no `tee_video.`).
fn ramo_local(cod: Codificador, l: &RamoLocal) -> String {
    let largura = l.largura.clamp(16, 1920);
    let existe = |f: &str| gst::ElementFactory::find(f).is_some();
    // Na memória VA (vah264enc/vaapih264enc), a redução e a cópia para a memória comum
    // ficam na GPU, no mesmo elemento que a conversão do codificador usa.
    // Na CPU (`videoscale`), `method=3` (lanczos) mantém textos nítidos na prévia.
    let reduzir = match cod {
        Codificador::VaH264 | Codificador::VaH264Lp if existe("vapostproc") => "vapostproc",
        Codificador::VaapiH264 if existe("vaapipostproc") => "vaapipostproc",
        _ => "videoscale method=lanczos",
    };
    format!(
        "  tee_video. ! queue name=fila_local max-size-buffers=1 max-size-bytes=0 max-size-time=0 leaky=downstream ! \
         {reduzir} ! \
         video/x-raw,width={largura},pixel-aspect-ratio=1/1 ! videoconvert ! video/x-raw,format=RGBA ! \
         appsink name=saida_local sync=false async=false max-buffers=1 drop=true emit-signals=false enable-last-sample=false"
    )
}

/// Deixa passar no máximo `fps` quadros por segundo, pelo PTS (10 % de folga para o
/// tremido de quem entrega no limite). Quadro sem PTS passa.
#[derive(Debug)]
struct LimiteFps {
    intervalo_ns: u64,
    ultimo: Option<u64>,
}

impl LimiteFps {
    fn new(fps: u32) -> Self {
        Self {
            intervalo_ns: 900_000_000 / u64::from(fps.max(1)),
            ultimo: None,
        }
    }

    fn passa(&mut self, pts_ns: Option<u64>) -> bool {
        let Some(pts) = pts_ns else { return true };
        if let Some(u) = self.ultimo {
            // PTS que volta (nova base de tempo) recomeça a contagem.
            if pts >= u && pts - u < self.intervalo_ns {
                return false;
            }
        }
        self.ultimo = Some(pts);
        true
    }
}

/// Liga a sonda (ligado/desligado e limite de fps) e a entrega do ramo local.
fn ligar_local(pipeline: &gst::Pipeline, l: RamoLocal) -> Result<(), Erro> {
    let fila = pipeline
        .by_name("fila_local")
        .ok_or_else(|| Erro::Gst("sem fila_local".into()))?;
    let pad = fila
        .static_pad("sink")
        .ok_or_else(|| Erro::Gst("fila_local sem pad".into()))?;
    let ligado = l.ligado.clone();
    // Limite de fps pelo PTS, aqui na sonda, e não com `videorate`: os quadros do
    // `pipewiresrc` vêm sem duração (taxa variável, framerate 0/1), e o `videorate
    // drop-only max-rate` do GStreamer 1.24 aborta o processo inteiro nesse caso
    // (gstvideorate.c:757, `g_assert (GST_BUFFER_DURATION_IS_VALID (outbuf))`).
    let limite = Mutex::new(LimiteFps::new(l.fps.clamp(1, 60)));
    pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
        let pts = info.buffer().and_then(|b| b.pts()).map(|t| t.nseconds());
        if ligado.load(Ordering::Relaxed) && limite.lock().map(|mut l| l.passa(pts)).unwrap_or(true)
        {
            gst::PadProbeReturn::Ok
        } else {
            // `Handled`, não `Drop`: o gstreamer-rs já tirou o buffer do `info` (e o solta
            // aqui); com `Drop` o núcleo do GStreamer ainda tenta soltar o ponteiro nulo e
            // imprime um GStreamer-CRITICAL por quadro (gst_mini_object_unref).
            gst::PadProbeReturn::Handled
        }
    });
    let sink = pipeline
        .by_name("saida_local")
        .and_then(|e| e.downcast::<gst_app::AppSink>().ok())
        .ok_or_else(|| Erro::Gst("sem saida_local".into()))?;
    let entregar = l.entregar;
    let primeiro = AtomicBool::new(true);
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |s| {
                let amostra = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                if let Some(q) = quadro_local(&amostra) {
                    if primeiro.swap(false, Ordering::Relaxed) {
                        log::info!("ramo local: primeiro quadro {}×{}", q.largura, q.altura);
                    }
                    entregar(q);
                }
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    log::info!(
        "ramo local: {} px, até {} fps, {}",
        l.largura,
        l.fps,
        if l.ligado.load(Ordering::Relaxed) {
            "ligado"
        } else {
            "desligado"
        }
    );
    Ok(())
}

/// O quadro RGBA da amostra, sem o preenchimento de fim de linha.
fn quadro_local(amostra: &gst::Sample) -> Option<QuadroLocal> {
    let info = gstreamer_video::VideoInfo::from_caps(amostra.caps()?).ok()?;
    let buf = amostra.buffer()?;
    let mapa = buf.map_readable().ok()?;
    let stride = usize::try_from(*info.stride().first()?).ok()?;
    let rgba = juntar_linhas(mapa.as_slice(), info.width(), info.height(), stride)?;
    Some(QuadroLocal {
        largura: info.width(),
        altura: info.height(),
        rgba,
    })
}

/// Copia `altura` linhas de `largura` pixels RGBA a partir de linhas de `stride` bytes.
fn juntar_linhas(dados: &[u8], largura: u32, altura: u32, stride: usize) -> Option<Vec<u8>> {
    let linha = largura as usize * 4;
    let altura = altura as usize;
    if linha == 0 || altura == 0 || stride < linha || dados.len() < stride * (altura - 1) + linha {
        return None;
    }
    if stride == linha {
        return Some(dados[..linha * altura].to_vec());
    }
    let mut v = Vec::with_capacity(linha * altura);
    for l in 0..altura {
        v.extend_from_slice(&dados[l * stride..l * stride + linha]);
    }
    Some(v)
}

fn ligar_appsink(
    pipeline: &gst::Pipeline,
    nome: &str,
    tipo: TipoMidia,
    desvio_ns: i64,
    tx: flume::Sender<QuadroCodificado>,
    estat: Arc<Estatisticas>,
    fim: Option<Arc<AtomicBool>>,
) -> Result<(), Erro> {
    let sink = pipeline
        .by_name(nome)
        .and_then(|e| e.downcast::<gst_app::AppSink>().ok())
        .ok_or_else(|| Erro::Gst(format!("sem {nome}")))?;
    let p = pipeline.downgrade();
    let mut builder = gst_app::AppSinkCallbacks::builder().new_sample(move |s| {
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
        let pts_ns = (base + rodando).saturating_add_signed(-desvio_ns);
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
    });
    if let Some(fim) = fim {
        builder = builder.eos(move |_| {
            fim.store(true, Ordering::Relaxed);
        });
    }
    sink.set_callbacks(builder.build());
    Ok(())
}

/// Empurra os blocos do bifrost-audio no appsrc com o PTS certo (instante de captura
/// menos o `base_time` da pipeline = tempo de execução).
fn alimentar_audio(
    p: &gst::Pipeline,
    src: &gst_app::AppSrc,
    desvio_ns: i64,
    blocos: &flume::Receiver<BlocoAudio>,
    parar: &AtomicBool,
    ativo: &AtomicBool,
    reiniciar: &AtomicBool,
) {
    while !parar.load(Ordering::Relaxed) {
        let bloco = match blocos.recv_timeout(std::time::Duration::from_millis(100)) {
            Ok(b) => b,
            Err(flume::RecvTimeoutError::Timeout) => continue,
            Err(flume::RecvTimeoutError::Disconnected) => break,
        };
        // Sem espectadores conectados: descarta sem alocar nem codificar Opus.
        if !ativo.load(Ordering::Relaxed) {
            continue;
        }
        // Antes de tocar, o `base_time` ainda é 0, e o carimbo sairia horas à frente.
        if p.current_state() != gst::State::Playing {
            continue;
        }
        let Some(base) = p.base_time().map(|t| t.nseconds()) else {
            continue;
        };
        // Capturado antes de a pipeline começar: fora.
        let Some(pts) = bloco
            .ts_ns
            .saturating_add_signed(desvio_ns)
            .checked_sub(base)
        else {
            continue;
        };
        let mut bytes = Vec::with_capacity(bloco.amostras.len() * 4);
        for a in &bloco.amostras {
            bytes.extend_from_slice(&a.to_le_bytes());
        }
        let mut buf = gst::Buffer::from_mut_slice(bytes);
        {
            let b = buf.get_mut().expect("buffer recém-criado é único");
            b.set_pts(gst::ClockTime::from_nseconds(pts));
            b.set_duration(gst::ClockTime::from_nseconds(
                bifrost_audio::DURACAO_BLOCO_NS,
            ));
            if bloco.descontinuidade || reiniciar.swap(false, Ordering::Relaxed) {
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
    use super::{LimiteChave, PedidoChave, CHAVE_MIN};

    #[test]
    fn pedido_de_chave_no_intervalo_nao_se_perde() {
        let t0 = std::time::Instant::now();
        let ms = std::time::Duration::from_millis;
        let mut l = LimiteChave::default();
        assert_eq!(l.pedir(t0), PedidoChave::Agora);
        // O segundo espectador conecta 100 ms depois: sai no fim do intervalo.
        assert_eq!(
            l.pedir(t0 + ms(100)),
            PedidoChave::Depois(CHAVE_MIN - ms(100))
        );
        // Um terceiro no mesmo intervalo vai junto com o marcado.
        assert_eq!(l.pedir(t0 + ms(120)), PedidoChave::JaMarcado);
        l.disparou(t0 + ms(250));
        // Logo depois do disparo, o intervalo conta a partir dele.
        assert_eq!(l.pedir(t0 + ms(300)), PedidoChave::Depois(ms(200)));
        l.disparou(t0 + ms(500));
        assert_eq!(l.pedir(t0 + ms(800)), PedidoChave::Agora);
    }

    use super::*;

    const MS: u64 = 1_000_000;

    /// A janela do Windows pode ter lado ímpar; as caps da captura levam ao par vizinho.
    #[test]
    fn tamanho_impar_vira_par() {
        crate::iniciar_gst().unwrap();
        let p = gst::parse::launch(&format!(
            "videotestsrc num-buffers=1 ! video/x-raw,width=1001,height=701 ! videoscale ! \
             video/x-raw,{TAMANHO_PAR} ! fakesink name=fim"
        ))
        .unwrap();
        p.set_state(gst::State::Paused).unwrap();
        let _ = p.state(gst::ClockTime::from_seconds(5));
        let fim = p
            .downcast_ref::<gst::Bin>()
            .unwrap()
            .by_name("fim")
            .unwrap();
        let caps = fim.static_pad("sink").unwrap().current_caps();
        let _ = p.set_state(gst::State::Null);
        let caps = caps.expect("não negociou");
        let s = caps.structure(0).unwrap();
        let (l, a) = (
            s.get::<i32>("width").unwrap(),
            s.get::<i32>("height").unwrap(),
        );
        assert!(l % 2 == 0 && (l - 1001).abs() <= 1, "largura {l}");
        assert!(a % 2 == 0 && (a - 701).abs() <= 1, "altura {a}");
    }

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

    #[test]
    fn juntar_linhas_com_e_sem_preenchimento() {
        let d: Vec<u8> = (0..24).collect();
        assert_eq!(juntar_linhas(&d, 2, 3, 8).unwrap(), d);
        assert_eq!(
            juntar_linhas(&d, 1, 3, 8).unwrap(),
            vec![0, 1, 2, 3, 8, 9, 10, 11, 16, 17, 18, 19]
        );
        // A última linha não precisa do preenchimento.
        assert_eq!(juntar_linhas(&d[..20], 1, 3, 8).unwrap().len(), 12);
        assert!(juntar_linhas(&d, 4, 3, 8).is_none());
        assert!(juntar_linhas(&d, 0, 3, 8).is_none());
        assert!(juntar_linhas(&d, 2, 4, 8).is_none());
    }

    #[test]
    fn limite_fps_pelo_pts() {
        let mut l = LimiteFps::new(15);
        assert!(l.passa(Some(0)));
        assert!(!l.passa(Some(30 * MS)));
        assert!(l.passa(Some(61 * MS)));
        // sem PTS: passa (não dá para medir)
        assert!(l.passa(None));
        // PTS que volta recomeça
        assert!(l.passa(Some(10 * MS)));
        assert!(!l.passa(Some(20 * MS)));
    }

    /// O `pipewiresrc` sai daqui com `min-buffers=1`: o padrão 8 do plugin 1.0.5 (o da
    /// AppImage) não fecha com o KWin 6 (2 a 4 buffers) no PipeWire ≥ 1.5.81.
    #[cfg(unix)]
    #[test]
    fn pipewiresrc_aceita_poucos_buffers() {
        if crate::iniciar_gst().is_err() || !fabrica_existe("pipewiresrc") {
            eprintln!("sem pipewiresrc aqui; pulando");
            return;
        }
        let src = gst::ElementFactory::make("pipewiresrc").build().unwrap();
        configurar_pipewiresrc(&src, 99, 42, 1000).unwrap();
        assert_eq!(src.property::<i32>("min-buffers"), 1);
        assert_eq!(src.property::<i32>("fd"), 99);
        assert_eq!(
            src.property::<Option<String>>("path").as_deref(),
            Some("42")
        );
        assert!(!src.property::<bool>("always-copy"));
        assert_eq!(src.property::<i32>("keepalive-time"), 1000);
        if src.find_property("on-disconnect").is_some() {
            assert_eq!(src.property_value("on-disconnect").serialize().unwrap(), "eos");
        }
    }

    #[test]
    fn erros_explicados_pela_origem() {
        if crate::iniciar_gst().is_err() {
            return;
        }
        let e = gst::glib::Error::new(
            gst::ResourceError::Failed,
            "error alloc buffers: Argumento inválido",
        );
        let el = gst::ElementFactory::make("identity")
            .name("fonte_video")
            .build()
            .unwrap();
        let x = explicar_erro(Some(el.upcast_ref()), &e);
        assert!(x.captura);
        assert!(
            x.texto.starts_with("A fonte de vídeo falhou"),
            "{}",
            x.texto
        );
        if fabrica_existe("pipewiresrc") {
            let el = gst::ElementFactory::make("pipewiresrc")
                .name("fonte_video")
                .build()
                .unwrap();
            let x = explicar_erro(Some(el.upcast_ref()), &e);
            assert!(x.texto.contains("combinar os buffers"), "{}", x.texto);
            assert!(x.texto.contains("error alloc buffers"), "{}", x.texto);
        }
        let el = gst::ElementFactory::make("identity")
            .name("codificador")
            .build()
            .unwrap();
        let x = explicar_erro(Some(el.upcast_ref()), &e);
        assert!(!x.captura);
        assert!(
            x.texto.starts_with("O codificador identity falhou"),
            "{}",
            x.texto
        );
    }

    /// Quando a pipeline não sobe, o erro diz de onde veio (a fonte) e o porquê.
    #[test]
    fn falha_ao_subir_diz_o_motivo() {
        if crate::iniciar_gst().is_err() || !fabrica_existe("v4l2src") || !fabrica_existe("x264enc")
        {
            eprintln!("sem v4l2src/x264enc aqui; pulando");
            return;
        }
        let cfg = ConfigPipeline {
            video: Some(FonteVideo::V4l2 {
                dispositivo: "/dev/bifrost-nao-existe".into(),
            }),
            audio: Some(FonteAudio::Teste { frequencia: 440.0 }),
            codificador: Some(Codificador::X264),
            ..Default::default()
        };
        match Pipeline::iniciar(cfg) {
            Err(Erro::Captura(t)) => assert!(t.starts_with("A câmera não abriu"), "{t}"),
            Err(e) => panic!("erro sem o motivo da fonte: {e}"),
            Ok(_) => panic!("subiu com um dispositivo que não existe"),
        }
    }

    /// A montagem que falha leva a pipeline para NULL e espera as threads antes de
    /// soltar: na 0.2.1 a tela falhava na subida para PLAYING e a pipeline era solta em
    /// READY ("Trying to dispose element ..., but it is in READY instead of the NULL
    /// state", um GStreamer-CRITICAL por elemento), com a thread do bus rodando para
    /// sempre.
    #[test]
    fn montagem_que_falha_solta_em_null() {
        if crate::iniciar_gst().is_err() {
            return;
        }
        let p = gst::parse::launch("videotestsrc name=f is-live=true ! fakesink name=s")
            .unwrap()
            .downcast::<gst::Pipeline>()
            .unwrap();
        p.set_state(gst::State::Ready).unwrap();
        let f = p.by_name("f").unwrap();
        let s = p.by_name("s").unwrap();
        assert_eq!(f.current_state(), gst::State::Ready);
        let parar = Arc::new(AtomicBool::new(false));
        let terminou = Arc::new(AtomicBool::new(false));
        let thread = {
            let parar = parar.clone();
            let terminou = terminou.clone();
            std::thread::spawn(move || {
                while !parar.load(Ordering::Relaxed) {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                terminou.store(true, Ordering::Relaxed);
            })
        };
        drop(Montagem {
            pipeline: p.clone(),
            parar,
            threads: vec![thread],
            pronta: false,
        });
        assert!(
            terminou.load(Ordering::Relaxed),
            "a thread não terminou no drop"
        );
        assert_eq!(f.current_state(), gst::State::Null);
        assert_eq!(s.current_state(), gst::State::Null);

        // Pronta: o drop da montagem não mexe na pipeline (ela é do `Pipeline`).
        p.set_state(gst::State::Ready).unwrap();
        let mut m = Montagem {
            pipeline: p.clone(),
            parar: Arc::new(AtomicBool::new(false)),
            threads: Vec::new(),
            pronta: false,
        };
        assert!(m.pronta().is_empty());
        drop(m);
        assert_eq!(f.current_state(), gst::State::Ready);
        p.set_state(gst::State::Null).unwrap();
    }

    /// Com a vista própria fechada desde o começo (o normal), a transmissão sai do mesmo
    /// jeito: o `appsink` local, sem receber nada, não pode segurar a pipeline inteira.
    /// Som capturado antes de a pipeline tocar já saiu com carimbo de horas à frente, e
    /// todo o som seguinte ficava parado no tempo do receptor (que travava o vídeo).
    #[test]
    fn som_antes_da_pipeline_nao_estraga_o_relogio() {
        if crate::iniciar_gst().is_err() || !fabrica_existe("opusenc") {
            eprintln!("sem GStreamer/opusenc aqui; pulando");
            return;
        }
        let (tx, blocos) = flume::unbounded();
        let bloco = || BlocoAudio {
            faixa: bifrost_audio::Faixa::Sistema,
            amostras: vec![0.1; bifrost_audio::QUADROS_POR_BLOCO * 2],
            ts_ns: crate::agora_ns(),
            descontinuidade: false,
        };
        for _ in 0..3 {
            tx.send(bloco()).unwrap();
        }
        let (p, rx) = Pipeline::iniciar(ConfigPipeline {
            audio: Some(FonteAudio::Blocos(blocos)),
            ..Default::default()
        })
        .expect("a pipeline só de som sobe");
        for _ in 0..40 {
            tx.send(bloco()).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let agora = crate::agora_ns();
        let pts: Vec<u64> = rx.try_iter().map(|q| q.pts_ns).collect();
        drop(p);
        assert!(pts.len() > 10, "saíram só {} pacotes", pts.len());
        assert!(
            pts.iter().all(|t| t.abs_diff(agora) < 1_000_000_000),
            "carimbo fora do presente: {:?} em {agora}",
            pts.first()
        );
    }

    #[test]
    fn ramo_local_desligado_nao_segura_a_transmissao() {
        if crate::iniciar_gst().is_err() || !fabrica_existe("x264enc") {
            eprintln!("sem GStreamer/x264enc aqui; pulando");
            return;
        }
        let (p, rx) = Pipeline::iniciar(ConfigPipeline {
            video: Some(FonteVideo::Teste {
                largura: 320,
                altura: 180,
                fps: 30,
                padrao: "ball".into(),
            }),
            audio: Some(FonteAudio::Teste { frequencia: 440.0 }),
            codificador: Some(Codificador::X264),
            local: Some(RamoLocal {
                largura: 320,
                fps: 15,
                ligado: Arc::new(AtomicBool::new(false)),
                entregar: Arc::new(|_| {}),
            }),
            ..Default::default()
        })
        .expect("pipeline");
        let fim = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let (mut video, mut som) = (false, false);
        while !(video && som) {
            match rx.recv_deadline(fim) {
                Ok(q) if q.tipo == TipoMidia::Video => video = true,
                Ok(_) => som = true,
                Err(_) => panic!("nada saiu em 5 s: vídeo {video}, som {som}"),
            }
        }
        drop(p);
    }

    /// O ramo local entrega RGBA pequeno na proporção da fonte, para quando é desligado,
    /// e o codificador segue enviando o tempo todo.
    #[test]
    fn ramo_local_liga_desliga_sem_parar_o_codificador() {
        if crate::iniciar_gst().is_err() || !fabrica_existe("x264enc") {
            eprintln!("sem GStreamer/x264enc aqui; pulando");
            return;
        }
        let ligado = Arc::new(AtomicBool::new(true));
        let (tx_l, rx_l) = flume::unbounded::<QuadroLocal>();
        let cfg = ConfigPipeline {
            video: Some(FonteVideo::Teste {
                largura: 1280,
                altura: 720,
                fps: 30,
                padrao: "ball".into(),
            }),
            codificador: Some(Codificador::X264),
            bitrate_kbps: 1500,
            local: Some(RamoLocal {
                largura: 320,
                fps: 15,
                ligado: ligado.clone(),
                entregar: Arc::new(move |q| {
                    let _ = tx_l.send(q);
                }),
            }),
            ..Default::default()
        };
        let (p, rx) = Pipeline::iniciar(cfg).expect("pipeline");
        let q = rx_l
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("nenhum quadro local em 5 s");
        assert_eq!((q.largura, q.altura), (320, 180));
        assert_eq!(q.rgba.len(), 320 * 180 * 4);
        std::thread::sleep(std::time::Duration::from_secs(1));
        let n = rx_l.drain().count();
        assert!(
            (8..=20).contains(&n),
            "{n} quadros locais em 1 s (limite 15)"
        );

        ligado.store(false, Ordering::Relaxed);
        std::thread::sleep(std::time::Duration::from_millis(300));
        rx_l.drain().count();
        let antes = p.estatisticas.quadros_video.load(Ordering::Relaxed);
        std::thread::sleep(std::time::Duration::from_secs(1));
        assert_eq!(rx_l.drain().count(), 0, "desligado ainda entrega quadros");
        let depois = p.estatisticas.quadros_video.load(Ordering::Relaxed);
        assert!(
            depois - antes >= 20,
            "o codificador parou: {antes} → {depois}"
        );

        ligado.store(true, Ordering::Relaxed);
        rx_l.recv_timeout(std::time::Duration::from_secs(2))
            .expect("religado não voltou a entregar");
        assert!(p.erro().is_none(), "erro: {:?}", p.erro());
        drop(p);
        drop(rx);
    }

    /// Sem espectadores (`definir_ativo(false)`), vídeo e som param de codificar enquanto
    /// a prévia local continua funcionando; ao religar, sai quadro-chave e o som volta no
    /// relógio do presente.
    #[test]
    fn pausa_sem_espectadores_e_retoma_com_chave_e_audio() {
        if crate::iniciar_gst().is_err()
            || !fabrica_existe("x264enc")
            || !fabrica_existe("opusenc")
        {
            eprintln!("sem GStreamer/x264enc/opusenc aqui; pulando");
            return;
        }
        let ligado = Arc::new(AtomicBool::new(true));
        let (tx_l, rx_l) = flume::unbounded::<QuadroLocal>();
        let (tx_a, rx_a) = flume::unbounded::<BlocoAudio>();
        let bloco = || BlocoAudio {
            faixa: bifrost_audio::Faixa::Sistema,
            amostras: vec![0.1; bifrost_audio::QUADROS_POR_BLOCO * 2],
            ts_ns: crate::agora_ns(),
            descontinuidade: false,
        };
        let (p, rx) = Pipeline::iniciar(ConfigPipeline {
            video: Some(FonteVideo::Teste {
                largura: 320,
                altura: 180,
                fps: 30,
                padrao: "ball".into(),
            }),
            audio: Some(FonteAudio::Blocos(rx_a)),
            codificador: Some(Codificador::X264),
            bitrate_kbps: 1000,
            local: Some(RamoLocal {
                largura: 160,
                fps: 15,
                ligado: ligado.clone(),
                entregar: Arc::new(move |q| {
                    let _ = tx_l.send(q);
                }),
            }),
            ..Default::default()
        })
        .expect("pipeline");

        // Espera o primeiro quadro e áudio inicial.
        let fim = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while p.estatisticas.quadros_video.load(Ordering::Relaxed) == 0
            || p.estatisticas.pacotes_audio.load(Ordering::Relaxed) == 0
        {
            let _ = tx_a.send(bloco());
            assert!(std::time::Instant::now() < fim, "não saiu mídia inicial");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        // Pausa a codificação (0 espectadores), mantendo a prévia local ligada.
        p.definir_ativo(false);
        std::thread::sleep(std::time::Duration::from_millis(200));
        rx.drain().count();
        rx_l.drain().count();
        let v_antes = p.estatisticas.quadros_video.load(Ordering::Relaxed);
        let a_antes = p.estatisticas.pacotes_audio.load(Ordering::Relaxed);
        for _ in 0..50 {
            let _ = tx_a.send(bloco());
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            p.estatisticas.quadros_video.load(Ordering::Relaxed),
            v_antes,
            "vídeo não deveria codificar sem espectadores"
        );
        assert_eq!(
            p.estatisticas.pacotes_audio.load(Ordering::Relaxed),
            a_antes,
            "áudio não deveria codificar sem espectadores"
        );
        assert!(
            rx_l.drain().count() >= 3,
            "a prévia local deveria continuar rodando enquanto a codificação está em espera"
        );

        // Religa (primeiro espectador conectando): volta vídeo com IDR e áudio no tempo certo.
        p.definir_ativo(true);
        for _ in 0..60 {
            let _ = tx_a.send(bloco());
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let retomados: Vec<_> = rx.drain().collect();
        let agora = crate::agora_ns();
        let videos: Vec<_> = retomados
            .iter()
            .filter(|q| q.tipo == TipoMidia::Video)
            .collect();
        let audios: Vec<_> = retomados
            .iter()
            .filter(|q| q.tipo == TipoMidia::Audio)
            .collect();
        assert!(
            videos.iter().any(|q| q.chave && crate::h264::eh_chave_completa(&q.dados)),
            "ao retomar deveria sair quadro-chave completo (saíram {} quadros)",
            videos.len()
        );
        assert!(
            audios.len() >= 10,
            "áudio não retomou direito ({} pacotes)",
            audios.len()
        );
        assert!(
            audios.iter().all(|a| a.pts_ns.abs_diff(agora) < 2_000_000_000),
            "áudio retomado com carimbo fora do presente"
        );
        drop(p);
    }

    /// Quando a janela compartilhada fecha (EOS no vídeo), `terminou()` vira `true` mesmo
    /// com o áudio do sistema ainda produzindo blocos.
    #[test]
    fn fim_do_video_sinaliza_mesmo_com_audio_vivo() {
        if crate::iniciar_gst().is_err()
            || !fabrica_existe("x264enc")
            || !fabrica_existe("opusenc")
        {
            eprintln!("sem GStreamer/x264enc/opusenc aqui; pulando");
            return;
        }
        let (p, _rx) = Pipeline::iniciar(ConfigPipeline {
            video: Some(FonteVideo::Teste {
                largura: 320,
                altura: 180,
                fps: 30,
                padrao: "ball".into(),
            }),
            audio: Some(FonteAudio::Teste { frequencia: 440.0 }),
            codificador: Some(Codificador::X264),
            ..Default::default()
        })
        .expect("pipeline");
        assert!(!p.terminou());
        let filtro = p.interno.pipeline.by_name("filtro_video").unwrap();
        let pad = filtro.static_pad("sink").unwrap();
        assert!(pad.send_event(gst::event::Eos::new()));
        let fim = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !p.terminou() {
            assert!(std::time::Instant::now() < fim, "terminou() não virou true após EOS");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(p.erro().is_none(), "EOS não é erro: {:?}", p.erro());
        drop(p);
    }
}
