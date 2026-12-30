//! Estado da sala (o que a interface sabe dela) e as regras de quem é quem.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Instant;

use crate::motor::{Destino, Fonte, Medidas, Motor, Papel, PeerId, ProgramaSom};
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

#[derive(Debug, Clone, PartialEq)]
pub enum EstadoEu {
    Fora,
    /// Esperando o portal ou a pipeline.
    Abrindo(&'static str),
    NoAr,
    Parando,
}

#[derive(Debug)]
pub struct Eu {
    pub estado: EstadoEu,
    pub fonte: Fonte,
    pub medidas: Medidas,
    /// Nível do som suavizado (sobe na hora, desce devagar).
    pub vu: f32,
    pub som: String,
    pub erro: Option<String>,
    pub meu_emissor: Option<PeerId>,
}

impl Eu {
    pub fn no_ar(&self) -> bool {
        matches!(self.estado, EstadoEu::NoAr | EstadoEu::Parando)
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
    pub destaque: Option<PeerId>,
    pub cheia: Option<PeerId>,
    pub eu: Eu,
    /// Quando o "no ar" mudou (faixa, varredura, íris da logo).
    pub ar_mudou: Option<Instant>,
    pub programas: Option<Result<Vec<ProgramaSom>, String>>,
    pub programas_abertos: bool,
    pub qualidades_abertas: bool,
    /// "Sua tela" e "Ao vivo" recolhem pelo título; "Na sala" não.
    pub recolhida_tela: bool,
    pub recolhida_ao_vivo: bool,
    pub editando_nome: Option<String>,
    pub link_copiado: Option<Instant>,
    pub mensagem: (String, Instant),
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
            eu: Eu {
                estado: EstadoEu::Fora,
                fonte: Fonte::Tela,
                medidas: Medidas::default(),
                vu: 0.0,
                som: String::new(),
                erro: None,
                meu_emissor: None,
            },
            ar_mudou: None,
            programas: None,
            programas_abertos: false,
            qualidades_abertas: false,
            recolhida_tela: false,
            recolhida_ao_vivo: false,
            editando_nome: None,
            link_copiado: None,
            mensagem: (String::new(), agora),
        }
    }

    pub fn pode_transmitir(&self) -> bool {
        self.destino.convite_emissor.is_some()
    }

    /// As transmissões dos outros (a sua não entra em "Ao vivo").
    pub fn outras(&self) -> impl Iterator<Item = (&PeerId, &Transmissao)> {
        let meu = self.eu.meu_emissor;
        self.no_ar.iter().filter(move |(k, _)| Some(**k) != meu)
    }

    pub fn assistindo(&self, emissor: PeerId) -> bool {
        self.tiles.iter().any(|t| t.emissor == emissor)
    }

    /// De quem é cada transmissão: a pessoa (conexão de espectador) com o mesmo nome do
    /// emissor; a sua é sempre sua; sem par, o emissor é uma pessoa sozinho.
    pub fn dono(&self, emissor: PeerId) -> PeerId {
        if Some(emissor) == self.eu.meu_emissor {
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
                p.papel == Papel::Espectador && p.nome == nome && Some(**id) != self.eu.meu_emissor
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
            .filter(|(id, _)| Some(**id) != self.eu.meu_emissor)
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

/// Grade que cabe sem rolar: o número de colunas que deixa os tiles 16:9 maiores.
pub fn grade(n: usize, largura: f32, altura: f32, espaco: f32) -> (usize, f32, f32) {
    if n == 0 {
        return (1, 0.0, 0.0);
    }
    let mut melhor = (1, 0.0f32, 0.0f32);
    for colunas in 1..=n {
        let linhas = n.div_ceil(colunas);
        let w = (largura - espaco * (colunas as f32 - 1.0)) / colunas as f32;
        let h = (altura - espaco * (linhas as f32 - 1.0)) / linhas as f32;
        let (tw, th) = if w / h > 16.0 / 9.0 {
            (h * 16.0 / 9.0, h)
        } else {
            (w, w * 9.0 / 16.0)
        };
        if tw * th > melhor.1 * melhor.2 {
            melhor = (colunas, tw.max(0.0), th.max(0.0));
        }
    }
    melhor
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
