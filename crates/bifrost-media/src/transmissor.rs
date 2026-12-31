//! Transmissor: os quadros já codificados da pipeline para N espectadores, P2P.
//!
//! Um laço numa thread própria cuida de **um socket UDP** e de um [`Rtc`] do str0m por
//! espectador (como o [`envio`](crate::envio) da prova 1). A diferença é a
//! sinalização: aqui cada espectador tem um [`PeerId`] (o do `bifrost-server`), a
//! oferta e os candidatos chegam pela sinalização (`bifrost-sinal`) e o transmissor
//! avisa o que acontece por um canal de [`EventoTransmissor`].
//!
//! # Rede (sem TURN, sem porta aberta)
//!
//! - Candidato **host**: o IP do bind, ou o da interface da rota padrão quando o bind é
//!   `0.0.0.0` (ou o [`ConfigTransmissor::ip_host`] dado).
//! - Candidato **srflx**: o endereço público do MESMO socket, descoberto por STUN
//!   (cliente mínimo em [`crate::stun`]). O pedido é renovado a cada
//!   [`ConfigTransmissor::renovar_stun`] para manter o mapeamento do NAT. Se o
//!   endereço mudar, os espectadores já ligados recebem o candidato novo por
//!   [`EventoTransmissor::CandidatoLocal`] (trickle).
//! - O str0m é ICE completo (não lite): manda checagens para os candidatos do
//!   espectador, o que abre o NAT de cá na direção dele (furo de NAT dos dois lados).
//!
//! # Bitrate
//!
//! Com `bwe`, cada `Rtc` estima a banda de saída por TWCC; o codificador recebe a
//! **menor** estimativa entre os espectadores ligados (menos 10 % e menos o áudio).
//! Quem tem banda sobrando recebe a mesma qualidade de quem tem menos: com um
//! codificador só, é o que dá (camadas/simulcast ficam para depois).
//!
//! # Repasse
//!
//! [`Transmissor::publicar_async`] manda a mesma mídia ao repasse do servidor, como mais
//! um par da lista ([`REPASSE`]). Ali os papéis se invertem: a oferta sai daqui e o
//! repasse responde ([`Transmissor::resposta_do_repasse`]).

use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub use bifrost_core::proto::PeerId;
use str0m::bwe::{Bitrate, BweKind};
use str0m::change::{SdpAnswer, SdpOffer, SdpPendingOffer};
use str0m::media::{Direction, MediaKind};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc};

use crate::envio::rtc_config;
use crate::faixas::{Faixas, Relogio};
use crate::stun;
use crate::{agora_ns, ControleCodificador, Erro, QuadroCodificado};

/// O repasse do servidor na lista de pares (o servidor numera as pessoas a partir de 1).
/// Não conta como espectador.
pub const REPASSE: PeerId = 0;

/// Tamanho máximo de um SDP aceito.
const SDP_MAX: usize = 32 * 1024;
/// Candidatos remotos aceitos por espectador.
const MAX_CANDIDATOS: usize = 24;
/// Tamanho máximo de uma linha de candidato.
const CANDIDATO_MAX: usize = 512;
/// Fila de eventos (cheia = eventos novos se perdem, com aviso no log).
const FILA_EVENTOS: usize = 1024;

/// Configuração do transmissor.
#[derive(Debug, Clone)]
pub struct ConfigTransmissor {
    /// Endereço do socket UDP. Padrão `0.0.0.0:0` (todas as interfaces, porta livre).
    pub udp: SocketAddr,
    /// IP anunciado no candidato host. `None` = o do bind ou, com bind em `0.0.0.0`,
    /// o da interface da rota padrão.
    pub ip_host: Option<IpAddr>,
    /// Servidores STUN (`stun:host:porta`). Vazio = só o candidato host. O primeiro
    /// que resolver é usado. Também dá para trocar depois com
    /// [`Transmissor::definir_stun`] (o servidor manda a lista no `bemvindo`).
    pub stun: Vec<String>,
    /// Ajustar o bitrate pela estimativa de banda (TWCC).
    pub bwe: bool,
    pub bitrate_inicial_kbps: u32,
    pub bitrate_min_kbps: u32,
    pub bitrate_max_kbps: u32,
    /// Espectadores ao mesmo tempo (o upload de casa é o limite real).
    pub max_espectadores: usize,
    /// Quem não conectar (ICE + DTLS) neste prazo é descartado.
    pub prazo_conectar: Duration,
    /// Intervalo das estatísticas por espectador.
    pub intervalo_estatisticas: Duration,
    /// Intervalo para renovar o STUN (mantém o mapeamento do NAT aberto).
    pub renovar_stun: Duration,
}

