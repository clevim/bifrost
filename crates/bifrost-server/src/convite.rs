//! Convites assinados.
//!
//! Formato: `base64url(json).base64url(hmac_sha256(chave, base64url(json)))`.
//! O JSON leva a sala, o papel, a expiração (segundos Unix) e um nonce aleatório.
//! A chave vem de `BIFROST_CHAVE` e nunca fica no código.

use std::time::{SystemTime, UNIX_EPOCH};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use bifrost_core::proto::Papel;
use hmac::{Hmac, KeyInit, Mac};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use subtle::ConstantTimeEq;

type HmacSha256 = Hmac<Sha256>;

/// Tamanho mínimo da chave do servidor, em bytes.
pub const CHAVE_MIN: usize = 32;
/// Tamanho máximo aceito para um convite (texto), para não gastar CPU com lixo.
pub const CONVITE_MAX: usize = 512;

/// Conteúdo assinado de um convite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DadosConvite {
    /// Sala.
    pub s: String,
    /// Papel.
    pub p: Papel,
    /// Expiração, em segundos Unix.
    pub e: u64,
    /// Nonce (deixa dois convites iguais com textos diferentes).
    pub n: String,
}

/// Por que um convite foi recusado (o motivo detalhado só vai para o log).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ErroConvite {
    #[error("convite mal formado")]
    MalFormado,
    #[error("assinatura inválida")]
    Assinatura,
    #[error("convite expirado")]
    Expirado,
    #[error("convite de outra sala")]
    OutraSala,
    #[error("convite de outro papel")]
    OutroPapel,
}

/// Chave HMAC do servidor.
#[derive(Clone)]
pub struct ChaveConvite {
    chave: Vec<u8>,
}

impl std::fmt::Debug for ChaveConvite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Nunca imprime a chave.
        f.write_str("ChaveConvite(..)")
    }
}

/// Segundos Unix de agora.
pub fn agora_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl ChaveConvite {
    /// Cria a partir dos bytes da chave; exige pelo menos [`CHAVE_MIN`] bytes.
    pub fn nova(chave: Vec<u8>) -> Result<Self, String> {
        if chave.len() < CHAVE_MIN {
            return Err(format!("a chave precisa de pelo menos {CHAVE_MIN} bytes"));
        }
        Ok(Self { chave })
    }

    /// Lê a chave em base64 (padrão ou url, com ou sem `=`) ou hexadecimal.
    pub fn de_texto(texto: &str) -> Result<Self, String> {
        let t = texto.trim();
        let bytes = decodificar_hex(t)
            .or_else(|| base64::engine::general_purpose::STANDARD.decode(t).ok())
            .or_else(|| URL_SAFE_NO_PAD.decode(t.trim_end_matches('=')).ok())
            .ok_or_else(|| "BIFROST_CHAVE não é base64 nem hexadecimal".to_string())?;
        Self::nova(bytes)
    }

    /// Gera uma chave aleatória (só para o modo dev).
    pub fn aleatoria() -> Self {
        let mut chave = vec![0u8; 32];
        rand::rng().fill_bytes(&mut chave);
        Self { chave }
    }

    fn mac(&self, dados: &[u8]) -> Vec<u8> {
        // `new_from_slice` só falha com chave de tamanho inválido, o que não existe em HMAC.
        let mut mac = match HmacSha256::new_from_slice(&self.chave) {
            Ok(m) => m,
            Err(_) => return Vec::new(),
        };
        mac.update(dados);
        mac.finalize().into_bytes().to_vec()
    }

    /// Gera um convite para `sala` e `papel` que expira em `expira` (segundos Unix).
    pub fn gerar(&self, sala: &str, papel: Papel, expira: u64) -> String {
        let mut nonce = [0u8; 9];
        rand::rng().fill_bytes(&mut nonce);
        let dados = DadosConvite {
            s: sala.to_string(),
            p: papel,
            e: expira,
            n: URL_SAFE_NO_PAD.encode(nonce),
        };
        // Serializar uma struct simples não falha.
        let json = serde_json::to_vec(&dados).unwrap_or_default();
        let corpo = URL_SAFE_NO_PAD.encode(json);
        let assinatura = URL_SAFE_NO_PAD.encode(self.mac(corpo.as_bytes()));
        format!("{corpo}.{assinatura}")
    }

    /// Confere assinatura (em tempo constante), sala, papel e expiração.
    pub fn verificar(
        &self,
        convite: &str,
        sala: &str,
        papel: Papel,
        agora: u64,
    ) -> Result<DadosConvite, ErroConvite> {
        if convite.len() > CONVITE_MAX {
            return Err(ErroConvite::MalFormado);
        }
        let (corpo, assinatura) = convite.split_once('.').ok_or(ErroConvite::MalFormado)?;
        let assinatura = URL_SAFE_NO_PAD
            .decode(assinatura)
            .map_err(|_| ErroConvite::MalFormado)?;
        let esperada = self.mac(corpo.as_bytes());
        // Comparação em tempo constante (o tamanho não é segredo: é sempre 32).
        let igual: bool = esperada.ct_eq(&assinatura).into();
        if esperada.is_empty() || !igual {
            return Err(ErroConvite::Assinatura);
        }
        // Só lê o conteúdo depois de saber que foi o servidor que assinou.
        let json = URL_SAFE_NO_PAD
            .decode(corpo)
            .map_err(|_| ErroConvite::MalFormado)?;
        let dados: DadosConvite =
            serde_json::from_slice(&json).map_err(|_| ErroConvite::MalFormado)?;
        if dados.e <= agora {
            return Err(ErroConvite::Expirado);
        }
        let mesma_sala: bool = dados.s.as_bytes().ct_eq(sala.as_bytes()).into();
        if !mesma_sala {
            return Err(ErroConvite::OutraSala);
        }
        if dados.p != papel {
            return Err(ErroConvite::OutroPapel);
        }
        Ok(dados)
    }
}

