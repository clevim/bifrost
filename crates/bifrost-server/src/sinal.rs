//! Sinalização: salas em memória, convites, WebSocket JSON e API do emissor.
//!
//! Rotas HTTP:
//! - `GET /saude`: 200 sem dados internos.
//! - `POST /api/salas` (login do Access): cria sala e devolve convites.
//! - `POST /api/salas/{sala}/convites` (login, dono): gera mais convites.
//! - `DELETE /api/salas/{sala}` (login, dono): encerra a sala (invalida os convites).
//! - `GET /ws`: WebSocket com `DoCliente`/`DoServidor` (espectadores; bypass no Access).
//! - `GET /emissor/ws`: o mesmo WebSocket, num caminho protegido pelo Access.
//! - `GET /`, `GET /sala/{id}`, `GET /web/*`: a página de quem assiste ([`crate::web`]).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use bifrost_core::proto::{DoCliente, DoServidor, Papel, PeerId, Rota};
use futures_util::{SinkExt, StreamExt};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio::task::JoinHandle;

use crate::access::{Identidade, VerificadorAccess, HEADER_JWT};
use crate::config::ConfigSinal;
use crate::convite::{agora_unix, ChaveConvite};
use crate::limite::Balde;
use crate::repasse::{ComandoRepasse, Repasse};
use crate::rotas::{InfoEspectador, PlanejadorRotas, Plano};

/// Tamanho máximo do nome de sala aceito.
const SALA_MAX: usize = 64;
/// Tamanho máximo do nome de exibição.
const NOME_MAX: usize = 40;
/// Intervalo mínimo entre dois `pedir_chave` do mesmo espectador.
const PEDIR_CHAVE_MIN: Duration = Duration::from_millis(500);
/// Intervalo mínimo entre dois pings de clique na tela por conexão.
const PING_TELA_MIN: Duration = Duration::from_millis(200);
/// Intervalo mínimo entre pontos de traço efêmero (laser pointer) por conexão (~35 Hz).
const TRACO_TELA_MIN: Duration = Duration::from_millis(28);
/// Intervalo mínimo entre duas reações por conexão.
const REACAO_MIN: Duration = Duration::from_millis(300);
/// Código máximo de reação aceito (0..=4).
const REACAO_MAX: u8 = 4;

/// Espectador que faz esta quantidade de ofertas diretas ao mesmo emissor dentro da janela
/// não está conseguindo o P2P (ex.: CGNAT simétrico): passa para o repasse.
const OFERTAS_DIRETAS: u32 = 3;
const JANELA_OFERTAS: Duration = Duration::from_secs(120);

/// Um participante de uma sala.
struct Membro {
    nome: String,
    papel: Papel,
    saida: mpsc::Sender<DoServidor>,
    fechar: Arc<Notify>,
    /// Rota dada na entrada (`Rota` sem emissor, para quem só entende um emissor).
    rota: Option<Rota>,
    /// Espectador: rota até cada emissor no ar (`RotaDe`).
    rotas: HashMap<PeerId, Rota>,
    /// Espectador: ofertas diretas a cada emissor e quando a contagem começou.
    ofertas: HashMap<PeerId, (u32, Instant)>,
    /// Emissor: últimos `filhos` mandados (só manda de novo quando muda).
    filhos_avisados: Option<Vec<PeerId>>,
    /// Emissor: já avisado para publicar no repasse.
    avisou_repasse: bool,
    upload_kbps: Option<u32>,
    ajuda_transmitir: bool,
    nativo: bool,
    camera: bool,
}

impl Membro {
    /// Manda sem bloquear; fila cheia = cliente lento, a conexão é fechada.
    fn enviar(&self, m: DoServidor) {
        if let Err(mpsc::error::TrySendError::Full(_)) = self.saida.try_send(m) {
            self.fechar.notify_one();
        }
    }
}

struct Sala {
    dono: String,
    /// Expiração Unix do último convite emitido (usada para persistência entre reinícios).
    expira: u64,
    vazia_desde: Option<Instant>,
    membros: HashMap<PeerId, Membro>,
}

/// Formato persistido em disco (`BIFROST_ESTADO`) para salas sobreviverem a reinícios.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SalaSalva {
    id: String,
    dono: String,
    expira: u64,
}

impl Sala {
    /// Emissores (transmissões no ar), em ordem de entrada.
    fn emissores(&self) -> Vec<PeerId> {
        let mut v: Vec<PeerId> = self
            .membros
            .iter()
            .filter(|(_, m)| m.papel == Papel::Emissor)
            .map(|(id, _)| *id)
            .collect();
        v.sort_unstable();
        v
    }

    fn eh_emissor(&self, id: PeerId) -> bool {
        self.membros
            .get(&id)
            .is_some_and(|m| m.papel == Papel::Emissor)
    }

    /// Espectadores com `rota` até `emissor`.
    fn com_rota(&self, emissor: PeerId, rota: Rota) -> Vec<PeerId> {
        let mut v: Vec<PeerId> = self
            .membros
            .iter()
            .filter(|(_, m)| m.papel == Papel::Espectador && m.rotas.get(&emissor) == Some(&rota))
            .map(|(id, _)| *id)
            .collect();
        v.sort_unstable();
        v
    }

    /// O que o planejador sabe dos espectadores, com a rota até `emissor`.
    fn info_espectadores(&self, emissor: Option<PeerId>, sem: PeerId) -> Vec<InfoEspectador> {
        let mut v: Vec<InfoEspectador> = self
            .membros
            .iter()
            .filter(|(i, m)| m.papel == Papel::Espectador && **i != sem)
            .map(|(i, m)| InfoEspectador {
                id: *i,
                rota: match emissor {
                    Some(e) => m.rotas.get(&e).copied(),
                    None => m.rota,
                },
                upload_kbps: m.upload_kbps,
                ajuda_transmitir: m.ajuda_transmitir,
                nativo: m.nativo,
            })
            .collect();
        v.sort_unstable_by_key(|i| i.id);
        v
    }

