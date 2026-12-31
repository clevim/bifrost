//! Transmissor sem pipeline: ofertas, STUN (srflx por um STUN falso em 127.0.0.1),
//! trickle do candidato novo, limite de espectadores e remoção.
//!
//! O STUN falso responde um endereço de documentação (192.0.2.10, TEST-NET-1) só para
//! conferir o candidato srflx no SDP; nenhum pacote é mandado para ele (é candidato
//! local, e ninguém do outro lado está rodando).

use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bifrost_media::transmissor::{ConfigTransmissor, EventoTransmissor, Transmissor};
use bifrost_media::{stun, ControleCodificador};
use str0m::media::{Direction, MediaKind};
use str0m::{Candidate, Rtc};

struct SemCodificador;
impl ControleCodificador for SemCodificador {
    fn pedir_quadro_chave(&self) {}
    fn definir_bitrate(&self, _kbps: u32) {}
}

/// Oferta de um "espectador" str0m que não vai rodar (só para o SDP).
fn oferta() -> (Rtc, UdpSocket, String) {
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let mut rtc = bifrost_media::envio::rtc_config(None).build(Instant::now());
    rtc.add_local_candidate(Candidate::host(sock.local_addr().unwrap(), "udp").unwrap());
    let mut api = rtc.sdp_api();
    api.add_media(MediaKind::Video, Direction::RecvOnly, None, None, None);
    api.add_media(MediaKind::Audio, Direction::RecvOnly, None, None, None);
    let (o, _pendente) = api.apply().unwrap();
    (rtc, sock, o.to_sdp_string())
}

fn esperar(
    rx: &flume::Receiver<EventoTransmissor>,
    f: impl Fn(&EventoTransmissor) -> bool,
) -> EventoTransmissor {
    let fim = Instant::now() + Duration::from_secs(5);
    loop {
        let resta = fim.saturating_duration_since(Instant::now());
        match rx.recv_timeout(resta) {
            Ok(e) if f(&e) => return e,
            Ok(_) => continue,
            Err(_) => panic!("evento não chegou"),
        }
    }
}

