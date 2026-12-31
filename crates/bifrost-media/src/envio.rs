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
use str0m::media::{Frequency, Pt};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc, RtcConfig};

use crate::faixas::{Faixas, Relogio};
use crate::{agora_ns, ControleCodificador, Erro, QuadroCodificado};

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

struct Cliente {
    id: usize,
    rtc: Rtc,
    faixas: Faixas,
    conectado: bool,
    estimativa: Option<Bitrate>,
    criado: Instant,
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
        faixas: Faixas::default(),
        conectado: false,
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
    let mut ultimo_bitrate: Option<u32> = None;
    let mut relogio = Relogio::default();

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
            let t = relogio.tempos(&q, agora, agora_mono);
            for c in clientes.iter_mut().filter(|c| c.conectado) {
                if let Err(e) = c.faixas.escrever(&mut c.rtc, &q, t, relogio.perfil_video) {
                    log::debug!("cliente {}: write falhou: {e}", c.id);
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
                        Event::MediaAdded(m) => c.faixas.midia_adicionada(m.kind, m.mid),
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
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        // Aviso de porta inacessível no Windows.
                        | std::io::ErrorKind::ConnectionReset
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
