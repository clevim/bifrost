//! Implementação Linux padrão, sem o crate `pipewire` (que roda `bindgen` no build e
//! precisa do libclang de quem compila).
//!
//! Som dos programas, no desenho do venmic:
//!
//! 1. **Sink virtual nosso** (`support.null-audio-sink`, nome único
//!    `bifrost-mistura-PID-N`), criado por um `pw-cli` filho em modo interativo: a gente
//!    escreve uma linha `create-node ...` no stdin dele e o mantém aberto. Com
//!    `object.linger=false` o nó pertence à conexão do `pw-cli`: quando ele sai (`quit`,
//!    morte, ou morte do Bifrost, que manda SIGKILL nele pelo `PR_SET_PDEATHSIG`), o
//!    PipeWire apaga o sink e todos os links que chegam nele.
//! 2. **Links**: `pw-dump -m` mantém o grafo atualizado ([`crate::grafo`]) e a thread do
//!    grafo liga as portas de saída dos programas escolhidos nas entradas do sink
//!    (`playback_FL`/`playback_FR`) com `pw-link`, apaga o que não devia estar lá e, ao
//!    parar, apaga os próprios links.
//! 3. **Captura**: um `pipewiresrc` comum (`autoconnect=true`) com `target-object` = o
//!    sink e `stream.capture.sink=true`: o WirePlumber liga o monitor do sink em nós. O
//!    sink é um driver (prioridade mínima), então a captura anda mesmo sem nenhum
//!    programa tocando (sai silêncio) e o `set_state(Playing)` não depende de ninguém.
//!
//! Por que não mais `pipewiresrc autoconnect=false`: o `pipewiresrc` espera dentro do
//! `change_state` (em `pw_thread_loop_wait`) o stream ser ligado e negociar o formato. Os
//! links eram criados depois do `set_state`, e sem programa tocando ninguém ligaria
//! nunca: a captura travava para sempre ao abrir.
//!
//! Ordem segura: sink → laço de links → pipeline. Ao parar: links fora, pipeline em
//! `Null`, sink fora. Nada fica bloqueado sem prazo: o sink tem prazo para aparecer no
//! grafo e a pipeline para chegar a `PLAYING`.
//!
//! Processos filhos: sem shell, argumentos como lista e **só números** (ids do PipeWire)
//! ou textos fixos nossos; nenhum texto vindo de nome de programa vai para a linha de
//! comando. O `pw-dump -m` e o `pw-cli` são mortos e esperados no `Drop`; cada `pw-link`
//! tem prazo e é morto se passar dele.
//!
//! O microfone é um `pipewiresrc` comum que se liga sozinho à entrada padrão (ou à
//! escolhida).

use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use gst::prelude::*;
use gstreamer as gst;
use gstreamer_app as gst_app;

use crate::grafo::{self, Grafo, Pedidos};
use crate::{agora_ns, BlocoAudio, Erro, Faixa, Fatiador, Programa, Selecao};

const PW_DUMP: &str = "pw-dump";
const PW_LINK: &str = "pw-link";
const PW_CLI: &str = "pw-cli";
/// Prazo de cada `pw-link`.
const PRAZO_LINK: Duration = Duration::from_secs(5);
/// Prazo do `pw-dump` de uma vez só (listar programas).
const PRAZO_DUMP: Duration = Duration::from_secs(10);
/// Prazo para o sink virtual aparecer no grafo (com as duas entradas).
const PRAZO_SINK: Duration = Duration::from_secs(5);
/// Prazo para a pipeline de captura chegar a `PLAYING`.
const PRAZO_PLAYING: Duration = Duration::from_secs(5);
/// Prazo para o `pw-cli` sair sozinho depois do `quit` (depois disso, SIGKILL).
const PRAZO_SAIR_PW_CLI: Duration = Duration::from_secs(1);
/// Canais de entrada do sink virtual.
const CANAIS_SINK: [&str; 2] = ["FL", "FR"];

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
    pipeline: Option<gst::Pipeline>,
    grafo: Option<LacoGrafo>,
    mistura: Option<Mistura>,
}

