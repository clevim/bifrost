//! Motor no Linux: `bifrost_sinal::Espectador` para a sala e para assistir, e
//! portal → `bifrost_media::Pipeline` → `Transmissor` → `bifrost_sinal::Emissor` para
//! transmitir, com o som dos programas pelo `bifrost_audio`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bifrost_audio::{BlocoAudio, CapturaAudio, Faixa, Filtro, Selecao};
use bifrost_core::proto::{Papel as PapelProto, Rota};
use bifrost_media::receptor::EventoReceptor;
use bifrost_media::{
    ConfigPipeline, ConfigTransmissor, EventoTransmissor, FonteAudio, FonteVideo, Pipeline,
    Transmissor,
};
use bifrost_sinal::{
    Api, Assistindo, Conexao, ConfigEmissor, ConfigEspectador, Emissor, Entrada, Espectador,
    EventoEmissor, EventoEspectador,
};
use tokio::sync::mpsc;

use super::{
    Comando, Destino, Evento, EventoTile, EventoTransmissao, Fonte, Medidas, Papel,
    PedidoTransmissao, PeerId, ProgramaSom, Recursos, SalaNova,
};
use crate::config::{Conteudo, Qualidade};
use crate::video::{Painel, QuadroTela};

pub const RECURSOS: Recursos = Recursos {
    sala: Ok(()),
    transmitir: Ok(()),
    camera: Ok(()),
    som_por_programa: Ok(()),
};

fn conexao(servidor: &str, cabecalhos: &[(String, String)]) -> Conexao {
    Conexao {
        base: servidor.trim().trim_end_matches('/').to_string(),
        cabecalhos: cabecalhos.to_vec(),
    }
}

/// Explica um erro da sinalização para a pessoa.
fn explicar(e: &bifrost_sinal::ErroSinal) -> String {
    use bifrost_sinal::ErroSinal as E;
    match e {
        E::Endereco(_) => {
            "O endereço do servidor não está certo (use https://… ou http://…).".into()
        }
        E::Http(h) if h.is_connect() || h.is_timeout() => {
            "Não deu para falar com o servidor. Ele está no ar?".into()
        }
        E::Status {
            status: 302 | 401 | 403,
            ..
        } => "O Cloudflare Access recusou: confira o service token.".into(),
        E::Status { status, .. } => format!("O servidor respondeu {status}."),
        E::Tempo => "O servidor demorou demais para responder.".into(),
        outro => outro.to_string(),
    }
}

pub async fn criar_sala(
    servidor: String,
    cabecalhos: Vec<(String, String)>,
) -> Result<SalaNova, String> {
    let api = Api::nova(conexao(&servidor, &cabecalhos)).map_err(|e| explicar(&e))?;
    let s = api.criar_sala().await.map_err(|e| explicar(&e))?;
    Ok(SalaNova {
        sala: s.sala,
        convite_emissor: s.convite_emissor,
        convite_espectador: s.convite_espectador,
        expira: s.expira,
    })
}

/// Para quem colou um convite de emissor: pede um de espectador (só o dono consegue).
pub async fn gerar_convite_espectador(
    servidor: String,
    cabecalhos: Vec<(String, String)>,
    sala: String,
) -> Result<String, String> {
    let api = Api::nova(conexao(&servidor, &cabecalhos)).map_err(|e| explicar(&e))?;
    api.gerar_convite(&sala, PapelProto::Espectador, None)
        .await
        .map(|c| c.convite)
        .map_err(|e| explicar(&e))
}

pub fn link_espectador(servidor: &str, sala: &str, convite: &str) -> Result<String, String> {
    super::montar_link(servidor, sala, convite)
}

/// Programas com som aberto agora (roda o `pw-dump`: chame fora da interface).
pub async fn listar_programas() -> Result<Vec<ProgramaSom>, String> {
    let r = tokio::task::spawn_blocking(bifrost_audio::listar_programas)
        .await
        .map_err(|e| e.to_string())?;
    let meu = std::process::id();
    let mut lista: Vec<ProgramaSom> = r
        .map_err(|e| format!("O PipeWire não respondeu ({e})."))?
        .into_iter()
        .filter(|p| p.pid != Some(meu))
        .map(|p| ProgramaSom {
            chave: p
                .binario
                .clone()
                .unwrap_or_else(|| p.nome.clone())
                .to_lowercase(),
            nome: p.nome,
            midia: p.midia,
        })
        .collect();
    // Um programa com vários fluxos (abas) aparece uma vez só.
    lista.sort_by_key(|p| p.nome.to_lowercase());
    lista.dedup_by(|a, b| a.chave == b.chave);
    Ok(lista)
}

