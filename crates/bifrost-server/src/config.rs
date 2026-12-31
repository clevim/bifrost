//! Configuração por variáveis de ambiente (ver README do crate).

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use crate::convite::ChaveConvite;

/// Limites da sinalização.
#[derive(Debug, Clone)]
pub struct Limites {
    /// Tamanho máximo de uma mensagem WebSocket (bytes).
    pub max_mensagem: usize,
    /// Mensagens por segundo por conexão (média).
    pub mensagens_por_s: u32,
    /// Rajada máxima de mensagens por conexão.
    pub rajada: u32,
    pub max_salas: usize,
    pub max_participantes_por_sala: usize,
    /// Transmissões (emissores) ao mesmo tempo numa sala.
    pub max_emissores_por_sala: usize,
    pub max_conexoes: usize,
    /// Sem receber nada por este tempo, a conexão cai.
    pub ocioso: Duration,
    /// Intervalo do ping do servidor (abaixo dos ~100 s da Cloudflare).
    pub ping: Duration,
    /// Prazo para a primeira mensagem (`entrar`).
    pub prazo_entrar: Duration,
    /// Fila de saída por conexão; cheia = cliente lento, cai.
    pub fila_saida: usize,
    /// Sala sem ninguém por este tempo é apagada.
    pub sala_vazia: Duration,
    /// Validade máxima de um convite.
    pub validade_max_convite: Duration,
}

impl Default for Limites {
    fn default() -> Self {
        Self {
            max_mensagem: 64 * 1024,
            mensagens_por_s: 50,
            rajada: 100,
            max_salas: 32,
            max_participantes_por_sala: 64,
            max_emissores_por_sala: 8,
            max_conexoes: 512,
            ocioso: Duration::from_secs(60),
            ping: Duration::from_secs(25),
            prazo_entrar: Duration::from_secs(10),
            fila_saida: 256,
            sala_vazia: Duration::from_secs(600),
            validade_max_convite: Duration::from_secs(7 * 24 * 3600),
        }
    }
}

/// Integração opcional com Discord HTTP Interactions (`/live`).
#[derive(Debug, Clone)]
pub struct ConfigDiscord {
    /// Public Key Ed25519 da aplicação no Discord Developer Portal (32 bytes).
    pub public_key: [u8; 32],
    /// Base pública usada nos links dos botões (ex.: `https://frost.clevs.dev.br`).
    pub url_base: String,
    /// Se não vazio, só esses Discord User IDs podem criar salas pelo `/live`.
    pub permitidos: Vec<String>,
}

/// Configuração da sinalização.
#[derive(Debug, Clone)]
pub struct ConfigSinal {
    /// Servidores STUN passados aos clientes (nunca TURN).
    pub stun: Vec<String>,
    /// Origens aceitas no WebSocket (header `Origin`); vazio = qualquer uma.
    pub origens: Vec<String>,
    /// Validade padrão dos convites criados com a sala.
    pub validade_convite: Duration,
    /// `false` (padrão): só o dono da sala transmite (convite de emissor + login do
    /// dono). `true`: qualquer login que o Cloudflare Access deixou passar transmite,
    /// desde que tenha um convite de emissor (que só o dono gera).
    pub emissores_convidados: bool,
    /// Arquivo opcional para salvar as salas ativas entre reinícios (`BIFROST_ESTADO`).
    pub arquivo_estado: Option<PathBuf>,
    /// Integração opcional de comandos `/live` no Discord.
    pub discord: Option<ConfigDiscord>,
    pub limites: Limites,
}

impl Default for ConfigSinal {
    fn default() -> Self {
        Self {
            stun: vec!["stun:stun.cloudflare.com:3478".into()],
            origens: Vec::new(),
            validade_convite: Duration::from_secs(12 * 3600),
            emissores_convidados: false,
            arquivo_estado: None,
            discord: None,
            limites: Limites::default(),
        }
    }
}

/// Configuração do repasse (SFU).
#[derive(Debug, Clone)]
pub struct ConfigRepasse {
    /// Endereço do socket UDP.
    pub escuta: SocketAddr,
    /// IP anunciado no candidato host (obrigatório se `escuta` for 0.0.0.0).
    pub ip_anunciado: Option<IpAddr>,
    /// Servidor STUN para descobrir o endereço público (`host:porta`).
    pub stun: Option<String>,
    pub max_por_sala: usize,
    pub max_total: usize,
    /// Quem não conectar (ICE + DTLS) neste prazo é descartado.
    pub prazo_conectar: Duration,
    /// Intervalo para renovar o pedido STUN (mantém o mapeamento do NAT).
    pub renovar_stun: Duration,
}

