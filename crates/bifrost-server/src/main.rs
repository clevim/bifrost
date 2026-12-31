//! Binário `bifrost-server`: sinalização + repasse.
//!
//! Uso: `bifrost-server [--dev]`. Configuração por variáveis de ambiente (ver README).

use std::process::ExitCode;
use std::sync::Arc;

use bifrost_server::access::{SemVerificacao, VerificadorAccess, VerificadorJwks};
use bifrost_server::config::Config;
use bifrost_server::repasse::Repasse;
use bifrost_server::rotas::PlanejadorArvore;
use bifrost_server::sinal::Estado;
use tracing_subscriber::EnvFilter;

const AJUDA: &str = "bifrost-server [--dev | --registrar-discord]

  --dev                modo de desenvolvimento: só escuta em 127.0.0.1, NÃO valida o login do
                       Cloudflare Access e gera uma chave de convite aleatória se BIFROST_CHAVE faltar.
  --registrar-discord  registra o comando /live no Discord (usa BIFROST_DISCORD_APP_ID e BIFROST_DISCORD_BOT_TOKEN).

Variáveis de ambiente: veja crates/bifrost-server/README.md.";

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("bifrost_server=info,str0m=warn")),
        )
        .init();

    let mut dev = false;
    let mut registrar_discord = false;
    for a in std::env::args().skip(1) {
        match a.as_str() {
            "--dev" => dev = true,
            "--registrar-discord" => registrar_discord = true,
            "-h" | "--help" | "--ajuda" => {
                println!("{AJUDA}");
                return ExitCode::SUCCESS;
            }
            outro => {
                eprintln!("argumento desconhecido: {outro}\n\n{AJUDA}");
                return ExitCode::from(2);
            }
        }
    }

    if registrar_discord {
        let app_id = std::env::var("BIFROST_DISCORD_APP_ID").unwrap_or_default();
        let token = std::env::var("BIFROST_DISCORD_BOT_TOKEN").unwrap_or_default();
        if app_id.trim().is_empty() || token.trim().is_empty() {
            tracing::error!("defina BIFROST_DISCORD_APP_ID e BIFROST_DISCORD_BOT_TOKEN");
            return ExitCode::from(2);
        }
        return match bifrost_server::discord::registrar_comandos(app_id.trim(), token.trim()).await
        {
            Ok(()) => {
                tracing::info!("comando /live registrado no Discord com sucesso");
                ExitCode::SUCCESS
            }
            Err(e) => {
                tracing::error!("{e}");
                ExitCode::FAILURE
            }
        };
    }

    let cfg = match Config::do_ambiente(dev, |k| std::env::var(k).ok()) {
        Ok(c) => c,
        Err(e) => {
            tracing::error!("configuração inválida: {e}");
            return ExitCode::from(2);
        }
    };

    let verificador: Arc<dyn VerificadorAccess> = match &cfg.access {
        Some((time, aud)) => match VerificadorJwks::do_time(time, aud) {
            Ok(v) => Arc::new(v),
            Err(e) => {
                tracing::error!("Cloudflare Access: {e}");
                return ExitCode::from(2);
            }
        },
        None => {
            tracing::warn!(
                "MODO DEV: o login do Cloudflare Access NÃO está sendo validado. \
                 Qualquer um que alcance {} entra como dono. Nunca exponha isto.",
                cfg.escuta
            );
            Arc::new(SemVerificacao)
        }
    };
    if cfg.dev && std::env::var("BIFROST_CHAVE").is_err() {
        tracing::warn!("MODO DEV: chave de convite aleatória (convites morrem ao reiniciar)");
    }
    if cfg.sinal.origens.is_empty() {
        tracing::warn!(
            "BIFROST_ORIGENS vazio: qualquer origem de navegador pode abrir o WebSocket"
        );
    }
    if !cfg.escuta.ip().is_loopback() {
        tracing::warn!(escuta = %cfg.escuta, "escutando fora do loopback; o normal é só o cloudflared alcançar");
    }

    let mut tarefa_repasse = None;
    let repasse = match &cfg.repasse {
        Some(rc) => match Repasse::iniciar(rc.clone()).await {
            Ok((r, t)) => {
                tarefa_repasse = Some(t);
                Some(r)
            }
            Err(e) => {
                tracing::error!(%e, "não consegui ligar o repasse");
                return ExitCode::FAILURE;
            }
        },
        None => {
            tracing::info!("repasse desligado (BIFROST_REPASSE=0)");
            None
        }
    };

    let estado = Estado::novo(
        cfg.sinal.clone(),
        cfg.chave.clone(),
        verificador,
        Arc::new(PlanejadorArvore::default()),
        repasse,
    );
    let limpeza = estado.iniciar_limpeza();
    let app = estado.rotas();

    let ouvinte = match tokio::net::TcpListener::bind(cfg.escuta).await {
        Ok(o) => o,
        Err(e) => {
            tracing::error!(%e, escuta = %cfg.escuta, "não consegui escutar");
            return ExitCode::FAILURE;
        }
    };
    tracing::info!(escuta = %cfg.escuta, dev = cfg.dev, "bifrost-server no ar");

    let r = axum::serve(ouvinte, app)
        .with_graceful_shutdown(sinal_de_parada())
        .await;
    limpeza.abort();
    if let Some(t) = tarefa_repasse {
        t.abort();
    }
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(%e, "servidor HTTP caiu");
            ExitCode::FAILURE
        }
    }
}

/// Espera Ctrl+C ou SIGTERM (o `docker stop` manda SIGTERM).
async fn sinal_de_parada() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
    tracing::info!("encerrando");
}
