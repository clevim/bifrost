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
    },
    /// SDP para outro participante (ou `None` = para o repasse).
    Sdp { para: Option<PeerId>, sdp: String },
    /// Candidato ICE (trickle).
    Candidato { para: Option<PeerId>, candidato: String },
    /// Pedido de quadro-chave ao emissor (ex.: troca de pai na árvore).
    PedirChave,
    /// Estatística periódica para o servidor ajustar a árvore.
    Estatistica { perda_pct: f32, rtt_ms: u32, recebido_kbps: u32 },
    /// Saída limpa.
    Sair,
    Ping,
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
    Recusado { motivo: String },
    /// Alguém entrou.
    Entrou { quem: PeerId, nome: String, papel: Papel },
    /// Alguém saiu.
    Saiu { quem: PeerId },
    /// Nova rota de mídia para este cliente (e reserva pronta).
    Rota { rota: Rota, reserva: Option<Rota> },
    /// Este cliente deve repassar para estes filhos.
    Filhos { filhos: Vec<PeerId> },
    /// SDP vindo de outro participante (`None` = do repasse).
    Sdp { de: Option<PeerId>, sdp: String },
    Candidato { de: Option<PeerId>, candidato: String },
    /// Pedido de quadro-chave (só o emissor recebe).
    PedirChave { de: PeerId },
    Pong,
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
        };
        let s = serde_json::to_string(&m).unwrap();
        assert!(s.starts_with(r#"{"t":"entrar""#));
        assert_eq!(serde_json::from_str::<DoCliente>(&s).unwrap(), m);
        let r = DoServidor::Rota { rota: Rota::Arvore { pai: 3 }, reserva: Some(Rota::Repasse) };
        let s = serde_json::to_string(&r).unwrap();
        assert_eq!(serde_json::from_str::<DoServidor>(&s).unwrap(), r);
    }
}
