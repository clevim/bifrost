//! Captura de programas contra um PipeWire de verdade (pula se não houver um rodando).
//!
//! Cada caso sobe os próprios "programas" de teste (`gst-launch-1.0 audiotestsrc !
//! pipewiresink` com `application.name` único) e, depois de soltar a captura, confere que
//! nenhum `pw-cli`/`pw-dump`/`pw-link` filho sobrou e que nenhum nó `bifrost-*` deste
//! processo ficou no grafo.
#![cfg(target_os = "linux")]

use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use bifrost_audio::{CapturaAudio, Filtro, Selecao};
use gstreamer as gst;
use gstreamer::prelude::*;
use serde_json::Value;

/// O grafo e os processos filhos são do processo inteiro: um caso por vez.
static UM_POR_VEZ: Mutex<()> = Mutex::new(());

fn travar() -> std::sync::MutexGuard<'static, ()> {
    UM_POR_VEZ.lock().unwrap_or_else(|e| e.into_inner())
}

/// Roda um comando com prazo; `Some(saída)` se terminou bem.
fn rodar(programa: &str, args: &[&str], prazo: Duration) -> Option<Vec<u8>> {
    let mut filho = Command::new(programa)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let saida = filho.stdout.take();
    let leitor = std::thread::spawn(move || {
        let mut v = Vec::new();
        if let Some(mut s) = saida {
            let _ = std::io::Read::read_to_end(&mut s, &mut v);
        }
        v
    });
    let fim = Instant::now() + prazo;
    let ok = loop {
        match filho.try_wait() {
            Ok(Some(s)) => break s.success(),
            Ok(None) if Instant::now() < fim => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = filho.kill();
                let _ = filho.wait();
                break false;
            }
        }
    };
    let v = leitor.join().unwrap_or_default();
    ok.then_some(v)
}

fn ha_pipewire() -> bool {
    let ok = rodar("pw-cli", &["info", "0"], Duration::from_secs(5)).is_some();
    if !ok {
        eprintln!("sem PipeWire (`pw-cli info 0` falhou): teste pulado");
    }
    ok
}

fn pw_dump() -> Vec<Value> {
    let v = rodar("pw-dump", &[], Duration::from_secs(10)).expect("pw-dump");
    // O pw-dump pode imprimir mais de um array (um objeto que muda durante o despejo).
    let mut tudo = Vec::new();
    for valor in serde_json::Deserializer::from_slice(&v).into_iter::<Value>() {
        if let Value::Array(lote) = valor.expect("JSON do pw-dump") {
            tudo.extend(lote);
        }
    }
    tudo
}

fn props(o: &Value) -> Option<&serde_json::Map<String, Value>> {
    o.get("info")?.get("props")?.as_object()
}

