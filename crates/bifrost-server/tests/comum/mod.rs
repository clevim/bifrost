//! Ajudantes dos testes de integração: sobe o servidor em 127.0.0.1 (porta efêmera)
//! e fala com ele por WebSocket (tokio-tungstenite).
#![allow(dead_code)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bifrost_core::proto::{DoCliente, DoServidor, Papel, PeerId};
use bifrost_server::access::VerificadorAccess;
use bifrost_server::config::ConfigSinal;
use bifrost_server::convite::ChaveConvite;
use bifrost_server::repasse::Repasse;
use bifrost_server::rotas::PlanejadorSimples;
use bifrost_server::sinal::Estado;
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

pub struct Servidor {
    pub addr: SocketAddr,
    pub estado: Arc<Estado>,
    parar: Option<oneshot::Sender<()>>,
    tarefa: JoinHandle<()>,
}

impl Servidor {
    pub async fn subir(
        cfg: ConfigSinal,
        verificador: Arc<dyn VerificadorAccess>,
        repasse: Option<Repasse>,
    ) -> Servidor {
        let estado = Estado::novo(
            cfg,
            ChaveConvite::aleatoria(),
            verificador,
            Arc::new(PlanejadorSimples::default()),
            repasse,
        );
        let ouvinte = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = ouvinte.local_addr().unwrap();
        let app = estado.rotas();
        let (tx, rx) = oneshot::channel::<()>();
        let tarefa = tokio::spawn(async move {
            let _ = axum::serve(ouvinte, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });
        Servidor {
            addr,
            estado,
            parar: Some(tx),
            tarefa,
        }
    }

    pub async fn parar(mut self) {
        if let Some(p) = self.parar.take() {
            let _ = p.send(());
        }
        // Conexões WebSocket abertas seguram o desligamento gracioso; corta de vez.
        tokio::time::sleep(Duration::from_millis(50)).await;
        self.tarefa.abort();
    }
}

pub type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

#[derive(Debug)]
pub enum Recebido {
    Msg(DoServidor),
    /// Fechou (código do Close, se veio).
    Fechou(Option<u16>),
    /// Nada no prazo.
    Nada,
}

pub struct Cliente {
    pub ws: Ws,
    pub id: Option<PeerId>,
}

impl Cliente {
    pub async fn conectar(addr: SocketAddr, header: Option<(&str, &str)>) -> Cliente {
        let mut req = format!("ws://{addr}/ws").into_client_request().unwrap();
        if let Some((k, v)) = header {
            req.headers_mut().insert(
                axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                v.parse().unwrap(),
            );
        }
        let (ws, _) = tokio_tungstenite::connect_async(req).await.unwrap();
        Cliente { ws, id: None }
    }

    pub async fn mandar(&mut self, m: &DoCliente) {
        let t = serde_json::to_string(m).unwrap();
        self.ws.send(Message::Text(t.into())).await.unwrap();
    }

    pub async fn mandar_texto(&mut self, t: &str) {
        self.ws.send(Message::Text(t.into())).await.unwrap();
    }

    pub async fn receber(&mut self, prazo: Duration) -> Recebido {
        let fim = tokio::time::Instant::now() + prazo;
        loop {
            match tokio::time::timeout_at(fim, self.ws.next()).await {
                Err(_) => return Recebido::Nada,
                Ok(None) => return Recebido::Fechou(None),
                Ok(Some(Err(_))) => return Recebido::Fechou(None),
                Ok(Some(Ok(Message::Text(t)))) => {
                    return Recebido::Msg(serde_json::from_str(t.as_str()).unwrap())
                }
                Ok(Some(Ok(Message::Close(f)))) => {
                    return Recebido::Fechou(f.map(|f| u16::from(f.code)))
                }
                Ok(Some(Ok(_))) => continue,
            }
        }
    }

    /// Espera uma mensagem que satisfaça `f` (ignora as outras).
    pub async fn esperar(&mut self, f: impl Fn(&DoServidor) -> bool) -> DoServidor {
        loop {
            match self.receber(Duration::from_secs(5)).await {
                Recebido::Msg(m) if f(&m) => return m,
                Recebido::Msg(_) => continue,
                outro => panic!("esperava mensagem, veio {outro:?}"),
            }
        }
    }

    /// Espera o fechamento e devolve o código.
    pub async fn esperar_fechar(&mut self) -> Option<u16> {
        loop {
            match self.receber(Duration::from_secs(5)).await {
                Recebido::Msg(_) => continue,
                Recebido::Fechou(c) => return c,
                Recebido::Nada => panic!("a conexão não fechou"),
            }
        }
    }

    /// Junta tudo que chegar em `prazo`.
    pub async fn drenar(&mut self, prazo: Duration) -> Vec<DoServidor> {
        let mut v = Vec::new();
        let fim = tokio::time::Instant::now() + prazo;
        loop {
            let resta = fim.saturating_duration_since(tokio::time::Instant::now());
            match self.receber(resta).await {
                Recebido::Msg(m) => v.push(m),
                _ => return v,
            }
        }
    }
}

pub fn entrar_msg(sala: &str, convite: &str, papel: Papel, nome: &str) -> DoCliente {
    DoCliente::Entrar {
        sala: sala.into(),
        convite: convite.into(),
        papel,
        nome: nome.into(),
        upload_kbps: Some(20_000),
        ajuda_transmitir: true,
        nativo: true,
        camera: false,
    }
}

/// Conecta e entra; devolve o cliente com o id dado pelo servidor.
pub async fn entrar(
    addr: SocketAddr,
    header: Option<(&str, &str)>,
    sala: &str,
    convite: &str,
    papel: Papel,
    nome: &str,
) -> Cliente {
    let mut c = Cliente::conectar(addr, header).await;
    c.mandar(&entrar_msg(sala, convite, papel, nome)).await;
    match c.esperar(|_| true).await {
        DoServidor::Bemvindo { voce, .. } => c.id = Some(voce),
        outro => panic!("esperava bemvindo, veio {outro:?}"),
    }
    c
}
