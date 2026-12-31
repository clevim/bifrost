//! Quem assiste pelo app nativo: WebSocket do servidor ↔ um [`Receptor`] por
//! transmissão aberta.
//!
//! ```text
//! servidor ──no_ar{emissor}──▶ Espectador ──TransmissaoNoAr──▶ app
//! app ──assistir(emissor)──▶ Receptor::iniciar + criar_oferta
//!        Espectador ──sdp{para: emissor}──▶ servidor ──▶ Emissor ──▶ Transmissor
//!        Espectador ◀──sdp{de: emissor}─── answer ──▶ Receptor::aceitar_resposta
//!        candidatos nos dois sentidos (trickle)
//!        ═════════════ mídia P2P direta (UDP, str0m) ═════════════
//! ```
//!
//! Regras:
//! - Uma sala pode ter várias transmissões no ar; cada uma é o `PeerId` do emissor.
//!   [`Espectador::assistir`] pode ser chamado para várias ao mesmo tempo (um
//!   [`Receptor`] para cada). Soltar o [`Assistindo`] para de assistir.
//! - Oferta sem resposta em 10 s, conexão de mídia que cai, ou rota nova do servidor
//!   (`rota_de`) refazem a oferta (com o mesmo `Receptor`, a decodificação continua).
//! - Conectado e sem quadro em 3 s: pede quadro-chave ao emissor (PLI direto e
//!   `pedir_chave_de` pelo servidor).
//! - A conexão com o servidor cai → reconecta com espera crescente (1 s … 15 s),
//!   refaz as ofertas de quem ainda está no ar e avisa `TransmissaoFora` de quem saiu
//!   enquanto isso. Recusa definitiva (convite inválido, sala encerrada) para de vez.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bifrost_core::proto::{DoCliente, DoServidor, Papel, PeerId, Rota};
use bifrost_media::receptor::{ConfigReceptor, Receptor};
use bifrost_media::{ConfigTransmissor, EventoTransmissor, Transmissor};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::cliente::{ClienteSinal, Entrada};
use crate::{Conexao, ErroSinal};

/// Ping de aplicação (o servidor derruba após 60 s sem nada).
const PING: Duration = Duration::from_secs(20);
/// Espera máxima entre reconexões.
const ESPERA_MAX: Duration = Duration::from_secs(15);
/// Fila de eventos para o app.
const FILA_EVENTOS: usize = 1024;
/// Prazo para o answer do emissor.
const PRAZO_RESPOSTA: Duration = Duration::from_secs(10);
/// Conectado sem quadro por isso = pede quadro-chave.
const SEM_QUADRO: Duration = Duration::from_secs(3);
/// Espera antes de refazer uma oferta (conexão de mídia caiu, oferta recusada).
const REFAZER: Duration = Duration::from_millis(1500);
/// Frequência das checagens de cada transmissão aberta.
const VIGIA: Duration = Duration::from_millis(200);

/// Configuração de quem assiste.
#[derive(Debug, Clone)]
pub struct ConfigEspectador {
    pub conexao: Conexao,
    /// Sala, convite de espectador e nome.
    pub entrada: Entrada,
    /// Reconectar sozinho quando a conexão cai.
    pub reconectar: bool,
}

/// O que o espectador avisa ao app.
#[derive(Debug, Clone, PartialEq)]
pub enum EventoEspectador {
    /// Abrindo o WebSocket (tentativa 1, 2, ...).
    Conectando {
        tentativa: u32,
    },
    /// Entrou na sala.
    NaSala {
        voce: PeerId,
        stun: Vec<String>,
    },
    /// Recusa definitiva (o espectador parou).
    Recusado {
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
    /// Uma transmissão entrou no ar (dá para [`Espectador::assistir`]).
    TransmissaoNoAr {
        emissor: PeerId,
        nome: String,
        camera: bool,
    },
    /// A transmissão saiu do ar.
    TransmissaoFora {
        emissor: PeerId,
    },
    /// A conexão com o servidor caiu (vai reconectar se configurado).
    Caiu {
        motivo: String,
    },
    /// Alguém apontou um ponto (ou desenhou um traço efêmero) na tela de `emissor`.
    PingTela {
        emissor: PeerId,
        de: PeerId,
        nome: String,
        x: f32,
        y: f32,
        traco: bool,
        inicio: bool,
    },
    /// Reação enviada por alguém na sala.
    Reacao {
        de: PeerId,
        nome: String,
        alvo: Option<PeerId>,
        tipo: u8,
    },
    /// O espectador terminou (saiu, recusado ou sem reconexão).
    Encerrado,
}

/// Uma transmissão sendo assistida. Soltar = parar de assistir.
pub struct Assistindo {
    pub receptor: Arc<Receptor>,
    emissor: PeerId,
    token: u64,
    cmd: mpsc::UnboundedSender<Comando>,
}

impl Assistindo {
    /// O emissor (a transmissão) que está sendo assistido.
    pub fn emissor(&self) -> PeerId {
        self.emissor
    }
}

impl Drop for Assistindo {
    fn drop(&mut self) {
        let _ = self.cmd.send(Comando::Parar {
            emissor: self.emissor,
            token: self.token,
        });
    }
}

impl std::fmt::Debug for Assistindo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Assistindo")
            .field("emissor", &self.emissor)
            .finish_non_exhaustive()
    }
}

