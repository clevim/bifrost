//! Planejador da árvore de espectadores.
//!
//! Ideia no estilo SplitStream / fybrrStream: o emissor empurra os quadros para
//! poucos filhos, cada filho repassa para os seus, e assim por diante. Cada
//! espectador também tem um **pai reserva** já escolhido em outro galho, para
//! trocar rápido quando o pai some. O repasse do homelab (`Rota::Repasse`) é a
//! segunda raiz, usada só quando a árvore do emissor não tem vaga.
//!
//! O planejador só decide quem fica onde. Quem executa (sinalização, mídia)
//! é o `bifrost-server`, que recebe as [`Mudancas`] de cada operação e avisa só
//! quem mudou. Os quadros são cifrados e assinados ponta a ponta (`e2e`), então
//! quem repassa não lê nem altera nada.
//!
//! # Capacidade de cada nó
//!
//! ```text
//! filhos(nó) = min(fan_out_max, floor(upload_kbps * uso_upload_pct / 100 / bitrate_kbps))
//! ```
//!
//! - Emissor: a mesma conta, com o upload dele.
//! - Espectador que não aceita ajudar (`ajuda_transmitir = false`) ou sem upload
//!   medido: capacidade 0 (sempre folha).
//! - Navegador: a conta acima, limitada a `fan_out_navegador` (padrão 1), e com
//!   prioridade menor que app nativo de mesma capacidade.
//! - O repasse do homelab: sem limite (mas é o último recurso).
//!
//! A conta é feita em inteiros (sem `f64`) para 3000·70/100/700 dar 3, não 2,999….
//!
//! # A conta do tamanho
//!
//! Com fan-out `f` e `L` níveis cabem `f + f² + … + f^L = f·(f^L − 1)/(f − 1)`
//! espectadores. Com `f = 3` e 3 níveis: `3 + 9 + 27 = 39` espectadores, e o
//! emissor sobe só `3 × bitrate` (cada nó interno também sobe no máximo 3×).
//! Para ter fan-out 3 usando 70% do upload, um nó precisa de
//! `upload ≥ 3 · bitrate / 0,7 ≈ 4,3 × bitrate` (ex.: transmissão de 6 Mbit/s →
//! uns 26 Mbit/s de upload). Cada nível acrescenta um salto de latência.
//!
//! # Algoritmo (incremental)
//!
//! **Entrar** (`colocar`): procura, primeiro na árvore do emissor, depois na
//! árvore pendurada no repasse, o lugar de menor profundidade entre:
//! 1. uma vaga livre num nó (ou no emissor);
//! 2. "empurrar para baixo": se quem entra pode ter filhos, ele toma o lugar de
//!    uma folha de prioridade menor (navegador, quem não ajuda) e essa folha vira
//!    filha dele. É assim que app nativo com bom upload fica perto da raiz e
//!    navegador fica nas folhas, mexendo em só dois nós.
//!
//! Em empate de profundidade, vaga livre ganha de empurrar (menos mudança).
//! Se não houver lugar, a rota é direto pelo repasse (`Rota::Repasse`).
//!
//! **Sair**: os filhos de quem saiu (órfãos) levam a subárvore junto e sobem
//! para o pai reserva, se ele ainda tem vaga, continua válido e não é mais fundo
//! que o melhor lugar disponível; senão são recolocados como numa entrada. Os
//! netos não mudam de pai. Como órfão com subárvore costuma achar vaga só lá
//! embaixo, `sair` faz em seguida até um movimento de **subir galho** por órfão
//! (ver [`Arvore::rebalancear`]): um galho sobe para uma vaga livre mais rasa, ou
//! troca de lugar com uma folha mais rasa de prioridade menor. Cada movimento só
//! diminui a soma das profundidades, então não oscila. Medido: 500 entradas
//! (1/3 nativos) dão profundidade 6; depois de 100 saídas continua 6 (sem esse
//! passo, chegava a 11).
//!
//! **Atualizar upload / bitrate**: recalcula capacidades; quem ficou com filhos
//! demais solta os de menor prioridade (folhas primeiro), que vão para a reserva
//! ou são recolocados.
//!
//! Depois de toda operação:
//! - **promoção**: quem está direto no repasse sobe para vagas livres da árvore
//!   do emissor (economiza banda do homelab), maior prioridade primeiro. Por isso
//!   vale sempre: se alguém está direto no repasse, a árvore do emissor não tem vaga;
//! - **reservas**: quem trocou de pai (ou entrou) e quem ficou com reserva
//!   inválida ganha a melhor reserva; os outros mantêm a sua. Reserva válida:
//!   nunca o próprio pai, nunca o próprio nó ou descendente, nunca alguém da
//!   subárvore do próprio pai (cairia junto), e precisa ter vaga livre agora.
//!   Preferência: galho diferente desde a raiz (caminho disjunto), depois menor
//!   profundidade, depois mais vagas. Sem candidato: o repasse; para quem já está
//!   direto no repasse, a reserva é o WebSocket (`Rota::Reserva`).
//!
//! As [`Mudancas`] saem da diferença entre o plano antes e depois da operação:
//! rotas (e reservas) que mudaram, listas de filhos que mudaram e os nós cujo
//! pai mudou (ou que acabaram de entrar), para pedir um quadro-chave. A
//! subárvore de quem trocou de pai recebe o quadro-chave por ele.
//!
//! Custo: O(N²) no pior caso por operação (reservas e subir galho); medido em
//! release com 500 espectadores: ~4 ms por entrada, ~3 ms por saída. Folgado
//! para salas de centenas de pessoas (o servidor muda a árvore poucas vezes por
//! segundo, no máximo).

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};

use crate::proto::{PeerId, Rota};

/// Parâmetros do planejador.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// Máximo de filhos por nó (inclusive o emissor).
    pub fan_out_max: u32,
    /// Quanto do upload medido pode ir para a transmissão, em %.
    pub uso_upload_pct: u32,
    /// Máximo de filhos de um navegador.
    pub fan_out_navegador: u32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            fan_out_max: 3,
            uso_upload_pct: 70,
            fan_out_navegador: 1,
        }
    }
}

/// Um espectador como o planejador vê.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Espectador {
    pub id: PeerId,
    /// Upload medido em kbit/s.
    pub upload_kbps: Option<u32>,
    pub ajuda_transmitir: bool,
    /// App nativo (true) ou navegador (false).
    pub nativo: bool,
}

