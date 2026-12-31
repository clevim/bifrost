//! Áudio no Windows, em cima do WASAPI do `bifrost-win`.
//!
//! O Windows (10 2004+) grava a árvore de um processo por vez, então há uma gravação por
//! programa escolhido e a soma é feita aqui ([`crate::mistura`]). Uma thread procura
//! programas novos a cada 2 s; outra soma e entrega os blocos.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use bifrost_win::{CapturaAudio as Gravacao, ModoAudio, Recebido};

use crate::mistura::{arvores, Mistura};
use crate::{deve_capturar, BlocoAudio, Erro, Faixa, Programa, Selecao};

/// De quanto em quanto tempo procurar programas que começaram ou pararam de tocar.
const VARREDURA: Duration = Duration::from_secs(2);

pub enum Modo {
    Programas(Selecao),
    /// O nome da entrada é ignorado: só a entrada padrão do Windows.
    Microfone(Option<String>),
}

/// Uma gravação e a posição dela na mistura.
type Fonte = (Gravacao, Option<u64>);

#[derive(Default)]
struct Estado {
    parar: AtomicBool,
    selecao: Mutex<Selecao>,
    fontes: Mutex<HashMap<u32, Fonte>>,
}

impl Estado {
    fn fontes(&self) -> MutexGuard<'_, HashMap<u32, Fonte>> {
        self.fontes.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Soltar para tudo.
pub struct Controle {
    estado: Arc<Estado>,
    threads: Vec<JoinHandle<()>>,
}

impl Controle {
    pub fn mudar_selecao(&self, selecao: Selecao) {
        *self
            .estado
            .selecao
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = selecao;
        self.acordar();
    }

    fn acordar(&self) {
        for t in &self.threads {
            t.thread().unpark();
        }
    }
}

impl Drop for Controle {
    fn drop(&mut self) {
        self.estado.parar.store(true, Ordering::Relaxed);
        self.acordar();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

fn erro(e: impl std::fmt::Display) -> Erro {
    Erro::Windows(e.to_string())
}

pub fn iniciar(modo: Modo, tx: flume::Sender<BlocoAudio>) -> Result<Controle, Erro> {
    let estado = Arc::new(Estado::default());
    let mut c = Controle {
        estado: estado.clone(),
        threads: Vec::new(),
    };
    let faixa = match modo {
        Modo::Programas(selecao) => {
            *estado.selecao.lock().unwrap_or_else(|e| e.into_inner()) = selecao;
            // Falha já, se o Windows não deixa nem listar.
            listar_programas()?;
            let e = estado.clone();
            c.threads.push(
                std::thread::Builder::new()
                    .name("bifrost-som-varre".into())
                    .spawn(move || varrer(&e))
                    .map_err(erro)?,
            );
            Faixa::Sistema
        }
        Modo::Microfone(nome) => {
            if let Some(n) = nome {
                log::warn!("microfone: \"{n}\" ignorado; usando a entrada padrão do Windows");
            }
            let g = Gravacao::iniciar(ModoAudio::Microfone).map_err(erro)?;
            estado.fontes().insert(0, (g, None));
            Faixa::Microfone
        }
    };
    c.threads.push(
        std::thread::Builder::new()
            .name("bifrost-som-soma".into())
            .spawn(move || somar(&estado, faixa, &tx))
            .map_err(erro)?,
    );
    Ok(c)
}

/// Mantém uma gravação por árvore de processos escolhida.
fn varrer(estado: &Estado) {
    // Avisa uma vez só por processo que não deixa gravar.
    let mut falharam = HashSet::new();
    while !estado.parar.load(Ordering::Relaxed) {
        match listar_programas() {
            Ok(programas) => {
                let selecao = estado
                    .selecao
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                acertar(estado, &programas, &selecao, &mut falharam);
            }
            Err(e) => log::warn!("áudio: não listou os programas: {e}"),
        }
        std::thread::park_timeout(VARREDURA);
    }
}

fn acertar(
    estado: &Estado,
    programas: &[Programa],
    selecao: &Selecao,
    falharam: &mut HashSet<u32>,
) {
    let meu = std::process::id();
    let (dentro, fora): (Vec<_>, Vec<_>) = programas
        .iter()
        .partition(|p| deve_capturar(selecao, p, meu));
    let pids = |v: Vec<&Programa>| v.iter().filter_map(|p| p.pid).collect::<Vec<_>>();
    let mut proibidos = pids(fora);
    proibidos.push(meu);
    let querem = arvores(&bifrost_win::listar_processos(), &pids(dentro), &proibidos);

    // As que saem são soltas fora da trava: parar espera a thread do WASAPI.
    let saem: Vec<Fonte> = {
        let mut f = estado.fontes();
        let velhas: Vec<u32> = f.keys().filter(|k| !querem.contains(k)).copied().collect();
        velhas.iter().filter_map(|k| f.remove(k)).collect()
    };
    drop(saem);
    for pid in querem {
        if estado.parar.load(Ordering::Relaxed) {
            return;
        }
        if estado.fontes().contains_key(&pid) {
            continue;
        }
        let nome = bifrost_win::nome_do_processo(pid).unwrap_or_default();
        match Gravacao::iniciar(ModoAudio::ApenasProcesso { pid }) {
            Ok(g) => {
                log::info!("áudio: gravando {nome} ({pid})");
                falharam.remove(&pid);
                estado.fontes().insert(pid, (g, None));
            }
            Err(e) => {
                if falharam.insert(pid) {
                    log::warn!("áudio: não deu para gravar {nome} ({pid}): {e}");
                }
            }
        }
    }
}

fn somar(estado: &Estado, faixa: Faixa, tx: &flume::Sender<BlocoAudio>) {
    let mut mistura = Mistura::nova(faixa, bifrost_win::agora_ns());
    while !estado.parar.load(Ordering::Relaxed) {
        for (gravacao, posicao) in estado.fontes().values_mut() {
            while let Recebido::Item(b) = gravacao.proximo_bloco(Duration::ZERO) {
                mistura.somar(posicao, b.ts_ns(), &b.amostras);
            }
        }
        while let Some(b) = mistura.tirar(bifrost_win::agora_ns()) {
            // Fila cheia: ninguém está lendo; perde o bloco em vez de atrasar.
            if let Err(flume::TrySendError::Disconnected(_)) = tx.try_send(b) {
                return;
            }
        }
        std::thread::park_timeout(Duration::from_millis(5));
    }
}

pub fn listar_programas() -> Result<Vec<Programa>, Erro> {
    Ok(bifrost_win::listar_programas_com_audio()
        .map_err(erro)?
        .into_iter()
        .map(|p| Programa {
            id_no: p.pid,
            nome: p.nome.trim_end_matches(".exe").to_string(),
            pid: Some(p.pid),
            icone: None,
            nome_no: p.nome.clone(),
            binario: Some(p.nome),
            // "@%SystemRoot%\…" é referência a um recurso, não um título.
            midia: Some(p.titulo_sessao).filter(|t| !t.is_empty() && !t.starts_with('@')),
        })
        .collect())
}
