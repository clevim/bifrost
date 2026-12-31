//! Entende o que a pessoa cola na tela de entrada: o link de quem assiste
//! (`https://host/sala/{sala}#c={convite}`, ou com `?c=`) ou só o convite.
//!
//! O convite é `base64url(json).base64url(hmac)`; o JSON (`{"s":sala,"p":papel,"e":expira}`)
//! dá para ler sem a chave do servidor, então dá para saber a sala e o papel antes de
//! conectar. Quem confere a assinatura é o servidor.

use serde::Deserialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PapelConvite {
    Emissor,
    Espectador,
}

#[derive(Clone, PartialEq, Eq)]
pub struct Convite {
    /// `https://host` quando veio um link.
    pub base: Option<String>,
    pub sala: String,
    pub convite: String,
    /// Convite de emissor opcional que acompanha o link (`#c=<espectador>&e=<emissor>`),
    /// permitindo entrar direto com permissão para transmitir juntos.
    pub convite_emissor: Option<String>,
    pub papel: PapelConvite,
    pub expira: Option<u64>,
}

impl std::fmt::Debug for Convite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Convite")
            .field("base", &self.base)
            .field("sala", &self.sala)
            .field("papel", &self.papel)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ErroConvite {
    #[error("Cole o link que você recebeu, ou só o convite.")]
    Vazio,
    #[error("Isso não parece um convite do Bifröst.")]
    Invalido,
    #[error("O link aponta para uma sala, mas o convite não é dela.")]
    OutraSala,
}

#[derive(Deserialize)]
struct Dados {
    s: String,
    p: PapelConvite,
    #[serde(default)]
    e: Option<u64>,
}

pub fn entender(texto: &str) -> Result<Convite, ErroConvite> {
    let t = texto.trim();
    if t.is_empty() {
        return Err(ErroConvite::Vazio);
    }
    if let Some((esquema, resto)) = t.split_once("://") {
        if esquema.eq_ignore_ascii_case("bifrost") {
            return entender_deep_link(resto);
        }
        if !esquema.eq_ignore_ascii_case("https") && !esquema.eq_ignore_ascii_case("http") {
            return Err(ErroConvite::Invalido);
        }
        let esquema = esquema.to_ascii_lowercase();
        let fim_host = resto.find(['/', '?', '#']).unwrap_or(resto.len());
        let host = &resto[..fim_host];
        if host.is_empty() {
            return Err(ErroConvite::Invalido);
        }
        let caminho = &resto[fim_host..];
        let convite = parametro(caminho, "c").ok_or(ErroConvite::Invalido)?;
        let mut c = ler_convite(&convite)?;
        if let Some(em) = parametro(caminho, "e") {
            if let Ok(ce) = ler_convite(&em) {
                if ce.papel == PapelConvite::Emissor && ce.sala == c.sala {
                    c.convite_emissor = Some(ce.convite);
                }
            }
        }
        let sala_link = caminho
            .split(['?', '#'])
            .next()
            .and_then(|p| p.strip_prefix("/sala/"))
            .map(|s| s.trim_end_matches('/'));
        if let Some(s) = sala_link.filter(|s| !s.is_empty()) {
            if s != c.sala {
                return Err(ErroConvite::OutraSala);
            }
        }
        c.base = Some(format!("{esquema}://{host}"));
        return Ok(c);
    }
    ler_convite(t)
}

