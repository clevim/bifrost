//! A pipeline de tela (`FonteVideo::PipeWire`) contra um PipeWire de verdade.
//!
//! Sobe um daemon `pipewire` isolado (diretório de execução próprio, sem sessão), um
//! produtor que imita o KWin 6 (`tests/apoio/kwin_falso.c`: `buffers` entre 2 e 4) e a
//! pipeline do app consumindo pelo fd do remote, como o portal entrega. Sem gerenciador
//! de sessão, o teste liga as portas com `pw-link`.
//!
//! O daemon padrão é o `pipewire` do sistema. Para provar contra o PipeWire novo (onde o
//! erro "error alloc buffers: Invalid argument" aparece), aponte
//! `BIFROST_TESTE_PIPEWIRE` para o prefixo de uma instalação (com `bin/pipewire`,
//! `bin/pw-link` e a libpipewire em `lib/...`). O CI faz isso com o PipeWire 1.6.
//!
//! Pula (sem falhar) quando falta o daemon, o compilador C, o `libpipewire-0.3-dev`, o
//! `pipewiresrc` ou o `x264enc`, a menos que `BIFROST_TESTE_PIPEWIRE_OBRIGATORIO=1`.

#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bifrost_media::pipeline::RamoLocal;
use bifrost_media::{Codificador, ConfigPipeline, FonteVideo, Pipeline};

/// Processos e pasta do ambiente; tudo some no `Drop`.
struct Ambiente {
    dir: PathBuf,
    prefixo: Option<PathBuf>,
    filhos: Vec<Child>,
}

