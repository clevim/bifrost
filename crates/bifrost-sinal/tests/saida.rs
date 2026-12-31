//! Saída da sala sem erro no servidor: quem assiste e solta o [`Espectador`] (ou chama
//! `sair`) se despede com `sair` + Close; o servidor não pode ver "cliente sumiu".
//!
//! Antes, soltar o `Espectador` abortava a tarefa: o TCP fechava sem o Close do
//! WebSocket e o servidor registrava a queda (`codigo=1009 motivo="erro no websocket"`
//! no servidor antigo, `conexão caiu sem fechamento` no novo).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use bifrost_server::access::{Identidade, SemVerificacao};
use bifrost_server::config::ConfigSinal as ConfigServidor;
use bifrost_server::convite::ChaveConvite;
use bifrost_server::rotas::PlanejadorSimples;
use bifrost_server::sinal::Estado;
use bifrost_sinal::{Conexao, ConfigEspectador, Entrada, Espectador, EventoEspectador};

/// Log do servidor (o runtime do teste é de uma thread só, então o `set_default` vale
/// para as tarefas do servidor também).
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Log {
    fn texto(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

async fn na_sala(esp: &Espectador) {
    let ev = esp.eventos();
    loop {
        match tokio::time::timeout(Duration::from_secs(10), ev.recv_async())
            .await
            .expect("sem NaSala em 10 s")
            .unwrap()
        {
            EventoEspectador::NaSala { .. } => return,
            EventoEspectador::Recusado { motivo } => panic!("recusado: {motivo}"),
            _ => {}
        }
    }
}

#[tokio::test]
async fn soltar_ou_sair_nao_deixa_queda_no_servidor() {
    let log = Log::default();
    let l = log.clone();
    let _g = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || l.clone())
            .finish(),
    );
    let estado = Estado::novo(
        ConfigServidor {
            stun: Vec::new(),
            ..Default::default()
        },
        ChaveConvite::aleatoria(),
        Arc::new(SemVerificacao),
        Arc::new(PlanejadorSimples::default()),
        None,
    );
    let ouvinte = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = ouvinte.local_addr().unwrap();
    let app = estado.rotas();
    let servidor = tokio::spawn(async move {
        let _ = axum::serve(ouvinte, app).await;
    });
    let dono = Identidade {
        sujeito: "dev".into(),
        email: None,
    };
    let sala = estado.criar_sala(&dono).unwrap();
    let cfg = |nome: &str| ConfigEspectador {
        conexao: Conexao::nova(format!("http://{addr}")),
        entrada: Entrada {
            sala: sala.sala.clone(),
            convite: sala.convite_espectador.clone(),
            nome: nome.into(),
            upload_kbps: None,
            ajuda_transmitir: false,
            camera: false,
        },
        reconectar: true,
    };

    // 1. Soltar (o app que larga o espectador sem `sair().await`).
    let a = Espectador::iniciar(cfg("solto"));
    na_sala(&a).await;
    drop(a);
    // 2. `sair` explícito.
    let b = Espectador::iniciar(cfg("educado"));
    na_sala(&b).await;
    b.sair().await;

    // Os dois saíram da sala.
    let fim = tokio::time::Instant::now() + Duration::from_secs(5);
    while log.texto().matches(" saiu ").count() < 2 && tokio::time::Instant::now() < fim {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let t = log.texto();
    assert_eq!(t.matches(" saiu ").count(), 2, "log:\n{t}");
    assert!(!t.contains("caiu sem fechamento"), "log:\n{t}");
    assert!(!t.contains("conexão encerrada"), "log:\n{t}");
    servidor.abort();
}
