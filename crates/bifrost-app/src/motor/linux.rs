//! Motor no Linux: `bifrost_sinal::Espectador` para a sala e para assistir, e
//! portal → `bifrost_media::Pipeline` → `Transmissor` → `bifrost_sinal::Emissor` para
//! transmitir, com o som dos programas pelo `bifrost_audio`.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use bifrost_audio::{BlocoAudio, CapturaAudio, Faixa, Filtro, Selecao};
use bifrost_core::proto::{Papel as PapelProto, Rota};
use bifrost_media::pipeline::RamoLocal;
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
    PedidoTransmissao, PeerId, ProgramaSom, Propria, Recursos, SalaNova,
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

pub fn rodar(
    d: Destino,
    cmd: mpsc::UnboundedReceiver<Comando>,
    tx: flume::Sender<Evento>,
    propria: Arc<Propria>,
) {
    tokio::spawn(laco(d, cmd, tx, propria));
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
            camera: false,
        },
        reconectar: true,
    }))
}

/// A transmissão (no máximo uma) e o pedido que espera a anterior terminar de encerrar.
///
/// A tarefa da transmissão é recolhida pelo próprio `select!` do laço ([`Vaga::terminou`])
/// assim que acaba. Antes, ela só era recolhida no fim de uma volta do laço; como uma
/// transmissão que acaba não gera nenhum evento da sala depois de encerrar, o identificador
/// ficava lá, já terminado, e o próximo "Compartilhar" era ignorado em silêncio (`if
/// transmissao.is_some() { continue }`): a interface ficava parada em "Abrindo…" sem a
/// janela do portal aparecer.
struct Vaga<P, C> {
    atual: Option<(mpsc::UnboundedSender<C>, tokio::task::JoinHandle<()>)>,
    pendente: Option<P>,
}

impl<P, C> Vaga<P, C> {
    fn nova() -> Self {
        Self {
            atual: None,
            pendente: None,
        }
    }

    fn ocupada(&self) -> bool {
        self.atual.is_some()
    }

    /// Um pedido novo. `Some(p)`: pode começar já. `None`: a anterior ainda está
    /// encerrando; este começa assim que ela acabar.
    fn pedir(&mut self, p: P) -> Option<P> {
        if self.atual.as_ref().is_some_and(|(_, h)| h.is_finished()) {
            self.atual = None;
        }
        if self.atual.is_some() {
            self.pendente = Some(p);
            None
        } else {
            Some(p)
        }
    }

    fn ligar(&mut self, cmd: mpsc::UnboundedSender<C>, h: tokio::task::JoinHandle<()>) {
        self.atual = Some((cmd, h));
    }

    /// Manda um comando à transmissão atual. `false` = não há nenhuma rodando.
    fn enviar(&self, c: C) -> bool {
        self.atual
            .as_ref()
            .is_some_and(|(cmd, h)| !h.is_finished() && cmd.send(c).is_ok())
    }

    /// Desiste do pedido que esperava. `true` = havia um.
    fn cancelar_pendente(&mut self) -> bool {
        self.pendente.take().is_some()
    }

    /// Espera a transmissão atual acabar (para sempre se não há nenhuma; use com a
    /// condição `if vaga.ocupada()` no `select!`) e devolve o pedido que esperava.
    /// Pode ser cancelada a qualquer momento (o `JoinHandle` fica).
    async fn terminou(&mut self) -> Option<P> {
        match &mut self.atual {
            Some((_, h)) => {
                if let Err(e) = h.await {
                    log::error!("transmissão: a tarefa terminou com erro: {e}");
                }
                self.atual = None;
                self.pendente.take()
            }
            None => std::future::pending().await,
        }
    }
}

fn comecar_transmissao(
    p: PedidoTransmissao,
    d: &Destino,
    tx: &flume::Sender<Evento>,
    propria: &Arc<Propria>,
    vaga: &mut Vaga<PedidoTransmissao, CmdTx>,
) {
    let fonte = p.fonte;
    let Some(convite) = d.convite_emissor.clone() else {
        let _ = tx.send(Evento::Transmissao(
            fonte,
            EventoTransmissao::Erro("Este convite só deixa assistir.".into()),
        ));
        let _ = tx.send(Evento::Transmissao(fonte, EventoTransmissao::Parou));
        return;
    };
    let (ctx, crx) = mpsc::unbounded_channel();
    let h = tokio::spawn(transmitir(
        p,
        d.clone(),
        convite,
        tx.clone(),
        crx,
        propria.clone(),
    ));
    vaga.ligar(ctx, h);
}

