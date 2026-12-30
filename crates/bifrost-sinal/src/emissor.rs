//! O emissor na sinalização: WebSocket do servidor ↔ [`Transmissor`].
//!
//! ```text
//! espectador ──sdp offer──▶ servidor ──sdp{de}──▶ Emissor ──aceitar_oferta──▶ Transmissor
//!            ◀─sdp answer── servidor ◀─sdp{para}─         ◀──── answer ──────
//!            ◀─candidato─── (trickle nos dois sentidos) ──────────────────────
//!            ═════════════ mídia P2P direta (UDP, str0m) ═════════════════════
//! ```
//!
//! Regras:
//! - Só responde oferta de quem o servidor listou em `filhos` (espectadores com rota
//!   direta). O resto (repasse, árvore) não sobrecarrega o upload de casa.
//! - `saiu` e quem some de `filhos` saem do transmissor.
//! - `pedir_chave` vira quadro-chave no codificador.
//! - A sala pode ter várias transmissões ao mesmo tempo: o servidor manda a cada
//!   emissor os próprios `filhos`, e `no_ar`/`fora_do_ar`/`rota_de` dos outros
//!   emissores são ignorados aqui.
//! - `rota: repasse` (o servidor pede para publicar também no repasse) por enquanto
//!   só vai para o log e vira [`EventoEmissor::Rota`].
//! - A conexão cai → todos os espectadores saem do transmissor (vão refazer a oferta
//!   quando o emissor voltar) e o emissor reconecta com espera crescente (1 s … 15 s).
//!   Recusa definitiva (convite inválido, sala encerrada, login) para de vez.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use bifrost_core::proto::{DoCliente, DoServidor, Papel, PeerId, Rota};
use bifrost_media::{EventoTransmissor, Transmissor};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::cliente::{ClienteSinal, Entrada};
use crate::{Conexao, ErroSinal};

/// Ping de aplicação (o servidor derruba após 60 s sem nada; a Cloudflare corta
/// WebSocket ocioso em ~100 s).
const PING: Duration = Duration::from_secs(20);
/// Espera máxima entre reconexões.
const ESPERA_MAX: Duration = Duration::from_secs(15);
/// Fila de eventos para o app (cheia = eventos novos se perdem, com aviso no log).
const FILA_EVENTOS: usize = 1024;

/// Configuração do emissor.
#[derive(Debug, Clone)]
pub struct ConfigEmissor {
    pub conexao: Conexao,
    /// Sala, convite de emissor e nome.
    pub entrada: Entrada,
    /// Reconectar sozinho quando a conexão cai.
    pub reconectar: bool,
    /// Usar os STUN do `bemvindo` no transmissor (normalmente sim).
    pub usar_stun_do_servidor: bool,
}

/// O que o emissor avisa ao app.
#[derive(Debug, Clone, PartialEq)]
pub enum EventoEmissor {
    /// Abrindo o WebSocket (tentativa 1, 2, ...).
    Conectando {
        tentativa: u32,
    },
    /// Entrou na sala.
    NaSala {
        voce: PeerId,
        stun: Vec<String>,
    },
    /// Recusa definitiva (o emissor parou).
    Recusado {
        motivo: String,
    },
    /// Aviso do servidor que não derruba (ex.: repasse indisponível).
    Aviso {
        motivo: String,
    },
    Entrou {
        quem: PeerId,
        nome: String,
        papel: Papel,
    },
    Saiu {
        quem: PeerId,
    },
    /// Espectadores que recebem direto deste emissor.
    Filhos(Vec<PeerId>),
    /// Rota pedida pelo servidor (hoje só `Repasse`: "publique também no repasse").
    Rota(Rota),
    /// A conexão caiu; `reconecta_em` = `None` se não vai reconectar.
    Caiu {
        motivo: String,
        reconecta_em: Option<Duration>,
    },
    /// Evento do transmissor (conectado, estatística, bitrate...).
    Transmissor(EventoTransmissor),
    /// O emissor terminou (saiu, recusado ou sem reconexão).
    Encerrado,
}

enum Comando {
    Sair,
}

/// Emissor rodando. Soltar = abortar (sem `sair` educado); prefira [`Emissor::sair`].
pub struct Emissor {
    cmd: mpsc::UnboundedSender<Comando>,
    eventos: flume::Receiver<EventoEmissor>,
    tarefa: Option<JoinHandle<()>>,
}

impl Emissor {
    /// Começa a conectar numa tarefa tokio (chame dentro de um runtime).
    pub fn iniciar(cfg: ConfigEmissor, transmissor: Arc<Transmissor>) -> Emissor {
        let (cmd, rx_cmd) = mpsc::unbounded_channel();
        let (tx_ev, eventos) = flume::bounded(FILA_EVENTOS);
        let tarefa = tokio::spawn(rodar(cfg, transmissor, rx_cmd, tx_ev));
        Emissor {
            cmd,
            eventos,
            tarefa: Some(tarefa),
        }
    }

