//! Implementação com o crate `pipewire` (pipewire-rs), atrás da feature opcional
//! `pipewire-nativo`. O build padrão não usa este arquivo (o `pipewire-rs` roda o
//! `bindgen` no build e precisa do libclang do sistema); a implementação padrão fica em
//! `linux.rs` (GStreamer `pipewiresrc` + `pw-dump`/`pw-link`).
//!
//! Tudo do PipeWire roda numa thread própria com o `MainLoop` dela (os objetos do
//! `pipewire-rs` são `Rc`, não podem sair da thread). A API pública conversa com essa
//! thread por um `pipewire::channel` (comandos) e recebe os blocos por `flume`.
//!
//! O `process` do stream roda no laço principal dessa thread (sem `RT_PROCESS`): assim
//! não há closure nossa rodando na thread de tempo real do PipeWire, e o custo é só
//! alguns µs de atraso a mais, irrelevante perto dos 10 ms do bloco.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::thread::JoinHandle;

use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use pw::types::ObjectType;

use crate::{agora_ns, deve_capturar, BlocoAudio, Erro, Faixa, Fatiador, Programa, Selecao};

pub(crate) enum Modo {
    Programas(Selecao),
    Microfone(Option<String>),
}

enum Comando {
    Selecao(Selecao),
    Parar,
}

/// Lado de fora da thread do PipeWire. Soltar = parar.
pub(crate) struct Controle {
    tx: pw::channel::Sender<Comando>,
    thread: Option<JoinHandle<()>>,
}

impl Controle {
    pub(crate) fn mudar_selecao(&self, s: Selecao) {
        let _ = self.tx.send(Comando::Selecao(s));
    }
}

