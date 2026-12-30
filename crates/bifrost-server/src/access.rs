//! Login pelo Cloudflare Access.
//!
//! O Cloudflare Access põe o header `Cf-Access-Jwt-Assertion` (JWT RS256) em
//! cada requisição que passa pelo túnel. Aqui conferimos assinatura (JWKS do
//! time em `https://<time>.cloudflareaccess.com/cdn-cgi/access/certs`), `aud`,
//! `iss` e `exp`.
//!
//! Tudo fica atrás de [`VerificadorAccess`] e [`FonteChaves`] para os testes
//! usarem chaves locais.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde::Deserialize;

/// Nome do header que o Cloudflare Access envia à origem.
pub const HEADER_JWT: &str = "cf-access-jwt-assertion";
/// Tamanho máximo aceito para o JWT.
pub const JWT_MAX: usize = 8 * 1024;
/// Tamanho máximo aceito para a resposta do JWKS.
const JWKS_MAX: usize = 64 * 1024;
/// Por quanto tempo o JWKS fica em cache.
const CACHE_JWKS: Duration = Duration::from_secs(3600);
/// Intervalo mínimo entre buscas forçadas (chave `kid` desconhecida).
const RECARGA_MIN: Duration = Duration::from_secs(60);

/// Quem fez login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identidade {
    /// `sub` do JWT.
    pub sujeito: String,
    /// E-mail, quando o Access manda.
    pub email: Option<String>,
}

/// Erros do login.
#[derive(Debug, thiserror::Error)]
pub enum ErroAccess {
    #[error("JWT inválido: {0}")]
    Invalido(String),
    #[error("chave do JWT desconhecida")]
    ChaveDesconhecida,
    #[error("não foi possível buscar o JWKS: {0}")]
    Jwks(String),
}

/// Valida o header do Access.
pub trait VerificadorAccess: Send + Sync {
    /// `jwt = None` (sem header) dá `Ok(None)`: pessoa anônima.
    /// Header presente e inválido dá erro.
    fn verificar<'a>(
        &'a self,
        jwt: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Option<Identidade>, ErroAccess>>;

    /// Modo dev (sem verificação de verdade).
    fn eh_dev(&self) -> bool {
        false
    }
}

/// Fonte das chaves públicas (JWKS).
pub trait FonteChaves: Send + Sync {
    fn buscar(&self) -> BoxFuture<'_, Result<JwkSet, ErroAccess>>;
}

/// Busca o JWKS do time por HTTPS.
pub struct FonteRemota {
    url: String,
    cliente: reqwest::Client,
}

impl FonteRemota {
    /// URL do JWKS para o time `time` (ex.: `meutime` em `meutime.cloudflareaccess.com`).
    pub fn do_time(time: &str) -> Result<Self, ErroAccess> {
        if time.is_empty() || !time.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return Err(ErroAccess::Jwks("nome do time inválido".into()));
        }
        let cliente = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| ErroAccess::Jwks(e.to_string()))?;
        Ok(Self {
            url: format!("https://{time}.cloudflareaccess.com/cdn-cgi/access/certs"),
            cliente,
        })
    }
}

impl FonteChaves for FonteRemota {
    fn buscar(&self) -> BoxFuture<'_, Result<JwkSet, ErroAccess>> {
        Box::pin(async move {
            let mut r = self
                .cliente
                .get(&self.url)
                .send()
                .await
                .map_err(|e| ErroAccess::Jwks(e.to_string()))?;
            if !r.status().is_success() {
                return Err(ErroAccess::Jwks(format!("status {}", r.status())));
            }
            // Lê em pedaços para não aceitar corpo gigante.
            let mut corpo = Vec::new();
            while let Some(pedaco) = r
                .chunk()
                .await
                .map_err(|e| ErroAccess::Jwks(e.to_string()))?
            {
                corpo.extend_from_slice(&pedaco);
                if corpo.len() > JWKS_MAX {
                    return Err(ErroAccess::Jwks("JWKS grande demais".into()));
                }
            }
            serde_json::from_slice(&corpo).map_err(|e| ErroAccess::Jwks(e.to_string()))
        })
    }
}

/// Chaves fixas (testes).
pub struct ChavesFixas(pub JwkSet);

impl FonteChaves for ChavesFixas {
    fn buscar(&self) -> BoxFuture<'_, Result<JwkSet, ErroAccess>> {
        let j = self.0.clone();
        Box::pin(async move { Ok(j) })
    }
}

#[derive(Debug, Deserialize)]
struct Reivindicacoes {
    sub: Option<String>,
    email: Option<String>,
}

