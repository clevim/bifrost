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
//! x264). Pelo Cloudflare Access: `BIFROST_CF_ID` e `BIFROST_CF_SEGREDO` (service token).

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
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--servidor" => servidor = args.next().ok_or("falta a URL")?,
            "--udp" => udp = args.next().ok_or("falta IP:PORTA")?,
            "--hardware" => hardware = true,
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
    let sala = api.criar_sala().await?;
    let link = api.link_espectador(&sala.sala, &sala.convite_espectador)?;
    println!("\nLink de quem assiste:\n\n  {link}\n");

    let (pipeline, rx) = Pipeline::iniciar(ConfigPipeline {
        video: Some(FonteVideo::Teste {
            largura: 1280,
            altura: 720,
            fps: 30,
            padrao: "ball".into(),
        }),
        audio: Some(FonteAudio::Teste { frequencia: 440.0 }),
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
                sala: sala.sala.clone(),
                convite: sala.convite_emissor.clone(),
                nome: "teste".into(),
                upload_kbps: None,
                ajuda_transmitir: false,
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
                let _ = api.encerrar_sala(&sala.sala).await;
                break;
            }
        }
    }
    drop(transmissor);
    drop(pipeline);
    Ok(())
}
