//! Envio WebRTC com `str0m` (sans-IO) para navegadores.
//!
//! Um laço numa thread própria cuida de **um socket UDP** e de todos os clientes (como o
//! exemplo `chat` do str0m): cada pacote que chega vai para o `Rtc` que o aceita
//! (`Rtc::accepts`). A sinalização é a do exemplo `http-post`: quem chama
//! [`ServidorWebRtc::responder`] passa o SDP offer do navegador e recebe o answer; os
//! candidatos ICE vão dentro do SDP (o nosso é o host do socket; o do navegador o str0m
//! aprende pelo STUN que chega, como candidato peer-reflexive).
//!
//! Mídia: cada [`QuadroCodificado`] vira `writer(mid).write(pt, wallclock, rtp_time,
//! dados)`. O vídeo de um cliente só começa num quadro-chave (antes disso ele não
//! decodifica nada); cliente novo e PLI/FIR pedem um IDR à pipeline. Com `bwe`, a
//! estimativa de banda do str0m (TWCC) ajusta o bitrate do codificador (o menor entre os
//! clientes).

use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use str0m::bwe::{Bitrate, BweKind};
use str0m::change::SdpOffer;
use str0m::format::{Codec, FormatParams};
use str0m::media::{Frequency, MediaKind, MediaTime, Mid, Pt};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc, RtcConfig};

use crate::{agora_ns, h264, ControleCodificador, Erro, QuadroCodificado, TipoMidia};

/// Configuração do envio.
#[derive(Debug, Clone)]
pub struct ConfigEnvio {
    /// Endereço do socket UDP (IP de uma interface; porta 0 = qualquer).
    pub udp: SocketAddr,
    /// Ajustar o bitrate pela estimativa de banda (TWCC).
    pub bwe: bool,
    pub bitrate_inicial_kbps: u32,
    pub bitrate_min_kbps: u32,
    pub bitrate_max_kbps: u32,
}

impl Default for ConfigEnvio {
    fn default() -> Self {
        Self {
            udp: "127.0.0.1:0".parse().expect("endereço fixo válido"),
            bwe: true,
            bitrate_inicial_kbps: 6000,
            bitrate_min_kbps: 500,
            bitrate_max_kbps: 20_000,
        }
    }
}

/// Monta o `RtcConfig` usado aqui: só H.264 e Opus (estéreo, FEC, 10 ms).
pub fn rtc_config(bwe_inicial_kbps: Option<u32>) -> RtcConfig {
    let mut cfg = RtcConfig::new().clear_codecs().enable_h264(true);
    cfg.codec_config().add_config(
        Pt::from(111u8),
        None,
        Codec::Opus,
        Frequency::FORTY_EIGHT_KHZ,
        Some(2),
        FormatParams {
            min_p_time: Some(10),
            use_inband_fec: Some(true),
            stereo: Some(true),
            sprop_stereo: Some(true),
            ..Default::default()
        },
    );
    if let Some(k) = bwe_inicial_kbps {
        cfg = cfg.enable_bwe(Some(Bitrate::kbps(k as u64)));
    }
    cfg
}

/// Converte instante monotônico (ns) para `Instant`.
fn instante(pts_ns: u64, agora_mono: u64, agora: Instant) -> Instant {
    if pts_ns <= agora_mono {
        agora
            .checked_sub(Duration::from_nanos(agora_mono - pts_ns))
            .unwrap_or(agora)
    } else {
        agora + Duration::from_nanos(pts_ns - agora_mono)
    }
}

struct Cliente {
    id: usize,
    rtc: Rtc,
    video: Option<Mid>,
    audio: Option<Mid>,
    microfone: Option<Mid>,
    conectado: bool,
    /// Já mandou um quadro-chave para este cliente?
    video_iniciado: bool,
    pt_video: Option<Pt>,
    pt_audio: Option<Pt>,
    estimativa: Option<Bitrate>,
    criado: Instant,
}

