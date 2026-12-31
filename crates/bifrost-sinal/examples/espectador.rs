//! Espectador de teste: entra numa sala pelo link de quem assiste e assiste todas as
//! transmissões que estiverem no ar, mostrando os eventos e as estatísticas.
//!
//! ```sh
//! cargo run -p bifrost-server -- --dev                       # num terminal
//! cargo run -p bifrost-sinal --example emissor               # noutro (imprime o link)
//! cargo run -p bifrost-sinal --example espectador -- LINK    # noutro
//! ```
//!
//! Ctrl+C sai educadamente (`sair` + Close). `--abrupto` sai como um processo que morre
//! sem fechar nada (o runtime é derrubado com a conexão aberta), para testar o servidor.
//! `--por N` sai sozinho depois de N segundos. `--udp IP:PORTA` (padrão `0.0.0.0:0`) é o
//! socket da mídia. Logs de cada mensagem: `RUST_LOG=bifrost_sinal=trace`.

use std::collections::HashMap;
use std::time::Duration;

use bifrost_media::receptor::{ConfigReceptor, EventoReceptor};
use bifrost_sinal::{Conexao, ConfigEspectador, Entrada, Espectador, EventoEspectador};

/// `http://host:porta/sala/SALA#c=CONVITE` → (base, sala, convite).
fn ler_link(link: &str) -> Option<(String, String, String)> {
    let (antes, convite) = link.split_once("#c=")?;
    let (base, sala) = antes.split_once("/sala/")?;
    Some((base.to_string(), sala.to_string(), convite.to_string()))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info,str0m=warn"))
        .init();
    let mut link = None;
    let mut abrupto = false;
    let mut por: Option<Duration> = None;
    let mut nome = "espectador".to_string();
    let mut udp = "0.0.0.0:0".to_string();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--abrupto" => abrupto = true,
            "--por" => por = Some(Duration::from_secs(args.next().ok_or("falta N")?.parse()?)),
            "--nome" => nome = args.next().ok_or("falta o nome")?,
            "--udp" => udp = args.next().ok_or("falta IP:PORTA")?,
            outro if link.is_none() => link = Some(outro.to_string()),
            outro => return Err(format!("argumento desconhecido: {outro}").into()),
        }
    }
    let (base, sala, convite) =
        ler_link(&link.ok_or("passe o link de quem assiste")?).ok_or("link inválido")?;
    let rt = tokio::runtime::Runtime::new()?;
    rt.block_on(async move {
        let esp = Espectador::iniciar_com_receptor(
            ConfigEspectador {
                conexao: Conexao::nova(base),
                entrada: Entrada {
                    sala,
                    convite,
                    nome,
                    upload_kbps: None,
                    ajuda_transmitir: false,
                    camera: false,
                },
                reconectar: true,
            },
            ConfigReceptor {
                udp: udp.parse().expect("--udp IP:PORTA"),
                ..Default::default()
            },
        );
        let eventos = esp.eventos();
        let mut abertos = HashMap::new();
        let mut tique = tokio::time::interval(Duration::from_secs(5));
        let fim = async {
            match por {
                Some(t) => tokio::time::sleep(t).await,
                None => std::future::pending().await,
            }
        };
        tokio::pin!(fim);
        loop {
            tokio::select! {
                e = eventos.recv_async() => match e {
                    Ok(EventoEspectador::Encerrado) | Err(_) => break,
                    Ok(EventoEspectador::TransmissaoNoAr { emissor, nome, .. }) => {
                        println!("no ar: {emissor} ({nome})");
                        let t0 = std::time::Instant::now();
                        match esp.assistir(emissor) {
                            Ok(a) => {
                                // Quanto demora a ligar e a primeira imagem.
                                let ev = a.receptor.eventos();
                                tokio::spawn(async move {
                                    while let Ok(e) = ev.recv_async().await {
                                        match e {
                                            EventoReceptor::Conectado => println!(
                                                "{emissor}: conectado em {} ms",
                                                t0.elapsed().as_millis()
                                            ),
                                            EventoReceptor::PrimeiroQuadro => println!(
                                                "{emissor}: primeira imagem em {} ms",
                                                t0.elapsed().as_millis()
                                            ),
                                            _ => {}
                                        }
                                    }
                                });
                                abertos.insert(emissor, a);
                            }
                            Err(e) => println!("não deu para assistir {emissor}: {e}"),
                        }
                    }
                    Ok(EventoEspectador::TransmissaoFora { emissor }) => {
                        println!("fora do ar: {emissor}");
                        abertos.remove(&emissor);
                    }
                    Ok(e) => println!("{e:?}"),
                },
                _ = tique.tick() => {
                    for (e, a) in &abertos {
                        println!(
                            "{e}: conectado={} quadros={}",
                            a.receptor.conectado(),
                            a.receptor.quadros_decodificados()
                        );
                    }
                }
                _ = &mut fim => break,
                _ = tokio::signal::ctrl_c() => break,
            }
        }
        if abrupto {
            println!("saindo sem fechar (como um processo que morre)");
            // O runtime cai com a conexão aberta: as tarefas somem sem `sair` nem Close.
            std::mem::forget(abertos);
            std::mem::forget(esp);
        } else {
            println!("saindo…");
            drop(abertos);
            esp.sair().await;
        }
    });
    // Soltar o runtime derruba as tarefas que sobraram (no modo abrupto, a do espectador).
    drop(rt);
    Ok(())
}
