//! Planejamento de rotas de mídia.
//!
//! Fica atrás de [`PlanejadorRotas`] porque a árvore de espectadores
//! (`bifrost_core::arvore`) está sendo escrita à parte; quando ela existir,
//! basta uma implementação nova desta trait que a use.

use bifrost_core::proto::{PeerId, Rota};

/// O que o servidor sabe de um espectador na hora de planejar.
#[derive(Debug, Clone, PartialEq)]
pub struct InfoEspectador {
    pub id: PeerId,
    /// Rota atual (`None` = ainda sem rota).
    pub rota: Option<Rota>,
    pub upload_kbps: Option<u32>,
    pub ajuda_transmitir: bool,
    pub nativo: bool,
}

/// Rota escolhida e a reserva pronta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Plano {
    pub rota: Rota,
    pub reserva: Option<Rota>,
}

/// Decide a rota de um espectador que acabou de entrar.
pub trait PlanejadorRotas: Send + Sync {
    /// `outros` são os espectadores que já estão na sala (sem o novo).
    fn planejar(&self, outros: &[InfoEspectador], novo: &InfoEspectador) -> Plano;

    /// Rota de `novo` até a transmissão de `emissor` (uma sala pode ter várias). Em
    /// `outros`, `rota` é a rota de cada um até esse mesmo emissor. Por padrão, a
    /// mesma regra de [`Self::planejar`] para cada emissor.
    fn planejar_para(
        &self,
        emissor: PeerId,
        outros: &[InfoEspectador],
        novo: &InfoEspectador,
    ) -> Plano {
        let _ = emissor;
        self.planejar(outros, novo)
    }
}

/// Regra provisória: os primeiros `max_diretos` espectadores recebem direto
/// do emissor; o resto vai pelo repasse.
#[derive(Debug, Clone, Copy)]
pub struct PlanejadorSimples {
    pub max_diretos: usize,
}

impl Default for PlanejadorSimples {
    fn default() -> Self {
        Self { max_diretos: 4 }
    }
}

impl PlanejadorRotas for PlanejadorSimples {
    fn planejar(&self, outros: &[InfoEspectador], _novo: &InfoEspectador) -> Plano {
        let diretos = outros
            .iter()
            .filter(|e| e.rota == Some(Rota::Direto))
            .count();
        if diretos < self.max_diretos {
            Plano {
                rota: Rota::Direto,
                reserva: Some(Rota::Repasse),
            }
        } else {
            Plano {
                rota: Rota::Repasse,
                reserva: Some(Rota::Reserva),
            }
        }
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    fn esp(id: PeerId, rota: Option<Rota>) -> InfoEspectador {
        InfoEspectador {
            id,
            rota,
            upload_kbps: None,
            ajuda_transmitir: false,
            nativo: true,
        }
    }

    #[test]
    fn quatro_diretos_depois_repasse() {
        let p = PlanejadorSimples::default();
        let mut sala = Vec::new();
        for i in 0..6 {
            let novo = esp(i, None);
            let plano = p.planejar(&sala, &novo);
            if i < 4 {
                assert_eq!(plano.rota, Rota::Direto);
            } else {
                assert_eq!(plano.rota, Rota::Repasse);
            }
            sala.push(esp(i, Some(plano.rota)));
        }
    }
}
