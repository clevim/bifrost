//! `bifrost-prova`: provas de risco da etapa 0.
//!
//! ```text
//! bifrost-prova linux-navegador [--teste | --teste-video] [--programa NOME]... [--excluir NOME]...
//!               [--sem-discord] [--microfone] [--camera] [--codificador FABRICA]
//!               [--bitrate KBPS] [--porta N] [--udp IP] [--sem-bwe] [--sem-dmabuf]
//!               [--duracao SEG]
//! bifrost-prova listar-programas
//! bifrost-prova listar-codificadores
//! ```

use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use bifrost_prova::Opcoes;

const AJUDA: &str = "\
uso:
  bifrost-prova linux-navegador [opções]   prova 1: tela + áudio de programa → navegador
  bifrost-prova listar-programas           programas com som aberto no PipeWire
  bifrost-prova listar-codificadores       codificadores H.264 que funcionam aqui

opções de linux-navegador:
  --teste               fontes de teste (sem portal nem PipeWire)
  --teste-video         vídeo de teste (sem portal) + áudio real dos programas (PipeWire)
  --programa NOME       capturar só este programa (pode repetir; casa por nome/binário)
  --excluir NOME        com áudio de tudo: deixar este de fora (pode repetir)
  --sem-discord         com áudio de tudo: deixar o Discord de fora
  --microfone           mandar o microfone como segunda faixa
  --camera              câmera (portal Camera) em vez da tela
  --codificador NOME    forçar vah264enc, vah264lpenc, vaapih264enc, nvcudah264enc, nvh264enc,
                        nvautogpuh264enc, qsvh264enc ou x264enc
  --bitrate KBPS        bitrate inicial do vídeo (padrão 6000)
  --porta N             porta HTTP em 127.0.0.1 (padrão 8640)
  --udp IP              IP do socket WebRTC (padrão: IP da rede local)
  --sem-bwe             não ajustar o bitrate pela estimativa de banda
  --sem-dmabuf          não tentar DMA-BUF (memória comum desde o início)
  --duracao SEG         encerrar sozinho depois de SEG segundos
";

fn valor(args: &mut impl Iterator<Item = String>, nome: &str) -> Result<String, String> {
    args.next()
        .ok_or_else(|| format!("{nome} precisa de um valor"))
}

fn linux_navegador(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let mut op = Opcoes::default();
    let mut duracao = None;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--teste" => op.teste = true,
            "--teste-video" => op.teste_video = true,
            "--programa" => op.programas.push(valor(&mut args, &a)?),
            "--excluir" => op.excluir.push(valor(&mut args, &a)?),
            "--sem-discord" => op.sem_discord = true,
            "--microfone" => op.microfone = true,
            "--camera" => op.camera = true,
            "--codificador" => op.codificador = Some(valor(&mut args, &a)?),
            "--bitrate" => {
                op.bitrate_kbps = valor(&mut args, &a)?
                    .parse()
                    .map_err(|_| "bitrate inválido")?
            }
            "--porta" => {
                op.porta = valor(&mut args, &a)?
                    .parse()
                    .map_err(|_| "porta inválida")?
            }
            "--udp" => op.ip_udp = Some(valor(&mut args, &a)?.parse().map_err(|_| "IP inválido")?),
            "--sem-bwe" => op.bwe = false,
            "--sem-dmabuf" => op.sem_dmabuf = true,
            "--duracao" => {
                duracao = Some(Duration::from_secs(
                    valor(&mut args, &a)?
                        .parse()
                        .map_err(|_| "duração inválida")?,
                ))
            }
            "-h" | "--help" => {
                print!("{AJUDA}");
                return Ok(());
            }
            outro => return Err(format!("opção desconhecida: {outro}\n\n{AJUDA}")),
        }
    }

    let prova = bifrost_prova::iniciar(op)?;
    let cod = prova
        .pipeline
        .codificador()
        .map(|c| c.fabrica())
        .unwrap_or("nenhum");
    println!("codificador: {cod}");
    println!("WebRTC (UDP): {}", prova.servidor.endereco());
    println!("abra no navegador: {}", prova.url());
    println!("Ctrl+C para sair.");

    let inicio = Instant::now();
    let mut ultimo = (0u64, 0u64);
    loop {
        std::thread::sleep(Duration::from_secs(5));
        if let Some(e) = prova.pipeline.erro() {
            return Err(format!("a pipeline parou: {e}"));
        }
        let e = &prova.pipeline.estatisticas;
        let q = e.quadros_video.load(Ordering::Relaxed);
        let b = e.bytes_video.load(Ordering::Relaxed);
        println!(
            "[{:>4}s] {} cliente(s) · {:.1} fps · {:.0} kbit/s · iguais pulados {} · áudio {} pacotes",
            inicio.elapsed().as_secs(),
            prova.servidor.clientes(),
            (q - ultimo.0) as f64 / 5.0,
            (b - ultimo.1) as f64 * 8.0 / 5.0 / 1000.0,
            e.iguais_descartados.load(Ordering::Relaxed),
            e.pacotes_audio.load(Ordering::Relaxed),
        );
        ultimo = (q, b);
        if duracao.is_some_and(|d| inicio.elapsed() >= d) {
            return Ok(());
        }
    }
}

fn main() -> ExitCode {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    let mut args = std::env::args().skip(1);
    let r = match args.next().as_deref() {
        Some("linux-navegador") => linux_navegador(args),
        Some("listar-programas") => bifrost_audio::listar_programas()
            .map_err(|e| e.to_string())
            .map(|v| {
                if v.is_empty() {
                    println!("nenhum programa com saída de som aberta");
                }
                for p in v {
                    println!(
                        "{:<24} binário={:<16} pid={:<7} nó={:<5} {}",
                        p.nome,
                        p.binario.unwrap_or_default(),
                        p.pid.map(|p| p.to_string()).unwrap_or_default(),
                        p.id_no,
                        p.midia.unwrap_or_default()
                    );
                }
            }),
        Some("listar-codificadores") => bifrost_media::iniciar_gst()
            .map_err(|e| e.to_string())
            .map(|()| {
                for c in bifrost_media::Codificador::ORDEM {
                    let existe = gstreamer_existe(c.fabrica());
                    let ok = existe && c.testar();
                    println!(
                        "{:<14} {}",
                        c.fabrica(),
                        if ok {
                            "funciona"
                        } else if existe {
                            "existe, mas não inicializa"
                        } else {
                            "não instalado"
                        }
                    );
                }
            }),
        Some("-h" | "--help") | None => {
            print!("{AJUDA}");
            Ok(())
        }
        Some(outro) => Err(format!("comando desconhecido: {outro}\n\n{AJUDA}")),
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("erro: {e}");
            ExitCode::FAILURE
        }
    }
}

fn gstreamer_existe(fabrica: &str) -> bool {
    bifrost_media::codificador::existe(fabrica)
}
