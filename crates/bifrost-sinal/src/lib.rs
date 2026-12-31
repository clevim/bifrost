//! bifrost-sinal: o lado do app na sinalização do `bifrost-server`.
//!
//! - [`Conexao`]: endereço do servidor e cabeçalhos do Cloudflare Access.
//! - [`api::Api`]: HTTP das salas (`POST /api/salas`, convites, encerrar) e o link de
//!   quem assiste.
//! - [`cliente::ClienteSinal`]: WebSocket cru (`/ws` ou `/emissor/ws`) com as mensagens
//!   de [`bifrost_core::proto`].
//! - [`emissor::Emissor`]: liga o WebSocket ao [`Transmissor`](bifrost_media::Transmissor):
//!   entra como emissor, responde as ofertas dos espectadores, troca candidatos,
//!   repassa pedidos de quadro-chave e reconecta sozinho.
//! - [`espectador::Espectador`]: quem assiste pelo app: entra como espectador, lista as
//!   transmissões no ar (uma sala pode ter várias) e, para cada uma que o app abrir,
//!   liga um [`Receptor`](bifrost_media::receptor::Receptor) ao emissor pelo servidor.
//!
//! Tudo roda em tokio (o app chama dentro de um runtime).

pub mod api;
pub mod atualizacao;
pub mod cliente;
pub mod emissor;
pub mod espectador;

pub use api::{Api, ConviteGerado, SalaCriada};
pub use cliente::{ClienteSinal, Entrada};
pub use emissor::{ConfigEmissor, Emissor, EventoEmissor};
pub use espectador::{Assistindo, ConfigEspectador, Espectador, EventoEspectador};

use bifrost_core::proto::Papel;