impl Default for ConfigTransmissor {
    fn default() -> Self {
        Self {
            udp: SocketAddr::from(([0, 0, 0, 0], 0)),
            ip_host: None,
            stun: Vec::new(),
            bwe: true,
            bitrate_inicial_kbps: 6000,
            bitrate_min_kbps: 500,
            bitrate_max_kbps: 20_000,
            max_espectadores: 8,
            prazo_conectar: Duration::from_secs(30),
            intervalo_estatisticas: Duration::from_secs(1),
            renovar_stun: Duration::from_secs(25),
        }
    }
}

/// Estatística periódica de um espectador.
#[derive(Debug, Clone, PartialEq)]
pub struct EstatisticaPeer {
    pub peer: PeerId,
    /// Ida e volta (ICE/RTCP), em ms.
    pub rtt_ms: Option<f32>,
    /// Perda de pacotes no caminho até o espectador (0–100).
    pub perda_pct: Option<f32>,
    /// O que saiu para este espectador no último intervalo (kbit/s, com cabeçalhos).
    pub kbps: u32,
    /// Estimativa de banda (TWCC) até ele, em kbit/s.
    pub estimativa_kbps: Option<u32>,
    /// Par ICE escolhido: (local, remoto).
    pub par: Option<(SocketAddr, SocketAddr)>,
}

/// O que o transmissor avisa.
#[derive(Debug, Clone, PartialEq)]
pub enum EventoTransmissor {
    /// ICE + DTLS prontos: a mídia começa a ir (no próximo quadro-chave).
    Conectado(PeerId),
    /// O espectador saiu da lista (removido, caiu ou não conectou no prazo).
    Desconectado(PeerId),
    /// O espectador pediu quadro-chave (PLI/FIR); o transmissor já repassou ao codificador.
    PedirChave(PeerId),
    /// Estatística periódica de um espectador.
    Estatistica(EstatisticaPeer),
    /// Candidato local novo (ex.: o srflx mudou) para mandar a `peer` por trickle.
    CandidatoLocal { peer: PeerId, candidato: String },
    /// Endereço público (srflx) descoberto ou mudado.
    EnderecoPublico(SocketAddr),
    /// O bitrate do vídeo mudou (kbit/s), pela menor estimativa entre os espectadores.
    Bitrate(u32),
}

enum Pedido {
    Oferta {
        peer: PeerId,
        sdp: String,
        resposta: flume::Sender<Result<String, Erro>>,
    },
    Publicar {
        resposta: flume::Sender<Result<String, Erro>>,
    },
    Resposta {
        sdp: String,
    },
    Candidato {
        peer: PeerId,
        candidato: String,
    },
    Remover {
        peer: PeerId,
    },
    Stun(SocketAddr),
}

/// Transmissor rodando. Soltar = parar (todos os espectadores caem).
pub struct Transmissor {
    pedidos: flume::Sender<Pedido>,
    eventos: flume::Receiver<EventoTransmissor>,
    controle: Arc<dyn ControleCodificador>,
    parar: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    local: SocketAddr,
    host: SocketAddr,
    publico: Arc<Mutex<Option<SocketAddr>>>,
    conectados: Arc<AtomicUsize>,
}

impl Transmissor {
    /// Sobe o socket e o laço. `midia` são os quadros da pipeline (o transmissor é o
    /// único consumidor); `controle` recebe os pedidos de quadro-chave e de bitrate.
    pub fn iniciar(
        cfg: ConfigTransmissor,
        midia: flume::Receiver<QuadroCodificado>,
        controle: Arc<dyn ControleCodificador>,
    ) -> Result<Self, Erro> {
        let socket = UdpSocket::bind(cfg.udp)?;
        let local = socket.local_addr()?;
        let host = endereco_host(local, cfg.ip_host)?;
        let (tx, rx) = flume::unbounded();
        let (tx_ev, rx_ev) = flume::bounded(FILA_EVENTOS);
        let parar = Arc::new(AtomicBool::new(false));
        let publico = Arc::new(Mutex::new(None));
        let conectados = Arc::new(AtomicUsize::new(0));
        let laco = Laco {
            stun: EstadoStun {
                srv: None,
                tid: None,
                prox: Instant::now(),
                tentativas: 0,
                publico: None,
                compartilhado: publico.clone(),
            },
            cfg: cfg.clone(),
            socket,
            host,
            pedidos: rx,
            midia,
            controle: controle.clone(),
            eventos: tx_ev,
            espectadores: Vec::new(),
            conectados: conectados.clone(),
            relogio: Relogio::default(),
            ultimo_bitrate: None,
            ativo: true,
        };
        let p = parar.clone();
        let thread = std::thread::Builder::new()
            .name("bifrost-transmissor".into())
            .spawn(move || {
                if let Err(e) = laco.rodar(&p) {
                    log::error!("transmissor terminou: {e}");
                }
            })?;
        log::info!("transmissor em udp://{local} (candidato host {host})");
        let t = Self {
            pedidos: tx,
            eventos: rx_ev,
            controle,
            parar,
            thread: Some(thread),
            local,
            host,
            publico,
            conectados,
        };
        if !cfg.stun.is_empty() {
            t.definir_stun(cfg.stun);
        }
        Ok(t)
    }