impl Drop for Controle {
    fn drop(&mut self) {
        let _ = self.tx.send(Comando::Parar);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn erro_pw(e: impl std::fmt::Display) -> Erro {
    Erro::PipeWire(e.to_string())
}

pub(crate) fn iniciar(modo: Modo, saida: flume::Sender<BlocoAudio>) -> Result<Controle, Erro> {
    let (tx, rx) = pw::channel::channel::<Comando>();
    let (pronto_tx, pronto_rx) = std::sync::mpsc::channel::<Result<(), Erro>>();
    let thread = std::thread::Builder::new()
        .name("bifrost-audio-pw".into())
        .spawn(move || {
            if let Err(e) = rodar(modo, saida, rx, &pronto_tx) {
                let _ = pronto_tx.send(Err(e));
            }
        })
        .map_err(erro_pw)?;
    match pronto_rx.recv() {
        Ok(Ok(())) => Ok(Controle {
            tx,
            thread: Some(thread),
        }),
        Ok(Err(e)) => {
            let _ = thread.join();
            Err(e)
        }
        Err(_) => {
            let _ = thread.join();
            Err(Erro::Terminou)
        }
    }
}

/// Uma porta vista no registro.
#[derive(Debug, Clone)]
struct Porta {
    no: u32,
    saida: bool,
    canal: String,
}

#[derive(Default)]
struct Estado {
    selecao: Selecao,
    meu_pid: u32,
    /// Id do nosso nó de captura (quando já conhecido).
    meu_no: Option<u32>,
    programas: HashMap<u32, Programa>,
    portas: HashMap<u32, Porta>,
    /// Links nossos: (porta de saída do programa, nossa porta de entrada) -> proxy.
    links: HashMap<(u32, u32), pw::link::Link>,
}

/// Para quais canais nossos (FL/FR) uma porta de saída vai.
fn destinos(canal: &str) -> &'static [&'static str] {
    match canal {
        "FL" | "SL" | "RL" | "FLC" => &["FL"],
        "FR" | "SR" | "RR" | "FRC" => &["FR"],
        "MONO" | "FC" | "UNK" | "" => &["FL", "FR"],
        _ => &[],
    }
}

/// Programa a partir das propriedades de um nó.
fn programa_de(id: u32, p: &spa::utils::dict::DictRef) -> Option<Programa> {
    if p.get("media.class") != Some("Stream/Output/Audio") {
        return None;
    }
    let nome_no = p.get("node.name").unwrap_or_default().to_string();
    Some(Programa {
        id_no: id,
        nome: p
            .get("application.name")
            .map(str::to_string)
            .unwrap_or_else(|| nome_no.clone()),
        binario: p.get("application.process.binary").map(str::to_string),
        pid: p.get("application.process.id").and_then(|s| s.parse().ok()),
        icone: p.get("application.icon-name").map(str::to_string),
        nome_no,
        midia: p.get("media.name").map(str::to_string),
    })
}

/// Faz o grafo bater com a seleção: cria os links que faltam, apaga os que sobram.
fn reconciliar(estado: &RefCell<Estado>, core: &pw::core::CoreRc) {
    let mut e = estado.borrow_mut();
    let Some(meu_no) = e.meu_no else { return };

    // Nossas portas de entrada por canal.
    let minhas: HashMap<String, u32> = e
        .portas
        .iter()
        .filter(|(_, p)| p.no == meu_no && !p.saida)
        .map(|(id, p)| (p.canal.clone(), *id))
        .collect();
    if minhas.is_empty() {
        return;
    }

    let mut queridos: HashSet<(u32, u32)> = HashSet::new();
    for (id_porta, porta) in &e.portas {
        if !porta.saida {
            continue;
        }
        let Some(prog) = e.programas.get(&porta.no) else {
            continue;
        };
        if !deve_capturar(&e.selecao, prog, e.meu_pid) {
            continue;
        }
        for c in destinos(&porta.canal) {
            if let Some(minha) = minhas.get(*c) {
                queridos.insert((*id_porta, *minha));
            }
        }
    }

    let sobrando: Vec<(u32, u32)> = e
        .links
        .keys()
        .filter(|k| !queridos.contains(k))
        .copied()
        .collect();
    for k in sobrando {
        if let Some(link) = e.links.remove(&k) {
            let _ = core.destroy_object(link);
        }
    }

    for (saida, entrada) in queridos {
        if e.links.contains_key(&(saida, entrada)) {
            continue;
        }
        let Some(no_saida) = e.portas.get(&saida).map(|p| p.no) else {
            continue;
        };
        let props = properties! {
            "link.output.node" => no_saida.to_string(),
            "link.output.port" => saida.to_string(),
            "link.input.node" => meu_no.to_string(),
            "link.input.port" => entrada.to_string(),
            // Some com o nosso cliente: nada sobra no grafo se o Bifrost cair.
            "object.linger" => "false",
        };
        match core.create_object::<pw::link::Link>("link-factory", &props) {
            Ok(link) => {
                log::debug!("link {saida} -> {entrada}");
                e.links.insert((saida, entrada), link);
            }
            Err(err) => log::warn!("não consegui ligar a porta {saida}: {err}"),
        }
    }
}

/// Dados do `process` do stream.
struct DadosStream {
    fatiador: Fatiador,
    canais: usize,
    saida: flume::Sender<BlocoAudio>,
    convertido: Vec<f32>,
}

fn parametros_formato() -> Result<Vec<u8>, Erro> {
    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(crate::TAXA);
    info.set_channels(crate::CANAIS as u32);
    let mut pos = [0u32; spa::sys::SPA_AUDIO_MAX_CHANNELS as usize];
    pos[0] = spa::sys::SPA_AUDIO_CHANNEL_FL;
    pos[1] = spa::sys::SPA_AUDIO_CHANNEL_FR;
    info.set_position(pos);
    let obj = spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    };
    let bytes = spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(obj),
    )
    .map_err(|e| Erro::PipeWire(format!("{e:?}")))?
    .0
    .into_inner();
    Ok(bytes)
}

