//! Integração com Discord HTTP Interactions (`/live`):
//!
//! Recebe `POST /api/discord/interacoes` assinado com Ed25519 pelo Discord, valida a
//! assinatura com a Public Key da aplicação, responde ao `PING` de verificação e cria
//! salas do Bifröst direto do chat (DMs, grupos e servidores) com botões que abrem o
//! app (via deep link `bifrost://`) ou a web.

use std::sync::Arc;

use aws_lc_rs::signature::{UnparsedPublicKey, ED25519};
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};

use crate::access::Identidade;
use crate::config::decodificar_hex;
use crate::sinal::Estado;

/// Cor de destaque do Bifröst (`#5ec4ff`) para o embed do Discord.
const COR_BIFROST: u32 = 0x5E_C4_FF;
/// Flag do Discord para mensagem visível só para quem chamou o comando.
const EPHEMERAL: u32 = 1 << 6;

/// Confere a assinatura Ed25519 que o Discord envia em toda interação HTTP.
pub fn verificar_assinatura(
    chave_publica: &[u8; 32],
    timestamp: &str,
    corpo: &[u8],
    assinatura_hex: &str,
) -> bool {
    let Some(assinatura) = decodificar_hex::<64>(assinatura_hex.trim()) else {
        return false;
    };
    let mut msg = Vec::with_capacity(timestamp.len() + corpo.len());
    msg.extend_from_slice(timestamp.as_bytes());
    msg.extend_from_slice(corpo);
    UnparsedPublicKey::new(&ED25519, chave_publica)
        .verify(&msg, &assinatura)
        .is_ok()
}

/// Endpoint `POST /api/discord/interacoes`.
pub async fn interacao(
    State(estado): State<Arc<Estado>>,
    headers: HeaderMap,
    corpo: Bytes,
) -> Response {
    let Some(cfg) = estado.discord() else {
        return (StatusCode::NOT_FOUND, "integração Discord desligada").into_response();
    };
    let sig = headers
        .get("x-signature-ed25519")
        .and_then(|v| v.to_str().ok());
    let ts = headers
        .get("x-signature-timestamp")
        .and_then(|v| v.to_str().ok());
    match (sig, ts) {
        (Some(s), Some(t)) if verificar_assinatura(&cfg.public_key, t, &corpo, s) => {}
        _ => {
            tracing::warn!("discord: assinatura Ed25519 inválida");
            return (StatusCode::UNAUTHORIZED, "assinatura inválida").into_response();
        }
    }

    let Ok(v) = serde_json::from_slice::<Value>(&corpo) else {
        return (StatusCode::BAD_REQUEST, "JSON inválido").into_response();
    };
    match v.get("type").and_then(Value::as_u64) {
        // PING (verificação obrigatória do Discord Developer Portal)
        Some(1) => Json(json!({ "type": 1 })).into_response(),
        // APPLICATION_COMMAND (`/live` ou `/bifrost`)
        Some(2) => comando(&estado, cfg, &v),
        _ => Json(json!({
            "type": 4,
            "data": {
                "flags": EPHEMERAL,
                "content": "Tipo de interação não suportado pelo Bifröst."
            }
        }))
        .into_response(),
    }
}

