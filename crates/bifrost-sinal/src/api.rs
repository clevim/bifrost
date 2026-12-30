//! API HTTP das salas no `bifrost-server` (rotas protegidas pelo Cloudflare Access).
//!
//! Fluxo: [`Api::criar_sala`] → (convite de emissor para o [`Emissor`](crate::Emissor),
//! convite de espectador para o link) → [`Api::link_espectador`] → quem assiste abre o
//! link no navegador. [`Api::gerar_convite`] faz convites novos (outra validade) e
//! [`Api::encerrar_sala`] derruba todos e invalida os convites.

use std::time::Duration;

use bifrost_core::proto::Papel;
use serde::{Deserialize, Serialize};

use crate::{instalar_cripto, Conexao, ErroSinal};

/// Resposta de `POST /api/salas` (mesmo JSON de `bifrost_server::sinal::SalaCriada`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SalaCriada {
    pub sala: String,
    pub convite_emissor: String,
    pub convite_espectador: String,
    /// Expiração dos convites (segundos Unix).
    pub expira: u64,
}

/// Resposta de `POST /api/salas/{sala}/convites`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConviteGerado {
    pub convite: String,
    pub expira: u64,
}

#[derive(Serialize)]
struct PedidoConvite {
    papel: Papel,
    validade_s: Option<u64>,
}

/// Cliente da API.
#[derive(Debug, Clone)]
pub struct Api {
    con: Conexao,
    http: reqwest::Client,
}

impl Api {
    pub fn nova(con: Conexao) -> Result<Self, ErroSinal> {
        instalar_cripto();
        let mut cab = reqwest::header::HeaderMap::new();
        for (k, v) in &con.cabecalhos {
            let nome = reqwest::header::HeaderName::from_bytes(k.as_bytes())
                .map_err(|_| ErroSinal::Cabecalho(k.clone()))?;
            let mut valor = reqwest::header::HeaderValue::from_str(v)
                .map_err(|_| ErroSinal::Cabecalho(k.clone()))?;
            valor.set_sensitive(true);
            cab.insert(nome, valor);
        }
        let http = reqwest::Client::builder()
            .default_headers(cab)
            .timeout(Duration::from_secs(15))
            .connect_timeout(Duration::from_secs(10))
            // O Access responde 302 para a tela de login quando o token falta; seguir
            // o redirecionamento só esconderia o erro.
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        // Confere o endereço já.
        con.url_http("/")?;
        Ok(Self { con, http })
    }

    async fn ler<T: for<'de> Deserialize<'de>>(r: reqwest::Response) -> Result<T, ErroSinal> {
        let status = r.status();
        if !status.is_success() {
            let corpo: String = r
                .text()
                .await
                .unwrap_or_default()
                .chars()
                .take(300)
                .collect();
            return Err(ErroSinal::Status {
                status: status.as_u16(),
                corpo,
            });
        }
        Ok(r.json().await?)
    }

    /// Cria uma sala; devolve os convites (emissor e espectador).
    pub async fn criar_sala(&self) -> Result<SalaCriada, ErroSinal> {
        let r = self
            .http
            .post(self.con.url_http("/api/salas")?)
            .json(&serde_json::json!({}))
            .send()
            .await?;
        Self::ler(r).await
    }

    /// Convite novo para a sala (só o dono). `validade_s` é limitada pelo servidor.
    pub async fn gerar_convite(
        &self,
        sala: &str,
        papel: Papel,
        validade_s: Option<u64>,
    ) -> Result<ConviteGerado, ErroSinal> {
        validar_sala(sala)?;
        let r = self
            .http
            .post(self.con.url_http(&format!("/api/salas/{sala}/convites"))?)
            .json(&PedidoConvite { papel, validade_s })
            .send()
            .await?;
        Self::ler(r).await
    }

    /// Encerra a sala: derruba todos e invalida os convites.
    pub async fn encerrar_sala(&self, sala: &str) -> Result<(), ErroSinal> {
        validar_sala(sala)?;
        let r = self
            .http
            .delete(self.con.url_http(&format!("/api/salas/{sala}"))?)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .send()
            .await?;
        let status = r.status();
        if status.is_success() {
            Ok(())
        } else {
            Err(ErroSinal::Status {
                status: status.as_u16(),
                corpo: r
                    .text()
                    .await
                    .unwrap_or_default()
                    .chars()
                    .take(300)
                    .collect(),
            })
        }
    }

    /// Link de quem assiste: `https://host/sala/{sala}#c={convite}`. O convite vai no
    /// fragmento (`#`), que o navegador nunca manda ao servidor (não aparece em log de
    /// túnel nem de proxy). A página também aceita `?c=`.
    pub fn link_espectador(&self, sala: &str, convite: &str) -> Result<String, ErroSinal> {
        validar_sala(sala)?;
        Ok(format!(
            "{}#c={convite}",
            self.con.url_http(&format!("/sala/{sala}"))?
        ))
    }
}

/// O id da sala vai no caminho da URL: só os caracteres que o servidor gera.
fn validar_sala(sala: &str) -> Result<(), ErroSinal> {
    let ok = !sala.is_empty()
        && sala.len() <= 64
        && sala
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if ok {
        Ok(())
    } else {
        Err(ErroSinal::Endereco(format!("sala inválida: {sala:?}")))
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn link() {
        let api = Api::nova(Conexao::nova("https://b.exemplo.com")).unwrap();
        assert_eq!(
            api.link_espectador("abc_D-1", "x.y").unwrap(),
            "https://b.exemplo.com/sala/abc_D-1#c=x.y"
        );
        assert!(api.link_espectador("../x", "c").is_err());
    }
}