pub fn rodar(d: Destino, cmd: mpsc::UnboundedReceiver<Comando>, tx: flume::Sender<Evento>) {
    tokio::spawn(laco(d, cmd, tx));
}

struct Tile {
    _assistindo: Arc<Assistindo>,
    receptor: Arc<bifrost_media::Receptor>,
    parar: Arc<AtomicBool>,
}

impl Drop for Tile {
    fn drop(&mut self) {
        self.parar.store(true, Ordering::Relaxed);
    }
}

fn iniciar_espectador(d: &Destino) -> Arc<Espectador> {
    Arc::new(Espectador::iniciar(ConfigEspectador {
        conexao: conexao(&d.servidor, &d.cabecalhos),
        entrada: Entrada {
            sala: d.sala.clone(),
            convite: d.convite_espectador.clone(),
            nome: d.nome.clone(),
            upload_kbps: None,
            ajuda_transmitir: false,
        },
        reconectar: true,
    }))
}

async fn laco(
    mut d: Destino,
    mut cmd: mpsc::UnboundedReceiver<Comando>,
    tx: flume::Sender<Evento>,
) {
    let mut esp = iniciar_espectador(&d);
    let mut eventos = esp.eventos();
    let mut sala_viva = true;
    // Tiles abertos e os que a pessoa quer (reabrem sozinhos depois de uma reconexão).
    let mut tiles: HashMap<PeerId, Tile> = HashMap::new();
    let mut desejados: HashMap<PeerId, Arc<Painel>> = HashMap::new();
    let mut transmissao: Option<(mpsc::UnboundedSender<CmdTx>, tokio::task::JoinHandle<()>)> = None;
    let (tx_aberto, rx_aberto) = flume::unbounded::<(PeerId, Result<Tile, String>)>();
    let enviar = |e: Evento| {
        let _ = tx.send(e);
    };

    loop {
        tokio::select! {
            e = eventos.recv_async(), if sala_viva => {
                let Ok(e) = e else {
                    // o espectador acabou (recusa definitiva); a troca de nome cria outro
                    sala_viva = false;
                    continue;
                };
                match e {
                    EventoEspectador::Conectando { tentativa } => enviar(Evento::Conectando { tentativa }),
                    EventoEspectador::NaSala { voce, .. } => enviar(Evento::NaSala { voce }),
                    EventoEspectador::Recusado { motivo } => enviar(Evento::Recusado(motivo)),
                    EventoEspectador::Entrou { quem, nome, papel } => enviar(Evento::Entrou {
                        quem,
                        nome,
                        papel: if papel == PapelProto::Emissor { Papel::Emissor } else { Papel::Espectador },
                    }),
                    EventoEspectador::Saiu { quem } => enviar(Evento::Saiu { quem }),
                    EventoEspectador::TransmissaoNoAr { emissor, nome } => {
                        enviar(Evento::NoAr { emissor, nome });
                        if let Some(p) = desejados.get(&emissor) {
                            if !tiles.contains_key(&emissor) {
                                abrir(esp.clone(), emissor, p.clone(), tx.clone(), tx_aberto.clone());
                            }
                        }
                    }
                    EventoEspectador::TransmissaoFora { emissor } => {
                        tiles.remove(&emissor);
                        enviar(Evento::ForaDoAr { emissor });
                    }
                    EventoEspectador::Caiu { motivo } => enviar(Evento::Caiu(motivo)),
                    EventoEspectador::Encerrado => enviar(Evento::Encerrado),
                }
            }
            r = rx_aberto.recv_async() => {
                let Ok((emissor, r)) = r else { continue };
                match r {
                    Ok(t) if desejados.contains_key(&emissor) => { tiles.insert(emissor, t); }
                    Ok(_) => {}
                    Err(e) => {
                        desejados.remove(&emissor);
                        enviar(Evento::Tile { emissor, ev: EventoTile::Erro(e) });
                    }
                }
            }
            c = cmd.recv() => {
                let Some(c) = c else { break };
                match c {
                    Comando::Sair => break,
                    Comando::Assistir { emissor, painel } => {
                        desejados.insert(emissor, painel.clone());
                        if !tiles.contains_key(&emissor) {
                            abrir(esp.clone(), emissor, painel, tx.clone(), tx_aberto.clone());
                        }
                    }
                    Comando::PararDeAssistir(emissor) => {
                        desejados.remove(&emissor);
                        tiles.remove(&emissor);
                    }
                    Comando::Volume(emissor, v) => {
                        if let Some(t) = tiles.get(&emissor) { t.receptor.volume(v); }
                    }
                    Comando::Mudo(emissor, m) => {
                        if let Some(t) = tiles.get(&emissor) { t.receptor.mudo(m); }
                    }
                    Comando::Renomear(nome) => {
                        d.nome = nome;
                        tiles.clear();
                        let antigo = std::mem::replace(&mut esp, iniciar_espectador(&d));
                        eventos = esp.eventos();
                        sala_viva = true;
                        if let Ok(a) = Arc::try_unwrap(antigo) {
                            tokio::spawn(a.sair());
                        }
                    }
                    Comando::Transmitir(p) => {
                        if transmissao.is_some() { continue; }
                        let Some(convite) = d.convite_emissor.clone() else {
                            enviar(Evento::Transmissao(EventoTransmissao::Erro(
                                "Este convite só deixa assistir.".into(),
                            )));
                            continue;
                        };
                        let (ctx, crx) = mpsc::unbounded_channel();
                        let h = tokio::spawn(transmitir(p, d.clone(), convite, tx.clone(), crx));
                        transmissao = Some((ctx, h));
                    }
                    Comando::PararTransmissao => {
                        if let Some((c, _)) = &transmissao { let _ = c.send(CmdTx::Parar); }
                    }
                    Comando::Programas(l) => {
                        if let Some((c, _)) = &transmissao { let _ = c.send(CmdTx::Programas(l)); }
                    }
                    Comando::Silenciar(m) => {
                        if let Some((c, _)) = &transmissao { let _ = c.send(CmdTx::Silenciar(m)); }
                    }
                    Comando::Conteudo(_) | Comando::Qualidade(_) => {
                        // valem para a próxima transmissão (a pipeline não troca no meio)
                    }
                }
            }
        }
        if transmissao.as_ref().is_some_and(|(_, h)| h.is_finished()) {
            transmissao = None;
        }
    }

    // saída: transmissão primeiro (avisa os espectadores), depois a sala
    if let Some((c, h)) = transmissao.take() {
        let _ = c.send(CmdTx::Parar);
        let _ = tokio::time::timeout(Duration::from_secs(5), h).await;
    }
    tiles.clear();
    if let Ok(e) = Arc::try_unwrap(esp) {
        e.sair().await;
    }
}

