//! Implementação Linux padrão, sem o crate `pipewire` (que roda `bindgen` no build e
//! precisa do libclang de quem compila).
//!
//! - **Áudio**: um `pipewiresrc` do GStreamer (plugin `gst-plugin-pipewire`, o mesmo que
//!   já captura a tela) entrega f32 48 kHz estéreo num `appsink`; o carimbo é o instante
//!   de chegada no relógio monotônico, como antes, e o [`Fatiador`] corta em 10 ms.
//!   Para os programas, o nó é criado com `autoconnect=false` (`node.autoconnect=false`)
//!   e nome único: ninguém liga nada nele além de nós.
//! - **Grafo**: `pw-dump -m` (vem no pacote `pipewire`) mantém a lista de nós, portas e
//!   links atualizada ([`crate::grafo`]); programas que abrem som depois entram na hora.
//! - **Links**: `pw-link <porta-saída> <porta-entrada>` cria, `pw-link -d <id>` apaga.
//!
//! Processos filhos: sem shell, argumentos como lista e **só números** (ids do PipeWire)
//! ou opções fixas; nenhum texto vindo de nome de programa vai para a linha de comando.
//! O `pw-dump -m` é morto e esperado no `Drop`; cada `pw-link` tem prazo e é morto se
//! passar dele.
//!
//! Limpeza dos links: o `pw-link` cria links com `object.linger=true` (o link fica depois
//! que o `pw-link` sai; `object.linger=false` faria o link morrer junto com ele, na hora).
//! Mesmo assim nada sobra no grafo: todo link nosso termina numa porta do **nosso** nó,
//! que pertence ao nosso processo. Ao parar, apagamos os links um a um (`pw-link -d`) e
//! depois desmontamos o `pipewiresrc`; se o Bifrost cair, o PipeWire apaga o nó junto com
//! a conexão e, com ele, todos os links que chegam nele.

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app as gst_app;

use crate::grafo::{self, Grafo, Pedidos};
use crate::{agora_ns, BlocoAudio, Erro, Faixa, Fatiador, Programa, Selecao};

const PW_DUMP: &str = "pw-dump";
const PW_LINK: &str = "pw-link";
/// Prazo de cada `pw-link`.
const PRAZO_LINK: Duration = Duration::from_secs(5);
/// Prazo do `pw-dump` de uma vez só (listar programas).
const PRAZO_DUMP: Duration = Duration::from_secs(10);

/// Número da captura dentro do processo (nome de nó único).
static CONTADOR: AtomicU32 = AtomicU32::new(0);

pub(crate) enum Modo {
    Programas(Selecao),
    Microfone(Option<String>),
}

/// Mensagens para a thread que cuida do grafo.
enum Msg {
    /// Um array do `pw-dump` (com a geração do processo que mandou).
    Lote(u64, Vec<serde_json::Value>),
    /// O `pw-dump` daquela geração terminou.
    FimDump(u64),
    Selecao(Selecao),
    Parar,
}

/// Lado de fora da captura. Soltar = parar e limpar.
pub(crate) struct Controle {
    pipeline: gst::Pipeline,
    grafo: Option<(flume::Sender<Msg>, JoinHandle<()>)>,
}

impl Controle {
    pub(crate) fn mudar_selecao(&self, s: Selecao) {
        if let Some((tx, _)) = &self.grafo {
            let _ = tx.send(Msg::Selecao(s));
        }
    }
}

impl Drop for Controle {
    fn drop(&mut self) {
        // Primeiro os links (o nó ainda existe para achá-los), depois o nó.
        if let Some((tx, thread)) = self.grafo.take() {
            let _ = tx.send(Msg::Parar);
            let _ = thread.join();
        }
        let _ = self.pipeline.set_state(gst::State::Null);
    }
}

fn erro_gst(e: impl std::fmt::Display) -> Erro {
    Erro::PipeWire(e.to_string())
}

fn erro_iniciar(programa: &str, e: std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::NotFound {
        format!("{programa} não encontrado (vem no pacote `pipewire`)")
    } else {
        format!("não consegui rodar {programa}: {e}")
    }
}

/// Comando de uma ferramenta do PipeWire: sem shell, locale C (números do JSON sempre
/// com ponto) e sem cores.
fn comando(programa: &str) -> Command {
    let mut c = Command::new(programa);
    c.env("LC_ALL", "C")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null());
    c
}