/// Escolhe o PT de H.264 que bate com o perfil do stream (66 = baseline, 77 = main,
/// 100 = high); se nenhum bater, qualquer um com packetization-mode=1.
fn escolher_pt_video(rtc: &mut Rtc, mid: Mid, perfil: Option<(u8, u8, u8)>) -> Option<Pt> {
    let w = rtc.writer(mid)?;
    let h264: Vec<_> = w
        .payload_params()
        .filter(|p| p.spec().codec == Codec::H264 && p.spec().format.packetization_mode == Some(1))
        .collect();
    let quer = perfil.map(|(p, _, _)| p);
    h264.iter()
        .find(|p| p.spec().format.profile_level_id.map(|id| (id >> 16) as u8) == quer)
        .or(h264.first())
        .map(|p| p.pt())
}

fn escolher_pt_audio(rtc: &mut Rtc, mid: Mid) -> Option<Pt> {
    let w = rtc.writer(mid)?;
    let pt = w
        .payload_params()
        .find(|p| p.spec().codec == Codec::Opus)
        .map(|p| p.pt());
    pt
}

enum Pedido {
    Offer {
        sdp: String,
        resposta: flume::Sender<Result<String, Erro>>,
    },
}

/// Servidor WebRTC rodando. Soltar = parar.
pub struct ServidorWebRtc {
    pedidos: flume::Sender<Pedido>,
    parar: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    endereco: SocketAddr,
    clientes: Arc<AtomicUsize>,
}

impl ServidorWebRtc {
    /// Sobe o socket e o laço. `midia` são os quadros da pipeline; `controle` recebe
    /// pedidos de quadro-chave e de bitrate.
    pub fn iniciar(
        cfg: ConfigEnvio,
        midia: flume::Receiver<QuadroCodificado>,
        controle: Arc<dyn ControleCodificador>,
    ) -> Result<Self, Erro> {
        let socket = UdpSocket::bind(cfg.udp)?;
        let endereco = socket.local_addr()?;
        let (tx, rx) = flume::unbounded();
        let parar = Arc::new(AtomicBool::new(false));
        let clientes = Arc::new(AtomicUsize::new(0));
        let p = parar.clone();
        let c = clientes.clone();
        let thread = std::thread::Builder::new()
            .name("bifrost-webrtc".into())
            .spawn(move || {
                if let Err(e) = laco(cfg, socket, rx, midia, controle, &p, &c) {
                    log::error!("laço WebRTC terminou: {e}");
                }
            })?;
        log::info!("WebRTC escutando em udp://{endereco}");
        Ok(Self {
            pedidos: tx,
            parar,
            thread: Some(thread),
            endereco,
            clientes,
        })
    }

    /// Endereço UDP local (o candidato host anunciado).
    pub fn endereco(&self) -> SocketAddr {
        self.endereco
    }

    /// Clientes conectados agora.
    pub fn clientes(&self) -> usize {
        self.clientes.load(Ordering::Relaxed)
    }

    /// Recebe o SDP offer do navegador e devolve o SDP answer.
    pub fn responder(&self, offer_sdp: &str) -> Result<String, Erro> {
        let (tx, rx) = flume::bounded(1);
        self.pedidos
            .send(Pedido::Offer {
                sdp: offer_sdp.to_string(),
                resposta: tx,
            })
            .map_err(|_| Erro::Terminou)?;
        rx.recv_timeout(Duration::from_secs(5))
            .map_err(|_| Erro::Terminou)?
    }
}