    /// Recebe o SDP offer de `peer` e devolve o SDP answer (com os candidatos host e,
    /// se já conhecido, srflx). Uma oferta nova do mesmo `peer` substitui a anterior.
    /// Bloqueia até o laço responder (normalmente microssegundos; prazo de 5 s).
    pub fn aceitar_oferta(&self, peer: PeerId, sdp_offer: &str) -> Result<String, Erro> {
        let rx = self.mandar_oferta(peer, sdp_offer)?;
        rx.recv_timeout(Duration::from_secs(5))
            .map_err(|_| Erro::Terminou)?
    }

    /// Igual a [`Self::aceitar_oferta`], sem bloquear a thread (para tokio/iced).
    pub async fn aceitar_oferta_async(
        &self,
        peer: PeerId,
        sdp_offer: &str,
    ) -> Result<String, Erro> {
        let rx = self.mandar_oferta(peer, sdp_offer)?;
        rx.recv_async().await.map_err(|_| Erro::Terminou)?
    }

    fn mandar_oferta(
        &self,
        peer: PeerId,
        sdp: &str,
    ) -> Result<flume::Receiver<Result<String, Erro>>, Erro> {
        if sdp.len() > SDP_MAX {
            return Err(Erro::Rtc("SDP grande demais".into()));
        }
        let (tx, rx) = flume::bounded(1);
        self.pedidos
            .send(Pedido::Oferta {
                peer,
                sdp: sdp.to_string(),
                resposta: tx,
            })
            .map_err(|_| Erro::Terminou)?;
        Ok(rx)
    }

    /// Começa a publicar no repasse e devolve a oferta para mandar a ele. Chamar de novo
    /// refaz a conexão. Sem resposta (ou sem conectar) no prazo, sai como qualquer par:
    /// `Desconectado(REPASSE)`.
    pub async fn publicar_async(&self) -> Result<String, Erro> {
        let (tx, rx) = flume::bounded(1);
        self.pedidos
            .send(Pedido::Publicar { resposta: tx })
            .map_err(|_| Erro::Terminou)?;
        rx.recv_async().await.map_err(|_| Erro::Terminou)?
    }

    /// Resposta do repasse à oferta de [`Self::publicar_async`].
    pub fn resposta_do_repasse(&self, sdp: &str) {
        if sdp.len() <= SDP_MAX {
            let _ = self.pedidos.send(Pedido::Resposta { sdp: sdp.into() });
        }
    }

    /// Candidato ICE (trickle) vindo de `peer`. Aceita com ou sem o `a=` na frente;
    /// candidatos que o str0m não entende (ex.: mDNS `.local`) são ignorados.
    pub fn candidato_remoto(&self, peer: PeerId, candidato: &str) {
        let _ = self.pedidos.send(Pedido::Candidato {
            peer,
            candidato: candidato.to_string(),
        });
    }

    /// Tira `peer` (saiu da sala). Gera [`EventoTransmissor::Desconectado`] se ele existia.
    pub fn remover(&self, peer: PeerId) {
        let _ = self.pedidos.send(Pedido::Remover { peer });
    }

    /// Pede um quadro-chave já ao codificador (ex.: `pedir_chave` vindo do servidor).
    pub fn pedir_chave(&self) {
        self.controle.pedir_quadro_chave();
    }

    /// Troca os servidores STUN. Resolve o DNS numa thread à parte (não trava a mídia)
    /// e usa o primeiro que resolver na família do socket.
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

    /// Canal de eventos. É um canal só (MPMC): use um consumidor (o `Emissor` do
    /// `bifrost-sinal` consome e repassa ao app).
    pub fn eventos(&self) -> flume::Receiver<EventoTransmissor> {
        self.eventos.clone()
    }