/// Roda uma ferramenta até o fim ou até o prazo (aí mata). Devolve a saída padrão.
fn rodar_ferramenta(programa: &str, args: &[&str], prazo: Duration) -> Result<Vec<u8>, String> {
    let mut filho = comando(programa)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| erro_iniciar(programa, e))?;
    // Lidos em paralelo: um `pw-dump` grande enche o pipe antes de sair.
    let ler = |fonte: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut v = Vec::new();
            if let Some(mut f) = fonte {
                let _ = f.read_to_end(&mut v);
            }
            v
        })
    };
    let t_saida = ler(filho
        .stdout
        .take()
        .map(|s| Box::new(s) as Box<dyn Read + Send>));
    let t_erro = ler(filho
        .stderr
        .take()
        .map(|s| Box::new(s) as Box<dyn Read + Send>));

    let fim = Instant::now() + prazo;
    let estado = loop {
        match filho.try_wait() {
            Ok(Some(s)) => break Ok(s),
            Ok(None) if Instant::now() >= fim => {
                let _ = filho.kill();
                let _ = filho.wait();
                break Err(format!("{programa} passou do prazo de {prazo:?}"));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(e) => {
                let _ = filho.kill();
                let _ = filho.wait();
                break Err(format!("{programa}: {e}"));
            }
        }
    };
    let saida = t_saida.join().unwrap_or_default();
    let erro = t_erro.join().unwrap_or_default();
    match estado? {
        s if s.success() => Ok(saida),
        s => Err(format!(
            "{programa} saiu com {s}: {}",
            String::from_utf8_lossy(&erro).trim()
        )),
    }
}

fn criar_link(saida: u32, entrada: u32) {
    let (s, e) = (saida.to_string(), entrada.to_string());
    match rodar_ferramenta(PW_LINK, &[&s, &e], PRAZO_LINK) {
        Ok(_) => log::debug!("link {saida} -> {entrada}"),
        Err(err) => log::warn!("não consegui ligar a porta {saida} em {entrada}: {err}"),
    }
}

fn apagar_link(id: u32) {
    let i = id.to_string();
    match rodar_ferramenta(PW_LINK, &["-d", &i], PRAZO_LINK) {
        Ok(_) => log::debug!("link {id} apagado"),
        Err(err) => log::debug!("não consegui apagar o link {id}: {err}"),
    }
}

/// O `pw-dump -m` rodando, com a thread que lê a saída dele.
struct Monitor {
    filho: Child,
    leitor: Option<JoinHandle<()>>,
}

impl Monitor {
    fn iniciar(tx: flume::Sender<Msg>, geracao: u64) -> Result<Self, String> {
        let mut filho = comando(PW_DUMP)
            .arg("-m")
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| erro_iniciar(PW_DUMP, e))?;
        let Some(saida) = filho.stdout.take() else {
            let _ = filho.kill();
            let _ = filho.wait();
            return Err("pw-dump sem saída padrão".into());
        };
        let leitor = std::thread::Builder::new()
            .name("bifrost-audio-pw-dump".into())
            .spawn(move || {
                let r = grafo::ler_lotes(saida, |lote| tx.send(Msg::Lote(geracao, lote)).is_ok());
                if let Err(e) = r {
                    log::warn!("{e}");
                }
                let _ = tx.send(Msg::FimDump(geracao));
            });
        match leitor {
            Ok(l) => Ok(Self {
                filho,
                leitor: Some(l),
            }),
            Err(e) => {
                let _ = filho.kill();
                let _ = filho.wait();
                Err(e.to_string())
            }
        }
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        let _ = self.filho.kill();
        let _ = self.filho.wait();
        // Com o processo morto o pipe fecha e a leitura termina.
        if let Some(l) = self.leitor.take() {
            let _ = l.join();
        }
    }
}

