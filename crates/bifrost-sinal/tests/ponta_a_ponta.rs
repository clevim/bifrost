//! Ponta a ponta em 127.0.0.1, sem navegador:
//!
//! ```text
//! pipeline de teste (videotestsrc → x264enc, audiotestsrc → Opus)
//!   → Transmissor (str0m) ⇄ Emissor (WebSocket /emissor/ws)
//!                               ⇅ bifrost-server (modo dev, em processo)
//!                          espectador str0m (WebSocket /ws, convite de espectador)
//!   ═══════════ mídia P2P direta por UDP (127.0.0.1) ═══════════
//! ```
//!
//! A sala é criada pela API HTTP (`POST /api/salas`), como o app vai fazer. O
//! espectador troca o SDP pelo servidor e recebe vídeo e áudio. A latência é medida
//! casando cada quadro recebido com o que saiu da pipeline (mesmo processo, mesmo
//! relógio monotônico).

use std::collections::HashMap;
use std::net::UdpSocket;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bifrost_core::proto::{DoCliente, DoServidor, Papel, Rota};
use bifrost_media::pipeline::{ConfigPipeline, FonteAudio, FonteVideo, Pipeline};
use bifrost_media::transmissor::{ConfigTransmissor, EventoTransmissor, Transmissor};
use bifrost_media::{agora_ns, h264, opus, Codificador, TipoMidia};
use bifrost_server::access::SemVerificacao;
use bifrost_server::config::ConfigSinal as ConfigServidor;
use bifrost_server::convite::ChaveConvite;
use bifrost_server::rotas::PlanejadorSimples;
use bifrost_server::sinal::Estado;
use bifrost_sinal::{Api, ClienteSinal, Conexao, ConfigEmissor, Emissor, Entrada, EventoEmissor};
use str0m::change::SdpAnswer;
use str0m::format::Codec;
use str0m::media::{Direction, MediaKind};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output};

/// Quanto tempo o espectador fica recebendo.
const RECEBER: Duration = Duration::from_secs(6);

/// Chave para casar um quadro recebido com o enviado: vídeo pelos últimos bytes da
/// unidade de acesso (o empacotamento RTP mexe só nos códigos de início), áudio pelo
/// pacote inteiro (o Opus vai sem mudança).
fn chave(tipo: TipoMidia, dados: &[u8]) -> (bool, Vec<u8>) {
    match tipo {
        TipoMidia::Video => (true, dados[dados.len().saturating_sub(48)..].to_vec()),
        _ => (false, dados.to_vec()),
    }
}

/// (pts da captura, instante em que saiu da pipeline), em ns monotônicos.
type Registro = Arc<Mutex<HashMap<(bool, Vec<u8>), (u64, u64)>>>;