fn decodificar_hex(t: &str) -> Option<Vec<u8>> {
    if t.len() & 1 != 0 || t.is_empty() || !t.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..t.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&t[i..i + 2], 16).ok())
        .collect()
}

#[cfg(test)]
mod testes {
    use super::*;

    fn chave() -> ChaveConvite {
        ChaveConvite::nova(vec![7u8; 32]).unwrap()
    }

    #[test]
    fn valido_e_recusas() {
        let k = chave();
        let agora = 1_000;
        let c = k.gerar("sala1", Papel::Espectador, agora + 60);
        assert!(k.verificar(&c, "sala1", Papel::Espectador, agora).is_ok());
        assert_eq!(
            k.verificar(&c, "sala2", Papel::Espectador, agora),
            Err(ErroConvite::OutraSala)
        );
        assert_eq!(
            k.verificar(&c, "sala1", Papel::Emissor, agora),
            Err(ErroConvite::OutroPapel)
        );
        assert_eq!(
            k.verificar(&c, "sala1", Papel::Espectador, agora + 61),
            Err(ErroConvite::Expirado)
        );
        let outra = ChaveConvite::nova(vec![8u8; 32]).unwrap();
        assert_eq!(
            outra.verificar(&c, "sala1", Papel::Espectador, agora),
            Err(ErroConvite::Assinatura)
        );
        // Mexer em um caractere do corpo invalida a assinatura.
        let mut adulterado = c.clone().into_bytes();
        adulterado[3] = if adulterado[3] == b'A' { b'B' } else { b'A' };
        let adulterado = String::from_utf8(adulterado).unwrap();
        assert!(k
            .verificar(&adulterado, "sala1", Papel::Espectador, agora)
            .is_err());
        assert_eq!(
            k.verificar("lixo", "sala1", Papel::Espectador, agora),
            Err(ErroConvite::MalFormado)
        );
    }

    #[test]
    fn chave_curta_e_formatos() {
        assert!(ChaveConvite::nova(vec![1; 31]).is_err());
        assert!(ChaveConvite::de_texto(&"ab".repeat(32)).is_ok());
        let b64 = base64::engine::general_purpose::STANDARD.encode([3u8; 32]);
        assert!(ChaveConvite::de_texto(&b64).is_ok());
        assert!(ChaveConvite::de_texto("não é chave").is_err());
    }
}