/// Abre um tile sem travar o laço (subir a pipeline de decodificação leva dezenas de ms).
fn abrir(
    esp: Arc<Espectador>,
    emissor: PeerId,
    painel: Arc<Painel>,
    tx: flume::Sender<Evento>,
    pronto: flume::Sender<(PeerId, Result<Tile, String>)>,
) {
    tokio::spawn(async move {
        let r = tokio::task::spawn_blocking(move || esp.assistir(emissor)).await;
        let r = match r {
            Ok(Ok(a)) => Ok(ligar_tile(Arc::new(a), emissor, painel, tx)),
            Ok(Err(e)) => Err(format!("Não deu para abrir a transmissão: {e}")),
            Err(e) => Err(e.to_string()),
        };
        let _ = pronto.send((emissor, r));
    });
}

fn ligar_tile(
    a: Arc<Assistindo>,
    emissor: PeerId,
    painel: Arc<Painel>,
    tx: flume::Sender<Evento>,
) -> Tile {
    let receptor = a.receptor.clone();
    let parar = Arc::new(AtomicBool::new(false));

    // quadros → painel (só o mais novo importa)
    let quadros = receptor.quadros();
    let p = parar.clone();
    let _ = std::thread::Builder::new()
        .name(format!("bifrost-tile-{emissor}"))
        .spawn(move || loop {
            match quadros.recv_timeout(Duration::from_millis(250)) {
                Ok(mut q) => {
                    while let Ok(n) = quadros.try_recv() {
                        q = n;
                    }
                    painel.publicar(QuadroTela {
                        largura: q.largura,
                        altura: q.altura,
                        rgba: q.rgba,
                    });
                }
                Err(flume::RecvTimeoutError::Timeout) => {}
                Err(flume::RecvTimeoutError::Disconnected) => break,
            }
            if p.load(Ordering::Relaxed) {
                break;
            }
        });

    // eventos do receptor → interface (o nível do som vem bem mais rápido: no máx. 15/s)
    let eventos = receptor.eventos();
    let p = parar.clone();
    tokio::spawn(async move {
        let mut ultimo_nivel = Instant::now() - Duration::from_secs(1);
        while let Ok(e) = eventos.recv_async().await {
            if p.load(Ordering::Relaxed) {
                break;
            }
            let ev = match e {
                EventoReceptor::Conectado => EventoTile::Conectado,
                EventoReceptor::Desconectado => EventoTile::Desconectado,
                EventoReceptor::PrimeiroQuadro => EventoTile::PrimeiroQuadro,
                EventoReceptor::Estatistica(s) => EventoTile::Estatistica {
                    fps: s.fps,
                    kbps: s.kbps,
                    rtt_ms: s.rtt_ms,
                    resolucao: s.resolucao,
                },
                EventoReceptor::NivelAudio(n) => {
                    if ultimo_nivel.elapsed() < Duration::from_millis(66) {
                        continue;
                    }
                    ultimo_nivel = Instant::now();
                    EventoTile::Nivel(n)
                }
                EventoReceptor::CandidatoLocal(_) => continue,
            };
            if tx.send(Evento::Tile { emissor, ev }).is_err() {
                break;
            }
        }
    });

    Tile {
        _assistindo: a,
        receptor,
        parar,
    }
}

