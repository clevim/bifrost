//! Discord Rich Presence + convite nativo (`ACTIVITY_JOIN`) via IPC local.
//!
//! Sem dependências externas: conversa diretamente com o socket IPC do Discord desktop
//! (`$XDG_RUNTIME_DIR/discord-ipc-{0..9}` no Linux ou `\\.\pipe\discord-ipc-{0..9}` no
//! Windows). Silencioso quando o Discord não está aberto.

use std::io::{self, Read, Write};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

/// Application ID do Bifröst no Discord Developer Portal.
const CLIENT_ID: &str = "1588242106105860098";

const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;
#[cfg(unix)]
const OP_CLOSE: u32 = 2;
#[cfg(unix)]
const OP_PING: u32 = 3;
#[cfg(unix)]
const OP_PONG: u32 = 4;

/// Estado exibido no perfil do Discord enquanto a pessoa está numa sala.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Presenca {
    pub sala_id: String,
    pub detalhes: String,
    pub estado: String,
    pub pessoas: u32,
    pub max_pessoas: u32,
    pub inicio_unix: u64,
    /// Segredo entregue pelo Discord quando um amigo clica em "Entrar" no card de convite.
    pub join_secret: Option<String>,
}

enum Cmd {
    Definir(Option<Presenca>),
    Sair,
}

/// Alça para enviar atualizações de presença à thread do Discord IPC.
pub struct ClienteDiscord {
    tx: Option<flume::Sender<Cmd>>,
}

impl ClienteDiscord {
    /// Inicia a thread de IPC em segundo plano e devolve um canal de links recebidos
    /// quando alguém aceita um convite do Discord (`ACTIVITY_JOIN`).
    pub fn iniciar() -> (Self, flume::Receiver<String>) {
        let (tx_links, rx_links) = flume::unbounded();
        if std::env::var_os("BIFROST_ISOLADO").is_some()
            || std::env::var_os("BIFROST_SEM_DISCORD").is_some()
        {
            return (Self { tx: None }, rx_links);
        }
        let (tx, rx) = flume::unbounded();
        let _ = std::thread::Builder::new()
            .name("bifrost-discord-rpc".into())
            .spawn(move || rodar(rx, tx_links));
        (Self { tx: Some(tx) }, rx_links)
    }

    pub fn atualizar(&self, presenca: Option<Presenca>) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Cmd::Definir(presenca));
        }
    }
}

impl Drop for ClienteDiscord {
    fn drop(&mut self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Cmd::Sair);
        }
    }
}

pub fn agora_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn escrever_quadro(w: &mut impl Write, op: u32, payload: &Value) -> io::Result<()> {
    let dados = serde_json::to_vec(payload)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let mut cab = [0u8; 8];
    cab[..4].copy_from_slice(&op.to_le_bytes());
    cab[4..8].copy_from_slice(&(dados.len() as u32).to_le_bytes());
    w.write_all(&cab)?;
    w.write_all(&dados)?;
    w.flush()
}

fn ler_quadro(r: &mut impl Read) -> io::Result<(u32, Value)> {
    let mut cab = [0u8; 8];
    r.read_exact(&mut cab)?;
    let op = u32::from_le_bytes(cab[..4].try_into().unwrap());
    let len = u32::from_le_bytes(cab[4..8].try_into().unwrap()) as usize;
    if len > 256 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "quadro IPC grande demais",
        ));
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    let v = serde_json::from_slice(&buf)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok((op, v))
}

fn montar_set_activity(p: Option<&Presenca>, nonce: u64) -> Value {
    let pid = std::process::id();
    let activity = match p {
        None => Value::Null,
        Some(p) => {
            let mut obj = json!({
                "details": p.detalhes,
                "state": p.estado,
                "timestamps": { "start": p.inicio_unix },
                "assets": {
                    "large_image": "bifrost",
                    "large_text": "Bifröst"
                },
                "party": {
                    "id": format!("bifrost-{}", p.sala_id),
                    "size": [p.pessoas.max(1), p.max_pessoas.max(p.pessoas.max(1))]
                },
                "instance": true
            });
            if let Some(ref segredo) = p.join_secret {
                if segredo.len() <= 128 {
                    obj["secrets"] = json!({ "join": segredo });
                }
            }
            obj
        }
    };
    json!({
        "cmd": "SET_ACTIVITY",
        "args": {
            "pid": pid,
            "activity": activity
        },
        "nonce": format!("bifrost-{nonce}")
    })
}

#[cfg(unix)]
fn conectar() -> Option<std::os::unix::net::UnixStream> {
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;

    let mut bases = Vec::new();
    for var in ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"] {
        if let Some(v) = std::env::var_os(var).filter(|v| !v.is_empty()) {
            let p = PathBuf::from(v);
            bases.push(p.clone());
            bases.push(p.join("app/com.discordapp.Discord"));
            bases.push(p.join("app/dev.vencord.Vesktop"));
            bases.push(p.join("snap.discord"));
        }
    }
    bases.push(PathBuf::from("/tmp"));

    for base in bases {
        for i in 0..10 {
            let caminho = base.join(format!("discord-ipc-{i}"));
            if let Ok(s) = UnixStream::connect(&caminho) {
                let _ = s.set_write_timeout(Some(Duration::from_secs(2)));
                let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                return Some(s);
            }
        }
    }
    None
}