    /// Endereço local do socket UDP.
    pub fn endereco_local(&self) -> SocketAddr {
        self.local
    }

    /// Endereço do candidato host anunciado.
    pub fn endereco_host(&self) -> SocketAddr {
        self.host
    }

    /// Endereço público (srflx) descoberto por STUN, se já houver.
    pub fn endereco_publico(&self) -> Option<SocketAddr> {
        *self.publico.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Espectadores conectados agora.
    pub fn espectadores(&self) -> usize {
        self.conectados.load(Ordering::Relaxed)
    }
}

impl Drop for Transmissor {
    fn drop(&mut self) {
        self.parar.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Decide o IP do candidato host: o configurado, o do bind, ou o da rota padrão.
pub(crate) fn endereco_host(local: SocketAddr, ip: Option<IpAddr>) -> std::io::Result<SocketAddr> {
    if let Some(ip) = ip {
        return Ok(SocketAddr::new(ip, local.port()));
    }
    if !local.ip().is_unspecified() {
        return Ok(local);
    }
    // `connect` em UDP não manda pacote: só pergunta ao sistema qual interface usaria.
    let (alvo, bind): (SocketAddr, SocketAddr) = if local.is_ipv4() {
        (
            SocketAddr::from(([192, 0, 2, 1], 9)),
            SocketAddr::from(([0, 0, 0, 0], 0)),
        )
    } else {
        (
            SocketAddr::new("2001:db8::1".parse().map_err(std::io::Error::other)?, 9),
            SocketAddr::new("::".parse().map_err(std::io::Error::other)?, 0),
        )
    };
    let s = UdpSocket::bind(bind)?;
    s.connect(alvo)?;
    Ok(SocketAddr::new(s.local_addr()?.ip(), local.port()))
}

struct EstadoStun {
    srv: Option<SocketAddr>,
    tid: Option<stun::Transacao>,
    prox: Instant,
    tentativas: u32,
    publico: Option<SocketAddr>,
    compartilhado: Arc<Mutex<Option<SocketAddr>>>,
}

struct Espectador {
    peer: PeerId,
    rtc: Rtc,
    faixas: Faixas,
    /// Só o repasse: a oferta que espera resposta.
    pendente: Option<SdpPendingOffer>,
    conectado: bool,
    criado: Instant,
    estimativa: Option<Bitrate>,
    candidatos: usize,
    /// Bytes enviados na última estatística (para o kbps).
    bytes_ant: Option<(u64, Instant)>,
    /// Perda vista no último relatório RTCP do vídeo.
    perda_video: Option<f32>,
}

struct Laco {
    cfg: ConfigTransmissor,
    socket: UdpSocket,
    host: SocketAddr,
    pedidos: flume::Receiver<Pedido>,
    midia: flume::Receiver<QuadroCodificado>,
    controle: Arc<dyn ControleCodificador>,
    eventos: flume::Sender<EventoTransmissor>,
    espectadores: Vec<Espectador>,
    conectados: Arc<AtomicUsize>,
    relogio: Relogio,
    stun: EstadoStun,
    ultimo_bitrate: Option<u32>,
    /// Estado repassado ao codificador (`true` enquanto houver algum par ou repasse).
    ativo: bool,
}

impl Laco {
    /// Atualiza o que [`Transmissor::espectadores`] devolve.
    fn contar(&self) {
        self.conectados.store(
            self.espectadores
                .iter()
                .filter(|e| e.conectado && e.peer != REPASSE)
                .count(),
            Ordering::Relaxed,
        );
    }

    /// Liga o codificador assim que alguém começa a conectar (ou o repasse entra), e
    /// pausa quando o último sai: sem espectadores, a pipeline não gasta CPU nem GPU.
    fn atualizar_ativo(&mut self) {
        let quer = !self.espectadores.is_empty();
        if quer != self.ativo {
            self.ativo = quer;
            self.controle.definir_ativo(quer);
        }
    }

    fn avisar(&self, e: EventoTransmissor) {
        if let Err(flume::TrySendError::Full(e)) = self.eventos.try_send(e) {
            log::debug!("transmissor: fila de eventos cheia; perdido {e:?}");
        }
    }

    fn rodar(mut self, parar: &AtomicBool) -> Result<(), Erro> {
        let mut buf = vec![0u8; 2000];
        let mut ultimo_timeout: Option<Duration> = None;
        while !parar.load(Ordering::Relaxed) {
            // 1. Pedidos da sinalização.
            while let Ok(p) = self.pedidos.try_recv() {
                self.pedido(p);
            }
            self.atualizar_ativo();

            // 2. Mídia pronta (sem espectador, só esvazia o canal).
            let agora = Instant::now();
            let agora_mono = agora_ns();
            while let Ok(q) = self.midia.try_recv() {
                let t = self.relogio.tempos(&q, agora, agora_mono);
                let perfil = self.relogio.perfil_video;
                for e in self.espectadores.iter_mut().filter(|e| e.conectado) {
                    if let Err(err) = e.faixas.escrever(&mut e.rtc, &q, t, perfil) {
                        log::debug!("espectador {}: write falhou: {err}", e.peer);
                    }
                }
            }

            // 3. Saída de cada espectador até o próximo timeout.
            let mut proximo = Instant::now() + Duration::from_millis(100);
            let mut pedir_chave = false;
            let mut avisos = Vec::new();
            for e in self.espectadores.iter_mut() {
                proximo = proximo.min(e.poll(&self.socket, &mut pedir_chave, &mut avisos));
            }

            // Quem morreu ou não conectou no prazo sai da lista.
            let prazo = self.cfg.prazo_conectar;
            let mut saiu = Vec::new();
            self.espectadores.retain_mut(|e| {
                if !e.conectado && e.criado.elapsed() > prazo {
                    log::info!(
                        "espectador {} não conectou em {prazo:?}; descartado",
                        e.peer
                    );
                    e.rtc.disconnect();
                }
                let fica = e.rtc.is_alive();
                if !fica {
                    saiu.push(e.peer);
                }
                fica
            });
            // A contagem antes dos avisos: quem recebe `Conectado`/`Desconectado` e
            // consulta `espectadores()` já vê o número novo.
            self.contar();
            self.atualizar_ativo();
            for a in avisos {
                self.avisar(a);
            }
            for p in saiu {
                self.avisar(EventoTransmissor::Desconectado(p));
            }
            if pedir_chave {
                self.controle.pedir_quadro_chave();
            }

            // 4. Bitrate pelo menor espectador.
            self.ajustar_bitrate();

            // 5. STUN (descoberta e renovação).
            if self.stun.srv.is_some() {
                if Instant::now() >= self.stun.prox {
                    self.mandar_stun();
                }
                proximo = proximo.min(self.stun.prox);
            }

            // 6. Rede: com espectadores, espera no máximo 2 ms (para a mídia nova não
            // esperar); sem ninguém, dorme até 25 ms em vez de acordar 500 vezes/s.
            let limite = if self.espectadores.is_empty() {
                Duration::from_millis(25)
            } else {
                Duration::from_millis(2)
            };
            let espera = proximo
                .saturating_duration_since(Instant::now())
                .clamp(Duration::from_micros(500), limite);
            if ultimo_timeout != Some(espera) {
                self.socket.set_read_timeout(Some(espera))?;
                ultimo_timeout = Some(espera);
            }
            buf.resize(2000, 0);
            match self.socket.recv_from(&mut buf) {
                Ok((n, origem)) => self.recebido(&buf[..n], origem),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) => {}
                // ICMP "porta inacessível" de um espectador que sumiu chega como erro
                // no próximo recv (`Refused` no Linux, `Reset` no Windows); não é motivo
                // para parar tudo.
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::ConnectionReset
                    ) => {}
                Err(e) => return Err(e.into()),
            }

            // 7. Timeouts vencidos.
            let agora = Instant::now();
            for e in self.espectadores.iter_mut() {
                if let Err(err) = e.rtc.handle_input(Input::Timeout(agora)) {
                    log::debug!("espectador {}: timeout: {err}", e.peer);
                }
            }
        }
        for e in self.espectadores.iter_mut() {
            e.rtc.disconnect();
        }
        Ok(())
    }

