//! Ponta a ponta em 127.0.0.1 com o `Espectador` nativo assistindo DUAS transmissões
//! da mesma sala ao mesmo tempo:
//!
//! ```text
//! pipeline A (videotestsrc 640×360 ball + seno 440 Hz) → Transmissor A ⇄ Emissor A ┐
//! pipeline B (videotestsrc 320×240 ball + seno 880 Hz)  → Transmissor B ⇄ Emissor B ┤ bifrost-server
//!                                                         Espectador (/ws) ────────┘ (dev, em processo)
//!   Receptor A ◀════ mídia P2P (UDP 127.0.0.1) ════ Transmissor A
//!   Receptor B ◀════ mídia P2P (UDP 127.0.0.1) ════ Transmissor B
//! ```
//!
//! Confere quadros NV12 decodificados do tamanho de cada transmissão, som decodificado
//! (nível do VU acima do silêncio) nas duas, e mede a latência captura → quadro NV12
//! pronto (mesmo processo, mesmo relógio monotônico).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bifrost_core::proto::PeerId;
use bifrost_media::pipeline::{ConfigPipeline, FonteAudio, FonteVideo, Pipeline};
use bifrost_media::receptor::{ConfigReceptor, EventoReceptor};
use bifrost_media::transmissor::{ConfigTransmissor, EventoTransmissor, Transmissor};
use bifrost_media::{agora_ns, Codificador};
use bifrost_server::access::SemVerificacao;
use bifrost_server::config::ConfigSinal as ConfigServidor;
use bifrost_server::convite::ChaveConvite;
use bifrost_server::rotas::PlanejadorSimples;
use bifrost_server::sinal::Estado;
use bifrost_sinal::{
    Api, Conexao, ConfigEmissor, ConfigEspectador, Emissor, Entrada, Espectador, EventoEmissor,
    EventoEspectador,
};

/// Quanto tempo assistindo.
const ASSISTIR: Duration = Duration::from_secs(6);

struct Lado {
    nome: &'static str,
    pipeline: Pipeline,
    transmissor: Arc<Transmissor>,
    emissor: Emissor,
    id: PeerId,
    tamanho: (u32, u32),
}