// ---------------------------------------------------------------- transmissão

enum CmdTx {
    Parar,
    Programas(Vec<String>),
    Silenciar(bool),
}

fn selecao(programas: &[String]) -> Selecao {
    if programas.is_empty() {
        Selecao::TudoMenos(Filtro::discord())
    } else {
        Selecao::So(programas.iter().map(Filtro::nome).collect())
    }
}

/// Fonte de teste (`BIFROST_FONTE_TESTE=1`): imagem e som sintéticos, sem portal nem
/// PipeWire. Serve para testar o app numa máquina sem compositor (CI, Xvfb).
fn fonte_de_teste() -> bool {
    std::env::var("BIFROST_FONTE_TESTE").is_ok_and(|v| !v.is_empty() && v != "0")
}

/// Liga o som à pipeline passando por um fio que mede o nível (VU) e silencia.
fn fio_do_som(
    blocos: flume::Receiver<BlocoAudio>,
    mudo: Arc<AtomicBool>,
    tx: flume::Sender<Evento>,
) -> flume::Receiver<BlocoAudio> {
    let (saida, rx) = flume::bounded(200);
    let _ = std::thread::Builder::new()
        .name("bifrost-som".into())
        .spawn(move || {
            let mut pico = 0.0f32;
            let mut n = 0u32;
            while let Ok(mut b) = blocos.recv() {
                if mudo.load(Ordering::Relaxed) {
                    b.amostras.iter_mut().for_each(|a| *a = 0.0);
                } else {
                    pico = b.amostras.iter().fold(pico, |m, a| m.max(a.abs()));
                }
                n += 1;
                // ~15 por segundo (blocos de 10 ms)
                if n >= 7 {
                    let _ = tx.try_send(Evento::VuEu(pico.min(1.0)));
                    pico = 0.0;
                    n = 0;
                }
                if saida.send(b).is_err() {
                    break;
                }
            }
        });
    rx
}

