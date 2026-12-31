//! Repasse (SFU) com str0m.
//!
//! - Um socket UDP só; cada participante que usa o repasse é um [`Rtc`].
//!   O pacote que chega vai para o `Rtc` que o aceita ([`Rtc::accepts`]), como no
//!   exemplo `chat` do str0m.
//! - Recebe a mídia do emissor da sala e repassa os quadros (sem decodificar)
//!   para os espectadores da MESMA sala.
//! - Quando um espectador conecta (ou pede), manda PLI ao emissor.
//! - Sem TURN: descobre o próprio endereço público com STUN pelo mesmo socket e
//!   anuncia candidato host + srflx; as checagens ICE do str0m (ICE completo, não
//!   lite) abrem o NAT do homelab na direção do espectador.
//!
//! Negociação: quem usa o repasse sempre manda a OFERTA (`Sdp { para: None }`):
//! o emissor com m-lines `sendonly`, o espectador com m-lines `recvonly`. O repasse
//! só responde. Candidatos do cliente chegam por `Candidato { para: None }`; os do
//! repasse vão na resposta (e por `Candidato { de: None }` se o srflx mudar).

use std::io;
use std::net::{IpAddr, SocketAddr, UdpSocket as StdUdpSocket};
use std::time::{Duration, Instant};

