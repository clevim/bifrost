//! Diagnóstico: captura só o áudio de um programa e mostra quantos blocos chegam.
//! `cargo run -p bifrost-audio --example captura -- NOME [segundos]`
//! (`NOME` = `-` captura tudo menos o próprio processo, o modo `TudoMenos`.)
use std::time::{Duration, Instant};

fn main() {
    env_logger::init();
    let mut a = std::env::args().skip(1);
    let nome = a.next().expect("uso: captura NOME [segundos]");
    let seg: u64 = a.next().and_then(|s| s.parse().ok()).unwrap_or(5);
    let t0 = Instant::now();
    let selecao = if nome == "-" {
        bifrost_audio::Selecao::TudoMenos(vec![])
    } else {
        bifrost_audio::Selecao::So(vec![bifrost_audio::Filtro::nome(&nome)])
    };
    let c = bifrost_audio::CapturaAudio::programas(selecao).expect("captura");
    eprintln!("captura criada em {:?}", t0.elapsed());
    let fim = Instant::now() + Duration::from_secs(seg);
    let mut n = 0u64;
    let mut pico = 0f32;
    while Instant::now() < fim {
        if let Ok(b) = c.blocos().recv_timeout(Duration::from_millis(200)) {
            n += 1;
            pico = b.amostras.iter().fold(pico, |m, x| m.max(x.abs()));
        }
    }
    eprintln!("{n} blocos de 10 ms em {seg} s, pico {pico:.3}");
}