    /// Atualiza cada emissor (filhos diretos + repasse) e cada espectador que atua como
    /// pai na árvore P2P (lista de filhos).
    fn avisar_emissores(&mut self) {
        for e in self.emissores() {
            let filhos = self.com_rota(e, Rota::Direto);
            let repasse = !self.com_rota(e, Rota::Repasse).is_empty();
            let Some(m) = self.membros.get_mut(&e) else {
                continue;
            };
            if m.filhos_avisados.as_ref() != Some(&filhos) {
                m.enviar(DoServidor::Filhos {
                    filhos: filhos.clone(),
                });
                m.filhos_avisados = Some(filhos);
            }
            if repasse && !m.avisou_repasse {
                // O protocolo não tem mensagem própria para isso; `Rota { Repasse }`
                // para o emissor quer dizer "publique também no repasse".
                m.enviar(DoServidor::Rota {
                    rota: Rota::Repasse,
                    reserva: None,
                });
                m.avisou_repasse = true;
            }
        }
        // Espectadores que ajudam na árvore recebem os filhos que apontam para eles.
        let mut por_pai: HashMap<PeerId, Vec<PeerId>> = HashMap::new();
        for (&id, m) in &self.membros {
            if m.papel != Papel::Espectador {
                continue;
            }
            for r in m.rotas.values() {
                if let Rota::Arvore { pai } = *r {
                    por_pai.entry(pai).or_default().push(id);
                }
            }
        }
        let espectadores: Vec<PeerId> = self
            .membros
            .iter()
            .filter(|(_, m)| m.papel == Papel::Espectador)
            .map(|(id, _)| *id)
            .collect();
        for p in espectadores {
            let mut filhos = por_pai.remove(&p).unwrap_or_default();
            filhos.sort_unstable();
            filhos.dedup();
            let Some(m) = self.membros.get_mut(&p) else {
                continue;
            };
            let tinha = m
                .filhos_avisados
                .as_ref()
                .is_some_and(|v| !v.is_empty());
            if (!filhos.is_empty() || tinha) && m.filhos_avisados.as_ref() != Some(&filhos) {
                m.enviar(DoServidor::Filhos {
                    filhos: filhos.clone(),
                });
                m.filhos_avisados = Some(filhos);
            }
        }
    }

    /// Canal do repasse para um participante: cada transmissão tem o seu
    /// (`sala#emissor`). O espectador usa o do primeiro emissor que o põe no repasse
    /// (por enquanto, um emissor por espectador no repasse).
    ///
    /// Sem ninguém no ar, o espectador fica num canal só dele na sala (aceito, sem
    /// mídia): quando um emissor entrar, ele recebe `rota_de` e oferece de novo.
    fn canal_repasse(&self, sala: &str, eu: PeerId, papel: Papel) -> Option<String> {
        let emissor = match papel {
            Papel::Emissor => eu,
            Papel::Espectador => {
                let emissores = self.emissores();
                let m = self.membros.get(&eu)?;
                match emissores
                    .iter()
                    .copied()
                    .find(|e| m.rotas.get(e) == Some(&Rota::Repasse))
                    .or(emissores.first().copied())
                {
                    Some(e) => e,
                    None => return Some(format!("{sala}#sem-emissor")),
                }
            }
        };
        Some(format!("{sala}#{emissor}"))
    }
}

/// Sala recém-criada.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SalaCriada {
    pub sala: String,
    pub convite_emissor: String,
    pub convite_espectador: String,
    /// Expiração dos convites (segundos Unix).
    pub expira: u64,
}

/// Pedido de convite novo.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PedidoConvite {
    pub papel: Papel,
    /// Validade em segundos (limitada pelo servidor).
    pub validade_s: Option<u64>,
}

/// Convite gerado.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConviteGerado {
    pub convite: String,
    pub expira: u64,
}

/// Corpo (vazio) de `POST /api/salas`. Exigir JSON obriga o navegador a fazer
/// preflight em pedidos de outra origem (proteção contra CSRF com o cookie do Access).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PedidoSala {}

/// Erros da API e da entrada na sala.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Recusa {
    #[error("sala inválida")]
    SalaInvalida,
    #[error("convite inválido")]
    Convite,
    #[error("login necessário")]
    Login,
    #[error("sala encerrada")]
    SalaNaoExiste,
    #[error("sala cheia")]
    SalaCheia,
    #[error("a sala já tem emissor")]
    JaTemEmissor,
    #[error("a sala já tem transmissões demais")]
    EmissoresDemais,
    #[error("servidor cheio")]
    Cheio,
    #[error("só o dono da sala pode fazer isso")]
    NaoEhDono,
}

impl Recusa {
    fn status(&self) -> StatusCode {
        match self {
            Recusa::SalaInvalida | Recusa::Convite => StatusCode::BAD_REQUEST,
            Recusa::Login => StatusCode::UNAUTHORIZED,
            Recusa::NaoEhDono => StatusCode::FORBIDDEN,
            Recusa::SalaNaoExiste => StatusCode::NOT_FOUND,
            Recusa::SalaCheia | Recusa::JaTemEmissor | Recusa::EmissoresDemais => {
                StatusCode::CONFLICT
            }
            Recusa::Cheio => StatusCode::SERVICE_UNAVAILABLE,
        }
    }
}

impl IntoResponse for Recusa {
    fn into_response(self) -> Response {
        let corpo = serde_json::json!({ "erro": self.to_string() });
        (self.status(), Json(corpo)).into_response()
    }
}

/// Dados do pedido de entrada (vindos de `DoCliente::Entrar`).
struct PedidoEntrada {
    sala: String,
    convite: String,
    papel: Papel,
    nome: String,
    upload_kbps: Option<u32>,
    ajuda_transmitir: bool,
    nativo: bool,
    camera: bool,
}

/// Estado do servidor de sinalização.
pub struct Estado {
    cfg: ConfigSinal,
    chave: ChaveConvite,
    verificador: Arc<dyn VerificadorAccess>,
    planejador: Arc<dyn PlanejadorRotas>,
    repasse: Option<Repasse>,
    salas: Mutex<HashMap<String, Sala>>,
    proximo_peer: AtomicU32,
    conexoes: AtomicUsize,
}

impl Estado {
    pub fn novo(
        cfg: ConfigSinal,
        chave: ChaveConvite,
        verificador: Arc<dyn VerificadorAccess>,
        planejador: Arc<dyn PlanejadorRotas>,
        repasse: Option<Repasse>,
    ) -> Arc<Self> {
        let mut salas = HashMap::new();
        if let Some(caminho) = &cfg.arquivo_estado {
            if let Ok(texto) = std::fs::read_to_string(caminho) {
                if let Ok(salvas) = serde_json::from_str::<Vec<SalaSalva>>(&texto) {
                    let agora = agora_unix();
                    for s in salvas {
                        if s.expira > agora {
                            salas.insert(
                                s.id,
                                Sala {
                                    dono: s.dono,
                                    expira: s.expira,
                                    vazia_desde: Some(Instant::now()),
                                    membros: HashMap::new(),
                                },
                            );
                        }
                    }
                    if !salas.is_empty() {
                        tracing::info!(
                            salas = salas.len(),
                            arquivo = %caminho.display(),
                            "salas restauradas do disco"
                        );
                    }
                }
            }
        }
        Arc::new(Self {
            cfg,
            chave,
            verificador,
            planejador,
            repasse,
            salas: Mutex::new(salas),
            proximo_peer: AtomicU32::new(1),
            conexoes: AtomicUsize::new(0),
        })
    }

