//! A página de quem assiste (`web/` na raiz do repositório), embutida no binário.
//!
//! - `GET /` e `GET /sala/{id}`: a página (`index.html`).
//! - `GET /web/{arquivo}`: CSS, JS, logo, ícone e a fonte (Instrument Sans, OFL).
//!
//! Tudo vai com CSP restritiva (só arquivos da própria origem, nada inline, nada
//! externo), `Referrer-Policy: no-referrer` (o convite nunca vaza por Referer),
//! sem iframe, e `ETag` para o navegador revalidar barato.

use std::sync::OnceLock;

use axum::extract::Path;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use sha2::{Digest, Sha256};

/// Arquivos da página: (nome em `/web/`, tipo, conteúdo).
const ARQUIVOS: &[(&str, &str, &[u8])] = &[
    (
        "index.html",
        "text/html; charset=utf-8",
        include_bytes!("../../../web/index.html"),
    ),
    (
        "termos.html",
        "text/html; charset=utf-8",
        include_bytes!("../../../web/termos.html"),
    ),
    (
        "privacidade.html",
        "text/html; charset=utf-8",
        include_bytes!("../../../web/privacidade.html"),
    ),
    (
        "app.js",
        "text/javascript; charset=utf-8",
        include_bytes!("../../../web/app.js"),
    ),
    (
        "particulas.js",
        "text/javascript; charset=utf-8",
        include_bytes!("../../../web/particulas.js"),
    ),
    (
        "estilo.css",
        "text/css; charset=utf-8",
        include_bytes!("../../../web/estilo.css"),
    ),
    (
        "icone.svg",
        "image/svg+xml",
        include_bytes!("../../../web/icone.svg"),
    ),
    // Logo e ícone da aba (cópias de `assets/`).
    (
        "logo.png",
        "image/png",
        include_bytes!("../../../web/logo.png"),
    ),
    (
        "favicon.png",
        "image/png",
        include_bytes!("../../../web/favicon.png"),
    ),
    // Instrument Sans (OFL), servida daqui: nada de Google Fonts (CSP, privacidade).
    (
        "instrument-sans.woff2",
        "font/woff2",
        include_bytes!("../../../web/instrument-sans.woff2"),
    ),
    (
        "instrument-sans-OFL.txt",
        "text/plain; charset=utf-8",
        include_bytes!("../../../web/instrument-sans-OFL.txt"),
    ),
];

/// Política de conteúdo: só a própria origem; o WebSocket (`ws:`/`wss:` da mesma
/// origem) entra em `connect-src 'self'` (CSP nível 3).
pub const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
    img-src 'self' data:; font-src 'self'; connect-src 'self'; media-src 'self' blob:; \
    base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

/// Rotas da página (sem estado; entram no roteador do [`crate::sinal::Estado`]).
pub fn rotas<S: Clone + Send + Sync + 'static>() -> Router<S> {
    Router::new()
        .route("/", get(pagina))
        .route("/sala/{sala}", get(pagina_sala))
        .route("/termos", get(pagina_termos))
        .route("/privacidade", get(pagina_privacidade))
        .route("/baixar", get(baixar))
        .route("/web/{arquivo}", get(arquivo))
}

async fn pagina_termos(h: HeaderMap) -> Response {
    servir("termos.html", &h)
}

async fn pagina_privacidade(h: HeaderMap) -> Response {
    servir("privacidade.html", &h)
}

async fn baixar() -> Response {
    (
        StatusCode::FOUND,
        [
            (
                header::LOCATION,
                "https://github.com/clevim/bifrost/releases/latest",
            ),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
    )
        .into_response()
}

fn etags() -> &'static [String] {
    static E: OnceLock<Vec<String>> = OnceLock::new();
    E.get_or_init(|| {
        ARQUIVOS
            .iter()
            .map(|(_, _, c)| {
                let h = Sha256::digest(c);
                let hex: String = h[..12].iter().map(|b| format!("{b:02x}")).collect();
                format!("\"{hex}\"")
            })
            .collect()
    })
}

fn servir(nome: &str, pedido: &HeaderMap) -> Response {
    let Some(i) = ARQUIVOS.iter().position(|(n, _, _)| *n == nome) else {
        return (StatusCode::NOT_FOUND, "nada aqui").into_response();
    };
    let (_, tipo, conteudo) = ARQUIVOS[i];
    let etag = &etags()[i];
    let igual = pedido
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.split(',').any(|x| x.trim() == etag));
    let mut r = if igual {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        ([(header::CONTENT_TYPE, tipo)], conteudo).into_response()
    };
    let h = r.headers_mut();
    if let Ok(v) = HeaderValue::from_str(etag) {
        h.insert(header::ETAG, v);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        "cross-origin-opener-policy",
        HeaderValue::from_static("same-origin"),
    );
    h.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("same-origin"),
    );
    h.insert(
        "permissions-policy",
        HeaderValue::from_static("camera=(), microphone=(), geolocation=(), payment=(), usb=()"),
    );
    r
}

async fn pagina(h: HeaderMap) -> Response {
    servir("index.html", &h)
}

async fn pagina_sala(Path(sala): Path<String>, h: HeaderMap) -> Response {
    let ok = !sala.is_empty()
        && sala.len() <= 64
        && sala
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !ok {
        return (StatusCode::NOT_FOUND, "nada aqui").into_response();
    }
    // A página é a mesma; o JS lê a sala do caminho. Se a sala existe ou não, só a
    // entrada pelo WebSocket (com convite) diz.
    servir("index.html", &h)
}

async fn arquivo(Path(nome): Path<String>, h: HeaderMap) -> Response {
    if matches!(nome.as_str(), "index.html" | "termos.html" | "privacidade.html") {
        return (StatusCode::NOT_FOUND, "nada aqui").into_response();
    }
    servir(&nome, &h)
}
