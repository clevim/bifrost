//! Instância única e entrega de links externos (`bifrost://...`):
//!
//! Se o Bifröst já estiver aberto quando a pessoa clicar num link de convite, a nova
//! execução entrega o link à instância aberta (por Unix socket no Linux ou TCP local
//! autenticado no Windows) e sai sem abrir uma segunda janela.

use std::io::{BufRead, BufReader, Write};

/// Limite de tamanho de um link recebido por IPC.
const MAX_LINK: usize = 4096;

/// Tenta falar com uma instância já aberta; se conseguir, envia `link` e devolve `None`
/// (o processo atual deve sair). Se for a primeira instância, abre o ouvinte e devolve o
/// canal de links recebidos (já contendo `link`, se houver).
pub fn iniciar(link_inicial: Option<String>) -> Option<flume::Receiver<String>> {
    let (tx, rx) = flume::unbounded();
    #[cfg(unix)]
    if !unix::iniciar_ou_entregar(link_inicial.as_deref(), tx.clone()) {
        return None;
    }
    #[cfg(windows)]
    if !windows::iniciar_ou_entregar(link_inicial.as_deref(), tx.clone()) {
        return None;
    }
    if let Some(l) = link_inicial {
        let _ = tx.send(l);
    }
    Some(rx)
}

/// Remove o arquivo de IPC antes de relançar o app (ex.: após auto-atualização), para
/// que a nova instância assuma imediatamente sem entregar o arranque à instância saindo.
pub fn liberar() {
    #[cfg(unix)]
    unix::liberar();
    #[cfg(windows)]
    windows::liberar();
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::time::Duration;

    fn caminho_socket() -> PathBuf {
        if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
            return PathBuf::from(dir).join("bifrost-ipc.sock");
        }
        std::env::temp_dir().join(format!("bifrost-ipc-{}.sock", std::process::id()))
    }

    pub fn liberar() {
        if std::env::var_os("BIFROST_ISOLADO").is_some() {
            return;
        }
        let _ = std::fs::remove_file(caminho_socket());
    }

    pub fn iniciar_ou_entregar(link: Option<&str>, tx: flume::Sender<String>) -> bool {
        // Quando rodando em modo isolado de teste, não compartilha socket com o app real.
        if std::env::var_os("BIFROST_ISOLADO").is_some() {
            return true;
        }
        let caminho = caminho_socket();
        if let Ok(mut s) = UnixStream::connect(&caminho) {
            let _ = s.set_write_timeout(Some(Duration::from_secs(2)));
            let msg = link.unwrap_or("").replace(['\r', '\n'], "");
            if writeln!(s, "{msg}").is_ok() {
                return false;
            }
        }
        let _ = std::fs::remove_file(&caminho);
        let Ok(ouvinte) = UnixListener::bind(&caminho) else {
            return true;
        };
        let _ = std::fs::set_permissions(&caminho, std::fs::Permissions::from_mode(0o600));
        let _ = std::thread::Builder::new()
            .name("bifrost-ipc".into())
            .spawn(move || {
                for con in ouvinte.incoming().flatten() {
                    let _ = con.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut leitor = BufReader::new(con);
                    let mut linha = String::new();
                    if leitor.read_line(&mut linha).is_ok() {
                        let l = linha.trim().chars().take(MAX_LINK).collect::<String>();
                        let _ = tx.send(l);
                    }
                }
            });
        true
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::net::{TcpListener, TcpStream};
    use std::path::PathBuf;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    fn caminho_info() -> Option<PathBuf> {
        let base = std::env::var_os("LOCALAPPDATA")?;
        let pasta = PathBuf::from(base).join("Bifrost");
        let _ = std::fs::create_dir_all(&pasta);
        Some(pasta.join("ipc.addr"))
    }

    fn gerar_token() -> String {
        let t = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let pid = u128::from(std::process::id());
        let x = t ^ (pid.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        format!("{x:032x}")
    }

    pub fn liberar() {
        if std::env::var_os("BIFROST_ISOLADO").is_some() {
            return;
        }
        if let Some(info) = caminho_info() {
            let _ = std::fs::remove_file(info);
        }
    }

    pub fn iniciar_ou_entregar(link: Option<&str>, tx: flume::Sender<String>) -> bool {
        if std::env::var_os("BIFROST_ISOLADO").is_some() {
            return true;
        }
        let Some(info) = caminho_info() else {
            return true;
        };
        if let Ok(texto) = std::fs::read_to_string(&info) {
            let mut partes = texto.split_whitespace();
            if let (Some(addr), Some(token)) = (partes.next(), partes.next()) {
                if let Ok(mut s) = TcpStream::connect(addr) {
                    let _ = s.set_write_timeout(Some(Duration::from_secs(2)));
                    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
                    let msg = link.unwrap_or("").replace(['\r', '\n'], "");
                    if writeln!(s, "{token} {msg}").is_ok() {
                        let mut resp = String::new();
                        let mut r = BufReader::new(s);
                        if r.read_line(&mut resp).is_ok() && resp.trim() == "OK" {
                            return false;
                        }
                    }
                }
            }
        }
        let Ok(ouvinte) = TcpListener::bind("127.0.0.1:0") else {
            return true;
        };
        let Ok(addr) = ouvinte.local_addr() else {
            return true;
        };
        let token = gerar_token();
        let _ = std::fs::write(&info, format!("{addr} {token}\n"));
        let _ = std::thread::Builder::new()
            .name("bifrost-ipc".into())
            .spawn(move || {
                for mut con in ouvinte.incoming().flatten() {
                    let _ = con.set_read_timeout(Some(Duration::from_secs(2)));
                    let mut linha = String::new();
                    let ok = {
                        let mut leitor = BufReader::new(&con);
                        leitor.read_line(&mut linha).is_ok()
                    };
                    if ok {
                        let t = linha.trim_end_matches(['\r', '\n']);
                        if let Some(resto) = t.strip_prefix(&token) {
                            let l = resto.trim().chars().take(MAX_LINK).collect::<String>();
                            let _ = writeln!(con, "OK");
                            let _ = tx.send(l);
                        }
                    }
                }
            });
        true
    }
}
