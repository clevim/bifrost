//! WebSocket de sinalização com as mensagens de [`bifrost_core::proto`].

use std::time::Duration;

use bifrost_core::proto::{DoCliente, DoServidor, Papel, PeerId};
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use crate::{instalar_cripto, Conexao, ErroSinal};

/// Prazo para conectar (TCP + TLS + upgrade).
const PRAZO_CONECTAR: Duration = Duration::from_secs(10);
/// Prazo para o `bemvindo` depois do `entrar`.
const PRAZO_ENTRAR: Duration = Duration::from_secs(10);
/// O servidor recusa mensagens acima de 64 KiB; do lado de cá, o mesmo limite.
const MAX_MENSAGEM: usize = 64 * 1024;

/// Dados para entrar numa sala.
#[derive(Clone, Default)]
pub struct Entrada {
    pub sala: String,
    pub convite: String,
    pub nome: String,
    /// Upload medido em kbit/s (o servidor usa na árvore).
    pub upload_kbps: Option<u32>,
    /// Espectador: aceita repassar para outros.
    pub ajuda_transmitir: bool,
    /// Emissor: esta transmissão é uma câmera (`false` = tela).
    pub camera: bool,
}

impl std::fmt::Debug for Entrada {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // O convite é uma credencial: fora do log.
        f.debug_struct("Entrada")
            .field("sala", &self.sala)
            .field("nome", &self.nome)
            .field("upload_kbps", &self.upload_kbps)
            .field("ajuda_transmitir", &self.ajuda_transmitir)
            .finish_non_exhaustive()
    }
}

/// Conexão de sinalização aberta.
pub struct ClienteSinal {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
}

impl ClienteSinal {
    /// Abre o WebSocket do papel (`/emissor/ws` ou `/ws`) com os cabeçalhos da conexão.
    pub async fn conectar(con: &Conexao, papel: Papel) -> Result<Self, ErroSinal> {
        instalar_cripto();
        let url = con.url_ws(papel)?;
        let mut req = url.as_str().into_client_request()?;
        for (k, v) in &con.cabecalhos {
            let nome = HeaderName::from_bytes(k.as_bytes())
                .map_err(|_| ErroSinal::Cabecalho(k.clone()))?;
            let mut valor =
                HeaderValue::from_str(v).map_err(|_| ErroSinal::Cabecalho(k.clone()))?;
            valor.set_sensitive(true);
            req.headers_mut().insert(nome, valor);
        }
        let cfg = WebSocketConfig::default()
            .max_message_size(Some(MAX_MENSAGEM))
            .max_frame_size(Some(MAX_MENSAGEM));
        let (ws, _) = tokio::time::timeout(
            PRAZO_CONECTAR,
            tokio_tungstenite::connect_async_with_config(req, Some(cfg), false),
        )
        .await
        .map_err(|_| ErroSinal::Tempo)??;
        Ok(Self { ws })
    }

    /// Manda uma mensagem.
    pub async fn enviar(&mut self, m: &DoCliente) -> Result<(), ErroSinal> {
        let t = serde_json::to_string(m)?;
        log::trace!("ws → {} ({} bytes)", m.tipo(), t.len());
        self.ws.send(Message::Text(t.into())).await?;
        Ok(())
    }

    /// Próxima mensagem do servidor. `Ok(None)` = fechou. Pings/pongs são tratados
    /// por baixo (o tungstenite responde os pings sozinho). Pode ser cancelado num
    /// `select!` sem perder mensagem.
    pub async fn receber(&mut self) -> Result<Option<DoServidor>, ErroSinal> {
        loop {
            match self.ws.next().await {
                None => return Ok(None),
                Some(Err(e)) => return Err(e.into()),
                Some(Ok(Message::Text(t))) => {
                    let m: DoServidor = serde_json::from_str(t.as_str())?;
                    log::trace!("ws ← {} ({} bytes)", m.tipo(), t.len());
                    return Ok(Some(m));
                }
                Some(Ok(Message::Close(_))) => return Ok(None),
                Some(Ok(_)) => continue,
            }
        }
    }

    /// Manda `entrar` e espera o `bemvindo`. Devolve o próprio `PeerId` e os STUN
    /// que o servidor indicou. As mensagens seguintes (`entrou`, `rota`...) ficam
    /// para [`Self::receber`].
    pub async fn entrar(
        &mut self,
        papel: Papel,
        e: &Entrada,
    ) -> Result<(PeerId, Vec<String>), ErroSinal> {
        self.enviar(&DoCliente::Entrar {
            sala: e.sala.clone(),
            convite: e.convite.clone(),
            papel,
            nome: e.nome.clone(),
            upload_kbps: e.upload_kbps,
            ajuda_transmitir: e.ajuda_transmitir,
            nativo: true,
            camera: e.camera,
        })
        .await?;
        let r = tokio::time::timeout(PRAZO_ENTRAR, self.receber())
            .await
            .map_err(|_| ErroSinal::Tempo)??;
        match r {
            Some(DoServidor::Bemvindo { voce, stun }) => Ok((voce, stun)),
            Some(DoServidor::Recusado { motivo }) => Err(ErroSinal::Recusado(motivo)),
            Some(outra) => Err(ErroSinal::Inesperado(format!("{outra:?}"))),
            None => Err(ErroSinal::Fechou),
        }
    }

    /// Fecha educadamente (Close e espera curta pelo Close do servidor).
    pub async fn fechar(mut self) {
        let _ = self.ws.close(None).await;
        let _ = tokio::time::timeout(Duration::from_secs(1), async {
            while let Some(Ok(m)) = self.ws.next().await {
                if matches!(m, Message::Close(_)) {
                    break;
                }
            }
        })
        .await;
    }
}