/// Som de teste: uma nota suave que sobe e desce de volume, em blocos de 10 ms no tempo real.
fn som_de_teste(parar: Arc<AtomicBool>) -> flume::Receiver<BlocoAudio> {
    let (tx, rx) = flume::bounded(200);
    let _ = std::thread::Builder::new()
        .name("bifrost-som-teste".into())
        .spawn(move || {
            let inicio = Instant::now();
            let mut amostra = 0u64;
            let mut bloco = 0u64;
            while !parar.load(Ordering::Relaxed) {
                let mut v = Vec::with_capacity(bifrost_audio::QUADROS_POR_BLOCO * 2);
                for _ in 0..bifrost_audio::QUADROS_POR_BLOCO {
                    let t = amostra as f32 / bifrost_audio::TAXA as f32;
                    let env = 0.18 + 0.14 * (t * 1.3).sin() * (t * 0.37).cos();
                    let s = (t * 2.0 * std::f32::consts::PI * 330.0).sin() * env;
                    v.push(s);
                    v.push(s);
                    amostra += 1;
                }
                let b = BlocoAudio {
                    faixa: Faixa::Sistema,
                    amostras: v,
                    ts_ns: bifrost_audio::agora_ns(),
                    descontinuidade: bloco == 0,
                };
                if tx.send(b).is_err() {
                    break;
                }
                bloco += 1;
                let alvo = inicio + Duration::from_millis(10 * bloco);
                if let Some(espera) = alvo.checked_duration_since(Instant::now()) {
                    std::thread::sleep(espera);
                }
            }
        });
    rx
}

async fn transmitir(
    p: PedidoTransmissao,
    d: Destino,
    convite: String,
    tx: flume::Sender<Evento>,
    mut cmd: mpsc::UnboundedReceiver<CmdTx>,
) {
    let enviar = |e: EventoTransmissao| {
        let _ = tx.send(Evento::Transmissao(e));
    };
    // Enquanto o portal espera a pessoa escolher a tela, "Cancelar" já vale.
    let iniciada = tokio::select! {
        r = iniciar_transmissao(&p, &d, convite, &tx, &enviar) => Some(r),
        _ = esperar_parar(&mut cmd) => None,
    };
    match iniciada {
        Some(Ok(mut t)) => {
            t.rodar(&mut cmd, &tx, &enviar).await;
            t.encerrar().await;
        }
        Some(Err(e)) => enviar(EventoTransmissao::Erro(e)),
        None => {}
    }
    enviar(EventoTransmissao::Parou);
}

/// Espera um "parar" (os outros comandos não valem antes de entrar no ar).
async fn esperar_parar(cmd: &mut mpsc::UnboundedReceiver<CmdTx>) {
    loop {
        match cmd.recv().await {
            None | Some(CmdTx::Parar) => return,
            Some(_) => {}
        }
    }
}

struct Transmissao {
    emissor: Option<Emissor>,
    transmissor: Option<Arc<Transmissor>>,
    pipeline: Option<Pipeline>,
    captura: Option<CapturaAudio>,
    sessao_tela: Option<bifrost_capture::SessaoTela>,
    _sessao_camera: Option<bifrost_capture::SessaoCamera>,
    mudo: Arc<AtomicBool>,
    parar_teste: Arc<AtomicBool>,
    resolucao: Option<(u32, u32)>,
}