    fn pedido(&mut self, p: Pedido) {
        match p {
            Pedido::Oferta {
                peer,
                sdp,
                resposta,
            } => {
                let r = self.oferta(peer, &sdp);
                let _ = resposta.send(r);
            }
            Pedido::Publicar { resposta } => {
                let r = self.publicar();
                let _ = resposta.send(r);
            }
            Pedido::Resposta { sdp } => {
                let Some(e) = self.espectadores.iter_mut().find(|e| e.peer == REPASSE) else {
                    return;
                };
                let Some(pendente) = e.pendente.take() else {
                    log::debug!("repasse: resposta sem oferta pendente; ignorada");
                    return;
                };
                let r = SdpAnswer::from_sdp_string(&sdp)
                    .map_err(|e| e.to_string())
                    .and_then(|a| {
                        e.rtc
                            .sdp_api()
                            .accept_answer(pendente, a)
                            .map_err(|e| e.to_string())
                    });
                if let Err(err) = r {
                    log::warn!("repasse: resposta recusada: {err}");
                    e.rtc.disconnect();
                }
            }
            Pedido::Candidato { peer, candidato } => {
                let Some(e) = self.espectadores.iter_mut().find(|e| e.peer == peer) else {
                    log::debug!("candidato de {peer}, que não tem oferta; ignorado");
                    return;
                };
                let t = candidato.trim();
                let t = t.strip_prefix("a=").unwrap_or(t);
                if t.is_empty() || t.len() > CANDIDATO_MAX {
                    return;
                }
                if e.candidatos >= MAX_CANDIDATOS {
                    log::debug!("espectador {peer}: candidatos demais; ignorando");
                    return;
                }
                match Candidate::from_sdp_string(t) {
                    Ok(c) => {
                        e.candidatos += 1;
                        e.rtc.add_remote_candidate(c);
                    }
                    // Ex.: mDNS (.local) do navegador; o str0m aprende o endereço pelas
                    // checagens que chegam (peer-reflexive).
                    Err(err) => log::debug!("espectador {peer}: candidato ignorado: {err}"),
                }
            }
            Pedido::Remover { peer } => {
                let antes = self.espectadores.len();
                self.espectadores.retain_mut(|e| {
                    if e.peer == peer {
                        e.rtc.disconnect();
                        false
                    } else {
                        true
                    }
                });
                if self.espectadores.len() != antes {
                    log::info!("espectador {peer} removido");
                    self.contar();
                    self.avisar(EventoTransmissor::Desconectado(peer));
                }
            }
            Pedido::Stun(srv) => {
                log::info!("STUN: usando {srv}");
                self.stun.srv = Some(srv);
                self.stun.tid = None;
                self.stun.tentativas = 0;
                self.stun.prox = Instant::now();
            }
        }
    }

