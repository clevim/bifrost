//! Login pelo Cloudflare Access com chaves RSA locais (sem rede).

mod comum;

use std::sync::{Arc, OnceLock};

use aws_lc_rs::encoding::AsDer;
use aws_lc_rs::rsa::{KeyPair, KeySize, PublicKeyComponents};
use aws_lc_rs::signature::KeyPair as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use bifrost_core::proto::{DoServidor, Papel};
use bifrost_server::access::{ChavesFixas, VerificadorAccess, VerificadorJwks, HEADER_JWT};
use bifrost_server::config::ConfigSinal;
use bifrost_server::convite::agora_unix;
use bifrost_server::sinal::{ConviteGerado, SalaCriada};
use comum::{entrar, entrar_msg, Cliente, Servidor};
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{Algorithm, EncodingKey, Header};
use serde_json::json;

const EMISSOR_JWT: &str = "https://meutime.cloudflareaccess.com";
const AUD: &str = "aud-do-bifrost";

struct Chave {
    pem: String,
    n: String,
    e: String,
}

/// Gera um par RSA 2048 local uma vez por binário de teste.
fn chave(qual: usize) -> &'static Chave {
    static CHAVES: OnceLock<Vec<Chave>> = OnceLock::new();
    &CHAVES.get_or_init(|| {
        (0..2)
            .map(|_| {
                let kp = KeyPair::generate(KeySize::Rsa2048).unwrap();
                let der = AsDer::<aws_lc_rs::encoding::Pkcs8V1Der>::as_der(&kp).unwrap();
                let b64 = STANDARD.encode(der.as_ref());
                let linhas: Vec<&str> = b64
                    .as_bytes()
                    .chunks(64)
                    .map(|c| std::str::from_utf8(c).unwrap())
                    .collect();
                let pem = format!(
                    "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
                    linhas.join("\n")
                );
                let comp = PublicKeyComponents::<Vec<u8>>::from(kp.public_key());
                Chave {
                    pem,
                    n: URL_SAFE_NO_PAD.encode(&comp.n),
                    e: URL_SAFE_NO_PAD.encode(&comp.e),
                }
            })
            .collect()
    })[qual]
}

fn jwks() -> JwkSet {
    let k = chave(0);
    serde_json::from_value(json!({
        "keys": [{ "kty": "RSA", "kid": "k1", "alg": "RS256", "use": "sig", "n": k.n, "e": k.e }]
    }))
    .unwrap()
}

fn verificador() -> VerificadorJwks {
    VerificadorJwks::novo(EMISSOR_JWT, AUD, Box::new(ChavesFixas(jwks())))
}

fn assinar(qual: usize, kid: Option<&str>, reivind: serde_json::Value) -> String {
    let mut h = Header::new(Algorithm::RS256);
    h.kid = kid.map(str::to_string);
    let k = EncodingKey::from_rsa_pem(chave(qual).pem.as_bytes()).unwrap();
    jsonwebtoken::encode(&h, &reivind, &k).unwrap()
}

fn reivind(aud: &str, exp: u64) -> serde_json::Value {
    json!({
        "aud": [aud],
        "email": "clevs@example.com",
        "exp": exp,
        "iat": agora_unix(),
        "iss": EMISSOR_JWT,
        "sub": "usuario-1",
    })
}

#[tokio::test]
async fn jwt_valido_e_recusas() {
    let v = verificador();
    let futuro = agora_unix() + 600;

    let ok = assinar(0, Some("k1"), reivind(AUD, futuro));
    let id = v.verificar(Some(&ok)).await.unwrap().unwrap();
    assert_eq!(id.sujeito, "usuario-1");
    assert_eq!(id.email.as_deref(), Some("clevs@example.com"));

    // Sem header: anônimo.
    assert!(v.verificar(None).await.unwrap().is_none());

    let ruins = [
        (
            "aud errado",
            assinar(0, Some("k1"), reivind("outra", futuro)),
        ),
        (
            "expirado",
            assinar(0, Some("k1"), reivind(AUD, agora_unix() - 120)),
        ),
        ("outra chave", assinar(1, Some("k1"), reivind(AUD, futuro))),
        (
            "kid desconhecido",
            assinar(0, Some("k9"), reivind(AUD, futuro)),
        ),
        ("sem kid", assinar(0, None, reivind(AUD, futuro))),
        ("lixo", "a.b.c".to_string()),
    ];
    for (nome, t) in ruins {
        assert!(v.verificar(Some(&t)).await.is_err(), "aceitou: {nome}");
    }

    // HS256 assinado com a "chave pública" (ataque clássico de confusão de algoritmo).
    let mut h = Header::new(Algorithm::HS256);
    h.kid = Some("k1".into());
    let hs = jsonwebtoken::encode(
        &h,
        &reivind(AUD, futuro),
        &EncodingKey::from_secret(chave(0).n.as_bytes()),
    )
    .unwrap();
    assert!(v.verificar(Some(&hs)).await.is_err());

    // Emissor (iss) errado.
    let mut r = reivind(AUD, futuro);
    r["iss"] = json!("https://outro.cloudflareaccess.com");
    assert!(v.verificar(Some(&assinar(0, Some("k1"), r))).await.is_err());
}