    /// Salva a lista de salas ativas em disco (escrita atômica tmp + rename), se configurado.
    fn persistir_salas(&self) {
        let Some(caminho) = &self.cfg.arquivo_estado else {
            return;
        };
        let lista: Vec<SalaSalva> = self
            .salas()
            .iter()
            .map(|(id, s)| SalaSalva {
                id: id.clone(),
                dono: s.dono.clone(),
                expira: s.expira,
            })
            .collect();
        let Ok(json) = serde_json::to_vec(&lista) else {
            return;
        };
        if let Some(pai) = caminho.parent().filter(|p| !p.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(pai);
        }
        let tmp = caminho.with_extension("json.tmp");
        if let Err(e) = std::fs::write(&tmp, &json).and_then(|_| std::fs::rename(&tmp, caminho)) {
            tracing::warn!(%e, arquivo = %caminho.display(), "não deu para salvar o estado das salas");
        }
    }

    fn salas(&self) -> MutexGuard<'_, HashMap<String, Sala>> {
        // Nenhum código segura o lock entrando em pânico de propósito; se acontecer,
        // o mapa ainda é consistente o bastante para seguir.
        self.salas.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Configuração opcional de Discord HTTP Interactions (`/live`).
    pub fn discord(&self) -> Option<&crate::config::ConfigDiscord> {
        self.cfg.discord.as_ref()
    }

    /// O roteador HTTP completo.
    pub fn rotas(self: &Arc<Self>) -> Router {
        let api = Router::new()
            .route("/api/salas", post(api_criar_sala))
            .route("/api/salas/{sala}/convites", post(api_convite))
            .route("/api/salas/{sala}", delete(api_apagar_sala))
            .layer(DefaultBodyLimit::max(4096));
        let discord = Router::new()
            .route("/api/discord/interacoes", post(crate::discord::interacao))
            .layer(DefaultBodyLimit::max(64 * 1024));
        Router::new()
            .route("/saude", get(saude))
            .route("/ws", get(ws))
            // Mesmo WebSocket num caminho que o Access protege (o do `/ws` fica em
            // bypass para espectadores); é por aqui que o emissor chega com o JWT.
            .route("/emissor/ws", get(ws))
            .merge(api)
            .merge(discord)
            .merge(crate::web::rotas())
            .with_state(self.clone())
    }