impl Drop for Ambiente {
    fn drop(&mut self) {
        for f in self.filhos.iter_mut().rev() {
            let _ = f.kill();
            let _ = f.wait();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A pasta das bibliotecas da instalação (`lib/x86_64-linux-gnu` no Debian/Ubuntu,
/// `lib64` ou `lib` nos outros).
fn pasta_lib(prefixo: &Path) -> PathBuf {
    ["lib/x86_64-linux-gnu", "lib64", "lib"]
        .iter()
        .map(|d| prefixo.join(d))
        .find(|d| d.join("libpipewire-0.3.so.0").exists())
        .unwrap_or_else(|| prefixo.join("lib"))
}

impl Ambiente {
    fn bin(&self, nome: &str) -> PathBuf {
        match &self.prefixo {
            Some(p) => p.join("bin").join(nome),
            None => PathBuf::from(nome),
        }
    }

    fn comando(&self, nome: &str) -> Command {
        let mut c = morre_junto(Command::new(self.bin(nome)));
        c.env("XDG_RUNTIME_DIR", &self.dir)
            .env_remove("PIPEWIRE_REMOTE")
            .env_remove("PIPEWIRE_RUNTIME_DIR");
        if let Some(p) = &self.prefixo {
            c.env("LD_LIBRARY_PATH", pasta_lib(p));
        }
        c
    }

    fn socket(&self) -> PathBuf {
        self.dir.join("pipewire-0")
    }
}

/// O filho recebe SIGKILL se a thread do teste morrer (mesmo num abort, quando o
/// `Drop` do [`Ambiente`] não roda).
fn morre_junto(mut c: Command) -> Command {
    // SAFETY: entre o fork e o exec só chama prctl, que é async-signal-safe.
    unsafe {
        c.pre_exec(|| {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    c
}

fn obrigatorio() -> bool {
    std::env::var("BIFROST_TESTE_PIPEWIRE_OBRIGATORIO").is_ok_and(|v| v == "1")
}

/// Pula o teste (ou falha, se for obrigatório).
macro_rules! pular {
    ($($t:tt)*) => {{
        let m = format!($($t)*);
        if obrigatorio() {
            panic!("teste obrigatório não pôde rodar: {m}");
        }
        eprintln!("pulando: {m}");
        return;
    }};
}

/// Compila o produtor contra a libpipewire do prefixo (ou a do sistema).
fn compilar_produtor(destino: &Path, prefixo: Option<&Path>) -> Result<(), String> {
    let fonte = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/apoio/kwin_falso.c");
    let mut pc = Command::new("pkg-config");
    pc.args(["--cflags", "--libs", "libpipewire-0.3"]);
    if let Some(p) = prefixo {
        pc.env("PKG_CONFIG_PATH", pasta_lib(p).join("pkgconfig"));
    }
    let saida = pc.output().map_err(|e| format!("pkg-config: {e}"))?;
    if !saida.status.success() {
        return Err("pkg-config não achou libpipewire-0.3 (libpipewire-0.3-dev)".into());
    }
    let flags = String::from_utf8_lossy(&saida.stdout).to_string();
    let mut cc = Command::new("cc");
    cc.arg("-O1").arg("-o").arg(destino).arg(&fonte);
    cc.args(flags.split_whitespace());
    let r = cc.output().map_err(|e| format!("cc: {e}"))?;
    if !r.status.success() {
        return Err(format!(
            "o produtor não compilou: {}",
            String::from_utf8_lossy(&r.stderr)
        ));
    }
    Ok(())
}

/// Sobe o daemon e o produtor; devolve o ambiente e o id do nó do produtor.
fn subir(antigo: bool) -> Result<(Ambiente, u32), String> {
    let prefixo = std::env::var_os("BIFROST_TESTE_PIPEWIRE").map(PathBuf::from);
    let dir = std::env::temp_dir().join(format!(
        "bifrost-teste-pw-{}-{}",
        std::process::id(),
        if antigo { "antigo" } else { "novo" }
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let mut amb = Ambiente {
        dir,
        prefixo,
        filhos: Vec::new(),
    };

    let produtor = amb.dir.join("kwin_falso");
    compilar_produtor(&produtor, amb.prefixo.as_deref())?;

    let daemon = amb
        .comando("pipewire")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("daemon pipewire: {e}"))?;
    amb.filhos.push(daemon);
    let fim = Instant::now() + Duration::from_secs(5);
    while !amb.socket().exists() {
        if Instant::now() > fim {
            return Err("o daemon pipewire não abriu o socket".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }

    let mut cmd = morre_junto(Command::new(&produtor));
    cmd.env("XDG_RUNTIME_DIR", &amb.dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    if antigo {
        cmd.arg("--antigo");
    }
    if let Some(p) = &amb.prefixo {
        cmd.env("LD_LIBRARY_PATH", pasta_lib(p));
    }
    let mut filho = cmd.spawn().map_err(|e| format!("produtor: {e}"))?;
    let saida = filho.stdout.take().ok_or("produtor sem stdout")?;
    amb.filhos.push(filho);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut linha = String::new();
        let _ = BufReader::new(saida).read_line(&mut linha);
        let _ = tx.send(linha);
    });
    let linha = rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| "o produtor não ficou pronto em 5 s".to_string())?;
    let no = linha
        .trim()
        .parse()
        .map_err(|_| format!("id de nó inválido do produtor: {linha:?}"))?;
    Ok((amb, no))
}

/// Liga a saída do produtor à entrada do `pipewiresrc` (sem sessão, ninguém liga).
fn ligar(amb: &Ambiente, prazo: Duration) -> Result<(), String> {
    let fim = Instant::now() + prazo;
    loop {
        let portas = |arg: &str| -> Vec<String> {
            amb.comando("pw-link")
                .arg(arg)
                .output()
                .map(|o| {
                    String::from_utf8_lossy(&o.stdout)
                        .lines()
                        .map(|l| l.trim().to_string())
                        .filter(|l| !l.is_empty())
                        .collect()
                })
                .unwrap_or_default()
        };
        let saida = portas("-o")
            .into_iter()
            .find(|p| p.starts_with("kwin-falso:"));
        let entrada = portas("-i")
            .into_iter()
            .find(|p| !p.starts_with("kwin-falso:"));
        if let (Some(s), Some(e)) = (saida, entrada) {
            let r = amb
                .comando("pw-link")
                .args([&s, &e])
                .output()
                .map_err(|e| e.to_string())?;
            if r.status.success() {
                return Ok(());
            }
        }
        if Instant::now() > fim {
            return Err("as portas do produtor e do pipewiresrc não apareceram".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn gst_pronto() -> Result<(), String> {
    gstreamer::init().map_err(|e| e.to_string())?;
    for f in ["pipewiresrc", "x264enc", "videoconvert"] {
        if gstreamer::ElementFactory::find(f).is_none() {
            return Err(format!("sem o elemento {f}"));
        }
    }
    Ok(())
}

/// A tela "do KWin" chega codificada, com o ramo local ligado, como no app.
fn transmitir(antigo: bool) {
    if let Err(e) = gst_pronto() {
        pular!("{e}");
    }
    let (amb, no) = match subir(antigo) {
        Ok(x) => x,
        Err(e) => pular!("{e}"),
    };
    // O fd do remote, como o portal entrega (OpenPipeWireRemote).
    let fd: OwnedFd = UnixStream::connect(amb.socket())
        .expect("conectar no daemon de teste")
        .into();

    let locais = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let l = locais.clone();
    let cfg = ConfigPipeline {
        video: Some(FonteVideo::PipeWire { fd, no }),
        codificador: Some(Codificador::X264),
        bitrate_kbps: 2000,
        fps_max: 30,
        local: Some(RamoLocal {
            largura: 320,
            fps: 15,
            ligado: Arc::new(AtomicBool::new(true)),
            entregar: Arc::new(move |_| {
                l.fetch_add(1, Ordering::Relaxed);
            }),
        }),
        ..Default::default()
    };
    // O `pipewiresrc` negocia dentro do `set_state(Playing)` e espera o link (até 30 s):
    // a ligação tem que acontecer enquanto o `iniciar` está parado nele, como a sessão
    // (WirePlumber) faz no sistema de verdade.
    let amb = Arc::new(amb);
    let ligador = {
        let amb = amb.clone();
        std::thread::spawn(move || ligar(&amb, Duration::from_secs(10)))
    };
    let iniciada = Pipeline::iniciar(cfg);
    ligador
        .join()
        .expect("thread do pw-link")
        .expect("ligar as portas");
    let (p, rx) = iniciada.expect("a pipeline de tela não subiu");

    let fim = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(e) = p.erro() {
            panic!("a pipeline de tela falhou: {e}");
        }
        if p.estatisticas.quadros_video.load(Ordering::Relaxed) >= 5
            && locais.load(Ordering::Relaxed) >= 1
        {
            break;
        }
        assert!(
            Instant::now() < fim,
            "nenhum quadro em 15 s (codificados: {}, locais: {})",
            p.estatisticas.quadros_video.load(Ordering::Relaxed),
            locais.load(Ordering::Relaxed)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let q = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("quadro codificado");
    assert!(!q.dados.is_empty());
    drop(p);
    drop(rx);
    drop(amb);
}

/// KWin 6 (buffers entre 2 e 4): o caso que falhava no PipeWire novo.
#[test]
fn tela_do_kwin_com_poucos_buffers() {
    transmitir(false);
}

/// Produtor com buffers entre 2 e 16 (KWin antigo, Mutter): sempre funcionou.
#[test]
fn tela_com_buffers_folgados() {
    transmitir(true);
}