/// Entende links do protocolo próprio:
/// - `bifrost://entrar?url=https%3A%2F%2Fhost%2Fsala%2Fabc%23c%3D...`
/// - `bifrost://sala/{sala}#c={convite}` (ou `?c={convite}&s=https%3A%2F%2Fhost`)
fn entender_deep_link(resto: &str) -> Result<Convite, ErroConvite> {
    if let Some(url) = parametro(resto, "url") {
        let decodificada = decodificar_url(&url);
        // Só aceita http/https dentro de `url=` para evitar recursão.
        if decodificada.starts_with("https://") || decodificada.starts_with("http://") {
            return entender(&decodificada);
        }
        return Err(ErroConvite::Invalido);
    }
    let convite = parametro(resto, "c").ok_or(ErroConvite::Invalido)?;
    let mut c = ler_convite(&decodificar_url(&convite))?;
    if let Some(em) = parametro(resto, "e") {
        if let Ok(ce) = ler_convite(&decodificar_url(&em)) {
            if ce.papel == PapelConvite::Emissor && ce.sala == c.sala {
                c.convite_emissor = Some(ce.convite);
            }
        }
    }
    let caminho = resto.split(['?', '#']).next().unwrap_or("");
    let sala_link = caminho
        .strip_prefix("sala/")
        .or_else(|| caminho.strip_prefix("/sala/"))
        .map(|s| s.trim_end_matches('/'));
    if let Some(s) = sala_link.filter(|s| !s.is_empty()) {
        if s != c.sala {
            return Err(ErroConvite::OutraSala);
        }
    }
    if let Some(srv) = parametro(resto, "s") {
        let srv = decodificar_url(&srv);
        if srv.starts_with("https://") || srv.starts_with("http://") {
            c.base = Some(srv.trim_end_matches('/').to_string());
        }
    }
    Ok(c)
}