async fn iniciar_transmissao(
    p: &PedidoTransmissao,
    d: &Destino,
    convite: String,
    tx: &flume::Sender<Evento>,
    enviar: &impl Fn(EventoTransmissao),
) -> Result<Transmissao, String> {
    let teste = fonte_de_teste();
    let mudo = Arc::new(AtomicBool::new(p.silenciado));
    let parar_teste = Arc::new(AtomicBool::new(false));
    let mut sessao_tela = None;
    let mut sessao_camera = None;
    let resolucao;

    // 1. a imagem
    let video = if teste {
        resolucao = Some((1280, 720));
        FonteVideo::Teste {
            largura: 1280,
            altura: 720,
            fps: 30,
            padrao: "ball".into(),
        }
    } else {
        enviar(EventoTransmissao::Escolhendo);
        match p.fonte {
            Fonte::Tela => {
                let s = bifrost_capture::pedir_tela(bifrost_capture::OpcoesTela::default())
                    .await
                    .map_err(|e| match e {
                        bifrost_capture::Erro::Cancelado => {
                            "Você cancelou a escolha da tela.".to_string()
                        }
                        outro => format!("O portal de tela falhou: {outro}"),
                    })?;
                let f = s
                    .fontes
                    .first()
                    .ok_or("O portal não devolveu nenhuma tela.")?;
                resolucao = f.tamanho.map(|(w, h)| (w.max(0) as u32, h.max(0) as u32));
                let fd = f.duplicar_fd().map_err(|e| e.to_string())?;
                let no = f.no;
                sessao_tela = Some(s);
                FonteVideo::PipeWire { fd, no }
            }
            Fonte::Camera => {
                let s = bifrost_capture::pedir_camera().await.map_err(|e| match e {
                    bifrost_capture::Erro::SemCamera => "Nenhuma câmera encontrada.".to_string(),
                    bifrost_capture::Erro::Cancelado => "Você não liberou a câmera.".to_string(),
                    outro => format!("O portal da câmera falhou: {outro}"),
                })?;
                let (f, _) = s.cameras.first().ok_or("Nenhuma câmera encontrada.")?;
                resolucao = f.tamanho.map(|(w, h)| (w.max(0) as u32, h.max(0) as u32));
                let fd = f.duplicar_fd().map_err(|e| e.to_string())?;
                let no = f.no;
                sessao_camera = Some(s);
                FonteVideo::PipeWire { fd, no }
            }
        }
    };
    enviar(EventoTransmissao::Iniciando);

    // 2. o som (sem som não impede a imagem)
    let mut captura = None;
    let (audio, som) = if teste {
        let rx = fio_do_som(som_de_teste(parar_teste.clone()), mudo.clone(), tx.clone());
        (Some(FonteAudio::Blocos(rx)), "Som de teste".to_string())
    } else {
        let sel = selecao(&p.programas);
        match tokio::task::spawn_blocking(move || CapturaAudio::programas(sel)).await {
            Ok(Ok(c)) => {
                let rx = fio_do_som(c.blocos().clone(), mudo.clone(), tx.clone());
                captura = Some(c);
                (
                    Some(FonteAudio::Blocos(rx)),
                    super::descrever_som(&p.programas),
                )
            }
            Ok(Err(e)) => (None, format!("Sem som: {e}")),
            Err(e) => (None, format!("Sem som: {e}")),
        }
    };

    // 3. codificação
    let (fps, kbps, bwe) = match (p.qualidade, p.conteudo) {
        (Qualidade::Fixa { fps, kbps }, _) => (fps, kbps, false),
        (Qualidade::Automatica, Conteudo::Jogo) => (60, 6000, true),
        // texto e código: menos quadros, cada um mais nítido
        (Qualidade::Automatica, Conteudo::Texto) => (30, 6000, true),
    };
    let cfg = ConfigPipeline {
        video: Some(video),
        audio,
        codificador: teste.then_some(bifrost_media::Codificador::X264),
        bitrate_kbps: kbps,
        fps_max: fps,
        ..Default::default()
    };
    let (pipeline, quadros) = tokio::task::spawn_blocking(move || Pipeline::iniciar(cfg))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("Não deu para codificar: {e}"))?;
    let codificador = pipeline
        .codificador()
        .map(|c| format!("{c:?}"))
        .unwrap_or_default();

    // 4. envio P2P e sinalização
    let transmissor = Arc::new(
        Transmissor::iniciar(
            ConfigTransmissor {
                bwe,
                bitrate_inicial_kbps: kbps,
                bitrate_max_kbps: if bwe { 20_000 } else { kbps },
                ..Default::default()
            },
            quadros,
            pipeline.controle(),
        )
        .map_err(|e| format!("Não deu para abrir o envio: {e}"))?,
    );
    let emissor = Emissor::iniciar(
        ConfigEmissor {
            conexao: conexao(&d.servidor, &d.cabecalhos),
            entrada: Entrada {
                sala: d.sala.clone(),
                convite,
                nome: d.nome.clone(),
                upload_kbps: None,
                ajuda_transmitir: false,
            },
            reconectar: true,
            usar_stun_do_servidor: true,
        },
        transmissor.clone(),
    );
    enviar(EventoTransmissao::NoAr {
        resolucao,
        codificador,
        som,
    });
    Ok(Transmissao {
        emissor: Some(emissor),
        transmissor: Some(transmissor),
        pipeline: Some(pipeline),
        captura,
        sessao_tela,
        _sessao_camera: sessao_camera,
        mudo,
        parar_teste,
        resolucao,
    })
}