fn rodar(
    modo: Modo,
    saida: flume::Sender<BlocoAudio>,
    comandos: pw::channel::Receiver<Comando>,
    pronto: &std::sync::mpsc::Sender<Result<(), Erro>>,
) -> Result<(), Erro> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(erro_pw)?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(erro_pw)?;
    let core = context.connect_rc(None).map_err(erro_pw)?;
    let registry = core.get_registry_rc().map_err(erro_pw)?;

    let (faixa, props) = match &modo {
        Modo::Programas(_) => (
            Faixa::Sistema,
            properties! {
                "media.type" => "Audio",
                "media.category" => "Capture",
                "media.role" => "Music",
                "node.name" => "bifrost-captura-programas",
                "node.description" => "Bifrost (som dos programas)",
                // Ninguém (WirePlumber) liga este nó: os links são só os nossos.
                "node.autoconnect" => "false",
                "node.dont-reconnect" => "true",
            },
        ),
        Modo::Microfone(alvo) => {
            let mut p = properties! {
                "media.type" => "Audio",
                "media.category" => "Capture",
                "media.role" => "Communication",
                "node.name" => "bifrost-captura-microfone",
                "node.description" => "Bifrost (microfone)",
            };
            if let Some(a) = alvo {
                p.insert("target.object", a.as_str());
            }
            (Faixa::Microfone, p)
        }
    };

    let estado = Rc::new(RefCell::new(Estado {
        selecao: match &modo {
            Modo::Programas(s) => s.clone(),
            Modo::Microfone(_) => Selecao::So(Vec::new()),
        },
        meu_pid: std::process::id(),
        ..Default::default()
    }));
    let ligar = matches!(modo, Modo::Programas(_));

    let stream =
        pw::stream::StreamRc::new(core.clone(), "bifrost-captura", props).map_err(erro_pw)?;
    let dados = DadosStream {
        fatiador: Fatiador::new(faixa),
        canais: crate::CANAIS,
        saida,
        convertido: Vec::new(),
    };

    let estado_st = estado.clone();
    let core_st = core.clone();
    let _ouvinte_stream = stream
        .add_local_listener_with_user_data(dados)
        .state_changed(move |s, _, _antes, agora| {
            log::debug!("stream de áudio: {agora:?}");
            if ligar
                && matches!(
                    agora,
                    pw::stream::StreamState::Paused | pw::stream::StreamState::Streaming
                )
            {
                let id = s.node_id();
                if estado_st.borrow().meu_no != Some(id) {
                    estado_st.borrow_mut().meu_no = Some(id);
                    reconciliar(&estado_st, &core_st);
                }
            }
        })
        .param_changed(|_, d, id, param| {
            let Some(param) = param else { return };
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            let mut info = spa::param::audio::AudioInfoRaw::new();
            if info.parse(param).is_ok() {
                d.canais = info.channels().max(1) as usize;
                log::info!("áudio negociado: {} Hz, {} canais", info.rate(), d.canais);
            }
        })
        .process(|s, d| {
            let agora = agora_ns();
            let Some(mut buf) = s.dequeue_buffer() else {
                return;
            };
            let datas = buf.datas_mut();
            let Some(data) = datas.first_mut() else {
                return;
            };
            let (offset, tamanho) = {
                let c = data.chunk();
                (c.offset() as usize, c.size() as usize)
            };
            let Some(bytes) = data.data() else { return };
            let fim = (offset + tamanho).min(bytes.len());
            let bytes = &bytes[offset.min(fim)..fim];
            d.convertido.clear();
            d.convertido.extend(
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_le_bytes(*b)),
            );
            for bloco in d.fatiador.empurrar(&d.convertido, d.canais, agora) {
                // Fila cheia = quem consome travou; descartar é melhor que acumular atraso.
                if d.saida.try_send(bloco).is_err() {
                    log::trace!("fila de áudio cheia, bloco descartado");
                }
            }
        })
        .register()
        .map_err(erro_pw)?;

    let bytes = parametros_formato()?;
    let pod =
        spa::pod::Pod::from_bytes(&bytes).ok_or_else(|| Erro::PipeWire("pod inválido".into()))?;
    let mut params = [pod];
    let mut flags = pw::stream::StreamFlags::MAP_BUFFERS;
    if !ligar {
        flags |= pw::stream::StreamFlags::AUTOCONNECT;
    }
    stream
        .connect(spa::utils::Direction::Input, None, flags, &mut params)
        .map_err(erro_pw)?;

    // Registro: programas e portas que aparecem e somem.
    let estado_g = estado.clone();
    let core_g = core.clone();
    let estado_r = estado.clone();
    let core_r = core.clone();
    let _ouvinte_reg = registry
        .add_listener_local()
        .global(move |g| {
            if !ligar {
                return;
            }
            let Some(p) = g.props else { return };
            let mudou = match g.type_ {
                ObjectType::Node => match programa_de(g.id, p) {
                    Some(prog) => {
                        log::debug!("programa com som: {} (nó {})", prog.nome, g.id);
                        estado_g.borrow_mut().programas.insert(g.id, prog);
                        true
                    }
                    None => false,
                },
                ObjectType::Port => {
                    let no = p.get("node.id").and_then(|s| s.parse().ok());
                    let saida = p.get("port.direction") == Some("out");
                    let monitor = p.get("port.monitor") == Some("true");
                    match no {
                        Some(no) if !monitor => {
                            let canal = p.get("audio.channel").unwrap_or_default().to_string();
                            estado_g
                                .borrow_mut()
                                .portas
                                .insert(g.id, Porta { no, saida, canal });
                            true
                        }
                        _ => false,
                    }
                }
                _ => false,
            };
            if mudou {
                reconciliar(&estado_g, &core_g);
            }
        })
        .global_remove(move |id| {
            let mut e = estado_r.borrow_mut();
            e.programas.remove(&id);
            if e.portas.remove(&id).is_some() {
                // O servidor já apagou os links dessa porta; só soltamos os proxies.
                e.links.retain(|(s, en), _| *s != id && *en != id);
            }
            drop(e);
            reconciliar(&estado_r, &core_r);
        })
        .register();

    let estado_c = estado.clone();
    let core_c = core.clone();
    let ml = mainloop.clone();
    let _ouvinte_cmd = comandos.attach(mainloop.loop_(), move |c| match c {
        Comando::Selecao(s) => {
            estado_c.borrow_mut().selecao = s;
            reconciliar(&estado_c, &core_c);
        }
        Comando::Parar => ml.quit(),
    });

    let _ = pronto.send(Ok(()));
    mainloop.run();

    // Limpeza: apaga nossos links e solta o stream.
    let links: Vec<_> = estado.borrow_mut().links.drain().map(|(_, l)| l).collect();
    for l in links {
        let _ = core.destroy_object(l);
    }
    let _ = stream.disconnect();
    Ok(())
}

