//! Provas de risco da etapa 0 do Bifrost v2.
//!
//! Prova 1 (`linux-navegador`): tela (portal) + áudio de um programa (PipeWire) →
//! H.264 por hardware + Opus → str0m → navegador, com uma página local que mostra vídeo,
//! áudio e as estatísticas do WebRTC. Com `--teste`, as fontes são de teste (roda em
//! qualquer máquina com GStreamer, sem portal nem PipeWire). Com `--teste-video`, só o
//! vídeo é de teste e o áudio é o dos programas de verdade (PipeWire, sem portal).

pub mod http;

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use bifrost_audio::{CapturaAudio, Filtro, Selecao};
use bifrost_media::pipeline::{ConfigPipeline, FonteAudio, FonteVideo, Pipeline};
use bifrost_media::{Codificador, ConfigEnvio, ServidorWebRtc};

/// Opções da prova 1.
#[derive(Debug, Clone)]
pub struct Opcoes {
    /// Fontes de teste (videotestsrc + audiotestsrc).
    pub teste: bool,
    /// Vídeo de teste (videotestsrc, sem portal) e áudio real dos programas (PipeWire).
    pub teste_video: bool,
    /// Capturar só estes programas (vazio = todos menos `excluir`).
    pub programas: Vec<String>,
    /// Programas a deixar de fora quando `programas` está vazio.
    pub excluir: Vec<String>,
    /// Deixar o Discord de fora.
    pub sem_discord: bool,
    pub microfone: bool,
    /// Câmera pelo portal em vez da tela.
    pub camera: bool,
    /// Nome da fábrica do codificador (`vah264enc`, `x264enc`...).
    pub codificador: Option<String>,
    pub bitrate_kbps: u32,
    /// Porta HTTP em 127.0.0.1 (0 = qualquer).
    pub porta: u16,
    /// IP do socket UDP do WebRTC (`None` = IP da rede local; o Firefox recusa 127.0.0.1).
    pub ip_udp: Option<IpAddr>,
    /// Estimativa de banda (TWCC) ajustando o bitrate.
    pub bwe: bool,
    /// Não tentar DMA-BUF (força memória comum desde o início).
    pub sem_dmabuf: bool,
}

impl Default for Opcoes {
    fn default() -> Self {
        Self {
            teste: false,
            teste_video: false,
            programas: Vec::new(),
            excluir: Vec::new(),
            sem_discord: false,
            microfone: false,
            camera: false,
            codificador: None,
            bitrate_kbps: 6000,
            porta: 8640,
            ip_udp: None,
            bwe: true,
            sem_dmabuf: false,
        }
    }
}

/// IP da interface de saída padrão (sem mandar pacote: `connect` em UDP só escolhe rota).
pub fn ip_local() -> IpAddr {
    UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .and_then(|s| {
            s.connect((Ipv4Addr::new(192, 0, 2, 1), 9))?;
            s.local_addr()
        })
        .map(|a| a.ip())
        .ok()
        .filter(|ip| !ip.is_unspecified())
        .unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
}

struct Rotas {
    servidor: Arc<ServidorWebRtc>,
    pipeline: Arc<Pipeline>,
    fonte: String,
}

impl http::Rotas for Rotas {
    fn offer(&self, sdp: &str) -> Result<String, String> {
        self.servidor.responder(sdp).map_err(|e| e.to_string())
    }

    fn info(&self) -> String {
        let e = &self.pipeline.estatisticas;
        let cod = self.pipeline.codificador();
        serde_json::json!({
            "codificador": cod.map(|c| c.fabrica()).unwrap_or("nenhum"),
            "hardware": cod.is_some_and(|c| c.hardware()),
            "clientes": self.servidor.clientes(),
            "quadros_video": e.quadros_video.load(Ordering::Relaxed),
            "quadros_chave": e.quadros_chave.load(Ordering::Relaxed),
            "bytes_video": e.bytes_video.load(Ordering::Relaxed),
            "pacotes_audio": e.pacotes_audio.load(Ordering::Relaxed),
            "iguais_descartados": e.iguais_descartados.load(Ordering::Relaxed),
            "excesso_fps_descartados": e.excesso_fps_descartados.load(Ordering::Relaxed),
            "udp": self.servidor.endereco().to_string(),
            "fonte": self.fonte,
            "erro": self.pipeline.erro(),
        })
        .to_string()
    }
}