struct Cache {
    chaves: Option<(Arc<JwkSet>, Instant)>,
    ultima_forcada: Option<Instant>,
}

/// Verificador de verdade: JWT RS256 contra o JWKS.
pub struct VerificadorJwks {
    validacao: Validation,
    fonte: Box<dyn FonteChaves>,
    cache: Mutex<Cache>,
}

impl VerificadorJwks {
    /// `emissor` é `https://<time>.cloudflareaccess.com`; `aud` é a tag de audiência da aplicação.
    pub fn novo(emissor: &str, aud: &str, fonte: Box<dyn FonteChaves>) -> Self {
        let mut v = Validation::new(Algorithm::RS256);
        v.algorithms = vec![Algorithm::RS256];
        v.set_audience(&[aud]);
        v.set_issuer(&[emissor]);
        v.set_required_spec_claims(&["exp", "aud", "iss"]);
        v.validate_exp = true;
        v.validate_nbf = true;
        v.leeway = 30;
        Self {
            validacao: v,
            fonte,
            cache: Mutex::new(Cache {
                chaves: None,
                ultima_forcada: None,
            }),
        }
    }

    /// Para o time `time` do Cloudflare Access.
    pub fn do_time(time: &str, aud: &str) -> Result<Self, ErroAccess> {
        let fonte = FonteRemota::do_time(time)?;
        Ok(Self::novo(
            &format!("https://{time}.cloudflareaccess.com"),
            aud,
            Box::new(fonte),
        ))
    }

    async fn chaves(&self, forcar: bool) -> Result<Arc<JwkSet>, ErroAccess> {
        {
            let mut c = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((k, quando)) = &c.chaves {
                let fresco = quando.elapsed() < CACHE_JWKS;
                if fresco && !forcar {
                    return Ok(k.clone());
                }
                // Evita que tokens com `kid` inventado façam a gente martelar o JWKS.
                if forcar && c.ultima_forcada.is_some_and(|t| t.elapsed() < RECARGA_MIN) {
                    return Ok(k.clone());
                }
            }
            if forcar {
                c.ultima_forcada = Some(Instant::now());
            }
        }
        let novas = Arc::new(self.fonte.buscar().await?);
        let mut c = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        c.chaves = Some((novas.clone(), Instant::now()));
        Ok(novas)
    }

    async fn validar(&self, jwt: &str) -> Result<Identidade, ErroAccess> {
        if jwt.len() > JWT_MAX {
            return Err(ErroAccess::Invalido("grande demais".into()));
        }
        let cab =
            jsonwebtoken::decode_header(jwt).map_err(|e| ErroAccess::Invalido(e.to_string()))?;
        if cab.alg != Algorithm::RS256 {
            return Err(ErroAccess::Invalido("algoritmo não é RS256".into()));
        }
        let kid = cab
            .kid
            .ok_or_else(|| ErroAccess::Invalido("sem kid".into()))?;
        let mut chaves = self.chaves(false).await?;
        if chaves.find(&kid).is_none() {
            // A Cloudflare pode ter girado as chaves.
            chaves = self.chaves(true).await?;
        }
        let jwk = chaves.find(&kid).ok_or(ErroAccess::ChaveDesconhecida)?;
        let chave = DecodingKey::from_jwk(jwk).map_err(|e| ErroAccess::Invalido(e.to_string()))?;
        let dados = jsonwebtoken::decode::<Reivindicacoes>(jwt, &chave, &self.validacao)
            .map_err(|e| ErroAccess::Invalido(e.to_string()))?;
        let r = dados.claims;
        let sujeito = r
            .sub
            .clone()
            .or_else(|| r.email.clone())
            .ok_or_else(|| ErroAccess::Invalido("sem sub".into()))?;
        Ok(Identidade {
            sujeito,
            email: r.email,
        })
    }
}

impl VerificadorAccess for VerificadorJwks {
    fn verificar<'a>(
        &'a self,
        jwt: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Option<Identidade>, ErroAccess>> {
        Box::pin(async move {
            match jwt {
                None => Ok(None),
                Some(t) => self.validar(t).await.map(Some),
            }
        })
    }
}

/// Modo dev: não verifica nada e trata todo mundo como logado.
/// Só pode ser usado com o servidor escutando em 127.0.0.1.
pub struct SemVerificacao;

impl VerificadorAccess for SemVerificacao {
    fn verificar<'a>(
        &'a self,
        _jwt: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Option<Identidade>, ErroAccess>> {
        Box::pin(async move {
            Ok(Some(Identidade {
                sujeito: "dev".into(),
                email: None,
            }))
        })
    }

    fn eh_dev(&self) -> bool {
        true
    }
}