impl Drop for ServidorWebRtc {
    fn drop(&mut self) {
        self.parar.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn aceitar_offer(
    cfg: &ConfigEnvio,
    local: SocketAddr,
    sdp: &str,
    id: usize,
) -> Result<(Cliente, String), Erro> {
    let offer =
        SdpOffer::from_sdp_string(sdp).map_err(|e| Erro::Rtc(format!("offer inválido: {e}")))?;
    let mut rtc = rtc_config(cfg.bwe.then_some(cfg.bitrate_inicial_kbps)).build(Instant::now());
    let cand = Candidate::host(local, "udp").map_err(|e| Erro::Rtc(e.to_string()))?;
    rtc.add_local_candidate(cand);
    let answer = rtc.sdp_api().accept_offer(offer)?;
    if cfg.bwe {
        rtc.bwe().set_bitrate(
            Bitrate::kbps(cfg.bitrate_min_kbps as u64),
            Bitrate::kbps(cfg.bitrate_max_kbps as u64),
        );
    }
    let cliente = Cliente {
        id,
        rtc,
        video: None,
        audio: None,
        microfone: None,
        conectado: false,
        video_iniciado: false,
        pt_video: None,
        pt_audio: None,
        estimativa: None,
        criado: Instant::now(),
    };
    Ok((cliente, answer.to_sdp_string()))
}

#[allow(clippy::too_many_arguments)]
fn laco(
    cfg: ConfigEnvio,
    socket: UdpSocket,
    pedidos: flume::Receiver<Pedido>,
    midia: flume::Receiver<QuadroCodificado>,
    controle: Arc<dyn ControleCodificador>,
    parar: &AtomicBool,
    n_clientes: &AtomicUsize,
) -> Result<(), Erro> {
    let local = socket.local_addr()?;
    let mut clientes: Vec<Cliente> = Vec::new();
    let mut proximo_id = 0usize;
    let mut buf = vec![0u8; 2000];
    let mut perfil_video: Option<(u8, u8, u8)> = None;
    let mut ultimo_bitrate: Option<u32> = None;
    // Base dos tempos RTP (primeiro quadro de cada tipo).
    let mut base_video: Option<u64> = None;
    let mut base_audio: Option<u64> = None;

    while !parar.load(Ordering::Relaxed) {
        // 1. Offers novos.
        while let Ok(Pedido::Offer { sdp, resposta }) = pedidos.try_recv() {
            // As m-lines do offer chegam como `MediaAdded`: vídeo, áudio, microfone.
            let r = aceitar_offer(&cfg, local, &sdp, proximo_id).map(|(c, answer)| {
                proximo_id += 1;
                clientes.push(c);
                answer
            });
            let _ = resposta.send(r);
        }

        // 2. Mídia pronta.
        let agora = Instant::now();
        let agora_mono = agora_ns();
        while let Ok(q) = midia.try_recv() {
            if q.tipo == TipoMidia::Video && q.chave && perfil_video.is_none() {
                perfil_video = h264::perfil(&q.dados);
            }
            let base = match q.tipo {
                TipoMidia::Video => *base_video.get_or_insert(q.pts_ns),
                _ => *base_audio.get_or_insert(q.pts_ns),
            };
            let rel = q.pts_ns.saturating_sub(base);
            let wallclock = instante(q.pts_ns, agora_mono, agora);
            for c in clientes.iter_mut().filter(|c| c.conectado) {
                let (mid, pt, rtp) = match q.tipo {
                    TipoMidia::Video => {
                        if !c.video_iniciado {
                            if !q.chave {
                                continue;
                            }
                            c.video_iniciado = true;
                        }
                        if c.pt_video.is_none() {
                            if let Some(m) = c.video {
                                c.pt_video = escolher_pt_video(&mut c.rtc, m, perfil_video);
                            }
                        }
                        (
                            c.video,
                            c.pt_video,
                            MediaTime::from_90khz(rel * 9 / 100_000),
                        )
                    }
                    TipoMidia::Audio | TipoMidia::Microfone => {
                        let mid = if q.tipo == TipoMidia::Audio {
                            c.audio
                        } else {
                            c.microfone
                        };
                        let pt = match (c.pt_audio, mid) {
                            (Some(p), _) => Some(p),
                            (None, Some(m)) => {
                                c.pt_audio = escolher_pt_audio(&mut c.rtc, m);
                                c.pt_audio
                            }
                            _ => None,
                        };
                        (
                            mid,
                            pt,
                            MediaTime::new(rel * 48 / 1_000_000, Frequency::FORTY_EIGHT_KHZ),
                        )
                    }
                };
                let (Some(mid), Some(pt)) = (mid, pt) else {
                    continue;
                };
                if let Some(w) = c.rtc.writer(mid) {
                    if let Err(e) = w.write(pt, wallclock, rtp, q.dados.clone()) {
                        log::debug!("cliente {}: write falhou: {e}", c.id);
                    }
                }
            }
        }

        // 3. Saída de cada cliente até o próximo timeout.
        let mut proximo = Instant::now() + Duration::from_millis(100);
        let mut pedir_chave = false;
        for c in clientes.iter_mut() {
            loop {
                match c.rtc.poll_output() {
                    Ok(Output::Timeout(t)) => {
                        // Timeout já vencido: entrega na hora e continua. O pacer (com
                        // BWE) só libera o próximo pacote depois de um timeout; esperar o
                        // socket aqui limitaria a ~1 pacote por volta do laço.
                        let agora = Instant::now();
                        if t <= agora {
                            if let Err(e) = c.rtc.handle_input(Input::Timeout(agora)) {
                                log::debug!("cliente {}: timeout: {e}", c.id);
                                break;
                            }
                            continue;
                        }
                        proximo = proximo.min(t);
                        break;
                    }
                    Ok(Output::Transmit(t)) => {
                        let _ = socket.send_to(&t.contents, t.destination);
                    }
                    Ok(Output::Event(ev)) => match ev {
                        Event::Connected => {
                            log::info!("cliente {} conectado", c.id);
                            c.conectado = true;
                            pedir_chave = true;
                        }
                        Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                            log::info!("cliente {} desconectou", c.id);
                            c.rtc.disconnect();
                        }
                        Event::MediaAdded(m) => match m.kind {
                            MediaKind::Video if c.video.is_none() => c.video = Some(m.mid),
                            MediaKind::Audio if c.audio.is_none() => c.audio = Some(m.mid),
                            MediaKind::Audio if c.microfone.is_none() => c.microfone = Some(m.mid),
                            _ => {}
                        },
                        Event::KeyframeRequest(_) => pedir_chave = true,
                        Event::EgressBitrateEstimate(BweKind::Twcc { estimate, .. }) => {
                            c.estimativa = Some(estimate);
                        }
                        _ => {}
                    },
                    Err(e) => {
                        log::warn!("cliente {}: {e}", c.id);
                        c.rtc.disconnect();
                        break;
                    }
                }
            }
        }
        // Quem não conectou em 30 s (ICE falhou, aba fechada antes) sai da lista.
        for c in clientes
            .iter_mut()
            .filter(|c| !c.conectado && c.criado.elapsed() > Duration::from_secs(30))
        {
            log::info!("cliente {} não conectou em 30 s; descartado", c.id);
            c.rtc.disconnect();
        }
        clientes.retain(|c| c.rtc.is_alive());
        n_clientes.store(
            clientes.iter().filter(|c| c.conectado).count(),
            Ordering::Relaxed,
        );
        if pedir_chave {
            controle.pedir_quadro_chave();
        }

        // 4. Bitrate: o menor entre os clientes, descontando ~10 % e o áudio.
        if cfg.bwe {
            if let Some(min) = clientes
                .iter()
                .filter_map(|c| c.estimativa)
                .map(|b| b.as_u64())
                .min()
            {
                let kbps = ((min as f64 * 0.9) / 1000.0) as u32;
                let kbps = kbps
                    .saturating_sub(160)
                    .clamp(cfg.bitrate_min_kbps, cfg.bitrate_max_kbps);
                // Só muda com diferença de 5 % (o codificador não gosta de mudanças miúdas).
                if ultimo_bitrate.is_none_or(|u| u.abs_diff(kbps) * 20 > u) {
                    log::debug!("bitrate -> {kbps} kbit/s");
                    controle.definir_bitrate(kbps);
                    ultimo_bitrate = Some(kbps);
                }
            }
        }

        // 5. Rede: espera no máximo 2 ms (para a mídia nova não esperar).
        let espera = proximo
            .saturating_duration_since(Instant::now())
            .clamp(Duration::from_micros(500), Duration::from_millis(2));
        socket.set_read_timeout(Some(espera))?;
        buf.resize(2000, 0);
        match socket.recv_from(&mut buf) {
            Ok((n, origem)) => {
                let Ok(conteudo) = buf[..n].try_into() else {
                    continue;
                };
                let entrada = Input::Receive(
                    Instant::now(),
                    Receive {
                        proto: Protocol::Udp,
                        source: origem,
                        destination: local,
                        contents: conteudo,
                    },
                );
                if let Some(c) = clientes.iter_mut().find(|c| c.rtc.accepts(&entrada)) {
                    if let Err(e) = c.rtc.handle_input(entrada) {
                        log::debug!("cliente {}: entrada: {e}", c.id);
                    }
                }
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(e) => return Err(e.into()),
        }

        // 6. Timeouts vencidos.
        let agora = Instant::now();
        for c in clientes.iter_mut() {
            if let Err(e) = c.rtc.handle_input(Input::Timeout(agora)) {
                log::debug!("cliente {}: timeout: {e}", c.id);
            }
        }
    }
    Ok(())
}