async fn laco(
    mut d: Destino,
    mut cmd: mpsc::UnboundedReceiver<Comando>,
    tx: flume::Sender<Evento>,
    propria: Arc<Propria>,
) {
    let mut esp = iniciar_espectador(&d);
    let mut eventos = esp.eventos();
    let mut sala_viva = true;
    // Tiles abertos e os que a pessoa quer (reabrem sozinhos depois de uma reconexão).
    let mut tiles: HashMap<PeerId, Tile> = HashMap::new();
    let mut desejados: HashMap<PeerId, Arc<Painel>> = HashMap::new();
    // Tela e câmera são independentes: a pessoa pode transmitir as duas ao mesmo tempo.
    let mut vaga_tela: Vaga<PedidoTransmissao, CmdTx> = Vaga::nova();
    let mut vaga_camera: Vaga<PedidoTransmissao, CmdTx> = Vaga::nova();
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
                    EventoEspectador::TransmissaoNoAr { emissor, nome, camera } => {
                        enviar(Evento::NoAr { emissor, nome, camera });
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
            pendente = vaga_tela.terminou(), if vaga_tela.ocupada() => {
                log::info!("transmissão (tela): tarefa recolhida");
                if let Some(p) = pendente {
                    log::info!("transmissão (tela): começando a que esperava a anterior encerrar");
                    comecar_transmissao(p, &d, &tx, &propria, &mut vaga_tela);
                }
            }
            pendente = vaga_camera.terminou(), if vaga_camera.ocupada() => {
                log::info!("transmissão (câmera): tarefa recolhida");
                if let Some(p) = pendente {
                    log::info!("transmissão (câmera): começando a que esperava a anterior encerrar");
                    comecar_transmissao(p, &d, &tx, &propria, &mut vaga_camera);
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
                        log::info!("transmissão: pedido ({:?}, {:?}, {:?})", p.fonte, p.conteudo, p.qualidade);
                        let vaga = match p.fonte {
                            Fonte::Tela => &mut vaga_tela,
                            Fonte::Camera => &mut vaga_camera,
                        };
                        match vaga.pedir(p) {
                            Some(p) => comecar_transmissao(p, &d, &tx, &propria, vaga),
                            None => log::info!(
                                "transmissão: a anterior ainda está encerrando; esta começa logo depois"
                            ),
                        }
                    }
                    Comando::PararTransmissao(fonte) => {
                        let vaga = match fonte {
                            Fonte::Tela => &mut vaga_tela,
                            Fonte::Camera => &mut vaga_camera,
                        };
                        if vaga.cancelar_pendente() {
                            log::info!("transmissão ({fonte:?}): pedido que esperava foi cancelado");
                            enviar(Evento::Transmissao(fonte, EventoTransmissao::Parou));
                        } else if !vaga.enviar(CmdTx::Parar) {
                            // Nada rodando: a interface não pode ficar presa em "Parando…".
                            log::info!("transmissão ({fonte:?}): parar sem nenhuma rodando");
                            enviar(Evento::Transmissao(fonte, EventoTransmissao::Parou));
                        }
                    }
                    Comando::Programas(l) => {
                        vaga_tela.enviar(CmdTx::Programas(l));
                    }
                    Comando::Silenciar(m) => {
                        vaga_tela.enviar(CmdTx::Silenciar(m));
                    }
                    Comando::Conteudo(_) | Comando::Qualidade(_) => {
                        // valem para a próxima transmissão (a pipeline não troca no meio)
                    }
                }
            }
        }
    }

    // saída: transmissões primeiro (avisa os espectadores), depois a sala
    let mut encerrando = Vec::new();
    for vaga in [&mut vaga_tela, &mut vaga_camera] {
        if let Some((c, h)) = vaga.atual.take() {
            let _ = c.send(CmdTx::Parar);
            encerrando.push(h);
        }
    }
    for h in encerrando {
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
        .spawn(move || {
            loop {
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
    propria: Arc<Propria>,
) {
    let fonte = p.fonte;
    let enviar = |e: EventoTransmissao| {
        let _ = tx.send(Evento::Transmissao(fonte, e));
    };
    log::info!("transmissão: começando ({fonte:?})");
    // "Cancelar" vale desde já: o portal recebe o aviso e fecha a sessão (e a janela de
    // escolha) antes de a tarefa acabar.
    let (cancelar, cancelado) = tokio::sync::watch::channel(false);
    let iniciar = iniciar_transmissao(&p, &d, convite, &tx, &enviar, cancelado, &propria);
    let mut iniciar = std::pin::pin!(iniciar);
    let mut pela_pessoa = false;
    let r = tokio::select! {
        r = &mut iniciar => r,
        _ = esperar_parar(&mut cmd) => {
            pela_pessoa = true;
            log::info!("transmissão ({fonte:?}): cancelada antes de entrar no ar");
            let _ = cancelar.send(true);
            match tokio::time::timeout(Duration::from_secs(5), &mut iniciar).await {
                Ok(r) => r,
                Err(_) => Err("o cancelamento demorou mais de 5 s".into()),
            }
        }
    };
    match r {
        Ok(mut t) => {
            if !pela_pessoa {
                let motivo = t.rodar(&mut cmd, &enviar).await;
                log::info!("transmissão ({fonte:?}): terminou ({motivo})");
            }
            t.encerrar(&propria, fonte).await;
        }
        Err(e) if pela_pessoa => log::info!("transmissão ({fonte:?}): cancelada ({e})"),
        Err(e) => {
            log::warn!("transmissão ({fonte:?}): não começou: {e}");
            enviar(EventoTransmissao::Erro(e));
        }
    }
    propria.fechar(fonte);
    log::info!("transmissão ({fonte:?}): encerrada");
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

/// Termina quando a pessoa cancela.
async fn cancelado(mut rx: tokio::sync::watch::Receiver<bool>) {
    if rx.wait_for(|c| *c).await.is_err() {
        // Quem cancela sumiu: nunca vai cancelar.
        std::future::pending::<()>().await;
    }
}

/// O que pedir ao portal de tela: monitor ou janela, cursor no quadro e **sem guardar
/// a escolha**. Com um restore token (`PersistMode` 2), o portal do KDE/GNOME libera a
/// mesma tela de novo sem mostrar a janela de escolha, e a pessoa não tem como escolher
/// outra coisa ao clicar em "Compartilhar" (o Discord pergunta toda vez). O token "tela"
/// que a versão 0.2.0 guardava é apagado: ele dá acesso à tela sem perguntar.
fn opcoes_tela() -> bifrost_capture::OpcoesTela {
    bifrost_capture::apagar_token("tela");
    bifrost_capture::OpcoesTela {
        nome_token: None,
        ..Default::default()
    }
}

async fn subir_pipeline(
    cfg: ConfigPipeline,
) -> Result<(Pipeline, flume::Receiver<bifrost_media::QuadroCodificado>), String> {
    tokio::task::spawn_blocking(move || Pipeline::iniciar(cfg))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| match e {
            // A fonte (tela, câmera, som) falhou: o texto já diz qual e por quê.
            bifrost_media::Erro::Captura(t) => t,
            e => format!("Não deu para codificar: {e}"),
        })
}

/// O ramo do tile próprio passa pela GPU com este codificador (ver `ramo_local` na
/// pipeline)?
fn ramo_na_gpu(c: Option<bifrost_media::Codificador>) -> bool {
    use bifrost_media::Codificador as C;
    matches!(c, Some(C::VaH264 | C::VaH264Lp | C::VaapiH264))
}

/// Espera o primeiro quadro codificado (até 3 s). `Some(erro)` se a pipeline falhou antes.
async fn primeiro_quadro_ou_erro(p: &Pipeline) -> Option<String> {
    let fim = tokio::time::Instant::now() + Duration::from_secs(3);
    while tokio::time::Instant::now() < fim {
        if let Some(e) = p.erro() {
            return Some(e);
        }
        if p.estatisticas.quadros_video.load(Ordering::Relaxed) > 0 {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    p.erro()
}

/// Cópia da fonte de vídeo, para montar a pipeline de novo (o fd do PipeWire é duplicado).
fn copiar_video(v: &FonteVideo) -> Option<FonteVideo> {
    Some(match v {
        FonteVideo::Teste {
            largura,
            altura,
            fps,
            padrao,
        } => FonteVideo::Teste {
            largura: *largura,
            altura: *altura,
            fps: *fps,
            padrao: padrao.clone(),
        },
        FonteVideo::PipeWire { fd, no } => FonteVideo::PipeWire {
            fd: fd.try_clone().ok()?,
            no: *no,
        },
        FonteVideo::V4l2 { dispositivo } => FonteVideo::V4l2 {
            dispositivo: dispositivo.clone(),
        },
    })
}

/// Cópia da fonte de som (os blocos vêm de um canal que aceita mais de um leitor).
fn copiar_audio(a: &Option<FonteAudio>) -> Option<FonteAudio> {
    match a {
        Some(FonteAudio::Blocos(rx)) => Some(FonteAudio::Blocos(rx.clone())),
        Some(FonteAudio::Teste { frequencia }) => Some(FonteAudio::Teste {
            frequencia: *frequencia,
        }),
        None => None,
    }
}

/// O erro do portal de tela em palavras para a pessoa.
fn explicar_portal_tela(e: bifrost_capture::Erro) -> String {
    use bifrost_capture::Erro as E;
    match e {
        E::Cancelado => "Você cancelou a escolha da tela.".into(),
        E::SemResposta("escolher a tela") => {
            "Ninguém escolheu a tela a tempo; a janela de escolha foi fechada. Tente de novo."
                .into()
        }
        E::SemResposta(passo) => format!(
            "O portal de tela do sistema não respondeu ({passo}). Confira se o \
             xdg-desktop-portal (e o xdg-desktop-portal-kde ou o do seu ambiente) está \
             rodando e tente de novo."
        ),
        outro => format!("O portal de tela falhou: {outro}"),
    }
}

/// O erro da câmera em palavras para a pessoa.
fn explicar_camera(e: bifrost_capture::Erro) -> String {
    use bifrost_capture::Erro as E;
    match e {
        E::SemCamera => "Nenhuma câmera encontrada.".into(),
        E::Cancelado => "A câmera não foi liberada. Libere o acesso à câmera nas \
                         configurações de privacidade do sistema e tente de novo."
            .into(),
        E::SemResposta(passo) => {
            format!("O sistema não respondeu ao abrir a câmera ({passo}).")
        }
        outro => format!("Não deu para abrir a câmera: {outro}"),
    }
}

const TEXTO_ESCOLHER_TELA: &str = "Escolha a tela na janela do sistema…";
const TEXTO_JANELA_DEMORANDO: &str = "A janela de escolha não apareceu? Procure por ela na barra de tarefas: ela pode ter aberto atrás desta.";
const TEXTO_CAMERA: &str = "Abrindo a câmera…";
/// Largura do quadro do tile próprio (sai do ramo local da pipeline, sem codificar).
/// Tela fica grande no palco principal (1280 px = 720p nítido); câmera fica na tira (640 px).
const LARGURA_PROPRIA_TELA: u32 = 1280;
const LARGURA_PROPRIA_CAMERA: u32 = 640;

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

/// A câmera aberta: o vídeo para a pipeline e a sessão (mantém o acesso).
struct CameraAberta {
    video: FonteVideo,
    sessao: Option<bifrost_capture::SessaoCamera>,
}

async fn abrir_camera(
    cancelar: tokio::sync::watch::Receiver<bool>,
) -> Result<CameraAberta, String> {
    let r = tokio::select! {
        r = bifrost_capture::pedir_camera() => r,
        _ = cancelado(cancelar) => return Err("cancelado".into()),
    };
    match r {
        Ok(s) => {
            let (f, nome) = s.cameras.first().ok_or("Nenhuma câmera encontrada.")?;
            log::info!(
                "câmera: usando \"{nome}\" (nó {}, {:?}; {} câmera(s))",
                f.no,
                s.origem,
                s.cameras.len()
            );
            let fd = f.duplicar_fd().map_err(|e| e.to_string())?;
            Ok(CameraAberta {
                video: FonteVideo::PipeWire { fd, no: f.no },
                sessao: Some(s),
            })
        }
        // Sem nó de câmera no PipeWire (ex.: sem o monitor V4L2 do WirePlumber): o
        // dispositivo V4L2 direto. Não é contornar uma recusa: recusa é `Cancelado`.
        Err(bifrost_capture::Erro::SemCamera) => {
            let Some(dev) = bifrost_capture::cameras_v4l2().into_iter().next() else {
                log::info!("câmera: nenhuma no PipeWire nem em /dev/video*");
                return Err(explicar_camera(bifrost_capture::Erro::SemCamera));
            };
            log::info!(
                "câmera: nenhuma no PipeWire; usando V4L2 \"{}\" ({})",
                dev.nome,
                dev.caminho.display()
            );
            Ok(CameraAberta {
                video: FonteVideo::V4l2 {
                    dispositivo: dev.caminho.display().to_string(),
                },
                sessao: None,
            })
        }
        Err(e) => Err(explicar_camera(e)),
    }
}

async fn iniciar_transmissao(
    p: &PedidoTransmissao,
    d: &Destino,
    convite: String,
    tx: &flume::Sender<Evento>,
    enviar: &impl Fn(EventoTransmissao),
    cancelar: tokio::sync::watch::Receiver<bool>,
    propria: &Arc<Propria>,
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
        match p.fonte {
            Fonte::Tela => {
                enviar(EventoTransmissao::Escolhendo(TEXTO_ESCOLHER_TELA));
                let tx_passo = tx.clone();
                let s = bifrost_capture::pedir_tela_com(
                    opcoes_tela(),
                    bifrost_capture::Prazos::default(),
                    cancelado(cancelar),
                    move |passo| {
                        if passo == bifrost_capture::Passo::Demorando {
                            let _ = tx_passo.send(Evento::Transmissao(
                                Fonte::Tela,
                                EventoTransmissao::Escolhendo(TEXTO_JANELA_DEMORANDO),
                            ));
                        }
                    },
                )
                .await
                .map_err(explicar_portal_tela)?;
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
                enviar(EventoTransmissao::Escolhendo(TEXTO_CAMERA));
                let c = abrir_camera(cancelar).await?;
                resolucao = None;
                sessao_camera = c.sessao;
                c.video
            }
        }
    };
    log::info!("transmissão: imagem pronta; abrindo o som");
    enviar(EventoTransmissao::Iniciando);

    // 2. o som (só na tela; a câmera vai sem som do sistema para não duplicar áudio
    // quando tela e câmera estiverem no ar ao mesmo tempo)
    let mut captura = None;
    let camera = p.fonte == Fonte::Camera;
    let (audio, som) = if camera {
        (None, "Sem som (câmera)".to_string())
    } else if teste {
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
            Ok(Err(e)) => {
                log::warn!("transmissão: sem som: {e}");
                (None, format!("Sem som: {e}"))
            }
            Err(e) => {
                log::warn!("transmissão: sem som: {e}");
                (None, format!("Sem som: {e}"))
            }
        }
    };

    // 3. codificação
    let (fps, kbps, bwe) = if camera {
        // câmera leve: não disputa GPU nem banda com a transmissão de tela
        (30, 3000, true)
    } else {
        match (p.qualidade, p.conteudo) {
            (Qualidade::Fixa { fps, kbps }, _) => (fps, kbps, false),
            (Qualidade::Automatica, Conteudo::Jogo) => (60, 8000, true),
            // texto e código: menos quadros, cada um bem nítido
            (Qualidade::Automatica, Conteudo::Texto) => (30, 8000, true),
        }
    };
    // O tile próprio: um ramo da pipeline, não uma captura a mais.
    let (painel, ligado) = propria.abrir(p.fonte);
    let fazer_local = |painel: Arc<Painel>, ligado: Arc<AtomicBool>| RamoLocal {
        largura: if camera {
            LARGURA_PROPRIA_CAMERA
        } else {
            LARGURA_PROPRIA_TELA
        },
        // a câmera mexe sempre; a tela, na maior parte do tempo, quase nada
        fps: if camera { 30 } else { 20 },
        ligado,
        entregar: Arc::new(move |q| {
            painel.publicar(QuadroTela {
                largura: q.largura,
                altura: q.altura,
                rgba: q.rgba.into(),
            })
        }),
    };
    let eh_pipewire = matches!(video, FonteVideo::PipeWire { .. });
    let reserva_dmabuf = if eh_pipewire {
        copiar_video(&video).map(|v| (v, copiar_audio(&audio)))
    } else {
        None
    };
    let reserva = copiar_video(&video).map(|v| (v, copiar_audio(&audio)));
    let codificador_pedido = teste.then_some(bifrost_media::Codificador::X264);
    let cfg = ConfigPipeline {
        video: Some(video),
        audio,
        codificador: codificador_pedido,
        bitrate_kbps: kbps,
        fps_max: fps,
        local: Some(fazer_local(painel.clone(), ligado.clone())),
        ..Default::default()
    };
    log::info!("transmissão: subindo a codificação ({fps} fps, {kbps} kbit/s)");
    let (mut pipeline, mut quadros) = match subir_pipeline(cfg).await {
        Ok(ok) => ok,
        Err(e) if eh_pipewire => {
            // Reserva se a negociação DMA-BUF falhar no driver/compositor: tenta de novo
            // em memória comum (`dmabuf: false`) com o mesmo fd do portal.
            if let Some((v, a)) = reserva_dmabuf {
                log::warn!("transmissão: falhou com PipeWire ({e}); tentando em memória comum");
                subir_pipeline(ConfigPipeline {
                    video: Some(v),
                    audio: a,
                    codificador: codificador_pedido,
                    bitrate_kbps: kbps,
                    fps_max: fps,
                    dmabuf: false,
                    local: Some(fazer_local(painel, ligado)),
                    ..Default::default()
                })
                .await?
            } else {
                return Err(e);
            }
        }
        Err(e) => return Err(e),
    };
    // Na memória VA o ramo do tile reduz na GPU (vapostproc); isso não dá para testar
    // aqui sem a placa. Se a negociação falhar, a transmissão não pode cair por causa do
    // tile: sobe de novo sem ele.
    if ramo_na_gpu(pipeline.codificador()) {
        if let Some(e) = primeiro_quadro_ou_erro(&pipeline).await {
            log::warn!("transmissão: falhou com o tile próprio na GPU ({e}); subindo sem o tile");
            propria.fechar(p.fonte);
            let velha = pipeline;
            let _ = tokio::task::spawn_blocking(move || drop(velha)).await;
            let (v, a) = reserva.ok_or("Não deu para codificar e não há como tentar de novo.")?;
            (pipeline, quadros) = subir_pipeline(ConfigPipeline {
                video: Some(v),
                audio: a,
                codificador: codificador_pedido,
                bitrate_kbps: kbps,
                fps_max: fps,
                ..Default::default()
            })
            .await?;
        }
    }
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
                camera,
            },
            reconectar: true,
            usar_stun_do_servidor: true,
        },
        transmissor.clone(),
    );
    log::info!("transmissão: no ar ({codificador}, som: {som})");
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
    /// Fica no ar até parar; devolve o motivo (para o log).
    async fn rodar(
        &mut self,
        cmd: &mut mpsc::UnboundedReceiver<CmdTx>,
        enviar: &impl Fn(EventoTransmissao),
    ) -> String {
        let Some(emissor) = &self.emissor else {
            return "sem emissor".into();
        };
        let eventos = emissor.eventos();
        let mut tique = tokio::time::interval(Duration::from_secs(1));
        let mut bytes_antes = 0u64;
        let mut repasse = false;
        let mut problema: Option<String> = None;
        let mut quem: Vec<PeerId> = Vec::new();
        loop {
            tokio::select! {
                e = eventos.recv_async() => {
                    let Ok(e) = e else { return "o emissor fechou o canal de eventos".into() };
                    match e {
                        EventoEmissor::NaSala { voce, .. } => {
                            problema = None;
                            enviar(EventoTransmissao::MeuEmissor(voce));
                        }
                        EventoEmissor::Recusado { motivo } => {
                            enviar(EventoTransmissao::Erro(format!("O servidor recusou a transmissão: {motivo}")));
                            return format!("o servidor recusou: {motivo}");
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
                        EventoEmissor::Encerrado => return "o emissor encerrou".into(),
                        _ => {}
                    }
                }
                _ = tique.tick() => {
                    let (Some(pipeline), Some(transmissor)) = (&self.pipeline, &self.transmissor) else {
                        return "sem pipeline".into();
                    };
                    let agora = pipeline.estatisticas.bytes_video.load(Ordering::Relaxed);
                    let kbps = (agora.saturating_sub(bytes_antes) * 8 / 1000) as u32;
                    bytes_antes = agora;
                    let assistindo = transmissor.espectadores();
                    if let Some(e) = pipeline.erro() {
                        // O texto diz de onde veio (a captura ou o codificador).
                        enviar(EventoTransmissao::Erro(format!("A transmissão parou. {e}")));
                        return format!("a pipeline parou: {e}");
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
                    None => return "o motor saiu".into(),
                    Some(CmdTx::Parar) => return "a pessoa parou".into(),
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

    async fn encerrar(&mut self, propria: &Propria, fonte: Fonte) {
        if let Some(e) = self.emissor.take() {
            e.sair().await;
        }
        self.parar_teste.store(true, Ordering::Relaxed);
        propria.fechar(fonte);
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

#[cfg(test)]
mod testes {
    use super::*;

    /// O caso do relato: a transmissão de câmera acabou (a tarefa terminou e mandou
    /// "Parou"), nenhum evento da sala veio depois, e a pessoa clicou em "Compartilhar".
    /// O pedido tem que começar, e não ser ignorado.
    #[tokio::test]
    async fn pedido_depois_de_uma_transmissao_que_acabou_comeca() {
        let mut vaga: Vaga<&str, ()> = Vaga::nova();
        let (c, _rx) = mpsc::unbounded_channel();
        vaga.ligar(c, tokio::spawn(async {}));
        // espera a tarefa acabar sem passar pelo laço
        while !vaga.atual.as_ref().unwrap().1.is_finished() {
            tokio::task::yield_now().await;
        }
        assert!(
            !vaga.enviar(()),
            "não há transmissão viva para receber comandos"
        );
        assert_eq!(vaga.pedir("tela"), Some("tela"));
        assert!(!vaga.ocupada());
    }

    #[tokio::test]
    async fn pedido_durante_o_encerramento_espera_e_comeca_depois() {
        let mut vaga: Vaga<&str, ()> = Vaga::nova();
        let (c, _rx) = mpsc::unbounded_channel();
        let (fim_tx, fim_rx) = tokio::sync::oneshot::channel::<()>();
        vaga.ligar(
            c,
            tokio::spawn(async move {
                let _ = fim_rx.await;
            }),
        );
        assert_eq!(vaga.pedir("camera"), None);
        assert!(vaga.ocupada());
        // `terminou` pode ser cancelada (o select! do laço faz isso o tempo todo)
        assert!(
            tokio::time::timeout(Duration::from_millis(20), vaga.terminou())
                .await
                .is_err()
        );
        assert!(vaga.ocupada());
        fim_tx.send(()).unwrap();
        let p = tokio::time::timeout(Duration::from_secs(2), vaga.terminou())
            .await
            .expect("terminou não voltou");
        assert_eq!(p, Some("camera"));
        assert!(!vaga.ocupada());
    }

    #[tokio::test]
    async fn cancelar_o_pedido_que_esperava() {
        let mut vaga: Vaga<&str, ()> = Vaga::nova();
        let (c, _rx) = mpsc::unbounded_channel();
        vaga.ligar(c, tokio::spawn(std::future::pending::<()>()));
        assert_eq!(vaga.pedir("tela"), None);
        assert!(vaga.cancelar_pendente());
        assert!(!vaga.cancelar_pendente());
        assert!(vaga.enviar(()));
        vaga.atual.take().unwrap().1.abort();
    }

    #[tokio::test]
    async fn cancelado_so_termina_quando_cancelam() {
        let (tx, rx) = tokio::sync::watch::channel(false);
        let mut f = std::pin::pin!(cancelado(rx));
        assert!(
            tokio::time::timeout(Duration::from_millis(20), &mut f)
                .await
                .is_err()
        );
        tx.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(1), &mut f)
            .await
            .expect("não terminou depois de cancelar");
        // Sem quem cancele, nunca termina (não pode virar um "cancelado" falso).
        let (tx, rx) = tokio::sync::watch::channel(false);
        drop(tx);
        assert!(
            tokio::time::timeout(Duration::from_millis(20), cancelado(rx))
                .await
                .is_err()
        );
    }

    #[test]
    fn mensagens_do_portal() {
        use bifrost_capture::Erro as E;
        assert!(explicar_portal_tela(E::Cancelado).contains("cancelou"));
        assert!(explicar_portal_tela(E::SemResposta("escolher a tela")).contains("a tempo"));
        assert!(explicar_portal_tela(E::SemResposta("criar a sessão")).contains("não respondeu"));
        assert!(explicar_camera(E::Cancelado).contains("não foi liberada"));
        assert_eq!(explicar_camera(E::SemCamera), "Nenhuma câmera encontrada.");
    }

    /// De ponta a ponta com um bifrost-server de verdade (`bifrost-server --dev`) e a fonte
    /// de teste: compartilhar, parar, esperar (sem nenhum evento da sala) e compartilhar
    /// de novo. Com o laço antigo a segunda vez ficava em "Abrindo…" para sempre.
    /// Roda só com `BIFROST_SERVIDOR_TESTE=http://127.0.0.1:PORTA`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn compartilhar_de_novo_depois_de_parar() {
        let Ok(servidor) = std::env::var("BIFROST_SERVIDOR_TESTE") else {
            eprintln!("sem BIFROST_SERVIDOR_TESTE; pulando");
            return;
        };
        let _ = env_logger::builder().is_test(true).try_init();
        std::env::set_var("BIFROST_FONTE_TESTE", "1");
        let sala = criar_sala(servidor.clone(), Vec::new()).await.unwrap();
        let d = Destino {
            servidor,
            cabecalhos: Vec::new(),
            sala: sala.sala,
            convite_espectador: sala.convite_espectador,
            convite_emissor: Some(sala.convite_emissor),
            nome: "teste".into(),
        };
        let (motor, ev) = super::super::Motor::iniciar(d);
        let esperar = |o_que: &'static str, f: fn(&Evento) -> bool| {
            let ev = ev.clone();
            async move {
                let fim = tokio::time::Instant::now() + Duration::from_secs(20);
                loop {
                    let e = tokio::time::timeout_at(fim, ev.recv_async())
                        .await
                        .unwrap_or_else(|_| panic!("sem {o_que} em 20 s"))
                        .unwrap();
                    if f(&e) {
                        return;
                    }
                }
            }
        };
        esperar("NaSala", |e| matches!(e, Evento::NaSala { .. })).await;
        for _vez in 1..=3 {
            motor.enviar(Comando::Transmitir(PedidoTransmissao {
                fonte: Fonte::Tela,
                conteudo: Conteudo::Jogo,
                qualidade: Qualidade::Fixa {
                    fps: 30,
                    kbps: 1000,
                },
                programas: Vec::new(),
                silenciado: false,
            }));
            esperar("NoAr", |e| {
                matches!(
                    e,
                    Evento::Transmissao(Fonte::Tela, EventoTransmissao::NoAr { .. })
                )
            })
            .await;
            // O tile "Sua tela": desligado por padrão; ligado, recebe quadros do ramo
            // local da pipeline (sem rede).
            assert!(motor.transmitindo(Fonte::Tela));
            assert!(!motor.transmitindo(Fonte::Camera));
            if _vez == 1 {
                assert!(
                    motor.vista_propria(Fonte::Tela).is_none(),
                    "a tela começa escondida"
                );
                motor.mostrar_propria(Fonte::Tela, true);
            } else {
                assert!(
                    motor.vista_propria(Fonte::Tela).is_some(),
                    "a escolha vale para a próxima"
                );
            }
            let v = motor.vista_propria(Fonte::Tela).expect("ligada");
            assert!(!v.camera);
            let fim = tokio::time::Instant::now() + Duration::from_secs(5);
            while v.painel.geracao() < 5 {
                assert!(
                    tokio::time::Instant::now() < fim,
                    "o tile próprio não recebeu quadros"
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            motor.enviar(Comando::PararTransmissao(Fonte::Tela));
            esperar("Parou", |e| {
                matches!(
                    e,
                    Evento::Transmissao(Fonte::Tela, EventoTransmissao::Parou)
                )
            })
            .await;
            assert!(
                motor.vista_propria(Fonte::Tela).is_none(),
                "o tile some quando a transmissão para"
            );
            // Nada acontece na sala por um tempo (como no PC do dono).
            tokio::time::sleep(Duration::from_secs(2)).await;
            while ev.try_recv().is_ok() {}
        }
        // Parar com nada rodando responde "Parou" (a interface não fica em "Parando…").
        motor.enviar(Comando::PararTransmissao(Fonte::Tela));
        esperar("Parou sem transmissão", |e| {
            matches!(
                e,
                Evento::Transmissao(Fonte::Tela, EventoTransmissao::Parou)
            )
        })
        .await;
        drop(motor);
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}
