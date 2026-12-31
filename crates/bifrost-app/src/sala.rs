//! Estado da sala (o que a interface sabe dela) e as regras de quem é quem.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Instant;

use iced::window;

use crate::motor::{Destino, Fonte, Medidas, Motor, OpcaoTela, Papel, PeerId, ProgramaSom};
use crate::video::Painel;

#[derive(Debug, Clone, PartialEq)]
pub enum Conexao {
    Conectando(u32),
    NaSala,
    Caiu(String),
    Recusado(String),
}

#[derive(Debug, Clone)]
pub struct Pessoa {
    pub nome: String,
    pub papel: Papel,
    pub chegou: Instant,
}

#[derive(Debug, Clone)]
pub struct Transmissao {
    pub nome: String,
    pub desde: Instant,
    pub altura: Option<u32>,
    pub camera: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum EstadoTile {
    Conectando,
    Conectado,
    Recebendo,
    SemSinal,
    Erro(String),
}

#[derive(Debug)]
pub struct Tile {
    pub emissor: PeerId,
    pub painel: Arc<Painel>,
    pub criado: Instant,
    pub estado: EstadoTile,
    pub fps: f32,
    pub kbps: u32,
    pub rtt_ms: Option<f32>,
    pub resolucao: Option<(u32, u32)>,
    pub volume: f32,
    pub mudo: bool,
    pub nivel: f32,
    pub com_som: bool,
}

/// Qualquer tile exibível (remoto ou sua própria prévia), para destacar ou soltar em janela.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AlvoTile {
    Remoto(PeerId),
    Propria(Fonte),
}

/// Uma janela destacada (pop-out) de uma live ou câmera.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JanelaSolta {
    pub alvo: AlvoTile,
    /// Sempre no topo (PiP).
    pub fixa: bool,
    /// Em tela cheia nessa janela.
    pub cheia: bool,
    /// Janela minimizada (para pausar redesenho e prévia local).
    pub minimizada: bool,
    /// Opacidade do PiP (0.45..=1.0).
    pub opacidade: f32,
    /// Moldura limpa (sem barra do SO; arrastável pelo vídeo).
    pub moldura_limpa: bool,
}

/// Ping ou ponto de traço efêmero (laser pointer) sobre uma transmissão (`x`, `y` em `0..=1`).
#[derive(Debug, Clone)]
pub struct PingTela {
    pub emissor: PeerId,
    pub de: PeerId,
    pub nome: String,
    pub cor: iced::Color,
    pub x: f32,
    pub y: f32,
    pub traco: bool,
    pub inicio: bool,
    pub criado: Instant,
}

/// Reação em partículas recebida na sala (no grafo e sobre o vídeo).
#[derive(Debug, Clone)]
pub struct ReacaoViva {
    pub id: u64,
    pub de: PeerId,
    pub nome: String,
    pub cor: iced::Color,
    pub alvo: Option<PeerId>,
    pub tipo: u8,
    pub criado: Instant,
}