enum Comando {
    Sair,
    Assistir {
        emissor: PeerId,
        token: u64,
        receptor: Arc<Receptor>,
    },
    Parar {
        emissor: PeerId,
        token: u64,
    },
    PingTela {
        emissor: PeerId,
        x: f32,
        y: f32,
        traco: bool,
        inicio: bool,
    },
    Reacao {
        alvo: Option<PeerId>,
        tipo: u8,
    },
}

/// O que `assistir` precisa saber sem esperar a tarefa.
#[derive(Default)]
struct Visto {
    na_sala: bool,
    stun: Vec<String>,
    no_ar: HashMap<PeerId, String>,
}

/// Espectador rodando. Soltar = sair educadamente em segundo plano;
/// [`Espectador::sair`] espera a saída.
pub struct Espectador {
    cmd: mpsc::UnboundedSender<Comando>,
    eventos: flume::Receiver<EventoEspectador>,
    visto: Arc<Mutex<Visto>>,
    base: ConfigReceptor,
    tokens: AtomicU64,
    tarefa: Option<JoinHandle<()>>,
}

impl Espectador {
    /// Começa a conectar numa tarefa tokio (chame dentro de um runtime).
    pub fn iniciar(cfg: ConfigEspectador) -> Espectador {
        Self::iniciar_com_receptor(cfg, ConfigReceptor::default())
    }

    /// Igual a [`Self::iniciar`], com a configuração base dos receptores (socket UDP,
    /// decodificador). Os STUN vêm do servidor quando `base.stun` está vazio.
    pub fn iniciar_com_receptor(cfg: ConfigEspectador, base: ConfigReceptor) -> Espectador {
        let (cmd, rx_cmd) = mpsc::unbounded_channel();
        let (tx_ev, eventos) = flume::bounded(FILA_EVENTOS);
        let visto = Arc::new(Mutex::new(Visto::default()));
        // Testar decodificador e saída de som leva ~1 s na primeira vez: adianta.
        drop(tokio::task::spawn_blocking(
            bifrost_media::receptor::preparar,
        ));
        let tarefa = tokio::spawn(rodar(cfg, visto.clone(), rx_cmd, tx_ev));
        Espectador {
            cmd,
            eventos,
            visto,
            base,
            tokens: AtomicU64::new(1),
            tarefa: Some(tarefa),
        }
    }

    /// Canal de eventos (um consumidor: o app).
    pub fn eventos(&self) -> flume::Receiver<EventoEspectador> {
        self.eventos.clone()
    }

    /// Transmissões no ar agora (emissor, nome), em ordem de entrada.
    pub fn no_ar(&self) -> Vec<(PeerId, String)> {
        let v = self.visto.lock().unwrap_or_else(|e| e.into_inner());
        let mut l: Vec<_> = v.no_ar.iter().map(|(k, n)| (*k, n.clone())).collect();
        l.sort_unstable_by_key(|(k, _)| *k);
        l
    }

