//! Prova 2 do plano: captura o monitor principal e o áudio de um programa, codifica em H.264
//! e grava `prova.h264` (Annex-B) e `prova.pcm` (f32le 48 kHz estéreo) por alguns segundos.
//!
//! Uso (no Windows):
//!
//! ```text
//! cargo run -p bifrost-win --example prova_windows --release -- --programa spotify.exe
//! cargo run -p bifrost-win --example prova_windows --release -- --listar
//! ```
//!
//! Opções:
//! - `--programa NOME.exe`  áudio só desse programa (e filhos). Sem isso: tudo menos esta prova.
//! - `--sistema`            áudio de tudo (loopback clássico da saída padrão).
//! - `--segundos N`         duração (padrão 10).
//! - `--fps N`              fps nominal do encoder (padrão 60).
//! - `--kbps N`             bitrate (padrão 8000).
//! - `--software`           força o encoder de software da Microsoft.
//! - `--listar`             só lista monitores, janelas e programas com áudio.

#[cfg(not(windows))]
fn main() {
    eprintln!("Esta prova só roda no Windows (bifrost-win usa WGC, WASAPI e Media Foundation).");
}

#[cfg(windows)]
fn main() {
    if let Err(e) = windows_main::rodar() {
        eprintln!("\nERRO: {e}");
        std::process::exit(1);
    }
}

#[cfg(windows)]
mod windows_main {
    use std::fs::File;
    use std::io::{BufWriter, Write};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use bifrost_win::{
        agora_100ns, listar_janelas, listar_monitores, listar_programas_com_audio, pid_por_nome,
        AlvoTela, CapturaAudio, CapturaTela, Codificador, ConfigCodificador, Gpu, ModoAudio,
        OpcoesTela, Recebido,
    };

    struct Args {
        programa: Option<String>,
        sistema: bool,
        segundos: u64,
        fps: u32,
        kbps: u32,
        software: bool,
        listar: bool,
    }

    fn ler_args() -> Result<Args, String> {
        let mut a = Args {
            programa: None,
            sistema: false,
            segundos: 10,
            fps: 60,
            kbps: 8000,
            software: false,
            listar: false,
        };
        let mut it = std::env::args().skip(1);
        while let Some(arg) = it.next() {
            let mut valor = |nome: &str| {
                it.next()
                    .ok_or_else(|| format!("{nome} precisa de um valor"))
            };
            match arg.as_str() {
                "--programa" => a.programa = Some(valor("--programa")?),
                "--sistema" => a.sistema = true,
                "--segundos" => {
                    a.segundos = valor("--segundos")?
                        .parse()
                        .map_err(|_| "--segundos inválido")?
                }
                "--fps" => a.fps = valor("--fps")?.parse().map_err(|_| "--fps inválido")?,
                "--kbps" => a.kbps = valor("--kbps")?.parse().map_err(|_| "--kbps inválido")?,
                "--software" => a.software = true,
                "--listar" => a.listar = true,
                outro => return Err(format!("opção desconhecida: {outro}")),
            }
        }
        Ok(a)
    }

    fn listar() -> Result<(), Box<dyn std::error::Error>> {
        println!("== Monitores");
        for m in listar_monitores()? {
            println!(
                "  {} {}x{} em ({},{}){}",
                m.nome,
                m.largura,
                m.altura,
                m.x,
                m.y,
                if m.principal { " [principal]" } else { "" }
            );
        }
        println!("== Janelas");
        for j in listar_janelas()? {
            println!(
                "  [{}] {} — {}{}",
                j.pid,
                j.programa,
                j.titulo,
                if j.minimizada { " (minimizada)" } else { "" }
            );
        }
        println!("== Programas com áudio");
        for p in listar_programas_com_audio()? {
            println!(
                "  [{}] {} {}{}",
                p.pid,
                p.nome,
                p.titulo_sessao,
                if p.tocando { " (tocando)" } else { "" }
            );
        }
        Ok(())
    }

