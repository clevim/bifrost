//! Protocolo de sinalização (JSON por WebSocket, pelo túnel).
//!
//! Contrato estável entre `bifrost-server`, `bifrost-app` e a página `web/`.
//! Mudança aqui = mudança nos três.

use serde::{Deserialize, Serialize};

/// Identificador de um participante dentro de uma sala (dado pelo servidor).
pub type PeerId = u32;

/// Papel de quem entra.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Papel {
    /// Transmite (app nativo).
    Emissor,
    /// Assiste (app ou navegador).
    Espectador,
}

/// Como a mídia chega a um espectador.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rota {
    /// Direto do emissor por P2P.
    Direto,
    /// Por outro espectador (árvore).
    Arvore { pai: PeerId },
    /// Pelo repasse no homelab (str0m), furando NAT.
    Repasse,
    /// Reserva: WebSocket + WebCodecs pelo túnel.
    Reserva,
}

/// Mensagens do cliente para o servidor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum DoCliente {
    /// Entrar numa sala com um convite.
    Entrar {
        sala: String,
        convite: String,
        papel: Papel,
        nome: String,
        /// Upload medido em kbit/s (decide quantos filhos pode ter na árvore).
        upload_kbps: Option<u32>,
        /// Aceita repassar para outros espectadores.
        ajuda_transmitir: bool,
        /// Cliente é app nativo (true) ou navegador (false).
        nativo: bool,
        /// Emissor: transmissão de câmera (false ou ausente = tela).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        camera: bool,
    },
    /// SDP para outro participante (ou `None` = para o repasse).
    Sdp {
        para: Option<PeerId>,
        sdp: String,
    },
    /// Candidato ICE (trickle).
    Candidato {
        para: Option<PeerId>,
        candidato: String,
    },
    /// Pedido de quadro-chave ao emissor (ex.: troca de pai na árvore).
    PedirChave,
    /// Estatística periódica para o servidor ajustar a árvore.
    Estatistica {
        perda_pct: f32,
        rtt_ms: u32,
        recebido_kbps: u32,
    },
    /// Saída limpa.
    Sair,
    Ping,
    /// Pedido de quadro-chave a UM emissor da sala (várias transmissões ao mesmo
    /// tempo). O `PedirChave` sem destino vai para todos os emissores.
    PedirChaveDe {
        emissor: PeerId,
    },
    /// Apontar um ponto (ou desenhar traço efêmero) na tela transmitida por `emissor` (`x`, `y` em `0.0..=1.0`).
    PingTela {
        emissor: PeerId,
        x: f32,
        y: f32,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        traco: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        inicio: bool,
    },
    /// Reação rápida (0..=4), opcionalmente direcionada a uma transmissão `alvo`.
    Reacao {
        alvo: Option<PeerId>,
        tipo: u8,
    },
}