/// Erros da sinalização e da API.
#[derive(Debug, thiserror::Error)]
pub enum ErroSinal {
    #[error("endereço inválido: {0}")]
    Endereco(String),
    #[error("cabeçalho inválido: {0}")]
    Cabecalho(String),
    #[error("WebSocket: {0}")]
    Ws(Box<tokio_tungstenite::tungstenite::Error>),
    #[error("HTTP: {0}")]
    Http(#[from] reqwest::Error),
    #[error("o servidor respondeu {status}: {corpo}")]
    Status { status: u16, corpo: String },
    #[error("entrada recusada: {0}")]
    Recusado(String),
    #[error("o servidor fechou a conexão")]
    Fechou,
    #[error("tempo esgotado")]
    Tempo,
    #[error("mensagem inesperada do servidor: {0}")]
    Inesperado(String),
    #[error("JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("ainda fora da sala")]
    ForaDaSala,
    #[error("a transmissão {0} não está no ar")]
    SemTransmissao(bifrost_core::proto::PeerId),
    #[error("mídia: {0}")]
    Midia(String),
}

impl From<tokio_tungstenite::tungstenite::Error> for ErroSinal {
    fn from(e: tokio_tungstenite::tungstenite::Error) -> Self {
        ErroSinal::Ws(Box::new(e))
    }
}

/// Onde fica o servidor e como passar pelo Cloudflare Access.
#[derive(Clone)]
pub struct Conexao {
    /// Base HTTP(S), ex.: `https://bifrost.exemplo.com` ou `http://127.0.0.1:8090`.
    pub base: String,
    /// Cabeçalhos mandados em toda requisição (HTTP e WebSocket), ex.:
    /// `CF-Access-Client-Id` / `CF-Access-Client-Secret` (service token) ou
    /// `cf-access-token` (token do `cloudflared access login`).
    pub cabecalhos: Vec<(String, String)>,
}

impl std::fmt::Debug for Conexao {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Os valores dos cabeçalhos são segredos: nunca vão para o log.
        f.debug_struct("Conexao")
            .field("base", &self.base)
            .field(
                "cabecalhos",
                &self.cabecalhos.iter().map(|(k, _)| k).collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl Conexao {
    /// Conexão sem cabeçalhos (modo dev do servidor).
    pub fn nova(base: impl Into<String>) -> Self {
        Self {
            base: base.into(),
            cabecalhos: Vec::new(),
        }
    }

    fn base_limpa(&self) -> Result<(&str, &str), ErroSinal> {
        let b = self.base.trim().trim_end_matches('/');
        let (esquema, resto) = b
            .split_once("://")
            .ok_or_else(|| ErroSinal::Endereco(self.base.clone()))?;
        if resto.is_empty() || resto.contains(['/', '?', '#', ' ']) {
            return Err(ErroSinal::Endereco(self.base.clone()));
        }
        Ok((esquema, resto))
    }

    /// URL HTTP de `caminho` (que começa com `/`).
    pub fn url_http(&self, caminho: &str) -> Result<String, ErroSinal> {
        let (esquema, host) = self.base_limpa()?;
        let esquema = match esquema {
            "https" | "wss" => "https",
            "http" | "ws" => "http",
            _ => return Err(ErroSinal::Endereco(self.base.clone())),
        };
        Ok(format!("{esquema}://{host}{caminho}"))
    }

    /// URL do WebSocket para o papel: o emissor usa `/emissor/ws` (protegido pelo
    /// Access), o espectador `/ws`.
    pub fn url_ws(&self, papel: Papel) -> Result<String, ErroSinal> {
        let (esquema, host) = self.base_limpa()?;
        let esquema = match esquema {
            "https" | "wss" => "wss",
            "http" | "ws" => "ws",
            _ => return Err(ErroSinal::Endereco(self.base.clone())),
        };
        let caminho = match papel {
            Papel::Emissor => "/emissor/ws",
            Papel::Espectador => "/ws",
        };
        Ok(format!("{esquema}://{host}{caminho}"))
    }
}

/// Prazo para a saída educada (`sair` + Close) antes de abortar a tarefa.
pub(crate) const PRAZO_SAIR: std::time::Duration = std::time::Duration::from_secs(3);

/// Espera a tarefa terminar sozinha até [`PRAZO_SAIR`]; depois aborta.
pub(crate) async fn esperar_ou_abortar(t: tokio::task::JoinHandle<()>) {
    let abortar = t.abort_handle();
    if tokio::time::timeout(PRAZO_SAIR, t).await.is_err() {
        abortar.abort();
    }
}

/// Soltar o `Emissor`/`Espectador` sem `sair().await`: o pedido de saída já foi
/// mandado; a tarefa fecha o WebSocket educadamente em segundo plano (até
/// [`PRAZO_SAIR`], depois aborta). Sem runtime (ele está caindo), aborta na hora.
///
/// Abortar direto fechava o TCP sem o Close do WebSocket, e o servidor via um cliente
/// que sumiu.
pub(crate) fn soltar_tarefa(t: tokio::task::JoinHandle<()>) {
    match tokio::runtime::Handle::try_current() {
        Ok(h) => drop(h.spawn(esperar_ou_abortar(t))),
        Err(_) => t.abort(),
    }
}

/// `sair` + Close com prazo: um servidor que não lê (TCP entupido) não segura a saída.
pub(crate) async fn sair_educado(ws: cliente::ClienteSinal) {
    let _ = tokio::time::timeout(PRAZO_SAIR, async move {
        let mut ws = ws;
        let _ = ws.enviar(&bifrost_core::proto::DoCliente::Sair).await;
        ws.fechar().await;
    })
    .await;
}

/// Instala o provedor de cripto do rustls (aws-lc-rs) uma vez por processo.
pub(crate) fn instalar_cripto() {
    static UMA_VEZ: std::sync::Once = std::sync::Once::new();
    UMA_VEZ.call_once(|| {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn urls() {
        let c = Conexao::nova("https://bifrost.exemplo.com/");
        assert_eq!(
            c.url_ws(Papel::Emissor).unwrap(),
            "wss://bifrost.exemplo.com/emissor/ws"
        );
        assert_eq!(
            c.url_http("/api/salas").unwrap(),
            "https://bifrost.exemplo.com/api/salas"
        );
        let c = Conexao::nova("http://127.0.0.1:8090");
        assert_eq!(
            c.url_ws(Papel::Espectador).unwrap(),
            "ws://127.0.0.1:8090/ws"
        );
        assert!(Conexao::nova("ftp://x").url_ws(Papel::Emissor).is_err());
        assert!(Conexao::nova("https://x/caminho").url_http("/a").is_err());
        assert!(Conexao::nova("x").url_http("/a").is_err());
    }

    #[test]
    fn debug_nao_mostra_segredo() {
        let mut c = Conexao::nova("https://x");
        c.cabecalhos
            .push(("CF-Access-Client-Secret".into(), "segredo123".into()));
        assert!(!format!("{c:?}").contains("segredo123"));
    }
}