/// O que mudou numa operação.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mudancas {
    /// Espectadores cuja rota ou reserva mudou → `DoServidor::Rota`.
    pub rotas: BTreeMap<PeerId, (Rota, Option<Rota>)>,
    /// Nós (inclusive o emissor) cuja lista de filhos mudou → `DoServidor::Filhos`.
    pub filhos: BTreeMap<PeerId, Vec<PeerId>>,
    /// Quem trocou de pai ou acabou de entrar → pedir quadro-chave ao emissor.
    pub pedir_chave: BTreeSet<PeerId>,
}

impl Mudancas {
    pub fn vazia(&self) -> bool {
        self.rotas.is_empty() && self.filhos.is_empty() && self.pedir_chave.is_empty()
    }
}

/// Foto do plano inteiro.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plano {
    /// Rota principal e reserva de cada espectador.
    pub rotas: BTreeMap<PeerId, (Rota, Option<Rota>)>,
    /// Filhos (ordenados) do emissor e de cada espectador.
    pub filhos: BTreeMap<PeerId, Vec<PeerId>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pai {
    Emissor,
    Repasse,
    No(PeerId),
    /// Fora da árvore, só durante uma operação.
    Solto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reserva {
    Emissor,
    Repasse,
    No(PeerId),
    /// WebSocket + WebCodecs pelo túnel.
    Websocket,
}

#[derive(Debug, Clone)]
struct No {
    info: Espectador,
    cap: u32,
    pai: Pai,
    filhos: Vec<PeerId>,
    reserva: Reserva,
}

/// Planejador incremental da árvore.
#[derive(Debug, Clone)]
pub struct Arvore {
    cfg: Config,
    bitrate_kbps: u32,
    emissor: PeerId,
    upload_emissor_kbps: u32,
    cap_emissor: u32,
    filhos_emissor: Vec<PeerId>,
    filhos_repasse: Vec<PeerId>,
    nos: BTreeMap<PeerId, No>,
    /// Quem trocou de pai na operação em curso (reserva é escolhida de novo).
    mexidos: BTreeSet<PeerId>,
}

/// Candidato a pai em `colocar`: (pai, folha a empurrar).
type Lugar = (Pai, Option<PeerId>);

/// Ordem dos candidatos em `melhor_lugar` (menor é melhor): profundidade,
/// vaga livre antes de empurrar, pai nativo antes de navegador, mais vagas, id.
type ChaveLugar = (u32, u8, bool, Reverse<u32>, (u8, PeerId));

/// Movimento de `subir_galhos`.
#[derive(Debug, Clone, Copy)]
enum Movimento {
    Vaga(Pai),
    Troca(PeerId),
}

impl Arvore {
    /// Árvore vazia.
    pub fn nova(emissor: PeerId, upload_emissor_kbps: u32, bitrate_kbps: u32, cfg: Config) -> Self {
        let mut a = Self {
            cfg,
            bitrate_kbps,
            emissor,
            upload_emissor_kbps,
            cap_emissor: 0,
            filhos_emissor: Vec::new(),
            filhos_repasse: Vec::new(),
            nos: BTreeMap::new(),
            mexidos: BTreeSet::new(),
        };
        a.cap_emissor = a.cap_calc(Some(upload_emissor_kbps), cfg.fan_out_max);
        a
    }

    /// Planeja do zero: entra todo mundo, de maior para menor prioridade.
    pub fn planejar(
        emissor: PeerId,
        upload_emissor_kbps: u32,
        espectadores: &[Espectador],
        bitrate_kbps: u32,
        cfg: Config,
    ) -> Self {
        let mut a = Self::nova(emissor, upload_emissor_kbps, bitrate_kbps, cfg);
        let mut lista = espectadores.to_vec();
        lista.sort_by_key(|e| (Reverse(a.cap_espectador(e)), Reverse(e.nativo), e.id));
        for e in lista {
            a.entrar(e);
        }
        a
    }

    // ---------- consultas ----------

    pub fn emissor(&self) -> PeerId {
        self.emissor
    }

    pub fn bitrate_kbps(&self) -> u32 {
        self.bitrate_kbps
    }

    pub fn contem(&self, id: PeerId) -> bool {
        self.nos.contains_key(&id)
    }

    pub fn quantos(&self) -> usize {
        self.nos.len()
    }

    /// Capacidade (máximo de filhos) do emissor ou de um espectador.
    pub fn capacidade(&self, id: PeerId) -> Option<u32> {
        if id == self.emissor {
            Some(self.cap_emissor)
        } else {
            self.nos.get(&id).map(|n| n.cap)
        }
    }

    /// Rota principal e reserva de um espectador.
    pub fn rota(&self, id: PeerId) -> Option<(Rota, Option<Rota>)> {
        self.nos.get(&id).map(|n| self.rota_de(n))
    }

    /// Filhos do emissor ou de um espectador.
    pub fn filhos(&self, id: PeerId) -> Option<&[PeerId]> {
        if id == self.emissor {
            Some(&self.filhos_emissor)
        } else {
            self.nos.get(&id).map(|n| n.filhos.as_slice())
        }
    }

    /// Profundidade a partir da raiz (emissor ou repasse): filho direto = 1.
    pub fn profundidade(&self, id: PeerId) -> Option<u32> {
        self.nos.contains_key(&id).then(|| self.prof(id))
    }

    /// Foto completa do plano.
    pub fn plano(&self) -> Plano {
        let mut p = Plano::default();
        let mut fe = self.filhos_emissor.clone();
        fe.sort_unstable();
        p.filhos.insert(self.emissor, fe);
        for (&id, n) in &self.nos {
            p.rotas.insert(id, self.rota_de(n));
            let mut f = n.filhos.clone();
            f.sort_unstable();
            p.filhos.insert(id, f);
        }
        p
    }

    // ---------- operações ----------

    /// Alguém entrou. Se já estava, é tratado como atualização dos dados.
    pub fn entrar(&mut self, e: Espectador) -> Mudancas {
        if e.id == self.emissor {
            return Mudancas::default();
        }
        if self.nos.contains_key(&e.id) {
            return self.atualizar(e);
        }
        let antes = self.plano();
        let cap = self.cap_espectador(&e);
        self.nos.insert(
            e.id,
            No {
                info: e,
                cap,
                pai: Pai::Solto,
                filhos: Vec::new(),
                reserva: Reserva::Repasse,
            },
        );
        self.colocar(e.id);
        self.finalizar();
        diferenca(&antes, &self.plano())
    }

    /// Alguém saiu (ou caiu).
    pub fn sair(&mut self, id: PeerId) -> Mudancas {
        if !self.nos.contains_key(&id) {
            return Mudancas::default();
        }
        let antes = self.plano();
        self.soltar(id);
        let mut orfaos = std::mem::take(&mut self.no_mut(id).filhos);
        self.nos.remove(&id);
        for &o in &orfaos {
            self.no_mut(o).pai = Pai::Solto;
        }
        orfaos.sort_by_key(|&o| (Reverse(self.prioridade(o)), o));
        let n = orfaos.len();
        for o in orfaos {
            self.reencaixar(o);
        }
        self.subir_galhos(n);
        self.finalizar();
        diferenca(&antes, &self.plano())
    }

    /// Novo upload medido de um espectador.
    pub fn atualizar_upload(&mut self, id: PeerId, upload_kbps: Option<u32>) -> Mudancas {
        match self.nos.get(&id) {
            Some(n) => {
                let mut e = n.info;
                e.upload_kbps = upload_kbps;
                self.atualizar(e)
            }
            None => Mudancas::default(),
        }
    }

    /// Novos dados de um espectador (upload, ajuda, nativo).
    pub fn atualizar(&mut self, e: Espectador) -> Mudancas {
        if !self.nos.contains_key(&e.id) {
            return self.entrar(e);
        }
        let antes = self.plano();
        let cap = self.cap_espectador(&e);
        let n = self.no_mut(e.id);
        n.info = e;
        n.cap = cap;
        self.aparar(Pai::No(e.id));
        self.finalizar();
        diferenca(&antes, &self.plano())
    }

    /// Novo upload medido do emissor.
    pub fn atualizar_upload_emissor(&mut self, upload_kbps: u32) -> Mudancas {
        let antes = self.plano();
        self.upload_emissor_kbps = upload_kbps;
        self.cap_emissor = self.cap_calc(Some(upload_kbps), self.cfg.fan_out_max);
        self.aparar(Pai::Emissor);
        self.finalizar();
        diferenca(&antes, &self.plano())
    }

    /// Sobe galhos para vagas livres mais rasas, com no máximo `max_movimentos`
    /// trocas de pai. Saídas em sequência deixam galhos fundos (órfão com
    /// subárvore vai para onde houver vaga); isto devolve a profundidade mínima aos
    /// poucos. Cada movimento só diminui profundidades (a soma cai), então não
    /// oscila. `sair` já chama com um movimento por órfão; o servidor pode chamar de
    /// tempos em tempos (ex.: a cada 10 s com 2 ou 3) para arrumar o resto.
    pub fn rebalancear(&mut self, max_movimentos: usize) -> Mudancas {
        let antes = self.plano();
        self.subir_galhos(max_movimentos);
        self.finalizar();
        diferenca(&antes, &self.plano())
    }

    /// Novo bitrate da transmissão: recalcula a capacidade de todos.
    pub fn atualizar_bitrate(&mut self, bitrate_kbps: u32) -> Mudancas {
        let antes = self.plano();
        self.bitrate_kbps = bitrate_kbps;
        self.cap_emissor = self.cap_calc(Some(self.upload_emissor_kbps), self.cfg.fan_out_max);
        let ids: Vec<PeerId> = self.nos.keys().copied().collect();
        for &id in &ids {
            let cap = self.cap_espectador(&self.nos[&id].info);
            self.no_mut(id).cap = cap;
        }
        // De cima para baixo: primeiro o emissor, depois por profundidade.
        self.aparar(Pai::Emissor);
        let mut ordem = ids;
        ordem.sort_by_key(|&id| (self.prof(id), id));
        for id in ordem {
            self.aparar(Pai::No(id));
        }
        self.finalizar();
        diferenca(&antes, &self.plano())
    }

    // ---------- capacidade e prioridade ----------

    fn cap_calc(&self, upload: Option<u32>, limite: u32) -> u32 {
        let Some(up) = upload else { return 0 };
        let br = u64::from(self.bitrate_kbps.max(1));
        let n = u64::from(up) * u64::from(self.cfg.uso_upload_pct) / 100 / br;
        n.min(u64::from(limite)) as u32
    }

    fn cap_espectador(&self, e: &Espectador) -> u32 {
        if !e.ajuda_transmitir {
            return 0;
        }
        let limite = if e.nativo {
            self.cfg.fan_out_max
        } else {
            self.cfg.fan_out_max.min(self.cfg.fan_out_navegador)
        };
        self.cap_calc(e.upload_kbps, limite)
    }

    fn prioridade(&self, id: PeerId) -> (u32, bool) {
        let n = &self.nos[&id];
        (n.cap, n.info.nativo)
    }

    // ---------- estrutura ----------

    fn no_mut(&mut self, id: PeerId) -> &mut No {
        self.nos.get_mut(&id).expect("nó existe")
    }

    fn filhos_de(&self, p: Pai) -> &[PeerId] {
        match p {
            Pai::Emissor => &self.filhos_emissor,
            Pai::Repasse => &self.filhos_repasse,
            Pai::No(x) => &self.nos[&x].filhos,
            Pai::Solto => &[],
        }
    }

    fn filhos_de_mut(&mut self, p: Pai) -> &mut Vec<PeerId> {
        match p {
            Pai::Emissor => &mut self.filhos_emissor,
            Pai::Repasse => &mut self.filhos_repasse,
            Pai::No(x) => &mut self.no_mut(x).filhos,
            Pai::Solto => unreachable!("nó solto não tem lista de filhos"),
        }
    }

    /// Vagas livres (`u32::MAX` = repasse, sem limite).
    fn livre(&self, p: Pai) -> u32 {
        let cap = match p {
            Pai::Emissor => self.cap_emissor,
            Pai::Repasse => return u32::MAX,
            Pai::No(x) => self.nos[&x].cap,
            Pai::Solto => return 0,
        };
        cap.saturating_sub(self.filhos_de(p).len() as u32)
    }

    fn ligar(&mut self, x: PeerId, p: Pai) {
        self.mexidos.insert(x);
        self.no_mut(x).pai = p;
        self.filhos_de_mut(p).push(x);
    }

    fn soltar(&mut self, x: PeerId) {
        let p = self.nos[&x].pai;
        if p != Pai::Solto {
            self.filhos_de_mut(p).retain(|&f| f != x);
            self.no_mut(x).pai = Pai::Solto;
        }
    }

    /// Sobe de `x` até a raiz: (raiz, profundidade, nó logo abaixo da raiz).
    fn subir(&self, x: PeerId) -> (Pai, u32, PeerId) {
        let mut cur = x;
        let mut prof = 1;
        loop {
            match self.nos[&cur].pai {
                Pai::No(p) => {
                    cur = p;
                    prof += 1;
                    debug_assert!(prof as usize <= self.nos.len() + 1, "ciclo na árvore");
                }
                raiz => return (raiz, prof, cur),
            }
        }
    }

    fn raiz(&self, x: PeerId) -> Pai {
        self.subir(x).0
    }

    fn prof(&self, x: PeerId) -> u32 {
        self.subir(x).1
    }

    fn topo(&self, x: PeerId) -> PeerId {
        self.subir(x).2
    }

    /// `x` é `a` ou descendente de `a`?
    fn descende(&self, x: PeerId, a: PeerId) -> bool {
        let mut cur = x;
        loop {
            if cur == a {
                return true;
            }
            match self.nos[&cur].pai {
                Pai::No(p) => cur = p,
                _ => return false,
            }
        }
    }

    fn rota_de(&self, n: &No) -> (Rota, Option<Rota>) {
        let rota = match n.pai {
            Pai::Emissor => Rota::Direto,
            Pai::No(p) => Rota::Arvore { pai: p },
            Pai::Repasse | Pai::Solto => Rota::Repasse,
        };
        let reserva = match n.reserva {
            Reserva::Emissor => Rota::Direto,
            Reserva::Repasse => Rota::Repasse,
            Reserva::No(p) => Rota::Arvore { pai: p },
            Reserva::Websocket => Rota::Reserva,
        };
        (rota, Some(reserva))
    }

    // ---------- algoritmo ----------

    /// Melhor lugar para `x` (solto) na árvore com raiz `raiz`.
    fn melhor_lugar(&self, x: PeerId, raiz: Pai, empurrar: bool) -> Option<Lugar> {
        let pode_empurrar = empurrar && self.livre(Pai::No(x)) >= 1;
        let prio_x = self.prioridade(x);
        let mut pais: Vec<(Pai, u32)> = Vec::new();
        if raiz == Pai::Emissor {
            pais.push((Pai::Emissor, 0));
        }
        for &y in self.nos.keys() {
            if y == x {
                continue;
            }
            let (r, prof, _) = self.subir(y);
            // Quem está solto (inclusive a subárvore de x) não serve.
            if r == raiz {
                pais.push((Pai::No(y), prof));
            }
        }
        let mut melhor: Option<(ChaveLugar, Lugar)> = None;
        let mut considerar = |chave, lugar| {
            if melhor.as_ref().is_none_or(|(m, _)| chave < *m) {
                melhor = Some((chave, lugar));
            }
        };
        for (p, prof) in pais {
            let livre = self.livre(p);
            let (navegador, id) = match p {
                Pai::No(y) => (!self.nos[&y].info.nativo, (1, y)),
                _ => (false, (0, 0)),
            };
            if livre >= 1 {
                considerar((prof + 1, 0, navegador, Reverse(livre), id), (p, None));
            }
            if pode_empurrar {
                for &c in self.filhos_de(p) {
                    let folha = self.nos[&c].filhos.is_empty();
                    if folha && self.prioridade(c) < prio_x {
                        considerar((prof + 1, 1, navegador, Reverse(livre), id), (p, Some(c)));
                    }
                }
            }
        }
        melhor.map(|(_, l)| l)
    }

    /// Melhor lugar para `x`: árvore do emissor primeiro, depois a do repasse.
    /// Devolve também a raiz e a profundidade que `x` teria.
    fn melhor_geral(&self, x: PeerId) -> Option<(Pai, u32, Lugar)> {
        [Pai::Emissor, Pai::Repasse].into_iter().find_map(|raiz| {
            self.melhor_lugar(x, raiz, true)
                .map(|l| (raiz, self.prof_pai(l.0) + 1, l))
        })
    }

    /// Profundidade de um pai (raízes = 0).
    fn prof_pai(&self, p: Pai) -> u32 {
        match p {
            Pai::No(y) => self.prof(y),
            _ => 0,
        }
    }

    /// Põe `x` (solto, talvez com subárvore) no melhor lugar.
    fn colocar(&mut self, x: PeerId) {
        match self.melhor_geral(x) {
            None => self.ligar(x, Pai::Repasse),
            Some((_, _, l)) => self.aplicar(x, l),
        }
    }

    fn aplicar(&mut self, x: PeerId, (p, empurrada): Lugar) {
        match empurrada {
            None => self.ligar(x, p),
            Some(c) => {
                let lista = self.filhos_de_mut(p);
                let i = lista
                    .iter()
                    .position(|&f| f == c)
                    .expect("folha é filha de p");
                lista[i] = x;
                self.no_mut(x).pai = p;
                self.no_mut(c).pai = Pai::No(x);
                self.no_mut(x).filhos.push(c);
                self.mexidos.extend([x, c]);
            }
        }
    }

    /// Órfão (ou nó podado): vai para a reserva se ela ainda serve e não deixa o
    /// galho mais fundo que o melhor lugar livre; senão é recolocado. Sem esse
    /// cuidado, saídas repetidas empilham subárvores em reservas fundas.
    fn reencaixar(&mut self, o: PeerId) {
        let alvo = match self.nos[&o].reserva {
            Reserva::Emissor => Some(Pai::Emissor),
            Reserva::No(y) if self.nos.contains_key(&y) => Some(Pai::No(y)),
            _ => None,
        };
        let melhor = self.melhor_geral(o);
        if let Some(p) = alvo {
            let (raiz, serve) = match p {
                Pai::No(y) => {
                    let r = self.raiz(y);
                    (r, r != Pai::Solto && !self.descende(y, o))
                }
                _ => (Pai::Emissor, true),
            };
            if serve && self.livre(p) >= 1 {
                let prof = self.prof_pai(p) + 1;
                let melhor_que_reserva = match melhor {
                    Some((r2, prof2, _)) => {
                        (raiz == Pai::Repasse && r2 == Pai::Emissor) || (r2 == raiz && prof2 < prof)
                    }
                    None => false,
                };
                if !melhor_que_reserva {
                    self.ligar(o, p);
                    return;
                }
            }
        }
        match melhor {
            None => self.ligar(o, Pai::Repasse),
            Some((_, _, l)) => self.aplicar(o, l),
        }
    }

    /// Solta filhos de `p` até caber na capacidade (menor prioridade e folhas primeiro).
    fn aparar(&mut self, p: Pai) {
        loop {
            let cap = match p {
                Pai::Emissor => self.cap_emissor,
                Pai::No(x) => self.nos[&x].cap,
                _ => return,
            };
            let filhos = self.filhos_de(p);
            if filhos.len() as u32 <= cap {
                return;
            }
            let c = *filhos
                .iter()
                .min_by_key(|&&c| {
                    let n = &self.nos[&c];
                    (self.prioridade(c), n.filhos.len(), Reverse(c))
                })
                .expect("tem filhos");
            self.soltar(c);
            self.reencaixar(c);
        }
    }

    fn tamanho(&self, x: PeerId) -> u64 {
        1 + self.nos[&x]
            .filhos
            .iter()
            .map(|&c| self.tamanho(c))
            .sum::<u64>()
    }

    /// Faz até `max` movimentos que sobem um galho, escolhendo sempre o de maior
    /// ganho:
    /// - **vaga**: o galho de `x` vai para uma vaga livre mais rasa
    ///   (ganho = níveis economizados × tamanho do galho);
    /// - **troca**: `x` troca de lugar com uma folha mais rasa de prioridade menor
    ///   (a folha desce para o lugar de `x`; ganho = níveis × (tamanho − 1)).
    ///
    /// Nos dois a soma das profundidades cai, então não há vai e volta.
    fn subir_galhos(&mut self, max: usize) {
        for _ in 0..max {
            // Vagas livres e folhas: (profundidade, pai ou folha, raiz).
            let mut vagas: Vec<(u32, Pai, Pai)> = Vec::new();
            let mut folhas: Vec<(u32, PeerId, Pai)> = Vec::new();
            if self.livre(Pai::Emissor) >= 1 {
                vagas.push((1, Pai::Emissor, Pai::Emissor));
            }
            for (&y, n) in &self.nos {
                let (raiz, prof, _) = self.subir(y);
                if self.livre(Pai::No(y)) >= 1 {
                    vagas.push((prof + 1, Pai::No(y), raiz));
                }
                if n.filhos.is_empty() {
                    folhas.push((prof, y, raiz));
                }
            }
            vagas.sort_by_key(|&(prof, p, _)| match p {
                Pai::No(y) => (prof, 1, y),
                _ => (prof, 0, 0),
            });
            folhas.sort_unstable_by_key(|&(prof, y, _)| (prof, y));
            let mut melhor: Option<(u64, PeerId, Movimento)> = None;
            let mut considerar = |ganho: u64, x: PeerId, mov: Movimento| {
                if ganho > 0 && melhor.is_none_or(|(g, _, _)| ganho > g) {
                    melhor = Some((ganho, x, mov));
                }
            };
            for &x in self.nos.keys() {
                let (raiz_x, prof_x, _) = self.subir(x);
                if prof_x <= 1 {
                    continue;
                }
                let tam = self.tamanho(x);
                for &(prof, p, raiz) in &vagas {
                    if prof >= prof_x {
                        break;
                    }
                    // Mesma árvore, ou da árvore do repasse para a do emissor.
                    if raiz != raiz_x && !(raiz_x == Pai::Repasse && raiz == Pai::Emissor) {
                        continue;
                    }
                    if matches!(p, Pai::No(y) if self.descende(y, x)) {
                        continue;
                    }
                    considerar(u64::from(prof_x - prof) * tam, x, Movimento::Vaga(p));
                    break;
                }
                if tam > 1 {
                    let prio = self.prioridade(x);
                    for &(prof, c, raiz) in &folhas {
                        if prof >= prof_x {
                            break;
                        }
                        if raiz == raiz_x && self.prioridade(c) < prio && !self.descende(c, x) {
                            considerar(
                                u64::from(prof_x - prof) * (tam - 1),
                                x,
                                Movimento::Troca(c),
                            );
                            break;
                        }
                    }
                }
            }
            match melhor {
                None => return,
                Some((_, x, Movimento::Vaga(p))) => {
                    self.soltar(x);
                    self.ligar(x, p);
                }
                Some((_, x, Movimento::Troca(c))) => {
                    let (px, pc) = (self.nos[&x].pai, self.nos[&c].pai);
                    let lx = self.filhos_de_mut(px);
                    let i = lx.iter().position(|&f| f == x).expect("x é filho de px");
                    lx[i] = c;
                    let lc = self.filhos_de_mut(pc);
                    let j = lc.iter().position(|&f| f == c).expect("c é filho de pc");
                    lc[j] = x;
                    self.no_mut(x).pai = pc;
                    self.no_mut(c).pai = px;
                    self.mexidos.extend([x, c]);
                }
            }
        }
    }

    /// Sobe quem está direto no repasse para vagas livres da árvore do emissor.
    fn promover(&mut self) {
        let mut fila = self.filhos_repasse.clone();
        fila.sort_by_key(|&r| (Reverse(self.prioridade(r)), r));
        for r in fila {
            match self.melhor_lugar(r, Pai::Emissor, false) {
                Some((p, _)) => {
                    self.soltar(r);
                    self.ligar(r, p);
                }
                // Vaga livre na árvore do emissor serve para qualquer um: acabou.
                None => break,
            }
        }
    }

    fn reserva_valida(&self, x: PeerId, r: Reserva) -> bool {
        let pai = self.nos[&x].pai;
        match r {
            Reserva::Websocket => pai == Pai::Repasse,
            Reserva::Repasse => pai != Pai::Repasse,
            Reserva::Emissor => pai != Pai::Emissor && self.livre(Pai::Emissor) >= 1,
            Reserva::No(y) => {
                y != x
                    && self.nos.contains_key(&y)
                    && pai != Pai::No(y)
                    && self.raiz(y) != Pai::Solto
                    && !self.descende(y, x)
                    && self.livre(Pai::No(y)) >= 1
                    && match pai {
                        Pai::No(p) => !self.descende(y, p),
                        _ => true,
                    }
            }
        }
    }

    fn escolher_reserva(&self, x: PeerId) -> Reserva {
        if self.reserva_valida(x, Reserva::Emissor) {
            return Reserva::Emissor;
        }
        let topo_x = self.topo(x);
        let melhor = self
            .nos
            .keys()
            .copied()
            .filter(|&y| self.reserva_valida(x, Reserva::No(y)))
            .min_by_key(|&y| {
                let (_, prof, topo) = self.subir(y);
                (topo == topo_x, prof, Reverse(self.livre(Pai::No(y))), y)
            });
        match melhor {
            Some(y) => Reserva::No(y),
            None if self.nos[&x].pai == Pai::Repasse => Reserva::Websocket,
            None => Reserva::Repasse,
        }
    }

    fn finalizar(&mut self) {
        self.promover();
        let mexidos = std::mem::take(&mut self.mexidos);
        let ids: Vec<PeerId> = self.nos.keys().copied().collect();
        for id in ids {
            // Quem trocou de pai já vai receber `Rota` nova: aproveita e escolhe a
            // melhor reserva. Os outros só trocam se a reserva deixou de valer.
            if mexidos.contains(&id) || !self.reserva_valida(id, self.nos[&id].reserva) {
                let r = self.escolher_reserva(id);
                self.no_mut(id).reserva = r;
            }
        }
    }
}

/// Diferença entre dois planos.
pub fn diferenca(antes: &Plano, depois: &Plano) -> Mudancas {
    let mut m = Mudancas::default();
    for (&id, rr) in &depois.rotas {
        let velho = antes.rotas.get(&id);
        if velho != Some(rr) {
            m.rotas.insert(id, *rr);
        }
        if velho.map(|v| v.0) != Some(rr.0) {
            m.pedir_chave.insert(id);
        }
    }
    for (&id, f) in &depois.filhos {
        let velho = antes.filhos.get(&id).map(Vec::as_slice).unwrap_or(&[]);
        if velho != f.as_slice() {
            m.filhos.insert(id, f.clone());
        }
    }
    m
}

#[cfg(test)]
mod testes {
    use super::*;
    use proptest::prelude::*;

    const EMISSOR: PeerId = 1000;
    const BITRATE: u32 = 6000;
    /// Upload que dá exatamente fan-out 3 a 6000 kbit/s: 25715 * 0,7 / 6000 = 3,0001.
    const UP3: u32 = 25_715;

    fn nativo(id: PeerId) -> Espectador {
        Espectador {
            id,
            upload_kbps: Some(UP3),
            ajuda_transmitir: true,
            nativo: true,
        }
    }
    fn folha(id: PeerId) -> Espectador {
        Espectador {
            id,
            upload_kbps: None,
            ajuda_transmitir: false,
            nativo: false,
        }
    }

    /// Invariantes conferidas só pela foto pública do plano.
    fn conferir(a: &Arvore) {
        let p = a.plano();
        let ids: BTreeSet<PeerId> = p.rotas.keys().copied().collect();
        // Pai de cada um, a partir da rota.
        let pai = |id: PeerId| -> Option<PeerId> {
            match p.rotas[&id].0 {
                Rota::Direto => Some(EMISSOR),
                Rota::Arvore { pai } => Some(pai),
                Rota::Repasse => None,
                Rota::Reserva => panic!("rota principal nunca é o WebSocket"),
            }
        };
        // Listas de filhos batem com as rotas.
        for (&n, filhos) in &p.filhos {
            let esperado: Vec<PeerId> =
                ids.iter().copied().filter(|&c| pai(c) == Some(n)).collect();
            assert_eq!(filhos, &esperado, "filhos de {n}");
            assert!(
                filhos.len() as u32 <= a.capacidade(n).unwrap(),
                "{n} acima da capacidade: {} > {}",
                filhos.len(),
                a.capacidade(n).unwrap()
            );
        }
        // Sem ciclos: todo mundo chega ao emissor ou ao repasse.
        let sobe = |id: PeerId| -> (bool, Vec<PeerId>) {
            let mut cam = vec![id];
            let mut cur = id;
            loop {
                match pai(cur) {
                    Some(EMISSOR) => return (true, cam),
                    None => return (false, cam),
                    Some(x) => {
                        assert!(ids.contains(&x), "pai {x} de {cur} não existe");
                        assert!(!cam.contains(&x), "ciclo passando por {x}");
                        cam.push(x);
                        cur = x;
                    }
                }
            }
        };
        let livre_emissor = {
            let mut livre = a.capacidade(EMISSOR).unwrap() > p.filhos[&EMISSOR].len() as u32;
            for &id in &ids {
                if sobe(id).0 && a.capacidade(id).unwrap() > p.filhos[&id].len() as u32 {
                    livre = true;
                }
            }
            livre
        };
        for &id in &ids {
            let (do_emissor, cam) = sobe(id);
            // Direto no repasse só se a árvore do emissor não tem vaga.
            if p.rotas[&id].0 == Rota::Repasse {
                assert!(
                    !livre_emissor,
                    "{id} no repasse com vaga livre na árvore do emissor"
                );
            }
            let _ = do_emissor;
            // Reserva válida.
            let reserva = p.rotas[&id].1.expect("todo mundo tem reserva");
            assert_ne!(reserva, p.rotas[&id].0, "reserva igual à rota de {id}");
            match reserva {
                Rota::Reserva => assert_eq!(p.rotas[&id].0, Rota::Repasse),
                Rota::Repasse => {}
                Rota::Direto => {
                    assert!(a.capacidade(EMISSOR).unwrap() > p.filhos[&EMISSOR].len() as u32)
                }
                Rota::Arvore { pai: r } => {
                    assert!(ids.contains(&r));
                    let (_, cam_r) = sobe(r);
                    assert!(!cam_r.contains(&id), "reserva {r} é descendente de {id}");
                    if let Some(pp) = pai(id).filter(|&x| x != EMISSOR) {
                        assert!(
                            !cam_r.contains(&pp),
                            "reserva {r} está sob o pai {pp} de {id}"
                        );
                    }
                    assert!(
                        a.capacidade(r).unwrap() > p.filhos[&r].len() as u32,
                        "reserva {r} sem vaga"
                    );
                }
            }
            let _ = cam;
        }
    }

    #[test]
    fn conta_de_capacidade() {
        let a = Arvore::nova(EMISSOR, UP3, BITRATE, Config::default());
        assert_eq!(a.capacidade(EMISSOR), Some(3));
        // Conta em inteiros: 3000 * 70% / 700 = 3 exatos.
        let a = Arvore::nova(EMISSOR, 3000, 700, Config::default());
        assert_eq!(a.capacidade(EMISSOR), Some(3));
        let a = Arvore::nova(EMISSOR, 2999, 700, Config::default());
        assert_eq!(a.capacidade(EMISSOR), Some(2));
        // Fan-out máximo limita mesmo com upload enorme.
        let a = Arvore::nova(EMISSOR, 1_000_000, 700, Config::default());
        assert_eq!(a.capacidade(EMISSOR), Some(3));
        // Navegador limitado a 1, quem não ajuda e sem upload a 0.
        let mut a = Arvore::nova(EMISSOR, UP3, BITRATE, Config::default());
        a.entrar(Espectador {
            id: 1,
            upload_kbps: Some(100_000),
            ajuda_transmitir: true,
            nativo: false,
        });
        a.entrar(Espectador {
            id: 2,
            upload_kbps: Some(100_000),
            ajuda_transmitir: false,
            nativo: true,
        });
        a.entrar(Espectador {
            id: 3,
            upload_kbps: None,
            ajuda_transmitir: true,
            nativo: true,
        });
        assert_eq!(a.capacidade(1), Some(1));
        assert_eq!(a.capacidade(2), Some(0));
        assert_eq!(a.capacidade(3), Some(0));
    }

    /// Fan-out 3, 3 níveis: 39 espectadores, emissor sobe 3×.
    #[test]
    fn trinta_e_nove_em_tres_niveis() {
        // 12 nativos (níveis 1 e 2) + 27 folhas (nível 3), entrando em ordem ruim.
        let mut lista: Vec<Espectador> = (0..27).map(folha).collect();
        lista.extend((100..112).map(nativo));
        let mut a = Arvore::nova(EMISSOR, UP3, BITRATE, Config::default());
        for e in &lista {
            a.entrar(*e);
            conferir(&a);
        }
        assert_eq!(a.filhos(EMISSOR).unwrap().len(), 3);
        let mut por_nivel = BTreeMap::new();
        for id in a.plano().rotas.keys() {
            *por_nivel.entry(a.profundidade(*id).unwrap()).or_insert(0) += 1;
            assert_ne!(a.rota(*id).unwrap().0, Rota::Repasse);
        }
        assert_eq!(por_nivel, BTreeMap::from([(1, 3), (2, 9), (3, 27)]));
        // Nativos nos níveis 1 e 2, folhas no 3.
        for id in 100..112 {
            assert!(a.profundidade(id).unwrap() <= 2);
        }
        // O 40º não cabe: vai pelo repasse, com o WebSocket de reserva.
        let m = a.entrar(folha(39));
        assert_eq!(m.rotas[&39], (Rota::Repasse, Some(Rota::Reserva)));
        assert!(m.pedir_chave.contains(&39));
        conferir(&a);
        // Planejar do zero dá o mesmo formato.
        lista.push(folha(39));
        let b = Arvore::planejar(EMISSOR, UP3, &lista, BITRATE, Config::default());
        conferir(&b);
        let fora = b
            .plano()
            .rotas
            .values()
            .filter(|r| r.0 == Rota::Repasse)
            .count();
        assert_eq!(fora, 1);
    }

    #[test]
    fn nativo_empurra_navegador_para_baixo() {
        let mut a = Arvore::nova(EMISSOR, 8600, BITRATE, Config::default()); // emissor com 1 vaga
        a.entrar(folha(1));
        assert_eq!(a.rota(1).unwrap().0, Rota::Direto);
        let m = a.entrar(nativo(2));
        assert_eq!(a.rota(2).unwrap().0, Rota::Direto);
        assert_eq!(a.rota(1).unwrap().0, Rota::Arvore { pai: 2 });
        // Só os dois mudaram, e os dois pedem quadro-chave.
        assert_eq!(m.pedir_chave, BTreeSet::from([1, 2]));
        assert_eq!(m.filhos[&EMISSOR], vec![2]);
        assert_eq!(m.filhos[&2], vec![1]);
        conferir(&a);
    }

    #[test]
    fn pai_sai_e_orfao_sobe_para_reserva() {
        let mut a = Arvore::nova(EMISSOR, UP3, BITRATE, Config::default());
        for id in 1..=3 {
            a.entrar(nativo(id));
        }
        // 4 vai para baixo de algum nativo, reserva em outro galho.
        a.entrar(folha(4));
        let (Rota::Arvore { pai }, Some(Rota::Arvore { pai: reserva })) = a.rota(4).unwrap() else {
            panic!("esperava árvore com reserva na árvore: {:?}", a.rota(4));
        };
        assert_ne!(pai, reserva);
        assert_eq!(a.topo(reserva), reserva); // galho diferente desde a raiz
        let m = a.sair(pai);
        // Com o pai fora, o emissor ganha vaga: o órfão sobe para ela ou para a reserva.
        let nova = a.rota(4).unwrap().0;
        assert!(
            nova == Rota::Arvore { pai: reserva } || nova == Rota::Direto,
            "{nova:?}"
        );
        assert!(m.pedir_chave.contains(&4));
        conferir(&a);
    }

    #[test]
    fn orfao_leva_subarvore_e_netos_nao_mudam() {
        let mut a = Arvore::nova(EMISSOR, 8600, BITRATE, Config::default()); // 1 vaga
        a.entrar(nativo(1));
        a.entrar(nativo(2)); // sob 1
        for id in 10..13 {
            a.entrar(folha(id)); // sob 1 e 2
        }
        conferir(&a);
        let netos: Vec<_> = a.filhos(2).unwrap().to_vec();
        assert!(!netos.is_empty());
        let m = a.sair(1);
        // 2 sobe para o emissor e os filhos dele continuam com ele.
        assert_eq!(a.rota(2).unwrap().0, Rota::Direto);
        for n in &netos {
            assert_eq!(a.rota(*n).unwrap().0, Rota::Arvore { pai: 2 });
            assert!(!m.pedir_chave.contains(n));
        }
        conferir(&a);
    }

    #[test]
    fn emissor_sem_upload_usa_arvore_no_repasse() {
        let mut a = Arvore::nova(EMISSOR, 0, BITRATE, Config::default());
        a.entrar(nativo(1));
        a.entrar(folha(2));
        a.entrar(folha(3));
        assert_eq!(a.rota(1).unwrap().0, Rota::Repasse);
        // As folhas penduram no nativo em vez de gastar o homelab.
        assert_eq!(a.rota(2).unwrap().0, Rota::Arvore { pai: 1 });
        assert_eq!(a.rota(3).unwrap().0, Rota::Arvore { pai: 1 });
        conferir(&a);
        // O emissor melhora: quem estava no repasse sobe, com a subárvore.
        let m = a.atualizar_upload_emissor(UP3);
        assert_eq!(a.rota(1).unwrap().0, Rota::Direto);
        assert_eq!(a.rota(2).unwrap().0, Rota::Arvore { pai: 1 });
        assert!(m.pedir_chave.contains(&1) && !m.pedir_chave.contains(&2));
        conferir(&a);
    }

    #[test]
    fn upload_cai_e_filhos_sao_soltos() {
        let mut a = Arvore::nova(EMISSOR, 8600, BITRATE, Config::default());
        a.entrar(nativo(1));
        for id in 2..5 {
            a.entrar(folha(id));
        }
        assert_eq!(a.filhos(1).unwrap().len(), 3);
        let m = a.atualizar_upload(1, Some(9000)); // agora 1 filho
        assert_eq!(a.filhos(1).unwrap().len(), 1);
        assert_eq!(m.filhos[&1].len(), 1);
        conferir(&a);
        // Bitrate menor: volta a caber.
        a.atualizar_bitrate(2000);
        conferir(&a);
        assert_eq!(a.capacidade(1), Some(3));
        for id in 2..5 {
            assert_ne!(a.rota(id).unwrap().0, Rota::Repasse);
        }
    }

    #[test]
    fn operacoes_sem_efeito() {
        let mut a = Arvore::nova(EMISSOR, UP3, BITRATE, Config::default());
        assert!(a.sair(5).vazia());
        assert!(a.entrar(folha(EMISSOR)).vazia());
        a.entrar(folha(1));
        assert!(a.atualizar(folha(1)).vazia());
    }

    /// `cargo test -p bifrost-core --release -- --ignored --nocapture medir`
    #[test]
    #[ignore]
    fn medir_500() {
        use std::time::Instant;
        let mut a = Arvore::nova(EMISSOR, UP3, BITRATE, Config::default());
        let t = Instant::now();
        for id in 0..500u32 {
            let e = if id % 3 == 0 { nativo(id) } else { folha(id) };
            a.entrar(e);
        }
        let entrar = t.elapsed() / 500;
        let prof_entrada = a
            .plano()
            .rotas
            .keys()
            .map(|&id| a.profundidade(id).unwrap())
            .max();
        println!("depois de entrar: profundidade máx {prof_entrada:?}");
        let t = Instant::now();
        for id in (0..500u32).step_by(5) {
            a.sair(id);
        }
        let sair = t.elapsed() / 100;
        let prof_sair = a
            .plano()
            .rotas
            .keys()
            .map(|&id| a.profundidade(id).unwrap())
            .max();
        let t = Instant::now();
        let m = a.rebalancear(usize::MAX);
        println!(
            "depois de sair: profundidade máx {prof_sair:?}; rebalancear tudo: {:?}, {} rotas mudaram",
            t.elapsed(),
            m.pedir_chave.len()
        );
        conferir(&a);
        let prof = a
            .plano()
            .rotas
            .keys()
            .map(|&id| a.profundidade(id).unwrap())
            .max();
        let repasse = a
            .plano()
            .rotas
            .values()
            .filter(|r| r.0 == Rota::Repasse)
            .count();
        println!("500 espectadores: entrar {entrar:?}, sair {sair:?} por operação; profundidade máx {prof:?}, {repasse} direto no repasse");
    }

    #[derive(Debug, Clone)]
    enum Op {
        Entrar(Espectador),
        Sair(PeerId),
        Upload(PeerId, Option<u32>),
        UploadEmissor(u32),
        Bitrate(u32),
        Rebalancear(usize),
    }

    fn uploads() -> impl Strategy<Value = Option<u32>> {
        prop_oneof![
            Just(None),
            Just(Some(500)),
            Just(Some(9_000)),
            Just(Some(18_000)),
            Just(Some(UP3)),
            Just(Some(200_000)),
        ]
    }

    fn op() -> impl Strategy<Value = Op> {
        let id = 0u32..40;
        prop_oneof![
            6 => (id.clone(), uploads(), any::<bool>(), any::<bool>()).prop_map(|(id, up, ajuda, nativo)| {
                Op::Entrar(Espectador { id, upload_kbps: up, ajuda_transmitir: ajuda, nativo })
            }),
            3 => id.clone().prop_map(Op::Sair),
            2 => (id, uploads()).prop_map(|(i, u)| Op::Upload(i, u)),
            1 => prop_oneof![Just(0u32), Just(8_600), Just(UP3), Just(100_000)].prop_map(Op::UploadEmissor),
            1 => prop_oneof![Just(1_500u32), Just(BITRATE), Just(12_000)].prop_map(Op::Bitrate),
            1 => (0usize..5).prop_map(Op::Rebalancear),
        ]
    }

    /// Aplica as mudanças à foto anterior e confere que dá a foto nova.
    fn conferir_mudancas(antes: &Plano, m: &Mudancas, depois: &Plano) {
        let mut p = antes.clone();
        p.rotas.retain(|id, _| depois.rotas.contains_key(id));
        p.filhos.retain(|id, _| depois.filhos.contains_key(id));
        for (id, r) in &m.rotas {
            p.rotas.insert(*id, *r);
        }
        for id in depois.filhos.keys() {
            p.filhos.entry(*id).or_default();
        }
        for (id, f) in &m.filhos {
            p.filhos.insert(*id, f.clone());
        }
        assert_eq!(&p, depois, "mudanças não reproduzem o plano novo");
        for id in &m.pedir_chave {
            assert!(
                m.rotas.contains_key(id),
                "pedir_chave sem mudança de rota: {id}"
            );
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]
        #[test]
        fn invariantes(ops in prop::collection::vec(op(), 1..120)) {
            let mut a = Arvore::nova(EMISSOR, UP3, BITRATE, Config::default());
            for o in ops {
                let antes = a.plano();
                let m = match o {
                    Op::Entrar(e) => a.entrar(e),
                    Op::Sair(id) => a.sair(id),
                    Op::Upload(id, u) => a.atualizar_upload(id, u),
                    Op::UploadEmissor(u) => a.atualizar_upload_emissor(u),
                    Op::Bitrate(b) => a.atualizar_bitrate(b),
                    Op::Rebalancear(n) => a.rebalancear(n),
                };
                conferir(&a);
                conferir_mudancas(&antes, &m, &a.plano());
            }
        }
    }
}
