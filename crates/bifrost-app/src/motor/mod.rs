//! O motor: tudo que conversa com a rede, a GPU de vídeo e o som do sistema, fora da thread da
//! interface.
//!
//! A interface manda [`Comando`]s (canal sem bloqueio) e recebe [`Evento`]s por um
//! `Task::run` do iced. Cada operação que pode demorar (portal, pipeline do GStreamer,
//! decodificador, `pw-dump`) roda em `spawn_blocking` ou numa tarefa própria; a
//! interface nunca espera nada.
//!
//! Os quadros de vídeo não passam por aqui: vão direto para o [`Painel`] de cada tile.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::config::{Conteudo, Qualidade};
use crate::video::Painel;

mod nucleo;

#[cfg_attr(windows, path = "captura_windows.rs")]
#[cfg_attr(not(windows), path = "captura_linux.rs")]
mod captura;

pub use captura::{listar_telas, miniatura};
pub use nucleo::{
    criar_sala, fonte_de_teste, gerar_convite_espectador, link_espectador, listar_programas,
};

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

pub const RECURSOS: Recursos = nucleo::RECURSOS;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Fonte {
    Tela,
    Camera,
}

/// A tela escolhida na lista do app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlvoTela {
    /// `HMONITOR` (Windows) ou nome da saída (KWin).
    Monitor(captura::Id),
    /// `HWND` (Windows) ou UUID (KWin).
    Janela(captura::Id),
}

/// Um cartão da lista de telas.
#[derive(Debug, Clone)]
pub struct OpcaoTela {
    pub alvo: AlvoTela,
    pub rotulo: String,
    pub detalhe: String,
    /// Janela minimizada não entrega imagem: aparece desabilitada.
    pub minimizada: bool,
    /// Chega depois da lista.
    pub miniatura: Option<iced::widget::image::Handle>,
}

#[derive(Debug, Clone)]
pub struct PedidoTransmissao {
    pub fonte: Fonte,
    /// `None`: o portal pergunta (Linux fora do KDE) ou o monitor principal (Windows).
    pub alvo: Option<AlvoTela>,
    pub conteudo: Conteudo,
    pub qualidade: Qualidade,
    /// Vazio = todos os programas, menos o Discord (e sempre menos o próprio Bifrost).
    pub programas: Vec<String>,
    pub silenciado: bool,
    pub volume: f32,
}

#[derive(Debug)]
pub enum Comando {
    Transmitir(PedidoTransmissao),
    /// Troca a tela/janela compartilhada sem derrubar a transmissão atual.
    TrocarTela(Option<AlvoTela>),
    PararTransmissao(Fonte),
    Programas(Vec<String>),
    Silenciar(bool),
    VolumeTransmissao(f32),
    Conteudo(Conteudo),
    Qualidade(Qualidade),
    Assistir {
        emissor: PeerId,
        painel: Arc<Painel>,
    },
    PararDeAssistir(PeerId),
    Volume(PeerId, f32),
    Mudo(PeerId, bool),
    /// Aponta um ponto ou traço efêmero (`x`, `y` em `0.0..=1.0`) na tela de `emissor`.
    PingTela {
        emissor: PeerId,
        x: f32,
        y: f32,
        traco: bool,
        inicio: bool,
    },
    /// Envia uma reação (`0..=4`) na sala (opcionalmente para `alvo`).
    Reacao {
        alvo: Option<PeerId>,
        tipo: u8,
    },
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
        camera: bool,
    },
    ForaDoAr {
        emissor: PeerId,
    },
    Transmissao(Fonte, EventoTransmissao),
    /// Nível do seu som (0..1), ~15 por segundo enquanto no ar.
    VuEu(f32),
    Tile {
        emissor: PeerId,
        ev: EventoTile,
    },
    /// Alguém apontou um ponto ou desenhou traço efêmero na transmissão de `emissor`.
    PingTela {
        emissor: PeerId,
        de: PeerId,
        nome: String,
        x: f32,
        y: f32,
        traco: bool,
        inicio: bool,
    },
    /// Reação recebida na sala.
    Reacao {
        de: PeerId,
        nome: String,
        alvo: Option<PeerId>,
        tipo: u8,
    },
    Aviso(String),
}