impl Default for ConfigRepasse {
    fn default() -> Self {
        Self {
            escuta: SocketAddr::from(([0, 0, 0, 0], 40000)),
            ip_anunciado: None,
            stun: Some("stun.cloudflare.com:3478".into()),
            max_por_sala: 64,
            max_total: 256,
            prazo_conectar: Duration::from_secs(30),
            renovar_stun: Duration::from_secs(25),
        }
    }
}

/// Configuração completa.
#[derive(Debug, Clone)]
pub struct Config {
    pub dev: bool,
    pub escuta: SocketAddr,
    pub chave: ChaveConvite,
    /// `(time, aud)` do Cloudflare Access; `None` só em modo dev.
    pub access: Option<(String, String)>,
    pub sinal: ConfigSinal,
    /// `None` = repasse desligado.
    pub repasse: Option<ConfigRepasse>,
}

fn ler_num<T: std::str::FromStr>(
    ler: &impl Fn(&str) -> Option<String>,
    nome: &str,
    padrao: T,
) -> Result<T, String> {
    match ler(nome) {
        None => Ok(padrao),
        Some(v) => v
            .trim()
            .parse()
            .map_err(|_| format!("{nome} inválido: {v:?}")),
    }
}

fn lista(v: Option<String>) -> Vec<String> {
    v.map(|s| {
        s.split(',')
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
            .collect()
    })
    .unwrap_or_default()
}

pub(crate) fn decodificar_hex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let b = s.as_bytes();
    if b.len() != N * 2 {
        return None;
    }
    let val = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    let mut out = [0u8; N];
    let (pares, resto) = b.as_chunks::<2>();
    if !resto.is_empty() {
        return None;
    }
    for (i, &[hi, lo]) in pares.iter().enumerate() {
        out[i] = (val(hi)? << 4) | val(lo)?;
    }
    Some(out)
}

fn decodificar_hex_32(s: &str) -> Option<[u8; 32]> {
    decodificar_hex::<32>(s)
}