struct Recebido {
    video: Vec<(Vec<u8>, u64)>,
    audio: Vec<(Vec<u8>, u64)>,
    codecs: Vec<Codec>,
    conectado: bool,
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

fn media(v: &[f64]) -> f64 {
    v.iter().sum::<f64>() / v.len().max(1) as f64
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn emissor_servidor_espectador() {
    let _ = env_logger::builder().is_test(true).try_init();

    // 1. Servidor em modo dev (sem Access, sem repasse, sem STUN), em 127.0.0.1.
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

    // 2. Sala pela API (como o app faz) e o link de quem assiste.
    let api = Api::nova(con.clone()).unwrap();
    let sala = api.criar_sala().await.expect("criar sala");
    let link = api
        .link_espectador(&sala.sala, &sala.convite_espectador)
        .unwrap();
    assert!(link.starts_with(&format!("http://{addr}/sala/{}#c=", sala.sala)));
    let extra = api
        .gerar_convite(&sala.sala, Papel::Espectador, Some(600))
        .await
        .expect("convite novo");
    assert_ne!(extra.convite, sala.convite_espectador);

    // 3. Pipeline de teste → registro → Transmissor.
    let (pipeline, rx_pipeline) = Pipeline::iniciar(ConfigPipeline {
        video: Some(FonteVideo::Teste {
            largura: 640,
            altura: 360,
            fps: 30,
            padrao: "ball".into(),
        }),
        audio: Some(FonteAudio::Teste { frequencia: 440.0 }),
        codificador: Some(Codificador::X264),
        bitrate_kbps: 1500,
        ..Default::default()
    })
    .expect("pipeline");
    let registro: Registro = Arc::default();
    let (tx_midia, rx_midia) = flume::unbounded();
    let reg = registro.clone();
    let ponte = std::thread::spawn(move || {
        for q in rx_pipeline.iter() {
            reg.lock()
                .unwrap()
                .insert(chave(q.tipo, &q.dados), (q.pts_ns, agora_ns()));
            if tx_midia.send(q).is_err() {
                break;
            }
        }
    });
    let transmissor = Arc::new(
        Transmissor::iniciar(
            ConfigTransmissor {
                udp: "127.0.0.1:0".parse().unwrap(),
                ..Default::default()
            },
            rx_midia,
            pipeline.controle(),
        )
        .expect("transmissor"),
    );

    // 4. Emissor entra pelo /emissor/ws.
    let emissor = Emissor::iniciar(
        ConfigEmissor {
            conexao: con.clone(),
            entrada: Entrada {
                sala: sala.sala.clone(),
                convite: sala.convite_emissor.clone(),
                nome: "emissor de teste".into(),
                upload_kbps: Some(20_000),
                ajuda_transmitir: false,
                camera: false,
            },
            reconectar: true,
            usar_stun_do_servidor: true,
        },
        transmissor.clone(),
    );
    let eventos = emissor.eventos();
    let id_emissor = loop {
        match tokio::time::timeout(Duration::from_secs(5), eventos.recv_async())
            .await
            .expect("emissor não entrou")
            .unwrap()
        {
            EventoEmissor::NaSala { voce, .. } => break voce,
            EventoEmissor::Recusado { motivo } => panic!("emissor recusado: {motivo}"),
            _ => {}
        }
    };

    // 5. Espectador entra pelo /ws com o convite de espectador.
    let mut ws = ClienteSinal::conectar(&con, Papel::Espectador)
        .await
        .unwrap();
    let (eu, _stun) = ws
        .entrar(
            Papel::Espectador,
            &Entrada {
                sala: sala.sala.clone(),
                convite: sala.convite_espectador.clone(),
                nome: "espectador".into(),
                upload_kbps: None,
                ajuda_transmitir: false,
                camera: false,
            },
        )
        .await
        .expect("espectador entra");
    let mut viu_emissor = false;
    let mut rota = None;
    while !(viu_emissor && rota.is_some()) {
        match tokio::time::timeout(Duration::from_secs(5), ws.receber())
            .await
            .expect("sem entrou/rota")
            .unwrap()
            .unwrap()
        {
            DoServidor::Entrou {
                quem,
                papel: Papel::Emissor,
                ..
            } => {
                assert_eq!(quem, id_emissor);
                viu_emissor = true;
            }
            DoServidor::Rota { rota: r, .. } => rota = Some(r),
            _ => {}
        }
    }
    assert_eq!(rota, Some(Rota::Direto));

    // Oferta recvonly (vídeo + áudio, como a página) ao emissor, pelo servidor.
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let local = sock.local_addr().unwrap();
    let mut rtc = bifrost_media::envio::rtc_config(None).build(Instant::now());
    rtc.add_local_candidate(Candidate::host(local, "udp").unwrap());
    let mut sdp = rtc.sdp_api();
    let mid_video = sdp.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
    let mid_audio = sdp.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None);
    let (oferta, pendente) = sdp.apply().unwrap();
    let t_oferta = Instant::now();
    ws.enviar(&DoCliente::Sdp {
        para: Some(id_emissor),
        sdp: oferta.to_sdp_string(),
    })
    .await
    .unwrap();
    let resposta = loop {
        match tokio::time::timeout(Duration::from_secs(5), ws.receber())
            .await
            .expect("sem answer")
            .unwrap()
            .unwrap()
        {
            DoServidor::Sdp { de, sdp } => {
                assert_eq!(de, Some(id_emissor));
                break sdp;
            }
            _ => continue,
        }
    };
    let ida_volta_sdp = t_oferta.elapsed();
    rtc.sdp_api()
        .accept_answer(pendente, SdpAnswer::from_sdp_string(&resposta).unwrap())
        .unwrap();

    // 6. Dirige o str0m do espectador numa thread (sans-IO + socket UDP).
    let t_conexao = Instant::now();
    let recebido = tokio::task::spawn_blocking(move || {
        let mut r = Recebido {
            video: Vec::new(),
            audio: Vec::new(),
            codecs: Vec::new(),
            conectado: false,
        };
        let mut buf = vec![0u8; 2000];
        let mut conectou_em = None;
        let fim = Instant::now() + RECEBER;
        while Instant::now() < fim {
            let timeout = match rtc.poll_output().unwrap() {
                Output::Timeout(t) => t,
                Output::Transmit(t) => {
                    let _ = sock.send_to(&t.contents, t.destination);
                    continue;
                }
                Output::Event(e) => {
                    match e {
                        Event::Connected => {
                            r.conectado = true;
                            conectou_em = Some(t_conexao.elapsed());
                        }
                        Event::MediaData(d) => {
                            let agora = agora_ns();
                            r.codecs.push(d.params.spec().codec);
                            if d.mid == mid_video {
                                r.video.push((d.data.to_vec(), agora));
                            } else if d.mid == mid_audio {
                                r.audio.push((d.data.to_vec(), agora));
                            }
                        }
                        _ => {}
                    }
                    continue;
                }
            };
            let espera = timeout
                .saturating_duration_since(Instant::now())
                .clamp(Duration::from_millis(1), Duration::from_millis(20));
            sock.set_read_timeout(Some(espera)).unwrap();
            let entrada = match sock.recv_from(&mut buf) {
                Ok((n, origem)) => Input::Receive(
                    Instant::now(),
                    Receive {
                        proto: Protocol::Udp,
                        source: origem,
                        destination: local,
                        contents: buf[..n].try_into().unwrap(),
                    },
                ),
                Err(_) => Input::Timeout(Instant::now()),
            };
            rtc.handle_input(entrada).unwrap();
        }
        (r, conectou_em)
    })
    .await
    .unwrap();
    let (recebido, conectou_em) = recebido;

    // 7. Espectador sai; o emissor tira ele do transmissor.
    ws.enviar(&DoCliente::Sair).await.unwrap();
    ws.fechar().await;
    let mut conectado_ev = false;
    let mut estatisticas = Vec::new();
    loop {
        let e = tokio::time::timeout(Duration::from_secs(5), eventos.recv_async())
            .await
            .expect("emissor não avisou a saída do espectador")
            .unwrap();
        match e {
            EventoEmissor::Transmissor(EventoTransmissor::Conectado(p)) if p == eu => {
                conectado_ev = true
            }
            EventoEmissor::Transmissor(EventoTransmissor::Estatistica(s)) if s.peer == eu => {
                estatisticas.push(s)
            }
            EventoEmissor::Transmissor(EventoTransmissor::Desconectado(p)) if p == eu => break,
            _ => {}
        }
    }
    let espectadores_depois = transmissor.espectadores();

    // 8. Encerra tudo (nenhum processo ou thread sobrando).
    emissor.sair().await;
    let _ = parar_srv.send(());
    tokio::time::sleep(Duration::from_millis(50)).await;
    servidor.abort();
    drop(transmissor);
    let erro_pipeline = pipeline.erro();
    drop(pipeline);
    ponte.join().unwrap();

    // 9. Latência: casa cada quadro recebido com o que saiu da pipeline.
    let reg = registro.lock().unwrap();
    let mut lat_rede_video = Vec::new();
    let mut lat_total_video = Vec::new();
    let mut lat_rede_audio = Vec::new();
    let mut lat_total_audio = Vec::new();
    for (dados, chegou) in &recebido.video {
        if let Some((pts, saiu)) = reg.get(&chave(TipoMidia::Video, dados)) {
            lat_rede_video.push((chegou.saturating_sub(*saiu)) as f64 / 1e6);
            lat_total_video.push((chegou.saturating_sub(*pts)) as f64 / 1e6);
        }
    }
    for (dados, chegou) in &recebido.audio {
        if let Some((pts, saiu)) = reg.get(&chave(TipoMidia::Audio, dados)) {
            lat_rede_audio.push((chegou.saturating_sub(*saiu)) as f64 / 1e6);
            lat_total_audio.push((chegou.saturating_sub(*pts)) as f64 / 1e6);
        }
    }
    eprintln!("--- ponta a ponta (127.0.0.1) ---");
    eprintln!("ida e volta do SDP pelo servidor: {ida_volta_sdp:?}");
    eprintln!("answer → conectado (ICE + DTLS): {conectou_em:?}");
    eprintln!(
        "recebidos: {} quadros de vídeo, {} pacotes de áudio",
        recebido.video.len(),
        recebido.audio.len()
    );
    eprintln!(
        "vídeo, saída da pipeline → espectador: {}",
        percentis(lat_rede_video.clone())
    );
    eprintln!(
        "vídeo, captura → espectador:           {}",
        percentis(lat_total_video.clone())
    );
    eprintln!(
        "áudio, saída da pipeline → espectador: {}",
        percentis(lat_rede_audio.clone())
    );
    eprintln!(
        "áudio, captura → espectador:           {}",
        percentis(lat_total_audio.clone())
    );
    if let Some(s) = estatisticas.last() {
        eprintln!("última estatística do emissor: {s:?}");
    }

    assert!(erro_pipeline.is_none(), "pipeline: {erro_pipeline:?}");
    assert!(recebido.conectado, "o espectador não conectou");
    assert!(conectado_ev, "o emissor não avisou Conectado");
    assert!(
        recebido.codecs.contains(&Codec::H264) && recebido.codecs.contains(&Codec::Opus),
        "codecs: {:?}",
        recebido.codecs
    );
    assert!(
        h264::eh_chave_completa(&recebido.video[0].0),
        "primeiro quadro: NALs {:?}",
        h264::tipos(&recebido.video[0].0)
    );
    assert!(
        recebido.video.len() >= 120,
        "poucos quadros de vídeo: {}",
        recebido.video.len()
    );
    assert!(
        recebido.audio.len() >= 400,
        "poucos pacotes de áudio: {}",
        recebido.audio.len()
    );
    assert!(recebido
        .audio
        .iter()
        .all(|(a, _)| opus::duracao_pacote_us(a) == Some(10_000)));
    // Quase tudo que chegou casa com o que saiu.
    assert!(lat_rede_video.len() * 10 >= recebido.video.len() * 9);
    assert!(lat_rede_audio.len() * 10 >= recebido.audio.len() * 9);
    // Em loopback o transmissor + str0m + UDP somam poucos ms.
    assert!(
        media(&lat_rede_video) < 50.0,
        "vídeo lento: {}",
        percentis(lat_rede_video)
    );
    assert!(
        media(&lat_rede_audio) < 50.0,
        "áudio lento: {}",
        percentis(lat_rede_audio)
    );
    assert!(!estatisticas.is_empty(), "sem estatística do espectador");
    assert!(
        estatisticas.iter().any(|s| s.kbps > 300),
        "kbps baixo: {estatisticas:?}"
    );
    assert_eq!(espectadores_depois, 0);
}