impl Transmissao {
    async fn rodar(
        &mut self,
        cmd: &mut mpsc::UnboundedReceiver<CmdTx>,
        _tx: &flume::Sender<Evento>,
        enviar: &impl Fn(EventoTransmissao),
    ) {
        let Some(emissor) = &self.emissor else { return };
        let eventos = emissor.eventos();
        let mut tique = tokio::time::interval(Duration::from_secs(1));
        let mut bytes_antes = 0u64;
        let mut repasse = false;
        let mut problema: Option<String> = None;
        let mut quem: Vec<PeerId> = Vec::new();
        loop {
            tokio::select! {
                e = eventos.recv_async() => {
                    let Ok(e) = e else { break };
                    match e {
                        EventoEmissor::NaSala { voce, .. } => {
                            problema = None;
                            enviar(EventoTransmissao::MeuEmissor(voce));
                        }
                        EventoEmissor::Recusado { motivo } => {
                            enviar(EventoTransmissao::Erro(format!("O servidor recusou a transmissão: {motivo}")));
                            break;
                        }
                        EventoEmissor::Caiu { reconecta_em, .. } => {
                            problema = Some(match reconecta_em {
                                Some(t) => format!("reconectando em {} s", t.as_secs().max(1)),
                                None => "sem conexão".into(),
                            });
                        }
                        EventoEmissor::Rota(Rota::Repasse) => repasse = true,
                        EventoEmissor::Transmissor(EventoTransmissor::Conectado(p)) => {
                            if !quem.contains(&p) {
                                quem.push(p);
                            }
                        }
                        EventoEmissor::Transmissor(EventoTransmissor::Desconectado(p))
                        | EventoEmissor::Saiu { quem: p } => quem.retain(|q| *q != p),
                        EventoEmissor::Encerrado => break,
                        _ => {}
                    }
                }
                _ = tique.tick() => {
                    let (Some(pipeline), Some(transmissor)) = (&self.pipeline, &self.transmissor) else { break };
                    let agora = pipeline.estatisticas.bytes_video.load(Ordering::Relaxed);
                    let kbps = (agora.saturating_sub(bytes_antes) * 8 / 1000) as u32;
                    bytes_antes = agora;
                    let assistindo = transmissor.espectadores();
                    if let Some(e) = pipeline.erro() {
                        enviar(EventoTransmissao::Erro(format!("A codificação parou: {e}")));
                        break;
                    }
                    enviar(EventoTransmissao::Medidas(Medidas {
                        resolucao: self.resolucao,
                        kbps,
                        assistindo,
                        via: Some(if repasse { "P2P + repasse".into() } else { "P2P".into() }),
                        problema: problema.clone(),
                        quem: quem.clone(),
                    }));
                }
                c = cmd.recv() => match c {
                    None | Some(CmdTx::Parar) => break,
                    Some(CmdTx::Silenciar(m)) => self.mudo.store(m, Ordering::Relaxed),
                    Some(CmdTx::Programas(l)) => {
                        if let Some(c) = &self.captura {
                            c.mudar_selecao(selecao(&l));
                            enviar(EventoTransmissao::Som(super::descrever_som(&l)));
                        }
                    }
                },
            }
        }
    }

    async fn encerrar(&mut self) {
        if let Some(e) = self.emissor.take() {
            e.sair().await;
        }
        self.parar_teste.store(true, Ordering::Relaxed);
        let transmissor = self.transmissor.take();
        let pipeline = self.pipeline.take();
        let captura = self.captura.take();
        // parar a pipeline espera as threads do GStreamer: fora do laço do tokio
        let _ = tokio::task::spawn_blocking(move || {
            drop(transmissor);
            drop(pipeline);
            drop(captura);
        })
        .await;
        if let Some(s) = self.sessao_tela.take() {
            let _ = s.fechar().await;
        }
    }
}