use bifrost_core::proto::{DoServidor, Papel, PeerId};
use str0m::change::SdpOffer;
use str0m::media::{KeyframeRequestKind, MediaData, MediaKind, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::config::ConfigRepasse;
use crate::stun;

/// Intervalo mínimo entre dois PLI para o mesmo emissor.
const PLI_MIN: Duration = Duration::from_millis(500);
/// Máximo de candidatos remotos aceitos por participante.
const MAX_CANDIDATOS: usize = 24;
/// Tamanho máximo do SDP aceito.
const SDP_MAX: usize = 32 * 1024;

/// Pedidos da sinalização para o repasse.
#[derive(Debug)]
pub enum ComandoRepasse {
    /// Oferta SDP de um participante (o repasse responde em `saida`).
    Oferta {
        sala: String,
        peer: PeerId,
        papel: Papel,
        sdp: String,
        saida: mpsc::Sender<DoServidor>,
    },
    /// Candidato ICE trickle do participante.
    Candidato { peer: PeerId, candidato: String },
    /// O participante saiu da sala.
    Remover { peer: PeerId },
}

/// Alça para conversar com o repasse.
#[derive(Debug, Clone)]
pub struct Repasse {
    tx: mpsc::Sender<ComandoRepasse>,
    local: SocketAddr,
    publico: Option<SocketAddr>,
}

impl Repasse {
    /// Liga o repasse: abre o socket, descobre o endereço público por STUN
    /// (se configurado) e sobe o laço numa tarefa tokio.
    pub async fn iniciar(cfg: ConfigRepasse) -> io::Result<(Repasse, JoinHandle<()>)> {
        str0m::crypto::from_feature_flags().install_process_default();

        let socket = UdpSocket::bind(cfg.escuta).await?;
        let local = socket.local_addr()?;
        let host = endereco_host(local, cfg.ip_anunciado)?;

        let mut stun_srv = None;
        let mut publico = None;
        if let Some(s) = &cfg.stun {
            match stun::resolver(s, local).await {
                Some(srv) => {
                    stun_srv = Some(srv);
                    match stun::descobrir(&socket, srv, 3).await {
                        Ok(Some(p)) => {
                            tracing::info!(%p, "repasse: endereço público (srflx) descoberto");
                            publico = Some(p);
                        }
                        Ok(None) => tracing::warn!(
                            "repasse: STUN não respondeu; anunciando só o candidato host"
                        ),
                        Err(e) => tracing::warn!(%e, "repasse: falha no STUN"),
                    }
                }
                None => tracing::warn!(servidor = %s, "repasse: não consegui resolver o STUN"),
            }
        }

        let (tx, rx) = mpsc::channel(1024);
        let laco = Laco {
            socket,
            host,
            srflx: publico,
            stun_srv,
            stun_tid: None,
            prox_stun: Instant::now() + cfg.renovar_stun,
            clientes: Vec::new(),
            cfg,
            rx,
        };
        tracing::info!(%local, %host, "repasse ligado");
        let tarefa = tokio::spawn(laco.rodar());
        Ok((Repasse { tx, local, publico }, tarefa))
    }

    /// Manda um comando sem bloquear. `false` = repasse sobrecarregado ou desligado.
    pub fn enviar(&self, cmd: ComandoRepasse) -> bool {
        self.tx.try_send(cmd).is_ok()
    }

    /// Endereço local do socket UDP.
    pub fn endereco_local(&self) -> SocketAddr {
        self.local
    }

    /// Endereço público descoberto por STUN na partida.
    pub fn endereco_publico(&self) -> Option<SocketAddr> {
        self.publico
    }
}

/// Decide o IP do candidato host: o configurado, o do bind, ou o da rota padrão.
fn endereco_host(local: SocketAddr, anunciado: Option<IpAddr>) -> io::Result<SocketAddr> {
    if let Some(ip) = anunciado {
        return Ok(SocketAddr::new(ip, local.port()));
    }
    if !local.ip().is_unspecified() {
        return Ok(local);
    }
    // `connect` em UDP não manda pacote: só pergunta ao sistema qual interface usaria.
    let alvo: SocketAddr = if local.is_ipv4() {
        "192.0.2.1:9".parse().map_err(io::Error::other)?
    } else {
        "[2001:db8::1]:9".parse().map_err(io::Error::other)?
    };
    let bind: SocketAddr = if local.is_ipv4() {
        "0.0.0.0:0".parse().map_err(io::Error::other)?
    } else {
        "[::]:0".parse().map_err(io::Error::other)?
    };
    let s = StdUdpSocket::bind(bind)?;
    s.connect(alvo)?;
    Ok(SocketAddr::new(s.local_addr()?.ip(), local.port()))
}

/// O valor de `a=fingerprint:` do SDP.
fn impressao_digital(sdp: &str) -> Option<String> {
    sdp.lines()
        .find_map(|l| l.trim().strip_prefix("a=fingerprint:"))
        .map(str::to_ascii_lowercase)
}

/// Um participante no repasse.
struct Cliente {
    peer: PeerId,
    /// Impressão digital do certificado DTLS da oferta (identifica a conexão).
    digital: Option<String>,
    sala: String,
    papel: Papel,
    rtc: Rtc,
    saida: mpsc::Sender<DoServidor>,
    criado: Instant,
    conectado: bool,
    /// Emissor: m-lines que recebemos; espectador: m-lines que mandamos.
    midias: Vec<(Mid, MediaKind)>,
    /// Espectador: m-lines de vídeo que já receberam um quadro-chave (antes disso
    /// os quadros delta são descartados, o decodificador não teria referência).
    chave_ok: Vec<Mid>,
    /// Emissor: controle do PLI.
    ultimo_pli: Option<Instant>,
    pli_pendente: bool,
    candidatos: usize,
}

/// O que um cliente gerou e precisa ser levado aos outros da sala.
/// (O vetor de `Propagado` é reaproveitado a cada volta; a diferença de tamanho
/// entre variantes não custa alocação, ao contrário de pôr `MediaData` numa `Box`.)
#[allow(clippy::large_enum_variant)]
enum Propagado {
    Midia {
        sala: String,
        kind: MediaKind,
        indice: usize,
        dados: MediaData,
    },
    PedirChave {
        sala: String,
    },
}

impl Cliente {
    fn enviar_sinal(&self, m: DoServidor) {
        if self.saida.try_send(m).is_err() {
            tracing::debug!(peer = self.peer, "repasse: fila de sinalização cheia");
        }
    }

    /// Esvazia a saída do `Rtc` até o próximo timeout.
    fn poll(&mut self, socket: &UdpSocket, prop: &mut Vec<Propagado>) -> Instant {
        loop {
            if !self.rtc.is_alive() {
                return Instant::now() + Duration::from_millis(100);
            }
            match self.rtc.poll_output() {
                Ok(Output::Timeout(t)) => return t,
                Ok(Output::Transmit(t)) => {
                    // UDP: se o buffer do sistema estiver cheio, o pacote se perde
                    // (o RTP/RTCP do str0m lida com perda).
                    let _ = socket.try_send_to(&t.contents, t.destination);
                }
                Ok(Output::Event(e)) => self.evento(e, prop),
                Err(e) => {
                    tracing::warn!(peer = self.peer, ?e, "repasse: poll_output falhou");
                    self.rtc.disconnect();
                }
            }
        }
    }

    fn evento(&mut self, e: Event, prop: &mut Vec<Propagado>) {
        match e {
            Event::Connected => {
                self.conectado = true;
                tracing::info!(peer = self.peer, papel = ?self.papel, "repasse: conectado");
                if self.papel == Papel::Espectador {
                    prop.push(Propagado::PedirChave {
                        sala: self.sala.clone(),
                    });
                }
            }
            Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                tracing::info!(peer = self.peer, "repasse: ICE desconectou");
                self.rtc.disconnect();
            }
            Event::MediaAdded(m) => self.midias.push((m.mid, m.kind)),
            Event::MediaData(d) if self.papel == Papel::Emissor => {
                let Some(kind) = self
                    .midias
                    .iter()
                    .find(|(m, _)| *m == d.mid)
                    .map(|(_, k)| *k)
                else {
                    return;
                };
                let indice = self
                    .midias
                    .iter()
                    .filter(|(_, k)| *k == kind)
                    .position(|(m, _)| *m == d.mid)
                    .unwrap_or(0);
                // Perda no caminho emissor→repasse: pede quadro-chave (com limite).
                if kind == MediaKind::Video && !d.contiguous {
                    self.pedir_chave(Instant::now());
                }
                prop.push(Propagado::Midia {
                    sala: self.sala.clone(),
                    kind,
                    indice,
                    dados: d,
                });
            }
            Event::KeyframeRequest(_) if self.papel == Papel::Espectador => {
                prop.push(Propagado::PedirChave {
                    sala: self.sala.clone(),
                });
            }
            _ => {}
        }
    }

    /// Emissor: pede quadro-chave em todas as m-lines de vídeo (com limite de taxa).
    fn pedir_chave(&mut self, agora: Instant) {
        if self
            .ultimo_pli
            .is_some_and(|t| agora.saturating_duration_since(t) < PLI_MIN)
        {
            self.pli_pendente = true;
            return;
        }
        self.pli_pendente = false;
        self.ultimo_pli = Some(agora);
        let videos: Vec<Mid> = self
            .midias
            .iter()
            .filter(|(_, k)| *k == MediaKind::Video)
            .map(|(m, _)| *m)
            .collect();
        for mid in videos {
            if let Some(mut w) = self.rtc.writer(mid) {
                if let Err(e) = w.request_keyframe(None, KeyframeRequestKind::Pli) {
                    tracing::debug!(?e, "repasse: PLI não foi possível");
                } else {
                    tracing::debug!(peer = self.peer, "repasse: PLI ao emissor");
                }
            }
        }
    }

    /// Espectador: escreve um quadro do emissor.
    fn escrever(&mut self, kind: MediaKind, indice: usize, d: &MediaData) {
        if !self.conectado {
            return;
        }
        let Some(mid) = self
            .midias
            .iter()
            .filter(|(_, k)| *k == kind)
            .nth(indice)
            .map(|(m, _)| *m)
        else {
            return;
        };
        if kind == MediaKind::Video && !self.chave_ok.contains(&mid) {
            if !d.is_keyframe() {
                return;
            }
            self.chave_ok.push(mid);
        }
        let Some(w) = self.rtc.writer(mid) else {
            return;
        };
        let Some(pt) = w.match_params(d.params) else {
            return;
        };
        if let Err(e) = w.write(pt, d.network_time, d.time, d.data.clone()) {
            tracing::warn!(
                peer = self.peer,
                ?e,
                "repasse: falha ao escrever; desconectando"
            );
            self.rtc.disconnect();
        }
    }
}