    /// Começa a assistir `emissor`: cria um [`Receptor`] e troca o SDP com ele pelo
    /// servidor. Bloqueia o tempo de subir a pipeline de decodificação (dezenas de ms;
    /// na primeira vez do processo, o teste do decodificador, ~1 s, se ainda não rodou).
    pub fn assistir(&self, emissor: PeerId) -> Result<Assistindo, ErroSinal> {
        let stun = {
            let v = self.visto.lock().unwrap_or_else(|e| e.into_inner());
            if !v.na_sala {
                return Err(ErroSinal::ForaDaSala);
            }
            if !v.no_ar.contains_key(&emissor) {
                return Err(ErroSinal::SemTransmissao(emissor));
            }
            v.stun.clone()
        };
        let mut cfg = self.base.clone();
        if cfg.stun.is_empty() {
            cfg.stun = stun;
        }
        let receptor =
            Arc::new(Receptor::iniciar(cfg).map_err(|e| ErroSinal::Midia(e.to_string()))?);
        let token = self.tokens.fetch_add(1, Ordering::Relaxed);
        self.cmd
            .send(Comando::Assistir {
                emissor,
                token,
                receptor: receptor.clone(),
            })
            .map_err(|_| ErroSinal::Fechou)?;
        Ok(Assistindo {
            receptor,
            emissor,
            token,
            cmd: self.cmd.clone(),
        })
    }

    /// Aponta um ponto ou envia ponto de traço efêmero (`x`, `y` em `0.0..=1.0`) sobre `emissor`.
    pub fn ping_tela(&self, emissor: PeerId, x: f32, y: f32, traco: bool, inicio: bool) {
        let _ = self.cmd.send(Comando::PingTela {
            emissor,
            x,
            y,
            traco,
            inicio,
        });
    }

    /// Envia uma reação (`0..=4`) para a sala (opcionalmente direcionada a uma transmissão).
    pub fn reacao(&self, alvo: Option<PeerId>, tipo: u8) {
        let _ = self.cmd.send(Comando::Reacao { alvo, tipo });
    }

    /// Sai da sala educadamente (`sair` + Close) e espera a tarefa terminar (até 3 s).
    pub async fn sair(mut self) {
        let _ = self.cmd.send(Comando::Sair);
        if let Some(t) = self.tarefa.take() {
            crate::esperar_ou_abortar(t).await;
        }
    }
}

impl Drop for Espectador {
    /// Soltar sem [`Self::sair`] também sai educadamente, em segundo plano (até 3 s).
    fn drop(&mut self) {
        if let Some(t) = self.tarefa.take() {
            let _ = self.cmd.send(Comando::Sair);
            crate::soltar_tarefa(t);
        }
    }
}

fn avisar(tx: &flume::Sender<EventoEspectador>, e: EventoEspectador) {
    if let Err(flume::TrySendError::Full(e)) = tx.try_send(e) {
        log::debug!("espectador: fila de eventos cheia; perdido {e:?}");
    }
}

/// Uma transmissão aberta.
struct Aberta {
    token: u64,
    receptor: Arc<Receptor>,
    candidatos: flume::Receiver<String>,
    /// Para onde foi a última oferta (`None` = repasse); `None` fora = sem oferta.
    alvo: Option<Option<PeerId>>,
    ofertada_em: Option<Instant>,
    respondida: bool,
    conectou: bool,
    conectado_em: Option<Instant>,
    quadros_na_conexao: u64,
    pediu_chave_em: Option<Instant>,
    refazer_em: Option<Instant>,
}

impl Aberta {
    fn nova(token: u64, receptor: Arc<Receptor>) -> Self {
        Self {
            token,
            candidatos: receptor.candidatos_locais(),
            receptor,
            alvo: None,
            ofertada_em: None,
            respondida: false,
            conectou: false,
            conectado_em: None,
            quadros_na_conexao: 0,
            pediu_chave_em: None,
            refazer_em: Some(Instant::now()),
        }
    }
}

enum Fim {
    Sair,
    Recusado(String),
    Caiu(String),
}

/// Recusas que passam sozinhas (vale tentar de novo).
fn recusa_passageira(motivo: &str) -> bool {
    matches!(motivo, "servidor cheio" | "sala cheia")
}