    pub fn rodar() -> Result<(), Box<dyn std::error::Error>> {
        let args = ler_args()?;
        if args.listar {
            return listar();
        }

        // ---- Áudio ----
        let modo = if args.sistema {
            ModoAudio::Sistema
        } else if let Some(nome) = &args.programa {
            let pid = pid_por_nome(nome)
                .ok_or_else(|| format!("nenhum processo chamado {nome} (abra o programa antes)"))?;
            ModoAudio::ApenasProcesso { pid }
        } else {
            ModoAudio::TudoMenosBifrost
        };
        println!("Áudio: {modo:?}");
        let audio = CapturaAudio::iniciar(modo)?;

        // ---- Tela ----
        let gpu = Gpu::nova()?;
        println!("GPU: {}", gpu.nome());
        let tela = CapturaTela::iniciar(&gpu, AlvoTela::MonitorPrincipal, OpcoesTela::default())?;

        // O WGC entrega um primeiro quadro logo ao começar; o tamanho dele define o encoder.
        let primeiro = match tela.proximo_quadro(Duration::from_secs(3)) {
            Recebido::Item(q) => q,
            Recebido::NadaAinda => {
                return Err("nenhum quadro em 3 s (mexa o mouse na tela principal)".into())
            }
            Recebido::Encerrado => {
                return Err("a captura de tela terminou antes do primeiro quadro".into())
            }
        };
        let config = ConfigCodificador {
            largura: primeiro.largura(),
            altura: primeiro.altura(),
            fps: args.fps,
            bitrate: args.kbps * 1000,
            forcar_software: args.software,
            ..Default::default()
        };
        let mut cod = Codificador::novo(&gpu, config)?;
        for r in cod.recusas() {
            println!("Encoder recusado: {r}");
        }
        let cfg = cod.config().clone();
        println!(
            "Encoder: {} ({:?}) {}x{} @ {} fps, {} kbps",
            cod.nome_encoder(),
            cod.tipo(),
            cfg.largura,
            cfg.altura,
            cfg.fps,
            cfg.bitrate / 1000
        );

        // ---- Thread do áudio: grava prova.pcm ----
        let parar = Arc::new(AtomicBool::new(false));
        let p = parar.clone();
        let thread_audio =
            std::thread::spawn(move || -> std::io::Result<(u64, u64, u64, Option<i64>)> {
                let mut arq = BufWriter::new(File::create("prova.pcm")?);
                let (mut blocos, mut silencio, mut descont) = (0u64, 0u64, 0u64);
                let mut primeiro_tempo = None;
                while !p.load(Ordering::SeqCst) {
                    match audio.proximo_bloco(Duration::from_millis(100)) {
                        Recebido::Item(b) => {
                            primeiro_tempo.get_or_insert(b.tempo_100ns);
                            blocos += 1;
                            silencio += b.silencio as u64;
                            descont += b.descontinuidade as u64;
                            for a in &b.amostras {
                                arq.write_all(&a.to_le_bytes())?;
                            }
                        }
                        Recebido::NadaAinda => {}
                        Recebido::Encerrado => break,
                    }
                }
                arq.flush()?;
                Ok((blocos, silencio, descont, primeiro_tempo))
            });

        // ---- Laço do vídeo ----
        let mut h264 = BufWriter::new(File::create("prova.h264")?);
        let inicio = Instant::now();
        let tempo_video_inicial = primeiro.tempo_100ns();
        let (mut quadros_total, mut bytes_total, mut chaves) = (0u64, 0u64, 0u64);
        let (mut quadros_seg, mut soma_ms, mut max_ms, mut bytes_seg, mut soma_lat) =
            (0u32, 0f64, 0f64, 0u64, 0f64);
        let mut ultimo_relatorio = Instant::now();
        let (mut pediu_chave, mut mudou_bitrate) = (false, false);
        let mut pendente = Some(primeiro);

        while inicio.elapsed() < Duration::from_secs(args.segundos) {
            let quadro = match pendente.take() {
                Some(q) => q,
                None => match tela.proximo_quadro(Duration::from_millis(50)) {
                    Recebido::Item(q) => q,
                    Recebido::NadaAinda => continue,
                    Recebido::Encerrado => break,
                },
            };
            // Testa as duas funções de controle no meio da prova.
            if !pediu_chave && inicio.elapsed() >= Duration::from_secs(args.segundos / 2) {
                cod.pedir_quadro_chave();
                pediu_chave = true;
                println!("-> pedi quadro-chave");
            }
            if !mudou_bitrate && inicio.elapsed() >= Duration::from_secs(args.segundos * 7 / 10) {
                let novo = cfg.bitrate / 2;
                match cod.mudar_bitrate(novo) {
                    Ok(()) => println!("-> bitrate mudou para {} kbps", novo / 1000),
                    Err(e) => println!("-> mudar bitrate falhou: {e}"),
                }
                mudou_bitrate = true;
            }

            let t0 = Instant::now();
            let bytes = cod.codificar(&quadro)?;
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            // Do instante em que o Windows compôs o quadro até termos os bytes H.264.
            let latencia_ms = (agora_100ns() - quadro.tempo_100ns()) as f64 / 10_000.0;
            drop(quadro);
            soma_lat += latencia_ms;
            h264.write_all(&bytes)?;
            quadros_total += 1;
            bytes_total += bytes.len() as u64;
            chaves += cod.ultima_tinha_chave() as u64;
            quadros_seg += 1;
            soma_ms += ms;
            max_ms = max_ms.max(ms);
            bytes_seg += bytes.len() as u64;

            if ultimo_relatorio.elapsed() >= Duration::from_secs(1) {
                let seg = ultimo_relatorio.elapsed().as_secs_f64();
                println!(
                    "{:>4.1} s | {:>5.1} fps | codificar média {:>5.2} ms (máx {:>5.2}) | {:>6.0} kbps | captura→H.264 {:>5.1} ms | descartados {}",
                    inicio.elapsed().as_secs_f64(),
                    quadros_seg as f64 / seg,
                    soma_ms / quadros_seg.max(1) as f64,
                    max_ms,
                    bytes_seg as f64 * 8.0 / 1000.0 / seg,
                    soma_lat / quadros_seg.max(1) as f64,
                    tela.descartados(),
                );
                quadros_seg = 0;
                soma_ms = 0.0;
                max_ms = 0.0;
                bytes_seg = 0;
                soma_lat = 0.0;
                ultimo_relatorio = Instant::now();
            }
        }
        h264.flush()?;
        parar.store(true, Ordering::SeqCst);
        let (blocos, silencio, descont, tempo_audio) = thread_audio
            .join()
            .map_err(|_| "a thread de áudio entrou em pânico")??;

        let dur = inicio.elapsed().as_secs_f64();
        println!("\n==== Resumo ====");
        println!("Encoder usado: {} ({:?})", cod.nome_encoder(), cod.tipo());
        println!("Vídeo: {quadros_total} quadros em {dur:.1} s ({:.1} fps médios), {chaves} com IDR, {:.0} kbps médios -> prova.h264",
            quadros_total as f64 / dur, bytes_total as f64 * 8.0 / 1000.0 / dur);
        println!("Áudio: {blocos} blocos de 10 ms ({:.1} s), {silencio} de silêncio, {descont} com descontinuidade -> prova.pcm",
            blocos as f64 / 100.0);
        if let Some(ta) = tempo_audio {
            println!(
                "Início do áudio - início do vídeo: {:.1} ms (mesmo relógio QPC)",
                (ta - tempo_video_inicial) as f64 / 10_000.0
            );
        }
        println!("\nConferir:\n  ffplay -f h264 prova.h264\n  ffplay -f f32le -ar 48000 -ch_layout stereo prova.pcm");
        Ok(())
    }
}