#[cfg(windows)]
fn conectar() -> Option<std::fs::File> {
    use std::fs::OpenOptions;
    for i in 0..10 {
        let caminho = format!(r"\\.\pipe\discord-ipc-{i}");
        if let Ok(f) = OpenOptions::new().read(true).write(true).open(&caminho) {
            return Some(f);
        }
    }
    None
}

#[cfg(not(any(unix, windows)))]
fn conectar() -> Option<std::io::Empty> {
    None
}

fn rodar(rx: flume::Receiver<Cmd>, tx_links: flume::Sender<String>) {
    let mut atual: Option<Presenca> = None;
    let mut nonce: u64 = 1;

    loop {
        // Drena comandos pendentes antes de tentar conectar.
        loop {
            match rx.try_recv() {
                Ok(Cmd::Definir(p)) => atual = p,
                Ok(Cmd::Sair) => return,
                Err(flume::TryRecvError::Empty) => break,
                Err(flume::TryRecvError::Disconnected) => return,
            }
        }

        let Some(mut stream) = conectar() else {
            // Discord não está aberto: espera comando ou 8s antes de tentar de novo.
            match rx.recv_timeout(Duration::from_secs(8)) {
                Ok(Cmd::Definir(p)) => atual = p,
                Ok(Cmd::Sair) | Err(flume::RecvTimeoutError::Disconnected) => return,
                Err(flume::RecvTimeoutError::Timeout) => {}
            }
            continue;
        };

        // Handshake
        let hs = json!({ "v": 1, "client_id": CLIENT_ID });
        if escrever_quadro(&mut stream, OP_HANDSHAKE, &hs).is_err()
            || ler_quadro(&mut stream).is_err()
        {
            std::thread::sleep(Duration::from_secs(5));
            continue;
        }
        log::info!("discord-rpc: conectado ao Discord local");

        #[cfg(unix)]
        {
            // Inscreve-se em ACTIVITY_JOIN para aceitar convites pelo botão "+" do Discord.
            nonce += 1;
            let sub = json!({
                "cmd": "SUBSCRIBE",
                "evt": "ACTIVITY_JOIN",
                "nonce": format!("bifrost-sub-{nonce}")
            });
            let _ = escrever_quadro(&mut stream, OP_FRAME, &sub);
            let _ = ler_quadro(&mut stream);
            let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
        }

        // Envia a presença atual se já estivermos numa sala.
        if atual.is_some() {
            nonce += 1;
            let msg = montar_set_activity(atual.as_ref(), nonce);
            if escrever_quadro(&mut stream, OP_FRAME, &msg).is_err() {
                continue;
            }
            #[cfg(windows)]
            if ler_quadro(&mut stream).is_err() {
                continue;
            }
        }

        loop {
            #[cfg(unix)]
            let esperar_cmd = {
                // Lê quadros pendentes (ACTIVITY_JOIN, PING, respostas de SET_ACTIVITY).
                match ler_quadro(&mut stream) {
                    Ok((OP_PING, payload)) => {
                        if escrever_quadro(&mut stream, OP_PONG, &payload).is_err() {
                            break;
                        }
                    }
                    Ok((OP_CLOSE, _)) => break,
                    Ok((OP_FRAME, v)) => {
                        if v.get("evt").and_then(Value::as_str) == Some("ACTIVITY_JOIN") {
                            if let Some(s) = v.pointer("/data/secret").and_then(Value::as_str) {
                                let _ = tx_links.send(s.to_string());
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(e)
                        if e.kind() == io::ErrorKind::WouldBlock
                            || e.kind() == io::ErrorKind::TimedOut => {}
                    Err(_) => break,
                }
                rx.try_recv().map_err(|e| match e {
                    flume::TryRecvError::Empty => flume::RecvTimeoutError::Timeout,
                    flume::TryRecvError::Disconnected => flume::RecvTimeoutError::Disconnected,
                })
            };

            #[cfg(not(unix))]
            let esperar_cmd = {
                let _ = &tx_links;
                rx.recv_timeout(Duration::from_secs(5))
            };

            match esperar_cmd {
                Ok(Cmd::Definir(novo)) => {
                    if novo != atual {
                        atual = novo;
                        nonce += 1;
                        let msg = montar_set_activity(atual.as_ref(), nonce);
                        if escrever_quadro(&mut stream, OP_FRAME, &msg).is_err() {
                            break;
                        }
                        #[cfg(windows)]
                        if ler_quadro(&mut stream).is_err() {
                            break;
                        }
                    }
                }
                Ok(Cmd::Sair) | Err(flume::RecvTimeoutError::Disconnected) => {
                    nonce += 1;
                    let _ = escrever_quadro(&mut stream, OP_FRAME, &montar_set_activity(None, nonce));
                    return;
                }
                Err(flume::RecvTimeoutError::Timeout) => {}
            }
        }

        // Reconecta devagar se o Discord fechou ou reiniciou.
        std::thread::sleep(Duration::from_secs(5));
    }
}
