//! Emissor de teste: cria uma sala pela API, transmite a imagem e o som de teste
//! (videotestsrc + senoide, x264) e mostra o link para abrir no navegador.
//!
//! ```sh
//! cargo run -p bifrost-server -- --dev            # num terminal
//! cargo run -p bifrost-sinal --example emissor    # noutro; abra o link que aparecer
//! ```
//!
//! Opções: `--servidor URL` (padrão `http://127.0.0.1:8090`), `--udp IP:PORTA`
//! (padrão `0.0.0.0:0`), `--hardware` (usa o melhor codificador da máquina em vez do
//! x264), `--nome NOME`, `--tamanho 1280x720`, `--frequencia HZ` (do seno de teste),
//! `--manter-sala` (ao sair, não encerra a sala criada: quem assiste continua nela).
//! Pelo Cloudflare Access: `BIFROST_CF_ID` e `BIFROST_CF_SEGREDO` (service token).
//!
//! Várias transmissões na mesma sala: o primeiro emissor imprime a linha para os
//! outros (`--sala SALA --convite CONVITE_DE_EMISSOR`), que entram nela em vez de
//! criar outra.

use std::sync::Arc;

use bifrost_media::pipeline::{ConfigPipeline, FonteAudio, FonteVideo, Pipeline};
use bifrost_media::transmissor::{ConfigTransmissor, Transmissor};
use bifrost_media::Codificador;
use bifrost_sinal::{Api, Conexao, ConfigEmissor, Emissor, Entrada, EventoEmissor};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info,str0m=warn"))
        .init();
    let mut servidor = "http://127.0.0.1:8090".to_string();
    let mut udp = "0.0.0.0:0".to_string();
    let mut hardware = false;
    let mut nome = "teste".to_string();
    let mut tamanho = (1280u32, 720u32);
    let mut frequencia = 440.0f64;
    let mut sala_existente: Option<(String, String)> = None;
    let mut manter_sala = false;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--servidor" => servidor = args.next().ok_or("falta a URL")?,
            "--udp" => udp = args.next().ok_or("falta IP:PORTA")?,
            "--hardware" => hardware = true,
            "--manter-sala" => manter_sala = true,
            "--nome" => nome = args.next().ok_or("falta o nome")?,
            "--tamanho" => {
                let t = args.next().ok_or("falta LARGURAxALTURA")?;
                let (l, a) = t.split_once('x').ok_or("tamanho é LARGURAxALTURA")?;
                tamanho = (l.parse()?, a.parse()?);
            }
            "--frequencia" => frequencia = args.next().ok_or("falta a frequência")?.parse()?,
            "--sala" => {
                let s = args.next().ok_or("falta a sala")?;
                sala_existente = Some((s, String::new()));
            }
            "--convite" => {
                let c = args.next().ok_or("falta o convite")?;
                let s = sala_existente
                    .take()
                    .map(|(s, _)| s)
                    .ok_or("--sala vem antes")?;
                sala_existente = Some((s, c));
            }
            outro => return Err(format!("argumento desconhecido: {outro}").into()),
        }
    }
    let mut con = Conexao::nova(servidor);
    if let (Ok(id), Ok(seg)) = (
        std::env::var("BIFROST_CF_ID"),
        std::env::var("BIFROST_CF_SEGREDO"),
    ) {
        con.cabecalhos.push(("CF-Access-Client-Id".into(), id));
        con.cabecalhos.push(("CF-Access-Client-Secret".into(), seg));
    }

    let api = Api::nova(con.clone())?;
    let (sala, convite_emissor, criou) = match sala_existente {
        Some((s, c)) if !c.is_empty() => (s, c, false),
        Some(_) => return Err("--sala precisa de --convite".into()),
        None => {
            let s = api.criar_sala().await?;
            let link = api.link_espectador(&s.sala, &s.convite_espectador)?;
            println!("\nLink de quem assiste:\n\n  {link}\n");
            println!(
                "Para transmitir junto (outra tela na mesma sala):\n\n  \
                 --sala {} --convite {}\n",
                s.sala, s.convite_emissor
            );
            (s.sala, s.convite_emissor, true)
        }
    };

    let (pipeline, rx) = Pipeline::iniciar(ConfigPipeline {
        video: Some(FonteVideo::Teste {
            largura: tamanho.0,
            altura: tamanho.1,
            fps: 30,
            padrao: "ball".into(),
        }),
        audio: Some(FonteAudio::Teste { frequencia }),
        codificador: (!hardware).then_some(Codificador::X264),
        bitrate_kbps: 4000,
        ..Default::default()
    })?;
    println!("codificador: {:?}", pipeline.codificador());
    let transmissor = Arc::new(Transmissor::iniciar(
        ConfigTransmissor {
            udp: udp.parse()?,
            ..Default::default()
        },
        rx,
        pipeline.controle(),
    )?);
    let emissor = Emissor::iniciar(
        ConfigEmissor {
            conexao: con,
            entrada: Entrada {
                sala: sala.clone(),
                convite: convite_emissor,
                nome,
                upload_kbps: None,
                ajuda_transmitir: false,
                camera: false,
            },
            reconectar: true,
            usar_stun_do_servidor: true,
        },
        transmissor.clone(),
    );
    let eventos = emissor.eventos();
    loop {
        tokio::select! {
            e = eventos.recv_async() => match e {
                Ok(EventoEmissor::Encerrado) | Err(_) => break,
                Ok(e) => println!("{e:?}"),
            },
            _ = tokio::signal::ctrl_c() => {
                println!("saindo…");
                emissor.sair().await;
                if criou && !manter_sala {
                    let _ = api.encerrar_sala(&sala).await;
                }
                break;
            }
        }
    }
    drop(transmissor);
    drop(pipeline);
    Ok(())
}