/// A prova rodando. Soltar = parar tudo (links do PipeWire somem junto).
pub struct Prova {
    pub http: http::ServidorHttp,
    pub servidor: Arc<ServidorWebRtc>,
    pub pipeline: Arc<Pipeline>,
    _audio: Vec<CapturaAudio>,
    #[cfg(target_os = "linux")]
    _sessao_tela: Option<bifrost_capture::SessaoTela>,
    #[cfg(target_os = "linux")]
    _sessao_camera: Option<bifrost_capture::SessaoCamera>,
    _runtime: Option<tokio::runtime::Runtime>,
}

impl Prova {
    /// Endereço da página.
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/", self.http.endereco.port())
    }
}

/// Nó do portal: fd do remote do PipeWire + id do nó.
#[cfg(unix)]
type NoPortal = (std::os::fd::OwnedFd, u32);
#[cfg(not(unix))]
type NoPortal = std::convert::Infallible;

/// Erro da prova, em texto (é um binário de teste).
pub type Resultado<T> = Result<T, String>;

/// Monta a prova 1.
pub fn iniciar(op: Opcoes) -> Resultado<Prova> {
    let mut audio_capturas = Vec::new();
    let mut runtime = None;
    #[cfg(target_os = "linux")]
    let mut sessao_tela = None;
    #[cfg(target_os = "linux")]
    let mut sessao_camera = None;

    let codificador = match &op.codificador {
        Some(n) => Some(
            Codificador::pelo_nome(n).ok_or_else(|| format!("codificador desconhecido: {n}"))?,
        ),
        None => None,
    };

    // Vídeo: `None` = fonte de teste; `Some((fd, nó))` = nó do portal (o fd é duplicado a
    // cada tentativa de montar a pipeline). Áudio: `audio_real` = blocos do PipeWire.
    let audio_real = !op.teste;
    let (pw_no, mut fonte): (Option<NoPortal>, String) = if op.teste {
        (None, "teste (videotestsrc + audiotestsrc)".to_string())
    } else if op.teste_video {
        (None, "vídeo de teste (videotestsrc)".to_string())
    } else {
        #[cfg(target_os = "linux")]
        {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(1)
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?;
            let (fonte_pw, desc) = if op.camera {
                let s = rt
                    .block_on(bifrost_capture::pedir_camera())
                    .map_err(|e| e.to_string())?;
                let (f, nome) = s.cameras.first().ok_or("sem câmera")?;
                let r = (
                    (f.duplicar_fd().map_err(|e| e.to_string())?, f.no),
                    format!("câmera {nome} (nó {})", f.no),
                );
                sessao_camera = Some(s);
                r
            } else {
                let s = rt
                    .block_on(bifrost_capture::pedir_tela(bifrost_capture::OpcoesTela {
                        nome_token: Some("prova-tela".into()),
                        ..Default::default()
                    }))
                    .map_err(|e| e.to_string())?;
                let f = &s.fontes[0];
                let r = (
                    (f.duplicar_fd().map_err(|e| e.to_string())?, f.no),
                    format!("tela {:?} {:?} (nó {})", f.tipo, f.tamanho, f.no),
                );
                sessao_tela = Some(s);
                r
            };
            runtime = Some(rt);
            (Some(fonte_pw), desc)
        }
        #[cfg(not(target_os = "linux"))]
        {
            return Err("sem --teste a prova 1 só roda no Linux".into());
        }
    };

    let (audio, microfone) = if audio_real {
        let selecao = if op.programas.is_empty() {
            let mut fora: Vec<Filtro> = op.excluir.iter().map(Filtro::nome).collect();
            if op.sem_discord {
                fora.extend(Filtro::discord());
            }
            Selecao::TudoMenos(fora)
        } else {
            Selecao::So(op.programas.iter().map(Filtro::nome).collect())
        };
        log::info!("áudio: {selecao:?}");
        fonte.push_str(&format!(" + áudio dos programas ({selecao:?})"));
        let cap = CapturaAudio::programas(selecao).map_err(|e| e.to_string())?;
        let audio = Some(cap.blocos().clone());
        audio_capturas.push(cap);
        let microfone = if op.microfone {
            let m = CapturaAudio::microfone(None).map_err(|e| e.to_string())?;
            let r = m.blocos().clone();
            audio_capturas.push(m);
            Some(r)
        } else {
            None
        };
        (audio, microfone)
    } else {
        (None, None)
    };

    // Monta a pipeline; com o portal, tenta DMA-BUF e, se a negociação falhar (driver ou
    // versão do GStreamer), refaz com memória comum.
    let montar =
        |dmabuf: bool| -> Resultado<(Pipeline, flume::Receiver<bifrost_media::QuadroCodificado>)> {
            let video = match &pw_no {
                None => FonteVideo::Teste {
                    largura: 1280,
                    altura: 720,
                    fps: 30,
                    padrao: "ball".into(),
                },
                #[cfg(unix)]
                Some((fd, no)) => FonteVideo::PipeWire {
                    fd: fd.try_clone().map_err(|e| e.to_string())?,
                    no: *no,
                },
                #[cfg(not(unix))]
                Some(x) => match *x {},
            };
            let (audio, microfone) = if audio_real {
                (
                    audio
                        .as_ref()
                        .map(|r: &flume::Receiver<_>| FonteAudio::Blocos(r.clone())),
                    microfone
                        .as_ref()
                        .map(|r: &flume::Receiver<_>| FonteAudio::Blocos(r.clone())),
                )
            } else {
                (
                    Some(FonteAudio::Teste { frequencia: 440.0 }),
                    op.microfone
                        .then_some(FonteAudio::Teste { frequencia: 660.0 }),
                )
            };
            Pipeline::iniciar(ConfigPipeline {
                video: Some(video),
                audio,
                microfone,
                codificador,
                bitrate_kbps: op.bitrate_kbps,
                dmabuf,
                ..Default::default()
            })
            .map_err(|e| e.to_string())
        };
    let mut tentativa = montar(!op.sem_dmabuf && pw_no.is_some())?;
    if pw_no.is_some() && !op.sem_dmabuf {
        let limite = std::time::Instant::now() + std::time::Duration::from_secs(3);
        while std::time::Instant::now() < limite
            && tentativa.0.erro().is_none()
            && tentativa
                .0
                .estatisticas
                .quadros_video
                .load(Ordering::Relaxed)
                == 0
        {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        if let Some(e) = tentativa.0.erro() {
            log::warn!("pipeline com DMA-BUF falhou ({e}); tentando com memória comum");
            drop(tentativa);
            tentativa = montar(false)?;
        } else if tentativa
            .0
            .estatisticas
            .quadros_video
            .load(Ordering::Relaxed)
            == 0
        {
            log::warn!("nenhum quadro em 3 s (tela parada?); seguindo assim mesmo");
        } else {
            log::info!("vídeo saindo; veja a linha \"vídeo da fonte\" para saber se é DMA-BUF");
        }
    }
    let (pipeline, rx) = tentativa;
    let pipeline = Arc::new(pipeline);

    let ip = op.ip_udp.unwrap_or_else(ip_local);
    let servidor = ServidorWebRtc::iniciar(
        ConfigEnvio {
            udp: SocketAddr::new(ip, 0),
            bwe: op.bwe,
            bitrate_inicial_kbps: op.bitrate_kbps,
            bitrate_max_kbps: op.bitrate_kbps.max(1000) * 2,
            ..Default::default()
        },
        rx,
        pipeline.controle(),
    )
    .map_err(|e| e.to_string())?;
    let servidor = Arc::new(servidor);

    let rotas = Arc::new(Rotas {
        servidor: servidor.clone(),
        pipeline: pipeline.clone(),
        fonte,
    });
    let http = http::iniciar(op.porta, rotas)
        .map_err(|e| format!("HTTP em 127.0.0.1:{}: {e}", op.porta))?;

    Ok(Prova {
        http,
        servidor,
        pipeline,
        _audio: audio_capturas,
        #[cfg(target_os = "linux")]
        _sessao_tela: sessao_tela,
        #[cfg(target_os = "linux")]
        _sessao_camera: sessao_camera,
        _runtime: runtime,
    })
}
