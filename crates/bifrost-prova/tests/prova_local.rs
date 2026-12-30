//! Prova 1 com fontes de teste e x264enc, de ponta a ponta em 127.0.0.1, sem navegador:
//! um cliente str0m faz o papel do navegador (offer por HTTP POST, mídia por UDP).

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::time::{Duration, Instant};

use bifrost_media::{h264, opus};
use bifrost_prova::{http, Opcoes};
use str0m::change::SdpAnswer;
use str0m::format::Codec;
use str0m::media::{Direction, MediaKind};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, Input, Output};

fn get(endereco: SocketAddr, caminho: &str, host: &str) -> String {
    let mut c = TcpStream::connect(endereco).unwrap();
    write!(c, "GET {caminho} HTTP/1.1\r\nHost: {host}\r\n\r\n").unwrap();
    let mut s = String::new();
    c.read_to_string(&mut s).unwrap();
    s
}

#[test]
fn prova1_teste_ponta_a_ponta() {
    let _ = env_logger::builder().is_test(true).try_init();
    let prova = bifrost_prova::iniciar(Opcoes {
        teste: true,
        codificador: Some("x264enc".into()),
        bitrate_kbps: 1500,
        porta: 0,
        ip_udp: Some("127.0.0.1".parse().unwrap()),
        ..Default::default()
    })
    .expect("prova inicia");
    let end_http = prova.http.endereco;
    assert!(end_http.ip().is_loopback());

    // Página e proteções do HTTP.
    let host = format!("127.0.0.1:{}", end_http.port());
    let pagina = get(end_http, "/", &host);
    assert!(pagina.starts_with("HTTP/1.1 200"), "{pagina:.80}");
    assert!(pagina.contains("RTCPeerConnection"));
    assert!(get(end_http, "/", "evil.example:80").starts_with("HTTP/1.1 421"));

    // Cliente str0m no papel do navegador.
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let local = sock.local_addr().unwrap();
    let mut rtc = bifrost_media::envio::rtc_config(None).build(Instant::now());
    rtc.add_local_candidate(Candidate::host(local, "udp").unwrap());
    let mut api = rtc.sdp_api();
    let mid_video = api.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
    let mid_audio = api.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None);
    let (offer, pendente) = api.apply().unwrap();

    let (status, answer) = http::postar_offer(end_http, &offer.to_sdp_string()).unwrap();
    assert_eq!(status, 200, "answer: {answer}");
    let answer = SdpAnswer::from_sdp_string(&answer).unwrap();
    rtc.sdp_api().accept_answer(pendente, answer).unwrap();

    let mut conectado = false;
    let mut videos: Vec<Vec<u8>> = Vec::new();
    let mut audios: Vec<Vec<u8>> = Vec::new();
    let mut codecs = Vec::new();
    let mut buf = vec![0u8; 2000];
    let fim = Instant::now() + Duration::from_secs(6);
    while Instant::now() < fim {
        let timeout = match rtc.poll_output().unwrap() {
            Output::Timeout(t) => t,
            Output::Transmit(t) => {
                sock.send_to(&t.contents, t.destination).unwrap();
                continue;
            }
            Output::Event(e) => {
                match e {
                    Event::Connected => conectado = true,
                    Event::MediaData(d) => {
                        codecs.push(d.params.spec().codec);
                        if d.mid == mid_video {
                            videos.push(d.data.to_vec());
                        } else if d.mid == mid_audio {
                            audios.push(d.data.to_vec());
                        }
                    }
                    _ => {}
                }
                continue;
            }
        };
        let espera = timeout
            .saturating_duration_since(Instant::now())
            .clamp(Duration::from_millis(1), Duration::from_millis(50));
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

    let info = get(end_http, "/info", &host);
    let info: serde_json::Value =
        serde_json::from_str(info.split_once("\r\n\r\n").unwrap().1).unwrap();
    eprintln!("info: {info}");
    eprintln!(
        "recebidos: {} quadros de vídeo, {} pacotes de áudio",
        videos.len(),
        audios.len()
    );
    drop(prova);

    assert!(conectado, "o cliente não conectou");
    assert_eq!(info["codificador"], "x264enc");
    assert_eq!(info["clientes"], 1);
    assert!(
        codecs.contains(&Codec::H264) && codecs.contains(&Codec::Opus),
        "codecs: {codecs:?}"
    );
    // O primeiro quadro que chega é um IDR completo (SPS+PPS+IDR): o envio espera o
    // quadro-chave e a conexão pede um.
    assert!(!videos.is_empty(), "nenhum vídeo recebido");
    assert!(
        h264::eh_chave_completa(&videos[0]),
        "primeiro quadro: NALs {:?}",
        h264::tipos(&videos[0])
    );
    // 6 s a 30 fps (com BWE/pacer ligados): quase todos os quadros chegam.
    assert!(
        videos.len() >= 150,
        "poucos quadros de vídeo: {}",
        videos.len()
    );
    assert!(
        audios.len() >= 500,
        "poucos pacotes de áudio: {}",
        audios.len()
    );
    assert!(audios
        .iter()
        .all(|a| opus::duracao_pacote_us(a) == Some(10_000)));
}
