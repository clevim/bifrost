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

/// O que o cliente str0m recebeu.
struct Recebido {
    conectado: bool,
    videos: Vec<Vec<u8>>,
    audios: Vec<Vec<u8>>,
    codecs: Vec<Codec>,
}

/// Cliente str0m no papel do navegador: offer por HTTP, mídia por UDP durante `duracao`.
fn receber(end_http: SocketAddr, duracao: Duration) -> Recebido {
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
    let fim = Instant::now() + duracao;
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
    Recebido {
        conectado,
        videos,
        audios,
        codecs,
    }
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

    let Recebido {
        conectado,
        videos,
        audios,
        codecs,
    } = receber(end_http, Duration::from_secs(6));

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

/// Decodifica os pacotes Opus (estéreo, 48 kHz) e devolve o pico de cada pacote.
#[cfg(target_os = "linux")]
fn picos_opus(pacotes: &[Vec<u8>]) -> Vec<f32> {
    use gstreamer as gst;
    use gstreamer::prelude::*;
    use gstreamer_app as gst_app;

    gst::init().unwrap();
    let caps = gst::Caps::builder("audio/x-opus")
        .field("channel-mapping-family", 0i32)
        .field("channels", 2i32)
        .field("rate", 48_000i32)
        .build();
    let fonte = gst_app::AppSrc::builder()
        .caps(&caps)
        .format(gst::Format::Time)
        .build();
    let dec = gst::ElementFactory::make("opusdec")
        .build()
        .expect("opusdec");
    let conv = gst::ElementFactory::make("audioconvert").build().unwrap();
    let saida = gst_app::AppSink::builder()
        .caps(
            &gst::Caps::builder("audio/x-raw")
                .field("format", "F32LE")
                .field("channels", 2i32)
                .build(),
        )
        .sync(false)
        .build();
    let p = gst::Pipeline::new();
    p.add_many([fonte.upcast_ref(), &dec, &conv, saida.upcast_ref()])
        .unwrap();
    gst::Element::link_many([fonte.upcast_ref(), &dec, &conv, saida.upcast_ref()]).unwrap();
    p.set_state(gst::State::Playing).unwrap();
    for (i, pac) in pacotes.iter().enumerate() {
        let mut b = gst::Buffer::from_slice(pac.clone());
        {
            let b = b.get_mut().unwrap();
            b.set_pts(gst::ClockTime::from_mseconds(10 * i as u64));
            b.set_duration(gst::ClockTime::from_mseconds(10));
        }
        fonte.push_buffer(b).unwrap();
    }
    fonte.end_of_stream().unwrap();
    let mut picos = Vec::new();
    while let Ok(a) = saida.pull_sample() {
        let Some(buf) = a.buffer() else { continue };
        let m = buf.map_readable().unwrap();
        let pico = m
            .as_slice()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b).abs())
            .fold(0f32, f32::max);
        picos.push(pico);
    }
    p.set_state(gst::State::Null).unwrap();
    picos
}

/// Vídeo de teste + **áudio real** de um programa pelo PipeWire (sem portal): o Opus que
/// chega no cliente tem que ter som. Pula se não houver PipeWire.
#[cfg(target_os = "linux")]
#[test]
fn prova1_teste_video_com_audio_real() {
    use std::process::{Command, Stdio};
    let _ = env_logger::builder().is_test(true).try_init();
    let tem_pw = Command::new("pw-cli")
        .args(["info", "0"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !tem_pw {
        eprintln!("sem PipeWire (`pw-cli info 0` falhou): teste pulado");
        return;
    }
    // O "programa": 440 Hz num pipewiresink com nome único.
    let nome = format!("tocador-prova-{}", std::process::id());
    let tocador = Command::new("gst-launch-1.0")
        .args([
            "-q",
            "audiotestsrc",
            "is-live=true",
            "freq=440",
            "volume=0.5",
            "!",
            "audioconvert",
            "!",
            "pipewiresink",
            &format!("stream-properties=props,application.name={nome},media.name=prova"),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("gst-launch-1.0");
    // Morre mesmo se um `assert!` abaixo falhar: senão fica tocando para sempre.
    let tocador = Tocador(tocador);
    // Espera o programa aparecer para o PipeWire.
    let fim = Instant::now() + Duration::from_secs(5);
    while !bifrost_audio::listar_programas()
        .unwrap_or_default()
        .iter()
        .any(|p| p.nome == nome)
    {
        assert!(Instant::now() < fim, "o tocador não apareceu");
        std::thread::sleep(Duration::from_millis(100));
    }

    let prova = bifrost_prova::iniciar(Opcoes {
        teste_video: true,
        programas: vec![nome.clone()],
        codificador: Some("x264enc".into()),
        bitrate_kbps: 1500,
        porta: 0,
        ip_udp: Some("127.0.0.1".parse().unwrap()),
        ..Default::default()
    })
    .expect("prova inicia");
    let r = receber(prova.http.endereco, Duration::from_secs(4));
    drop(prova);
    drop(tocador);

    assert!(r.conectado, "o cliente não conectou");
    assert!(!r.videos.is_empty(), "nenhum vídeo recebido");
    assert!(
        r.audios.len() >= 300,
        "poucos pacotes de áudio: {}",
        r.audios.len()
    );
    assert!(r
        .audios
        .iter()
        .all(|a| opus::duracao_pacote_us(a) == Some(10_000)));
    let picos = picos_opus(&r.audios);
    let com_som = picos.iter().filter(|p| **p > 0.1).count();
    let maior = picos.iter().copied().fold(0f32, f32::max);
    eprintln!(
        "áudio real: {} pacotes Opus, {} decodificados, {com_som} com som, pico {maior:.3}",
        r.audios.len(),
        picos.len()
    );
    // Quase tudo com som (o começo pode ter um pouco de silêncio até o link entrar).
    assert!(
        com_som_suficiente(com_som, picos.len()),
        "pouco som no Opus: {com_som} de {}",
        picos.len()
    );
}

#[cfg(target_os = "linux")]
fn com_som_suficiente(com_som: usize, total: usize) -> bool {
    total > 0 && com_som * 10 >= total * 8
}

struct Tocador(std::process::Child);

impl Drop for Tocador {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
