//! Prova 4: o repasse recebe de um emissor e manda para dois espectadores.
//!
//! Tudo em 127.0.0.1: STUN falso local, servidor de sinalização + repasse, e três
//! clientes str0m (emissor, espectador 1, espectador 2) que trocam SDP pela
//! sinalização de verdade (`Sdp { para: None }`). Um quarto espectador, em outra
//! sala, confere que a mídia não vaza entre salas.

mod comum;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bifrost_core::proto::{DoCliente, DoServidor, Papel};
use bifrost_server::access::{Identidade, SemVerificacao};
use bifrost_server::config::{ConfigRepasse, ConfigSinal};
use bifrost_server::repasse::Repasse;
use bifrost_server::stun;
use comum::{entrar, Cliente, Servidor};
use str0m::change::SdpAnswer;
use str0m::format::Codec;
use str0m::media::{Direction, Frequency, MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output, Rtc};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot};

/// Quadros por segundo do vídeo falso.
const FPS: u64 = 30;
/// Tamanho do quadro de vídeo falso (força fragmentação FU-A).
const TAM_QUADRO: usize = 2500;

#[derive(Debug)]
enum Ev {
    Conectado(&'static str),
    Video {
        quem: &'static str,
        seq: u32,
        chave: bool,
        em: Instant,
    },
    Audio {
        quem: &'static str,
    },
    PediuChave {
        em: Instant,
    },
}

/// Quadro H.264 falso em Annex B: NAL 5 (IDR) se `chave`, senão NAL 1.
/// O número vai em ASCII para nunca formar um código de início (00 00 01).
fn quadro_falso(seq: u32, chave: bool) -> Vec<u8> {
    let mut v = vec![0, 0, 0, 1, if chave { 0x65 } else { 0x41 }];
    v.extend_from_slice(format!("F{seq:08};").as_bytes());
    v.resize(TAM_QUADRO, 0xAB);
    v
}

fn ler_seq(dados: &[u8]) -> Option<u32> {
    let i = dados
        .windows(10)
        .position(|w| w[0] == b'F' && w[9] == b';')?;
    std::str::from_utf8(&dados[i + 1..i + 9]).ok()?.parse().ok()
}

struct Lado {
    nome: &'static str,
    rtc: Rtc,
    sock: UdpSocket,
    local: SocketAddr,
    /// `Some((video, audio))` = é o emissor.
    envia: Option<(Mid, Mid)>,
}

/// Cria o `Rtc`, faz a oferta pela sinalização e aplica a resposta do repasse.
async fn negociar(nome: &'static str, ws: &mut Cliente, emissor: bool) -> Lado {
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let local = sock.local_addr().unwrap();
    let mut rtc = Rtc::builder().build(Instant::now());
    rtc.add_local_candidate(Candidate::host(local, "udp").unwrap());
    let dir = if emissor {
        Direction::SendOnly
    } else {
        Direction::RecvOnly
    };
    let mut api = rtc.sdp_api();
    let video = api.add_media(MediaKind::Video, dir, None, None, None);
    let audio = api.add_media(MediaKind::Audio, dir, None, None, None);
    let (oferta, pendente) = api.apply().unwrap();
    ws.mandar(&DoCliente::Sdp {
        para: None,
        sdp: oferta.to_sdp_string(),
    })
    .await;
    let resposta = match ws
        .esperar(|m| {
            matches!(
                m,
                DoServidor::Sdp { de: None, .. } | DoServidor::Recusado { .. }
            )
        })
        .await
    {
        DoServidor::Sdp { sdp, .. } => SdpAnswer::from_sdp_string(&sdp).unwrap(),
        outro => panic!("{nome}: repasse recusou: {outro:?}"),
    };
    rtc.sdp_api().accept_answer(pendente, resposta).unwrap();
    Lado {
        nome,
        rtc,
        sock,
        local,
        envia: emissor.then_some((video, audio)),
    }
}

/// Dirige um `Rtc` (sans-IO) com o socket UDP dele até `parar`.
async fn dirigir(
    mut l: Lado,
    ev: mpsc::UnboundedSender<Ev>,
    enviados: Arc<Mutex<HashMap<u32, Instant>>>,
    mut parar: oneshot::Receiver<()>,
) {
    let mut buf = vec![0u8; 2000];
    let mut conectado = false;
    let inicio = Instant::now();
    let mut prox_video = inicio;
    let mut prox_audio = inicio;
    let mut seq_video: u32 = 0;
    let mut seq_audio: u64 = 0;
    let mut quer_chave = true;
    loop {
        // Esvazia a saída.
        let timeout = loop {
            match l.rtc.poll_output().unwrap() {
                Output::Timeout(t) => break t,
                Output::Transmit(t) => {
                    let _ = l.sock.try_send_to(&t.contents, t.destination);
                }
                Output::Event(e) => match e {
                    Event::Connected => {
                        conectado = true;
                        let _ = ev.send(Ev::Conectado(l.nome));
                    }
                    Event::KeyframeRequest(_) => {
                        quer_chave = true;
                        let _ = ev.send(Ev::PediuChave { em: Instant::now() });
                    }
                    Event::MediaData(d) => {
                        let em = Instant::now();
                        let kind = l.rtc.media(d.mid).map(|m| m.kind());
                        match kind {
                            Some(MediaKind::Video) => {
                                if let Some(seq) = ler_seq(&d.data) {
                                    let _ = ev.send(Ev::Video {
                                        quem: l.nome,
                                        seq,
                                        chave: d.is_keyframe(),
                                        em,
                                    });
                                }
                            }
                            Some(MediaKind::Audio) => {
                                let _ = ev.send(Ev::Audio { quem: l.nome });
                            }
                            None => {}
                        }
                    }
                    _ => {}
                },
            }
        };

        // Emissor: escreve vídeo e áudio no ritmo.
        let mut acordar = timeout;
        if let (Some((mv, ma)), true) = (l.envia, conectado) {
            let agora = Instant::now();
            let mut escreveu = false;
            if agora >= prox_video {
                escreveu = true;
                let chave = quer_chave;
                quer_chave = false;
                let w = l.rtc.writer(mv).unwrap();
                let pt = w
                    .payload_params()
                    .find(|p| p.spec().codec == Codec::H264)
                    .unwrap()
                    .pt();
                let tempo = MediaTime::from_90khz(u64::from(seq_video) * 90_000 / FPS);
                enviados.lock().unwrap().insert(seq_video, agora);
                w.write(pt, agora, tempo, quadro_falso(seq_video, chave))
                    .unwrap();
                seq_video += 1;
                prox_video += Duration::from_millis(1000 / FPS);
            }
            if agora >= prox_audio {
                escreveu = true;
                let w = l.rtc.writer(ma).unwrap();
                let pt = w
                    .payload_params()
                    .find(|p| p.spec().codec == Codec::Opus)
                    .unwrap()
                    .pt();
                let tempo = MediaTime::new(seq_audio * 960, Frequency::FORTY_EIGHT_KHZ);
                w.write(pt, agora, tempo, vec![0xF8u8; 80]).unwrap();
                seq_audio += 1;
                prox_audio += Duration::from_millis(20);
            }
            acordar = acordar.min(prox_video).min(prox_audio);
            // Algo foi escrito: o str0m quer andar o relógio agora para soltar os
            // pacotes; sem isso o quadro esperaria o próximo timeout antigo.
            if escreveu {
                l.rtc.handle_input(Input::Timeout(Instant::now())).unwrap();
                continue;
            }
        }

        let espera = acordar
            .saturating_duration_since(Instant::now())
            .max(Duration::from_millis(1));
        tokio::select! {
            _ = &mut parar => break,
            r = l.sock.recv_from(&mut buf) => {
                if let Ok((n, origem)) = r {
                    if let Ok(c) = buf[..n].try_into() {
                        let _ = l.rtc.handle_input(Input::Receive(Instant::now(), Receive {
                            proto: Protocol::Udp,
                            source: origem,
                            destination: l.local,
                            contents: c,
                        }));
                    }
                }
            }
            _ = tokio::time::sleep(espera) => {}
        }
        l.rtc.handle_input(Input::Timeout(Instant::now())).unwrap();
    }
}

/// STUN falso: responde qualquer Binding Request com o endereço de origem.
async fn stun_falso() -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let s = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let end = s.local_addr().unwrap();
    let t = tokio::spawn(async move {
        let mut buf = [0u8; 1500];
        while let Ok((n, de)) = s.recv_from(&mut buf).await {
            if n >= 20 && buf[0] == 0 && buf[1] == 1 {
                let mut tid = [0u8; 12];
                tid.copy_from_slice(&buf[8..20]);
                let _ = s.send_to(&stun::resposta_binding(&tid, de), de).await;
            }
        }
    });
    (end, t)
}

