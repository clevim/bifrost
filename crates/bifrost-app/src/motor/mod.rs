//! O motor: tudo que conversa com a rede, a GPU de vídeo e o PipeWire, fora da thread da
//! interface.
//!
//! A interface manda [`Comando`]s (canal sem bloqueio) e recebe [`Evento`]s por um
//! `Task::run` do iced. Cada operação que pode demorar (portal, pipeline do GStreamer,
//! decodificador, `pw-dump`) roda em `spawn_blocking` ou numa tarefa própria; a
//! interface nunca espera nada.
//!
//! Os quadros de vídeo não passam por aqui: vão direto para o [`Painel`] de cada tile.

use std::sync::Arc;

use crate::config::{Conteudo, Qualidade};
use crate::video::Painel;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
use linux as plataforma;

#[cfg(not(target_os = "linux"))]
mod outros;
#[cfg(not(target_os = "linux"))]
use outros as plataforma;

pub use plataforma::{criar_sala, gerar_convite_espectador, link_espectador, listar_programas};

/// Mesmo tipo do `bifrost_core::proto::PeerId`.
pub type PeerId = u32;

/// O que a plataforma sabe fazer (o que não sabe aparece desabilitado na interface, com
/// o motivo).
#[derive(Debug, Clone, Copy)]
pub struct Recursos {
    pub sala: Result<(), &'static str>,
    pub transmitir: Result<(), &'static str>,
    pub camera: Result<(), &'static str>,
    pub som_por_programa: Result<(), &'static str>,
}

pub const RECURSOS: Recursos = plataforma::RECURSOS;

/// Para onde conectar.
#[derive(Clone)]
pub struct Destino {
    pub servidor: String,
    pub cabecalhos: Vec<(String, String)>,
    pub sala: String,
    pub convite_espectador: String,
    /// Só quem pode transmitir nesta sala (criou a sala ou recebeu convite de emissor).
    pub convite_emissor: Option<String>,
    pub nome: String,
}

impl std::fmt::Debug for Destino {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Convites e cabeçalhos do Access são credenciais: fora do log.
        f.debug_struct("Destino")
            .field("servidor", &self.servidor)
            .field("sala", &self.sala)
            .field("pode_transmitir", &self.convite_emissor.is_some())
            .field("nome", &self.nome)
            .finish_non_exhaustive()
    }
}

/// Sala recém-criada pela API.
#[derive(Clone)]
pub struct SalaNova {
    pub sala: String,
    pub convite_emissor: String,
    pub convite_espectador: String,
    pub expira: u64,
}