#[test]
fn ofertas_stun_e_limites() {
    let _ = env_logger::builder().is_test(true).try_init();
    let (_tx_midia, rx_midia) = flume::unbounded();
    let t = Transmissor::iniciar(
        ConfigTransmissor {
            udp: "127.0.0.1:0".parse().unwrap(),
            max_espectadores: 2,
            ..Default::default()
        },
        rx_midia,
        Arc::new(SemCodificador),
    )
    .unwrap();
    let ev = t.eventos();
    assert_eq!(t.endereco_host(), t.endereco_local());
    assert!(t.endereco_publico().is_none());

    // 1. Sem STUN: só o candidato host.
    let (_r1, _s1, o1) = oferta();
    let a1 = t.aceitar_oferta(1, &o1).unwrap();
    let host = t.endereco_host();
    assert!(
        a1.contains(&format!("{} {} typ host", host.ip(), host.port())),
        "{a1}"
    );
    assert!(!a1.contains("typ srflx"));

    // 2. STUN falso: descobre o "público" e manda o srflx por trickle ao peer 1.
    let falso = UdpSocket::bind("127.0.0.1:0").unwrap();
    let end_falso = falso.local_addr().unwrap();
    let publico: SocketAddr = "192.0.2.10:4567".parse().unwrap();
    let srv = std::thread::spawn(move || {
        falso
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut buf = [0u8; 1500];
        let (n, de) = falso.recv_from(&mut buf).unwrap();
        assert_eq!(n, 20, "binding request tem 20 bytes");
        let mut tid = [0u8; 12];
        tid.copy_from_slice(&buf[8..20]);
        falso
            .send_to(&stun::resposta_binding(&tid, publico), de)
            .unwrap();
        de
    });
    t.definir_stun(vec![format!("stun:{end_falso}")]);
    let de = srv.join().unwrap();
    assert_eq!(de, t.endereco_local(), "o STUN sai do socket da mídia");
    assert_eq!(
        esperar(&ev, |e| matches!(e, EventoTransmissor::EnderecoPublico(_))),
        EventoTransmissor::EnderecoPublico(publico)
    );
    match esperar(&ev, |e| {
        matches!(e, EventoTransmissor::CandidatoLocal { .. })
    }) {
        EventoTransmissor::CandidatoLocal { peer, candidato } => {
            assert_eq!(peer, 1);
            assert!(
                candidato.contains("192.0.2.10 4567 typ srflx"),
                "{candidato}"
            );
            assert!(Candidate::from_sdp_string(&candidato).is_ok());
        }
        _ => unreachable!(),
    }
    assert_eq!(t.endereco_publico(), Some(publico));

    // 3. Oferta nova já sai com host + srflx no answer.
    let (_r2, _s2, o2) = oferta();
    let a2 = t.aceitar_oferta(2, &o2).unwrap();
    assert!(
        a2.contains("typ host") && a2.contains("192.0.2.10 4567 typ srflx"),
        "{a2}"
    );

    // 4. Limite de espectadores; a mesma oferta do peer 2 de novo só substitui.
    let (_r3, _s3, o3) = oferta();
    let e = t.aceitar_oferta(3, &o3).unwrap_err();
    assert!(e.to_string().contains("cheio"), "{e}");
    let (_r2b, _s2b, o2b) = oferta();
    t.aceitar_oferta(2, &o2b).unwrap();

    // 5. Lixo e SDP gigante são recusados sem derrubar nada.
    assert!(t.aceitar_oferta(9, "isto não é sdp").is_err());
    assert!(t.aceitar_oferta(9, &"a".repeat(40_000)).is_err());
    t.candidato_remoto(1, "a=candidate:lixo");
    t.candidato_remoto(1, "candidate:1 1 udp 2113937151 abc.local 5000 typ host");

    // 6. Remover avisa Desconectado; remover de novo não avisa nada.
    t.remover(1);
    assert_eq!(
        esperar(&ev, |e| matches!(e, EventoTransmissor::Desconectado(_))),
        EventoTransmissor::Desconectado(1)
    );
    t.remover(1);
    let (_r4, _s4, o4) = oferta();
    t.aceitar_oferta(4, &o4)
        .expect("vaga liberada pelo remover");
    assert_eq!(t.espectadores(), 0, "ninguém conectou de verdade");
    drop(t);
}

#[test]
fn transmissor_liga_e_pausa_codificador_conforme_espectadores() {
    use std::sync::atomic::{AtomicBool, Ordering};

    struct Espiao {
        ativo: Arc<AtomicBool>,
    }
    impl ControleCodificador for Espiao {
        fn pedir_quadro_chave(&self) {}
        fn definir_bitrate(&self, _kbps: u32) {}
        fn definir_ativo(&self, ativo: bool) {
            self.ativo.store(ativo, Ordering::Relaxed);
        }
    }

    let ativo = Arc::new(AtomicBool::new(true));
    let (_tx_midia, rx_midia) = flume::unbounded();
    let t = Transmissor::iniciar(
        ConfigTransmissor {
            udp: "127.0.0.1:0".parse().unwrap(),
            ..Default::default()
        },
        rx_midia,
        Arc::new(Espiao {
            ativo: ativo.clone(),
        }),
    )
    .unwrap();

    // Sem espectadores, o transmissor pausa o codificador.
    let fim = Instant::now() + Duration::from_secs(2);
    while ativo.load(Ordering::Relaxed) {
        assert!(Instant::now() < fim, "não pausou sem espectadores");
        std::thread::sleep(Duration::from_millis(10));
    }

    // Chega oferta de um espectador: liga o codificador imediatamente.
    let (_r1, _s1, o1) = oferta();
    t.aceitar_oferta(1, &o1).unwrap();
    let fim = Instant::now() + Duration::from_secs(2);
    while !ativo.load(Ordering::Relaxed) {
        assert!(Instant::now() < fim, "não ligou ao receber oferta");
        std::thread::sleep(Duration::from_millis(10));
    }

    // Último espectador sai: volta a pausar.
    t.remover(1);
    let fim = Instant::now() + Duration::from_secs(2);
    while ativo.load(Ordering::Relaxed) {
        assert!(Instant::now() < fim, "não pausou depois que o último saiu");
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(t);
}