/// Nome curto e cor de cada reação (0..=4).
pub fn estilo_reacao(tipo: u8) -> (&'static str, iced::Color) {
    match tipo {
        0 => ("Fogo", crate::tema::CORES[0]),
        1 => ("Brilho", crate::tema::CORES[1]),
        2 => ("Boa", crate::tema::CORES[2]),
        3 => ("Raio", crate::tema::CORES[3]),
        _ => ("Amei", crate::tema::CORES[4]),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum EstadoEu {
    Fora,
    /// Esperando o portal ou a pipeline.
    Abrindo(&'static str),
    NoAr,
    Parando,
}

/// Estado de um canal seu (tela ou câmera): ambos podem rodar ao mesmo tempo.
#[derive(Debug)]
pub struct CanalEu {
    pub estado: EstadoEu,
    pub medidas: Medidas,
    pub erro: Option<String>,
    pub meu_emissor: Option<PeerId>,
    pub desde: Option<Instant>,
}

impl Default for CanalEu {
    fn default() -> Self {
        Self {
            estado: EstadoEu::Fora,
            medidas: Medidas::default(),
            erro: None,
            meu_emissor: None,
            desde: None,
        }
    }
}

impl CanalEu {
    pub fn no_ar(&self) -> bool {
        matches!(self.estado, EstadoEu::NoAr | EstadoEu::Parando)
    }

    pub fn ativo(&self) -> bool {
        !matches!(self.estado, EstadoEu::Fora)
    }
}

#[derive(Debug)]
pub struct Eu {
    pub tela: CanalEu,
    pub camera: CanalEu,
    /// Nível do som suavizado (sobe na hora, desce devagar).
    pub vu: f32,
    pub som: String,
}

impl Eu {
    pub fn canal(&self, fonte: Fonte) -> &CanalEu {
        match fonte {
            Fonte::Tela => &self.tela,
            Fonte::Camera => &self.camera,
        }
    }

    pub fn canal_mut(&mut self, fonte: Fonte) -> &mut CanalEu {
        match fonte {
            Fonte::Tela => &mut self.tela,
            Fonte::Camera => &mut self.camera,
        }
    }

    /// Pelo menos um canal (tela ou câmera) está no ar?
    pub fn no_ar(&self) -> bool {
        self.tela.no_ar() || self.camera.no_ar()
    }

    /// Este PeerId é uma das suas conexões de emissor (tela ou câmera)?
    pub fn eh_meu_emissor(&self, id: PeerId) -> bool {
        self.tela.meu_emissor == Some(id) || self.camera.meu_emissor == Some(id)
    }

    /// Último erro (se houver) de tela ou câmera.
    pub fn ultimo_erro(&self) -> Option<&str> {
        self.tela.erro.as_deref().or(self.camera.erro.as_deref())
    }
}

#[derive(Debug)]
pub struct Sala {
    pub destino: Destino,
    pub motor: Motor,
    pub tarefa: iced::task::Handle,
    pub con: Conexao,
    pub voce: Option<PeerId>,
    pub pessoas: BTreeMap<PeerId, Pessoa>,
    pub no_ar: BTreeMap<PeerId, Transmissao>,
    pub tiles: Vec<Tile>,
    pub destaque: Option<AlvoTile>,
    pub cheia: Option<AlvoTile>,
    /// Janelas soltas (detach) indexadas pelo `window::Id`.
    pub soltas: HashMap<window::Id, JanelaSolta>,
    pub eu: Eu,
    /// Quando o "no ar" mudou (faixa, varredura, íris da logo).
    pub ar_mudou: Option<Instant>,
    pub programas: Option<Result<Vec<ProgramaSom>, String>>,
    pub programas_abertos: bool,
    /// Monitores e janelas para compartilhar: com lista, o seletor está aberto.
    pub telas: Option<Vec<OpcaoTela>>,
    /// O seletor aberto agora vai trocar a tela da transmissão em curso (em vez de abrir nova).
    pub trocando_tela: bool,
    pub qualidades_abertas: bool,
    /// Painel flutuante de ajustes (som, qualidade, nome, trocar sala).
    pub ajustes_abertos: bool,
    /// Popover flutuante do dimmer de volume do som da tela na barra inferior.
    pub dimmer_som_aberto: bool,
    /// Força mostrar o grafo interativo no palco mesmo com tiles abertos.
    pub ver_grafo: bool,
    /// Tira lateral/inferior de câmeras quando há telas abertas.
    pub tira_cameras_aberta: bool,
    pub editando_nome: Option<String>,
    pub link_copiado: Option<Instant>,
    pub link_emissor_copiado: Option<Instant>,
    pub mensagem: (String, Instant),
    /// Pings de partículas ativos sobre vídeos.
    pub pings: Vec<PingTela>,
    /// Reações em partículas ativas (grafo e vídeo).
    pub reacoes: Vec<ReacaoViva>,
    pub proxima_fx: u64,
    /// Última troca de tela a quente (pulsa o satélite no grafo).
    pub ultima_troca_tela: Option<Instant>,
}

impl Sala {
    pub fn novo(
        destino: Destino,
        motor: Motor,
        tarefa: iced::task::Handle,
        agora: Instant,
    ) -> Self {
        Self {
            destino,
            motor,
            tarefa,
            con: Conexao::Conectando(1),
            voce: None,
            pessoas: BTreeMap::new(),
            no_ar: BTreeMap::new(),
            tiles: Vec::new(),
            destaque: None,
            cheia: None,
            soltas: HashMap::new(),
            eu: Eu {
                tela: CanalEu::default(),
                camera: CanalEu::default(),
                vu: 0.0,
                som: String::new(),
            },
            ar_mudou: None,
            programas: None,
            programas_abertos: false,
            telas: None,
            trocando_tela: false,
            qualidades_abertas: false,
            ajustes_abertos: false,
            dimmer_som_aberto: false,
            ver_grafo: false,
            tira_cameras_aberta: true,
            editando_nome: None,
            link_copiado: None,
            link_emissor_copiado: None,
            mensagem: (String::new(), agora),
            pings: Vec::new(),
            reacoes: Vec::new(),
            proxima_fx: 1,
            ultima_troca_tela: None,
        }
    }

    pub fn pode_transmitir(&self) -> bool {
        self.destino.convite_emissor.is_some()
    }

    /// As transmissões dos outros (as suas não entram em "Ao vivo").
    pub fn outras(&self) -> impl Iterator<Item = (&PeerId, &Transmissao)> {
        self.no_ar
            .iter()
            .filter(move |(k, _)| !self.eu.eh_meu_emissor(**k))
    }

    pub fn assistindo(&self, emissor: PeerId) -> bool {
        self.tiles.iter().any(|t| t.emissor == emissor)
    }

    /// Este tile está aberto numa janela destacada (pop-out)?
    pub fn esta_solto(&self, alvo: AlvoTile) -> bool {
        self.soltas.values().any(|j| j.alvo == alvo)
    }

    /// `window::Id` da janela destacada de `alvo`, se existir.
    pub fn janela_de(&self, alvo: AlvoTile) -> Option<window::Id> {
        self.soltas
            .iter()
            .find_map(|(id, j)| (j.alvo == alvo).then_some(*id))
    }

    /// Esta transmissão remota é câmera? (usa o campo do servidor, com reserva pela
    /// proporção quando um servidor antigo não envia o campo).
    pub fn eh_camera(&self, emissor: PeerId) -> bool {
        self.no_ar.get(&emissor).is_some_and(|t| t.camera)
    }

    /// Há algum tile visível dentro da janela principal (não destacado)?
    pub fn tem_tiles_no_palco(&self) -> bool {
        self.tiles_no_palco() > 0
    }

    pub fn tiles_no_palco(&self) -> usize {
        let remotos = self.tiles.iter().map(|t| AlvoTile::Remoto(t.emissor));
        let proprios = [Fonte::Tela, Fonte::Camera]
            .into_iter()
            .filter(|f| self.motor.vista_propria(*f).is_some())
            .map(AlvoTile::Propria);
        remotos
            .chain(proprios)
            .filter(|a| !self.esta_solto(*a))
            .count()
    }

    /// De quem é cada transmissão: a pessoa (conexão de espectador) com o mesmo nome do
    /// emissor; a sua é sempre sua; sem par, o emissor é uma pessoa sozinho.
    pub fn dono(&self, emissor: PeerId) -> PeerId {
        if self.eu.eh_meu_emissor(emissor) {
            if let Some(v) = self.voce {
                return v;
            }
        }
        let nome = self
            .no_ar
            .get(&emissor)
            .map(|t| t.nome.as_str())
            .or_else(|| self.pessoas.get(&emissor).map(|p| p.nome.as_str()));
        if let Some(nome) = nome {
            if let Some((id, _)) = self.pessoas.iter().find(|(id, p)| {
                p.papel == Papel::Espectador && p.nome == nome && !self.eu.eh_meu_emissor(**id)
            }) {
                return *id;
            }
        }
        emissor
    }

    /// As pessoas da sala (sem as conexões de emissor que têm dono), você primeiro.
    pub fn gente(&self) -> Vec<(PeerId, &Pessoa)> {
        let mut v: Vec<(PeerId, &Pessoa)> = self
            .pessoas
            .iter()
            .filter(|(id, p)| p.papel == Papel::Espectador || self.dono(**id) == **id)
            .filter(|(id, _)| !self.eu.eh_meu_emissor(**id))
            .map(|(id, p)| (*id, p))
            .collect();
        v.sort_by_key(|(id, _)| (Some(*id) != self.voce, *id));
        v
    }

    /// Transmissões no ar de uma pessoa.
    pub fn telas_de(&self, pessoa: PeerId) -> Vec<(PeerId, &Transmissao)> {
        self.no_ar
            .iter()
            .filter(|(e, _)| self.dono(**e) == pessoa)
            .map(|(e, t)| (*e, t))
            .collect()
    }
}

/// Grade que cabe sem rolar: o número de colunas que deixa os tiles com `proporcao` maiores.
pub fn grade_proporcao(
    n: usize,
    largura: f32,
    altura: f32,
    espaco: f32,
    proporcao: f32,
) -> (usize, f32, f32) {
    if n == 0 || largura <= 0.0 || altura <= 0.0 {
        return (1, 0.0, 0.0);
    }
    let mut melhor = (1, 0.0f32, 0.0f32);
    for colunas in 1..=n {
        let linhas = n.div_ceil(colunas);
        let w = (largura - espaco * (colunas as f32 - 1.0)) / colunas as f32;
        let h = (altura - espaco * (linhas as f32 - 1.0)) / linhas as f32;
        if w <= 0.0 || h <= 0.0 {
            continue;
        }
        let (tw, th) = if w / h > proporcao {
            (h * proporcao, h)
        } else {
            (w, w / proporcao)
        };
        if tw * th > melhor.1 * melhor.2 {
            melhor = (colunas, tw.max(0.0), th.max(0.0));
        }
    }
    melhor
}

/// Grade 16:9 que cabe sem rolar (para transmissões de tela).
pub fn grade(n: usize, largura: f32, altura: f32, espaco: f32) -> (usize, f32, f32) {
    grade_proporcao(n, largura, altura, espaco, 16.0 / 9.0)
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn grade_sem_rolar() {
        // uma tela ocupa tudo o que der em 16:9
        let (c, w, h) = grade(1, 1600.0, 900.0, 10.0);
        assert_eq!(c, 1);
        assert!((w - 1600.0).abs() < 0.1 && (h - 900.0).abs() < 0.1);
        // duas numa tela larga: lado a lado
        assert_eq!(grade(2, 1800.0, 600.0, 10.0).0, 2);
        // duas numa tela alta: uma em cima da outra
        assert_eq!(grade(2, 800.0, 1000.0, 10.0).0, 1);
        // quatro numa 16:9: 2x2
        assert_eq!(grade(4, 1600.0, 900.0, 10.0).0, 2);
        // sempre cabe
        for n in 1..10 {
            let (c, w, h) = grade(n, 1200.0, 700.0, 8.0);
            let l = n.div_ceil(c);
            assert!(c as f32 * w + (c as f32 - 1.0) * 8.0 <= 1200.5);
            assert!(l as f32 * h + (l as f32 - 1.0) * 8.0 <= 700.5);
        }
    }
}
