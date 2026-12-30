//! O grafo do PipeWire visto pelo `pw-dump`, e a escolha dos links.
//!
//! `pw-dump` (vem em todo PipeWire) imprime o grafo como JSON: um array de objetos
//! (`{"id", "type", "info": {"props": {...}}}`). Com `-m` ele continua rodando e, a cada
//! mudança, imprime **outro** array só com o que mudou: objetos novos ou alterados
//! aparecem inteiros (o `info` é acumulado), e objetos removidos aparecem como
//! `{"id": N, "info": null}` (ou `{"id": N, "props": null}` para objetos sem `info`,
//! como os de metadata). A saída é então uma sequência de arrays JSON, um atrás do outro.
//!
//! Os valores das propriedades vêm como texto, número ou booleano conforme a cara do
//! valor (`"node.id": 45`, `"port.monitor": true`); tudo é lido como texto.
//!
//! Aqui só se lê e decide: quem cria e apaga os links é `linux.rs`.

use std::collections::{BTreeSet, HashMap};
use std::io::Read;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use crate::{deve_capturar, Programa, Selecao};

const TIPO_NO: &str = "PipeWire:Interface:Node";
const TIPO_PORTA: &str = "PipeWire:Interface:Port";
const TIPO_LINK: &str = "PipeWire:Interface:Link";
const TIPO_CLIENTE: &str = "PipeWire:Interface:Client";

/// Classe dos nós de programas tocando som.
const CLASSE_PROGRAMA: &str = "Stream/Output/Audio";

/// Um nó, com o que interessa das propriedades.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct No {
    pub nome_no: String,
    /// `application.process.id` do próprio nó (os streams do pipewire-pulse trazem).
    pub pid: Option<u32>,
    /// `client.id`: de quem é o nó. Streams nativos (`pw_stream`, GStreamer) não trazem o
    /// pid no nó, só no cliente.
    pub cliente: Option<u32>,
    /// `Some` quando é um programa tocando som (`Stream/Output/Audio`).
    pub programa: Option<Programa>,
}

/// Uma porta de áudio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Porta {
    pub no: u32,
    pub saida: bool,
    /// `audio.channel` (FL, FR, MONO...).
    pub canal: String,
    /// Porta de monitor de um sink (nunca ligamos dela).
    pub monitor: bool,
}

/// Um link entre duas portas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Link {
    pub porta_saida: u32,
    pub porta_entrada: u32,
    pub no_entrada: u32,
}

/// O que fazer para o grafo bater com a seleção.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Plano {
    /// Links a criar: (porta de saída do programa, nossa porta de entrada).
    pub criar: Vec<(u32, u32)>,
    /// Ids dos links que chegam no nosso nó e não deviam existir.
    pub apagar: Vec<u32>,
}

/// O grafo conhecido até agora.
#[derive(Debug, Default)]
pub(crate) struct Grafo {
    pub nos: HashMap<u32, No>,
    pub portas: HashMap<u32, Porta>,
    pub links: HashMap<u32, Link>,
    /// Cliente -> pid (`application.process.id`, ou `pipewire.sec.pid` se faltar).
    pub clientes: HashMap<u32, u32>,
    /// Cliente -> `application.process.binary` (streams nativos só trazem no cliente).
    pub binarios: HashMap<u32, String>,
}