async fn transmitir(
    con: &Conexao,
    sala: &str,
    convite: &str,
    nome: &'static str,
    tamanho: (u32, u32),
    padrao: &str,
    freq: f64,
) -> Lado {
    let (pipeline, rx) = Pipeline::iniciar(ConfigPipeline {
        video: Some(FonteVideo::Teste {
            largura: tamanho.0,
            altura: tamanho.1,
            fps: 30,
            padrao: padrao.into(),
        }),
        audio: Some(FonteAudio::Teste { frequencia: freq }),
        codificador: Some(Codificador::X264),
        bitrate_kbps: 1500,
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
        .expect("transmissor"),
    );
    let emissor = Emissor::iniciar(
        ConfigEmissor {
            conexao: con.clone(),
            entrada: Entrada {
                sala: sala.into(),
                convite: convite.into(),
                nome: nome.into(),
                upload_kbps: Some(20_000),
                ajuda_transmitir: false,
                camera: false,
            },
            reconectar: false,
            usar_stun_do_servidor: true,
        },
        transmissor.clone(),
    );
    let ev = emissor.eventos();
    let id = loop {
        match tokio::time::timeout(Duration::from_secs(5), ev.recv_async())
            .await
            .expect("emissor não entrou")
            .unwrap()
        {
            EventoEmissor::NaSala { voce, .. } => break voce,
            EventoEmissor::Recusado { motivo } => panic!("{nome} recusado: {motivo}"),
            _ => {}
        }
    };
    Lado {
        nome,
        pipeline,
        transmissor,
        emissor,
        id,
        tamanho,
    }
}

fn percentis(mut v: Vec<f64>) -> String {
    if v.is_empty() {
        return "sem amostras".into();
    }
    v.sort_by(|a, b| a.total_cmp(b));
    let p = |q: f64| v[((v.len() - 1) as f64 * q).round() as usize];
    let media = v.iter().sum::<f64>() / v.len() as f64;
    format!(
        "média {media:.1} ms · p50 {:.1} · p95 {:.1} · máx {:.1} ({} amostras)",
        p(0.5),
        p(0.95),
        p(1.0),
        v.len()
    )
}

#[derive(Default)]
struct Visto {
    quadros: usize,
    tamanhos: Vec<(u32, u32)>,
    bytes_ok: bool,
    variou: bool,
    primeiro_hash: Option<u64>,
    latencias: Vec<f64>,
    niveis: Vec<f32>,
    conectado: bool,
    primeiro_quadro: Option<Duration>,
    estatisticas: Vec<bifrost_media::EstatisticaReceptor>,
}

fn hash(d: &[u8]) -> u64 {
    // Amostra uma linha no meio (barato e muda com a bola andando).
    let meio = d.len() / 2;
    let fatia = &d[meio..(meio + 4096).min(d.len())];
    fatia.iter().fold(0xcbf29ce484222325u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x100000001b3)
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn espectador_nativo_assiste_duas_transmissoes() {
    let _ = env_logger::builder().is_test(true).try_init();
    // O som é decodificado e medido, mas não toca nas caixas de quem roda o teste.
    std::env::set_var("BIFROST_SAIDA_SOM", "fakesink");

    // Servidor dev em 127.0.0.1, sem STUN.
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
    let (parar_srv, parar_rx) = tokio::sync::oneshot::channel::<()>();
    let servidor = tokio::spawn(async move {
        let _ = axum::serve(ouvinte, app)
            .with_graceful_shutdown(async {
                let _ = parar_rx.await;
            })
            .await;
    });
    let con = Conexao::nova(format!("http://{addr}"));
    let api = Api::nova(con.clone()).unwrap();
    let sala = api.criar_sala().await.expect("criar sala");

    // Duas transmissões na mesma sala (o mesmo convite de emissor, dois emissores).
    let a = transmitir(
        &con,
        &sala.sala,
        &sala.convite_emissor,
        "Ana",
        (640, 360),
        "ball",
        440.0,
    )
    .await;
    let b = transmitir(
        &con,
        &sala.sala,
        &sala.convite_emissor,
        "Bia",
        (320, 240),
        "ball",
        880.0,
    )
    .await;
    assert_ne!(a.id, b.id);

    // Espectador nativo.
    let t0 = Instant::now();
    let esp = Espectador::iniciar_com_receptor(
        ConfigEspectador {
            conexao: con.clone(),
            entrada: Entrada {
                sala: sala.sala.clone(),
                convite: sala.convite_espectador.clone(),
                nome: "espectador nativo".into(),
                upload_kbps: None,
                ajuda_transmitir: false,
                camera: false,
            },
            reconectar: false,
        },
        ConfigReceptor {
            udp: "127.0.0.1:0".parse().unwrap(),
            ..Default::default()
        },
    );
    let ev = esp.eventos();
    let mut no_ar: HashMap<PeerId, String> = HashMap::new();
    let mut na_sala = false;
    while !(na_sala && no_ar.len() == 2) {
        match tokio::time::timeout(Duration::from_secs(5), ev.recv_async())
            .await
            .expect("espectador não viu as transmissões")
            .unwrap()
        {
            EventoEspectador::NaSala { .. } => na_sala = true,
            EventoEspectador::TransmissaoNoAr { emissor, nome, .. } => {
                no_ar.insert(emissor, nome);
            }
            EventoEspectador::Recusado { motivo } => panic!("espectador recusado: {motivo}"),
            _ => {}
        }
    }
    assert_eq!(no_ar.get(&a.id).map(String::as_str), Some("Ana"));
    assert_eq!(no_ar.get(&b.id).map(String::as_str), Some("Bia"));
    assert_eq!(esp.no_ar().len(), 2);

    // Assiste as duas ao mesmo tempo.
    let t_assistir = Instant::now();
    let ver_a = esp.assistir(a.id).expect("assistir A");
    let ver_b = esp.assistir(b.id).expect("assistir B");
    assert_eq!(ver_a.emissor(), a.id);
    eprintln!(
        "decodificador: {} (A) / {} (B); saída de som: {}",
        ver_a.receptor.decodificador(),
        ver_b.receptor.decodificador(),
        bifrost_media::receptor::saida_de_som()
    );

    let lados = [(&ver_a, (640u32, 360u32)), (&ver_b, (320, 240))];
    let coletas: Vec<_> = lados
        .iter()
        .map(|(v, tam)| {
            let quadros = v.receptor.quadros();
            let eventos = v.receptor.eventos();
            let tam = *tam;
            std::thread::spawn(move || {
                let mut s = Visto::default();
                let fim = Instant::now() + ASSISTIR;
                let inicio = Instant::now();
                while Instant::now() < fim {
                    while let Ok(e) = eventos.try_recv() {
                        match e {
                            EventoReceptor::Conectado => s.conectado = true,
                            EventoReceptor::PrimeiroQuadro => {
                                s.primeiro_quadro.get_or_insert(inicio.elapsed());
                            }
                            EventoReceptor::NivelAudio(n) => s.niveis.push(n),
                            EventoReceptor::Estatistica(e) => s.estatisticas.push(e),
                            _ => {}
                        }
                    }
                    let Ok(q) = quadros.recv_timeout(Duration::from_millis(20)) else {
                        continue;
                    };
                    let agora = agora_ns();
                    s.quadros += 1;
                    if !s.tamanhos.contains(&(q.largura, q.altura)) {
                        s.tamanhos.push((q.largura, q.altura));
                    }
                    s.bytes_ok = q.nv12.len() == (q.largura * q.altura * 3 / 2) as usize
                        && (q.largura, q.altura) == tam;
                    let h = hash(&q.nv12);
                    match s.primeiro_hash {
                        None => s.primeiro_hash = Some(h),
                        Some(p) if p != h => s.variou = true,
                        _ => {}
                    }
                    // Depois de 1,5 s o RTCP SR já chegou: pts_ns é a captura.
                    if inicio.elapsed() > Duration::from_millis(1500) {
                        s.latencias
                            .push(agora.saturating_sub(q.pts_ns) as f64 / 1e6);
                    }
                }
                s
            })
        })
        .collect();
    let vistos: Vec<Visto> = coletas.into_iter().map(|t| t.join().unwrap()).collect();

    // Pára de assistir A; o emissor A tira este espectador do transmissor.
    let ev_a = a.emissor.eventos();
    drop(ver_a);
    drop(ver_b);
    esp.sair().await;
    let mut saiu_a = false;
    let prazo = Instant::now() + Duration::from_secs(5);
    while Instant::now() < prazo && !saiu_a {
        if let Ok(Ok(EventoEmissor::Transmissor(EventoTransmissor::Desconectado(_)))) =
            tokio::time::timeout(Duration::from_millis(200), ev_a.recv_async()).await
        {
            saiu_a = true;
        }
    }

    // Encerra tudo (nenhuma thread ou processo sobrando).
    let mut erros = Vec::new();
    for l in [a, b] {
        l.emissor.sair().await;
        erros.push((l.nome, l.tamanho, l.pipeline.erro()));
        drop(l.transmissor);
        drop(l.pipeline);
    }
    let _ = parar_srv.send(());
    tokio::time::sleep(Duration::from_millis(50)).await;
    servidor.abort();

    eprintln!("--- espectador nativo, duas transmissões (127.0.0.1) ---");
    eprintln!("espectador: entrar → as duas no ar: {:?}", t_assistir - t0);
    for ((nome, tam, erro), v) in erros.iter().zip(&vistos) {
        eprintln!(
            "{nome} {}×{}: {} quadros NV12 {:?}, primeiro em {:?} depois de assistir; \
             nível de som máx {:.2} ({} medidas)",
            tam.0,
            tam.1,
            v.quadros,
            v.tamanhos,
            v.primeiro_quadro,
            v.niveis.iter().copied().fold(0.0f32, f32::max),
            v.niveis.len()
        );
        eprintln!(
            "{nome}: captura → quadro NV12 pronto: {}",
            percentis(v.latencias.clone())
        );
        if let Some(e) = v.estatisticas.last() {
            eprintln!("{nome}: última estatística: {e:?}");
        }
        assert!(erro.is_none(), "{nome}: pipeline: {erro:?}");
    }
    for ((nome, tam, _), v) in erros.iter().zip(&vistos) {
        assert!(v.conectado, "{nome}: o receptor não conectou");
        assert!(v.primeiro_quadro.is_some(), "{nome}: sem PrimeiroQuadro");
        assert_eq!(v.tamanhos, vec![*tam], "{nome}: tamanho errado");
        assert!(v.bytes_ok, "{nome}: NV12 com tamanho errado");
        assert!(v.variou, "{nome}: o vídeo não mudou (a bola devia andar)");
        assert!(v.quadros >= 90, "{nome}: poucos quadros: {}", v.quadros);
        // Seno com volume 0,3 ≈ -10 dB de pico.
        assert!(
            v.niveis.iter().any(|n| *n > 0.15),
            "{nome}: som não decodificado: {:?}",
            &v.niveis[..v.niveis.len().min(10)]
        );
        assert!(!v.estatisticas.is_empty(), "{nome}: sem estatística");
        let ult = v.estatisticas.last().unwrap();
        assert!(ult.fps > 15.0, "{nome}: fps {}", ult.fps);
        assert!(ult.kbps > 100, "{nome}: kbps {}", ult.kbps);
        assert_eq!(ult.resolucao, *tam);
        let media = v.latencias.iter().sum::<f64>() / v.latencias.len().max(1) as f64;
        assert!(
            media < 60.0,
            "{nome}: latência alta: {}",
            percentis(v.latencias.clone())
        );
    }
    assert!(saiu_a, "o emissor A não viu o espectador sair");
}
