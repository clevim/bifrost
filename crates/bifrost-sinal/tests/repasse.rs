//! O app publica no repasse e quem vai por lá recebe imagem (tudo em 127.0.0.1):
//! pipeline → Transmissor/Emissor → repasse do servidor → Espectador nativo.

use std::sync::Arc;
use std::time::{Duration, Instant};

use bifrost_media::pipeline::{ConfigPipeline, FonteVideo, Pipeline};
use bifrost_media::receptor::ConfigReceptor;
use bifrost_media::transmissor::{ConfigTransmissor, EventoTransmissor, Transmissor, REPASSE};
use bifrost_media::Codificador;
use bifrost_server::access::SemVerificacao;
use bifrost_server::config::{ConfigRepasse, ConfigSinal};
use bifrost_server::convite::ChaveConvite;
use bifrost_server::repasse::Repasse;
use bifrost_server::rotas::PlanejadorSimples;
use bifrost_server::sinal::Estado;
use bifrost_sinal::{
    Api, Conexao, ConfigEmissor, ConfigEspectador, Emissor, Entrada, Espectador, EventoEmissor,
    EventoEspectador,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn quem_vai_pelo_repasse_recebe_imagem() {
    let _ = env_logger::builder().is_test(true).try_init();
    // O som é decodificado e medido, mas não toca nas caixas de quem roda o teste.
    std::env::set_var("BIFROST_SAIDA_SOM", "fakesink");
    let (repasse, _laco) = Repasse::iniciar(ConfigRepasse {
        escuta: "127.0.0.1:0".parse().unwrap(),
        stun: None,
        ..Default::default()
    })
    .await
    .unwrap();
    // Nenhum direto: todo espectador vai pelo repasse, como o 5º em diante.
    let estado = Estado::novo(
        ConfigSinal {
            stun: Vec::new(),
            ..Default::default()
        },
        ChaveConvite::aleatoria(),
        Arc::new(SemVerificacao),
        Arc::new(PlanejadorSimples { max_diretos: 0 }),
        Some(repasse),
    );
    let ouvinte = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let con = Conexao::nova(format!("http://{}", ouvinte.local_addr().unwrap()));
    let app = estado.rotas();
    let servidor = tokio::spawn(async move { axum::serve(ouvinte, app).await });
    let sala = Api::nova(con.clone()).unwrap().criar_sala().await.unwrap();
    let entrada = |convite: &str| Entrada {
        sala: sala.sala.clone(),
        convite: convite.into(),
        nome: "teste".into(),
        upload_kbps: None,
        ajuda_transmitir: false,
        camera: false,
    };

    let (pipeline, rx) = Pipeline::iniciar(ConfigPipeline {
        video: Some(FonteVideo::Teste {
            largura: 320,
            altura: 240,
            fps: 30,
            padrao: "ball".into(),
        }),
        codificador: Some(Codificador::X264),
        bitrate_kbps: 1000,
        ..Default::default()
    })
    .expect("pipeline");
    let transmissor = Arc::new(
        Transmissor::iniciar(
            ConfigTransmissor {
                udp: "127.0.0.1:0".parse().unwrap(),
                ..Default::default()
            },
            rx,
            pipeline.controle(),
        )
        .unwrap(),
    );
    let emissor = Emissor::iniciar(
        ConfigEmissor {
            conexao: con.clone(),
            entrada: entrada(&sala.convite_emissor),
            reconectar: false,
            usar_stun_do_servidor: true,
        },
        transmissor.clone(),
    );

    let esp = Espectador::iniciar_com_receptor(
        ConfigEspectador {
            conexao: con.clone(),
            entrada: entrada(&sala.convite_espectador),
            reconectar: false,
        },
        ConfigReceptor {
            udp: "127.0.0.1:0".parse().unwrap(),
            ..Default::default()
        },
    );
    let ev = esp.eventos();
    let id = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let EventoEspectador::TransmissaoNoAr { emissor, .. } =
                ev.recv_async().await.unwrap()
            {
                break emissor;
            }
        }
    })
    .await
    .expect("nada no ar");

    // Duas vezes: na segunda o mesmo espectador chega ao repasse com uma conexão nova.
    for vez in 1..=2 {
        let ver = esp.assistir(id).expect("assistir");
        let quadros = ver.receptor.quadros();
        let n = tokio::task::spawn_blocking(move || {
            let fim = Instant::now() + Duration::from_secs(8);
            let mut n = 0;
            while n < 30 && Instant::now() < fim {
                if let Ok(q) = quadros.recv_timeout(Duration::from_millis(100)) {
                    assert_eq!((q.largura, q.altura), (320, 240));
                    n += 1;
                }
            }
            n
        })
        .await
        .unwrap();
        assert_eq!(n, 30, "vez {vez}: sem imagem pelo repasse");
        drop(ver);
    }

    assert_eq!(transmissor.espectadores(), 0, "o repasse não é espectador");
    let publicou = emissor
        .eventos()
        .try_iter()
        .any(|e| e == EventoEmissor::Transmissor(EventoTransmissor::Conectado(REPASSE)));
    assert!(publicou, "o app não soube que está no repasse");

    esp.sair().await;
    emissor.sair().await;
    servidor.abort();
    drop(transmissor);
    assert!(pipeline.erro().is_none());
}