async fn rodar(
    cfg: ConfigEspectador,
    visto: Arc<Mutex<Visto>>,
    mut cmd: mpsc::UnboundedReceiver<Comando>,
    tx: flume::Sender<EventoEspectador>,
) {
    let mut abertas: HashMap<PeerId, Aberta> = HashMap::new();
    let mut tentativa = 0u32;
    loop {
        tentativa += 1;
        avisar(&tx, EventoEspectador::Conectando { tentativa });
        let (fim, entrou) = sessao(&cfg, &visto, &mut cmd, &tx, &mut abertas).await;
        {
            let mut v = visto.lock().unwrap_or_else(|e| e.into_inner());
            v.na_sala = false;
        }
        for a in abertas.values_mut() {
            // Refaz a oferta quando voltar (o emissor tirou este espectador).
            a.alvo = None;
            a.ofertada_em = None;
            a.refazer_em = None;
        }
        if entrou {
            tentativa = 1;
        }
        let motivo = match fim {
            Fim::Sair => break,
            Fim::Recusado(m) if !recusa_passageira(&m) => {
                log::warn!("espectador: entrada recusada: {m}");
                avisar(&tx, EventoEspectador::Recusado { motivo: m });
                break;
            }
            Fim::Recusado(m) | Fim::Caiu(m) => m,
        };
        avisar(
            &tx,
            EventoEspectador::Caiu {
                motivo: motivo.clone(),
            },
        );
        if !cfg.reconectar {
            break;
        }
        let espera =
            (Duration::from_secs(1) * 2u32.pow(tentativa.saturating_sub(1).min(4))).min(ESPERA_MAX);
        log::info!("espectador: conexão caiu ({motivo}); tentando de novo em {espera:?}");
        let ate = tokio::time::Instant::now() + espera;
        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(ate) => break,
                c = cmd.recv() => match c {
                    Some(Comando::Sair) | None => {
                        avisar(&tx, EventoEspectador::Encerrado);
                        return;
                    }
                    Some(c) => comando_fora(c, &mut abertas),
                },
            }
        }
    }
    avisar(&tx, EventoEspectador::Encerrado);
}

/// Comandos que chegam sem conexão com o servidor.
fn comando_fora(c: Comando, abertas: &mut HashMap<PeerId, Aberta>) {
    match c {
        Comando::Assistir {
            emissor,
            token,
            receptor,
        } => {
            let mut a = Aberta::nova(token, receptor);
            a.refazer_em = None;
            abertas.insert(emissor, a);
        }
        Comando::Parar { emissor, token } => {
            if abertas.get(&emissor).is_some_and(|a| a.token == token) {
                abertas.remove(&emissor);
            }
        }
        Comando::Sair | Comando::PingTela { .. } | Comando::Reacao { .. } => {}
    }
}

/// Repasse P2P na árvore: quando este espectador recebe `filhos` do servidor, espelha os
/// pacotes codificados do `Receptor` direto para um `Transmissor` (sem recodificar).
struct RepasseArvore {
    emissor: PeerId,
    receptor: Arc<Receptor>,
    transmissor: Arc<Transmissor>,
    eventos: flume::Receiver<EventoTransmissor>,
}

impl Drop for RepasseArvore {
    fn drop(&mut self) {
        self.receptor.repassar(None);
    }
}

