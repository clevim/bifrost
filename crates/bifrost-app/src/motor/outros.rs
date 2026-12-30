//! Motor fora do Linux (Windows): a captura, o som por programa e a codificação já existem
//! no `bifrost-win`, mas a sinalização (`bifrost-sinal`) e o WebRTC (`bifrost-media`)
//! dependem do GStreamer e ainda não compilam para o Windows. A interface mostra a sala
//! desabilitada com o motivo, em vez de falhar escondido.

use tokio::sync::mpsc;

use std::sync::Arc;

use super::{Comando, Destino, Evento, ProgramaSom, Propria, Recursos, SalaNova};

const MOTIVO: &str = "No Windows, entrar em salas ainda não funciona nesta versão: a conexão \
                      com o servidor e o envio P2P ainda dependem do GStreamer do Linux.";

pub const RECURSOS: Recursos = Recursos {
    sala: Err(MOTIVO),
    transmitir: Err(MOTIVO),
    camera: Err(MOTIVO),
    som_por_programa: Err(MOTIVO),
};

pub async fn criar_sala(_: String, _: Vec<(String, String)>) -> Result<SalaNova, String> {
    Err(MOTIVO.into())
}

pub async fn gerar_convite_espectador(
    _: String,
    _: Vec<(String, String)>,
    _: String,
) -> Result<String, String> {
    Err(MOTIVO.into())
}

pub fn link_espectador(servidor: &str, sala: &str, convite: &str) -> Result<String, String> {
    super::montar_link(servidor, sala, convite)
}

/// Programas com som (no Windows, pela sessão de áudio do WASAPI do `bifrost-win`).
pub async fn listar_programas() -> Result<Vec<ProgramaSom>, String> {
    #[cfg(windows)]
    {
        let r = tokio::task::spawn_blocking(bifrost_win::listar_programas_com_audio)
            .await
            .map_err(|e| e.to_string())?;
        let mut l: Vec<ProgramaSom> = r
            .map_err(|e| format!("O Windows não listou os programas ({e})."))?
            .into_iter()
            .map(|p| ProgramaSom {
                chave: p.nome.to_lowercase(),
                nome: p.nome,
                midia: None,
            })
            .collect();
        l.sort_by(|a, b| a.nome.cmp(&b.nome));
        l.dedup_by(|a, b| a.chave == b.chave);
        Ok(l)
    }
    #[cfg(not(windows))]
    {
        Err(MOTIVO.into())
    }
}

pub fn rodar(
    _: Destino,
    mut cmd: mpsc::UnboundedReceiver<Comando>,
    tx: flume::Sender<Evento>,
    _: Arc<Propria>,
) {
    let _ = tx.send(Evento::Recusado(MOTIVO.into()));
    tokio::spawn(async move { while cmd.recv().await.is_some() {} });
}