    /// Sobe a limpeza periódica de salas vazias.
    pub fn iniciar_limpeza(self: &Arc<Self>) -> JoinHandle<()> {
        let estado = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut t = tokio::time::interval(Duration::from_secs(30));
            loop {
                t.tick().await;
                let Some(e) = estado.upgrade() else { break };
                e.limpar();
            }
        })
    }

    /// Apaga salas vazias há mais de `sala_vazia` (com persistência ligada, mantém
    /// enquanto algum convite da sala ainda não expirou).
    pub fn limpar(&self) {
        let prazo = self.cfg.limites.sala_vazia;
        let persistente = self.cfg.arquivo_estado.is_some();
        let agora = agora_unix();
        let mudou = {
            let mut salas = self.salas();
            let antes = salas.len();
            salas.retain(|id, s| {
                let fica = if persistente {
                    s.vazia_desde.is_none() || s.expira > agora
                } else {
                    s.vazia_desde.is_none_or(|t| t.elapsed() < prazo)
                };
                if !fica {
                    tracing::info!(sala = %id, "sala vazia apagada");
                }
                fica
            });
            salas.len() != antes
        };
        if mudou {
            self.persistir_salas();
        }
    }

    /// Quantas salas existem (diagnóstico e testes).
    pub fn numero_de_salas(&self) -> usize {
        self.salas().len()
    }

    async fn identidade(&self, headers: &HeaderMap) -> Result<Option<Identidade>, StatusCode> {
        let jwt = match headers.get(HEADER_JWT) {
            None => None,
            Some(v) => Some(v.to_str().map_err(|_| StatusCode::UNAUTHORIZED)?),
        };
        self.verificador.verificar(jwt).await.map_err(|e| {
            tracing::warn!(%e, "login do Access recusado");
            StatusCode::UNAUTHORIZED
        })
    }

    fn validade(&self, pedida: Option<u64>) -> u64 {
        let max = self.cfg.limites.validade_max_convite.as_secs();
        let v = pedida.unwrap_or(self.cfg.validade_convite.as_secs());
        agora_unix().saturating_add(v.clamp(60, max.max(60)))
    }

    /// Cria uma sala para `dono` e devolve os convites.
    pub fn criar_sala(&self, dono: &Identidade) -> Result<SalaCriada, Recusa> {
        let mut id = [0u8; 16];
        rand::rng().fill_bytes(&mut id);
        let sala = URL_SAFE_NO_PAD.encode(id);
        let expira = self.validade(None);
        {
            let mut salas = self.salas();
            if salas.len() >= self.cfg.limites.max_salas {
                return Err(Recusa::Cheio);
            }
            salas.insert(
                sala.clone(),
                Sala {
                    dono: dono.sujeito.clone(),
                    expira,
                    vazia_desde: Some(Instant::now()),
                    membros: HashMap::new(),
                },
            );
        }
        self.persistir_salas();
        tracing::info!(%sala, "sala criada");
        Ok(SalaCriada {
            convite_emissor: self.chave.gerar(&sala, Papel::Emissor, expira),
            convite_espectador: self.chave.gerar(&sala, Papel::Espectador, expira),
            sala,
            expira,
        })
    }

    /// Gera um convite novo para uma sala existente (só o dono).
    pub fn gerar_convite(
        &self,
        dono: &Identidade,
        sala: &str,
        pedido: &PedidoConvite,
    ) -> Result<ConviteGerado, Recusa> {
        let expira = self.validade(pedido.validade_s);
        {
            let mut salas = self.salas();
            let s = salas.get_mut(sala).ok_or(Recusa::SalaNaoExiste)?;
            if s.dono != dono.sujeito {
                return Err(Recusa::NaoEhDono);
            }
            s.expira = s.expira.max(expira);
        }
        self.persistir_salas();
        Ok(ConviteGerado {
            convite: self.chave.gerar(sala, pedido.papel, expira),
            expira,
        })
    }

    /// Encerra a sala: derruba os participantes e invalida os convites.
    pub fn apagar_sala(&self, dono: &Identidade, sala: &str) -> Result<(), Recusa> {
        let removida = {
            let mut salas = self.salas();
            let s = salas.get(sala).ok_or(Recusa::SalaNaoExiste)?;
            if s.dono != dono.sujeito {
                return Err(Recusa::NaoEhDono);
            }
            salas.remove(sala)
        };
        if let Some(s) = removida {
            for (id, m) in s.membros {
                m.fechar.notify_one();
                if let Some(r) = &self.repasse {
                    r.enviar(ComandoRepasse::Remover { peer: id });
                }
            }
        }
        self.persistir_salas();
        tracing::info!(%sala, "sala encerrada pelo dono");
        Ok(())
    }

    fn entrar(
        &self,
        p: PedidoEntrada,
        identidade: Option<&Identidade>,
        saida: mpsc::Sender<DoServidor>,
        fechar: Arc<Notify>,
    ) -> Result<PeerId, Recusa> {
        if p.sala.is_empty()
            || p.sala.len() > SALA_MAX
            || !p
                .sala
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(Recusa::SalaInvalida);
        }
        if let Err(e) = self
            .chave
            .verificar(&p.convite, &p.sala, p.papel, agora_unix())
        {
            // O motivo exato só vai para o log.
            tracing::info!(%e, "convite recusado");
            return Err(Recusa::Convite);
        }
        if p.papel == Papel::Emissor && identidade.is_none() {
            return Err(Recusa::Login);
        }

        let nome: String = p
            .nome
            .chars()
            .filter(|c| !c.is_control())
            .take(NOME_MAX)
            .collect::<String>()
            .trim()
            .to_string();
        let nome = if nome.is_empty() {
            "sem nome".into()
        } else {
            nome
        };

        let mut salas = self.salas();
        let s = salas.get_mut(&p.sala).ok_or(Recusa::SalaNaoExiste)?;
        if s.membros.len() >= self.cfg.limites.max_participantes_por_sala {
            return Err(Recusa::SalaCheia);
        }
        if p.papel == Papel::Emissor {
            if s.emissores().len() >= self.cfg.limites.max_emissores_por_sala.max(1) {
                return Err(Recusa::EmissoresDemais);
            }
            // Convite de emissor + login + ser o dono (ou, com `emissores_convidados`,
            // qualquer login que o Access deixou passar).
            let dono_ok = identidade.map(|i| &i.sujeito) == Some(&s.dono);
            if !self.verificador.eh_dev() && !dono_ok && !self.cfg.emissores_convidados {
                return Err(Recusa::NaoEhDono);
            }
        }

        let id = self.proximo_peer.fetch_add(1, Ordering::Relaxed);
        let novo_info = InfoEspectador {
            id,
            rota: None,
            upload_kbps: p.upload_kbps,
            ajuda_transmitir: p.ajuda_transmitir,
            nativo: p.nativo,
        };
        let emissores = s.emissores();
        // Espectador: rota de entrada (a antiga, uma só) e uma por emissor no ar.
        let (plano, rotas) = if p.papel == Papel::Espectador {
            let plano = self
                .planejador
                .planejar(&s.info_espectadores(None, id), &novo_info);
            let rotas: Vec<(PeerId, Plano)> = emissores
                .iter()
                .map(|e| {
                    let outros = s.info_espectadores(Some(*e), id);
                    (*e, self.planejador.planejar_para(*e, &outros, &novo_info))
                })
                .collect();
            (Some(plano), rotas)
        } else {
            (None, Vec::new())
        };

        let membro = Membro {
            nome: nome.clone(),
            papel: p.papel,
            saida,
            fechar,
            rota: plano.map(|x| x.rota),
            rotas: rotas.iter().map(|(e, pl)| (*e, pl.rota)).collect(),
            ofertas: HashMap::new(),
            filhos_avisados: None,
            avisou_repasse: false,
            upload_kbps: p.upload_kbps,
            ajuda_transmitir: p.ajuda_transmitir,
            nativo: p.nativo,
            camera: p.camera,
        };

        // Para quem entrou: boas-vindas, quem já está e o que está no ar.
        membro.enviar(DoServidor::Bemvindo {
            voce: id,
            stun: self.cfg.stun.clone(),
        });
        let mut ids: Vec<PeerId> = s.membros.keys().copied().collect();
        ids.sort_unstable();
        for outro in &ids {
            let m = &s.membros[outro];
            membro.enviar(DoServidor::Entrou {
                quem: *outro,
                nome: m.nome.clone(),
                papel: m.papel,
            });
            m.enviar(DoServidor::Entrou {
                quem: id,
                nome: nome.clone(),
                papel: p.papel,
            });
            if p.papel == Papel::Emissor {
                m.enviar(DoServidor::NoAr {
                    emissor: id,
                    nome: nome.clone(),
                    camera: p.camera,
                });
            }
        }
        for e in &emissores {
            membro.enviar(DoServidor::NoAr {
                emissor: *e,
                nome: s.membros[e].nome.clone(),
                camera: s.membros[e].camera,
            });
        }
        if let Some(pl) = plano {
            membro.enviar(DoServidor::Rota {
                rota: pl.rota,
                reserva: pl.reserva,
            });
        }
        for (e, pl) in &rotas {
            membro.enviar(DoServidor::RotaDe {
                emissor: *e,
                rota: pl.rota,
                reserva: pl.reserva,
            });
        }
        s.membros.insert(id, membro);

        // Emissor novo: rota de cada espectador que já está até ele (por ordem de
        // entrada, como se cada um tivesse acabado de chegar).
        if p.papel == Papel::Emissor {
            let espectadores: Vec<PeerId> = ids
                .iter()
                .copied()
                .filter(|i| s.membros[i].papel == Papel::Espectador)
                .collect();
            for v in espectadores {
                let outros: Vec<InfoEspectador> = s
                    .info_espectadores(Some(id), v)
                    .into_iter()
                    .filter(|i| i.rota.is_some())
                    .collect();
                let m = &s.membros[&v];
                let info = InfoEspectador {
                    id: v,
                    rota: None,
                    upload_kbps: m.upload_kbps,
                    ajuda_transmitir: m.ajuda_transmitir,
                    nativo: m.nativo,
                };
                let pl = self.planejador.planejar_para(id, &outros, &info);
                if let Some(m) = s.membros.get_mut(&v) {
                    m.rotas.insert(id, pl.rota);
                    m.enviar(DoServidor::RotaDe {
                        emissor: id,
                        rota: pl.rota,
                        reserva: pl.reserva,
                    });
                }
            }
        }
        s.vazia_desde = None;
        s.avisar_emissores();
        tracing::info!(sala = %p.sala, peer = id, papel = ?p.papel, rota = ?plano.map(|x| x.rota), "entrou");
        Ok(id)
    }

    fn sair(&self, sala: &str, id: PeerId) {
        {
            let mut salas = self.salas();
            if let Some(s) = salas.get_mut(sala) {
                if let Some(m) = s.membros.remove(&id) {
                    for outro in s.membros.values_mut() {
                        if m.papel == Papel::Emissor {
                            outro.rotas.remove(&id);
                            outro.enviar(DoServidor::ForaDoAr { emissor: id });
                        }
                        outro.enviar(DoServidor::Saiu { quem: id });
                    }
                    if m.papel == Papel::Espectador && !m.rotas.is_empty() {
                        // Quem estava pendurado neste espectador (árvore) ganha rota nova.
                        let orfaos: Vec<(PeerId, PeerId)> = s
                            .membros
                            .iter()
                            .filter(|(_, o)| o.papel == Papel::Espectador)
                            .flat_map(|(&oid, o)| {
                                o.rotas.iter().filter_map(move |(&em, r)| {
                                    (*r == Rota::Arvore { pai: id }).then_some((oid, em))
                                })
                            })
                            .collect();
                        for (orfao, emissor) in orfaos {
                            let outros = s.info_espectadores(Some(emissor), orfao);
                            let Some(mo) = s.membros.get(&orfao) else {
                                continue;
                            };
                            let info = InfoEspectador {
                                id: orfao,
                                rota: None,
                                upload_kbps: mo.upload_kbps,
                                ajuda_transmitir: mo.ajuda_transmitir,
                                nativo: mo.nativo,
                            };
                            let pl = self.planejador.planejar_para(emissor, &outros, &info);
                            if let Some(mo) = s.membros.get_mut(&orfao) {
                                mo.rotas.insert(emissor, pl.rota);
                                mo.enviar(DoServidor::RotaDe {
                                    emissor,
                                    rota: pl.rota,
                                    reserva: pl.reserva,
                                });
                            }
                        }
                        s.avisar_emissores();
                    }
                    if s.membros.is_empty() {
                        s.vazia_desde = Some(Instant::now());
                    }
                }
            }
        }
        if let Some(r) = &self.repasse {
            r.enviar(ComandoRepasse::Remover { peer: id });
        }
        tracing::info!(%sala, peer = id, "saiu");
    }

    /// Conta a oferta direta de `eu` a `emissor`. Na terceira seguida, passa o espectador
    /// para o repasse (rota reserva), avisa os dois lados e devolve `true`.
    fn trocar_para_repasse(&self, sala: &str, eu: PeerId, emissor: PeerId) -> bool {
        if self.repasse.is_none() {
            return false;
        }
        let mut salas = self.salas();
        let Some(s) = salas.get_mut(sala) else {
            return false;
        };
        let Some(m) = s.membros.get_mut(&eu) else {
            return false;
        };
        // O repasse leva um emissor por espectador: com outro já lá, este segue direto.
        let rota_atual = m.rotas.get(&emissor).copied();
        let eh_direto_ou_arvore = matches!(rota_atual, Some(Rota::Direto | Rota::Arvore { .. }));
        if !eh_direto_ou_arvore || m.rotas.values().any(|r| *r == Rota::Repasse) {
            return false;
        }
        let agora = Instant::now();
        let c = m.ofertas.entry(emissor).or_insert((0, agora));
        if agora.duration_since(c.1) > JANELA_OFERTAS {
            *c = (0, agora);
        }
        c.0 += 1;
        if c.0 < OFERTAS_DIRETAS {
            return false;
        }
        m.ofertas.remove(&emissor);
        m.rotas.insert(emissor, Rota::Repasse);
        m.enviar(DoServidor::RotaDe {
            emissor,
            rota: Rota::Repasse,
            reserva: None,
        });
        tracing::info!(%sala, peer = eu, emissor, "o direto não conectou; passando ao repasse");
        s.avisar_emissores();
        true
    }

    /// Entrega `msg` a `para`, só se estiver na mesma sala.
    fn encaminhar(&self, sala: &str, de: PeerId, para: PeerId, msg: DoServidor) {
        if de == para {
            return;
        }
        let salas = self.salas();
        match salas.get(sala).and_then(|s| s.membros.get(&para)) {
            Some(m) => m.enviar(msg),
            None => tracing::debug!(de, para, "destino fora da sala; ignorado"),
        }
    }

    /// Pedido de quadro-chave de `de` a um emissor (`Some`) ou a todos (`None`).
    fn pedir_chave(&self, sala: &str, de: PeerId, emissor: Option<PeerId>) {
        let salas = self.salas();
        let Some(s) = salas.get(sala) else { return };
        for e in s.emissores() {
            if emissor.is_none_or(|x| x == e) {
                s.membros[&e].enviar(DoServidor::PedirChave { de });
            }
        }
    }

    /// Canal do repasse de `eu` (ver [`Sala::canal_repasse`]).
    fn canal_repasse(&self, sala: &str, eu: PeerId, papel: Papel) -> Option<String> {
        self.salas()
            .get(sala)
            .and_then(|s| s.canal_repasse(sala, eu, papel))
    }

    /// `emissor` é uma transmissão desta sala?
    fn eh_emissor(&self, sala: &str, emissor: PeerId) -> bool {
        self.salas()
            .get(sala)
            .is_some_and(|s| s.eh_emissor(emissor))
    }

    /// Espalha um ping ou ponto de traço efêmero na tela de `emissor` para todos na sala.
    #[allow(clippy::too_many_arguments)]
    fn ping_tela(
        &self,
        sala: &str,
        de: PeerId,
        emissor: PeerId,
        x: f32,
        y: f32,
        traco: bool,
        inicio: bool,
    ) {
        let salas = self.salas();
        let Some(s) = salas.get(sala) else { return };
        if !s.eh_emissor(emissor) {
            return;
        }
        let Some(nome) = s.membros.get(&de).map(|m| m.nome.clone()) else {
            return;
        };
        for m in s.membros.values() {
            m.enviar(DoServidor::PingTela {
                emissor,
                de,
                nome: nome.clone(),
                x,
                y,
                traco,
                inicio,
            });
        }
    }

    /// Espalha uma reação para todos na sala.
    fn reacao(&self, sala: &str, de: PeerId, alvo: Option<PeerId>, tipo: u8) {
        let salas = self.salas();
        let Some(s) = salas.get(sala) else { return };
        if let Some(a) = alvo {
            if !s.eh_emissor(a) {
                return;
            }
        }
        let Some(nome) = s.membros.get(&de).map(|m| m.nome.clone()) else {
            return;
        };
        for m in s.membros.values() {
            m.enviar(DoServidor::Reacao {
                de,
                nome: nome.clone(),
                alvo,
                tipo,
            });
        }
    }
}