impl std::fmt::Debug for SalaNova {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SalaNova")
            .field("sala", &self.sala)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Papel {
    Emissor,
    Espectador,
}

/// Um programa com som aberto.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramaSom {
    /// O que vai no filtro da captura (binário, ou o nome do programa).
    pub chave: String,
    /// Nome para mostrar.
    pub nome: String,
    /// O que está tocando (título da aba, música), quando o programa diz.
    pub midia: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fonte {
    Tela,
    Camera,
}

#[derive(Debug, Clone)]
pub struct PedidoTransmissao {
    pub fonte: Fonte,
    pub conteudo: Conteudo,
    pub qualidade: Qualidade,
    /// Vazio = todos os programas, menos o Discord (e sempre menos o próprio Bifrost).
    pub programas: Vec<String>,
    pub silenciado: bool,
}

#[derive(Debug)]
pub enum Comando {
    Transmitir(PedidoTransmissao),
    PararTransmissao,
    Programas(Vec<String>),
    Silenciar(bool),
    Conteudo(Conteudo),
    Qualidade(Qualidade),
    Assistir {
        emissor: PeerId,
        painel: Arc<Painel>,
    },
    PararDeAssistir(PeerId),
    Volume(PeerId, f32),
    Mudo(PeerId, bool),
    /// Sai e entra de novo com outro nome (o protocolo não tem "trocar nome").
    Renomear(String),
    Sair,
}

#[derive(Debug, Clone)]
pub enum Evento {
    Conectando {
        tentativa: u32,
    },
    NaSala {
        voce: PeerId,
    },
    Recusado(String),
    Caiu(String),
    Encerrado,
    Entrou {
        quem: PeerId,
        nome: String,
        papel: Papel,
    },
    Saiu {
        quem: PeerId,
    },
    NoAr {
        emissor: PeerId,
        nome: String,
    },
    ForaDoAr {
        emissor: PeerId,
    },
    Transmissao(EventoTransmissao),
    /// Nível do seu som (0..1), ~15 por segundo enquanto no ar.
    VuEu(f32),
    Tile {
        emissor: PeerId,
        ev: EventoTile,
    },
    Aviso(String),
}

#[derive(Debug, Clone)]
pub enum EventoTransmissao {
    /// Esperando o portal (a janela de escolher a tela).
    Escolhendo,
    Iniciando,
    NoAr {
        resolucao: Option<(u32, u32)>,
        codificador: String,
        som: String,
    },
    /// O PeerId da sua conexão de emissor (para não listar a própria transmissão).
    MeuEmissor(PeerId),
    Medidas(Medidas),
    Som(String),
    Erro(String),
    Parou,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Medidas {
    pub resolucao: Option<(u32, u32)>,
    pub kbps: u32,
    pub assistindo: usize,
    /// Quem está recebendo a sua transmissão agora (PeerId da conexão de espectador).
    pub quem: Vec<PeerId>,
    pub via: Option<String>,
    /// Problema a mostrar junto (ex.: "reconectando").
    pub problema: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EventoTile {
    Conectado,
    Desconectado,
    PrimeiroQuadro,
    Estatistica {
        fps: f32,
        kbps: u32,
        rtt_ms: Option<f32>,
        resolucao: (u32, u32),
    },
    Nivel(f32),
    Erro(String),
}

/// O motor rodando. Soltar o motor (e o canal de comandos) encerra tudo.
pub struct Motor {
    cmd: tokio::sync::mpsc::UnboundedSender<Comando>,
}

impl std::fmt::Debug for Motor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Motor")
    }
}

impl Motor {
    /// Começa a conectar. Chame dentro do runtime do tokio (o `update` do iced roda dentro
    /// dele com o recurso `tokio`).
    pub fn iniciar(destino: Destino) -> (Motor, flume::Receiver<Evento>) {
        let (cmd, rx_cmd) = tokio::sync::mpsc::unbounded_channel();
        let (tx, rx) = flume::unbounded();
        plataforma::rodar(destino, rx_cmd, tx);
        (Motor { cmd }, rx)
    }

    pub fn enviar(&self, c: Comando) {
        let _ = self.cmd.send(c);
    }
}

impl Drop for Motor {
    fn drop(&mut self) {
        let _ = self.cmd.send(Comando::Sair);
    }
}

/// O que vai de som na transmissão, em poucas palavras.
pub fn descrever_som(programas: &[String]) -> String {
    match programas {
        [] => "Todos, menos o Discord".into(),
        [um] => {
            let mut c = um.chars();
            let bonito: String = c
                .next()
                .map(|p| p.to_uppercase().chain(c).collect())
                .unwrap_or_default();
            format!("Só {bonito}")
        }
        v => format!("{} programas", v.len()),
    }
}

/// O link de quem assiste, montado como o `Api::link_espectador` (sem rede).
pub fn montar_link(servidor: &str, sala: &str, convite: &str) -> Result<String, String> {
    let base = servidor.trim().trim_end_matches('/');
    let (esquema, host) = base
        .split_once("://")
        .ok_or_else(|| "Endereço do servidor inválido.".to_string())?;
    let esquema = match esquema {
        "https" | "wss" => "https",
        "http" | "ws" => "http",
        _ => return Err("Endereço do servidor inválido.".into()),
    };
    if host.is_empty() || host.contains(['/', '?', '#', ' ']) {
        return Err("Endereço do servidor inválido.".into());
    }
    Ok(format!("{esquema}://{host}/sala/{sala}#c={convite}"))
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn link() {
        assert_eq!(
            montar_link("https://b.exemplo.com/", "abc", "x.y").unwrap(),
            "https://b.exemplo.com/sala/abc#c=x.y"
        );
        assert!(montar_link("b.exemplo.com", "a", "b").is_err());
    }

    #[test]
    fn debug_sem_credenciais() {
        let d = Destino {
            servidor: "https://x".into(),
            cabecalhos: vec![("CF-Access-Client-Secret".into(), "segredo".into())],
            sala: "s".into(),
            convite_espectador: "conviteA".into(),
            convite_emissor: Some("conviteB".into()),
            nome: "n".into(),
        };
        let t = format!("{d:?}");
        assert!(!t.contains("segredo") && !t.contains("conviteA") && !t.contains("conviteB"));
    }
}
