//! A página de quem assiste: servida em `/` e `/sala/{id}`, com CSP e sem nada externo.

mod comum;

use std::sync::Arc;

use bifrost_server::access::SemVerificacao;
use bifrost_server::config::ConfigSinal;
use comum::Servidor;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn get(addr: std::net::SocketAddr, caminho: &str, extra: &str) -> (u16, String, String) {
    let mut c = tokio::net::TcpStream::connect(addr).await.unwrap();
    let pedido =
        format!("GET {caminho} HTTP/1.1\r\nHost: {addr}\r\n{extra}Connection: close\r\n\r\n");
    c.write_all(pedido.as_bytes()).await.unwrap();
    let mut tudo = Vec::new();
    c.read_to_end(&mut tudo).await.unwrap();
    let tudo = String::from_utf8_lossy(&tudo).to_string();
    let (cab, corpo) = tudo.split_once("\r\n\r\n").unwrap_or((&tudo, ""));
    let status = cab
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    (status, cab.to_ascii_lowercase(), corpo.to_string())
}

#[tokio::test]
async fn pagina_servida_com_csp() {
    let s = Servidor::subir(ConfigSinal::default(), Arc::new(SemVerificacao), None).await;
    let a = s.addr;

    for caminho in ["/", "/sala/AbC_d-9"] {
        let (st, cab, corpo) = get(a, caminho, "").await;
        assert_eq!(st, 200, "{caminho}");
        assert!(cab.contains("content-type: text/html"), "{cab}");
        assert!(cab.contains("content-security-policy: default-src 'none'; script-src 'self'"));
        assert!(cab.contains("referrer-policy: no-referrer"));
        assert!(cab.contains("x-frame-options: deny"));
        assert!(corpo.contains("<canvas id=\"fundo\""));
        // Nada externo e nada inline: os scripts são arquivos da própria origem.
        assert!(!corpo.contains("http://") && !corpo.contains("https://"));
        assert!(!corpo.contains("<script>"), "script inline");
        assert!(!corpo.contains("style=\""), "estilo inline");
    }

    let (st, cab, js) = get(a, "/web/app.js", "").await;
    assert_eq!(st, 200);
    assert!(cab.contains("content-type: text/javascript"));
    assert!(js.contains("RTCPeerConnection") && js.contains("\"entrar\""));
    let (_, _, part) = get(a, "/web/particulas.js", "").await;
    assert!(part.contains("const CORES"));
    let (_, _, css) = get(a, "/web/estilo.css", "").await;
    assert!(css.starts_with("/*") && css.contains(":root"));
    // Identidade: logo, ícone da aba e a fonte servida daqui (a CSP deixa a fonte
    // da própria origem e nada de fora).
    for (arquivo, tipo) in [
        ("/web/logo.png", "image/png"),
        ("/web/favicon.png", "image/png"),
        ("/web/instrument-sans.woff2", "font/woff2"),
        ("/web/instrument-sans-OFL.txt", "text/plain"),
    ] {
        let (st, cab, _) = get(a, arquivo, "").await;
        assert_eq!(st, 200, "{arquivo}");
        assert!(
            cab.contains(&format!("content-type: {tipo}")),
            "{arquivo}: {cab}"
        );
        assert!(cab.contains("font-src 'self'"));
    }
    let (_, _, html) = get(a, "/", "").await;
    assert!(html.contains("/web/logo") && html.contains("/web/favicon.png"));
    let (_, _, css) = get(a, "/web/estilo.css", "").await;
    assert!(css.contains("url(\"/web/instrument-sans.woff2\")"));
    assert!(!css.contains("googleapis"));

    let (st, cab, _) = get(a, "/web/icone.svg", "").await;
    assert_eq!(st, 200);
    assert!(cab.contains("image/svg+xml"));

    // ETag: o navegador revalida e recebe 304.
    let etag = cab
        .lines()
        .find_map(|l| l.strip_prefix("etag: "))
        .unwrap()
        .to_string();
    let (st, _, corpo) = get(a, "/web/icone.svg", &format!("If-None-Match: {etag}\r\n")).await;
    assert_eq!(st, 304);
    assert!(corpo.is_empty());

    // Páginas institucionais (Termos e Privacidade) para verificação do app no Discord.
    for doc in ["/termos", "/privacidade"] {
        let (st, cab, corpo) = get(a, doc, "").await;
        assert_eq!(st, 200, "{doc}");
        assert!(cab.contains("content-type: text/html"), "{doc}: {cab}");
        assert!(!corpo.contains("http://") && !corpo.contains("https://"));
    }

    // Caminhos estranhos não servem nada.
    for ruim in [
        "/web/../Cargo.toml",
        "/web/nada.js",
        "/web/index.html",
        "/web/termos.html",
        "/web/privacidade.html",
        "/sala/a.b",
        "/sala/",
    ] {
        let (st, _, _) = get(a, ruim, "").await;
        assert_eq!(st, 404, "{ruim}");
    }
    s.parar().await;
}
