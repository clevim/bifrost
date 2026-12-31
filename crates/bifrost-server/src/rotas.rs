//! Planejamento de rotas de mídia.
//!
//! - [`PlanejadorSimples`]: primeiros N direto do emissor, resto pelo repasse.
//! - [`PlanejadorArvore`]: usa [`bifrost_core::arvore::Arvore`] para cascatear P2P por
//!   espectadores nativos que aceitam ajudar antes de recorrer ao repasse.

use bifrost_core::arvore::{Arvore, Config as ConfigArvore, Espectador as NoArvore};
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

/// Regra simples: os primeiros `max_diretos` espectadores recebem direto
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

/// Planejador em árvore usando [`bifrost_core::arvore::Arvore`]:
/// preenche primeiro os `max_diretos` filhos do emissor; depois, se houver espectadores
/// nativos que aceitam ajudar (`ajuda_transmitir`) com banda livre, cascateia por eles
/// (`Rota::Arvore { pai }`); só quando a árvore enche usa o repasse (`Rota::Repasse`).
#[derive(Debug, Clone, Copy)]
pub struct PlanejadorArvore {
    pub max_diretos: u32,
    pub bitrate_kbps: u32,
    pub upload_emissor_kbps: u32,
}

impl Default for PlanejadorArvore {
    fn default() -> Self {
        Self {
            max_diretos: 4,
            bitrate_kbps: 6_000,
            // Com 70 % de uso e 6 Mbps, 36 Mbps liberam exatamente 4 filhos diretos.
            upload_emissor_kbps: 36_000,
        }
    }
}

impl PlanejadorArvore {
    fn planejar_com(&self, emissor: PeerId, outros: &[InfoEspectador], novo: &InfoEspectador) -> Plano {
        let cfg = ConfigArvore {
            fan_out_max: self.max_diretos.max(1),
            uso_upload_pct: 70,
            fan_out_navegador: 0,
        };
        let mut arvore = Arvore::nova(
            emissor,
            self.upload_emissor_kbps,
            self.bitrate_kbps,
            cfg,
        );
        for o in outros {
            arvore.entrar(NoArvore {
                id: o.id,
                upload_kbps: o.upload_kbps,
                ajuda_transmitir: o.ajuda_transmitir,
                nativo: o.nativo,
            });
        }
        arvore.entrar(NoArvore {
            id: novo.id,
            upload_kbps: novo.upload_kbps,
            ajuda_transmitir: novo.ajuda_transmitir,
            nativo: novo.nativo,
        });
        match arvore.rota(novo.id) {
            Some((rota, reserva)) => Plano { rota, reserva },
            None => Plano {
                rota: Rota::Repasse,
                reserva: Some(Rota::Reserva),
            },
        }
    }
}

impl PlanejadorRotas for PlanejadorArvore {
    fn planejar(&self, outros: &[InfoEspectador], novo: &InfoEspectador) -> Plano {
        self.planejar_com(0, outros, novo)
    }

    fn planejar_para(
        &self,
        emissor: PeerId,
        outros: &[InfoEspectador],
        novo: &InfoEspectador,
    ) -> Plano {
        self.planejar_com(emissor, outros, novo)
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

    #[test]
    fn arvore_cascateia_para_nativos_que_ajudam() {
        let p = PlanejadorArvore::default();
        let mut sala = Vec::new();
        for i in 1..=6 {
            let novo = InfoEspectador {
                id: i,
                rota: None,
                upload_kbps: Some(25_000),
                ajuda_transmitir: true,
                nativo: true,
            };
            let plano = p.planejar_para(99, &sala, &novo);
            if i <= 4 {
                assert_eq!(plano.rota, Rota::Direto, "peer {i}");
            } else {
                assert!(
                    matches!(plano.rota, Rota::Arvore { pai } if (1..=4).contains(&pai)),
                    "peer {i} deveria entrar na árvore, veio {:?}",
                    plano.rota
                );
            }
            sala.push(InfoEspectador {
                rota: Some(plano.rota),
                ..novo
            });
        }
    }
}