impl Controle {
    pub(crate) fn mudar_selecao(&self, s: Selecao) {
        if let Some(g) = &self.grafo {
            let _ = g.tx.send(Msg::Selecao(s));
        }
    }
}

impl Drop for Controle {
    fn drop(&mut self) {
        // Primeiro os links (o sink ainda existe para achá-los), depois a captura, por
        // último o sink.
        drop(self.grafo.take());
        if let Some(p) = self.pipeline.take() {
            let _ = p.set_state(gst::State::Null);
        }
        drop(self.mistura.take());
    }
}

/// A thread do grafo rodando. Soltar = apagar os nossos links e esperar a thread.
struct LacoGrafo {
    tx: flume::Sender<Msg>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for LacoGrafo {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Parar);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// O sink virtual: um `pw-cli` interativo, com o stdin aberto por nós, dono do nó
/// `support.null-audio-sink`. Soltar = `quit` (ou SIGKILL) no `pw-cli` = o PipeWire apaga
/// o nó e os links dele.
///
/// O `pw-cli` é iniciado e esperado por uma thread só dele, que vive enquanto o sink
/// vive: o `PR_SET_PDEATHSIG` vale para a thread que criou o filho, e assim o `pw-cli`
/// leva SIGKILL se o Bifrost morrer sem passar pelo `Drop` (senão o sink sobraria: o
/// `pw-cli` 1.0 não sai quando o stdin fecha).
struct Mistura {
    nome: String,
    pid: u32,
    /// O que o `pw-cli` escreveu no stderr (para a mensagem de erro).
    erros: Arc<Mutex<String>>,
    parar: Option<flume::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

/// Linha do `pw-cli` que cria o sink. `nome` é só `bifrost-mistura-<números>-<números>`.
///
/// - `object.linger=false`: o nó morre com a conexão do `pw-cli`.
/// - `priority.session=-1`: abaixo de qualquer saída (as placas têm ~1000, um sink sem
///   prioridade conta como 0), para o WirePlumber nunca escolher este sink como saída
///   padrão do sistema; com 0 ele empata com sinks sem prioridade e pode ganhar.
/// - `priority.driver=0`: só dirige o grafo quando ninguém mais dirige (aí a captura anda
///   e entrega silêncio).
fn linha_criar_sink(nome: &str) -> String {
    format!(
        "create-node adapter {{ factory.name=support.null-audio-sink node.name={nome} \
         node.description=\"Bifrost (captura)\" media.class=Audio/Sink \
         audio.position=[FL FR] audio.rate={} object.linger=false node.virtual=true \
         priority.session=-1 priority.driver=0 }}\n",
        crate::TAXA
    )
}

impl Mistura {
    fn criar(nome: String) -> Result<Self, String> {
        let (tx_pid, rx_pid) = flume::bounded::<Result<u32, String>>(1);
        let (tx_parar, rx_parar) = flume::bounded::<()>(1);
        let linha = linha_criar_sink(&nome);
        let erros = Arc::new(Mutex::new(String::new()));
        let erros_thread = erros.clone();
        let thread = std::thread::Builder::new()
            .name("bifrost-audio-mistura".into())
            .spawn(move || {
                let mut cmd = comando(PW_CLI);
                cmd.stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped());
                // SAFETY: entre o fork e o exec só roda a chamada `prctl`, que é
                // async-signal-safe (não aloca nem pega trava).
                unsafe {
                    cmd.pre_exec(|| {
                        rustix::process::set_parent_process_death_signal(Some(
                            rustix::process::Signal::KILL,
                        ))
                        .map_err(std::io::Error::from)
                    });
                }
                let mut filho = match cmd.spawn() {
                    Ok(f) => f,
                    Err(e) => {
                        let _ = tx_pid.send(Err(erro_iniciar(PW_CLI, e)));
                        return;
                    }
                };
                ler_erros(filho.stderr.take(), erros_thread.clone());
                let stdin = filho.stdin.take();
                let escrito = stdin.map(|mut s| {
                    let r = s.write_all(linha.as_bytes()).and_then(|_| s.flush());
                    (s, r)
                });
                let stdin = match escrito {
                    Some((s, Ok(()))) => s,
                    Some((_, Err(e))) => {
                        encerrar_pw_cli(&mut filho, None);
                        let _ = tx_pid.send(Err(format!("não consegui falar com o pw-cli: {e}")));
                        return;
                    }
                    None => {
                        encerrar_pw_cli(&mut filho, None);
                        let _ = tx_pid.send(Err("pw-cli sem entrada padrão".into()));
                        return;
                    }
                };
                let _ = tx_pid.send(Ok(filho.id()));
                // Até mandarem parar (ou soltarem o Mistura sem mandar).
                let _ = rx_parar.recv();
                encerrar_pw_cli(&mut filho, Some(stdin));
                let erros = erros_thread.lock().map(|e| e.clone()).unwrap_or_default();
                if !erros.is_empty() {
                    log::debug!("pw-cli disse: {erros}");
                }
            })
            .map_err(|e| e.to_string())?;
        match rx_pid.recv() {
            Ok(Ok(pid)) => Ok(Self {
                nome,
                pid,
                erros,
                parar: Some(tx_parar),
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err("a thread do pw-cli caiu".into())
            }
        }
    }
}

impl Drop for Mistura {
    fn drop(&mut self) {
        if let Some(p) = self.parar.take() {
            let _ = p.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Lê o stderr de um filho numa thread, guardando as linhas que interessam (o `pw-cli`
/// 1.0 sempre reclama do Profiler; isso é ruído).
fn ler_erros(fonte: Option<std::process::ChildStderr>, guardado: Arc<Mutex<String>>) {
    if let Some(f) = fonte {
        let g = guardado;
        let _ = std::thread::Builder::new()
            .name("bifrost-audio-pw-cli-erros".into())
            .spawn(move || {
                use std::io::BufRead;
                for linha in std::io::BufReader::new(f).lines().map_while(Result::ok) {
                    if linha.contains("Profiler") {
                        continue;
                    }
                    if let Ok(mut s) = g.lock() {
                        // Só o fim (um pw-cli com erro em laço não enche a memória).
                        if s.len() > 2000 {
                            s.clear();
                        }
                        if !s.is_empty() {
                            s.push_str(" | ");
                        }
                        s.push_str(linha.trim());
                    }
                }
            });
    }
}

/// `quit` no `pw-cli`, espera um pouco e, se ele não sair, SIGKILL. Sempre espera o
/// processo (nada de zumbi).
fn encerrar_pw_cli(filho: &mut Child, stdin: Option<ChildStdin>) {
    if let Some(mut s) = stdin {
        let _ = s.write_all(b"quit\n").and_then(|_| s.flush());
        // Fechado aqui (o `quit` já basta; o EOF sozinho não faz o pw-cli 1.0 sair).
    }
    let fim = Instant::now() + PRAZO_SAIR_PW_CLI;
    loop {
        match filho.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < fim => std::thread::sleep(Duration::from_millis(10)),
            _ => break,
        }
    }
    let _ = filho.kill();
    let _ = filho.wait();
}

/// SIGTERM, espera até `prazo` e, se o processo não sair, SIGKILL. Sempre espera o
/// processo (nada de zumbi).
fn encerrar_com_prazo(filho: &mut Child, prazo: Duration) {
    if let Ok(Some(_)) = filho.try_wait() {
        return;
    }
    let pid = i32::try_from(filho.id())
        .ok()
        .and_then(rustix::process::Pid::from_raw);
    let termo = pid
        .is_some_and(|p| rustix::process::kill_process(p, rustix::process::Signal::TERM).is_ok());
    if termo {
        let fim = Instant::now() + prazo;
        while Instant::now() < fim {
            match filho.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) => std::thread::sleep(Duration::from_millis(5)),
                Err(_) => break,
            }
        }
    }
    let _ = filho.kill();
    let _ = filho.wait();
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
///
/// Para parar: SIGTERM, não SIGKILL. O `pw-dump` escreve a saída uma linha por
/// `write()`; morto com SIGKILL no meio de uma atualização, ele deixa um array JSON pela
/// metade, cortado no começo de uma linha (o `EOF while parsing a value at line N column
/// 0` dos logs). Com SIGTERM ele termina o array que está escrevendo e sai (o sinal é
/// tratado no laço dele, entre um despejo e outro). SIGKILL só se não sair no prazo.
struct Monitor {
    filho: Child,
    leitor: Option<JoinHandle<()>>,
    /// Nós pedimos para parar: um fim cortado (só depois do SIGKILL) é esperado.
    parando: Arc<AtomicBool>,
}

/// Prazo para o `pw-dump -m` sair depois do SIGTERM (ele termina o array da vez).
const PRAZO_SAIR_PW_DUMP: Duration = Duration::from_secs(1);

impl Monitor {
    fn iniciar(tx: flume::Sender<Msg>, geracao: u64) -> Result<Self, String> {
        let mut filho = comando(PW_DUMP)
            .args(["-m", "-N"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| erro_iniciar(PW_DUMP, e))?;
        let Some(saida) = filho.stdout.take() else {
            let _ = filho.kill();
            let _ = filho.wait();
            return Err("pw-dump sem saída padrão".into());
        };
        let parando = Arc::new(AtomicBool::new(false));
        let parando_leitor = parando.clone();
        let leitor = std::thread::Builder::new()
            .name("bifrost-audio-pw-dump".into())
            .spawn(move || {
                let r = grafo::ler_lotes(saida, |lote| tx.send(Msg::Lote(geracao, lote)).is_ok());
                if let Err(e) = r {
                    if parando_leitor.load(Ordering::SeqCst) {
                        log::debug!("pw-dump -m parado no meio da saída: {e}");
                    } else {
                        log::warn!("{e}");
                    }
                }
                let _ = tx.send(Msg::FimDump(geracao));
            });
        match leitor {
            Ok(l) => Ok(Self {
                filho,
                leitor: Some(l),
                parando,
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
        self.parando.store(true, Ordering::SeqCst);
        encerrar_com_prazo(&mut self.filho, PRAZO_SAIR_PW_DUMP);
        // Com o processo morto o pipe fecha e a leitura termina.
        if let Some(l) = self.leitor.take() {
            let _ = l.join();
        }
    }
}

/// Faz o grafo bater com a seleção. Devolve o id do sink, se já apareceu.
fn reconciliar(
    grafo: &Grafo,
    selecao: &Selecao,
    sink: &AlvoSink,
    pedidos: &mut Pedidos,
) -> Option<u32> {
    let no = grafo.achar_no(&sink.nome, &sink.pids)?;
    let plano = grafo.planejar_sem_eco(selecao, sink.meu_pid, sink.meu_binario.as_deref(), no);
    for id in &plano.apagar {
        apagar_link(*id);
    }
    pedidos.manter_so(&plano.criar);
    let agora = Instant::now();
    for par in pedidos.filtrar(&plano.criar, agora) {
        pedidos.marcar(par, agora);
        criar_link(par.0, par.1);
    }
    Some(no)
}

/// O sink que recebe os links, como a thread do grafo o procura.
struct AlvoSink {
    nome: String,
    /// Pids que o nó pode informar: o nosso e o do `pw-cli` dono do sink.
    pids: [u32; 2],
    /// O nosso pid (o próprio processo nunca entra na captura: sem eco).
    meu_pid: u32,
    /// O nosso binário como o PipeWire informa (`application.process.binary`): outra
    /// instância do Bifrost fica fora do "tudo menos".
    meu_binario: Option<String>,
}

/// O nome do nosso programa como o PipeWire põe em `application.process.binary` (o
/// fim do `/proc/self/exe`, não o `argv[0]`: confirmado com `exec -a`).
fn meu_binario() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let nome = exe.file_name()?.to_str()?.to_string();
    (!nome.is_empty()).then_some(nome)
}

/// Laço da thread do grafo: aplica o que o `pw-dump` manda, refaz os links e, ao parar,
/// apaga os nossos. `pronto` recebe o id do sink quando ele aparece com as duas entradas.
fn laco(
    rx: flume::Receiver<Msg>,
    tx: flume::Sender<Msg>,
    mut selecao: Selecao,
    sink: AlvoSink,
    monitor: Monitor,
    mut pronto: Option<flume::Sender<u32>>,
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
            // "Pronto" assim que o sink tem as duas entradas, antes dos links: cada link é
            // um `pw-link` (~20 ms), e com muitos programas (centenas de portas) esperar
            // todos estourava o prazo de quem abre a captura, que falhava sem som.
            if pronto.is_some() {
                if let Some(no) = grafo.achar_no(&sink.nome, &sink.pids) {
                    if grafo.tem_entradas(no, &CANAIS_SINK) {
                        if let Some(p) = pronto.take() {
                            let _ = p.send(no);
                        }
                    }
                }
            }
            if let Some(no) = reconciliar(&grafo, &selecao, &sink, &mut pedidos) {
                meu_no = Some(no);
            }
        }
    }

    // Limpeza: apaga todos os links que chegam no sink.
    if let Some(no) = grafo.achar_no(&sink.nome, &sink.pids).or(meu_no) {
        for id in grafo.links_para(no) {
            apagar_link(id);
        }
    }
    drop(monitor);
}

/// Monta `pipewiresrc ! appsink` entregando blocos de 10 ms.
///
/// Nos programas, `sink` é o `node.name` do sink virtual: a captura é o monitor dele.
fn montar(
    modo: &Modo,
    nome_no: &str,
    sink: Option<&str>,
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
            let Some(sink) = sink else {
                return Err(Erro::PipeWire(
                    "captura de programas sem o sink virtual".into(),
                ));
            };
            if fonte.find_property("target-object").is_none() {
                return Err(Erro::PipeWire(
                    "pipewiresrc antigo, sem a propriedade target-object (PipeWire < 0.3.64)"
                        .into(),
                ));
            }
            // O WirePlumber liga o monitor do nosso sink em nós. `dont-reconnect`: se o
            // sink sumir, a captura não vai parar no monitor da saída padrão.
            fonte.set_property("target-object", sink);
            props = props
                .field("media.role", "Music")
                .field("node.description", "Bifrost (som dos programas)")
                .field("stream.capture.sink", "true")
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

/// `set_state(Playing)` com prazo. O `pipewiresrc` pode esperar o PipeWire dentro do
/// `change_state` (stream sem link, PipeWire travado); a troca roda numa thread à parte e,
/// passado o prazo, a fonte leva um `flush-start` (o `unlock` do basesrc acorda a espera)
/// e a pipeline volta a `Null` assim que a thread sair. Nunca bloqueia além do prazo (mais
/// um segundo para a desistência).
fn tocar_com_prazo(pipeline: &gst::Pipeline, prazo: Duration) -> Result<(), String> {
    let (tx, rx) = flume::bounded::<Result<(), String>>(1);
    let desistiu = Arc::new(AtomicBool::new(false));
    let inicio = Instant::now();
    {
        let p = pipeline.clone();
        let desistiu = desistiu.clone();
        std::thread::Builder::new()
            .name("bifrost-audio-abrir".into())
            .spawn(move || {
                let r = p.set_state(gst::State::Playing);
                // Saiu depois da desistência: quem chamou já devolveu erro; desmonta aqui.
                if desistiu.load(Ordering::SeqCst) {
                    let _ = p.set_state(gst::State::Null);
                }
                let _ = tx.send(r.map(|_| ()).map_err(|e| e.to_string()));
            })
            .map_err(|e| e.to_string())?;
    }
    let resultado = match rx.recv_timeout(prazo) {
        Ok(r) => r,
        Err(_) => {
            desistiu.store(true, Ordering::SeqCst);
            // Pelo pad, não pelo elemento: `gst_element_send_event` pega a trava de estado,
            // que a troca presa está segurando (travaria aqui também).
            if let Some(pad) = pipeline
                .by_name("fonte_audio")
                .and_then(|f| f.static_pad("src"))
            {
                pad.send_event(gst::event::FlushStart::new());
            }
            match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(_) => log::debug!("áudio: a abertura destravou depois do prazo"),
                Err(_) => log::warn!(
                    "áudio: a abertura continua presa no PipeWire; a pipeline será \
                     desmontada quando ela sair"
                ),
            }
            return Err(format!(
                "a captura não chegou a PLAYING em {prazo:?} (o PipeWire não ligou o stream)"
            ));
        }
    };
    resultado?;
    // Fontes ao vivo voltam NoPreroll; confere que chegou mesmo a PLAYING.
    let resta = prazo
        .saturating_sub(inicio.elapsed())
        .max(Duration::from_millis(100));
    let (r, atual, _) = pipeline.state(gst::ClockTime::from_nseconds(resta.as_nanos() as u64));
    match (r, atual) {
        (Ok(_), gst::State::Playing) => Ok(()),
        (Err(e), _) => Err(format!("a captura não abriu: {e}")),
        (Ok(_), outro) => Err(format!(
            "a captura não chegou a PLAYING em {prazo:?} (ficou em {outro:?})"
        )),
    }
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

    // Montado aos poucos; se algo falhar no caminho, o Drop desfaz na ordem certa.
    let mut controle = Controle {
        pipeline: None,
        grafo: None,
        mistura: None,
    };

    let sink = match modo {
        Modo::Microfone(_) => None,
        Modo::Programas(ref selecao) => {
            // Confere as ferramentas antes de abrir qualquer coisa.
            rodar_ferramenta(PW_LINK, &["--version"], PRAZO_LINK).map_err(Erro::PipeWire)?;
            rodar_ferramenta(PW_CLI, &["--version"], PRAZO_LINK).map_err(Erro::PipeWire)?;

            // 1. O sink virtual.
            let mistura =
                Mistura::criar(format!("bifrost-mistura-{meu_pid}-{n}")).map_err(Erro::PipeWire)?;
            let alvo = AlvoSink {
                nome: mistura.nome.clone(),
                pids: [meu_pid, mistura.pid],
                meu_pid,
                meu_binario: meu_binario(),
            };
            let nome_sink = mistura.nome.clone();
            let erros_pw_cli = mistura.erros.clone();
            controle.mistura = Some(mistura);

            // 2. O laço de links (ele também avisa quando o sink aparece).
            let (tx, rx) = flume::unbounded();
            let (tx_pronto, rx_pronto) = flume::bounded(1);
            let selecao = selecao.clone();
            let monitor = Monitor::iniciar(tx.clone(), 0).map_err(Erro::PipeWire)?;
            let tx_laco = tx.clone();
            let thread = std::thread::Builder::new()
                .name("bifrost-audio-grafo".into())
                .spawn(move || laco(rx, tx_laco, selecao, alvo, monitor, Some(tx_pronto)))
                .map_err(|e| Erro::PipeWire(e.to_string()))?;
            controle.grafo = Some(LacoGrafo {
                tx,
                thread: Some(thread),
            });
            match rx_pronto.recv_timeout(PRAZO_SINK) {
                Ok(id) => log::debug!("sink virtual {nome_sink} no grafo (nó {id})"),
                Err(_) => {
                    let erros = erros_pw_cli.lock().map(|e| e.clone()).unwrap_or_default();
                    let erros = if erros.is_empty() {
                        String::new()
                    } else {
                        format!("; pw-cli: {erros}")
                    };
                    return Err(Erro::PipeWire(format!(
                        "o sink virtual {nome_sink} não apareceu no grafo em {PRAZO_SINK:?} \
                         (o pw-cli create-node falhou? fábrica support.null-audio-sink \
                         ausente?){erros}"
                    )));
                }
            }
            Some(nome_sink)
        }
    };

    // 3. A captura.
    let pipeline = montar(&modo, &nome_no, sink.as_deref(), faixa, saida)?;
    controle.pipeline = Some(pipeline.clone());
    tocar_com_prazo(&pipeline, PRAZO_PLAYING)
        .map_err(|e| Erro::PipeWire(format!("não consegui abrir a captura no PipeWire: {e}")))?;
    Ok(controle)
}

/// Lista os nós `Stream/Output/Audio` (programas com saída de som aberta).
pub(crate) fn listar_programas() -> Result<Vec<Programa>, Erro> {
    let saida = rodar_ferramenta(PW_DUMP, &["-N"], PRAZO_DUMP).map_err(Erro::PipeWire)?;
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
    fn linha_do_sink_tem_so_texto_fixo() {
        let l = linha_criar_sink("bifrost-mistura-1-2");
        assert!(l.starts_with("create-node adapter { factory.name=support.null-audio-sink "));
        assert!(l.contains(" node.name=bifrost-mistura-1-2 "));
        assert!(l.contains(" object.linger=false "));
        assert!(l.contains(" priority.session=-1 "));
        assert!(l.ends_with("}\n"));
        assert_eq!(l.matches('\n').count(), 1);
    }

    /// A abertura que o PipeWire nunca completa (o `pipewiresrc` antigo, com
    /// `autoconnect=false` e ninguém ligando) volta com erro dentro do prazo.
    #[test]
    fn abertura_presa_tem_prazo() {
        if rodar_ferramenta(PW_CLI, &["info", "0"], PRAZO_LINK).is_err() {
            eprintln!("sem PipeWire rodando: teste pulado");
            return;
        }
        gst::init().unwrap();
        let Ok(fonte) = gst::ElementFactory::make("pipewiresrc")
            .name("fonte_audio")
            .property("autoconnect", false)
            .build()
        else {
            eprintln!("sem pipewiresrc: teste pulado");
            return;
        };
        let props = gst::Structure::builder("props")
            .field("media.type", "Audio")
            .field("media.category", "Capture")
            .field("node.name", "bifrost-teste-preso")
            .field("node.autoconnect", "false")
            .build();
        fonte.set_property("stream-properties", props);
        let (tx, _rx) = flume::bounded(10);
        let p = montar_com(fonte, Faixa::Sistema, tx).unwrap();
        let t = Instant::now();
        let e = tocar_com_prazo(&p, Duration::from_secs(1)).unwrap_err();
        assert!(e.contains("PLAYING"), "{e}");
        assert!(t.elapsed() < Duration::from_secs(3), "{:?}", t.elapsed());
    }

    /// Um grafo grande para o `pw-dump` demorar a escrever: um `pw-cli` com 6 sinks de
    /// 64 canais, `bifrost-teste-largo-{pid}-{rotulo}-{k}` (somem quando ele sai). `None`
    /// sem PipeWire.
    fn grafo_grande(rotulo: &str) -> Option<Child> {
        if rodar_ferramenta(PW_CLI, &["info", "0"], PRAZO_LINK).is_err() {
            eprintln!("sem PipeWire rodando: teste pulado");
            return None;
        }
        let mut pw_cli = comando(PW_CLI)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let canais: Vec<String> = (0..64).map(|i| format!("AUX{i}")).collect();
        let canais = canais.join(" ");
        if let Some(e) = pw_cli.stdin.as_mut() {
            for k in 0..6 {
                let _ = writeln!(
                    e,
                    "create-node adapter {{ factory.name=support.null-audio-sink \
                     node.name=bifrost-teste-largo-{}-{rotulo}-{k} media.class=Audio/Sink \
                     audio.position=[{canais}] object.linger=false priority.session=-100 }}",
                    std::process::id()
                );
            }
            let _ = e.flush();
        }
        std::thread::sleep(Duration::from_millis(800));
        Some(pw_cli)
    }

    /// Para um `pw-dump -m` assim que ele começou a escrever o despejo inicial e devolve
    /// o resultado da leitura de tudo que ele escreveu.
    fn parar_no_meio(parar: impl FnOnce(&mut Child)) -> Result<usize, String> {
        let mut filho = comando(PW_DUMP)
            .args(["-m", "-N"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut saida = filho.stdout.take().unwrap();
        let (tx, rx) = flume::bounded::<()>(1);
        let leitor = std::thread::spawn(move || {
            let mut tudo = Vec::new();
            let mut buf = [0u8; 4096];
            let mut avisou = false;
            while let Ok(n) = saida.read(&mut buf) {
                if n == 0 {
                    break;
                }
                tudo.extend_from_slice(&buf[..n]);
                if !avisou && tudo.len() >= 8192 {
                    avisou = true;
                    let _ = tx.send(());
                }
            }
            tudo
        });
        rx.recv_timeout(Duration::from_secs(5))
            .expect("o pw-dump não escreveu nada");
        parar(&mut filho);
        let tudo = leitor.join().unwrap();
        let mut lotes = 0;
        grafo::ler_lotes(tudo.as_slice(), |_| {
            lotes += 1;
            true
        })?;
        Ok(lotes)
    }

    /// O aviso dos logs (`JSON do pw-dump: EOF while parsing a value at line N column
    /// 0` ao parar a transmissão): o `pw-dump -m` morto com SIGKILL no meio de um
    /// despejo deixa o JSON cortado. Parado com SIGTERM, ele termina o array e sai.
    #[test]
    fn pw_dump_parado_com_sigterm_nao_corta_o_json() {
        let Some(mut pw_cli) = grafo_grande("sigterm") else {
            return;
        };
        // Controle: o jeito antigo (SIGKILL) corta.
        let antigo = parar_no_meio(|f| {
            let _ = f.kill();
            let _ = f.wait();
        });
        // O novo: SIGTERM e espera.
        let novo: Vec<_> = (0..5)
            .map(|_| parar_no_meio(|f| encerrar_com_prazo(f, PRAZO_SAIR_PW_DUMP)))
            .collect();
        let stdin = pw_cli.stdin.take();
        encerrar_pw_cli(&mut pw_cli, stdin);
        let e = antigo.expect_err("o SIGKILL no meio do despejo devia cortar o JSON");
        assert!(e.contains("EOF while parsing"), "{e}");
        for r in novo {
            assert!(r.expect("JSON cortado depois do SIGTERM") >= 1);
        }
    }

    /// A listagem (`pw-dump` sem `-m`) com um grafo do tamanho do da máquina do dono
    /// (mais de 50 mil linhas) chega inteira, sem corte, e rápido: o `rodar_ferramenta`
    /// lê a saída em paralelo, então o pipe cheio não trava nem corta o `pw-dump`.
    #[test]
    fn listagem_com_grafo_grande_vem_inteira() {
        let Some(mut pw_cli) = grafo_grande("lista") else {
            return;
        };
        let t = Instant::now();
        let saida = rodar_ferramenta(PW_DUMP, &["-N"], PRAZO_DUMP);
        let gasto = t.elapsed();
        let programas = listar_programas();
        let stdin = pw_cli.stdin.take();
        encerrar_pw_cli(&mut pw_cli, stdin);
        let saida = saida.expect("pw-dump");
        let linhas = saida.iter().filter(|b| **b == b'\n').count();
        assert!(
            linhas > 50_000,
            "só {linhas} linhas: o grafo de teste não ficou grande"
        );
        let g = grafo::grafo_de(saida.as_slice()).expect("JSON cortado");
        let prefixo = format!("bifrost-teste-largo-{}-lista-", std::process::id());
        let largos = g
            .nos
            .values()
            .filter(|n| n.nome_no.starts_with(&prefixo))
            .count();
        assert_eq!(largos, 6, "{linhas} linhas");
        assert!(programas.is_ok(), "{programas:?}");
        assert!(
            gasto < Duration::from_secs(3),
            "{linhas} linhas em {gasto:?}"
        );
        eprintln!(
            "pw-dump: {linhas} linhas, {} bytes em {gasto:?}",
            saida.len()
        );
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
