//! HTTP mínimo da prova: só 127.0.0.1, três rotas.
//!
//! - `GET /` → página embutida;
//! - `POST /offer` (corpo = SDP, `Content-Type: application/sdp`) → SDP answer;
//! - `GET /info` → JSON com o codificador, clientes e contadores.
//!
//! Proteções (é um servidor local, mas qualquer site aberto no navegador pode tentar
//! falar com ele): só escuta em 127.0.0.1; recusa `Host` que não seja 127.0.0.1/localhost
//! (contra DNS rebinding); exige `Content-Type: application/sdp` no POST, o que força
//! preflight CORS para outra origem (e não respondemos CORS, então ela é barrada).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// O que o servidor HTTP precisa saber fazer.
pub trait Rotas: Send + Sync + 'static {
    fn offer(&self, sdp: &str) -> Result<String, String>;
    fn info(&self) -> String;
}

/// Página embutida no binário.
pub const PAGINA: &str = include_str!("pagina.html");

const LIMITE_CORPO: usize = 256 * 1024;

/// Servidor rodando; para quando soltar.
pub struct ServidorHttp {
    pub endereco: SocketAddr,
    parar: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for ServidorHttp {
    fn drop(&mut self) {
        self.parar.store(true, Ordering::Relaxed);
        // Acorda o accept.
        let _ = TcpStream::connect_timeout(&self.endereco, Duration::from_millis(200));
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Sobe em 127.0.0.1:`porta` (0 = qualquer).
pub fn iniciar(porta: u16, rotas: Arc<dyn Rotas>) -> std::io::Result<ServidorHttp> {
    let ouvinte = TcpListener::bind(("127.0.0.1", porta))?;
    let endereco = ouvinte.local_addr()?;
    let parar = Arc::new(AtomicBool::new(false));
    let p = parar.clone();
    let thread = std::thread::Builder::new()
        .name("bifrost-prova-http".into())
        .spawn(move || {
            for conexao in ouvinte.incoming() {
                if p.load(Ordering::Relaxed) {
                    break;
                }
                let Ok(c) = conexao else { continue };
                let r = rotas.clone();
                let porta = endereco.port();
                let _ = std::thread::Builder::new()
                    .name("bifrost-prova-req".into())
                    .spawn(move || {
                        if let Err(e) = atender(c, &*r, porta) {
                            log::debug!("http: {e}");
                        }
                    });
            }
        })?;
    Ok(ServidorHttp {
        endereco,
        parar,
        thread: Some(thread),
    })
}

fn responder(c: &mut TcpStream, status: &str, tipo: &str, corpo: &[u8]) -> std::io::Result<()> {
    write!(
        c,
        "HTTP/1.1 {status}\r\nContent-Type: {tipo}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        corpo.len()
    )?;
    c.write_all(corpo)?;
    c.flush()
}

fn host_permitido(host: &str, porta: u16) -> bool {
    host == format!("127.0.0.1:{porta}") || host == format!("localhost:{porta}")
}

fn atender(mut c: TcpStream, rotas: &dyn Rotas, porta: u16) -> std::io::Result<()> {
    c.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut leitor = BufReader::new(c.try_clone()?);
    let mut linha = String::new();
    leitor.read_line(&mut linha)?;
    let mut partes = linha.split_whitespace();
    let metodo = partes.next().unwrap_or_default().to_string();
    let caminho = partes.next().unwrap_or_default().to_string();

    let mut tamanho = 0usize;
    let mut host = String::new();
    let mut tipo = String::new();
    loop {
        let mut h = String::new();
        if leitor.read_line(&mut h)? == 0 || h == "\r\n" || h == "\n" {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            let v = v.trim();
            match k.trim().to_ascii_lowercase().as_str() {
                "content-length" => tamanho = v.parse().unwrap_or(0),
                "host" => host = v.to_string(),
                "content-type" => tipo = v.to_ascii_lowercase(),
                _ => {}
            }
        }
    }
    if !host_permitido(&host, porta) {
        return responder(
            &mut c,
            "421 Misdirected Request",
            "text/plain",
            b"host nao permitido",
        );
    }

    match (metodo.as_str(), caminho.as_str()) {
        ("GET", "/") => responder(
            &mut c,
            "200 OK",
            "text/html; charset=utf-8",
            PAGINA.as_bytes(),
        ),
        ("GET", "/info") => responder(
            &mut c,
            "200 OK",
            "application/json",
            rotas.info().as_bytes(),
        ),
        ("POST", "/offer") => {
            if !tipo.starts_with("application/sdp") {
                return responder(
                    &mut c,
                    "415 Unsupported Media Type",
                    "text/plain",
                    b"use application/sdp",
                );
            }
            if tamanho > LIMITE_CORPO {
                return responder(
                    &mut c,
                    "413 Payload Too Large",
                    "text/plain",
                    b"grande demais",
                );
            }
            let mut corpo = vec![0u8; tamanho];
            leitor.read_exact(&mut corpo)?;
            let sdp = String::from_utf8_lossy(&corpo);
            match rotas.offer(&sdp) {
                Ok(answer) => responder(&mut c, "200 OK", "application/sdp", answer.as_bytes()),
                Err(e) => responder(
                    &mut c,
                    "400 Bad Request",
                    "text/plain; charset=utf-8",
                    e.as_bytes(),
                ),
            }
        }
        _ => responder(&mut c, "404 Not Found", "text/plain", b"nada aqui"),
    }
}

/// Cliente HTTP mínimo (para os testes): POST do SDP, devolve o corpo da resposta.
pub fn postar_offer(endereco: SocketAddr, sdp: &str) -> std::io::Result<(u16, String)> {
    let mut c = TcpStream::connect(endereco)?;
    c.set_read_timeout(Some(Duration::from_secs(10)))?;
    write!(
        c,
        "POST /offer HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/sdp\r\nContent-Length: {}\r\n\r\n{sdp}",
        endereco.port(),
        sdp.len()
    )?;
    let mut tudo = String::new();
    c.read_to_string(&mut tudo)?;
    let status = tudo
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let corpo = tudo
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.to_string())
        .unwrap_or_default();
    Ok((status, corpo))
}
