//! Pipeline com fontes de teste e x264enc: saem H.264 válido e Opus de 10 ms.

use std::time::{Duration, Instant};

use bifrost_media::pipeline::{ConfigPipeline, FonteAudio, FonteVideo, Pipeline};
use bifrost_media::{h264, opus, Codificador, TipoMidia};

fn coletar(
    rx: &flume::Receiver<bifrost_media::QuadroCodificado>,
    dur: Duration,
) -> Vec<bifrost_media::QuadroCodificado> {
    let fim = Instant::now() + dur;
    let mut v = Vec::new();
    while let Some(resta) = fim.checked_duration_since(Instant::now()) {
        if let Ok(q) = rx.recv_timeout(resta) {
            v.push(q);
        }
    }
    v
}

#[test]
fn x264_e_opus() {
    let _ = env_logger::builder().is_test(true).try_init();
    let cfg = ConfigPipeline {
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
    };
    let (p, rx) = Pipeline::iniciar(cfg).expect("pipeline");
    assert_eq!(p.codificador(), Some(Codificador::X264));
    let q = coletar(&rx, Duration::from_secs(2));
    // Pede um IDR no meio e confere que chega.
    let chaves_antes = q
        .iter()
        .filter(|q| q.tipo == TipoMidia::Video && q.chave)
        .count();
    p.pedir_quadro_chave();
    p.definir_bitrate(800);
    let q2 = coletar(&rx, Duration::from_secs(1));
    assert!(p.erro().is_none(), "erro: {:?}", p.erro());
    drop(p);

    let video: Vec<_> = q.iter().filter(|q| q.tipo == TipoMidia::Video).collect();
    let audio: Vec<_> = q.iter().filter(|q| q.tipo == TipoMidia::Audio).collect();
    assert!(
        video.len() >= 30,
        "poucos quadros de vídeo: {}",
        video.len()
    );
    assert!(
        h264::eh_chave_completa(&video[0].dados),
        "primeiro quadro não é SPS+PPS+IDR: {:?}",
        h264::tipos(&video[0].dados)
    );
    assert_eq!(chaves_antes, 1, "GOP longo: só o primeiro quadro é chave");
    assert!(
        video.windows(2).all(|w| w[1].pts_ns > w[0].pts_ns),
        "pts crescente"
    );
    assert!(
        audio.len() >= 150,
        "poucos pacotes de áudio: {}",
        audio.len()
    );
    for a in &audio {
        assert_eq!(
            opus::duracao_pacote_us(&a.dados),
            Some(10_000),
            "pacote opus não é de 10 ms"
        );
        assert!(opus::estereo(&a.dados));
    }
    // Carimbo monotônico: perto de agora.
    let agora = bifrost_media::agora_ns();
    eprintln!(
        "agora {agora} pts {} audio {}",
        video.last().unwrap().pts_ns,
        audio.last().unwrap().pts_ns
    );
    assert!(agora.abs_diff(video.last().unwrap().pts_ns) < 5_000_000_000);
    let chaves_depois = q2
        .iter()
        .filter(|q| q.tipo == TipoMidia::Video && q.chave)
        .count();
    assert!(chaves_depois >= 1, "o pedido de quadro-chave não gerou IDR");
    assert!(q2
        .iter()
        .filter(|q| q.tipo == TipoMidia::Video && q.chave)
        .all(|q| h264::eh_chave_completa(&q.dados)));
}

#[test]
fn tela_parada_nao_gasta() {
    let _ = env_logger::builder().is_test(true).try_init();
    let cfg = ConfigPipeline {
        // Imagem parada: todo quadro igual.
        video: Some(FonteVideo::Teste {
            largura: 640,
            altura: 360,
            fps: 30,
            padrao: "blue".into(),
        }),
        codificador: Some(Codificador::X264),
        manter_vivo: 1000,
        ..Default::default()
    };
    let (p, rx) = Pipeline::iniciar(cfg).expect("pipeline");
    let q = coletar(&rx, Duration::from_millis(3300));
    let iguais = p
        .estatisticas
        .iguais_descartados
        .load(std::sync::atomic::Ordering::Relaxed);
    eprintln!(
        "iguais {iguais} excesso {}",
        p.estatisticas
            .excesso_fps_descartados
            .load(std::sync::atomic::Ordering::Relaxed)
    );
    drop(p);
    // 3,3 s a 30 fps = ~99 quadros; passam só o primeiro e um por segundo.
    assert!(
        (3..=6).contains(&q.len()),
        "quadros codificados: {}",
        q.len()
    );
    assert!(iguais >= 80, "iguais descartados: {iguais}");
    // Os de "nada mudou" são minúsculos.
    for x in &q[1..] {
        assert!(
            x.dados.len() < 2000,
            "quadro sem mudança grande demais: {} bytes",
            x.dados.len()
        );
    }
}