struct Laco {
    socket: UdpSocket,
    host: SocketAddr,
    srflx: Option<SocketAddr>,
    stun_srv: Option<SocketAddr>,
    stun_tid: Option<stun::Transacao>,
    prox_stun: Instant,
    clientes: Vec<Cliente>,
    cfg: ConfigRepasse,
    rx: mpsc::Receiver<ComandoRepasse>,
}

impl Laco {
    async fn rodar(mut self) {
        let mut buf = vec![0u8; 2000];
        let mut prop = Vec::new();
        loop {
            // Tira quem morreu ou não conectou no prazo.
            let prazo = self.cfg.prazo_conectar;
            self.clientes.retain(|c| {
                let fica = c.rtc.is_alive() && (c.conectado || c.criado.elapsed() < prazo);
                if !fica {
                    tracing::info!(peer = c.peer, "repasse: participante removido");
                }
                fica
            });

            let agora = Instant::now();
            let mut proximo = agora + Duration::from_millis(100);
            for c in self.clientes.iter_mut() {
                if c.pli_pendente {
                    if let Some(t) = c.ultimo_pli {
                        if agora.saturating_duration_since(t) >= PLI_MIN {
                            c.pedir_chave(agora);
                        } else {
                            proximo = proximo.min(t + PLI_MIN);
                        }
                    }
                }
                proximo = proximo.min(c.poll(&self.socket, &mut prop));
            }
            if !prop.is_empty() {
                for p in prop.drain(..) {
                    self.propagar(p);
                }
                // Anda o relógio já: o str0m só solta o que foi escrito num timeout,
                // e esperar o próximo acordar somaria até 1 ms+ por quadro.
                self.andar_relogio();
                continue;
            }
            if self.stun_srv.is_some() {
                if agora >= self.prox_stun {
                    self.renovar_stun();
                }
                proximo = proximo.min(self.prox_stun);
            }

            let espera = proximo
                .saturating_duration_since(Instant::now())
                .max(Duration::from_millis(1));
            tokio::select! {
                cmd = self.rx.recv() => match cmd {
                    Some(cmd) => self.comando(cmd),
                    None => {
                        tracing::info!("repasse: sinalização encerrou; desligando");
                        break;
                    }
                },
                r = self.socket.recv_from(&mut buf) => match r {
                    Ok((n, origem)) => self.recebido(&buf[..n], origem),
                    Err(e) => tracing::debug!(%e, "repasse: erro no recv"),
                },
                _ = tokio::time::sleep(espera) => {}
            }

            self.andar_relogio();
        }
        for c in self.clientes.iter_mut() {
            c.rtc.disconnect();
        }
    }