/// Decodificação simples de percent-encoding (`%XX`).
fn decodificar_url(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let hex = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    };
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `<chave>=` no fragmento ou na consulta.
fn parametro(caminho: &str, chave: &str) -> Option<String> {
    let prefixo = format!("{chave}=");
    let partes = caminho.split_once('#').map(|(_, f)| f).into_iter().chain(
        caminho
            .split_once('?')
            .map(|(_, q)| q.split('#').next().unwrap_or("")),
    );
    for parte in partes {
        for par in parte.split('&') {
            if let Some(v) = par.strip_prefix(&prefixo) {
                if !v.is_empty() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

fn ler_convite(c: &str) -> Result<Convite, ErroConvite> {
    if c.len() > 512
        || !c
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(ErroConvite::Invalido);
    }
    let (corpo, assinatura) = c.split_once('.').ok_or(ErroConvite::Invalido)?;
    if assinatura.is_empty() {
        return Err(ErroConvite::Invalido);
    }
    let json = base64url(corpo).ok_or(ErroConvite::Invalido)?;
    let d: Dados = serde_json::from_slice(&json).map_err(|_| ErroConvite::Invalido)?;
    let sala_ok = !d.s.is_empty()
        && d.s.len() <= 64
        && d.s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !sala_ok {
        return Err(ErroConvite::Invalido);
    }
    Ok(Convite {
        base: None,
        sala: d.s,
        convite: c.to_string(),
        convite_emissor: None,
        papel: d.p,
        expira: d.e,
    })
}

/// base64url sem preenchimento.
fn base64url(s: &str) -> Option<Vec<u8>> {
    let valor = |b: u8| -> Option<u32> {
        Some(match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        } as u32)
    };
    let bytes = s.trim_end_matches('=').as_bytes();
    if bytes.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for bloco in bytes.chunks(4) {
        let mut acc = 0u32;
        for (i, &b) in bloco.iter().enumerate() {
            acc |= valor(b)? << (18 - 6 * i);
        }
        let n = bloco.len() * 6 / 8;
        out.extend_from_slice(&acc.to_be_bytes()[1..1 + n]);
    }
    Some(out)
}

#[cfg(test)]
mod testes {
    use super::*;

    fn codificar(b: &[u8]) -> String {
        const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut s = String::new();
        for c in b.chunks(3) {
            let mut v = [0u8; 3];
            v[..c.len()].copy_from_slice(c);
            let n = u32::from_be_bytes([0, v[0], v[1], v[2]]);
            for i in 0..=c.len() {
                s.push(A[((n >> (18 - 6 * i)) & 63) as usize] as char);
            }
        }
        s
    }

    fn convite(sala: &str, papel: &str) -> String {
        let json = format!(r#"{{"s":"{sala}","p":"{papel}","e":1700000000,"n":"abc"}}"#);
        format!(
            "{}.{}",
            codificar(json.as_bytes()),
            codificar(b"assinatura-falsa")
        )
    }

    #[test]
    fn so_o_convite() {
        let c = entender(&convite("Sala_1", "espectador")).unwrap();
        assert_eq!(c.sala, "Sala_1");
        assert_eq!(c.papel, PapelConvite::Espectador);
        assert_eq!(c.expira, Some(1_700_000_000));
        assert_eq!(c.base, None);
    }

    #[test]
    fn link_com_fragmento_e_consulta() {
        let cv = convite("abc", "espectador");
        let c = entender(&format!("  https://b.exemplo.com/sala/abc#c={cv}\n")).unwrap();
        assert_eq!(c.base.as_deref(), Some("https://b.exemplo.com"));
        assert_eq!(c.convite, cv);
        let c = entender(&format!("http://127.0.0.1:8090/sala/abc?c={cv}")).unwrap();
        assert_eq!(c.base.as_deref(), Some("http://127.0.0.1:8090"));
        let c = entender(&format!("https://b.exemplo.com/?x=1&c={cv}")).unwrap();
        assert_eq!(c.sala, "abc");
    }

    #[test]
    fn recusas() {
        assert_eq!(entender("  "), Err(ErroConvite::Vazio));
        assert_eq!(entender("oi tudo bem"), Err(ErroConvite::Invalido));
        assert_eq!(entender("ftp://x/sala/a#c=a.b"), Err(ErroConvite::Invalido));
        let cv = convite("abc", "espectador");
        assert_eq!(
            entender(&format!("https://b.exemplo.com/sala/outra#c={cv}")),
            Err(ErroConvite::OutraSala)
        );
        assert_eq!(
            entender(&convite("../x", "espectador")),
            Err(ErroConvite::Invalido)
        );
        assert!(!format!("{:?}", entender(&cv).unwrap()).contains(&cv));
    }

    #[test]
    fn deep_link_bifrost() {
        let cv = convite("abc", "espectador");
        let link = format!("bifrost://entrar?url=https%3A%2F%2Ffrost.clevs.dev.br%2Fsala%2Fabc%23c%3D{cv}");
        let c = entender(&link).unwrap();
        assert_eq!(c.base.as_deref(), Some("https://frost.clevs.dev.br"));
        assert_eq!(c.sala, "abc");
        assert_eq!(c.convite, cv);

        let direto = format!("bifrost://sala/abc#c={cv}");
        let c2 = entender(&direto).unwrap();
        assert_eq!(c2.sala, "abc");
        assert_eq!(c2.convite, cv);
        assert_eq!(c2.base, None);

        let em = convite("abc", "emissor");
        let juntos = format!(
            "bifrost://entrar?url=https%3A%2F%2Ffrost.clevs.dev.br%2Fsala%2Fabc%23c%3D{cv}%26e%3D{em}"
        );
        let c3 = entender(&juntos).unwrap();
        assert_eq!(c3.papel, PapelConvite::Espectador);
        assert_eq!(c3.convite, cv);
        assert_eq!(c3.convite_emissor.as_deref(), Some(em.as_str()));

        assert_eq!(
            entender("bifrost://entrar?url=bifrost://entrar?url=x"),
            Err(ErroConvite::Invalido)
        );
    }

    #[test]
    fn base64_tamanhos() {
        for n in 0..10 {
            let v: Vec<u8> = (0..n).map(|i| (i as u8).wrapping_mul(37)).collect();
            assert_eq!(base64url(&codificar(&v)).unwrap(), v);
        }
    }
}