fn texto(o: &Value, chave: &str) -> Option<String> {
    match props(o)?.get(chave)? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn eh_no(o: &Value) -> bool {
    o.get("type").and_then(Value::as_str) == Some("PipeWire:Interface:Node")
}

fn id(o: &Value) -> u64 {
    o.get("id").and_then(Value::as_u64).unwrap_or(u64::MAX)
}

/// Nós `bifrost-*` criados por este processo (o nome leva o pid).
fn nos_nossos(dump: &[Value]) -> Vec<String> {
    let marca = format!("-{}-", std::process::id());
    dump.iter()
        .filter(|o| eh_no(o))
        .filter_map(|o| texto(o, "node.name"))
        .filter(|n| n.starts_with("bifrost-") && n.contains(&marca))
        .collect()
}

/// Ids dos nós com este `application.name`.
fn nos_do_programa(dump: &[Value], nome: &str) -> Vec<u64> {
    dump.iter()
        .filter(|o| eh_no(o) && texto(o, "application.name").as_deref() == Some(nome))
        .map(id)
        .collect()
}

/// Id do nosso sink virtual.
fn nosso_sink(dump: &[Value]) -> Option<u64> {
    let prefixo = format!("bifrost-mistura-{}-", std::process::id());
    dump.iter()
        .find(|o| eh_no(o) && texto(o, "node.name").is_some_and(|n| n.starts_with(&prefixo)))
        .map(id)
}

/// Quantos links saem de um nó do programa e chegam no nosso sink.
fn links_programa_sink(dump: &[Value], nome: &str) -> usize {
    let Some(sink) = nosso_sink(dump) else {
        return 0;
    };
    let progs = nos_do_programa(dump, nome);
    dump.iter()
        .filter(|o| o.get("type").and_then(Value::as_str) == Some("PipeWire:Interface:Link"))
        .filter(|o| {
            let info = &o["info"];
            info["input-node-id"].as_u64() == Some(sink)
                && info["output-node-id"]
                    .as_u64()
                    .is_some_and(|n| progs.contains(&n))
        })
        .count()
}

/// Processos filhos deste processo que são ferramentas do PipeWire (zumbis contam).
fn filhos_pw() -> Vec<String> {
    let meu = std::process::id().to_string();
    let mut v = Vec::new();
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return v;
    };
    for e in dir.flatten() {
        let Ok(stat) = std::fs::read_to_string(e.path().join("stat")) else {
            continue;
        };
        // pid (comm) estado ppid ...
        let (Some(a), Some(f)) = (stat.find('('), stat.rfind(')')) else {
            continue;
        };
        let comm = &stat[a + 1..f];
        let ppid = stat[f + 1..].split_whitespace().nth(1).unwrap_or("");
        if ppid == meu && matches!(comm, "pw-cli" | "pw-dump" | "pw-link") {
            v.push(format!("{comm} ({})", stat[..a].trim()));
        }
    }
    v
}