#[derive(Debug, Clone)]
pub enum EventoTransmissao {
    /// Esperando o portal (a janela de escolher a tela, a liberação da câmera), com o
    /// que dizer à pessoa.
    Escolhendo(&'static str),
    Iniciando,
    NoAr {
        resolucao: Option<(u32, u32)>,
        codificador: String,
        som: String,
    },
    /// O PeerId da sua conexão de emissor (para não listar a própria transmissão).
    MeuEmissor(PeerId),
    Medidas(Medidas),
    /// A fonte da tela foi trocada a quente sem derrubar a transmissão.
    FonteTrocada {
        resolucao: Option<(u32, u32)>,
    },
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

/// O que a própria pessoa vê de si: a câmera (espelhada) e/ou a própria tela, num
/// tile junto com os de quem ela assiste (e ambos podem ficar no ar ao mesmo tempo).
///
/// Os quadros vêm de um ramo do `tee` da pipeline de envio (o mesmo quadro que vai para o
/// codificador, reduzido), sem rede e sem codificar de novo. Desligado, o ramo descarta
/// tudo na entrada (custo zero). A escolha de ver ou não fica por fonte enquanto a sala
/// estiver aberta: câmera ligada por padrão; tela desligada (ver a própria tela dentro da
/// tela que está sendo compartilhada vira um túnel de espelhos).
#[derive(Debug)]
pub struct Propria {
    tela: Mutex<Option<VistaPropria>>,
    camera: Mutex<Option<VistaPropria>>,
    /// O que o ramo da pipeline de cada fonte lê a cada quadro.
    ligado_tela: Arc<AtomicBool>,
    ligado_camera: Arc<AtomicBool>,
    ver_camera: AtomicBool,
    ver_tela: AtomicBool,
    /// Oculta pela interface (janela minimizada, modo grafo ou outra tela cheia):
    /// pausa o ramo local na pipeline sem perder a escolha da pessoa.
    pausar_tela: AtomicBool,
    pausar_camera: AtomicBool,
}

/// A vista própria enquanto há transmissão.
#[derive(Debug, Clone)]
pub struct VistaPropria {
    pub painel: Arc<Painel>,
    /// Quando o tile apareceu (animação de entrada).
    pub desde: Instant,
    /// Câmera: mostrar espelhada.
    pub camera: bool,
}

impl Default for Propria {
    fn default() -> Self {
        Self {
            tela: Mutex::new(None),
            camera: Mutex::new(None),
            ligado_tela: Arc::new(AtomicBool::new(false)),
            ligado_camera: Arc::new(AtomicBool::new(false)),
            ver_camera: AtomicBool::new(true),
            ver_tela: AtomicBool::new(false),
            pausar_tela: AtomicBool::new(false),
            pausar_camera: AtomicBool::new(false),
        }
    }
}

impl Propria {
    fn slot(
        &self,
        fonte: Fonte,
    ) -> (
        &Mutex<Option<VistaPropria>>,
        &Arc<AtomicBool>,
        &AtomicBool,
        &AtomicBool,
    ) {
        match fonte {
            Fonte::Tela => (
                &self.tela,
                &self.ligado_tela,
                &self.ver_tela,
                &self.pausar_tela,
            ),
            Fonte::Camera => (
                &self.camera,
                &self.ligado_camera,
                &self.ver_camera,
                &self.pausar_camera,
            ),
        }
    }

    fn atualizar_ligado(&self, fonte: Fonte) {
        let (_, ligado, escolha, pausar) = self.slot(fonte);
        let ativo = self.transmitindo(fonte)
            && escolha.load(Ordering::Relaxed)
            && !pausar.load(Ordering::Relaxed);
        ligado.store(ativo, Ordering::Relaxed);
    }

    /// Uma transmissão começou: painel novo e a chave que o ramo local da pipeline lê.
    pub fn abrir(&self, fonte: Fonte) -> (Arc<Painel>, Arc<AtomicBool>) {
        let (atual, ligado, escolha, pausar) = self.slot(fonte);
        let painel = Painel::novo();
        ligado.store(
            escolha.load(Ordering::Relaxed) && !pausar.load(Ordering::Relaxed),
            Ordering::Relaxed,
        );
        if let Ok(mut s) = atual.lock() {
            *s = Some(VistaPropria {
                painel: painel.clone(),
                desde: Instant::now(),
                camera: fonte == Fonte::Camera,
            });
        }
        (painel, ligado.clone())
    }

    /// Devolve o painel e a chave `ligado` já abertos para uma fonte (troca a quente).
    pub fn painel_e_ligado(&self, fonte: Fonte) -> Option<(Arc<Painel>, Arc<AtomicBool>)> {
        let (atual, ligado, _, _) = self.slot(fonte);
        let v = atual.lock().ok()?.clone()?;
        Some((v.painel, ligado.clone()))
    }

    /// A transmissão dessa fonte acabou.
    pub fn fechar(&self, fonte: Fonte) {
        let (atual, ligado, _, _) = self.slot(fonte);
        ligado.store(false, Ordering::Relaxed);
        if let Ok(mut s) = atual.lock() {
            *s = None;
        }
    }

    /// A vista de uma fonte, se ela está no ar e a pessoa quer ver.
    pub fn visivel(&self, fonte: Fonte) -> Option<VistaPropria> {
        let (atual, _, escolha, _) = self.slot(fonte);
        let v = atual.lock().ok()?.clone()?;
        escolha.load(Ordering::Relaxed).then_some(v)
    }

    /// Esta fonte está transmitindo (com ou sem vista ligada)?
    pub fn transmitindo(&self, fonte: Fonte) -> bool {
        let (atual, _, _, _) = self.slot(fonte);
        atual.lock().ok().is_some_and(|s| s.is_some())
    }

    /// Liga ou desliga a vista da fonte (e guarda para a próxima transmissão).
    pub fn mostrar(&self, fonte: Fonte, ver: bool) {
        let (atual, _, escolha, _) = self.slot(fonte);
        escolha.store(ver, Ordering::Relaxed);
        if self.transmitindo(fonte) {
            self.atualizar_ligado(fonte);
            log::info!(
                "vista própria ({}): {}",
                if fonte == Fonte::Camera {
                    "câmera"
                } else {
                    "tela"
                },
                if ver { "ligada" } else { "desligada" }
            );
            if ver {
                if let Ok(mut s) = atual.lock() {
                    if let Some(v) = s.as_mut() {
                        v.desde = Instant::now();
                    }
                }
            }
        }
    }

    /// Pausa ou retoma a entrega de quadros do ramo local (sem mudar a escolha da pessoa).
    pub fn definir_pausado(&self, fonte: Fonte, pausado: bool) {
        let (_, _, _, pausar) = self.slot(fonte);
        if pausar.swap(pausado, Ordering::Relaxed) != pausado {
            self.atualizar_ligado(fonte);
        }
    }
}

/// O motor rodando. Soltar o motor (e o canal de comandos) encerra tudo.
pub struct Motor {
    cmd: tokio::sync::mpsc::UnboundedSender<Comando>,
    propria: Arc<Propria>,
    vu_visivel: Arc<AtomicBool>,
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
        let propria = Arc::new(Propria::default());
        let vu_visivel = Arc::new(AtomicBool::new(true));
        nucleo::rodar(destino, rx_cmd, tx, propria.clone(), vu_visivel.clone());
        (
            Motor {
                cmd,
                propria,
                vu_visivel,
            },
            rx,
        )
    }

    pub fn enviar(&self, c: Comando) {
        let _ = self.cmd.send(c);
    }

    /// O tile próprio de uma fonte (sua tela ou sua câmera), se no ar e visível.
    pub fn vista_propria(&self, fonte: Fonte) -> Option<VistaPropria> {
        self.propria.visivel(fonte)
    }

    /// Esta fonte está no ar?
    pub fn transmitindo(&self, fonte: Fonte) -> bool {
        self.propria.transmitindo(fonte)
    }

    /// Ver ou esconder o tile próprio (vale na hora, sem passar pelo laço do motor).
    pub fn mostrar_propria(&self, fonte: Fonte, ver: bool) {
        self.propria.mostrar(fonte, ver);
    }

    /// Pausa ou retoma a prévia local na pipeline quando ela não está aparecendo na tela.
    pub fn pausar_propria(&self, fonte: Fonte, pausado: bool) {
        self.propria.definir_pausado(fonte, pausado);
    }

    /// Indica se o medidor VU do seu som está visível (fora da tela, evita acordar a UI).
    pub fn definir_vu_visivel(&self, visivel: bool) {
        self.vu_visivel.store(visivel, Ordering::Relaxed);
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

    #[test]
    fn propria_pausada_mantem_escolha_e_desliga_ramo() {
        let p = Propria::default();
        let (_painel, ligado) = p.abrir(Fonte::Camera);
        assert!(p.visivel(Fonte::Camera).is_some());
        assert!(ligado.load(Ordering::Relaxed));

        // Janela minimizada / modo grafo: a escolha fica, mas o ramo local para.
        p.definir_pausado(Fonte::Camera, true);
        assert!(p.visivel(Fonte::Camera).is_some());
        assert!(!ligado.load(Ordering::Relaxed));

        // Voltou à vista: retoma sozinho.
        p.definir_pausado(Fonte::Camera, false);
        assert!(ligado.load(Ordering::Relaxed));

        // Pessoa escondeu: despausar não religa.
        p.mostrar(Fonte::Camera, false);
        assert!(p.visivel(Fonte::Camera).is_none());
        assert!(!ligado.load(Ordering::Relaxed));
        p.definir_pausado(Fonte::Camera, true);
        p.definir_pausado(Fonte::Camera, false);
        assert!(!ligado.load(Ordering::Relaxed));
    }
}