    /// Canal de eventos (um consumidor: o app).
    pub fn eventos(&self) -> flume::Receiver<EventoEmissor> {
        self.eventos.clone()
    }

    /// Sai da sala educadamente (`sair` + Close) e espera a tarefa terminar (até 3 s).
    pub async fn sair(mut self) {
        let _ = self.cmd.send(Comando::Sair);
        if let Some(t) = self.tarefa.take() {
            let abortar = t.abort_handle();
            if tokio::time::timeout(Duration::from_secs(3), t)
                .await
                .is_err()
            {
                abortar.abort();
            }
        }
    }
}

impl Drop for Emissor {
    fn drop(&mut self) {
        if let Some(t) = self.tarefa.take() {
            t.abort();
        }
    }
}

fn avisar(tx: &flume::Sender<EventoEmissor>, e: EventoEmissor) {
    if let Err(flume::TrySendError::Full(e)) = tx.try_send(e) {
        log::debug!("emissor: fila de eventos cheia; perdido {e:?}");
    }
}

/// Como uma sessão terminou.
enum Fim {
    Sair,
    Recusado(String),
    Caiu(String),
}

/// Recusas que passam sozinhas (vale tentar de novo).
fn recusa_passageira(motivo: &str) -> bool {
    // "a sala já tem emissor" (servidor antigo, um emissor por sala) e "transmissões
    // demais": a conexão antiga ainda não caiu do lado do servidor, ou alguém vai sair.
    matches!(
        motivo,
        "a sala já tem emissor"
            | "a sala já tem transmissões demais"
            | "servidor cheio"
            | "sala cheia"
    )
}

async fn rodar(
    cfg: ConfigEmissor,
    transmissor: Arc<Transmissor>,
    mut cmd: mpsc::UnboundedReceiver<Comando>,
    tx: flume::Sender<EventoEmissor>,
) {
    let mut tentativa = 0u32;
    loop {
        tentativa += 1;
        avisar(&tx, EventoEmissor::Conectando { tentativa });
        let mut peers = HashSet::new();
        let (fim, entrou) = sessao(&cfg, &transmissor, &mut cmd, &tx, &mut peers).await;
        // Quem estava ligado refaz a oferta quando o emissor voltar.
        for p in peers {
            transmissor.remover(p);
        }
        if entrou {
            tentativa = 1;
        }
        let motivo = match fim {
            Fim::Sair => break,
            Fim::Recusado(m) if !recusa_passageira(&m) => {
                log::warn!("emissor: entrada recusada: {m}");
                avisar(&tx, EventoEmissor::Recusado { motivo: m });
                break;
            }
            Fim::Recusado(m) | Fim::Caiu(m) => m,
        };
        if !cfg.reconectar {
            avisar(
                &tx,
                EventoEmissor::Caiu {
                    motivo,
                    reconecta_em: None,
                },
            );
            break;
        }
        let espera =
            (Duration::from_secs(1) * 2u32.pow(tentativa.saturating_sub(1).min(4))).min(ESPERA_MAX);
        log::info!("emissor: conexão caiu ({motivo}); tentando de novo em {espera:?}");
        avisar(
            &tx,
            EventoEmissor::Caiu {
                motivo,
                reconecta_em: Some(espera),
            },
        );
        tokio::select! {
            _ = tokio::time::sleep(espera) => {}
            c = cmd.recv() => match c {
                Some(Comando::Sair) | None => break,
            },
        }
    }
    avisar(&tx, EventoEmissor::Encerrado);
}