/// Faz o grafo bater com a seleção. Devolve o id do nosso nó, se já apareceu.
fn reconciliar(
    grafo: &Grafo,
    selecao: &Selecao,
    nome_no: &str,
    meu_pid: u32,
    pedidos: &mut Pedidos,
) -> Option<u32> {
    let meu = grafo.achar_no(nome_no, meu_pid)?;
    let plano = grafo.planejar(selecao, meu_pid, meu);
    for id in &plano.apagar {
        apagar_link(*id);
    }
    pedidos.manter_so(&plano.criar);
    let agora = Instant::now();
    for par in pedidos.filtrar(&plano.criar, agora) {
        pedidos.marcar(par, agora);
        criar_link(par.0, par.1);
    }
    Some(meu)
}

/// Laço da thread do grafo: aplica o que o `pw-dump` manda, refaz os links e, ao parar,
/// apaga os nossos.
fn laco(
    rx: flume::Receiver<Msg>,
    tx: flume::Sender<Msg>,
    mut selecao: Selecao,
    nome_no: String,
    meu_pid: u32,
    monitor: Monitor,
) {
    let mut monitor = Some(monitor);
    let mut geracao = 0u64;
    let mut grafo = Grafo::default();
    let mut pedidos = Pedidos::default();
    let mut reiniciar_em: Option<Instant> = None;
    let mut meu_no: Option<u32> = None;

    'laco: loop {
        let mut msgs = Vec::new();
        match rx.recv_timeout(Duration::from_secs(1)) {
            Ok(m) => msgs.push(m),
            Err(flume::RecvTimeoutError::Timeout) => {}
            Err(flume::RecvTimeoutError::Disconnected) => break,
        }
        // Junta o que já chegou para refazer os links uma vez só.
        msgs.extend(rx.try_iter());

        let mut mudou = false;
        for m in msgs {
            match m {
                Msg::Lote(g, lote) if g == geracao => {
                    grafo.aplicar(&lote);
                    mudou = true;
                }
                Msg::FimDump(g) if g == geracao => {
                    log::warn!("pw-dump terminou (PipeWire reiniciou?); tentando de novo");
                    monitor = None;
                    reiniciar_em = Some(Instant::now() + Duration::from_secs(1));
                }
                Msg::Selecao(s) => {
                    selecao = s;
                    mudou = true;
                }
                Msg::Parar => break 'laco,
                // De um pw-dump antigo.
                Msg::Lote(..) | Msg::FimDump(_) => {}
            }
        }

        if reiniciar_em.is_some_and(|t| Instant::now() >= t) {
            geracao += 1;
            match Monitor::iniciar(tx.clone(), geracao) {
                Ok(m) => {
                    monitor = Some(m);
                    // O despejo novo traz tudo de novo.
                    grafo = Grafo::default();
                    pedidos = Pedidos::default();
                    reiniciar_em = None;
                }
                Err(e) => {
                    log::warn!("{e}");
                    reiniciar_em = Some(Instant::now() + Duration::from_secs(5));
                }
            }
        }

        if mudou || pedidos.ha_espera() {
            if let Some(no) = reconciliar(&grafo, &selecao, &nome_no, meu_pid, &mut pedidos) {
                meu_no = Some(no);
            }
        }
    }

    // Limpeza: apaga todos os links que chegam no nosso nó.
    if let Some(no) = grafo.achar_no(&nome_no, meu_pid).or(meu_no) {
        for id in grafo.links_para(no) {
            apagar_link(id);
        }
    }
    drop(monitor);
}

/// Monta `pipewiresrc ! appsink` entregando blocos de 10 ms.
fn montar(
    modo: &Modo,
    nome_no: &str,
    faixa: Faixa,
    saida: flume::Sender<BlocoAudio>,
) -> Result<gst::Pipeline, Erro> {
    gst::init().map_err(erro_gst)?;
    let fonte = gst::ElementFactory::make("pipewiresrc")
        .name("fonte_audio")
        .build()
        .map_err(|_| {
            Erro::PipeWire(
                "elemento pipewiresrc não encontrado (pacote gst-plugin-pipewire)".into(),
            )
        })?;

    let mut props = gst::Structure::builder("props")
        .field("media.type", "Audio")
        .field("media.category", "Capture")
        .field("node.name", nome_no);
    match modo {
        Modo::Programas(_) => {
            // Ninguém (WirePlumber) liga este nó: os links são só os nossos.
            if fonte.find_property("autoconnect").is_none() {
                return Err(Erro::PipeWire(
                    "pipewiresrc antigo, sem a propriedade autoconnect".into(),
                ));
            }
            fonte.set_property("autoconnect", false);
            props = props
                .field("media.role", "Music")
                .field("node.description", "Bifrost (som dos programas)")
                .field("node.autoconnect", "false")
                .field("node.dont-reconnect", "true");
        }
        Modo::Microfone(alvo) => {
            props = props
                .field("media.role", "Communication")
                .field("node.description", "Bifrost (microfone)");
            if let Some(a) = alvo {
                // Vai como propriedade do stream (não passa por shell nenhum).
                props = props.field("target.object", a.as_str());
            }
        }
    }
    fonte.set_property("client-name", nome_no);
    fonte.set_property("stream-properties", props.build());
    montar_com(fonte, faixa, saida)
}