    fn andar_relogio(&mut self) {
        let agora = Instant::now();
        for c in self.clientes.iter_mut() {
            if c.rtc.is_alive() {
                if let Err(e) = c.rtc.handle_input(Input::Timeout(agora)) {
                    tracing::warn!(peer = c.peer, ?e, "repasse: erro no timeout");
                    c.rtc.disconnect();
                }
            }
        }
    }

    fn renovar_stun(&mut self) {
        self.prox_stun = Instant::now() + self.cfg.renovar_stun;
        let Some(srv) = self.stun_srv else { return };
        let (tid, pedido) = stun::pedido_binding();
        self.stun_tid = Some(tid);
        let _ = self.socket.try_send_to(&pedido, srv);
    }

    fn recebido(&mut self, pacote: &[u8], origem: SocketAddr) {
        // Resposta ao nosso STUN (só do servidor configurado e com a nossa transação).
        if let (Some(srv), Some(tid)) = (self.stun_srv, self.stun_tid) {
            if origem == srv && stun::eh_resposta_de(pacote, &tid) {
                self.stun_tid = None;
                if let Some(novo) = stun::ler_resposta(pacote, &tid) {
                    self.srflx_mudou(novo);
                }
                return;
            }
        }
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
        if let Some(c) = self.clientes.iter_mut().find(|c| c.rtc.accepts(&entrada)) {
            if let Err(e) = c.rtc.handle_input(entrada) {
                tracing::warn!(
                    peer = c.peer,
                    ?e,
                    "repasse: entrada inválida; desconectando"
                );
                c.rtc.disconnect();
            }
        }
    }

    fn srflx_mudou(&mut self, novo: SocketAddr) {
        if self.srflx == Some(novo) {
            return;
        }
        tracing::info!(%novo, antigo = ?self.srflx, "repasse: endereço público mudou");
        self.srflx = Some(novo);
        if novo == self.host {
            return;
        }
        for c in self.clientes.iter_mut() {
            if let Ok(cand) = Candidate::server_reflexive(novo, self.host, "udp") {
                let texto = cand.to_sdp_string();
                if c.rtc.add_local_candidate(cand).is_some() {
                    c.enviar_sinal(DoServidor::Candidato {
                        de: None,
                        candidato: texto,
                    });
                }
            }
        }
    }

    fn propagar(&mut self, p: Propagado) {
        match p {
            Propagado::Midia {
                sala,
                kind,
                indice,
                dados,
            } => {
                for c in self.clientes.iter_mut() {
                    if c.papel == Papel::Espectador && c.sala == sala {
                        c.escrever(kind, indice, &dados);
                    }
                }
            }
            Propagado::PedirChave { sala } => {
                let agora = Instant::now();
                if let Some(e) = self
                    .clientes
                    .iter_mut()
                    .find(|c| c.papel == Papel::Emissor && c.sala == sala)
                {
                    e.pedir_chave(agora);
                }
            }
        }
    }