fn comando(estado: &Estado, cfg: &crate::config::ConfigDiscord, v: &Value) -> Response {
    let nome_cmd = v
        .pointer("/data/name")
        .and_then(Value::as_str)
        .unwrap_or("");
    if nome_cmd != "live" && nome_cmd != "bifrost" {
        return resposta_efemera("Comando desconhecido no Bifröst.");
    }

    let usuario = v.pointer("/member/user").or_else(|| v.get("user"));
    let user_id = usuario
        .and_then(|u| u.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if !cfg.permitidos.is_empty() && !cfg.permitidos.iter().any(|p| p == user_id) {
        return resposta_efemera("Você não tem permissão para criar salas neste servidor Bifröst.");
    }

    let autor = v
        .pointer("/member/nick")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            usuario
                .and_then(|u| u.get("global_name"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .or_else(|| usuario.and_then(|u| u.get("username")).and_then(Value::as_str))
        .unwrap_or("Alguém");

    let mut titulo: Option<String> = None;
    let mut modo = "juntos";
    if let Some(opcoes) = v.pointer("/data/options").and_then(Value::as_array) {
        for op in opcoes {
            let k = op.get("name").and_then(Value::as_str).unwrap_or("");
            let val = op.get("value").and_then(Value::as_str).unwrap_or("").trim();
            match k {
                "jogo" | "titulo" if !val.is_empty() => {
                    let limpo: String = val
                        .chars()
                        .filter(|c| !c.is_control())
                        .take(60)
                        .collect();
                    if !limpo.is_empty() {
                        titulo = Some(limpo);
                    }
                }
                "modo" if val == "assistir" || val == "juntos" => {
                    modo = if val == "assistir" {
                        "assistir"
                    } else {
                        "juntos"
                    };
                }
                _ => {}
            }
        }
    }

    let dono = Identidade {
        sujeito: format!("discord:{user_id}"),
        email: None,
    };
    let sala = match estado.criar_sala(&dono) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(%e, "discord: falha ao criar sala");
            return resposta_efemera(&format!("Não deu para abrir a sala agora: {e}"));
        }
    };

    let base = cfg.url_base.trim_end_matches('/');
    let link_assistir = format!("{base}/sala/{}#c={}", sala.sala, sala.convite_espectador);
    let link_juntos = format!("{link_assistir}&e={}", sala.convite_emissor);

    let embed_titulo = match &titulo {
        Some(t) => format!("Bifröst · {t}"),
        None => "Bifröst · Sala aberta".to_string(),
    };
    let descricao = if modo == "assistir" {
        format!(
            "**{autor}** abriu uma sala no Bifröst.\n\
             Clique para assistir — abre direto no app (se instalado) ou no navegador."
        )
    } else {
        format!(
            "**{autor}** chamou para transmitir juntos no Bifröst!\n\
             Os dois podem entrar e ligar tela ou câmera — abre direto no app ou no navegador."
        )
    };

    let botoes = if modo == "assistir" {
        vec![json!({
            "type": 2,
            "style": 5,
            "label": "Assistir no Bifröst",
            "url": link_assistir
        })]
    } else {
        vec![
            json!({
                "type": 2,
                "style": 5,
                "label": "Entrar e transmitir",
                "url": link_juntos
            }),
            json!({
                "type": 2,
                "style": 5,
                "label": "Só assistir",
                "url": link_assistir
            }),
        ]
    };

    Json(json!({
        "type": 4,
        "data": {
            "embeds": [{
                "title": embed_titulo,
                "description": descricao,
                "color": COR_BIFROST,
                "footer": {
                    "text": "Bifröst · P2P sem atraso · link válido por 12h"
                }
            }],
            "components": [{
                "type": 1,
                "components": botoes
            }]
        }
    }))
    .into_response()
}

fn resposta_efemera(texto: &str) -> Response {
    Json(json!({
        "type": 4,
        "data": {
            "flags": EPHEMERAL,
            "content": texto
        }
    }))
    .into_response()
}

/// Registra o comando `/live` (instalável tanto na conta do usuário quanto em servidores,
/// funcionando em DMs, grupos e canais) usando a API REST do Discord.
pub async fn registrar_comandos(app_id: &str, bot_token: &str) -> Result<(), String> {
    let url = format!("https://discord.com/api/v10/applications/{app_id}/commands");
    let corpo = json!([
        {
            "name": "live",
            "description": "Abre uma sala no Bifröst para jogar e transmitir juntos",
            "integration_types": [0, 1],
            "contexts": [0, 1, 2],
            "options": [
                {
                    "type": 3,
                    "name": "jogo",
                    "description": "Nome do jogo ou assunto da transmissão (opcional)",
                    "required": false,
                    "max_length": 60
                },
                {
                    "type": 3,
                    "name": "modo",
                    "description": "Quem clica pode transmitir junto ou só assistir?",
                    "required": false,
                    "choices": [
                        { "name": "Transmitir juntos (tela e câmera)", "value": "juntos" },
                        { "name": "Só assistir", "value": "assistir" }
                    ]
                }
            ]
        }
    ]);
    let cliente = reqwest::Client::new();
    let resp = cliente
        .put(&url)
        .header("Authorization", format!("Bot {bot_token}"))
        .json(&corpo)
        .send()
        .await
        .map_err(|e| format!("erro ao falar com a API do Discord: {e}"))?;
    if !resp.status().is_success() {
        let st = resp.status();
        let txt = resp.text().await.unwrap_or_default();
        return Err(format!("Discord respondeu {st}: {txt}"));
    }
    Ok(())
}

#[cfg(test)]
mod testes {
    use super::*;
    use aws_lc_rs::signature::{Ed25519KeyPair, KeyPair};
    use axum::http::HeaderValue;

    use crate::access::SemVerificacao;
    use crate::config::{ConfigDiscord, ConfigSinal};
    use crate::convite::ChaveConvite;
    use crate::rotas::PlanejadorArvore;

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn assinar(par: &Ed25519KeyPair, ts: &str, corpo: &[u8]) -> HeaderMap {
        let mut msg = Vec::new();
        msg.extend_from_slice(ts.as_bytes());
        msg.extend_from_slice(corpo);
        let sig = par.sign(&msg);
        let mut h = HeaderMap::new();
        h.insert(
            "x-signature-ed25519",
            HeaderValue::from_str(&hex(sig.as_ref())).unwrap(),
        );
        h.insert("x-signature-timestamp", HeaderValue::from_str(ts).unwrap());
        h
    }

    #[tokio::test]
    async fn ping_e_comando_live_validados() {
        let par = Ed25519KeyPair::generate().unwrap();
        let pub_key: [u8; 32] = par.public_key().as_ref().try_into().unwrap();
        let cfg = ConfigSinal {
            discord: Some(ConfigDiscord {
                public_key: pub_key,
                url_base: "https://frost.clevs.dev.br".into(),
                permitidos: Vec::new(),
            }),
            ..Default::default()
        };
        let estado = Estado::novo(
            cfg,
            ChaveConvite::aleatoria(),
            Arc::new(SemVerificacao),
            Arc::new(PlanejadorArvore::default()),
            None,
        );

        // 1. Assinatura inválida → 401
        let corpo_ping = Bytes::from_static(br#"{"type":1}"#);
        let resp = interacao(State(estado.clone()), HeaderMap::new(), corpo_ping.clone()).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // 2. PING válido → 200 {"type":1}
        let h = assinar(&par, "1700000000", &corpo_ping);
        let resp = interacao(State(estado.clone()), h, corpo_ping).await;
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), 4096).await.unwrap();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["type"], 1);

        // 3. Comando /live válido → cria sala e devolve 2 botões com URL <= 512 chars
        let cmd = Bytes::from(
            serde_json::to_vec(&json!({
                "type": 2,
                "user": { "id": "12345", "global_name": "Clevs" },
                "data": {
                    "name": "live",
                    "options": [{ "name": "jogo", "value": "CS2" }]
                }
            }))
            .unwrap(),
        );
        let h = assinar(&par, "1700000001", &cmd);
        let resp = interacao(State(estado.clone()), h, cmd).await;
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(estado.numero_de_salas(), 1);
        let bytes = axum::body::to_bytes(resp.into_body(), 16 * 1024)
            .await
            .unwrap();
        let v: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["type"], 4);
        assert_eq!(v["data"]["embeds"][0]["title"], "Bifröst · CS2");
        let btns = v["data"]["components"][0]["components"].as_array().unwrap();
        assert_eq!(btns.len(), 2);
        let url_juntos = btns[0]["url"].as_str().unwrap();
        let url_assistir = btns[1]["url"].as_str().unwrap();
        assert!(url_juntos.starts_with("https://frost.clevs.dev.br/sala/"));
        assert!(url_juntos.contains("#c=") && url_juntos.contains("&e="));
        assert!(url_juntos.len() <= 512, "URL grande demais: {}", url_juntos.len());
        assert!(url_assistir.contains("#c=") && !url_assistir.contains("&e="));
    }
}