/// Uma conexão do começo ao fim. Devolve como acabou e se chegou a entrar.
async fn sessao(
    cfg: &ConfigEmissor,
    transmissor: &Transmissor,
    cmd: &mut mpsc::UnboundedReceiver<Comando>,
    tx: &flume::Sender<EventoEmissor>,
    peers: &mut HashSet<PeerId>,
) -> (Fim, bool) {
    let mut ws = match ClienteSinal::conectar(&cfg.conexao, Papel::Emissor).await {
        Ok(ws) => ws,
        Err(e) => return (Fim::Caiu(e.to_string()), false),
    };
    let (voce, stun) = match ws.entrar(Papel::Emissor, &cfg.entrada).await {
        Ok(x) => x,
        Err(ErroSinal::Recusado(m)) => return (Fim::Recusado(m), false),
        Err(e) => return (Fim::Caiu(e.to_string()), false),
    };
    log::info!("emissor: na sala {} como {voce}", cfg.entrada.sala);
    if cfg.usar_stun_do_servidor && !stun.is_empty() {
        transmissor.definir_stun(stun.clone());
    }
    avisar(tx, EventoEmissor::NaSala { voce, stun });

    let eventos_tx = transmissor.eventos();
    // Quem está na sala (espectadores) e quem recebe direto.
    let mut espectadores: HashMap<PeerId, String> = HashMap::new();
    let mut filhos: HashSet<PeerId> = HashSet::new();
    let mut ping = tokio::time::interval(PING);
    ping.tick().await;

    let fim = loop {
        tokio::select! {
            m = ws.receber() => {
                let m = match m {
                    Ok(Some(m)) => m,
                    Ok(None) => break Fim::Caiu("o servidor fechou a conexão".into()),
                    Err(e) => break Fim::Caiu(e.to_string()),
                };
                match m {
                    DoServidor::Entrou { quem, nome, papel } => {
                        if papel == Papel::Espectador {
                            espectadores.insert(quem, nome.clone());
                        }
                        avisar(tx, EventoEmissor::Entrou { quem, nome, papel });
                    }
                    DoServidor::Saiu { quem } => {
                        espectadores.remove(&quem);
                        filhos.remove(&quem);
                        if peers.remove(&quem) {
                            transmissor.remover(quem);
                        }
                        avisar(tx, EventoEmissor::Saiu { quem });
                    }
                    DoServidor::Filhos { filhos: novos } => {
                        filhos = novos.iter().copied().collect();
                        // Quem deixou de ser filho direto sai do transmissor.
                        let fora: Vec<PeerId> =
                            peers.iter().filter(|p| !filhos.contains(p)).copied().collect();
                        for p in fora {
                            peers.remove(&p);
                            transmissor.remover(p);
                        }
                        avisar(tx, EventoEmissor::Filhos(novos));
                    }
                    DoServidor::Rota { rota, .. } => {
                        log::info!(
                            "emissor: servidor pediu rota {rota:?} (publicar no repasse ainda não \
                             está implementado; só os filhos diretos recebem)"
                        );
                        avisar(tx, EventoEmissor::Rota(rota));
                    }
                    DoServidor::Sdp { de: Some(p), sdp } => {
                        if !(filhos.contains(&p) && espectadores.contains_key(&p)) {
                            log::warn!("emissor: oferta de {p}, que não é filho direto; ignorada");
                            continue;
                        }
                        match transmissor.aceitar_oferta_async(p, &sdp).await {
                            Ok(answer) => {
                                peers.insert(p);
                                if let Err(e) = ws
                                    .enviar(&DoCliente::Sdp { para: Some(p), sdp: answer })
                                    .await
                                {
                                    break Fim::Caiu(e.to_string());
                                }
                            }
                            Err(e) => log::warn!("emissor: oferta de {p} recusada: {e}"),
                        }
                    }
                    DoServidor::Sdp { de: None, .. } | DoServidor::Candidato { de: None, .. } => {
                        log::debug!("emissor: mensagem do repasse ignorada (não publicamos nele)");
                    }
                    DoServidor::Candidato { de: Some(p), candidato } => {
                        if peers.contains(&p) {
                            transmissor.candidato_remoto(p, &candidato);
                        }
                    }
                    DoServidor::PedirChave { de } => {
                        log::debug!("emissor: {de} pediu quadro-chave");
                        transmissor.pedir_chave();
                    }
                    DoServidor::Recusado { motivo } => {
                        log::warn!("emissor: servidor avisou: {motivo}");
                        avisar(tx, EventoEmissor::Aviso { motivo });
                    }
                    // Outras transmissões da mesma sala: não mexem neste emissor.
                    DoServidor::NoAr { .. }
                    | DoServidor::ForaDoAr { .. }
                    | DoServidor::RotaDe { .. }
                    | DoServidor::Bemvindo { .. }
                    | DoServidor::Pong => {}
                }
            }
            ev = eventos_tx.recv_async() => {
                let Ok(ev) = ev else {
                    break Fim::Caiu("o transmissor parou".into());
                };
                match ev {
                    EventoTransmissor::CandidatoLocal { peer, candidato } => {
                        if peers.contains(&peer) {
                            if let Err(e) = ws
                                .enviar(&DoCliente::Candidato { para: Some(peer), candidato })
                                .await
                            {
                                break Fim::Caiu(e.to_string());
                            }
                        }
                    }
                    EventoTransmissor::Desconectado(p) => {
                        peers.remove(&p);
                        avisar(tx, EventoEmissor::Transmissor(ev));
                    }
                    outro => avisar(tx, EventoEmissor::Transmissor(outro)),
                }
            }
            _ = ping.tick() => {
                if let Err(e) = ws.enviar(&DoCliente::Ping).await {
                    break Fim::Caiu(e.to_string());
                }
            }
            c = cmd.recv() => match c {
                Some(Comando::Sair) | None => {
                    let _ = ws.enviar(&DoCliente::Sair).await;
                    ws.fechar().await;
                    break Fim::Sair;
                }
            },
        }
    };
    (fim, true)
}