/// Lista os nós `Stream/Output/Audio` (programas com saída de som aberta).
pub(crate) fn listar_programas() -> Result<Vec<Programa>, Erro> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(erro_pw)?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(erro_pw)?;
    let core = context.connect_rc(None).map_err(erro_pw)?;
    let registry = core.get_registry_rc().map_err(erro_pw)?;

    let lista = Rc::new(RefCell::new(Vec::new()));
    let lista_g = lista.clone();
    let _reg = registry
        .add_listener_local()
        .global(move |g| {
            if g.type_ == ObjectType::Node {
                if let Some(p) = g.props.and_then(|p| programa_de(g.id, p)) {
                    lista_g.borrow_mut().push(p);
                }
            }
        })
        .register();

    // Ida e volta: quando o servidor responde ao `sync`, todos os globais já chegaram.
    let feito = Rc::new(Cell::new(false));
    let pendente = core.sync(0).map_err(erro_pw)?;
    let feito_c = feito.clone();
    let ml = mainloop.clone();
    let _core_l = core
        .add_listener_local()
        .done(move |id, seq| {
            if id == pw::core::PW_ID_CORE && seq == pendente {
                feito_c.set(true);
                ml.quit();
            }
        })
        .register();
    while !feito.get() {
        mainloop.run();
    }
    let mut v = lista.borrow().clone();
    v.sort_by_key(|a| a.nome.to_lowercase());
    Ok(v)
}