#[tokio::test]
async fn api_e_websocket_com_access() {
    let s = Servidor::subir(ConfigSinal::default(), Arc::new(verificador()), None).await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let jwt = assinar(0, Some("k1"), reivind(AUD, agora_unix() + 600));

    // Sem login: 401.
    let r = http
        .post(format!("http://{}/api/salas", s.addr))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    // Login inválido: 401.
    let r = http
        .post(format!("http://{}/api/salas", s.addr))
        .header(HEADER_JWT, "a.b.c")
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    // Sem JSON (proteção CSRF): recusado.
    let r = http
        .post(format!("http://{}/api/salas", s.addr))
        .header(HEADER_JWT, &jwt)
        .send()
        .await
        .unwrap();
    assert!(r.status().is_client_error());

    // Com login: cria.
    let r = http
        .post(format!("http://{}/api/salas", s.addr))
        .header(HEADER_JWT, &jwt)
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let sala: SalaCriada = r.json().await.unwrap();

    // Convite novo para espectador.
    let r = http
        .post(format!(
            "http://{}/api/salas/{}/convites",
            s.addr, sala.sala
        ))
        .header(HEADER_JWT, &jwt)
        .json(&json!({ "papel": "espectador", "validade_s": 120 }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 201);
    let conv: ConviteGerado = r.json().await.unwrap();
    assert!(conv.expira <= agora_unix() + 121);

    // Outra pessoa logada não gera convite da sala de outro.
    let mut outro = reivind(AUD, agora_unix() + 600);
    outro["sub"] = json!("usuario-2");
    let jwt_outro = assinar(0, Some("k1"), outro);
    let r = http
        .post(format!(
            "http://{}/api/salas/{}/convites",
            s.addr, sala.sala
        ))
        .header(HEADER_JWT, &jwt_outro)
        .json(&json!({ "papel": "emissor" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);

    // Espectador entra só com convite (sem login).
    let v = entrar(
        s.addr,
        None,
        &sala.sala,
        &conv.convite,
        Papel::Espectador,
        "v",
    )
    .await;
    assert!(v.id.is_some());

    // Emissor sem login: recusado mesmo com convite certo.
    let mut e = Cliente::conectar(s.addr, None).await;
    e.mandar(&entrar_msg(
        &sala.sala,
        &sala.convite_emissor,
        Papel::Emissor,
        "e",
    ))
    .await;
    match e.esperar(|_| true).await {
        DoServidor::Recusado { motivo } => assert!(motivo.contains("login")),
        outro => panic!("{outro:?}"),
    }

    // Emissor com login de outra pessoa: recusado (não é o dono).
    let mut e = Cliente::conectar(s.addr, Some((HEADER_JWT, &jwt_outro))).await;
    e.mandar(&entrar_msg(
        &sala.sala,
        &sala.convite_emissor,
        Papel::Emissor,
        "e",
    ))
    .await;
    assert!(matches!(
        e.esperar(|_| true).await,
        DoServidor::Recusado { .. }
    ));

    // Emissor com login do dono: entra.
    let e = entrar(
        s.addr,
        Some((HEADER_JWT, &jwt)),
        &sala.sala,
        &sala.convite_emissor,
        Papel::Emissor,
        "e",
    )
    .await;
    assert!(e.id.is_some());

    // Header de login inválido no WebSocket: o upgrade é recusado.
    let req = {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let mut r = format!("ws://{}/ws", s.addr).into_client_request().unwrap();
        r.headers_mut().insert(HEADER_JWT, "a.b.c".parse().unwrap());
        r
    };
    assert!(tokio_tungstenite::connect_async(req).await.is_err());

    // Saúde sem login.
    let r = http
        .get(format!("http://{}/saude", s.addr))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.text().await.unwrap(), "ok");

    s.parar().await;
}