    fn oferta(&mut self, peer: PeerId, sdp: &str) -> Result<String, Erro> {
        let offer = SdpOffer::from_sdp_string(sdp)
            .map_err(|e| Erro::Rtc(format!("offer inválido: {e}")))?;
        // Oferta nova do mesmo espectador (a página refez a conexão): substitui.
        let ja_tinha = self.espectadores.iter().position(|e| e.peer == peer);
        let pessoas = self.espectadores.iter().filter(|e| e.peer != REPASSE);
        if ja_tinha.is_none() && pessoas.count() >= self.cfg.max_espectadores {
            return Err(Erro::Rtc("transmissor cheio".into()));
        }
        let mut rtc = self.novo_rtc()?;
        let answer = rtc.sdp_api().accept_offer(offer)?;
        self.guardar(peer, rtc, Faixas::default(), None);
        Ok(answer.to_sdp_string())
    }

    /// Oferta para o repasse: vídeo, som dos programas e microfone, só de ida.
    fn publicar(&mut self) -> Result<String, Erro> {
        let mut rtc = self.novo_rtc()?;
        let mut faixas = Faixas::default();
        let mut sdp = rtc.sdp_api();
        for tipo in [MediaKind::Video, MediaKind::Audio, MediaKind::Audio] {
            // O str0m não avisa `MediaAdded` do que é criado deste lado.
            let mid = sdp.add_media(tipo, Direction::SendOnly, None, None, None);
            faixas.midia_adicionada(tipo, mid);
        }
        let (oferta, pendente) = sdp
            .apply()
            .ok_or_else(|| Erro::Rtc("oferta ao repasse vazia".into()))?;
        self.guardar(REPASSE, rtc, faixas, Some(pendente));
        Ok(oferta.to_sdp_string())
    }

    /// `Rtc` com os candidatos locais e a estimativa de banda ligada.
    fn novo_rtc(&self) -> Result<Rtc, Erro> {
        let cfg = rtc_config(self.cfg.bwe.then_some(self.cfg.bitrate_inicial_kbps))
            .set_stats_interval(Some(self.cfg.intervalo_estatisticas));
        let mut rtc = cfg.build(Instant::now());
        let host = Candidate::host(self.host, "udp").map_err(|e| Erro::Rtc(e.to_string()))?;
        rtc.add_local_candidate(host);
        if let Some(p) = self.stun.publico.filter(|p| *p != self.host) {
            if let Ok(c) = Candidate::server_reflexive(p, self.host, "udp") {
                rtc.add_local_candidate(c);
            }
        }
        if self.cfg.bwe {
            rtc.bwe().set_bitrate(
                Bitrate::kbps(self.cfg.bitrate_min_kbps as u64),
                Bitrate::kbps(self.cfg.bitrate_max_kbps as u64),
            );
        }
        Ok(rtc)
    }

