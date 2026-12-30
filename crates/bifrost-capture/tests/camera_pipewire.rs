//! Câmera pelo PipeWire de verdade (sem portal: a reserva), com uma "câmera" de teste
//! (`videotestsrc ! pipewiresink mode=provide` com `media.role=Camera`): a listagem acha o
//! nó pelo nome, e dois consumidores do mesmo nó, cada um no seu remote
//! ([`bifrost_capture::SessaoCamera::novo_remote`]), recebem quadros ao mesmo tempo (no
//! HEAD antigo a listagem e a transmissão dividiam o mesmo socket).
//!
//! Precisa de um PipeWire em `XDG_RUNTIME_DIR` (ex.: o dos testes do bifrost-audio, em
//! `/tmp/xdg`) e do plugin pipewire do GStreamer; sem eles o teste avisa e passa.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bifrost_capture::OrigemCamera;
use gstreamer as gst;
use gstreamer::prelude::*;

fn ha_pipewire() -> bool {
    let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") else {
        return false;
    };
    std::os::unix::net::UnixStream::connect(std::path::Path::new(&dir).join("pipewire-0")).is_ok()
}

/// A pipeline e o remote que ela usa (fica aberto enquanto ela existir).
struct Pipeline(
    gst::Pipeline,
    #[allow(dead_code)] Option<std::os::fd::OwnedFd>,
);

impl Drop for Pipeline {
    fn drop(&mut self) {
        let _ = self.0.set_state(gst::State::Null);
    }
}

/// Um consumidor do nó: conta os quadros que chegam. `Err` = o PipeWire ainda não ligou
/// (o nó acabou de nascer e o WirePlumber pode não ter visto ainda: "target not found").
fn consumidor(
    fd: std::os::fd::OwnedFd,
    no: u32,
    contador: Arc<AtomicU64>,
) -> Result<Pipeline, gst::StateChangeError> {
    use std::os::fd::AsRawFd;
    let p = gst::parse::launch(&format!(
        // Com caps de vídeo: com o fakesink (caps ANY) o pipewiresrc não diz que é vídeo e o
        // WirePlumber não liga o stream ao nó de vídeo ("target not found").
        "pipewiresrc fd={} path={no} ! video/x-raw ! fakesink name=fim sync=false",
        fd.as_raw_fd()
    ))
    .unwrap()
    .downcast::<gst::Pipeline>()
    .unwrap();
    let pad = p.by_name("fim").unwrap().static_pad("sink").unwrap();
    pad.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
        contador.fetch_add(1, Ordering::Relaxed);
        gst::PadProbeReturn::Ok
    });
    let p = Pipeline(p, Some(fd));
    p.0.set_state(gst::State::Playing)?;
    Ok(p)
}

/// Tenta por até 5 s (o nó da câmera de teste acabou de aparecer).
async fn consumidor_com_espera(
    abrir_fd: impl Fn() -> std::os::fd::OwnedFd,
    no: u32,
    contador: Arc<AtomicU64>,
) -> Pipeline {
    let fim = Instant::now() + Duration::from_secs(5);
    loop {
        match consumidor(abrir_fd(), no, contador.clone()) {
            Ok(p) => return p,
            Err(e) if Instant::now() < fim => {
                eprintln!("consumidor ainda não ligou ({e}); tentando de novo");
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            Err(e) => panic!("consumidor não ligou em 5 s: {e}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn camera_do_pipewire_com_dois_consumidores() {
    let _ = env_logger::builder().is_test(true).try_init();
    if !ha_pipewire() || gst::init().is_err() || gst::ElementFactory::find("pipewiresink").is_none()
    {
        eprintln!("sem PipeWire ou sem o plugin pipewire do GStreamer aqui; pulando");
        return;
    }
    // Sem portal (barramento inexistente): tem que ir à reserva, o PipeWire direto.
    std::env::set_var("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nao/existe/bus");
    std::env::remove_var("PIPEWIRE_REMOTE");

    let nome = format!("Camera de teste Bifrost {}", std::process::id());
    let cam = gst::parse::launch(&format!(
        "videotestsrc is-live=true pattern=ball ! \
         video/x-raw,format=YUY2,width=640,height=480,framerate=30/1 ! \
         pipewiresink mode=provide \
         stream-properties=\"props,media.role=Camera,media.class=Video/Source,node.description=(string)\\\"{nome}\\\"\""
    ))
    .unwrap()
    .downcast::<gst::Pipeline>()
    .unwrap();
    let cam = Pipeline(cam, None);
    cam.0.set_state(gst::State::Playing).unwrap();

    // O nó aparece em alguns instantes.
    let fim = Instant::now() + Duration::from_secs(10);
    let sessao = loop {
        match bifrost_capture::pedir_camera().await {
            Ok(s) if s.cameras.iter().any(|(_, n)| *n == nome) => break s,
            r => {
                assert!(
                    Instant::now() < fim,
                    "a câmera de teste não apareceu: {:?}",
                    r.map(|s| s.cameras.into_iter().map(|c| c.1).collect::<Vec<_>>())
                        .err()
                );
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    };
    assert_eq!(sessao.origem, OrigemCamera::PipeWire);
    let (fonte, _) = sessao.cameras.iter().find(|(_, n)| *n == nome).unwrap();
    let no = fonte.no;

    // "Transmissão" no remote da sessão e outro consumidor num remote novo, juntos.
    let quadros_tx = Arc::new(AtomicU64::new(0));
    let _tx = consumidor_com_espera(|| fonte.duplicar_fd().unwrap(), no, quadros_tx.clone()).await;
    let quadros_outro = Arc::new(AtomicU64::new(0));
    let outro_fd = sessao.novo_remote().await.unwrap();
    let _outro =
        consumidor_com_espera(|| outro_fd.try_clone().unwrap(), no, quadros_outro.clone()).await;

    let fim = Instant::now() + Duration::from_secs(10);
    while (quadros_tx.load(Ordering::Relaxed) < 15 || quadros_outro.load(Ordering::Relaxed) < 15)
        && Instant::now() < fim
    {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (a, b) = (
        quadros_tx.load(Ordering::Relaxed),
        quadros_outro.load(Ordering::Relaxed),
    );
    assert!(
        a >= 15 && b >= 15,
        "quadros: transmissão {a}, outro consumidor {b}"
    );
}
