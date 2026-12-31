//! Verificação e download de novas versões a partir dos GitHub Releases.

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;

/// Limite de segurança para um arquivo de atualização (300 MB).
const MAX_BYTES_ATIVO: u64 = 300 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct AtivoRelease {
    pub nome: String,
    pub url: String,
    pub tamanho: u64,
}

#[derive(Debug, Clone)]
pub struct ReleaseInfo {
    pub versao: String,
    pub url_pagina: String,
    pub ativos: Vec<AtivoRelease>,
}

#[derive(Deserialize)]
struct GhRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

fn analisar_semver(v: &str) -> Option<(u64, u64, u64)> {
    let limpa = v.trim().strip_prefix('v').unwrap_or(v.trim());
    let base = limpa.split(['-', '+']).next()?;
    let mut partes = base.split('.');
    let maior = partes.next()?.parse::<u64>().ok()?;
    let menor = partes.next()?.parse::<u64>().ok()?;
    let correcao = partes.next().unwrap_or("0").parse::<u64>().ok()?;
    if partes.next().is_some() {
        return None;
    }
    Some((maior, menor, correcao))
}

/// Devolve `true` se `nova` for estritamente maior que `atual` (ex.: `v0.2.5` > `0.2.4`).
pub fn versao_maior(nova: &str, atual: &str) -> bool {
    match (analisar_semver(nova), analisar_semver(atual)) {
        (Some(n), Some(a)) => n > a,
        _ => false,
    }
}

/// Confere que a URL aponta para um host oficial do GitHub por HTTPS.
pub fn url_github_valida(url: &str) -> bool {
    let Some(resto) = url.strip_prefix("https://") else {
        return false;
    };
    let host = resto
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    host == "github.com"
        || host == "api.github.com"
        || host.ends_with(".github.com")
        || host.ends_with(".githubusercontent.com")
}

/// Consulta `releases/latest` no GitHub e devolve a release se ela for mais nova que
/// `versao_atual`. Ignora drafts e prereleases (como a tag `dev`).
pub async fn verificar_release(
    repo: &str,
    versao_atual: &str,
) -> Result<Option<ReleaseInfo>, String> {
    crate::instalar_cripto();
    let cliente = reqwest::Client::builder()
        .user_agent(format!("bifrost/{versao_atual}"))
        .timeout(Duration::from_secs(12))
        .build()
        .map_err(|e| format!("cliente HTTP: {e}"))?;
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let resp = cliente
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
        .map_err(|e| format!("rede ao checar atualização: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("GitHub respondeu {}", resp.status()));
    }
    let rel: GhRelease = resp
        .json()
        .await
        .map_err(|e| format!("resposta inválida do GitHub: {e}"))?;
    if rel.draft || rel.prerelease {
        return Ok(None);
    }
    let versao = rel
        .tag_name
        .trim()
        .strip_prefix('v')
        .unwrap_or(rel.tag_name.trim())
        .to_string();
    if !versao_maior(&versao, versao_atual) {
        return Ok(None);
    }
    if !url_github_valida(&rel.html_url) {
        return Err("endereço da release fora do GitHub".into());
    }
    let ativos = rel
        .assets
        .into_iter()
        .filter(|a| url_github_valida(&a.browser_download_url))
        .map(|a| AtivoRelease {
            nome: a.name,
            url: a.browser_download_url,
            tamanho: a.size,
        })
        .collect();
    Ok(Some(ReleaseInfo {
        versao,
        url_pagina: rel.html_url,
        ativos,
    }))
}

/// Baixa um ativo da release para `destino` (gravando em `.part` e renomeando ao final).
pub async fn baixar_ativo(url: &str, destino: &Path, versao_atual: &str) -> Result<u64, String> {
    if !url_github_valida(url) {
        return Err("endereço de download fora do GitHub".into());
    }
    crate::instalar_cripto();
    let cliente = reqwest::Client::builder()
        .user_agent(format!("bifrost/{versao_atual}"))
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|e| format!("cliente HTTP: {e}"))?;
    let mut resp = cliente
        .get(url)
        .send()
        .await
        .map_err(|e| format!("falha ao baixar atualização: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("download respondeu {}", resp.status()));
    }
    if !url_github_valida(resp.url().as_str()) {
        return Err("redirecionamento fora do GitHub".into());
    }
    let parcial = destino.with_extension("part");
    let mut arq = std::fs::File::create(&parcial)
        .map_err(|e| format!("não deu para criar o arquivo temporário: {e}"))?;
    let mut total: u64 = 0;
    while let Some(pedaco) = resp
        .chunk()
        .await
        .map_err(|e| format!("download interrompido: {e}"))?
    {
        total = total.saturating_add(pedaco.len() as u64);
        if total > MAX_BYTES_ATIVO {
            drop(arq);
            let _ = std::fs::remove_file(&parcial);
            return Err("arquivo de atualização maior do que o esperado".into());
        }
        if let Err(e) = arq.write_all(&pedaco) {
            drop(arq);
            let _ = std::fs::remove_file(&parcial);
            return Err(format!("falha ao gravar atualização: {e}"));
        }
    }
    arq.flush()
        .map_err(|e| format!("falha ao finalizar gravação: {e}"))?;
    drop(arq);
    std::fs::rename(&parcial, destino)
        .map_err(|e| format!("não deu para mover o arquivo baixado: {e}"))?;
    Ok(total)
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn compara_versoes() {
        assert!(versao_maior("v0.2.5", "0.2.4"));
        assert!(versao_maior("0.3.0", "0.2.9"));
        assert!(versao_maior("1.0.0", "0.9.9"));
        assert!(!versao_maior("v0.2.4", "0.2.4"));
        assert!(!versao_maior("0.2.3", "0.2.4"));
        assert!(!versao_maior("dev", "0.2.4"));
    }

    #[test]
    fn valida_hosts_github() {
        assert!(url_github_valida(
            "https://github.com/clevim/bifrost/releases/tag/v0.2.5"
        ));
        assert!(url_github_valida(
            "https://objects.githubusercontent.com/github-production-release-asset/123"
        ));
        assert!(!url_github_valida("http://github.com/clevim/bifrost"));
        assert!(!url_github_valida("https://evil.example/github.com"));
    }
}