    /// Põe o par na lista (no lugar do anterior, se `peer` já estava).
    fn guardar(
        &mut self,
        peer: PeerId,
        rtc: Rtc,
        faixas: Faixas,
        pendente: Option<SdpPendingOffer>,
    ) {
        let ja_tinha = self.espectadores.iter().position(|e| e.peer == peer);
        let novo = Espectador {
            peer,
            rtc,
            faixas,
            pendente,
            conectado: false,
            criado: Instant::now(),
            estimativa: None,
            candidatos: 0,
            bytes_ant: None,
            perda_video: None,
        };
        match ja_tinha {
            Some(i) => {
                let antigo = std::mem::replace(&mut self.espectadores[i], novo);
                let mut rtc = antigo.rtc;
                rtc.disconnect();
                log::info!("espectador {peer}: oferta nova substitui a anterior");
            }
            None => {
                log::info!("espectador {peer}: na lista");
                self.espectadores.push(novo);
            }
        }
    }

    fn ajustar_bitrate(&mut self) {
        if !self.cfg.bwe {
            return;
        }
        let Some(min) = self
            .espectadores
            .iter()
            .filter(|e| e.conectado)
            .filter_map(|e| e.estimativa)
            .map(|b| b.as_u64())
            .min()
        else {
            return;
        };
        // 90 % da estimativa, menos ~160 kbit/s de áudio e RTCP.
        let kbps = ((min as f64 * 0.9) / 1000.0) as u32;
        let kbps = kbps
            .saturating_sub(160)
            .clamp(self.cfg.bitrate_min_kbps, self.cfg.bitrate_max_kbps);
        // Só muda com diferença de 5 % (o codificador não gosta de mudanças miúdas).
        if self
            .ultimo_bitrate
            .is_none_or(|u| u.abs_diff(kbps) * 20 > u)
        {
            log::debug!("bitrate -> {kbps} kbit/s");
            self.controle.definir_bitrate(kbps);
            self.ultimo_bitrate = Some(kbps);
            self.avisar(EventoTransmissor::Bitrate(kbps));
        }
    }

    fn mandar_stun(&mut self) {
        let Some(srv) = self.stun.srv else { return };
        let (tid, pedido) = stun::pedido_binding();
        self.stun.tid = Some(tid);
        self.stun.tentativas += 1;
        let agora = Instant::now();
        // Sem resposta ainda: tenta de novo em 0,5 s, 1 s, 2 s, 4 s...; com endereço
        // conhecido, só renova no intervalo normal.
        self.stun.prox = if self.stun.publico.is_none() && self.stun.tentativas < 8 {
            agora
                + (Duration::from_millis(500) * 2u32.pow(self.stun.tentativas - 1))
                    .min(Duration::from_secs(4))
        } else {
            agora + self.cfg.renovar_stun
        };
        if let Err(e) = self.socket.send_to(&pedido, srv) {
            log::debug!("STUN: envio falhou: {e}");
        }
    }