async fn saude() -> &'static str {
    "ok"
}

async fn exigir_login(estado: &Estado, headers: &HeaderMap) -> Result<Identidade, Response> {
    match estado.identidade(headers).await {
        Ok(Some(i)) => Ok(i),
        Ok(None) | Err(_) => Err(Recusa::Login.into_response()),
    }
}

async fn api_criar_sala(
    State(estado): State<Arc<Estado>>,
    headers: HeaderMap,
    Json(_): Json<PedidoSala>,
) -> Response {
    let dono = match exigir_login(&estado, &headers).await {
        Ok(i) => i,
        Err(r) => return r,
    };
    match estado.criar_sala(&dono) {
        Ok(s) => (StatusCode::CREATED, Json(s)).into_response(),
        Err(e) => e.into_response(),
    }
}

async fn api_convite(
    State(estado): State<Arc<Estado>>,
    Path(sala): Path<String>,
    headers: HeaderMap,
    Json(pedido): Json<PedidoConvite>,
) -> Response {
    let dono = match exigir_login(&estado, &headers).await {
        Ok(i) => i,
        Err(r) => return r,
    };
    match estado.gerar_convite(&dono, &sala, &pedido) {
        Ok(c) => (StatusCode::CREATED, Json(c)).into_response(),
        Err(e) => e.into_response(),
    }
}