/// Depois do Drop: nada nosso no grafo nem processo filho sobrando.
fn conferir_limpeza() {
    let fim = Instant::now() + Duration::from_secs(3);
    loop {
        let nos = nos_nossos(&pw_dump());
        let filhos = filhos_pw();
        if nos.is_empty() && filhos.is_empty() {
            return;
        }
        assert!(
            Instant::now() < fim,
            "sobrou depois do Drop: nós {nos:?}, processos {filhos:?}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Um "programa" tocando 440 Hz com `application.name` único.
struct Tocador {
    nome: String,
    filho: Child,
}

impl Tocador {
    fn novo(sufixo: &str, canais: u32) -> Self {
        let nome = format!("tocador-teste-{}-{sufixo}", std::process::id());
        let caps = format!("audio/x-raw,channels={canais}");
        let props = format!("props,application.name={nome},media.name=teste");
        let filho = Command::new("gst-launch-1.0")
            .args([
                "-q",
                "audiotestsrc",
                "is-live=true",
                "freq=440",
                "volume=0.5",
                "!",
                "audioconvert",
                "!",
                &caps,
                "!",
                "pipewiresink",
                &format!("stream-properties={props}"),
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("gst-launch-1.0");
        let t = Self { nome, filho };
        // Espera o nó aparecer no grafo.
        let fim = Instant::now() + Duration::from_secs(5);
        while nos_do_programa(&pw_dump(), &t.nome).is_empty() {
            assert!(Instant::now() < fim, "o tocador {} não apareceu", t.nome);
            std::thread::sleep(Duration::from_millis(100));
        }
        t
    }
}

impl Drop for Tocador {
    fn drop(&mut self) {
        let _ = self.filho.kill();
        let _ = self.filho.wait();
    }
}

/// Recebe blocos até `prazo`; devolve (blocos, pico E, pico D, quando o som chegou).
fn colher(
    c: &CapturaAudio,
    prazo: Duration,
    parar_no_som: bool,
) -> (usize, f32, f32, Option<Duration>) {
    let t0 = Instant::now();
    let (mut n, mut pe, mut pd, mut som) = (0, 0f32, 0f32, None);
    while t0.elapsed() < prazo {
        let Ok(b) = c.blocos().recv_timeout(Duration::from_millis(100)) else {
            continue;
        };
        n += 1;
        for q in b.amostras.as_chunks::<2>().0 {
            pe = pe.max(q[0].abs());
            pd = pd.max(q[1].abs());
        }
        if som.is_none() && pe.max(pd) > 0.0 {
            som = Some(t0.elapsed());
            if parar_no_som {
                // Mais um pouco, para os dois canais.
                let fim = Instant::now() + Duration::from_millis(200);
                while Instant::now() < fim {
                    if let Ok(b) = c.blocos().recv_timeout(Duration::from_millis(50)) {
                        n += 1;
                        for q in b.amostras.as_chunks::<2>().0 {
                            pe = pe.max(q[0].abs());
                            pd = pd.max(q[1].abs());
                        }
                    }
                }
                break;
            }
        }
    }
    (n, pe, pd, som)
}

#[test]
fn so_o_programa_escolhido_mono_nos_dois_canais() {
    let _v = travar();
    if !ha_pipewire() {
        return;
    }
    let toc = Tocador::novo("alfa", 1);
    let t0 = Instant::now();
    let c = CapturaAudio::programas(Selecao::So(vec![Filtro::nome(&toc.nome)])).expect("captura");
    let aberta = t0.elapsed();
    let (n, pe, pd, som) = colher(&c, Duration::from_secs(3), true);
    eprintln!("aberta em {aberta:?}; {n} blocos, pico E {pe:.3} D {pd:.3}, som em {som:?}");
    assert!(aberta < Duration::from_secs(2), "abrir levou {aberta:?}");
    let som = som.expect("nenhum som chegou");
    assert!(
        aberta + som < Duration::from_secs(2),
        "o som levou {:?}",
        aberta + som
    );
    assert!(
        pe > 0.1 && pd > 0.1,
        "mono tem que ir para FL e FR: {pe} {pd}"
    );
    // Dois links: a porta MONO nas duas entradas do sink.
    assert_eq!(links_programa_sink(&pw_dump(), &toc.nome), 2);
    drop(c);
    conferir_limpeza();
    assert_eq!(links_programa_sink(&pw_dump(), &toc.nome), 0);
}

#[test]
fn nome_que_nao_casa_abre_sem_travar() {
    let _v = travar();
    if !ha_pipewire() {
        return;
    }
    let t0 = Instant::now();
    let c = CapturaAudio::programas(Selecao::So(vec![Filtro::nome(format!(
        "nada-casa-com-isto-{}",
        std::process::id()
    ))]))
    .expect("captura");
    let aberta = t0.elapsed();
    let (n, pe, pd, _) = colher(&c, Duration::from_secs(1), false);
    eprintln!("aberta em {aberta:?}; {n} blocos, pico E {pe:.3} D {pd:.3}");
    assert!(aberta < Duration::from_secs(2), "abrir levou {aberta:?}");
    assert_eq!(pe.max(pd), 0.0, "sem programa escolhido não pode sair som");
    drop(c);
    conferir_limpeza();
}

#[test]
fn programa_que_comeca_depois_entra_na_hora() {
    let _v = travar();
    if !ha_pipewire() {
        return;
    }
    let nome = format!("tocador-teste-{}-beta", std::process::id());
    let c = CapturaAudio::programas(Selecao::So(vec![Filtro::nome(&nome)])).expect("captura");
    let (_, pico_antes, _, _) = colher(&c, Duration::from_millis(500), false);
    assert_eq!(pico_antes, 0.0);
    let toc = Tocador::novo("beta", 2);
    let (n, pe, pd, som) = colher(&c, Duration::from_secs(3), true);
    eprintln!("depois do tocador: {n} blocos, pico E {pe:.3} D {pd:.3}, som em {som:?}");
    assert!(som.is_some(), "o programa que abriu depois não entrou");
    assert!(pe > 0.1 && pd > 0.1);
    drop(c);
    conferir_limpeza();
    assert_eq!(links_programa_sink(&pw_dump(), &toc.nome), 0);
}

#[test]
fn tudo_menos_exclui_a_lista_e_o_proprio_processo() {
    let _v = travar();
    if !ha_pipewire() {
        return;
    }
    let toc = Tocador::novo("gama", 2);

    // O próprio processo tocando: nunca pode entrar (sem eco).
    gst::init().unwrap();
    let proprio_nome = format!("proprio-teste-{}", std::process::id());
    let proprio = gst::parse::launch(&format!(
        "audiotestsrc is-live=true volume=0.5 ! audioconvert ! pipewiresink \
         stream-properties=\"props,application.name={proprio_nome}\""
    ))
    .expect("pipeline do próprio processo");
    proprio.set_state(gst::State::Playing).expect("tocar");
    let fim = Instant::now() + Duration::from_secs(5);
    while nos_do_programa(&pw_dump(), &proprio_nome).is_empty() {
        assert!(
            Instant::now() < fim,
            "o tocador do próprio processo não apareceu"
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    let c = CapturaAudio::programas(Selecao::TudoMenos(vec![])).expect("captura");
    let (n, pe, pd, som) = colher(&c, Duration::from_secs(3), true);
    eprintln!("TudoMenos: {n} blocos, pico E {pe:.3} D {pd:.3}, som em {som:?}");
    assert!(som.is_some());
    // Os links levam um instante para aparecer no pw-dump.
    let fim = Instant::now() + Duration::from_secs(3);
    loop {
        let d = pw_dump();
        if links_programa_sink(&d, &toc.nome) == 2 {
            assert_eq!(
                links_programa_sink(&d, &proprio_nome),
                0,
                "o próprio processo entrou"
            );
            break;
        }
        assert!(
            Instant::now() < fim,
            "o tocador não foi ligado no TudoMenos"
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    // Tirar o tocador pela lista de exclusão, sem parar a captura.
    c.mudar_selecao(Selecao::TudoMenos(vec![Filtro::nome(&toc.nome)]));
    let fim = Instant::now() + Duration::from_secs(3);
    while links_programa_sink(&pw_dump(), &toc.nome) != 0 {
        assert!(Instant::now() < fim, "o tocador excluído continuou ligado");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(links_programa_sink(&pw_dump(), &proprio_nome), 0);

    drop(c);
    conferir_limpeza();
    let _ = proprio.set_state(gst::State::Null);
}

#[test]
fn varias_capturas_seguidas_nao_deixam_nada() {
    let _v = travar();
    if !ha_pipewire() {
        return;
    }
    for _ in 0..3 {
        let c = CapturaAudio::programas(Selecao::So(vec![Filtro::nome("x")])).expect("captura");
        drop(c);
    }
    conferir_limpeza();
}

/// Muitos "programas" num processo só: `n` ramos `audiotestsrc ! pipewiresink` estéreo,
/// cada um com o próprio `application.name` (`{prefixo}-{i}`).
struct Muitos {
    filho: Child,
}

impl Muitos {
    fn novo(prefixo: &str, n: usize) -> Self {
        let mut args: Vec<String> = vec!["-q".into()];
        for i in 0..n {
            args.extend(
                [
                    "audiotestsrc",
                    "is-live=true",
                    "volume=0.05",
                    "!",
                    "audio/x-raw,channels=2",
                    "!",
                    "pipewiresink",
                ]
                .map(String::from),
            );
            args.push(format!(
                "stream-properties=props,application.name={prefixo}-{i},media.name=teste"
            ));
        }
        let filho = Command::new("gst-launch-1.0")
            .args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("gst-launch-1.0");
        // Antes de qualquer `assert!`: se ele falhar, o Drop mata o processo. Sem isso, os
        // 80 fluxos ficavam presos no PipeWire de quem rodou o teste.
        let este = Self { filho };
        let fim = Instant::now() + Duration::from_secs(10);
        loop {
            let d = pw_dump();
            let nos = d
                .iter()
                .filter(|o| {
                    eh_no(o) && texto(o, "application.name").is_some_and(|a| a.starts_with(prefixo))
                })
                .count();
            if nos == n {
                break;
            }
            assert!(Instant::now() < fim, "só {nos} de {n} programas apareceram");
            std::thread::sleep(Duration::from_millis(200));
        }
        este
    }
}

impl Drop for Muitos {
    fn drop(&mut self) {
        let _ = self.filho.kill();
        let _ = self.filho.wait();
    }
}

/// Links que chegam no nosso sink vindos de programas cujo nome começa com `prefixo`.
fn links_com_prefixo(dump: &[Value], prefixo: &str) -> usize {
    let Some(sink) = nosso_sink(dump) else {
        return 0;
    };
    let progs: Vec<u64> = dump
        .iter()
        .filter(|o| {
            eh_no(o) && texto(o, "application.name").is_some_and(|a| a.starts_with(prefixo))
        })
        .map(id)
        .collect();
    dump.iter()
        .filter(|o| o.get("type").and_then(Value::as_str) == Some("PipeWire:Interface:Link"))
        .filter(|o| {
            let info = &o["info"];
            info["input-node-id"].as_u64() == Some(sink)
                && info["output-node-id"]
                    .as_u64()
                    .is_some_and(|n| progs.contains(&n))
        })
        .count()
}

/// Com muitos programas a abertura não espera os links (um `pw-link` por link, ~20 ms
/// cada): antes, 80 programas estéreo (160 links) levavam ~3,5 s para abrir, e com mais
/// programas estourava o prazo de 5 s e a transmissão saía sem som.
#[test]
fn muitos_programas_abrem_rapido_e_todos_entram() {
    let _v = travar();
    if !ha_pipewire() {
        return;
    }
    let prefixo = format!("tocador-teste-{}-muitos", std::process::id());
    let _m = Muitos::novo(&prefixo, 80);
    let t0 = Instant::now();
    let c = CapturaAudio::programas(Selecao::So(vec![Filtro::nome(&prefixo)])).expect("captura");
    let aberta = t0.elapsed();
    eprintln!("aberta em {aberta:?}");
    assert!(aberta < Duration::from_secs(2), "abrir levou {aberta:?}");
    // Os links vêm logo depois, com a captura já andando.
    let fim = Instant::now() + Duration::from_secs(15);
    loop {
        let n = links_com_prefixo(&pw_dump(), &prefixo);
        if n == 160 {
            break;
        }
        assert!(Instant::now() < fim, "só {n} de 160 links");
        std::thread::sleep(Duration::from_millis(250));
    }
    let (n, pe, pd, _) = colher(&c, Duration::from_millis(500), false);
    assert!(
        n > 20 && pe > 0.01 && pd > 0.01,
        "{n} blocos, picos {pe} {pd}"
    );
    drop(c);
    conferir_limpeza();
}

/// O `pw-dump -m` da captura morre no meio (PipeWire reiniciando, ou morto de fora): a
/// captura continua e, com o monitor novo, programas que abrem depois ainda entram.
#[test]
fn monitor_que_morre_nao_derruba_a_captura() {
    let _v = travar();
    if !ha_pipewire() {
        return;
    }
    let gama = Tocador::novo("gama", 1);
    let nome_delta = format!("tocador-teste-{}-delta", std::process::id());
    let c = CapturaAudio::programas(Selecao::So(vec![
        Filtro::nome(&gama.nome),
        Filtro::nome(&nome_delta),
    ]))
    .expect("captura");
    let (_, pe, _, som) = colher(&c, Duration::from_secs(3), true);
    assert!(som.is_some() && pe > 0.1, "sem som antes: {pe}");

    // Mata o pw-dump -m da captura (SIGKILL, sem aviso).
    let dump: Vec<String> = filhos_pw()
        .into_iter()
        .filter(|f| f.starts_with("pw-dump"))
        .collect();
    assert_eq!(dump.len(), 1, "{dump:?}");
    let pid = dump[0]
        .trim_start_matches("pw-dump (")
        .trim_end_matches(')')
        .to_string();
    assert!(Command::new("kill")
        .args(["-9", &pid])
        .status()
        .unwrap()
        .success());

    // O som não para.
    let (n, pe, pd, _) = colher(&c, Duration::from_millis(1500), false);
    assert!(
        n > 100 && pe > 0.1 && pd > 0.1,
        "{n} blocos, picos {pe} {pd}"
    );
    // Um monitor novo sobe e o programa que abre agora entra.
    let delta = Tocador::novo("delta", 2);
    let fim = Instant::now() + Duration::from_secs(10);
    while links_programa_sink(&pw_dump(), &delta.nome) != 2 {
        assert!(
            Instant::now() < fim,
            "o delta não entrou depois do monitor novo"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_eq!(links_programa_sink(&pw_dump(), &gama.nome), 2);
    drop(c);
    conferir_limpeza();
}