/// Valor de propriedade como texto (o `pw-dump` escreve números e booleanos sem aspas).
fn texto(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Valor como `u32` (número ou texto com número).
fn numero(v: &Value) -> Option<u32> {
    match v {
        Value::Number(n) => n.as_u64().and_then(|x| u32::try_from(x).ok()),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn prop(p: &Map<String, Value>, chave: &str) -> Option<String> {
    p.get(chave).and_then(texto)
}

fn prop_num(p: &Map<String, Value>, chave: &str) -> Option<u32> {
    p.get(chave).and_then(numero)
}

fn prop_verdade(p: &Map<String, Value>, chave: &str) -> bool {
    match p.get(chave) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s == "true" || s == "1",
        Some(Value::Number(n)) => n.as_u64() == Some(1),
        _ => false,
    }
}

/// Programa a partir das propriedades de um nó (mesmas regras do backend nativo).
fn programa_de(id: u32, p: &Map<String, Value>) -> Option<Programa> {
    if prop(p, "media.class").as_deref() != Some(CLASSE_PROGRAMA) {
        return None;
    }
    let nome_no = prop(p, "node.name").unwrap_or_default();
    Some(Programa {
        id_no: id,
        nome: prop(p, "application.name").unwrap_or_else(|| nome_no.clone()),
        binario: prop(p, "application.process.binary"),
        pid: prop_num(p, "application.process.id"),
        icone: prop(p, "application.icon-name"),
        nome_no,
        midia: prop(p, "media.name"),
    })
}

/// Para quais canais nossos (FL/FR) uma porta de saída vai.
pub(crate) fn destinos(canal: &str) -> &'static [&'static str] {
    match canal {
        "FL" | "SL" | "RL" | "FLC" => &["FL"],
        "FR" | "SR" | "RR" | "FRC" => &["FR"],
        "MONO" | "FC" | "UNK" | "" => &["FL", "FR"],
        _ => &[],
    }
}

impl Grafo {
    /// Aplica um array do `pw-dump` (o despejo inicial ou uma atualização do `-m`).
    pub fn aplicar(&mut self, lote: &[Value]) {
        for obj in lote {
            self.aplicar_objeto(obj);
        }
    }

    fn remover(&mut self, id: u32) {
        self.nos.remove(&id);
        self.portas.remove(&id);
        self.links.remove(&id);
        self.clientes.remove(&id);
        self.binarios.remove(&id);
    }

    /// Pid de quem é dono do nó: o do próprio nó ou, se faltar, o do cliente.
    pub fn pid_do_no(&self, n: &No) -> Option<u32> {
        n.pid
            .or_else(|| n.cliente.and_then(|c| self.clientes.get(&c).copied()))
    }

    /// O binário do programa do nó: o do nó ou, se ele não traz, o do cliente.
    fn binario_do_no<'a>(&'a self, n: &'a No) -> Option<&'a str> {
        n.programa
            .as_ref()
            .and_then(|p| p.binario.as_deref())
            .or_else(|| {
                n.cliente
                    .and_then(|c| self.binarios.get(&c).map(String::as_str))
            })
    }

    /// O programa do nó, com o pid resolvido pelo cliente quando o nó não traz.
    fn programa_do_no(&self, n: &No) -> Option<Programa> {
        let mut p = n.programa.clone()?;
        p.pid = self.pid_do_no(n);
        Some(p)
    }

    fn aplicar_objeto(&mut self, obj: &Value) {
        let Some(id) = obj.get("id").and_then(numero) else {
            return;
        };
        let info = obj.get("info");
        let removido = match info {
            Some(Value::Null) => true,
            None => matches!(obj.get("props"), Some(Value::Null)),
            Some(_) => false,
        };
        if removido {
            self.remover(id);
            return;
        }
        let Some(info) = info else { return };
        let vazio = Map::new();
        let props = info
            .get("props")
            .and_then(Value::as_object)
            .unwrap_or(&vazio);
        match obj.get("type").and_then(Value::as_str) {
            Some(TIPO_NO) => {
                self.nos.insert(
                    id,
                    No {
                        nome_no: prop(props, "node.name").unwrap_or_default(),
                        pid: prop_num(props, "application.process.id"),
                        cliente: prop_num(props, "client.id"),
                        programa: programa_de(id, props),
                    },
                );
            }
            Some(TIPO_PORTA) => {
                let saida = match prop(props, "port.direction").as_deref() {
                    Some("out") => Some(true),
                    Some("in") => Some(false),
                    _ => match info.get("direction").and_then(Value::as_str) {
                        Some("output") => Some(true),
                        Some("input") => Some(false),
                        _ => None,
                    },
                };
                match (prop_num(props, "node.id"), saida) {
                    (Some(no), Some(saida)) => {
                        self.portas.insert(
                            id,
                            Porta {
                                no,
                                saida,
                                canal: prop(props, "audio.channel").unwrap_or_default(),
                                monitor: prop_verdade(props, "port.monitor"),
                            },
                        );
                    }
                    _ => {
                        self.portas.remove(&id);
                    }
                }
            }
            Some(TIPO_CLIENTE) => {
                match prop(props, "application.process.binary") {
                    Some(b) => {
                        self.binarios.insert(id, b);
                    }
                    None => {
                        self.binarios.remove(&id);
                    }
                }
                match prop_num(props, "application.process.id")
                    .or_else(|| prop_num(props, "pipewire.sec.pid"))
                {
                    Some(pid) => {
                        self.clientes.insert(id, pid);
                    }
                    None => {
                        self.clientes.remove(&id);
                    }
                }
            }
            Some(TIPO_LINK) => {
                let campo = |chave_info: &str, chave_prop: &str| {
                    info.get(chave_info)
                        .and_then(numero)
                        .or_else(|| prop_num(props, chave_prop))
                };
                let saida = campo("output-port-id", "link.output.port");
                let entrada = campo("input-port-id", "link.input.port");
                let no_entrada = campo("input-node-id", "link.input.node");
                if let (Some(s), Some(e), Some(n)) = (saida, entrada, no_entrada) {
                    self.links.insert(
                        id,
                        Link {
                            porta_saida: s,
                            porta_entrada: e,
                            no_entrada: n,
                        },
                    );
                }
            }
            _ => {}
        }
    }

    /// Programas com saída de som aberta, em ordem de nome.
    pub fn programas(&self) -> Vec<Programa> {
        let mut v: Vec<Programa> = self
            .nos
            .values()
            .filter_map(|n| self.programa_do_no(n))
            .collect();
        v.sort_by(|a, b| {
            a.nome
                .to_lowercase()
                .cmp(&b.nome.to_lowercase())
                .then(a.id_no.cmp(&b.id_no))
        });
        v
    }

    /// Acha o nosso nó pelo `node.name` (único por captura). Se o nó informa o pid, ele
    /// tem que ser um dos nossos (o nosso processo ou o `pw-cli` que criou o sink).
    pub fn achar_no(&self, nome_no: &str, pids: &[u32]) -> Option<u32> {
        self.nos
            .iter()
            .filter(|(_, n)| {
                n.nome_no == nome_no && self.pid_do_no(n).is_none_or(|p| pids.contains(&p))
            })
            .map(|(id, _)| *id)
            .min()
    }

    /// O nó já tem portas de entrada (não monitor) para todos estes canais.
    pub fn tem_entradas(&self, no: u32, canais: &[&str]) -> bool {
        canais.iter().all(|c| {
            self.portas
                .values()
                .any(|p| p.no == no && !p.saida && !p.monitor && p.canal == *c)
        })
    }

    /// Ids dos links que chegam no nó `no`.
    pub fn links_para(&self, no: u32) -> Vec<u32> {
        let mut v: Vec<u32> = self
            .links
            .iter()
            .filter(|(_, l)| {
                l.no_entrada == no
                    || self
                        .portas
                        .get(&l.porta_entrada)
                        .is_some_and(|p| p.no == no)
            })
            .map(|(id, _)| *id)
            .collect();
        v.sort_unstable();
        v
    }

    /// [`Self::planejar_sem_eco`] sem o binário (os testes do plano).
    #[cfg(test)]
    pub fn planejar(&self, selecao: &Selecao, meu_pid: u32, meu_no: u32) -> Plano {
        self.planejar_sem_eco(selecao, meu_pid, None, meu_no)
    }

    /// Compara o que existe com o que a seleção pede.
    ///
    /// Querido: cada porta de saída (não monitor) de um programa que entra na seleção,
    /// ligada à nossa porta de entrada do mesmo canal (mono vai para as duas). Todo link
    /// que chega no nosso nó e não é querido sai, mesmo que outro (ex.: o gerenciador de
    /// sessão) o tenha criado: assim nada além do escolhido entra na captura.
    ///
    /// No modo "tudo menos" também ficam fora os programas com o mesmo binário que o
    /// nosso (`meu_binario`): outra instância do Bifrost na mesma máquina toca o que
    /// assiste, e capturar isso faria eco entre as duas (A transmite, B toca, A captura B
    /// e transmite de novo...). Escolhido pelo nome (`So`), entra.
    pub fn planejar_sem_eco(
        &self,
        selecao: &Selecao,
        meu_pid: u32,
        meu_binario: Option<&str>,
        meu_no: u32,
    ) -> Plano {
        let outro_eu = |n: &No| {
            matches!(selecao, Selecao::TudoMenos(_))
                && meu_binario.is_some_and(|b| self.binario_do_no(n) == Some(b))
        };
        let minhas: HashMap<&str, u32> = self
            .portas
            .iter()
            .filter(|(_, p)| p.no == meu_no && !p.saida && !p.monitor)
            .map(|(id, p)| (p.canal.as_str(), *id))
            .collect();

        let mut queridos: BTreeSet<(u32, u32)> = BTreeSet::new();
        for (id_porta, porta) in &self.portas {
            if !porta.saida || porta.monitor || porta.no == meu_no {
                continue;
            }
            let Some(no) = self.nos.get(&porta.no) else {
                continue;
            };
            let Some(prog) = self.programa_do_no(no) else {
                continue;
            };
            if !deve_capturar(selecao, &prog, meu_pid) || outro_eu(no) {
                continue;
            }
            for c in destinos(&porta.canal) {
                if let Some(minha) = minhas.get(c) {
                    queridos.insert((*id_porta, *minha));
                }
            }
        }

        let mut plano = Plano::default();
        let mut existentes: BTreeSet<(u32, u32)> = BTreeSet::new();
        for id in self.links_para(meu_no) {
            let l = self.links[&id];
            let par = (l.porta_saida, l.porta_entrada);
            // Fora da seleção, ou repetido (dois links iguais): apaga.
            if !queridos.contains(&par) || !existentes.insert(par) {
                plano.apagar.push(id);
            }
        }
        plano.criar = queridos.difference(&existentes).copied().collect();
        plano
    }
}

/// Lê a saída do `pw-dump` (um ou mais arrays JSON seguidos) e chama `ao_lote` para cada
/// array. Termina quando a saída acaba (processo fechou) ou quando `ao_lote` devolve
/// `false`. Valores que não são array são ignorados.
pub(crate) fn ler_lotes<R: Read>(
    leitor: R,
    mut ao_lote: impl FnMut(Vec<Value>) -> bool,
) -> Result<(), String> {
    let fluxo =
        serde_json::Deserializer::from_reader(std::io::BufReader::new(leitor)).into_iter::<Value>();
    for valor in fluxo {
        match valor.map_err(|e| format!("JSON do pw-dump: {e}"))? {
            Value::Array(lote) => {
                if !ao_lote(lote) {
                    break;
                }
            }
            outro => log::debug!("pw-dump: valor inesperado ignorado: {outro:.60}"),
        }
    }
    Ok(())
}

/// Lê um despejo completo (`pw-dump` sem `-m`) num grafo.
pub(crate) fn grafo_de<R: Read>(leitor: R) -> Result<Grafo, String> {
    let mut g = Grafo::default();
    ler_lotes(leitor, |lote| {
        g.aplicar(&lote);
        true
    })?;
    Ok(g)
}

/// Links pedidos ao `pw-link` que ainda não apareceram no grafo. Evita pedir o mesmo
/// link de novo a cada atualização e desiste depois de algumas tentativas (um link que
/// sempre falha não vira um laço de processos).
#[derive(Debug, Default)]
pub(crate) struct Pedidos {
    /// par -> (quando foi pedido pela última vez, tentativas).
    pendentes: HashMap<(u32, u32), (Instant, u32)>,
}

impl Pedidos {
    /// Quanto esperar o link aparecer antes de tentar de novo.
    pub const ESPERA: Duration = Duration::from_secs(5);
    /// Tentativas por par antes de desistir.
    pub const TENTATIVAS: u32 = 3;

    /// Do plano, o que pode ser pedido agora.
    pub fn filtrar(&self, criar: &[(u32, u32)], agora: Instant) -> Vec<(u32, u32)> {
        criar
            .iter()
            .filter(|par| match self.pendentes.get(par) {
                None => true,
                Some((quando, n)) => {
                    *n < Self::TENTATIVAS && agora.duration_since(*quando) >= Self::ESPERA
                }
            })
            .copied()
            .collect()
    }

    /// Marca que o par foi pedido agora.
    pub fn marcar(&mut self, par: (u32, u32), agora: Instant) {
        let n = self.pendentes.get(&par).map_or(0, |(_, n)| *n);
        self.pendentes.insert(par, (agora, n + 1));
    }

    /// Esquece os pares que já não estão no plano (o link apareceu, ou o programa/porta
    /// sumiu, ou a seleção mudou).
    pub fn manter_so(&mut self, criar: &[(u32, u32)]) {
        self.pendentes.retain(|par, _| criar.contains(par));
    }

    /// Algum pedido ainda pode ser repetido (vale olhar de novo mais tarde).
    pub fn ha_espera(&self) -> bool {
        self.pendentes.values().any(|(_, n)| *n < Self::TENTATIVAS)
    }
}

#[cfg(test)]
mod testes {
    use super::*;
    use crate::Filtro;

    const DUMP: &str = include_str!("../testes/pw-dump.json");
    const MONITOR: &str = include_str!("../testes/pw-dump-monitor.json");
    const MEU_PID: u32 = 4242;
    const MEU_NO: u32 = 100;

    fn grafo() -> Grafo {
        grafo_de(DUMP.as_bytes()).unwrap()
    }

    #[test]
    fn le_nos_portas_e_links() {
        let g = grafo();
        assert_eq!(g.nos.len(), 6);
        assert_eq!(g.portas.len(), 13);
        assert_eq!(g.links.len(), 4);
        let p = &g.portas[&43];
        assert!(p.saida && p.monitor && p.no == 40 && p.canal == "FL");
        let p = &g.portas[&101];
        assert!(!p.saida && !p.monitor && p.no == MEU_NO);
        assert_eq!(
            g.links[&123],
            Link {
                porta_saida: 43,
                porta_entrada: 101,
                no_entrada: MEU_NO
            }
        );
    }

    #[test]
    fn programas_com_numeros_e_textos() {
        let progs = grafo().programas();
        let nomes: Vec<&str> = progs.iter().map(|p| p.nome.as_str()).collect();
        assert_eq!(
            nomes,
            ["bifrost-prova", "Firefox", "mpv", "WEBRTC VoiceEngine"]
        );
        let ff = progs.iter().find(|p| p.nome == "Firefox").unwrap();
        assert_eq!(ff.id_no, 70);
        assert_eq!(ff.pid, Some(2001));
        assert_eq!(ff.binario.as_deref(), Some("firefox"));
        assert_eq!(ff.icone.as_deref(), Some("firefox"));
        assert_eq!(ff.nome_no, "Firefox");
        assert_eq!(
            ff.midia.as_deref(),
            Some("Vídeo do YouTube — \"show\" ao vivo")
        );
        // O sink e o nosso nó de captura não são programas.
        assert!(progs.iter().all(|p| p.id_no != 40 && p.id_no != MEU_NO));
    }

    #[test]
    fn acha_o_proprio_no() {
        let g = grafo();
        assert_eq!(
            g.achar_no("bifrost-captura-programas-4242-0", &[MEU_PID]),
            Some(MEU_NO)
        );
        assert_eq!(
            g.achar_no("bifrost-captura-programas-4242-0", &[7, MEU_PID]),
            Some(MEU_NO)
        );
        // Mesmo nome, pid de outro processo: não é o nosso.
        assert_eq!(g.achar_no("bifrost-captura-programas-4242-0", &[1]), None);
        assert_eq!(g.achar_no("nao-existe", &[MEU_PID]), None);
        // As duas entradas (FL e FR) do nosso nó; o Firefox só tem saídas.
        assert!(g.tem_entradas(MEU_NO, &["FL", "FR"]));
        assert!(!g.tem_entradas(70, &["FL"]));
        assert_eq!(g.links_para(MEU_NO), vec![122, 123]);
    }

    #[test]
    fn plano_tudo_menos_discord_e_menos_a_si_mesmo() {
        let g = grafo();
        let plano = g.planejar(&Selecao::TudoMenos(Filtro::discord()), MEU_PID, MEU_NO);
        // 122 (Firefox FL -> nosso FL) já existe e fica; 123 (monitor do sink) sai.
        assert_eq!(plano.apagar, vec![123]);
        // Firefox FR; mpv mono nas duas; nada do Discord (80) nem do próprio app (110).
        assert_eq!(plano.criar, vec![(72, 102), (91, 101), (91, 102)]);
    }

    #[test]
    fn plano_so_escolhidos_apaga_o_resto() {
        let g = grafo();
        let plano = g.planejar(&Selecao::So(vec![Filtro::nome("discord")]), MEU_PID, MEU_NO);
        assert_eq!(plano.apagar, vec![122, 123]);
        assert_eq!(plano.criar, vec![(81, 101), (82, 102)]);
        // Nem pedindo pelo nome o próprio processo entra.
        let plano = g.planejar(&Selecao::So(vec![Filtro::nome("bifrost")]), MEU_PID, MEU_NO);
        assert!(plano.criar.is_empty());
    }

    #[test]
    fn outra_instancia_do_mesmo_binario_fica_fora_do_tudo_menos() {
        let g = grafo();
        let tudo = g.planejar(&Selecao::default(), MEU_PID, MEU_NO);
        // Como se o Firefox (binário `firefox`) fosse outro Bifrost: sai do "tudo menos".
        let sem = g.planejar_sem_eco(&Selecao::default(), MEU_PID, Some("firefox"), MEU_NO);
        assert!(tudo.criar.contains(&(72, 102)));
        assert!(!sem.criar.contains(&(72, 102)));
        assert!(
            sem.apagar.contains(&122),
            "o link do Firefox que já existe sai"
        );
        // Escolhido pelo nome, entra.
        let so = g.planejar_sem_eco(
            &Selecao::So(vec![Filtro::nome("firefox")]),
            MEU_PID,
            Some("firefox"),
            MEU_NO,
        );
        assert_eq!(
            so.criar,
            g.planejar(&Selecao::So(vec![Filtro::nome("firefox")]), MEU_PID, MEU_NO)
                .criar
        );
    }

    /// O caso real: o outro Bifrost toca o que assiste por um stream nativo
    /// (`pipewiresink`), que só traz o binário no cliente.
    #[test]
    fn outra_instancia_pelo_binario_do_cliente() {
        let lote: Vec<Value> = serde_json::from_str(
            r#"[
            {"id": 7, "type": "PipeWire:Interface:Client",
             "info": {"props": {"application.process.id": 5555,
               "application.process.binary": "bifrost-app"}}},
            {"id": 60, "type": "PipeWire:Interface:Node",
             "info": {"props": {"node.name": "bifrost-app", "client.id": 7,
               "media.class": "Stream/Output/Audio"}}},
            {"id": 61, "type": "PipeWire:Interface:Port",
             "info": {"direction": "output", "props": {"node.id": 60, "audio.channel": "FL"}}},
            {"id": 62, "type": "PipeWire:Interface:Node",
             "info": {"props": {"node.name": "bifrost-mistura-4242-0",
               "media.class": "Audio/Sink"}}},
            {"id": 63, "type": "PipeWire:Interface:Port",
             "info": {"direction": "input", "props": {"node.id": 62, "audio.channel": "FL"}}}
            ]"#,
        )
        .unwrap();
        let mut g = Grafo::default();
        g.aplicar(&lote);
        let sel = Selecao::default();
        assert_eq!(g.planejar(&sel, 4242, 62).criar, vec![(61, 63)]);
        assert!(g
            .planejar_sem_eco(&sel, 4242, Some("bifrost-app"), 62)
            .criar
            .is_empty());
        assert_eq!(
            g.planejar_sem_eco(&sel, 4242, Some("outro-programa"), 62)
                .criar,
            vec![(61, 63)]
        );
    }

    #[test]
    fn plano_sem_portas_nossas_nao_faz_nada() {
        let g = grafo();
        let plano = g.planejar(&Selecao::default(), MEU_PID, 999);
        assert_eq!(plano, Plano::default());
    }

    #[test]
    fn link_repetido_sai() {
        let mut g = grafo();
        g.links.insert(
            125,
            Link {
                porta_saida: 71,
                porta_entrada: 101,
                no_entrada: MEU_NO,
            },
        );
        let plano = g.planejar(&Selecao::default(), MEU_PID, MEU_NO);
        assert_eq!(plano.apagar, vec![123, 125]);
    }

    #[test]
    fn monitor_programa_novo_e_programa_que_fecha() {
        let mut lotes = Vec::new();
        ler_lotes(MONITOR.as_bytes(), |l| {
            lotes.push(l);
            true
        })
        .unwrap();
        assert_eq!(lotes.len(), 3);

        let mut g = Grafo::default();
        g.aplicar(&lotes[0]);
        g.aplicar(&lotes[1]);
        // O Spotify abriu som depois do início: entra na hora.
        assert!(g.programas().iter().any(|p| p.nome == "spotify"));
        let plano = g.planejar(&Selecao::So(vec![Filtro::nome("spotify")]), MEU_PID, MEU_NO);
        assert_eq!(plano.criar, vec![(131, 101), (132, 102)]);
        assert_eq!(plano.apagar, vec![122, 123, 124]);

        // O Firefox fechou: nó, portas e links somem.
        g.aplicar(&lotes[2]);
        assert!(g.programas().iter().all(|p| p.nome != "Firefox"));
        assert!(!g.portas.contains_key(&71));
        assert_eq!(g.links_para(MEU_NO), vec![123]);
        let plano = g.planejar(&Selecao::default(), MEU_PID, MEU_NO);
        assert_eq!(plano.apagar, vec![123]);
        assert_eq!(
            plano.criar,
            vec![
                (81, 101),
                (82, 102),
                (91, 101),
                (91, 102),
                (131, 101),
                (132, 102)
            ]
        );
    }

    /// Stream nativo (GStreamer, `pw_stream`): o pid só vem no cliente, e mesmo assim o
    /// próprio processo fica de fora.
    #[test]
    fn pid_pelo_cliente() {
        let lote: Vec<Value> = serde_json::from_str(
            r#"[
            {"id": 7, "type": "PipeWire:Interface:Client",
             "info": {"props": {"application.process.id": 4242, "pipewire.sec.pid": 4242}}},
            {"id": 8, "type": "PipeWire:Interface:Client",
             "info": {"props": {"pipewire.sec.pid": 99}}},
            {"id": 60, "type": "PipeWire:Interface:Node",
             "info": {"props": {"node.name": "gst-launch-1.0", "client.id": 7,
               "application.name": "eu-mesmo", "media.class": "Stream/Output/Audio"}}},
            {"id": 61, "type": "PipeWire:Interface:Port",
             "info": {"direction": "output", "props": {"node.id": 60, "audio.channel": "FL"}}},
            {"id": 62, "type": "PipeWire:Interface:Node",
             "info": {"props": {"node.name": "bifrost-mistura-4242-0", "client.id": 8,
               "media.class": "Audio/Sink"}}},
            {"id": 63, "type": "PipeWire:Interface:Port",
             "info": {"direction": "input", "props": {"node.id": 62, "audio.channel": "FL"}}}
            ]"#,
        )
        .unwrap();
        let mut g = Grafo::default();
        g.aplicar(&lote);
        assert_eq!(g.programas()[0].pid, Some(4242));
        // O sink do pw-cli (pid 99) é achado aceitando o pid dele.
        assert_eq!(g.achar_no("bifrost-mistura-4242-0", &[4242]), None);
        assert_eq!(g.achar_no("bifrost-mistura-4242-0", &[4242, 99]), Some(62));
        // O próprio processo não entra; outro processo entraria.
        assert!(g.planejar(&Selecao::default(), 4242, 62).criar.is_empty());
        assert_eq!(g.planejar(&Selecao::default(), 1, 62).criar, vec![(61, 63)]);
        // O cliente saiu: o pid some junto.
        g.aplicar(&serde_json::from_str::<Vec<Value>>(r#"[{"id": 7, "info": null}]"#).unwrap());
        assert_eq!(g.programas()[0].pid, None);
    }

    #[test]
    fn json_quebrado_vira_erro() {
        assert!(grafo_de("[{\"id\": 1,".as_bytes()).is_err());
        assert!(grafo_de("".as_bytes()).unwrap().nos.is_empty());
    }

    #[test]
    fn pedidos_nao_repetem_e_desistem() {
        let t0 = Instant::now();
        let mut p = Pedidos::default();
        let plano = [(1, 2), (3, 4)];
        assert_eq!(p.filtrar(&plano, t0), plano.to_vec());
        p.marcar((1, 2), t0);
        assert_eq!(p.filtrar(&plano, t0), vec![(3, 4)]);
        // Depois da espera, tenta de novo; depois de 3 tentativas, desiste.
        let mut t = t0;
        for _ in 1..Pedidos::TENTATIVAS {
            t += Pedidos::ESPERA;
            assert_eq!(p.filtrar(&plano[..1], t), vec![(1, 2)]);
            p.marcar((1, 2), t);
        }
        t += Pedidos::ESPERA;
        assert!(p.filtrar(&plano[..1], t).is_empty());
        assert!(!p.ha_espera());
        // Saiu do plano (link apareceu): esquece.
        p.manter_so(&[]);
        assert_eq!(p.filtrar(&plano[..1], t), vec![(1, 2)]);
    }
}