    fn recebido(&mut self, pacote: &[u8], origem: SocketAddr) {
        // Resposta ao nosso STUN (só do servidor escolhido e com a nossa transação).
        if let (Some(srv), Some(tid)) = (self.stun.srv, self.stun.tid) {
            if origem == srv && stun::eh_resposta_de(pacote, &tid) {
                self.stun.tid = None;
                self.stun.tentativas = 0;
                self.stun.prox = Instant::now() + self.cfg.renovar_stun;
                if let Some(novo) = stun::ler_resposta(pacote, &tid) {
                    self.srflx(novo);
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
        if let Some(e) = self
            .espectadores
            .iter_mut()
            .find(|e| e.rtc.accepts(&entrada))
        {
            if let Err(err) = e.rtc.handle_input(entrada) {
                log::debug!("espectador {}: entrada: {err}", e.peer);
            }
        }
    }

    fn srflx(&mut self, novo: SocketAddr) {
        if self.stun.publico == Some(novo) {
            return;
        }
        log::info!(
            "STUN: endereço público {novo} (antes {:?})",
            self.stun.publico
        );
        self.stun.publico = Some(novo);
        *self
            .stun
            .compartilhado
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(novo);
        self.avisar(EventoTransmissor::EnderecoPublico(novo));
        if novo == self.host {
            return;
        }
        let mut avisos = Vec::new();
        for e in self.espectadores.iter_mut() {
            if let Ok(c) = Candidate::server_reflexive(novo, self.host, "udp") {
                let texto = c.to_sdp_string();
                if e.rtc.add_local_candidate(c).is_some() {
                    avisos.push(EventoTransmissor::CandidatoLocal {
                        peer: e.peer,
                        candidato: texto,
                    });
                }
            }
        }
        for a in avisos {
            self.avisar(a);
        }
    }
}

impl Espectador {
    /// Esvazia a saída do `Rtc` até o próximo timeout.
    fn poll(
        &mut self,
        socket: &UdpSocket,
        pedir_chave: &mut bool,
        avisos: &mut Vec<EventoTransmissor>,
    ) -> Instant {
        loop {
            if !self.rtc.is_alive() {
                return Instant::now() + Duration::from_millis(100);
            }
            match self.rtc.poll_output() {
                Ok(Output::Timeout(t)) => {
                    // Timeout já vencido: entrega na hora e continua. O pacer (com BWE)
                    // só libera o próximo pacote depois de um timeout.
                    let agora = Instant::now();
                    if t <= agora {
                        if let Err(e) = self.rtc.handle_input(Input::Timeout(agora)) {
                            log::debug!("espectador {}: timeout: {e}", self.peer);
                            return agora + Duration::from_millis(1);
                        }
                        continue;
                    }
                    return t;
                }
                Ok(Output::Transmit(t)) => {
                    // UDP: buffer cheio = pacote perdido (o RTP/RTCP lida com perda).
                    let _ = socket.send_to(&t.contents, t.destination);
                }
                Ok(Output::Event(ev)) => self.evento(ev, pedir_chave, avisos),
                Err(e) => {
                    log::warn!("espectador {}: {e}", self.peer);
                    self.rtc.disconnect();
                }
            }
        }
    }

    fn evento(&mut self, ev: Event, pedir_chave: &mut bool, avisos: &mut Vec<EventoTransmissor>) {
        match ev {
            Event::Connected => {
                log::info!("espectador {} conectado", self.peer);
                self.conectado = true;
                *pedir_chave = true;
                avisos.push(EventoTransmissor::Conectado(self.peer));
            }
            Event::IceConnectionStateChange(IceConnectionState::Disconnected) => {
                log::info!("espectador {}: ICE desconectou", self.peer);
                self.rtc.disconnect();
            }
            Event::MediaAdded(m) => self.faixas.midia_adicionada(m.kind, m.mid),
            Event::KeyframeRequest(_) => {
                *pedir_chave = true;
                avisos.push(EventoTransmissor::PedirChave(self.peer));
            }
            Event::EgressBitrateEstimate(BweKind::Twcc { estimate, .. }) => {
                self.estimativa = Some(estimate);
            }
            Event::MediaEgressStats(s) => {
                let eh_video = self
                    .rtc
                    .media(s.mid)
                    .is_some_and(|m| m.kind() == MediaKind::Video);
                if eh_video {
                    if let Some(l) = s.loss {
                        self.perda_video = Some(l);
                    }
                }
            }
            Event::PeerStats(s) => {
                let kbps = match self.bytes_ant {
                    Some((b, t)) => {
                        let dt = s.timestamp.saturating_duration_since(t).as_secs_f64();
                        if dt > 0.0 {
                            (s.peer_bytes_tx.saturating_sub(b) as f64 * 8.0 / dt / 1000.0) as u32
                        } else {
                            0
                        }
                    }
                    None => 0,
                };
                self.bytes_ant = Some((s.peer_bytes_tx, s.timestamp));
                let par = s.selected_candidate_pair.as_ref();
                let rtt = s
                    .rtt
                    .or_else(|| par.and_then(|p| p.current_round_trip_time))
                    .map(|d| d.as_secs_f32() * 1000.0);
                let perda = s
                    .egress_loss_fraction
                    .or(self.perda_video)
                    .map(|f| (f * 100.0).clamp(0.0, 100.0));
                avisos.push(EventoTransmissor::Estatistica(EstatisticaPeer {
                    peer: self.peer,
                    rtt_ms: rtt,
                    perda_pct: perda,
                    kbps,
                    estimativa_kbps: s
                        .bwe_tx
                        .or(self.estimativa)
                        .map(|b| (b.as_u64() / 1000) as u32),
                    par: par.map(|p| (p.local.addr, p.remote.addr)),
                }));
            }
            _ => {}
        }
    }
}