/// `fonte ! appsink`, com o appsink cortando em blocos de 10 ms. Separado de [`montar`]
/// para os testes trocarem o `pipewiresrc` por um `audiotestsrc`.
fn montar_com(
    fonte: gst::Element,
    faixa: Faixa,
    saida: flume::Sender<BlocoAudio>,
) -> Result<gst::Pipeline, Erro> {
    // O pipewiresrc oferece ao PipeWire o formato que o appsink aceita: o conversor do
    // próprio PipeWire entrega f32 48 kHz estéreo (FL, FR).
    let caps = gst::Caps::builder("audio/x-raw")
        .field("format", "F32LE")
        .field("rate", crate::TAXA as i32)
        .field("channels", crate::CANAIS as i32)
        .field("layout", "interleaved")
        .build();
    let sink = gst_app::AppSink::builder()
        .name("saida_audio")
        .caps(&caps)
        .sync(false)
        .max_buffers(64)
        .drop(true)
        .build();

    let mut fatiador = Fatiador::new(faixa);
    let mut convertido: Vec<f32> = Vec::new();
    sink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |s| {
                let agora = agora_ns();
                let amostra = s.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let canais = amostra
                    .caps()
                    .and_then(|c| c.structure(0))
                    .and_then(|st| st.get::<i32>("channels").ok())
                    .unwrap_or(crate::CANAIS as i32)
                    .max(1) as usize;
                let Some(buf) = amostra.buffer() else {
                    return Ok(gst::FlowSuccess::Ok);
                };
                let Ok(mapa) = buf.map_readable() else {
                    return Ok(gst::FlowSuccess::Ok);
                };
                convertido.clear();
                convertido.extend(
                    mapa.as_slice()
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|b| f32::from_le_bytes(*b)),
                );
                for bloco in fatiador.empurrar(&convertido, canais, agora) {
                    // Fila cheia = quem consome travou; descartar é melhor que acumular atraso.
                    if saida.try_send(bloco).is_err() {
                        log::trace!("fila de áudio cheia, bloco descartado");
                    }
                }
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );

    let pipeline = gst::Pipeline::with_name("bifrost-audio");
    pipeline
        .add_many([&fonte, sink.upcast_ref()])
        .map_err(erro_gst)?;
    fonte.link(&sink).map_err(erro_gst)?;
    if let Some(bus) = pipeline.bus() {
        bus.set_sync_handler(|_, msg| {
            match msg.view() {
                gst::MessageView::Error(e) => {
                    log::warn!("áudio: {} ({:?})", e.error(), e.debug())
                }
                gst::MessageView::Warning(w) => log::debug!("áudio: {}", w.error()),
                _ => {}
            }
            gst::BusSyncReply::Drop
        });
    }
    Ok(pipeline)
}