/// Uma conexão do começo ao fim. Devolve como acabou e se chegou a entrar.
async fn sessao(
    cfg: &ConfigEspectador,
    visto: &Mutex<Visto>,
    cmd: &mut mpsc::UnboundedReceiver<Comando>,
    tx: &flume::Sender<EventoEspectador>,
    abertas: &mut HashMap<PeerId, Aberta>,
) -> (Fim, bool) {
    let mut ws = match ClienteSinal::conectar(&cfg.conexao, Papel::Espectador).await {
        Ok(ws) => ws,
        Err(e) => return (Fim::Caiu(e.to_string()), false),
    };
    let (voce, stun) = match ws.entrar(Papel::Espectador, &cfg.entrada).await {
        Ok(x) => x,
        Err(ErroSinal::Recusado(m)) => return (Fim::Recusado(m), false),
        Err(e) => return (Fim::Caiu(e.to_string()), false),
    };
    log::info!("espectador: na sala {} como {voce}", cfg.entrada.sala);
    // Quem estava no ar antes da queda e ainda não foi confirmado nesta conexão.
    let mut a_confirmar: HashSet<PeerId> = {
        let mut v = visto.lock().unwrap_or_else(|e| e.into_inner());
        v.na_sala = true;
        v.stun = stun.clone();
        v.no_ar.keys().copied().collect()
    };
    let mut lista_completa = false;
    avisar(tx, EventoEspectador::NaSala { voce, stun });

    let mut rotas: HashMap<PeerId, Rota> = HashMap::new();
    let mut filhos_arvore: HashSet<PeerId> = HashSet::new();
    let mut arvore: Option<RepasseArvore> = None;
    let mut ping = tokio::time::interval(PING);
    ping.tick().await;
    let mut vigia = tokio::time::interval(VIGIA);

    let fim = loop {
        let mut saida: Vec<DoCliente> = Vec::new();
        tokio::select! {
            m = ws.receber() => {
                let m = match m {
                    Ok(Some(m)) => m,
                    Ok(None) => break Fim::Caiu("o servidor fechou a conexão".into()),
                    Err(e) => break Fim::Caiu(e.to_string()),
                };
                match m {
                    DoServidor::Entrou { quem, nome, papel } => {
                        avisar(tx, EventoEspectador::Entrou { quem, nome, papel });
                    }
                    DoServidor::Saiu { quem } => {
                        if filhos_arvore.remove(&quem) {
                            if let Some(ar) = &arvore {
                                ar.transmissor.remover(quem);
                            }
                            if filhos_arvore.is_empty() {
                                arvore = None;
                            }
                        }
                        avisar(tx, EventoEspectador::Saiu { quem });
                    }
                    DoServidor::NoAr {
                        emissor,
                        nome,
                        camera,
                    } => {
                        a_confirmar.remove(&emissor);
                        let novo = visto
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .no_ar
                            .insert(emissor, nome.clone())
                            .is_none();
                        if novo {
                            avisar(
                                tx,
                                EventoEspectador::TransmissaoNoAr {
                                    emissor,
                                    nome,
                                    camera,
                                },
                            );
                        }
                        if let Some(a) = abertas.get_mut(&emissor) {
                            if a.alvo.is_none() {
                                a.refazer_em = Some(Instant::now());
                            }
                        }
                    }
                    DoServidor::ForaDoAr { emissor } => {
                        fora_do_ar(visto, tx, emissor);
                        rotas.remove(&emissor);
                        if arvore.as_ref().is_some_and(|ar| ar.emissor == emissor) {
                            arvore = None;
                        }
                        if let Some(a) = abertas.get_mut(&emissor) {
                            a.refazer_em = None;
                            a.alvo = None;
                        }
                    }
                    DoServidor::RotaDe { emissor, rota, .. } => {
                        let mudou = rotas.insert(emissor, rota) != Some(rota);
                        if let Some(a) = abertas.get_mut(&emissor) {
                            let alvo = alvo_da_rota(emissor, Some(rota));
                            if mudou && a.alvo.is_some() && a.alvo != alvo {
                                a.refazer_em = Some(Instant::now());
                            }
                        }
                    }
                    // A rota "antiga" chega depois da lista de transmissões no ar: quem
                    // não foi confirmado saiu do ar enquanto estávamos fora.
                    DoServidor::Rota { .. } => {
                        if !lista_completa {
                            lista_completa = true;
                            for e in a_confirmar.drain() {
                                fora_do_ar(visto, tx, e);
                            }
                        }
                    }
                    DoServidor::Filhos { filhos } => {
                        let novos: HashSet<PeerId> = filhos.into_iter().collect();
                        if let Some(ar) = &arvore {
                            for p in filhos_arvore.difference(&novos) {
                                ar.transmissor.remover(*p);
                            }
                        }
                        filhos_arvore = novos;
                        if filhos_arvore.is_empty() {
                            arvore = None;
                        }
                    }
                    DoServidor::Sdp { de, sdp } => {
                        let alvo = abertas.iter_mut().find(|(_, a)| a.alvo == Some(de));
                        if let Some((e, a)) = alvo {
                            if a.respondida {
                                continue;
                            }
                            match a.receptor.aceitar_resposta(&sdp) {
                                Ok(()) => a.respondida = true,
                                Err(err) => {
                                    log::warn!("espectador: answer de {e} recusado: {err}");
                                    a.refazer_em = Some(Instant::now() + REFAZER);
                                }
                            }
                        } else if let Some(filho) = de.filter(|p| filhos_arvore.contains(p)) {
                            // Oferta de um filho da árvore P2P: repassa a transmissão aberta.
                            if arvore.is_none() {
                                if let Some((&em, a)) = abertas.iter().next() {
                                    let (tx_q, rx_q) = flume::bounded(512);
                                    let stun_lista = visto
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .stun
                                        .clone();
                                    if let Ok(tr) = Transmissor::iniciar(
                                        ConfigTransmissor {
                                            stun: stun_lista,
                                            bwe: false,
                                            max_espectadores: 4,
                                            ..Default::default()
                                        },
                                        rx_q,
                                        a.receptor.controle(),
                                    ) {
                                        a.receptor.repassar(Some(tx_q));
                                        let eventos = tr.eventos();
                                        arvore = Some(RepasseArvore {
                                            emissor: em,
                                            receptor: a.receptor.clone(),
                                            transmissor: Arc::new(tr),
                                            eventos,
                                        });
                                        log::info!("árvore: repassando emissor {em} para filhos P2P");
                                    }
                                }
                            }
                            if let Some(ar) = &arvore {
                                match ar.transmissor.aceitar_oferta_async(filho, &sdp).await {
                                    Ok(answer) => saida.push(DoCliente::Sdp {
                                        para: Some(filho),
                                        sdp: answer,
                                    }),
                                    Err(err) => {
                                        log::warn!("árvore: oferta de {filho} recusada: {err}");
                                    }
                                }
                            }
                        }
                    }
                    DoServidor::Candidato { de, candidato } => {
                        if let Some((_, a)) = abertas.iter().find(|(_, a)| a.alvo == Some(de)) {
                            a.receptor.candidato_remoto(&candidato);
                        } else if let (Some(filho), Some(ar)) =
                            (de.filter(|p| filhos_arvore.contains(p)), &arvore)
                        {
                            ar.transmissor.candidato_remoto(filho, &candidato);
                        }
                    }
                    DoServidor::PedirChave { .. } => {
                        if let Some(ar) = &arvore {
                            ar.receptor.pedir_chave();
                            saida.push(DoCliente::PedirChaveDe {
                                emissor: ar.emissor,
                            });
                        }
                    }
                    DoServidor::PingTela {
                        emissor,
                        de,
                        nome,
                        x,
                        y,
                        traco,
                        inicio,
                    } => avisar(
                        tx,
                        EventoEspectador::PingTela {
                            emissor,
                            de,
                            nome,
                            x,
                            y,
                            traco,
                            inicio,
                        },
                    ),
                    DoServidor::Reacao {
                        de,
                        nome,
                        alvo,
                        tipo,
                    } => avisar(
                        tx,
                        EventoEspectador::Reacao {
                            de,
                            nome,
                            alvo,
                            tipo,
                        },
                    ),
                    DoServidor::Recusado { motivo } => {
                        // Já na sala (ex.: repasse indisponível): refaz mais tarde.
                        log::warn!("espectador: servidor avisou: {motivo}");
                        for a in abertas.values_mut() {
                            if a.alvo == Some(None) && !a.respondida {
                                a.refazer_em = Some(Instant::now() + REFAZER * 2);
                            }
                        }
                    }
                    DoServidor::Bemvindo { .. } | DoServidor::Pong => {}
                }
            }
            c = cmd.recv() => match c {
                Some(Comando::Sair) | None => {
                    crate::sair_educado(ws).await;
                    return (Fim::Sair, true);
                }
                Some(Comando::Assistir { emissor, token, receptor }) => {
                    // Oferta já, sem esperar a próxima checagem.
                    let mut a = Aberta::nova(token, receptor);
                    let no_ar = visto
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .no_ar
                        .contains_key(&emissor);
                    vigiar(emissor, &mut a, no_ar, rotas.get(&emissor).copied(), &mut saida);
                    abertas.insert(emissor, a);
                }
                Some(Comando::Parar { emissor, token }) => {
                    if abertas.get(&emissor).is_some_and(|a| a.token == token) {
                        abertas.remove(&emissor);
                        if arvore.as_ref().is_some_and(|ar| ar.emissor == emissor) {
                            arvore = None;
                        }
                    }
                }
                Some(Comando::PingTela {
                    emissor,
                    x,
                    y,
                    traco,
                    inicio,
                }) => {
                    saida.push(DoCliente::PingTela {
                        emissor,
                        x,
                        y,
                        traco,
                        inicio,
                    });
                }
                Some(Comando::Reacao { alvo, tipo }) => {
                    saida.push(DoCliente::Reacao { alvo, tipo });
                }
            },
            _ = vigia.tick() => {
                let no_ar = visto.lock().unwrap_or_else(|e| e.into_inner()).no_ar.clone();
                for (e, a) in abertas.iter_mut() {
                    vigiar(*e, a, no_ar.contains_key(e), rotas.get(e).copied(), &mut saida);
                }
                if let Some(ar) = &arvore {
                    while let Ok(ev) = ar.eventos.try_recv() {
                        if let EventoTransmissor::CandidatoLocal { peer, candidato } = ev {
                            if filhos_arvore.contains(&peer) {
                                saida.push(DoCliente::Candidato {
                                    para: Some(peer),
                                    candidato,
                                });
                            }
                        }
                    }
                }
            }
            _ = ping.tick() => saida.push(DoCliente::Ping),
        }
        let mut caiu = None;
        for m in saida {
            if let Err(e) = ws.enviar(&m).await {
                caiu = Some(e.to_string());
                break;
            }
        }
        if let Some(m) = caiu {
            break Fim::Caiu(m);
        }
    };
    (fim, true)
}