async fn api_apagar_sala(
    State(estado): State<Arc<Estado>>,
    Path(sala): Path<String>,
    headers: HeaderMap,
) -> Response {
    let dono = match exigir_login(&estado, &headers).await {
        Ok(i) => i,
        Err(r) => return r,
    };
    match estado.apagar_sala(&dono, &sala) {
        Ok(()) => StatusCode::NO_CONTENT.into_response(),
        Err(e) => e.into_response(),
    }
}

/// Devolve a vaga de conexão ao cair.
struct VagaConexao(Arc<Estado>);

impl Drop for VagaConexao {
    fn drop(&mut self) {
        self.0.conexoes.fetch_sub(1, Ordering::Relaxed);
    }
}

async fn ws(
    State(estado): State<Arc<Estado>>,
    headers: HeaderMap,
    up: WebSocketUpgrade,
) -> Response {
    if let Some(origem) = headers.get(header::ORIGIN) {
        let ok = estado.cfg.origens.is_empty()
            || origem
                .to_str()
                .is_ok_and(|o| estado.cfg.origens.iter().any(|x| x == o));
        if !ok {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    let identidade = match estado.identidade(&headers).await {
        Ok(i) => i,
        Err(s) => return s.into_response(),
    };
    let max = estado.cfg.limites.max_conexoes;
    if estado.conexoes.fetch_add(1, Ordering::Relaxed) >= max {
        estado.conexoes.fetch_sub(1, Ordering::Relaxed);
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    let vaga = VagaConexao(estado.clone());
    let tam = estado.cfg.limites.max_mensagem;
    up.max_message_size(tam)
        .max_frame_size(tam)
        .on_upgrade(move |socket| async move {
            let _vaga = vaga;
            conexao(estado, socket, identidade).await;
        })
}

/// Fim de uma conexão: código e motivo do Close.
type Fim = (u16, &'static str);

/// Código (só para o log) de uma conexão que caiu sem o Close: o app fechou sem
/// `sair`, o processo morreu, a rede caiu. É o 1006 da RFC 6455 (§7.1.5), que "MUST NOT
/// be set as a status code in a Close control frame": não vai Close nenhum (o outro
/// lado já não está lá para ler).
pub(crate) const SUMIU: u16 = 1006;

/// Código e motivo para um erro de leitura do WebSocket.
///
/// Antes, todo erro virava 1009 ("mensagem grande demais"), inclusive o mais comum: o
/// cliente fechar o TCP sem o Close (`ResetWithoutClosingHandshake`), que é só alguém
/// indo embora sem se despedir.
pub(crate) fn fim_por_erro(e: axum::Error) -> Fim {
    use tokio_tungstenite::tungstenite::error::{Error as E, ProtocolError};
    let e = e.into_inner();
    let Some(e) = e.downcast_ref::<E>() else {
        tracing::debug!(erro = %e, "erro de leitura do websocket");
        return (1011, "erro no websocket");
    };
    tracing::debug!(erro = %e, "erro de leitura do websocket");
    match e {
        // Mensagem ou quadro acima de `max_mensagem`.
        E::Capacity(_) => (1009, "mensagem grande demais"),
        E::Protocol(ProtocolError::ResetWithoutClosingHandshake)
        | E::Io(_)
        | E::ConnectionClosed
        | E::AlreadyClosed => (SUMIU, "o cliente sumiu sem fechar"),
        E::Utf8(_) => (1007, "texto inválido"),
        E::Protocol(_) => (1002, "erro de protocolo"),
        _ => (1011, "erro no websocket"),
    }
}

struct Sessao {
    estado: Arc<Estado>,
    identidade: Option<Identidade>,
    saida: mpsc::Sender<DoServidor>,
    fechar: Arc<Notify>,
    /// `(sala, id, papel)` depois de entrar.
    dentro: Option<(String, PeerId, Papel)>,
    balde: Balde,
    /// Último `pedir_chave` por destino (`None` = todos os emissores).
    ultimo_pedir_chave: HashMap<Option<PeerId>, Instant>,
    ultimo_ping_tela: Option<Instant>,
    ultima_reacao: Option<Instant>,
}

async fn conexao(estado: Arc<Estado>, socket: WebSocket, identidade: Option<Identidade>) {
    let lim = estado.cfg.limites.clone();
    let (mut tx_ws, mut rx_ws) = socket.split();
    let (saida, mut fila) = mpsc::channel::<DoServidor>(lim.fila_saida);
    let (fim_tx, mut fim_rx) = oneshot::channel::<Fim>();

    let mut escritor = tokio::spawn(async move {
        let mut ping = tokio::time::interval(lim.ping);
        ping.tick().await;
        // A fila fecha quando todos os remetentes somem; mesmo assim esperamos o
        // fim da leitura para mandar o Close com o código certo.
        let mut fila_aberta = true;
        loop {
            tokio::select! {
                m = fila.recv(), if fila_aberta => {
                    let Some(m) = m else {
                        fila_aberta = false;
                        continue;
                    };
                    let Ok(t) = serde_json::to_string(&m) else { continue };
                    tracing::trace!(tipo = m.tipo(), bytes = t.len(), "ws →");
                    if tx_ws.send(Message::Text(t.into())).await.is_err() {
                        break;
                    }
                }
                _ = ping.tick() => {
                    if tx_ws.send(Message::Ping(Default::default())).await.is_err() {
                        break;
                    }
                }
                r = &mut fim_rx => {
                    // Manda o que ficou na fila (ex.: `recusado`) antes do Close.
                    while let Ok(m) = fila.try_recv() {
                        if let Ok(t) = serde_json::to_string(&m) {
                            let _ = tx_ws.send(Message::Text(t.into())).await;
                        }
                    }
                    let (code, motivo) = r.unwrap_or((1000, ""));
                    if code == SUMIU {
                        // Sem Close: a conexão já caiu (e 1006 não pode ir num Close).
                        break;
                    }
                    let _ = tx_ws
                        .send(Message::Close(Some(CloseFrame { code, reason: motivo.into() })))
                        .await;
                    break;
                }
            }
        }
    });

    let mut sessao = Sessao {
        balde: Balde::novo(
            estado.cfg.limites.rajada,
            estado.cfg.limites.mensagens_por_s,
            Instant::now(),
        ),
        estado,
        identidade,
        saida,
        fechar: Arc::new(Notify::new()),
        dentro: None,
        ultimo_pedir_chave: HashMap::new(),
        ultimo_ping_tela: None,
        ultima_reacao: None,
    };
    let fim = sessao.ler(&mut rx_ws).await;
    match fim.0 {
        1000 => {}
        SUMIU => tracing::info!(motivo = fim.1, "conexão caiu sem fechamento"),
        _ => tracing::info!(codigo = fim.0, motivo = fim.1, "conexão encerrada"),
    }
    if let Some((sala, id, _)) = sessao.dentro.take() {
        sessao.estado.sair(&sala, id);
    }
    drop(sessao);
    let _ = fim_tx.send(fim);
    // Fechamento educado: depois do nosso Close, lê (e descarta) até o Close do
    // cliente ou 1 s. Fechar o TCP com dados ainda chegando gera RST, e o cliente
    // pode perder o nosso Close (e o motivo). Conexão que já caiu: nada a esperar.
    let prazo = if fim.0 == SUMIU {
        Duration::ZERO
    } else {
        Duration::from_secs(1)
    };
    let _ = tokio::time::timeout(prazo, async {
        while let Some(Ok(m)) = rx_ws.next().await {
            if matches!(m, Message::Close(_)) {
                break;
            }
        }
    })
    .await;
    if tokio::time::timeout(Duration::from_secs(2), &mut escritor)
        .await
        .is_err()
    {
        escritor.abort();
    }
}

impl Sessao {
    /// `pedir_chave` com limite de taxa por destino (no máximo um a cada 500 ms).
    fn pedir_chave(&mut self, sala: &str, eu: PeerId, papel: Papel, emissor: Option<PeerId>) {
        if papel != Papel::Espectador {
            return;
        }
        let agora = Instant::now();
        let pode = self
            .ultimo_pedir_chave
            .get(&emissor)
            .is_none_or(|t| agora.saturating_duration_since(*t) >= PEDIR_CHAVE_MIN);
        if pode {
            self.ultimo_pedir_chave.insert(emissor, agora);
            self.estado.pedir_chave(sala, eu, emissor);
        }
    }

    fn enviar(&self, m: DoServidor) {
        if let Err(mpsc::error::TrySendError::Full(_)) = self.saida.try_send(m) {
            self.fechar.notify_one();
        }
    }

    async fn ler(&mut self, rx: &mut futures_util::stream::SplitStream<WebSocket>) -> Fim {
        loop {
            let lim = &self.estado.cfg.limites;
            let prazo = if self.dentro.is_none() {
                lim.prazo_entrar
            } else {
                lim.ocioso
            };
            let fechar = self.fechar.clone();
            let lido = tokio::select! {
                m = tokio::time::timeout(prazo, rx.next()) => m,
                _ = fechar.notified() => return (1008, "fila cheia ou sala encerrada"),
            };
            let msg = match lido {
                Err(_) => return (1001, "tempo esgotado"),
                Ok(None) => return (1000, ""),
                // Erro de protocolo, inclusive mensagem acima do limite de tamanho.
                Ok(Some(Err(e))) => return fim_por_erro(e),
                Ok(Some(Ok(m))) => m,
            };
            if !self.balde.gastar(Instant::now()) {
                return (1008, "mensagens demais");
            }
            match msg {
                Message::Text(t) => {
                    // JSON inválido derruba só esta conexão.
                    let m: DoCliente = match serde_json::from_str(t.as_str()) {
                        Ok(m) => m,
                        Err(_) => return (1007, "json inválido"),
                    };
                    tracing::trace!(tipo = m.tipo(), bytes = t.len(), "ws ←");
                    if let Some(fim) = self.tratar(m) {
                        return fim;
                    }
                }
                Message::Binary(_) => return (1003, "só texto"),
                // O axum responde os pings sozinho; pongs só renovam o prazo.
                Message::Ping(_) | Message::Pong(_) => {}
                Message::Close(_) => return (1000, ""),
            }
        }
    }

    fn tratar(&mut self, m: DoCliente) -> Option<Fim> {
        let Some((sala, eu, papel)) = self.dentro.clone() else {
            return match m {
                DoCliente::Entrar {
                    sala,
                    convite,
                    papel,
                    nome,
                    upload_kbps,
                    ajuda_transmitir,
                    nativo,
                    camera,
                } => {
                    let p = PedidoEntrada {
                        sala: sala.clone(),
                        convite,
                        papel,
                        nome,
                        upload_kbps,
                        ajuda_transmitir,
                        nativo,
                        camera,
                    };
                    match self.estado.entrar(
                        p,
                        self.identidade.as_ref(),
                        self.saida.clone(),
                        self.fechar.clone(),
                    ) {
                        Ok(id) => {
                            self.dentro = Some((sala, id, papel));
                            None
                        }
                        Err(r) => {
                            self.enviar(DoServidor::Recusado {
                                motivo: r.to_string(),
                            });
                            Some((1008, "recusado"))
                        }
                    }
                }
                DoCliente::Ping => {
                    self.enviar(DoServidor::Pong);
                    None
                }
                _ => Some((1008, "entre na sala primeiro")),
            };
        };

        match m {
            DoCliente::Entrar { .. } => {
                tracing::debug!(peer = eu, "entrar repetido ignorado");
            }
            DoCliente::Ping => self.enviar(DoServidor::Pong),
            DoCliente::Sair => return Some((1000, "tchau")),
            DoCliente::Sdp { para: Some(p), sdp } => {
                if self.estado.trocar_para_repasse(&sala, eu, p) {
                    return None; // a oferta nova vem pelo repasse
                }
                self.estado
                    .encaminhar(&sala, eu, p, DoServidor::Sdp { de: Some(eu), sdp });
            }
            DoCliente::Candidato {
                para: Some(p),
                candidato,
            } => {
                self.estado.encaminhar(
                    &sala,
                    eu,
                    p,
                    DoServidor::Candidato {
                        de: Some(eu),
                        candidato,
                    },
                );
            }
            DoCliente::Sdp { para: None, sdp } => {
                let canal = self.estado.canal_repasse(&sala, eu, papel);
                let enviado = match (&self.estado.repasse, canal) {
                    (Some(r), Some(canal)) => r.enviar(ComandoRepasse::Oferta {
                        sala: canal,
                        peer: eu,
                        papel,
                        sdp,
                        saida: self.saida.clone(),
                    }),
                    _ => false,
                };
                if !enviado {
                    self.enviar(DoServidor::Recusado {
                        motivo: "repasse indisponível".into(),
                    });
                }
            }
            DoCliente::Candidato {
                para: None,
                candidato,
            } => {
                if let Some(r) = &self.estado.repasse {
                    r.enviar(ComandoRepasse::Candidato {
                        peer: eu,
                        candidato,
                    });
                }
            }
            DoCliente::PedirChave => self.pedir_chave(&sala, eu, papel, None),
            DoCliente::PedirChaveDe { emissor } => {
                if self.estado.eh_emissor(&sala, emissor) {
                    self.pedir_chave(&sala, eu, papel, Some(emissor));
                }
            }
            DoCliente::Estatistica {
                perda_pct,
                rtt_ms,
                recebido_kbps,
            } => {
                // Guardado só no log por enquanto; a árvore vai usar isso.
                if perda_pct.is_finite() {
                    tracing::debug!(peer = eu, perda_pct, rtt_ms, recebido_kbps, "estatística");
                }
            }
            DoCliente::PingTela {
                emissor,
                x,
                y,
                traco,
                inicio,
            } => {
                if x.is_finite()
                    && y.is_finite()
                    && (0.0..=1.0).contains(&x)
                    && (0.0..=1.0).contains(&y)
                {
                    let agora = Instant::now();
                    let intervalo = if traco {
                        TRACO_TELA_MIN
                    } else {
                        PING_TELA_MIN
                    };
                    if self
                        .ultimo_ping_tela
                        .is_none_or(|t| agora.saturating_duration_since(t) >= intervalo)
                    {
                        self.ultimo_ping_tela = Some(agora);
                        self.estado
                            .ping_tela(&sala, eu, emissor, x, y, traco, inicio);
                    }
                }
            }
            DoCliente::Reacao { alvo, tipo } => {
                if tipo <= REACAO_MAX {
                    let agora = Instant::now();
                    if self
                        .ultima_reacao
                        .is_none_or(|t| agora.saturating_duration_since(t) >= REACAO_MIN)
                    {
                        self.ultima_reacao = Some(agora);
                        self.estado.reacao(&sala, eu, alvo, tipo);
                    }
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod testes {
    use super::*;
    use tokio_tungstenite::tungstenite::error::{CapacityError, Error as E, ProtocolError};

    fn fim(e: E) -> Fim {
        fim_por_erro(axum::Error::new(e))
    }

    #[test]
    fn so_mensagem_grande_vira_1009() {
        assert_eq!(
            fim(E::Capacity(CapacityError::MessageTooLong {
                size: 70_000,
                max_size: 65_536
            }))
            .0,
            1009
        );
        // O cliente fechou o TCP sem Close (app fechado, processo morto): não é 1009.
        assert_eq!(
            fim(E::Protocol(ProtocolError::ResetWithoutClosingHandshake)).0,
            SUMIU
        );
        assert_eq!(
            fim(E::Io(std::io::Error::from(
                std::io::ErrorKind::ConnectionReset
            )))
            .0,
            SUMIU
        );
        assert_eq!(fim(E::Utf8("x".into())).0, 1007);
        assert_eq!(
            fim(E::Protocol(ProtocolError::UnmaskedFrameFromClient)).0,
            1002
        );
        // Erro que não é do tungstenite.
        assert_eq!(fim_por_erro(axum::Error::new(std::fmt::Error)).0, 1011);
    }

    #[test]
    fn salas_sobrevivem_ao_reinicio_com_arquivo_estado() {
        let dir = std::env::temp_dir().join(format!(
            "bifrost-estado-teste-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let caminho = dir.join("salas.json");
        let chave = ChaveConvite::aleatoria();
        let dono = Identidade {
            sujeito: "clevs".into(),
            email: None,
        };
        let cfg = ConfigSinal {
            arquivo_estado: Some(caminho.clone()),
            ..Default::default()
        };
        let sala_id = {
            let e1 = Estado::novo(
                cfg.clone(),
                chave.clone(),
                Arc::new(crate::access::SemVerificacao),
                Arc::new(crate::rotas::PlanejadorArvore::default()),
                None,
            );
            let criada = e1.criar_sala(&dono).unwrap();
            assert_eq!(e1.numero_de_salas(), 1);
            criada.sala
        };
        assert!(caminho.exists());
        let e2 = Estado::novo(
            cfg,
            chave,
            Arc::new(crate::access::SemVerificacao),
            Arc::new(crate::rotas::PlanejadorArvore::default()),
            None,
        );
        assert_eq!(e2.numero_de_salas(), 1);
        e2.gerar_convite(
            &dono,
            &sala_id,
            &PedidoConvite {
                papel: Papel::Espectador,
                validade_s: Some(3600),
            },
        )
        .expect("sala restaurada deveria aceitar novos convites");
        e2.apagar_sala(&dono, &sala_id).unwrap();
        assert_eq!(e2.numero_de_salas(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