    fn comando(&mut self, cmd: ComandoRepasse) {
        match cmd {
            ComandoRepasse::Oferta {
                sala,
                peer,
                papel,
                sdp,
                saida,
            } => self.oferta(sala, peer, papel, sdp, saida),
            ComandoRepasse::Candidato { peer, candidato } => {
                let Some(c) = self.clientes.iter_mut().find(|c| c.peer == peer) else {
                    return;
                };
                let t = candidato.trim();
                let t = t.strip_prefix("a=").unwrap_or(t);
                if t.is_empty() || t.len() > 512 {
                    return;
                }
                if c.candidatos >= MAX_CANDIDATOS {
                    tracing::debug!(peer, "repasse: candidatos demais; ignorando");
                    return;
                }
                match Candidate::from_sdp_string(t) {
                    Ok(cand) => {
                        c.candidatos += 1;
                        c.rtc.add_remote_candidate(cand);
                    }
                    // Ex.: candidatos mDNS (.local) do navegador.
                    Err(e) => tracing::debug!(?e, "repasse: candidato ignorado"),
                }
            }
            ComandoRepasse::Remover { peer } => {
                self.clientes.retain_mut(|c| {
                    if c.peer == peer {
                        c.rtc.disconnect();
                        false
                    } else {
                        true
                    }
                });
            }
        }
    }

    fn oferta(
        &mut self,
        sala: String,
        peer: PeerId,
        papel: Papel,
        sdp: String,
        saida: mpsc::Sender<DoServidor>,
    ) {
        let recusar = |motivo: &str| {
            let _ = saida.try_send(DoServidor::Recusado {
                motivo: format!("repasse: {motivo}"),
            });
        };
        if sdp.len() > SDP_MAX {
            return recusar("SDP grande demais");
        }
        let oferta = match SdpOffer::from_sdp_string(&sdp) {
            Ok(o) => o,
            Err(e) => {
                tracing::debug!(?e, "repasse: SDP inválido");
                return recusar("SDP inválido");
            }
        };

        // Certificado novo = conexão nova (quem refaz a oferta cria outro `Rtc`): não dá
        // para renegociar no antigo, que sai para dar lugar.
        let digital = impressao_digital(&sdp);
        self.clientes.retain_mut(|c| {
            let fica = c.peer != peer || c.digital == digital;
            if !fica {
                c.rtc.disconnect();
            }
            fica
        });

        // Renegociação de quem já está aqui.
        if let Some(c) = self.clientes.iter_mut().find(|c| c.peer == peer) {
            if c.sala != sala || c.papel != papel {
                return recusar("participante já está em outra sala");
            }
            match c.rtc.sdp_api().accept_offer(oferta) {
                Ok(resposta) => c.enviar_sinal(DoServidor::Sdp {
                    de: None,
                    sdp: resposta.to_sdp_string(),
                }),
                Err(e) => {
                    tracing::debug!(?e, "repasse: renegociação recusada");
                    recusar("oferta recusada");
                }
            }
            return;
        }

        if self.clientes.len() >= self.cfg.max_total {
            return recusar("cheio");
        }
        if self.clientes.iter().filter(|c| c.sala == sala).count() >= self.cfg.max_por_sala {
            return recusar("sala cheia no repasse");
        }
        if papel == Papel::Emissor
            && self
                .clientes
                .iter()
                .any(|c| c.sala == sala && c.papel == Papel::Emissor)
        {
            return recusar("a sala já tem emissor no repasse");
        }

        let agora = Instant::now();
        let mut rtc = Rtc::builder().build(agora);
        match Candidate::host(self.host, "udp") {
            Ok(c) => {
                rtc.add_local_candidate(c);
            }
            Err(e) => {
                tracing::error!(?e, host = %self.host, "repasse: candidato host inválido");
                return recusar("erro interno");
            }
        }
        if let Some(pub_) = self.srflx.filter(|p| *p != self.host) {
            if let Ok(c) = Candidate::server_reflexive(pub_, self.host, "udp") {
                rtc.add_local_candidate(c);
            }
        }
        let resposta = match rtc.sdp_api().accept_offer(oferta) {
            Ok(r) => r,
            Err(e) => {
                tracing::debug!(?e, "repasse: oferta recusada");
                return recusar("oferta recusada");
            }
        };
        let c = Cliente {
            peer,
            digital,
            sala,
            papel,
            rtc,
            saida,
            criado: agora,
            conectado: false,
            midias: Vec::new(),
            chave_ok: Vec::new(),
            ultimo_pli: None,
            pli_pendente: false,
            candidatos: 0,
        };
        c.enviar_sinal(DoServidor::Sdp {
            de: None,
            sdp: resposta.to_sdp_string(),
        });
        tracing::info!(peer, papel = ?papel, "repasse: participante novo");
        self.clientes.push(c);
    }
}