fn fora_do_ar(visto: &Mutex<Visto>, tx: &flume::Sender<EventoEspectador>, emissor: PeerId) {
    let saiu = visto
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .no_ar
        .remove(&emissor)
        .is_some();
    if saiu {
        avisar(tx, EventoEspectador::TransmissaoFora { emissor });
    }
}

/// Para onde mandar a oferta: o próprio emissor, um pai da árvore P2P ou o repasse (`None`).
fn alvo_da_rota(emissor: PeerId, rota: Option<Rota>) -> Option<Option<PeerId>> {
    match rota {
        Some(Rota::Repasse) => Some(None),
        Some(Rota::Arvore { pai }) => Some(Some(pai)),
        // Reserva (WS) ainda não existe do lado do app: tenta direto.
        _ => Some(Some(emissor)),
    }
}

/// Checagens de uma transmissão aberta; o que precisa ir ao servidor vai em `saida`.
fn vigiar(
    emissor: PeerId,
    a: &mut Aberta,
    no_ar: bool,
    rota: Option<Rota>,
    saida: &mut Vec<DoCliente>,
) {
    let agora = Instant::now();
    // Candidatos locais novos (trickle).
    while let Ok(c) = a.candidatos.try_recv() {
        if let Some(para) = a.alvo {
            saida.push(DoCliente::Candidato { para, candidato: c });
        }
    }
    if !no_ar {
        return;
    }
    let conectado = a.receptor.conectado();
    if conectado && !a.conectou {
        a.conectou = true;
        a.conectado_em = Some(agora);
        a.quadros_na_conexao = a.receptor.quadros_decodificados();
    } else if !conectado && a.conectou {
        log::info!("espectador: mídia de {emissor} caiu; refazendo a oferta");
        a.conectou = false;
        a.refazer_em = Some(agora + REFAZER);
    }
    // Sem resposta no prazo.
    if a.alvo.is_some()
        && !a.respondida
        && a.ofertada_em
            .is_some_and(|t| agora.duration_since(t) > PRAZO_RESPOSTA)
        && a.refazer_em.is_none()
    {
        log::info!("espectador: {emissor} não respondeu a oferta; tentando de novo");
        a.refazer_em = Some(agora);
    }
    // Conectado e sem quadro: pede quadro-chave (no máximo a cada 3 s).
    if conectado
        && a.receptor.quadros_decodificados() == a.quadros_na_conexao
        && a.conectado_em
            .is_some_and(|t| agora.duration_since(t) > SEM_QUADRO)
        && a.pediu_chave_em
            .is_none_or(|t| agora.duration_since(t) > SEM_QUADRO)
    {
        a.pediu_chave_em = Some(agora);
        a.receptor.pedir_chave();
        saida.push(DoCliente::PedirChaveDe { emissor });
    }
    if a.refazer_em.is_some_and(|t| agora >= t) {
        a.refazer_em = None;
        let Some(para) = alvo_da_rota(emissor, rota) else {
            return;
        };
        match a.receptor.criar_oferta() {
            Ok(sdp) => {
                a.alvo = Some(para);
                a.ofertada_em = Some(agora);
                a.respondida = false;
                a.conectou = false;
                a.conectado_em = None;
                saida.push(DoCliente::Sdp { para, sdp });
            }
            Err(e) => {
                log::warn!("espectador: oferta para {emissor} falhou: {e}");
                a.refazer_em = Some(agora + REFAZER);
            }
        }
    }
}