pub(crate) fn iniciar(modo: Modo, saida: flume::Sender<BlocoAudio>) -> Result<Controle, Erro> {
    let meu_pid = std::process::id();
    let n = CONTADOR.fetch_add(1, Ordering::Relaxed);
    let (faixa, nome_no) = match &modo {
        Modo::Programas(_) => (
            Faixa::Sistema,
            format!("bifrost-captura-programas-{meu_pid}-{n}"),
        ),
        Modo::Microfone(_) => (
            Faixa::Microfone,
            format!("bifrost-captura-microfone-{meu_pid}-{n}"),
        ),
    };

    // Para os programas, confere as ferramentas antes de abrir qualquer coisa.
    if matches!(modo, Modo::Programas(_)) {
        rodar_ferramenta(PW_LINK, &["--version"], PRAZO_LINK).map_err(Erro::PipeWire)?;
    }

    let pipeline = montar(&modo, &nome_no, faixa, saida)?;
    if let Err(e) = pipeline.set_state(gst::State::Playing) {
        let _ = pipeline.set_state(gst::State::Null);
        return Err(Erro::PipeWire(format!(
            "não consegui abrir a captura no PipeWire: {e}"
        )));
    }

    let grafo = match modo {
        Modo::Microfone(_) => None,
        Modo::Programas(selecao) => {
            let (tx, rx) = flume::unbounded();
            let iniciado = Monitor::iniciar(tx.clone(), 0).and_then(|monitor| {
                let tx_laco = tx.clone();
                std::thread::Builder::new()
                    .name("bifrost-audio-grafo".into())
                    .spawn(move || laco(rx, tx_laco, selecao, nome_no, meu_pid, monitor))
                    .map_err(|e| e.to_string())
            });
            match iniciado {
                Ok(thread) => Some((tx, thread)),
                Err(e) => {
                    let _ = pipeline.set_state(gst::State::Null);
                    return Err(Erro::PipeWire(e));
                }
            }
        }
    };
    Ok(Controle { pipeline, grafo })
}

/// Lista os nós `Stream/Output/Audio` (programas com saída de som aberta).
pub(crate) fn listar_programas() -> Result<Vec<Programa>, Erro> {
    let saida = rodar_ferramenta(PW_DUMP, &[], PRAZO_DUMP).map_err(Erro::PipeWire)?;
    let g = grafo::grafo_de(saida.as_slice()).map_err(Erro::PipeWire)?;
    Ok(g.programas())
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn appsink_entrega_blocos_de_10ms() {
        gst::init().unwrap();
        // 1 s de seno em blocos de 1024 quadros (tamanho de quantum comum no PipeWire).
        let fonte = gst::ElementFactory::make("audiotestsrc")
            .property("num-buffers", 47i32)
            // Ao vivo, no ritmo do relógio, como o PipeWire entrega.
            .property("is-live", true)
            .property("samplesperbuffer", 1024i32)
            .build()
            .expect("audiotestsrc (gst-plugins-base)");
        let (tx, rx) = flume::bounded(500);
        let p = montar_com(fonte, Faixa::Microfone, tx).unwrap();
        p.set_state(gst::State::Playing).unwrap();
        let mut blocos = Vec::new();
        while let Ok(b) = rx.recv_timeout(Duration::from_secs(5)) {
            blocos.push(b);
            if blocos.len() == 100 {
                break;
            }
        }
        p.set_state(gst::State::Null).unwrap();
        // 47 × 1024 = 48128 quadros = 100 blocos de 480 (e sobra um pedaço).
        assert_eq!(blocos.len(), 100);
        assert!(blocos
            .iter()
            .all(|b| b.amostras.len() == crate::QUADROS_POR_BLOCO * 2));
        assert!(blocos.iter().all(|b| b.faixa == Faixa::Microfone));
        assert!(blocos[0].descontinuidade);
        assert!(blocos
            .iter()
            .any(|b| b.amostras.iter().any(|x| x.abs() > 0.1)));
        assert!(blocos.windows(2).all(|w| w[1].ts_ns > w[0].ts_ns));
    }

    #[test]
    fn ferramenta_inexistente_da_erro_claro() {
        let e = rodar_ferramenta("bifrost-ferramenta-que-nao-existe", &[], PRAZO_LINK).unwrap_err();
        assert!(e.contains("não encontrado"), "{e}");
    }

    #[test]
    fn ferramenta_com_prazo_e_saida() {
        // `true`/`sleep` existem em qualquer Linux; servem para testar o prazo e o fim.
        assert!(rodar_ferramenta("true", &[], PRAZO_LINK).is_ok());
        let t = Instant::now();
        let e = rodar_ferramenta("sleep", &["5"], Duration::from_millis(200)).unwrap_err();
        assert!(e.contains("prazo"), "{e}");
        assert!(t.elapsed() < Duration::from_secs(3));
        let e = rodar_ferramenta("false", &[], PRAZO_LINK).unwrap_err();
        assert!(e.contains("saiu com"), "{e}");
    }
}