/// Mensagens do servidor para o cliente.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum DoServidor {
    /// Entrada aceita.
    Bemvindo {
        voce: PeerId,
        /// Servidores STUN a usar (nunca TURN).
        stun: Vec<String>,
    },
    /// Entrada recusada.
    Recusado {
        motivo: String,
    },
    /// Alguém entrou.
    Entrou {
        quem: PeerId,
        nome: String,
        papel: Papel,
    },
    /// Alguém saiu.
    Saiu {
        quem: PeerId,
    },
    /// Nova rota de mídia para este cliente (e reserva pronta).
    Rota {
        rota: Rota,
        reserva: Option<Rota>,
    },
    /// Este cliente deve repassar para estes filhos.
    Filhos {
        filhos: Vec<PeerId>,
    },
    /// SDP vindo de outro participante (`None` = do repasse).
    Sdp {
        de: Option<PeerId>,
        sdp: String,
    },
    Candidato {
        de: Option<PeerId>,
        candidato: String,
    },
    /// Pedido de quadro-chave (só o emissor recebe).
    PedirChave {
        de: PeerId,
    },
    Pong,
    /// Uma transmissão entrou no ar na sala (um emissor conectou). Quem entra na
    /// sala recebe um destes para cada transmissão que já está no ar.
    NoAr {
        emissor: PeerId,
        nome: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        camera: bool,
    },
    /// A transmissão de `emissor` saiu do ar.
    ForaDoAr {
        emissor: PeerId,
    },
    /// Rota da mídia de UM emissor até este espectador (uma por transmissão no ar).
    /// O `Rota` sem emissor continua indo na entrada, para quem só entende um emissor.
    RotaDe {
        emissor: PeerId,
        rota: Rota,
        reserva: Option<Rota>,
    },
    /// Alguém apontou um ponto (ou desenhou um traço efêmero) na transmissão de `emissor`.
    PingTela {
        emissor: PeerId,
        de: PeerId,
        nome: String,
        x: f32,
        y: f32,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        traco: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        inicio: bool,
    },
    /// Reação enviada por `de` (opcionalmente para a transmissão `alvo`).
    Reacao {
        de: PeerId,
        nome: String,
        alvo: Option<PeerId>,
        tipo: u8,
    },
}

impl DoCliente {
    /// Nome do tipo (o campo `t` do JSON), para log sem o conteúdo (o `entrar` leva o
    /// convite).
    pub fn tipo(&self) -> &'static str {
        match self {
            DoCliente::Entrar { .. } => "entrar",
            DoCliente::Sdp { .. } => "sdp",
            DoCliente::Candidato { .. } => "candidato",
            DoCliente::PedirChave => "pedir_chave",
            DoCliente::Estatistica { .. } => "estatistica",
            DoCliente::Sair => "sair",
            DoCliente::Ping => "ping",
            DoCliente::PedirChaveDe { .. } => "pedir_chave_de",
            DoCliente::PingTela { .. } => "ping_tela",
            DoCliente::Reacao { .. } => "reacao",
        }
    }
}