impl Config {
    /// Lê a configuração. `ler` é `std::env::var` na prática (injetável nos testes).
    pub fn do_ambiente(dev: bool, ler: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let escuta: SocketAddr = ler_num(
            &ler,
            "BIFROST_ESCUTA",
            SocketAddr::from(([127, 0, 0, 1], 8090)),
        )?;
        if dev && !escuta.ip().is_loopback() {
            return Err("modo --dev só escuta em 127.0.0.1 (ou ::1)".into());
        }
        let chave = match ler("BIFROST_CHAVE") {
            Some(t) => ChaveConvite::de_texto(&t)?,
            None if dev => ChaveConvite::aleatoria(),
            None => return Err("BIFROST_CHAVE é obrigatória (base64 ou hex, 32+ bytes)".into()),
        };
        let access =
            match (ler("BIFROST_ACCESS_TIME"), ler("BIFROST_ACCESS_AUD")) {
                (Some(t), Some(a)) if !t.trim().is_empty() && !a.trim().is_empty() => {
                    Some((t.trim().to_string(), a.trim().to_string()))
                }
                _ if dev => None,
                _ => return Err(
                    "BIFROST_ACCESS_TIME e BIFROST_ACCESS_AUD são obrigatórias fora do modo --dev"
                        .into(),
                ),
            };

        let padrao = Limites::default();
        let limites = Limites {
            max_salas: ler_num(&ler, "BIFROST_MAX_SALAS", padrao.max_salas)?,
            max_participantes_por_sala: ler_num(
                &ler,
                "BIFROST_MAX_PARTICIPANTES",
                padrao.max_participantes_por_sala,
            )?,
            max_emissores_por_sala: ler_num(
                &ler,
                "BIFROST_MAX_EMISSORES",
                padrao.max_emissores_por_sala,
            )?,
            max_conexoes: ler_num(&ler, "BIFROST_MAX_CONEXOES", padrao.max_conexoes)?,
            ..padrao
        };
        let stun = match ler("BIFROST_STUN") {
            Some(v) => lista(Some(v)),
            None => ConfigSinal::default().stun,
        };
        if stun.iter().any(|s| s.starts_with("turn")) {
            return Err("BIFROST_STUN não aceita TURN".into());
        }
        let origens = lista(ler("BIFROST_ORIGENS"));
        let discord = match ler("BIFROST_DISCORD_PUBLIC_KEY")
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
        {
            Some(hex) => {
                let public_key = decodificar_hex_32(&hex)
                    .ok_or_else(|| "BIFROST_DISCORD_PUBLIC_KEY precisa ter 64 caracteres hex".to_string())?;
                let url_base = ler("BIFROST_DISCORD_BASE_URL")
                    .map(|v| v.trim().trim_end_matches('/').to_string())
                    .filter(|v| !v.is_empty())
                    .or_else(|| origens.first().map(|o| o.trim_end_matches('/').to_string()))
                    .unwrap_or_else(|| "https://frost.clevs.dev.br".into());
                Some(ConfigDiscord {
                    public_key,
                    url_base,
                    permitidos: lista(ler("BIFROST_DISCORD_PERMITIDOS")),
                })
            }
            None => None,
        };
        let sinal = ConfigSinal {
            stun: stun.clone(),
            origens,
            validade_convite: Duration::from_secs(ler_num(
                &ler,
                "BIFROST_VALIDADE_CONVITE_S",
                12 * 3600u64,
            )?),
            emissores_convidados: ler("BIFROST_EMISSORES_CONVIDADOS")
                .is_some_and(|v| matches!(v.trim(), "1" | "sim" | "true" | "on")),
            arquivo_estado: ler("BIFROST_ESTADO")
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .map(PathBuf::from),
            discord,
            limites,
        };

        let repasse_ligado = ler("BIFROST_REPASSE")
            .map(|v| !matches!(v.trim(), "0" | "nao" | "não" | "false" | "off"))
            .unwrap_or(true);
        let repasse = if repasse_ligado {
            let p = ConfigRepasse::default();
            let ip_anunciado = match ler("BIFROST_REPASSE_IP") {
                Some(v) => Some(
                    v.trim()
                        .parse()
                        .map_err(|_| format!("BIFROST_REPASSE_IP inválido: {v:?}"))?,
                ),
                None => None,
            };
            let stun_repasse = stun
                .first()
                .map(|s| s.strip_prefix("stun:").unwrap_or(s).to_string());
            Some(ConfigRepasse {
                escuta: ler_num(&ler, "BIFROST_REPASSE_UDP", p.escuta)?,
                ip_anunciado,
                stun: stun_repasse,
                max_por_sala: ler_num(&ler, "BIFROST_REPASSE_MAX_SALA", p.max_por_sala)?,
                max_total: ler_num(&ler, "BIFROST_REPASSE_MAX", p.max_total)?,
                ..p
            })
        } else {
            None
        };

        Ok(Self {
            dev,
            escuta,
            chave,
            access,
            sinal,
            repasse,
        })
    }
}

#[cfg(test)]
mod testes {
    use super::*;
    use std::collections::HashMap;

    fn amb(pares: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let m: HashMap<String, String> = pares
            .iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect();
        move |k| m.get(k).cloned()
    }

    #[test]
    fn producao_exige_chave_e_access() {
        assert!(Config::do_ambiente(false, amb(&[])).is_err());
        let chave = "ab".repeat(32);
        assert!(Config::do_ambiente(false, amb(&[("BIFROST_CHAVE", &chave)])).is_err());
        let c = Config::do_ambiente(
            false,
            amb(&[
                ("BIFROST_CHAVE", &chave),
                ("BIFROST_ACCESS_TIME", "meutime"),
                ("BIFROST_ACCESS_AUD", "abc"),
            ]),
        )
        .unwrap();
        assert!(c.escuta.ip().is_loopback());
        assert!(c.repasse.is_some());
    }

    #[test]
    fn dev_so_em_loopback() {
        assert!(Config::do_ambiente(true, amb(&[])).is_ok());
        assert!(Config::do_ambiente(true, amb(&[("BIFROST_ESCUTA", "0.0.0.0:8090")])).is_err());
        assert!(Config::do_ambiente(true, amb(&[("BIFROST_STUN", "turn:x:3478")])).is_err());
    }
}