async fn esperar_ev(
    rx: &mut mpsc::UnboundedReceiver<Ev>,
    log: &mut Vec<Ev>,
    prazo: Duration,
    f: impl Fn(&[Ev]) -> bool,
) {
    let fim = tokio::time::Instant::now() + prazo;
    while !f(log) {
        match tokio::time::timeout_at(fim, rx.recv()).await {
            Ok(Some(e)) => log.push(e),
            _ => panic!(
                "prazo esgotado esperando eventos; até agora: {} eventos",
                log.len()
            ),
        }
    }
}

fn videos(log: &[Ev], quem: &str) -> Vec<(u32, bool, Instant)> {
    log.iter()
        .filter_map(|e| match e {
            Ev::Video {
                quem: q,
                seq,
                chave,
                em,
            } if *q == quem => Some((*seq, *chave, *em)),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repasse_um_para_dois() {
    let (end_stun, tarefa_stun) = stun_falso().await;
    let cfg = ConfigRepasse {
        escuta: "127.0.0.1:0".parse().unwrap(),
        ip_anunciado: None,
        stun: Some(end_stun.to_string()),
        ..ConfigRepasse::default()
    };
    let (repasse, tarefa_repasse) = Repasse::iniciar(cfg).await.unwrap();
    // O STUN falso devolve o endereço de origem: o srflx descoberto é o próprio socket.
    assert_eq!(repasse.endereco_publico(), Some(repasse.endereco_local()));

    let s = Servidor::subir(
        ConfigSinal::default(),
        Arc::new(SemVerificacao),
        Some(repasse),
    )
    .await;
    let dono = Identidade {
        sujeito: "dev".into(),
        email: None,
    };
    let sala = s.estado.criar_sala(&dono).unwrap();
    let outra = s.estado.criar_sala(&dono).unwrap();

    let (ev_tx, mut ev_rx) = mpsc::unbounded_channel();
    let enviados = Arc::new(Mutex::new(HashMap::new()));
    let mut paradas = Vec::new();
    let mut log = Vec::new();

    // Emissor.
    let mut ws_e = entrar(
        s.addr,
        None,
        &sala.sala,
        &sala.convite_emissor,
        Papel::Emissor,
        "e",
    )
    .await;
    let lado = negociar("emissor", &mut ws_e, true).await;
    let (p, r) = oneshot::channel();
    paradas.push(p);
    tokio::spawn(dirigir(lado, ev_tx.clone(), enviados.clone(), r));

    // Espectador 1.
    let mut ws_v1 = entrar(
        s.addr,
        None,
        &sala.sala,
        &sala.convite_espectador,
        Papel::Espectador,
        "v1",
    )
    .await;
    let lado = negociar("v1", &mut ws_v1, false).await;
    let (p, r) = oneshot::channel();
    paradas.push(p);
    tokio::spawn(dirigir(lado, ev_tx.clone(), enviados.clone(), r));

    // Espectador da outra sala (não pode receber nada).
    let mut ws_x = entrar(
        s.addr,
        None,
        &outra.sala,
        &outra.convite_espectador,
        Papel::Espectador,
        "x",
    )
    .await;
    let lado = negociar("x", &mut ws_x, false).await;
    let (p, r) = oneshot::channel();
    paradas.push(p);
    tokio::spawn(dirigir(lado, ev_tx.clone(), enviados.clone(), r));

    esperar_ev(&mut ev_rx, &mut log, Duration::from_secs(15), |l| {
        videos(l, "v1").len() >= 30
    })
    .await;

    // Espectador 2 entra depois: precisa provocar pedido de quadro-chave no emissor.
    tokio::time::sleep(Duration::from_millis(600)).await;
    while let Ok(e) = ev_rx.try_recv() {
        log.push(e);
    }
    let entrada_v2 = Instant::now();
    let mut ws_v2 = entrar(
        s.addr,
        None,
        &sala.sala,
        &sala.convite_espectador,
        Papel::Espectador,
        "v2",
    )
    .await;
    let lado = negociar("v2", &mut ws_v2, false).await;
    let (p, r) = oneshot::channel();
    paradas.push(p);
    tokio::spawn(dirigir(lado, ev_tx.clone(), enviados.clone(), r));

    esperar_ev(&mut ev_rx, &mut log, Duration::from_secs(15), |l| {
        videos(l, "v2").len() >= 30
    })
    .await;
    // Mais um pouco de mídia para os dois.
    let fim = tokio::time::Instant::now() + Duration::from_millis(1500);
    while let Ok(Some(e)) = tokio::time::timeout_at(fim, ev_rx.recv()).await {
        log.push(e);
    }

    for p in paradas {
        let _ = p.send(());
    }

    // --- Conferências ---
    let pli_depois_v2 = log
        .iter()
        .filter(|e| matches!(e, Ev::PediuChave { em } if *em > entrada_v2))
        .count();
    assert!(
        pli_depois_v2 >= 1,
        "o emissor não recebeu PLI depois da entrada do v2"
    );

    let enviados = enviados.lock().unwrap().clone();
    let mut lat_total = Duration::ZERO;
    let mut lat_max = Duration::ZERO;
    let mut lat_n = 0u32;
    for quem in ["v1", "v2"] {
        let v = videos(&log, quem);
        assert!(v.len() >= 30, "{quem} recebeu só {} quadros", v.len());
        // O primeiro quadro que chega é um quadro-chave (o repasse segura até ter um).
        assert!(v[0].1, "{quem}: primeiro quadro não é chave");
        // Em ordem, sem repetição.
        assert!(
            v.windows(2).all(|w| w[1].0 > w[0].0),
            "{quem}: fora de ordem: {:?}",
            v.iter().map(|x| x.0).collect::<Vec<_>>()
        );
        let buracos: u32 = v.windows(2).map(|w| w[1].0 - w[0].0 - 1).sum();
        let audios = log
            .iter()
            .filter(|e| matches!(e, Ev::Audio { quem: q } if *q == quem))
            .count();
        assert!(audios >= 30, "{quem} recebeu só {audios} pacotes de áudio");
        for (seq, _, em) in &v {
            if let Some(t0) = enviados.get(seq) {
                let lat = em.saturating_duration_since(*t0);
                lat_total += lat;
                lat_max = lat_max.max(lat);
                lat_n += 1;
            }
        }
        println!(
            "{quem}: {} quadros de vídeo (primeiro seq {}, buracos {}), {} pacotes de áudio",
            v.len(),
            v[0].0,
            buracos,
            audios
        );
    }
    assert!(lat_n > 0);
    let media = lat_total / lat_n;
    println!(
        "latência emissor→repasse→espectador: média {:.2} ms, máxima {:.2} ms ({} quadros)",
        media.as_secs_f64() * 1000.0,
        lat_max.as_secs_f64() * 1000.0,
        lat_n
    );
    assert!(
        media < Duration::from_millis(200),
        "latência média alta: {media:?}"
    );

    // Nada vazou para a outra sala.
    assert!(videos(&log, "x").is_empty(), "mídia vazou para outra sala");
    assert!(!log.iter().any(|e| matches!(e, Ev::Audio { quem: "x" })));
    assert!(
        log.iter().any(|e| matches!(e, Ev::Conectado("x"))),
        "x nem conectou"
    );

    drop((ws_e, ws_v1, ws_v2, ws_x));
    s.parar().await;
    tarefa_repasse.abort();
    tarefa_stun.abort();
}