impl DoServidor {
    /// Nome do tipo (o campo `t` do JSON), para log sem o conteúdo.
    pub fn tipo(&self) -> &'static str {
        match self {
            DoServidor::Bemvindo { .. } => "bemvindo",
            DoServidor::Recusado { .. } => "recusado",
            DoServidor::Entrou { .. } => "entrou",
            DoServidor::Saiu { .. } => "saiu",
            DoServidor::Rota { .. } => "rota",
            DoServidor::Filhos { .. } => "filhos",
            DoServidor::Sdp { .. } => "sdp",
            DoServidor::Candidato { .. } => "candidato",
            DoServidor::PedirChave { .. } => "pedir_chave",
            DoServidor::Pong => "pong",
            DoServidor::NoAr { .. } => "no_ar",
            DoServidor::ForaDoAr { .. } => "fora_do_ar",
            DoServidor::RotaDe { .. } => "rota_de",
            DoServidor::PingTela { .. } => "ping_tela",
            DoServidor::Reacao { .. } => "reacao",
        }
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn json_estavel() {
        let m = DoCliente::Entrar {
            sala: "sala".into(),
            convite: "x".into(),
            papel: Papel::Espectador,
            nome: "a".into(),
            upload_kbps: Some(20_000),
            ajuda_transmitir: true,
            nativo: false,
            camera: false,
        };
        let s = serde_json::to_string(&m).unwrap();
        assert!(s.starts_with(r#"{"t":"entrar""#));
        assert_eq!(serde_json::from_str::<DoCliente>(&s).unwrap(), m);
        let r = DoServidor::Rota {
            rota: Rota::Arvore { pai: 3 },
            reserva: Some(Rota::Repasse),
        };
        let s = serde_json::to_string(&r).unwrap();
        assert_eq!(serde_json::from_str::<DoServidor>(&s).unwrap(), r);
    }

    #[test]
    fn varios_emissores_json() {
        let m = DoServidor::NoAr {
            emissor: 7,
            nome: "Ana".into(),
            camera: false,
        };
        assert_eq!(
            serde_json::to_string(&m).unwrap(),
            r#"{"t":"no_ar","emissor":7,"nome":"Ana"}"#
        );
        let cam = DoServidor::NoAr {
            emissor: 8,
            nome: "Ana".into(),
            camera: true,
        };
        assert_eq!(
            serde_json::to_string(&cam).unwrap(),
            r#"{"t":"no_ar","emissor":8,"nome":"Ana","camera":true}"#
        );
        let m = DoServidor::ForaDoAr { emissor: 7 };
        assert_eq!(
            serde_json::to_string(&m).unwrap(),
            r#"{"t":"fora_do_ar","emissor":7}"#
        );
        let m = DoServidor::RotaDe {
            emissor: 7,
            rota: Rota::Direto,
            reserva: None,
        };
        assert_eq!(
            serde_json::to_string(&m).unwrap(),
            r#"{"t":"rota_de","emissor":7,"rota":"direto","reserva":null}"#
        );
        let c: DoCliente = serde_json::from_str(r#"{"t":"pedir_chave_de","emissor":7}"#).unwrap();
        assert_eq!(c, DoCliente::PedirChaveDe { emissor: 7 });
        // O antigo continua igual.
        let c: DoCliente = serde_json::from_str(r#"{"t":"pedir_chave"}"#).unwrap();
        assert_eq!(c, DoCliente::PedirChave);
    }

    #[test]
    fn tipo_bate_com_o_json() {
        let c = [
            DoCliente::Sair,
            DoCliente::Ping,
            DoCliente::PedirChave,
            DoCliente::PedirChaveDe { emissor: 1 },
            DoCliente::Sdp {
                para: None,
                sdp: String::new(),
            },
            DoCliente::Candidato {
                para: Some(1),
                candidato: String::new(),
            },
            DoCliente::Estatistica {
                perda_pct: 0.0,
                rtt_ms: 0,
                recebido_kbps: 0,
            },
            DoCliente::PingTela {
                emissor: 1,
                x: 0.5,
                y: 0.5,
                traco: false,
                inicio: false,
            },
            DoCliente::Reacao {
                alvo: Some(1),
                tipo: 2,
            },
        ];
        for m in c {
            let v: serde_json::Value = serde_json::to_value(&m).unwrap();
            assert_eq!(v["t"], m.tipo());
        }
        let s = [
            DoServidor::Pong,
            DoServidor::Saiu { quem: 1 },
            DoServidor::ForaDoAr { emissor: 1 },
            DoServidor::NoAr {
                emissor: 1,
                nome: String::new(),
                camera: false,
            },
            DoServidor::Filhos { filhos: vec![] },
            DoServidor::PedirChave { de: 1 },
            DoServidor::Recusado {
                motivo: String::new(),
            },
            DoServidor::Bemvindo {
                voce: 1,
                stun: vec![],
            },
            DoServidor::Rota {
                rota: Rota::Direto,
                reserva: None,
            },
            DoServidor::RotaDe {
                emissor: 1,
                rota: Rota::Direto,
                reserva: None,
            },
            DoServidor::Sdp {
                de: None,
                sdp: String::new(),
            },
            DoServidor::Candidato {
                de: None,
                candidato: String::new(),
            },
            DoServidor::Entrou {
                quem: 1,
                nome: String::new(),
                papel: Papel::Emissor,
            },
            DoServidor::PingTela {
                emissor: 1,
                de: 2,
                nome: String::new(),
                x: 0.5,
                y: 0.5,
                traco: false,
                inicio: false,
            },
            DoServidor::Reacao {
                de: 2,
                nome: String::new(),
                alvo: None,
                tipo: 0,
            },
        ];
        for m in s {
            let v: serde_json::Value = serde_json::to_value(&m).unwrap();
            assert_eq!(v["t"], m.tipo());
        }
    }
}
