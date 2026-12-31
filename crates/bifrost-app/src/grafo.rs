//! O palco interativo: o grafo vivo de pessoas por cima das partículas de GPU.
//!
//! - Cada pessoa é um nó flutuante com anel de partículas reativas ao mouse;
//! - Clicar no **seu** nó abre um **menu radial** animado em volta dele (compartilhar tela,
//!   abrir câmera, som, ajustes e convidar), com interação direta com as partículas do anel;
//! - Cada tela ou câmera ativa gera um **nó satélite** ligado ao nó da pessoa (como um grafo)
//!   por partículas que fluem devagar de um ao outro, sem linha;
//! - Quando você assiste a outra transmissão (ou alguém assiste à sua), os nós se ligam
//!   sutilmente através de uma **ponte de partículas** que escorre em arco entre o satélite
//!   e o espectador.
//!
//! "Reduzir movimento": nada passeia nem gira; os nós ficam parados e o menu abre direto.

use std::cell::RefCell;
use std::collections::HashMap;
use std::f32::consts::{PI, TAU};
use std::time::Instant;

use iced::alignment;
use iced::mouse;
use iced::widget::canvas::{self, Cache, Frame, Geometry, Path, Stroke, Text};
use iced::widget::text;
use iced::{Color, Event, Point, Rectangle, Renderer, Size, Theme, Vector};

use crate::motor::{Fonte, PeerId};
use crate::{movimento, tema};

#[derive(Debug, Clone)]
pub struct No {
    pub id: PeerId,
    pub nome: String,
    pub cor: Color,
    pub voce: bool,
    pub chegou: Instant,
    pub telas: Vec<Satelite>,
}

#[derive(Debug, Clone)]
pub struct Satelite {
    pub emissor: PeerId,
    pub camera: bool,
    pub altura: Option<u32>,
    pub nasceu: Instant,
    /// A sua própria transmissão (tela ou câmera).
    pub sua: bool,
    /// Você está assistindo esta transmissão (no palco ou em janela solta).
    pub assistindo: bool,
    /// Índices (em `Grafo::nos`) de quem está assistindo esta tela.
    pub vendo: Vec<usize>,
    /// Nível de áudio atual (0..1) para pulsar o anel e o halo do satélite.
    pub vu: f32,
}

/// Reação recebida para animar no grafo (feixe de partículas ou pulso no nó).
#[derive(Debug, Clone)]
pub struct ReacaoGrafo {
    pub id: u64,
    pub de: PeerId,
    pub alvo: Option<PeerId>,
    pub tipo: u8,
    pub cor: Color,
}

/// Estado das ações do menu radial do seu nó.
#[derive(Debug, Clone, Copy)]
pub struct EstadoRadial {
    pub pode_transmitir: bool,
    pub tela_ativa: bool,
    pub tela_abrindo: bool,
    pub camera_ativa: bool,
    pub camera_abrindo: bool,
    pub silenciado: bool,
    pub vu: f32,
    pub link_copiado: bool,
    pub ajustes_abertos: bool,
}

#[derive(Debug, Clone)]
pub struct Grafo {
    pub nos: Vec<No>,
    pub titulo: String,
    pub subtitulo: String,
    /// Quando a mensagem mudou (animação "chega").
    pub mensagem_desde: Instant,
    pub radial: EstadoRadial,
    pub reduzir: bool,
    /// Janela oculta/minimizada: nada anda e nenhum quadro é pedido.
    pub pausado: bool,
    /// Limite de quadros por segundo do grafo (no ar, metade para poupar GPU/CPU).
    pub fps: f32,
    /// Reações ativas para disparar feixes/explosões de partículas no grafo.
    pub reacoes: Vec<ReacaoGrafo>,
    /// Última troca de tela a quente (pulsa o satélite da sua tela).
    pub troca_tela: Option<Instant>,
}

const RAIO_NO: f32 = 23.0;
const RAIO_SAT: f32 = 16.0;
const ORBITA: f32 = 88.0;
/// Anel do menu radial (setores curvos de vidro fosco em volta do anel de partículas).
const RADIAL_IN: f32 = 56.0;
const RADIAL_OUT: f32 = 108.0;
/// Abertura angular de folga entre setores adjacentes (em radianos).
const RADIAL_GAP: f32 = 0.092;
/// Raio médio do anel de grãos.
const ANEL: f32 = 37.0;
/// Grãos por anel (a maioria numa faixa fina; alguns soltos por fora, mais lentos).
const GRAOS: usize = 64;
/// Alcance do mouse sobre os grãos (pixels lógicos).
const RAIO_MOUSE: f32 = 92.0;
/// O nome fica fora do anel, do lado oposto às telas (gira junto com a órbita).
const NOME_DIST: f32 = ANEL + 11.0;
/// Altura e largura média de letra do nome (13,5 px), para estimar o tamanho do rótulo.
const NOME_ALTURA: f32 = 17.0;
const NOME_LETRA: f32 = 6.9;
/// Corpo do nó para as colisões (bola + anel) e de cada satélite (com o rótulo).
const CORPO_NO: f32 = ANEL + 8.0;
const CORPO_SAT: f32 = RAIO_SAT + 12.0;
/// Velocidade da órbita dos satélites (rad/s; uma volta em ~1 min).
const GIRO_ORBITA: f32 = 0.105;

/// Itens do menu radial ao clicar no seu nó.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ItemRadial {
    Tela,
    Camera,
    Som,
    Ajustes,
    Convidar,
}

const ITENS_RADIAIS: [ItemRadial; 5] = [
    ItemRadial::Tela,
    ItemRadial::Camera,
    ItemRadial::Som,
    ItemRadial::Ajustes,
    ItemRadial::Convidar,
];

/// Mensagem do grafo para o app.
#[derive(Debug, Clone)]
pub enum Acao {
    Assistir(PeerId),
    AlternarPropria(Fonte),
    AlternarCompartilhar(Fonte),
    Silenciar,
    Ajustes,
    Convidar,
}

// ---------------------------------------------------------------- simulação

/// Gerador pequeno (SplitMix64), semeado pelo id: cada pessoa tem sempre o mesmo anel.
struct Sorteio(u64);

impl Sorteio {
    fn real(&mut self) -> f32 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) >> 40) as f32 / (1u64 << 24) as f32
    }

    fn entre(&mut self, a: f32, b: f32) -> f32 {
        a + (b - a) * self.real()
    }
}

/// Um grão do anel: anda no seu ângulo; o desvio (inércia do movimento, mouse ou pulso)
/// volta por uma mola individual (cada grão tem rigidez e amortecimento próprios, então o
/// anel se desmancha num rastro fluido ao arrastar o nó em vez de andar como aro rígido).
struct Grao {
    ang: f32,
    giro: f32,
    raio: f32,
    tam: f32,
    fase: f32,
    /// Rigidez da mola de retorno (grãos leves ficam bem para trás formando cauda).
    rigidez: f32,
    /// Amortecimento próprio de cada grão.
    amort: f32,
    desvio: Vector,
    vdesvio: Vector,
    /// Brilho extra perto do mouse ou de um pulso (0..1, suavizado).
    luz: f32,
}

struct NoVivo {
    pos: Point,
    vel: Vector,
    /// Ângulo do primeiro satélite.
    orbita: f32,
    sentido: f32,
    /// Fases do passeio.
    fases: [f32; 4],
    /// 0..1: o mouse está segurando o nó (ou o menu radial está aberto).
    segura: f32,
    graos: Vec<Grao>,
    /// Posição e "brota" de cada satélite, na ordem de `No::telas`.
    sats: Vec<(Point, f32)>,
    /// Velocidade da mola de cada satélite: os elos cedem e acompanham o nó com inércia.
    vel_sats: Vec<Vector>,
    /// Direção do nome (ângulo, suavizado): do lado oposto às telas.
    ang_nome: f32,
    /// Centro e meia-largura do rótulo do nome.
    nome: (Point, f32),
}

impl NoVivo {
    fn novo(id: PeerId, pos: Point, centro: Point) -> Self {
        let mut s = Sorteio(0xB1F_0000 ^ u64::from(id).wrapping_mul(0x2545_F491_4F6C_DD1D));
        let graos = (0..GRAOS)
            .map(|i| {
                // espalhados por igual, com um pouco de acaso (não parece engrenagem)
                let ang = TAU * (i as f32 + s.entre(-0.35, 0.35)) / GRAOS as f32;
                let solto = s.real() < 0.22;
                Grao {
                    ang,
                    giro: if solto {
                        s.entre(0.08, 0.2)
                    } else {
                        s.entre(0.22, 0.48)
                    },
                    raio: if solto {
                        ANEL + s.entre(4.0, 14.0)
                    } else {
                        ANEL + s.entre(-2.5, 2.5)
                    },
                    tam: if solto {
                        s.entre(0.55, 1.1)
                    } else {
                        s.entre(0.75, 1.7)
                    },
                    fase: s.entre(0.0, TAU),
                    rigidez: if solto {
                        s.entre(11.0, 18.0)
                    } else {
                        s.entre(16.0, 36.0)
                    },
                    amort: if solto {
                        s.entre(3.8, 5.2)
                    } else {
                        s.entre(4.6, 7.0)
                    },
                    desvio: Vector::new(0.0, 0.0),
                    vdesvio: Vector::new(0.0, 0.0),
                    luz: 0.0,
                }
            })
            .collect();
        let fora = (pos.y - centro.y).atan2(pos.x - centro.x);
        NoVivo {
            pos,
            vel: Vector::new(0.0, 0.0),
            orbita: fora,
            sentido: if id % 2 == 0 { 1.0 } else { -1.0 },
            fases: [
                s.entre(0.0, TAU),
                s.entre(0.0, TAU),
                s.entre(0.0, TAU),
                s.entre(0.0, TAU),
            ],
            segura: 0.0,
            graos,
            sats: Vec::new(),
            vel_sats: Vec::new(),
            ang_nome: PI / 2.0,
            nome: (pos, 0.0),
        }
    }

    /// Pulso sutil nas partículas do anel (ex.: ao abrir/fechar o menu radial).
    fn pulsar(&mut self, forca: f32) {
        for gr in &mut self.graos {
            let dir = Vector::new(gr.ang.cos(), gr.ang.sin());
            gr.vdesvio += dir * forca;
            gr.luz = (gr.luz + 0.85).min(1.0);
        }
    }
}

/// Onda circular sutil (clique ou conexão de ponte).
struct Onda {
    centro: Point,
    cor: Color,
    idade: f32,
    duracao: f32,
    raio_max: f32,
}

/// Identidade estável de um satélite (para sua tela/câmera não "trocar de id" quando o
/// servidor devolve o `meu_emissor` logo após subir).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum ChaveSat {
    Proprio(bool),
    Remoto(PeerId),
}

impl ChaveSat {
    fn de(s: &Satelite) -> Self {
        if s.sua {
            ChaveSat::Proprio(s.camera)
        } else {
            ChaveSat::Remoto(s.emissor)
        }
    }
}

/// Último estado conhecido de um satélite vivo (para detectar abertura e fechamento).
#[derive(Clone, Copy)]
struct SatVisto {
    dono: PeerId,
    pos: Point,
    cor: Color,
    camera: bool,
}

/// Partícula individual de uma formação (coalescência) de satélite.
struct GraoFormando {
    /// Origem relativa ao dono (se `do_anel`) ou ao satélite (se nebulosa).
    offset: Vector,
    do_anel: bool,
    swirl: f32,
    atraso: f32,
    tam: f32,
    matiz: f32,
}

/// Animação de abertura: partículas do anel e do espaço espiralam e condensam no novo satélite.
struct Formando {
    chave: ChaveSat,
    dono: PeerId,
    cor: Color,
    idade: f32,
    duracao: f32,
    graos: Vec<GraoFormando>,
    pulsou_ignicao: bool,
}

/// Partícula individual da explosão/dissolução ao fechar um satélite.
struct GraoDissolvendo {
    pos: Point,
    vel: Vector,
    tam: f32,
    vida: f32,
    volta_ao_dono: bool,
    ang_retorno: f32,
    matiz: f32,
}

/// Animação de fechamento: o satélite explode em partículas que se espalham e voltam ao anel.
struct Dissolvendo {
    dono: PeerId,
    origem: Point,
    cor: Color,
    camera: bool,
    idade: f32,
    duracao: f32,
    graos: Vec<GraoDissolvendo>,
    pulsou_retorno: bool,
}

/// Feixe ou explosão de partículas de uma reação no grafo.
struct FeixeReacao {
    origem: Point,
    destino: Option<Point>,
    cor: Color,
    tipo: u8,
    idade: f32,
    duracao: f32,
    semente: u64,
    pulsou_chegada: bool,
}

/// Tudo o que anda no palco.
#[derive(Default)]
struct Palco {
    nos: HashMap<PeerId, NoVivo>,
    /// Tempo da simulação (só anda quando a simulação anda: sem saltos depois de pausa).
    t: f32,
    ultimo: Option<Instant>,
    /// Abertura animada do menu radial (0 = fechado, 1 = aberto).
    radial_abertura: f32,
    /// Destaque suave de cada setor do menu radial (0..1), para elevação e brilho fluidos.
    radial_hover: [f32; 5],
    /// Ondas suaves de clique/interação.
    ondas: Vec<Onda>,
    /// Satélites vistos no último quadro (para disparar formação e explosão).
    sats_vistos: HashMap<ChaveSat, SatVisto>,
    /// Já rodou pelo menos uma sincronização (evita explodir/formar no primeiro quadro inicial).
    iniciado: bool,
    formando: Vec<Formando>,
    dissolvendo: Vec<Dissolvendo>,
    feixes_reacao: Vec<FeixeReacao>,
    ultima_reacao_vista: u64,
    ultima_troca_vista: Option<Instant>,
}

/// Onde a mensagem do meio fica (centro e semi-eixos da elipse que os nós evitam).
fn mensagem_area(tamanho: Size) -> (Point, Vector) {
    (
        Point::new(tamanho.width / 2.0, tamanho.height / 2.0 - 12.0),
        Vector::new((tamanho.width * 0.45).min(270.0), 44.0),
    )
}

/// A elipse das vagas, em volta da mensagem: centro e semi-eixos.
fn elipse(tamanho: Size) -> (Point, f32, f32) {
    (
        Point::new(tamanho.width / 2.0, tamanho.height / 2.0 + 10.0),
        (tamanho.width * 0.32).clamp(140.0, 420.0),
        (tamanho.height * 0.28).clamp(110.0, 250.0),
    )
}

/// Ângulo da vaga `i` de `n`: de baixo, no sentido horário (1 pessoa fica embaixo da
/// mensagem).
fn angulo_vaga(i: usize, n: usize) -> f32 {
    let nf = n.max(1) as f32;
    PI / 2.0 + TAU * i as f32 / nf + if n > 1 { PI / nf } else { 0.0 }
}

fn ponto_da_elipse(tamanho: Size, ang: f32) -> Point {
    let (c, rx, ry) = elipse(tamanho);
    Point::new(c.x + ang.cos() * rx, c.y + ang.sin() * ry)
}

/// Ângulo em -π..π.
fn normalizar(a: f32) -> f32 {
    (a + PI).rem_euclid(TAU) - PI
}

/// O lugar de cada pessoa pela posição na lista (antes de a simulação conhecer o nó).
fn lugares(n: usize, tamanho: Size) -> impl Iterator<Item = Point> {
    (0..n).map(move |i| ponto_da_elipse(tamanho, angulo_vaga(i, n)))
}

/// Espaço entre satélites vizinhos na órbita.
fn espaco_sats(k: usize) -> f32 {
    if k <= 1 {
        0.0
    } else {
        (TAU / k as f32).min(0.85)
    }
}

/// Empurrão para fora de um retângulo/elipse/bordas, como aceleração (px/s²).
fn empurrao_mensagem(p: Point, r: f32, tamanho: Size) -> Vector {
    let (c, semi) = mensagem_area(tamanho);
    let (ax, ay) = (semi.x + r, semi.y + r);
    let q = Vector::new((p.x - c.x) / ax, (p.y - c.y) / ay);
    let e = (q.x * q.x + q.y * q.y).sqrt();
    if e >= 1.0 {
        return Vector::new(0.0, 0.0);
    }
    let n = if e < 1e-3 {
        Vector::new(0.0, 1.0)
    } else {
        let g = Vector::new(q.x / ax, q.y / ay);
        let ng = (g.x * g.x + g.y * g.y).sqrt().max(1e-6);
        Vector::new(g.x / ng, g.y / ng)
    };
    n * ((1.0 - e) * ay * 9.0)
}

fn empurrao_bordas(p: Point, r: f32, tamanho: Size) -> Vector {
    let m = 14.0;
    let mut a = Vector::new(0.0, 0.0);
    let k = 9.0;
    a.x += (r + m - p.x).max(0.0) * k;
    a.x -= (p.x - (tamanho.width - r - m)).max(0.0) * k;
    a.y += (r + m - p.y).max(0.0) * k;
    a.y -= (p.y - (tamanho.height - r - m)).max(0.0) * k;
    a
}

/// Centro do menu radial, garantindo que todos os setores caibam com folga na tela.
fn centro_radial(no_pos: Point, tamanho: Size) -> Point {
    let margem = RADIAL_OUT + 28.0;
    Point::new(
        no_pos.x.clamp(
            margem.min(tamanho.width / 2.0),
            (tamanho.width - margem).max(tamanho.width / 2.0),
        ),
        no_pos.y.clamp(
            margem.min(tamanho.height / 2.0),
            (tamanho.height - margem).max(tamanho.height / 2.0),
        ),
    )
}

/// Geometria de cada setor curvo do menu radial: `(item, ang_ini, ang_fim, centro_visual, progresso)`.
fn setores_radiais(centro: Point, abertura: f32) -> [(ItemRadial, f32, f32, Point, f32); 5] {
    let passo = TAU / ITENS_RADIAIS.len() as f32;
    // Começa de modo que Tela fique no topo-esquerdo (-126°) e Câmera no topo-direito (-54°).
    let base = -PI / 2.0 - passo * 0.5;
    let e_geral = movimento::sai(abertura);
    // Leve rotação orgânica ao desdobrar (~12° que se acomoda no lugar).
    let giro = (1.0 - e_geral) * -0.22;
    std::array::from_fn(|i| {
        let atraso = i as f32 * 0.045;
        let local = ((abertura - atraso) / (1.0 - atraso * 0.7)).clamp(0.0, 1.0);
        let e = movimento::sai(local);
        let meio = base + passo * i as f32 + giro;
        let meia_larg = (passo - RADIAL_GAP) * 0.5 * (0.72 + 0.28 * e);
        let ang0 = meio - meia_larg;
        let ang1 = meio + meia_larg;
        let r_meio = (RADIAL_IN + RADIAL_OUT) * 0.5 * (0.55 + 0.45 * e);
        let pt = Point::new(
            centro.x + meio.cos() * r_meio,
            centro.y + meio.sin() * r_meio,
        );
        (ITENS_RADIAIS[i], ang0, ang1, pt, e)
    })
}

/// Verifica se um ângulo `a` está dentro do intervalo `[ang0, ang1]` (em círculo).
fn angulo_no_arco(a: f32, ang0: f32, ang1: f32) -> bool {
    let meio = (ang0 + ang1) * 0.5;
    let metade = (ang1 - ang0) * 0.5;
    normalizar(a - meio).abs() <= metade
}

/// Caminho de um setor anular curvo com os 4 cantos suavemente arredondados.
fn caminho_setor(centro: Point, r_in: f32, r_out: f32, ang0: f32, ang1: f32, canto: f32) -> Path {
    let c = canto.min((r_out - r_in) * 0.35).max(1.0);
    let d_out = (c / r_out.max(1.0)).min((ang1 - ang0) * 0.25);
    let d_in = (c / r_in.max(1.0)).min((ang1 - ang0) * 0.25);
    let p = |r: f32, a: f32| Point::new(centro.x + a.cos() * r, centro.y + a.sin() * r);
    const PASSOS: usize = 20;

    Path::new(|b| {
        b.move_to(p(r_out, ang0 + d_out));
        for k in 1..=PASSOS {
            let u = k as f32 / PASSOS as f32;
            let a = (ang0 + d_out) + ((ang1 - d_out) - (ang0 + d_out)) * u;
            b.line_to(p(r_out, a));
        }
        b.arc_to(p(r_out, ang1), p(r_out - c, ang1), c);
        b.line_to(p(r_in + c, ang1));
        b.arc_to(p(r_in, ang1), p(r_in, ang1 - d_in), c);
        for k in 1..=PASSOS {
            let u = k as f32 / PASSOS as f32;
            let a = (ang1 - d_in) + ((ang0 + d_in) - (ang1 - d_in)) * u;
            b.line_to(p(r_in, a));
        }
        b.arc_to(p(r_in, ang0), p(r_in + c, ang0), c);
        b.line_to(p(r_out - c, ang0));
        b.arc_to(p(r_out, ang0), p(r_out, ang0 + d_out), c);
        b.close();
    })
}

/// Arco luminoso ao longo da borda externa de um setor (para o brilho neon de aurora).
fn caminho_arco(centro: Point, raio: f32, ang0: f32, ang1: f32) -> Path {
    let p = |a: f32| Point::new(centro.x + a.cos() * raio, centro.y + a.sin() * raio);
    const PASSOS: usize = 22;
    Path::new(|b| {
        b.move_to(p(ang0));
        for k in 1..=PASSOS {
            let u = k as f32 / PASSOS as f32;
            b.line_to(p(ang0 + (ang1 - ang0) * u));
        }
    })
}

/// Ponto numa curva quadrática de Bézier (0..1).
fn bezier2(a: Point, ctrl: Point, b: Point, u: f32) -> Point {
    let inv = 1.0 - u;
    Point::new(
        inv * inv * a.x + 2.0 * inv * u * ctrl.x + u * u * b.x,
        inv * inv * a.y + 2.0 * inv * u * ctrl.y + u * u * b.y,
    )
}

/// Tangente unitária numa curva quadrática de Bézier (0..1).
fn bezier2_tangente(a: Point, ctrl: Point, b: Point, u: f32) -> Vector {
    let dx = 2.0 * (1.0 - u) * (ctrl.x - a.x) + 2.0 * u * (b.x - ctrl.x);
    let dy = 2.0 * (1.0 - u) * (ctrl.y - a.y) + 2.0 * u * (b.y - ctrl.y);
    let n = (dx * dx + dy * dy).sqrt().max(1e-4);
    Vector::new(dx / n, dy / n)
}

impl Palco {
    fn casas(&self, g: &Grafo, tamanho: Size) -> Vec<Point> {
        let n = g.nos.len();
        if n == 0 {
            return Vec::new();
        }
        let (c, rx, ry) = elipse(tamanho);
        let angulo = |p: Point| ((p.y - c.y) / ry).atan2((p.x - c.x) / rx);
        let mut ordem: Vec<(usize, f32)> = g
            .nos
            .iter()
            .enumerate()
            .map(|(i, no)| {
                let a = match self.nos.get(&no.id) {
                    Some(v) => angulo(v.pos),
                    None => normalizar(angulo_vaga(i, n)),
                };
                (i, a)
            })
            .collect();
        ordem.sort_by(|a, b| a.1.total_cmp(&b.1).then(a.0.cmp(&b.0)));
        let mut vagas: Vec<f32> = (0..n).map(|i| normalizar(angulo_vaga(i, n))).collect();
        vagas.sort_by(f32::total_cmp);
        let custo = |giro: usize| -> f32 {
            ordem
                .iter()
                .enumerate()
                .map(|(j, &(_, a))| normalizar(vagas[(j + giro) % n] - a).abs())
                .sum()
        };
        let giro = (0..n)
            .min_by(|&a, &b| custo(a).total_cmp(&custo(b)))
            .unwrap_or(0);
        let mut casas = vec![Point::ORIGIN; n];
        for (j, &(i, _)) in ordem.iter().enumerate() {
            casas[i] = ponto_da_elipse(tamanho, vagas[(j + giro) % n]);
        }
        casas
    }

    fn passo(
        &mut self,
        g: &Grafo,
        tamanho: Size,
        mouse: Option<Point>,
        radial_aberto: bool,
        arrasto: Option<(PeerId, Point)>,
        dt: f32,
    ) {
        if tamanho.width < 1.0 || tamanho.height < 1.0 {
            return;
        }
        let centro = Point::new(tamanho.width / 2.0, tamanho.height / 2.0);
        self.nos.retain(|id, _| g.nos.iter().any(|n| n.id == *id));
        for (no, casa) in g.nos.iter().zip(lugares(g.nos.len(), tamanho)) {
            self.nos
                .entry(no.id)
                .or_insert_with(|| NoVivo::novo(no.id, casa, centro));
        }
        let casas = self.casas(g, tamanho);

        // Animação do menu radial + destaque suave de cada setor.
        let alvo_radial = if radial_aberto { 1.0 } else { 0.0 };
        let foco_setor = if radial_aberto && self.radial_abertura > 0.25 {
            g.nos.iter().find(|n| n.voce).and_then(|eu| {
                let pos = self.nos.get(&eu.id)?.pos;
                let c = centro_radial(pos, tamanho);
                let m = mouse?;
                let d = m.distance(c);
                if !(RADIAL_IN - 6.0..=RADIAL_OUT + 14.0).contains(&d) {
                    return None;
                }
                let ang = (m.y - c.y).atan2(m.x - c.x);
                setores_radiais(c, self.radial_abertura)
                    .into_iter()
                    .enumerate()
                    .find_map(|(idx, (_, a0, a1, _, _))| angulo_no_arco(ang, a0, a1).then_some(idx))
            })
        } else {
            None
        };
        if g.reduzir {
            self.radial_abertura = alvo_radial;
            for (i, h) in self.radial_hover.iter_mut().enumerate() {
                *h = if foco_setor == Some(i) { 1.0 } else { 0.0 };
            }
            self.ondas.clear();
            self.formando.clear();
            self.dissolvendo.clear();
        } else {
            let dtc = dt.clamp(0.0, 0.1);
            let k = 1.0 - (-dtc * 14.0).exp();
            self.radial_abertura += (alvo_radial - self.radial_abertura) * k;
            if (self.radial_abertura - alvo_radial).abs() < 0.004 {
                self.radial_abertura = alvo_radial;
            }
            let kh = 1.0 - (-dtc * 16.0).exp();
            for (i, h) in self.radial_hover.iter_mut().enumerate() {
                let alvo = if foco_setor == Some(i) { 1.0 } else { 0.0 };
                *h += (alvo - *h) * kh;
            }
            for o in &mut self.ondas {
                o.idade += dtc;
            }
            self.ondas.retain(|o| o.idade < o.duracao);
            self.avancar_efeitos_sat(dtc);
        }

        let parado = g.reduzir;
        if parado {
            for (no, &casa) in g.nos.iter().zip(&casas) {
                let v = self.nos.get_mut(&no.id).expect("inserido acima");
                v.pos = casa;
                v.vel = Vector::new(0.0, 0.0);
                let k = no.telas.len();
                v.orbita = (casa.y - centro.y).atan2(casa.x - centro.x)
                    - (k.saturating_sub(1)) as f32 * espaco_sats(k) / 2.0;
                for gr in &mut v.graos {
                    gr.desvio = Vector::new(0.0, 0.0);
                    gr.vdesvio = Vector::new(0.0, 0.0);
                    gr.luz = 0.0;
                }
            }
            self.posicionar(g, dt, false);
            self.sincronizar_satelites(g, false);
            return;
        }

        let total = dt.clamp(0.0, 0.25);
        let n = ((total * 60.0).ceil() as usize).max(1);
        for _ in 0..n {
            self.avancar(
                g,
                tamanho,
                mouse,
                radial_aberto,
                arrasto,
                &casas,
                total / n as f32,
            );
        }
        self.posicionar(g, 0.0, true);
        self.sincronizar_satelites(g, true);
    }

    /// Detecta satélites novos (dispara coalescência de partículas) e removidos (dispara
    /// explosão e retorno das partículas ao anel do dono).
    fn sincronizar_satelites(&mut self, g: &Grafo, animar: bool) {
        let mut atuais: HashMap<ChaveSat, SatVisto> = HashMap::new();
        for no in &g.nos {
            let Some(v) = self.nos.get(&no.id) else {
                continue;
            };
            for (s, &(pos, _)) in no.telas.iter().zip(&v.sats) {
                atuais.insert(
                    ChaveSat::de(s),
                    SatVisto {
                        dono: no.id,
                        pos,
                        cor: no.cor,
                        camera: s.camera,
                    },
                );
            }
        }

        if self.iniciado && animar {
            // 1. Satélites que acabaram de nascer -> partículas se reorganizam e formam o nó
            for (&chave, &info) in &atuais {
                if !self.sats_vistos.contains_key(&chave) {
                    let semente = match chave {
                        ChaveSat::Proprio(cam) => 0xF00D_0001 ^ u64::from(cam),
                        ChaveSat::Remoto(id) => 0xF00D_1000 ^ u64::from(id),
                    };
                    let mut rng = Sorteio(semente ^ (self.t.to_bits() as u64));
                    let graos = (0..34)
                        .map(|i| {
                            let do_anel = i < 18;
                            let ang = rng.entre(0.0, TAU);
                            let dist = if do_anel {
                                ANEL + rng.entre(-5.0, 8.0)
                            } else {
                                rng.entre(38.0, 88.0)
                            };
                            GraoFormando {
                                offset: Vector::new(ang.cos() * dist, ang.sin() * dist),
                                do_anel,
                                swirl: rng.entre(1.1, 2.5) * if i % 2 == 0 { 1.0 } else { -1.0 },
                                atraso: rng.entre(0.0, 0.14),
                                tam: rng.entre(1.0, 2.3),
                                matiz: rng.entre(0.0, 0.4),
                            }
                        })
                        .collect();
                    self.formando.push(Formando {
                        chave,
                        dono: info.dono,
                        cor: info.cor,
                        idade: 0.0,
                        duracao: 0.78,
                        graos,
                        pulsou_ignicao: false,
                    });
                    if let Some(v) = self.nos.get_mut(&info.dono) {
                        v.pulsar(110.0);
                    }
                }
            }

            // 2. Satélites que sumiram -> explodem em partículas e voltam para o campo/anel
            for (&chave, &antigo) in &self.sats_vistos {
                if !atuais.contains_key(&chave) {
                    let semente = match chave {
                        ChaveSat::Proprio(cam) => 0xD155_0001 ^ u64::from(cam),
                        ChaveSat::Remoto(id) => 0xD155_1000 ^ u64::from(id),
                    };
                    let mut rng = Sorteio(semente ^ (self.t.to_bits() as u64));
                    let graos = (0..40)
                        .map(|i| {
                            let ang = TAU * (i as f32 + rng.entre(-0.35, 0.35)) / 40.0;
                            let r0 = rng.entre(2.0, RAIO_SAT);
                            let spd = rng.entre(75.0, 220.0);
                            let tang = Vector::new(-ang.sin(), ang.cos()) * rng.entre(-40.0, 40.0);
                            GraoDissolvendo {
                                pos: Point::new(
                                    antigo.pos.x + ang.cos() * r0,
                                    antigo.pos.y + ang.sin() * r0,
                                ),
                                vel: Vector::new(ang.cos() * spd, ang.sin() * spd) + tang,
                                tam: rng.entre(0.95, 2.35),
                                vida: rng.entre(0.68, 1.0),
                                volta_ao_dono: i % 5 != 0 && i % 5 != 3, // ~60% voltam ao anel
                                ang_retorno: rng.entre(0.0, TAU),
                                matiz: rng.entre(0.0, 0.45),
                            }
                        })
                        .collect();
                    self.dissolvendo.push(Dissolvendo {
                        dono: antigo.dono,
                        origem: antigo.pos,
                        cor: antigo.cor,
                        camera: antigo.camera,
                        idade: 0.0,
                        duracao: 0.96,
                        graos,
                        pulsou_retorno: false,
                    });
                    self.ondas.push(Onda {
                        centro: antigo.pos,
                        cor: antigo.cor,
                        idade: 0.0,
                        duracao: 0.55,
                        raio_max: 68.0,
                    });
                }
            }
        }

        self.sats_vistos = atuais;
        self.iniciado = true;

        // 3. Reações novas -> feixe de partículas até o satélite alvo ou explosão no nó
        for r in &g.reacoes {
            if r.id <= self.ultima_reacao_vista {
                continue;
            }
            self.ultima_reacao_vista = r.id;
            let origem = self
                .nos
                .get(&r.de)
                .map(|v| v.pos)
                .or_else(|| g.meu_no().and_then(|eu| self.nos.get(&eu.id).map(|v| v.pos)));
            let Some(origem) = origem else { continue };
            let destino = r.alvo.and_then(|em| {
                self.sats_vistos
                    .get(&ChaveSat::Remoto(em))
                    .map(|s| s.pos)
                    .or_else(|| {
                        // Reação para a própria tela/câmera
                        g.meu_no().and_then(|eu| {
                            eu.telas.iter().find(|s| s.emissor == em).and_then(|s| {
                                self.sats_vistos.get(&ChaveSat::de(s)).map(|sv| sv.pos)
                            })
                        })
                    })
            });
            if let Some(v) = self.nos.get_mut(&r.de) {
                v.pulsar(120.0);
            }
            self.ondas.push(Onda {
                centro: origem,
                cor: r.cor,
                idade: 0.0,
                duracao: 0.55,
                raio_max: 62.0,
            });
            self.feixes_reacao.push(FeixeReacao {
                origem,
                destino,
                cor: r.cor,
                tipo: r.tipo,
                idade: 0.0,
                duracao: if destino.is_some() { 1.05 } else { 0.9 },
                semente: r.id.wrapping_mul(0x9E37_79B9_7F4A_7C15),
                pulsou_chegada: false,
            });
        }

        // 4. Troca de tela a quente -> pulso duplo no satélite da sua tela
        if g.troca_tela.is_some() && g.troca_tela != self.ultima_troca_vista {
            self.ultima_troca_vista = g.troca_tela;
            if let Some(info) = self.sats_vistos.get(&ChaveSat::Proprio(false)).copied() {
                self.ondas.push(Onda {
                    centro: info.pos,
                    cor: tema::FOCO,
                    idade: 0.0,
                    duracao: 0.65,
                    raio_max: 72.0,
                });
                self.ondas.push(Onda {
                    centro: info.pos,
                    cor: info.cor,
                    idade: 0.0,
                    duracao: 0.45,
                    raio_max: 48.0,
                });
                if let Some(v) = self.nos.get_mut(&info.dono) {
                    v.pulsar(130.0);
                }
            }
        }
    }

    /// Avança a física das partículas de formação e explosão/dissolução dos satélites.
    fn avancar_efeitos_sat(&mut self, dt: f32) {
        // Formações (coalescência)
        let mut ondas_novas = Vec::new();
        for fm in &mut self.formando {
            fm.idade += dt;
            if !fm.pulsou_ignicao && fm.idade >= 0.36 {
                fm.pulsou_ignicao = true;
                if let Some(info) = self.sats_vistos.get(&fm.chave) {
                    ondas_novas.push(Onda {
                        centro: info.pos,
                        cor: fm.cor,
                        idade: 0.0,
                        duracao: 0.52,
                        raio_max: 56.0,
                    });
                }
            }
        }
        self.ondas.extend(ondas_novas);
        self.formando.retain(|fm| fm.idade < fm.duracao);

        // Dissoluções (explosão e retorno magnético ao anel)
        let mut pulsos_dono = Vec::new();
        for dis in &mut self.dissolvendo {
            dis.idade += dt;
            let u = (dis.idade / dis.duracao).clamp(0.0, 1.0);
            let pos_dono = self.nos.get(&dis.dono).map(|v| v.pos);
            let arrasto = (-dt * 3.8).exp();
            for gr in &mut dis.graos {
                gr.vel *= arrasto;
                if gr.volta_ao_dono && u > 0.22 {
                    if let Some(dono_pos) = pos_dono {
                        let alvo = Point::new(
                            dono_pos.x + gr.ang_retorno.cos() * ANEL,
                            dono_pos.y + gr.ang_retorno.sin() * ANEL,
                        );
                        let d = alvo - gr.pos;
                        let forca = ((u - 0.22) / 0.78).powi(2) * 18.0;
                        gr.vel += d * (forca * dt);
                    }
                }
                gr.pos += gr.vel * dt;
            }
            if !dis.pulsou_retorno && u > 0.74 {
                dis.pulsou_retorno = true;
                pulsos_dono.push(dis.dono);
            }
        }
        for dono in pulsos_dono {
            if let Some(v) = self.nos.get_mut(&dono) {
                v.pulsar(-65.0);
            }
        }
        self.dissolvendo.retain(|dis| dis.idade < dis.duracao);

        // Feixes de reação
        let mut ondas_chegada = Vec::new();
        for fx in &mut self.feixes_reacao {
            fx.idade += dt;
            if !fx.pulsou_chegada && fx.idade >= fx.duracao * 0.68 {
                fx.pulsou_chegada = true;
                if let Some(dest) = fx.destino {
                    ondas_chegada.push(Onda {
                        centro: dest,
                        cor: fx.cor,
                        idade: 0.0,
                        duracao: 0.52,
                        raio_max: 58.0,
                    });
                }
            }
        }
        self.ondas.extend(ondas_chegada);
        self.feixes_reacao.retain(|fx| fx.idade < fx.duracao);
    }

    /// Progresso da formação de um satélite (None = já formado; Some(0..1) = materializando).
    fn progresso_formacao(&self, chave: ChaveSat) -> Option<f32> {
        self.formando
            .iter()
            .find(|fm| fm.chave == chave)
            .map(|fm| (fm.idade / fm.duracao).clamp(0.0, 1.0))
    }

    #[allow(clippy::too_many_arguments)]
    fn avancar(
        &mut self,
        g: &Grafo,
        tamanho: Size,
        mouse: Option<Point>,
        radial_aberto: bool,
        arrasto: Option<(PeerId, Point)>,
        casas: &[Point],
        dt: f32,
    ) {
        self.t += dt;
        let t = self.t;
        let amplitude = (tamanho.width.min(tamanho.height) * 0.075).clamp(18.0, 52.0);

        self.posicionar(g, dt, true);

        let corpos: Vec<(PeerId, Vec<(Point, f32)>)> = g
            .nos
            .iter()
            .map(|no| {
                let v = &self.nos[&no.id];
                let raio_no = if no.voce && radial_aberto {
                    RADIAL_OUT + 12.0
                } else {
                    CORPO_NO
                };
                let mut c = vec![(v.pos, raio_no), (v.nome.0, v.nome.1.max(10.0) + 2.0)];
                c.extend(v.sats.iter().map(|&(p, _)| (p, CORPO_SAT)));
                (no.id, c)
            })
            .collect();

        for (no, &casa) in g.nos.iter().zip(casas) {
            let v = self.nos.get_mut(&no.id).expect("inserido acima");
            let pos_antes = v.pos;
            let puxando = arrasto.filter(|(id, _)| *id == no.id).map(|(_, p)| p);
            let menu_aqui = no.voce && radial_aberto && puxando.is_none();
            let perto = menu_aqui
                || puxando.is_some()
                || mouse.is_some_and(|m| {
                    m.distance(v.pos) < CORPO_NO + 8.0
                        || v.sats.iter().any(|&(p, _)| m.distance(p) < RAIO_SAT + 12.0)
                });
            let alvo_segura = if perto { 1.0 } else { 0.0 };
            v.segura += (alvo_segura - v.segura) * (1.0 - (-dt * 7.0).exp());

            // 1. Arrasto fluido com mola e inércia de arremesso
            if let Some(alvo_drag) = puxando {
                let (mx, my) = (
                    CORPO_NO.min(tamanho.width / 2.0),
                    CORPO_NO.min(tamanho.height / 2.0),
                );
                let alvo = Point::new(
                    alvo_drag.x.clamp(mx, tamanho.width - mx),
                    alvo_drag.y.clamp(my, tamanho.height - my),
                );
                let a = (alvo - v.pos) * 180.0 - v.vel * 16.0;
                v.vel += a * dt;
                let spd = (v.vel.x * v.vel.x + v.vel.y * v.vel.y).sqrt();
                if spd > 1100.0 {
                    v.vel *= 1100.0 / spd;
                }
                v.pos += v.vel * dt;
                v.pos.x = v.pos.x.clamp(mx, tamanho.width - mx);
                v.pos.y = v.pos.y.clamp(my, tamanho.height - my);
            } else if menu_aqui {
                // 2. Menu radial aberto: acomoda suavemente dentro da tela
                let alvo = centro_radial(v.pos, tamanho);
                let a = (alvo - v.pos) * 18.0 - v.vel * 10.0;
                v.vel += a * dt;
                v.pos += v.vel * dt;
            } else {
                // 3. Passeio livre com colisões e retorno elástico após arremesso
                let f = v.fases;
                let passeio = Vector::new(
                    (t * 0.13 + f[0]).sin() * amplitude + (t * 0.05 + f[1]).sin() * amplitude * 0.5,
                    (t * 0.11 + f[2]).cos() * amplitude * 0.8
                        + (t * 0.045 + f[3]).cos() * amplitude * 0.4,
                );
                let (ce, rx, ry) = elipse(tamanho);
                let ang_no = ((v.pos.y - ce.y) / ry).atan2((v.pos.x - ce.x) / rx);
                let ang_casa = ((casa.y - ce.y) / ry).atan2((casa.x - ce.x) / rx);
                let falta = normalizar(ang_casa - ang_no);
                let rumo = if falta.abs() > 0.7 {
                    ponto_da_elipse(tamanho, ang_no + falta.clamp(-0.7, 0.7))
                } else {
                    casa
                };
                let alvo = rumo + passeio;
                let mut a = (alvo - v.pos) * 1.1;

                let meus: Vec<(Point, f32)> = corpos
                    .iter()
                    .find(|(id, _)| *id == no.id)
                    .map(|(_, c)| c.clone())
                    .unwrap_or_default();
                let mola = alvo - v.pos;
                for (j, &(p, r)) in meus.iter().enumerate() {
                    for (id, outros) in &corpos {
                        if *id == no.id {
                            continue;
                        }
                        for &(q, rq) in outros {
                            let d = p - q;
                            let dist = (d.x * d.x + d.y * d.y).sqrt();
                            let minimo = r + rq + 10.0;
                            if dist < minimo {
                                let dir = if dist < 1e-3 {
                                    Vector::new(if no.id > *id { 1.0 } else { -1.0 }, 0.0)
                                } else {
                                    d * (1.0 / dist)
                                };
                                a += dir * ((minimo - dist) * 7.0);
                            }
                        }
                    }
                    let fm = empurrao_mensagem(p, r, tamanho);
                    if j == 0 && fm != Vector::new(0.0, 0.0) {
                        let m = (fm.x * fm.x + fm.y * fm.y).sqrt();
                        let tangente = Vector::new(-fm.y / m, fm.x / m);
                        let lado = tangente.x * mola.x + tangente.y * mola.y;
                        let lado = if lado.abs() > 1.0 {
                            lado.signum()
                        } else if no.id % 2 == 0 {
                            1.0
                        } else {
                            -1.0
                        };
                        a += tangente * (lado * m * 0.8);
                    }
                    a = a + fm + empurrao_bordas(p, r, tamanho);
                }

                // Se foi arremessado rápido, deixa deslizar fluido antes de amortecer
                let vel_atual = (v.vel.x * v.vel.x + v.vel.y * v.vel.y).sqrt();
                let freio = if vel_atual > 90.0 {
                    2.4
                } else {
                    1.9 + 14.0 * v.segura
                };
                a = a * (1.0 - v.segura) - v.vel * freio;
                v.vel += a * dt;
                let vel = (v.vel.x * v.vel.x + v.vel.y * v.vel.y).sqrt();
                if vel > 520.0 {
                    v.vel *= 520.0 / vel;
                }
                v.pos += v.vel * dt;
                let (mx, my) = (
                    CORPO_NO.min(tamanho.width / 2.0),
                    CORPO_NO.min(tamanho.height / 2.0),
                );
                // Quique elástico suave nas bordas ao arremessar
                if v.pos.x < mx {
                    v.pos.x = mx;
                    v.vel.x = v.vel.x.abs() * 0.55;
                } else if v.pos.x > tamanho.width - mx {
                    v.pos.x = tamanho.width - mx;
                    v.vel.x = -v.vel.x.abs() * 0.55;
                }
                if v.pos.y < my {
                    v.pos.y = my;
                    v.vel.y = v.vel.y.abs() * 0.55;
                } else if v.pos.y > tamanho.height - my {
                    v.pos.y = tamanho.height - my;
                    v.vel.y = -v.vel.y.abs() * 0.55;
                }
            }

            v.orbita += v.sentido * GIRO_ORBITA * dt * (1.0 - v.segura);

            // Inércia real das partículas quando o nó se move: cada grão "fica para trás" no
            // espaço do mundo (`desvio -= delta_pos`) e volta pela própria mola (`rigidez` /
            // `amort` diferentes por grão) com uma leve turbulência lateral — o anel se
            // desfaz organicamente em cauda de poeira estelar e se recompõe ao parar!
            let delta_pos = v.pos - pos_antes;
            let spd_no = (v.vel.x * v.vel.x + v.vel.y * v.vel.y).sqrt();
            // No passeio calmo o anel fica inteiro; ao arrastar ou arremessar (`spd > 22`),
            // cada grão fica para trás conforme sua própria rigidez/amortecimento.
            let fator_inercia = if puxando.is_some() {
                1.0
            } else {
                ((spd_no - 22.0) / 80.0).clamp(0.0, 1.0)
            };
            let dir_perp = if spd_no > 10.0 {
                Vector::new(-v.vel.y / spd_no, v.vel.x / spd_no)
            } else {
                Vector::new(0.0, 0.0)
            };
            let turb_forca = ((spd_no - 35.0) / 240.0).clamp(0.0, 1.0);

            // Anel de partículas: fica bem acomodado no olho interno do astrolábio radial
            // (sem colidir com os setores) e acende na direção do setor sob o cursor.
            let expansao = if no.voce {
                1.0 + 0.06 * self.radial_abertura
            } else {
                1.0
            };
            let ang_hover = if no.voce && radial_aberto {
                mouse.map(|m| (m.y - v.pos.y).atan2(m.x - v.pos.x))
            } else {
                None
            };
            for gr in &mut v.graos {
                // Inércia real: ao arrastar/arremessar, cada grão fica para trás no mundo
                gr.desvio -= delta_pos * fator_inercia;
                gr.ang += gr.giro * dt * (1.0 - 0.55 * v.segura);
                let r = (gr.raio * expansao) + 1.6 * (t * 0.8 + gr.fase).sin();
                let local = Vector::new(gr.ang.cos() * r, gr.ang.sin() * r);
                let mundo = v.pos + local + gr.desvio;
                // Mola individual + leve onda transversal na esteira do movimento
                let onda_esteira = (t * 5.2 + gr.fase * 2.3).sin() * turb_forca * 190.0;
                let mut ac =
                    gr.desvio * -gr.rigidez - gr.vdesvio * gr.amort + dir_perp * onda_esteira;
                let mut luz = if no.voce {
                    0.20 * self.radial_abertura
                } else {
                    0.0
                };
                if turb_forca > 0.05 {
                    luz = luz.max(0.55 * turb_forca);
                }
                // Atração magnética sutil das partículas do anel para o setor focado
                if let Some(ah) = ang_hover {
                    let diff = normalizar(gr.ang - ah).abs();
                    if diff < 0.72 {
                        let s = 1.0 - diff / 0.72;
                        let dir_fora = Vector::new(gr.ang.cos(), gr.ang.sin());
                        ac += dir_fora * (s * s * 220.0);
                        luz = luz.max(0.45 + 0.55 * s);
                    }
                }
                if let Some(m) = mouse {
                    if puxando.is_none() {
                        let d = mundo - m;
                        let dist = (d.x * d.x + d.y * d.y).sqrt();
                        if dist < RAIO_MOUSE && dist > 0.1 {
                            let s = 1.0 - dist / RAIO_MOUSE;
                            ac += d * (s * s * 2400.0 / dist);
                            luz = luz.max(s);
                        }
                    }
                }
                gr.vdesvio += ac * dt;
                gr.desvio += gr.vdesvio * dt;
                let n = (gr.desvio.x * gr.desvio.x + gr.desvio.y * gr.desvio.y).sqrt();
                if n > 140.0 {
                    gr.desvio *= 140.0 / n;
                }
                gr.luz += (luz - gr.luz) * (1.0 - (-dt * 8.0).exp());
            }
        }
        self.posicionar(g, 0.0, true);
    }

    fn posicionar(&mut self, g: &Grafo, dt: f32, suave: bool) {
        let agora = Instant::now();
        let e_rad = movimento::sai(self.radial_abertura);
        let passo_rad = TAU / ITENS_RADIAIS.len() as f32;
        let ang_setor_tela = -PI / 2.0 - passo_rad * 0.5; // -126° (acima-esquerda, junto ao setor Tela)
        let ang_setor_cam = -PI / 2.0 + passo_rad * 0.5; // -54° (acima-direita, junto ao setor Câmera)

        for no in &g.nos {
            let Some(v) = self.nos.get_mut(&no.id) else {
                continue;
            };
            let k = no.telas.len();
            let espaco = espaco_sats(k);
            // Com o menu radial aberto no seu nó, "sua tela" se alinha certinho do lado de
            // fora do setor Tela e "sua câm" do lado de fora do setor Câmera — sem linhas
            // cruzando por cima dos outros botões.
            let orbita_r = if no.voce {
                ORBITA + (RADIAL_OUT + 42.0 - ORBITA) * e_rad
            } else {
                ORBITA
            };
            let alvos: Vec<(Point, f32)> = no
                .telas
                .iter()
                .enumerate()
                .map(|(j, s)| {
                    let a_orb = v.orbita + j as f32 * espaco;
                    let a = if no.voce && e_rad > 0.001 {
                        let alvo = if s.camera {
                            ang_setor_cam
                        } else {
                            ang_setor_tela
                        };
                        a_orb + normalizar(alvo - a_orb) * e_rad
                    } else {
                        a_orb
                    };
                    let brota = movimento::progresso(s.nasceu, agora, 0.5, g.reduzir);
                    let r = orbita_r * (0.6 + 0.4 * brota);
                    (
                        Point::new(v.pos.x + a.cos() * r, v.pos.y + a.sin() * r),
                        brota,
                    )
                })
                .collect();
            if v.sats.len() != alvos.len() || v.vel_sats.len() != alvos.len() {
                v.sats = alvos;
                v.vel_sats = vec![Vector::new(0.0, 0.0); v.sats.len()];
            } else if suave && dt > 0.0 {
                // Cada satélite tem sua própria mola. Isso dá elasticidade aos grafos
                // ligados ao nó principal quando ele é arrastado ou quando o radial abre.
                let passo = dt.clamp(0.0, 0.1);
                for (i, (alvo, brota)) in alvos.into_iter().enumerate() {
                    let (pos, _) = &mut v.sats[i];
                    let vel = &mut v.vel_sats[i];
                    let aceleracao = (alvo - *pos) * 72.0 - *vel * 15.5;
                    *vel += aceleracao * passo;
                    *pos += *vel * passo;
                    if pos.distance(alvo) < 0.08 && vel.x.abs() + vel.y.abs() < 0.3 {
                        *pos = alvo;
                        *vel = Vector::new(0.0, 0.0);
                    }
                    v.sats[i].1 = brota;
                }
            } else {
                v.sats = alvos;
                v.vel_sats.fill(Vector::new(0.0, 0.0));
            }
            let alvo = if k == 0 {
                PI / 2.0
            } else {
                v.orbita + (k - 1) as f32 * espaco / 2.0 + PI
            };
            if suave {
                let mut d = (alvo - v.ang_nome) % TAU;
                if d > PI {
                    d -= TAU;
                } else if d < -PI {
                    d += TAU;
                }
                v.ang_nome += d * (1.0 - (-dt * 3.0).exp());
            } else {
                v.ang_nome = alvo;
            }
            let meia = texto_nome(no).chars().count() as f32 * NOME_LETRA / 2.0;
            let dir = Vector::new(v.ang_nome.cos(), v.ang_nome.sin());
            let c = v.pos + dir * NOME_DIST + Vector::new(dir.x * meia, dir.y * NOME_ALTURA / 2.0);
            v.nome = (c, meia);
        }
    }
}

/// Um nó como é desenhado: centro (com a subida da chegada), satélites e "chega" (0..1).
type Vivo<'a> = (Point, &'a [(Point, f32)], f32);

fn texto_nome(no: &No) -> String {
    if no.voce {
        format!("{} (você)", no.nome)
    } else {
        no.nome.clone()
    }
}

// ---------------------------------------------------------------- widget

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Foco {
    Satelite(PeerId),
    MeuNo,
    OutroNo(PeerId),
    Petala(ItemRadial),
}

/// Estado de um nó sendo arrastado fluidamente com o mouse.
#[derive(Debug, Clone, Copy)]
struct Arrasto {
    id: PeerId,
    eh_meu: bool,
    inicio: Point,
    deslocamento: Vector,
    alvo: Point,
    moveu: bool,
}

#[derive(Default)]
pub struct Estado {
    cursor: Option<Point>,
    palco: Palco,
    /// Menu radial aberto em volta do seu nó.
    radial_aberto: bool,
    arrasto: Option<Arrasto>,
    foco: Option<Foco>,
    mensagem: Cache,
    chave_mensagem: RefCell<Option<(String, String, u32, u32)>>,
}

impl Grafo {
    fn meu_no(&self) -> Option<&No> {
        self.nos.iter().find(|n| n.voce)
    }

    fn pos_meu_no(&self, estado: &Estado, tamanho: Size) -> Option<Point> {
        let eu = self.meu_no()?;
        estado
            .palco
            .nos
            .get(&eu.id)
            .map(|v| v.pos)
            .or_else(|| lugares(self.nos.len(), tamanho).next())
    }

    fn petala_em(&self, estado: &Estado, tamanho: Size, p: Point) -> Option<(ItemRadial, Point)> {
        if !estado.radial_aberto || estado.palco.radial_abertura < 0.25 {
            return None;
        }
        let pos = self.pos_meu_no(estado, tamanho)?;
        let c = centro_radial(pos, tamanho);
        let d = p.distance(c);
        if !(RADIAL_IN - 4.0..=RADIAL_OUT + 14.0).contains(&d) {
            return None;
        }
        let ang = (p.y - c.y).atan2(p.x - c.x);
        for (item, ang0, ang1, pt, e) in setores_radiais(c, estado.palco.radial_abertura) {
            if e > 0.3 && angulo_no_arco(ang, ang0, ang1) {
                return Some((item, pt));
            }
        }
        None
    }

    fn satelite_em<'a>(&'a self, estado: &Estado, p: Point) -> Option<&'a Satelite> {
        for no in &self.nos {
            let Some(v) = estado.palco.nos.get(&no.id) else {
                continue;
            };
            for (s, &(c, _)) in no.telas.iter().zip(&v.sats) {
                if c.distance(p) <= RAIO_SAT + 6.0 {
                    return Some(s);
                }
            }
        }
        None
    }

    fn no_em(&self, estado: &Estado, tamanho: Size, p: Point) -> Option<(PeerId, bool, Point)> {
        let casas: Vec<Point> = lugares(self.nos.len(), tamanho).collect();
        for (no, casa) in self.nos.iter().zip(casas) {
            let pos = estado.palco.nos.get(&no.id).map(|v| v.pos).unwrap_or(casa);
            if pos.distance(p) <= RAIO_NO + 8.0 {
                return Some((no.id, no.voce, pos));
            }
        }
        None
    }

    fn foco_em(&self, estado: &Estado, tamanho: Size, p: Point) -> Option<Foco> {
        if let Some((item, _)) = self.petala_em(estado, tamanho, p) {
            return Some(Foco::Petala(item));
        }
        if let Some((id, voce, _)) = self.no_em(estado, tamanho, p) {
            return Some(if voce { Foco::MeuNo } else { Foco::OutroNo(id) });
        }
        if let Some(s) = self.satelite_em(estado, p) {
            return Some(Foco::Satelite(s.emissor));
        }
        None
    }

    fn petala_habilitada(&self, item: ItemRadial) -> bool {
        match item {
            ItemRadial::Tela | ItemRadial::Camera => self.radial.pode_transmitir,
            ItemRadial::Som | ItemRadial::Ajustes | ItemRadial::Convidar => true,
        }
    }

    fn desenhar_mensagem(&self, f: &mut Frame, tamanho: Size, chega: f32) {
        let dx = -8.0 * (1.0 - chega);
        let meio = Point::new(tamanho.width / 2.0 + dx, tamanho.height / 2.0 - 16.0);
        // Véu escuro contínuo (28 camadas finas em curva gaussiana, em cache): sem degraus
        // nem anéis visíveis, garantindo leitura confortável por cima das partículas.
        const CAMADAS: usize = 28;
        for k in 0..CAMADAS {
            let u = k as f32 / (CAMADAS - 1) as f32;
            let e = 0.65 + u * 1.45;
            // Peso mais alto no núcleo e suave até zero na borda
            let peso = (1.0 - u) * (1.0 - u);
            let alfa = (0.015 + 0.048 * peso) * chega;
            f.fill(
                &Path::new(|b| {
                    b.ellipse(canvas::path::arc::Elliptical {
                        center: Point::new(tamanho.width / 2.0, meio.y + 4.0),
                        radii: Vector::new(220.0 * e, 36.0 * e),
                        rotation: iced::Radians(0.0),
                        start_angle: iced::Radians(0.0),
                        end_angle: iced::Radians(TAU),
                    })
                }),
                tema::alfa(tema::CHAO, alfa),
            );
        }
        f.fill_text(Text {
            content: self.titulo.clone(),
            position: meio,
            color: tema::alfa(tema::GEADA, chega),
            size: 22.0.into(),
            font: tema::FONTE_600,
            align_x: text::Alignment::Center,
            align_y: alignment::Vertical::Bottom,
            ..Text::default()
        });
        f.fill_text(Text {
            content: self.subtitulo.clone(),
            position: Point::new(meio.x, meio.y + 8.0),
            color: tema::alfa(tema::APAGADO, chega),
            size: 14.5.into(),
            font: tema::FONTE,
            align_x: text::Alignment::Center,
            align_y: alignment::Vertical::Top,
            max_width: 560.0,
            ..Text::default()
        });
    }
}

impl<M: From<Acao>> canvas::Program<M> for Grafo {
    type State = Estado;

    fn update(
        &self,
        estado: &mut Estado,
        evento: &Event,
        limites: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<M>> {
        let tamanho = limites.size();
        match evento {
            Event::Keyboard(iced::keyboard::Event::KeyPressed {
                key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
                ..
            }) if estado.radial_aberto => {
                estado.radial_aberto = false;
                if let Some(eu) = self.meu_no() {
                    if let Some(v) = estado.palco.nos.get_mut(&eu.id) {
                        v.pulsar(-90.0);
                    }
                }
                Some(canvas::Action::request_redraw())
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                estado.cursor = cursor.position_in(limites);
                if let (Some(p), Some(arr)) = (estado.cursor, estado.arrasto.as_mut()) {
                    arr.alvo = p + arr.deslocamento;
                    if !arr.moveu && p.distance(arr.inicio) > 6.0 {
                        arr.moveu = true;
                        estado.radial_aberto = false;
                    }
                    return Some(canvas::Action::request_redraw());
                }
                let foco = estado.cursor.and_then(|p| self.foco_em(estado, tamanho, p));
                if foco != estado.foco {
                    estado.foco = foco;
                    return Some(canvas::Action::request_redraw());
                }
                None
            }
            Event::Mouse(mouse::Event::CursorLeft) => {
                estado.cursor = None;
                estado.arrasto = None;
                if estado.foco.is_some() {
                    estado.foco = None;
                    return Some(canvas::Action::request_redraw());
                }
                None
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let p = cursor.position_in(limites)?;
                // 1. Pétala do menu radial (sem and_capture para a onda de clique da GPU
                // também reagir às interações no menu!)
                if let Some((item, pt)) = self.petala_em(estado, tamanho, p) {
                    if !self.petala_habilitada(item) {
                        return Some(canvas::Action::request_redraw());
                    }
                    let cor = cor_petala(item, &self.radial);
                    estado.palco.ondas.push(Onda {
                        centro: pt,
                        cor,
                        idade: 0.0,
                        duracao: 0.55,
                        raio_max: 58.0,
                    });
                    let acao = match item {
                        ItemRadial::Tela => {
                            estado.radial_aberto = false;
                            Acao::AlternarCompartilhar(Fonte::Tela)
                        }
                        ItemRadial::Camera => {
                            estado.radial_aberto = false;
                            Acao::AlternarCompartilhar(Fonte::Camera)
                        }
                        ItemRadial::Som => Acao::Silenciar,
                        ItemRadial::Ajustes => {
                            estado.radial_aberto = false;
                            Acao::Ajustes
                        }
                        ItemRadial::Convidar => Acao::Convidar,
                    };
                    return Some(canvas::Action::publish(M::from(acao)));
                }
                // 2. Qualquer nó: começa arrasto fluido (e, se for clique curto no seu nó,
                // soltar abre/fecha o menu radial com onda nas partículas de GPU e no anel)
                if let Some((id, eh_meu, pos)) = self.no_em(estado, tamanho, p) {
                    estado.arrasto = Some(Arrasto {
                        id,
                        eh_meu,
                        inicio: p,
                        deslocamento: pos - p,
                        alvo: pos,
                        moveu: false,
                    });
                    if let Some(v) = estado.palco.nos.get_mut(&id) {
                        v.pulsar(95.0);
                    }
                    return Some(canvas::Action::request_redraw());
                }
                // 3. Satélite (tela ou câmera)
                if let Some(s) = self.satelite_em(estado, p) {
                    estado.radial_aberto = false;
                    let fonte = if s.camera { Fonte::Camera } else { Fonte::Tela };
                    let acao = if s.sua {
                        Acao::AlternarPropria(fonte)
                    } else {
                        Acao::Assistir(s.emissor)
                    };
                    estado.palco.ondas.push(Onda {
                        centro: p,
                        cor: tema::FOCO,
                        idade: 0.0,
                        duracao: 0.6,
                        raio_max: 64.0,
                    });
                    return Some(canvas::Action::publish(M::from(acao)));
                }
                // 4. Clique no vazio fecha o menu radial
                if estado.radial_aberto {
                    estado.radial_aberto = false;
                    return Some(canvas::Action::request_redraw());
                }
                None
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if let Some(arr) = estado.arrasto.take() {
                    if !arr.moveu && arr.eh_meu {
                        // Clique rápido no seu nó -> abre/fecha o menu radial com pulso forte
                        estado.radial_aberto = !estado.radial_aberto;
                        if let Some(eu) = self.meu_no() {
                            let cor = eu.cor;
                            if let Some(v) = estado.palco.nos.get_mut(&eu.id) {
                                v.pulsar(if estado.radial_aberto { 215.0 } else { -135.0 });
                                estado.palco.ondas.push(Onda {
                                    centro: v.pos,
                                    cor,
                                    idade: 0.0,
                                    duracao: 0.65,
                                    raio_max: if estado.radial_aberto {
                                        RADIAL_OUT + 28.0
                                    } else {
                                        72.0
                                    },
                                });
                            }
                        }
                    } else if arr.moveu {
                        // Soltou depois de arrastar: leve pulso nas partículas ao arremessar
                        if let Some(v) = estado.palco.nos.get_mut(&arr.id) {
                            v.pulsar(60.0);
                        }
                    }
                    return Some(canvas::Action::request_redraw());
                }
                None
            }
            Event::Window(iced::window::Event::RedrawRequested(agora)) => {
                let dt = match estado.palco.ultimo {
                    Some(u) if !self.pausado => agora.saturating_duration_since(u).as_secs_f32(),
                    _ => 0.0,
                };
                estado.palco.ultimo = Some(*agora);
                let mouse = estado.cursor;
                let arrasto_ativo = estado.arrasto.filter(|a| a.moveu).map(|a| (a.id, a.alvo));
                estado.palco.passo(
                    self,
                    tamanho,
                    mouse,
                    estado.radial_aberto,
                    arrasto_ativo,
                    dt,
                );
                estado.foco = mouse.and_then(|p| self.foco_em(estado, tamanho, p));
                if self.reduzir || self.pausado || self.nos.is_empty() {
                    return None;
                }
                // Arrastando, no ritmo do monitor (o nó gruda no cursor); senão, no limite
                // pedido (60 fps parado, 30 fps no ar para deixar a GPU ao codificador).
                Some(if estado.arrasto.is_some() {
                    canvas::Action::request_redraw()
                } else {
                    canvas::Action::request_redraw_at(
                        *agora + crate::particulas::ate_o_proximo(self.fps),
                    )
                })
            }
            _ => None,
        }
    }

    fn mouse_interaction(
        &self,
        estado: &Estado,
        limites: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if estado.arrasto.is_some_and(|a| a.moveu) {
            return mouse::Interaction::Grabbing;
        }
        match cursor
            .position_in(limites)
            .and_then(|p| self.foco_em(estado, limites.size(), p))
        {
            Some(Foco::Petala(item)) if !self.petala_habilitada(item) => {
                mouse::Interaction::NotAllowed
            }
            Some(Foco::OutroNo(_)) => mouse::Interaction::Grab,
            Some(Foco::MeuNo) => mouse::Interaction::Pointer,
            Some(_) => mouse::Interaction::Pointer,
            None => mouse::Interaction::None,
        }
    }

    fn draw(
        &self,
        estado: &Estado,
        renderer: &Renderer,
        _: &Theme,
        limites: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<Geometry> {
        let agora = Instant::now();
        let tamanho = limites.size();
        let palco = &estado.palco;
        let t = palco.t;

        // Mensagem central (em cache quando parada).
        let chega_msg = movimento::progresso(self.mensagem_desde, agora, 0.5, self.reduzir);
        let mensagem = if chega_msg < 1.0 {
            estado.mensagem.clear();
            let mut f = Frame::new(renderer, tamanho);
            self.desenhar_mensagem(&mut f, tamanho, chega_msg);
            f.into_geometry()
        } else {
            let chave = (
                self.titulo.clone(),
                self.subtitulo.clone(),
                tamanho.width as u32,
                tamanho.height as u32,
            );
            let mut atual = estado.chave_mensagem.borrow_mut();
            if atual.as_ref() != Some(&chave) {
                estado.mensagem.clear();
                *atual = Some(chave);
            }
            estado.mensagem.draw(renderer, tamanho, |f| {
                self.desenhar_mensagem(f, tamanho, 1.0);
            })
        };

        let mut f = Frame::new(renderer, tamanho);
        let casas: Vec<Point> = lugares(self.nos.len(), tamanho).collect();
        let vivos: Vec<Vivo<'_>> = self
            .nos
            .iter()
            .zip(&casas)
            .map(|(no, &casa)| {
                let chega = movimento::progresso(no.chegou, agora, 0.5, self.reduzir);
                let sobe = Vector::new(0.0, 10.0 * (1.0 - chega));
                match palco.nos.get(&no.id) {
                    Some(v) => (v.pos + sobe, v.sats.as_slice(), chega),
                    None => (casa + sobe, &[][..], chega),
                }
            })
            .collect();

        // Índice do seu nó (para pontes sutis de partículas quando você assiste outra live).
        let idx_eu = self.nos.iter().position(|n| n.voce);
        let centro = Point::new(tamanho.width / 2.0, tamanho.height / 2.0);

        // 1. Pontes sutis de partículas: ligam transmissões assistidas aos espectadores.
        for (no, &(_, sats, chega)) in self.nos.iter().zip(&vivos) {
            for (s, &(c, brota)) in no.telas.iter().zip(sats) {
                // Quem está assistindo a sua tela (ou outro par conhecido)
                for &i in &s.vendo {
                    let Some(&(alvo, _, _)) = vivos.get(i) else {
                        continue;
                    };
                    let cor_alvo = self.nos.get(i).map(|n| n.cor).unwrap_or(no.cor);
                    ponte_particulas(
                        &mut f,
                        c,
                        alvo,
                        centro,
                        no.cor,
                        cor_alvo,
                        brota * chega,
                        t,
                        u64::from(s.emissor) ^ (i as u64 * 97),
                        self.reduzir,
                    );
                }
                // Você está assistindo a esta transmissão remota (no palco ou em janela solta)
                if s.assistindo && !s.sua {
                    if let Some(i_eu) = idx_eu {
                        if !s.vendo.contains(&i_eu) {
                            if let Some(&(alvo, _, chega_eu)) = vivos.get(i_eu) {
                                let cor_eu = self.nos[i_eu].cor;
                                ponte_particulas(
                                    &mut f,
                                    c,
                                    alvo,
                                    centro,
                                    no.cor,
                                    cor_eu,
                                    brota * chega * chega_eu,
                                    t,
                                    u64::from(s.emissor) ^ 0x51A7,
                                    self.reduzir,
                                );
                            }
                        }
                    }
                }
            }
        }

        // 2. Ondas suaves de interação
        for o in &palco.ondas {
            let u = (o.idade / o.duracao).clamp(0.0, 1.0);
            let e = movimento::sai(u);
            let r = 16.0 + (o.raio_max - 16.0) * e;
            let a = (1.0 - u) * (1.0 - u) * 0.45;
            f.stroke(
                &Path::circle(o.centro, r),
                Stroke::default()
                    .with_color(tema::alfa(o.cor, a))
                    .with_width(1.6 * (1.0 - 0.5 * u)),
            );
        }

        // 3. Nós, anéis de partículas e satélites (telas e câmeras)
        let foco = estado.foco;
        for (no, &(centro_no, sats, chega)) in self.nos.iter().zip(&vivos) {
            let vivo = palco.nos.get(&no.id);

            // Arestas até as telas/câmeras com partículas sutis correndo pelo elo.
            // Com o menu radial aberto no seu nó, o elo parte da borda externa do radial
            // (direto do setor Tela / Câmera até o satélite), sem cortar por cima do vidro.
            let raio_elo = if no.voce {
                (RAIO_NO + 3.0)
                    + ((RADIAL_OUT + 4.0) - (RAIO_NO + 3.0)) * movimento::sai(palco.radial_abertura)
            } else {
                RAIO_NO + 3.0
            };
            for (j, &(c, brota)) in sats.iter().enumerate() {
                let d = c - centro_no;
                let n = (d.x * d.x + d.y * d.y).sqrt().max(1.0);
                let u = Vector::new(d.x / n, d.y / n);
                let ini = centro_no + u * raio_elo;
                let fim = c - u * (RAIO_SAT + 2.0);
                if ini.distance(fim) > 4.0 {
                    corrente(
                        &mut f,
                        [ini, ini + (fim - ini) * 0.5, fim],
                        [no.cor, no.cor],
                        (3.0, 0.22),
                        brota * chega,
                        t,
                        u64::from(no.id) ^ (j as u64 * 131),
                        self.reduzir,
                    );
                }
            }

            // O anel de grãos (pulsa sutilmente com o som transmitido)
            if let Some(v) = vivo {
                let som_no = no.telas.iter().map(|s| s.vu).fold(0.0f32, f32::max);
                let escala_anel = (if no.voce {
                    1.0 + 0.06 * palco.radial_abertura
                } else {
                    1.0
                }) + 0.065 * som_no.clamp(0.0, 1.0);
                anel(
                    &mut f,
                    centro_no,
                    v,
                    no.cor,
                    chega,
                    t,
                    self.reduzir,
                    escala_anel,
                );
            }

            // A pessoa
            let meu_foco = no.voce && (foco == Some(Foco::MeuNo) || estado.radial_aberto);
            let r = RAIO_NO * if meu_foco { 1.08 } else { 1.0 };
            f.fill(
                &Path::circle(centro_no, r + if meu_foco { 11.0 } else { 6.0 }),
                tema::alfa(no.cor, if meu_foco { 0.14 } else { 0.06 } * chega),
            );
            f.fill(
                &Path::circle(centro_no, r),
                tema::alfa(
                    tema::misturar(tema::SUP, no.cor, if meu_foco { 0.28 } else { 0.16 }),
                    chega,
                ),
            );
            f.stroke(
                &Path::circle(centro_no, r),
                Stroke::default()
                    .with_color(tema::alfa(
                        no.cor,
                        if meu_foco { 0.95 } else { 0.7 } * chega,
                    ))
                    .with_width(if meu_foco { 2.0 } else { 1.5 }),
            );
            let inicial: String = no
                .nome
                .chars()
                .next()
                .map(|c| c.to_uppercase().collect())
                .unwrap_or_default();
            f.fill_text(Text {
                content: inicial,
                position: centro_no,
                color: tema::alfa(no.cor, chega),
                size: 17.5.into(),
                font: tema::FONTE_600,
                align_x: text::Alignment::Center,
                align_y: alignment::Vertical::Center,
                ..Text::default()
            });

            // Nome (quando o menu radial está aberto no seu nó, some sutilmente para não poluir)
            let vis_nome = if no.voce {
                (1.0 - palco.radial_abertura * 1.4).clamp(0.0, 1.0)
            } else {
                1.0
            };
            if vis_nome > 0.02 {
                let pos_nome = match vivo {
                    Some(v) => v.nome.0 + (centro_no - v.pos),
                    None => Point::new(centro_no.x, centro_no.y + NOME_DIST + NOME_ALTURA / 2.0),
                };
                f.fill_text(Text {
                    content: texto_nome(no),
                    position: pos_nome,
                    color: tema::alfa(tema::GEADA, 0.92 * chega * vis_nome),
                    size: 13.5.into(),
                    font: tema::FONTE_500,
                    align_x: text::Alignment::Center,
                    align_y: alignment::Vertical::Center,
                    ..Text::default()
                });
                if no.voce && foco == Some(Foco::MeuNo) && !estado.radial_aberto {
                    f.fill_text(Text {
                        content: "clique para ações".into(),
                        position: Point::new(pos_nome.x, pos_nome.y + 15.0),
                        color: tema::alfa(tema::FOCO, 0.85 * chega * vis_nome),
                        size: 11.0.into(),
                        font: tema::FONTE_500,
                        align_x: text::Alignment::Center,
                        align_y: alignment::Vertical::Center,
                        ..Text::default()
                    });
                }
            }

            // Satélites (telas e câmeras da pessoa)
            for (s, &(c, brota)) in no.telas.iter().zip(sats) {
                let chave = ChaveSat::de(s);
                let form_u = palco.progresso_formacao(chave);
                // Durante a coalescência inicial (0..0.32), as partículas ainda estão se
                // juntando; depois o satélite cristaliza com leve elasticidade (overshoot).
                let (vis, escala_mat) = match form_u {
                    Some(u) if !self.reduzir => {
                        let k = ((u - 0.28) / 0.54).clamp(0.0, 1.0);
                        let e = movimento::sai(k);
                        let elastic = if k < 1.0 {
                            e + (k * PI).sin() * 0.14
                        } else {
                            1.0
                        };
                        (e, elastic)
                    }
                    _ => (brota, brota),
                };

                // Micro-anel vivo de poeira estelar orbitando o satélite (reativo ao som)
                let energia_som = s.vu.clamp(0.0, 1.0);
                if !self.reduzir && vis > 0.25 {
                    let mut halo_sat = canvas::path::Builder::new();
                    let em_foco = foco == Some(Foco::Satelite(s.emissor));
                    let vel_sat = if em_foco { 1.35 } else { 0.65 } + energia_som * 1.9;
                    for k in 0..10 {
                        let a = t * vel_sat * if k % 2 == 0 { 1.0 } else { -0.7 }
                            + TAU * k as f32 / 10.0;
                        let rr = RAIO_SAT
                            + 5.5
                            + (k % 3) as f32 * 2.0
                            + (t * 1.6 + k as f32).sin()
                            + energia_som * 6.5;
                        let pt = Point::new(c.x + a.cos() * rr, c.y + a.sin() * rr);
                        halo_sat.circle(
                            pt,
                            (if em_foco { 1.25 } else { 0.95 }) + energia_som * 0.65,
                        );
                    }
                    f.fill(
                        &halo_sat.build(),
                        tema::alfa(
                            no.cor,
                            ((if em_foco { 0.72 } else { 0.42 }) + energia_som * 0.35).min(0.95)
                                * vis,
                        ),
                    );
                }

                let em_foco = foco == Some(Foco::Satelite(s.emissor));
                let rs = RAIO_SAT * escala_mat * if em_foco { 1.15 } else { 1.0 };
                if rs < 0.5 {
                    continue;
                }
                // Pulso suave de energia sonora em volta do satélite
                if energia_som > 0.05 && vis > 0.25 {
                    f.stroke(
                        &Path::circle(c, rs + 4.0 + energia_som * 11.0),
                        Stroke::default()
                            .with_color(tema::alfa(no.cor, (0.18 + 0.48 * energia_som) * vis))
                            .with_width(1.2 + energia_som * 1.4),
                    );
                }
                if em_foco || s.assistindo || s.sua {
                    f.fill(
                        &Path::circle(c, rs + if em_foco { 9.0 } else { 6.0 }),
                        tema::alfa(no.cor, if em_foco { 0.2 } else { 0.11 } * vis),
                    );
                }
                f.fill(
                    &Path::circle(c, rs),
                    tema::alfa(
                        tema::misturar(tema::CHAO, no.cor, if em_foco { 0.36 } else { 0.22 }),
                        vis,
                    ),
                );
                f.stroke(
                    &Path::circle(c, rs),
                    Stroke::default()
                        .with_color(tema::alfa(no.cor, vis))
                        .with_width(if em_foco { 2.1 } else { 1.5 }),
                );
                // Flash de ignição na cristalização
                if let Some(u) = form_u {
                    let flash = (1.0 - ((u - 0.38).abs() / 0.18).min(1.0)).powi(2);
                    if flash > 0.02 {
                        f.fill(
                            &Path::circle(c, rs * (1.25 + 0.5 * flash)),
                            tema::alfa(tema::GEADA, 0.36 * flash),
                        );
                    }
                }
                icone(&mut f, c, rs * 0.56, s.camera, tema::alfa(tema::GEADA, vis));
                let rotulo = if s.sua {
                    if s.camera {
                        "sua câm".into()
                    } else {
                        "sua tela".into()
                    }
                } else {
                    match (s.camera, s.altura) {
                        (true, _) => "câm".into(),
                        (false, Some(h)) => format!("{h}p"),
                        (false, None) => "ao vivo".into(),
                    }
                };
                f.fill_text(Text {
                    content: rotulo,
                    position: Point::new(c.x, c.y + rs + 5.0),
                    color: tema::alfa(
                        if s.assistindo {
                            tema::FOCO
                        } else {
                            tema::APAGADO
                        },
                        vis,
                    ),
                    size: 11.5.into(),
                    font: tema::FONTE_500,
                    align_x: text::Alignment::Center,
                    align_y: alignment::Vertical::Top,
                    ..Text::default()
                });
            }
        }

        // 3b. Partículas em coalescência (nascendo satélite) e explosão/dissolução (fechando satélite)
        if !self.reduzir {
            for fm in &palco.formando {
                let Some(dono_v) = palco.nos.get(&fm.dono) else {
                    continue;
                };
                let Some(alvo_info) = palco.sats_vistos.get(&fm.chave) else {
                    continue;
                };
                desenhar_formando(&mut f, fm, dono_v.pos, alvo_info.pos);
            }
            for dis in &palco.dissolvendo {
                desenhar_dissolvendo(&mut f, dis);
            }
            for fx in &palco.feixes_reacao {
                desenhar_feixe_reacao(&mut f, fx, centro);
            }
        }

        // 4. Menu radial flutuante sobre o seu nó (astrolábio de vidro translúcido e arcos aurora)
        if palco.radial_abertura > 0.01 {
            if let Some(eu) = self.meu_no() {
                if let Some(pos) = self.pos_meu_no(estado, tamanho) {
                    let c = centro_radial(pos, tamanho);
                    desenhar_menu_radial(
                        &mut f,
                        c,
                        eu.cor,
                        palco.radial_abertura,
                        &palco.radial_hover,
                        &self.radial,
                        foco,
                        t,
                        self.reduzir,
                    );
                }
            }
        }

        vec![mensagem, f.into_geometry()]
    }
}

/// Desenha as partículas espiralando e convergindo para formar um novo satélite.
fn desenhar_formando(f: &mut Frame, fm: &Formando, pos_dono: Point, pos_alvo: Point) {
    let u_global = (fm.idade / fm.duracao).clamp(0.0, 1.0);
    let mut halos = canvas::path::Builder::new();
    let mut claros = canvas::path::Builder::new();
    let mut nucleos = canvas::path::Builder::new();

    for gr in &fm.graos {
        let local = ((fm.idade - gr.atraso) / (fm.duracao * 0.62)).clamp(0.0, 1.0);
        if local <= 0.0 || local >= 1.0 {
            continue;
        }
        // Acelera ao convergir no núcleo (curva cúbica suave)
        let e = local * local * (3.0 - 2.0 * local);
        let origem = if gr.do_anel {
            pos_dono + gr.offset
        } else {
            pos_alvo + gr.offset
        };
        let d = pos_alvo - origem;
        let perp = Vector::new(-d.y, d.x);
        // Arco espiral que vai fechando até zero quando chega no satélite
        let espiral = (1.0 - e) * (local * PI).sin() * 0.32 * gr.swirl;
        let pt = Point::new(
            origem.x + d.x * e + perp.x * espiral,
            origem.y + d.y * e + perp.y * espiral,
        );
        let brilho = (local * PI).sin();
        let r = gr.tam * (0.5 + 0.85 * brilho);
        halos.circle(pt, r * 2.8);
        if gr.matiz > 0.2 {
            claros.circle(pt, r);
        } else {
            nucleos.circle(pt, r);
        }
    }

    let op = (1.0 - ((u_global - 0.55) / 0.45).clamp(0.0, 1.0)).max(0.0);
    if op > 0.01 {
        let cor_clara = tema::misturar(fm.cor, tema::GEADA, 0.55);
        f.fill(&halos.build(), tema::alfa(fm.cor, 0.16 * op));
        f.fill(&nucleos.build(), tema::alfa(fm.cor, 0.9 * op));
        f.fill(&claros.build(), tema::alfa(cor_clara, 0.92 * op));
    }
}

/// Desenha o satélite se desfazendo num flash curto e explodindo em partículas que voltam ao anel.
fn desenhar_dissolvendo(f: &mut Frame, dis: &Dissolvendo) {
    let u = (dis.idade / dis.duracao).clamp(0.0, 1.0);

    // 1. Casca do satélite colapsando nos primeiros 160 ms
    if u < 0.22 {
        let k = (u / 0.22).clamp(0.0, 1.0);
        let r = RAIO_SAT * (1.0 - 0.65 * k);
        let op = (1.0 - k) * (1.0 - k);
        f.fill(
            &Path::circle(dis.origem, r * (1.0 + 0.8 * k)),
            tema::alfa(tema::GEADA, 0.35 * op),
        );
        f.stroke(
            &Path::circle(dis.origem, r),
            Stroke::default()
                .with_color(tema::alfa(dis.cor, 0.9 * op))
                .with_width(2.0 * (1.0 - 0.5 * k)),
        );
        icone(
            f,
            dis.origem,
            r * 0.55,
            dis.camera,
            tema::alfa(tema::GEADA, op),
        );
    }

    // 2. Explosão e retorno das partículas
    let mut halos = canvas::path::Builder::new();
    let mut nucleos = canvas::path::Builder::new();
    let mut claros = canvas::path::Builder::new();
    let mut max_op = 0.0f32;
    for gr in &dis.graos {
        let t_gr = (u / gr.vida).clamp(0.0, 1.0);
        if t_gr >= 1.0 {
            continue;
        }
        let op = (1.0 - t_gr).powf(1.4);
        max_op = max_op.max(op);
        let r = gr.tam * (0.45 + 0.75 * (1.0 - t_gr));
        halos.circle(gr.pos, r * 2.7);
        if gr.matiz > 0.22 {
            claros.circle(gr.pos, r);
        } else {
            nucleos.circle(gr.pos, r);
        }
    }
    if max_op > 0.01 {
        let op_geral = (1.0 - u * u).clamp(0.0, 1.0);
        let cor_clara = tema::misturar(dis.cor, tema::GEADA, 0.5);
        f.fill(&halos.build(), tema::alfa(dis.cor, 0.14 * op_geral));
        f.fill(&nucleos.build(), tema::alfa(dis.cor, 0.88 * op_geral));
        f.fill(&claros.build(), tema::alfa(cor_clara, 0.88 * op_geral));
    }
}

/// Ponte sutil de partículas em arco entre uma transmissão (satélite) e quem assiste.
#[allow(clippy::too_many_arguments)]
fn ponte_particulas(
    f: &mut Frame,
    origem: Point,
    destino: Point,
    centro_palco: Point,
    cor_origem: Color,
    cor_destino: Color,
    forca: f32,
    t: f32,
    semente: u64,
    reduzir: bool,
) {
    if forca <= 0.01 {
        return;
    }
    let meio = Point::new((origem.x + destino.x) / 2.0, (origem.y + destino.y) / 2.0);
    let fora = meio - centro_palco;
    // Arqueia por cima da mensagem central; só vai por baixo com os dois bem abaixo dela.
    // A passagem de um lado ao outro é contínua: os nós passeiam, e o arco não pode saltar.
    let dir = Vector::new(
        (fora.x / centro_palco.x.max(1.0)).clamp(-1.0, 1.0) * 0.35,
        ((fora.y - 70.0) / 25.0).clamp(-1.0, 1.0),
    );
    let dist = origem.distance(destino);
    let ctrl = meio + dir * (dist * 0.28 + 75.0);
    let unit = |de: Point, para: Point| {
        let v = para - de;
        let n = (v.x * v.x + v.y * v.y).sqrt().max(1.0);
        Vector::new(v.x / n, v.y / n)
    };
    let ini = origem + unit(origem, ctrl) * (RAIO_SAT + 4.0);
    let fim = destino + unit(destino, ctrl) * (ANEL + 5.0);

    corrente(
        f,
        [ini, ctrl, fim],
        [cor_origem, cor_destino],
        (8.0, 0.07),
        forca,
        t,
        semente,
        reduzir,
    );
}

/// Partículas escorrendo devagar por uma curva: é a própria ligação, sem linha por baixo.
/// A quantidade segue o comprimento; a posição de cada uma, não: os nós flutuam o tempo
/// todo, e o fluxo pularia. `ritmo` = voltas por segundo. Com "reduzir movimento", ficam paradas.
#[allow(clippy::too_many_arguments)]
fn corrente(
    f: &mut Frame,
    [ini, ctrl, fim]: [Point; 3],
    [cor_origem, cor_destino]: [Color; 2],
    (espalho_max, ritmo): (f32, f32),
    forca: f32,
    t: f32,
    semente: u64,
    reduzir: bool,
) {
    // entre a corda e o contorno de controle: perto o bastante do comprimento da curva
    let comprimento =
        ((ini.distance(ctrl) + ctrl.distance(fim) + ini.distance(fim)) * 0.5).max(1.0);
    let n = (comprimento / 8.0).clamp(6.0, 72.0);
    let mut rng = Sorteio(0x9A77_1C1E ^ semente.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let mut halos = canvas::path::Builder::new();
    let mut nucleos_origem = canvas::path::Builder::new();
    let mut nucleos_meio = canvas::path::Builder::new();
    let mut nucleos_destino = canvas::path::Builder::new();

    for i in 0..n.ceil() as usize {
        // proporção áurea: bem espalhadas com qualquer quantidade
        let fase = (i as f32 * 0.618_034) % 1.0;
        let espalho = rng.entre(-espalho_max, espalho_max);
        let freq = rng.entre(1.2, 2.6);
        // a última cresce aos poucos quando a curva se estica
        let tam = rng.entre(0.9, 1.9) * (n - i as f32).min(1.0);
        let u = if reduzir {
            fase
        } else {
            // todas no mesmo passo: com velocidades diferentes, elas se amontoavam
            (fase + t * ritmo) % 1.0
        };
        let p = bezier2(ini, ctrl, fim, u);
        let tang = bezier2_tangente(ini, ctrl, fim, u);
        let perp = Vector::new(-tang.y, tang.x);
        // Deriva lateral suave (como poeira estelar seguindo a linha de campo)
        let onda = if reduzir {
            0.0
        } else {
            (t * freq + fase * TAU).sin()
        };
        let desloc = espalho * (u * PI).sin() * (0.55 + 0.45 * onda);
        let pt = p + perp * desloc;
        // nasce e some aos poucos nas pontas
        let r = tam * ((u.min(1.0 - u)) * comprimento / 14.0).clamp(0.1, 1.0);
        halos.circle(pt, r * 2.8);
        if u < 0.33 {
            nucleos_origem.circle(pt, r);
        } else if u < 0.67 {
            nucleos_meio.circle(pt, r);
        } else {
            nucleos_destino.circle(pt, r);
        }
    }

    let cor_meio = tema::misturar(cor_origem, cor_destino, 0.5);
    f.fill(&halos.build(), tema::alfa(cor_meio, 0.13 * forca));
    f.fill(
        &nucleos_origem.build(),
        tema::alfa(cor_origem, 0.85 * forca),
    );
    f.fill(&nucleos_meio.build(), tema::alfa(cor_meio, 0.8 * forca));
    f.fill(
        &nucleos_destino.build(),
        tema::alfa(cor_destino, 0.82 * forca),
    );
}

fn cor_petala(item: ItemRadial, r: &EstadoRadial) -> Color {
    match item {
        ItemRadial::Tela if r.tela_ativa => tema::ERRO,
        ItemRadial::Tela if r.tela_abrindo => tema::ALERTA,
        ItemRadial::Tela => tema::FOCO,
        ItemRadial::Camera if r.camera_ativa => tema::ERRO,
        ItemRadial::Camera if r.camera_abrindo => tema::ALERTA,
        ItemRadial::Camera => tema::CORES[4], // violeta
        ItemRadial::Som if r.silenciado => tema::ERRO,
        ItemRadial::Som => tema::OK,
        ItemRadial::Ajustes if r.ajustes_abertos => tema::FOCO,
        ItemRadial::Ajustes => tema::GEADA,
        ItemRadial::Convidar if r.link_copiado => tema::OK,
        ItemRadial::Convidar => tema::CORES[1], // âmbar suave
    }
}

fn rotulo_petala(item: ItemRadial, r: &EstadoRadial) -> &'static str {
    match item {
        ItemRadial::Tela if r.tela_ativa => "Parar tela",
        ItemRadial::Tela if r.tela_abrindo => "Cancelar",
        ItemRadial::Tela => "Tela",
        ItemRadial::Camera if r.camera_ativa => "Fechar câm",
        ItemRadial::Camera if r.camera_abrindo => "Cancelar",
        ItemRadial::Camera => "Câmera",
        ItemRadial::Som if r.silenciado => "Mudo",
        ItemRadial::Som => "Som",
        ItemRadial::Ajustes => "Ajustes",
        ItemRadial::Convidar if r.link_copiado => "Copiado!",
        ItemRadial::Convidar => "Convidar",
    }
}

#[allow(clippy::too_many_arguments)]
fn desenhar_menu_radial(
    f: &mut Frame,
    centro: Point,
    cor_no: Color,
    abertura: f32,
    hovers: &[f32; 5],
    radial: &EstadoRadial,
    foco: Option<Foco>,
    t: f32,
    reduzir: bool,
) {
    let e_geral = movimento::sai(abertura);

    // Trilho finíssimo interno ligando o anel de partículas à base do menu (sem mancha escura pesada)
    f.stroke(
        &Path::circle(centro, (RADIAL_IN - 4.0) * (0.65 + 0.35 * e_geral)),
        Stroke::default()
            .with_color(tema::alfa(cor_no, 0.24 * e_geral))
            .with_width(1.0),
    );

    // Os 5 setores curvos em vidro fosco unificado Bifröst:
    // calmos e limpos em repouso; acendem com brilho gelo/aurora só no hover ou ao vivo.
    let setores = setores_radiais(centro, abertura);
    for (idx, (item, ang0, ang1, _, e)) in setores.into_iter().enumerate() {
        if e < 0.05 {
            continue;
        }
        let habilitado = match item {
            ItemRadial::Tela | ItemRadial::Camera => radial.pode_transmitir,
            _ => true,
        };
        let h = if habilitado { hovers[idx] } else { 0.0 };
        let em_foco = foco == Some(Foco::Petala(item)) && habilitado;
        let cor = cor_petala(item, radial);
        let ativo = matches!(item, ItemRadial::Tela if radial.tela_ativa)
            || matches!(item, ItemRadial::Camera if radial.camera_ativa)
            || matches!(item, ItemRadial::Som if radial.silenciado)
            || matches!(item, ItemRadial::Ajustes if radial.ajustes_abertos)
            || matches!(item, ItemRadial::Convidar if radial.link_copiado);

        let op = if habilitado { e } else { e * 0.36 };
        let elevacao = h * 7.0;
        let r_in = (RADIAL_IN * (0.62 + 0.38 * e)) + elevacao * 0.3;
        let r_out = (RADIAL_OUT * (0.62 + 0.38 * e)) + elevacao;
        let setor = caminho_setor(centro, r_in, r_out, ang0, ang1, 11.0);

        let pulso = if reduzir {
            1.0
        } else {
            0.90 + 0.10 * (t * 3.2 + idx as f32).sin()
        };
        let intensidade = h.max(if ativo { 0.65 * pulso } else { 0.0 });

        // Brilho externo limpo de aurora somente quando focado ou ao vivo
        if intensidade > 0.04 {
            let arco_glow = caminho_arco(centro, r_out + 1.0, ang0 + 0.07, ang1 - 0.07);
            f.stroke(
                &arco_glow,
                Stroke {
                    line_cap: canvas::LineCap::Round,
                    ..Stroke::default()
                        .with_color(tema::alfa(cor, 0.24 * intensidade * op))
                        .with_width(8.0)
                },
            );
        }

        // Vidro fosco Bifröst unificado (#121829 / #1a2236 translúcido) — sem poluição de cor
        let base_vidro = tema::misturar(tema::CHAO, tema::SUP, 0.55);
        let cor_vidro = tema::misturar(base_vidro, cor, 0.16 * h + if ativo { 0.16 } else { 0.0 });
        f.fill(&setor, tema::alfa(cor_vidro, (0.70 + 0.16 * h) * op));

        // Borda cristalina delicada (acende na cor certa no hover/ativo)
        let cor_borda = if em_foco || ativo {
            tema::misturar(tema::LINHA, cor, 0.65 + 0.35 * h)
        } else {
            tema::misturar(tema::LINHA, tema::GEADA, 0.12)
        };
        f.stroke(
            &setor,
            Stroke::default()
                .with_color(tema::alfa(cor_borda, (0.55 + 0.4 * h) * op))
                .with_width(if em_foco || ativo { 1.35 } else { 1.0 }),
        );

        // Specular sutil de vidro no arco externo (brilha forte no hover/ativo)
        let arco_rim = caminho_arco(centro, r_out - 0.8, ang0 + 0.11, ang1 - 0.11);
        let (cor_rim, alfa_rim, larg_rim) = if intensidade > 0.04 {
            (cor, (0.35 + 0.65 * intensidade) * op, 2.1)
        } else {
            (tema::GEADA, 0.14 * op, 1.0)
        };
        f.stroke(
            &arco_rim,
            Stroke {
                line_cap: canvas::LineCap::Round,
                ..Stroke::default()
                    .with_color(tema::alfa(cor_rim, alfa_rim))
                    .with_width(larg_rim)
            },
        );

        // Medidor sutil no arco interno para Som quando transmitindo
        if item == ItemRadial::Som && !radial.silenciado && radial.vu > 0.04 {
            let arco_vu = caminho_arco(centro, r_in + 2.0, ang0 + 0.15, ang1 - 0.15);
            f.stroke(
                &arco_vu,
                Stroke {
                    line_cap: canvas::LineCap::Round,
                    ..Stroke::default()
                        .with_color(tema::alfa(tema::OK, (0.28 + 0.68 * radial.vu) * op))
                        .with_width(2.0)
                },
            );
        }

        // Ícone + rótulo perfeitamente centralizados dentro do vidro
        let ang_meio = (ang0 + ang1) * 0.5;
        let r_meio = (r_in + r_out) * 0.5;
        let pt = Point::new(
            centro.x + ang_meio.cos() * r_meio,
            centro.y + ang_meio.sin() * r_meio,
        );
        let pos_icone = Point::new(pt.x, pt.y - 7.0);
        let pos_texto = Point::new(pt.x, pt.y + 8.5);
        let cor_conteudo = if em_foco || ativo {
            tema::misturar(tema::GEADA, cor, 0.55)
        } else {
            tema::GEADA
        };
        icone_radial(
            f,
            pos_icone,
            (9.4 + 1.1 * h) * (0.78 + 0.22 * e),
            item,
            radial,
            tema::alfa(cor_conteudo, op),
        );
        f.fill_text(Text {
            content: rotulo_petala(item, radial).into(),
            position: pos_texto,
            color: tema::alfa(
                if em_foco || ativo {
                    tema::GEADA
                } else {
                    tema::MEDIDAS
                },
                op,
            ),
            size: 10.6.into(),
            font: if em_foco || ativo {
                tema::FONTE_600
            } else {
                tema::FONTE_500
            },
            align_x: text::Alignment::Center,
            align_y: alignment::Vertical::Center,
            ..Text::default()
        });

        // Faíscas suaves deslizando pela borda do setor sob o mouse
        if !reduzir && h > 0.12 {
            let mut brilho = canvas::path::Builder::new();
            for k in 0..4 {
                let u = ((t * 0.55 + k as f32 * 0.25) % 1.0).clamp(0.0, 1.0);
                let a = (ang0 + 0.1) + ((ang1 - 0.1) - (ang0 + 0.1)) * u;
                let rr = r_out + 2.5 + (t * 3.0 + k as f32 * 1.7).sin() * 1.8;
                brilho.circle(
                    Point::new(centro.x + a.cos() * rr, centro.y + a.sin() * rr),
                    1.25 * h,
                );
            }
            f.fill(&brilho.build(), tema::alfa(cor, 0.85 * h * op));
        }
    }
}

/// O anel de um nó: um traço finíssimo da órbita, os grãos em três níveis de brilho e um
/// brilho em volta só dos grãos acesos (um caminho por nível, em vez de um por grão).
#[allow(clippy::too_many_arguments)]
fn anel(
    f: &mut Frame,
    centro: Point,
    v: &NoVivo,
    cor: Color,
    chega: f32,
    t: f32,
    reduzir: bool,
    expansao: f32,
) {
    const NIVEIS: [f32; 3] = [0.3, 0.58, 0.95];
    let escala = (0.55 + 0.45 * chega) * expansao;
    // O trilho fino da órbita some suavemente enquanto o nó se move rápido (evita o aspecto
    // de "aro rígido" quando as partículas se esticam em cauda fluida).
    let spd = (v.vel.x * v.vel.x + v.vel.y * v.vel.y).sqrt();
    let vis_trilho = (1.0 - (spd - 40.0) / 130.0).clamp(0.0, 1.0);
    if vis_trilho > 0.02 {
        f.stroke(
            &Path::circle(centro, ANEL * escala),
            Stroke::default()
                .with_color(tema::alfa(cor, 0.07 * chega * vis_trilho))
                .with_width(1.0),
        );
    }
    let mut brilho_largo = canvas::path::Builder::new();
    let mut niveis = [
        canvas::path::Builder::new(),
        canvas::path::Builder::new(),
        canvas::path::Builder::new(),
    ];
    for gr in &v.graos {
        let r = if reduzir {
            gr.raio
        } else {
            gr.raio + 1.6 * (t * 0.8 + gr.fase).sin()
        } * escala;
        let p = centro + Vector::new(gr.ang.cos() * r, gr.ang.sin() * r) + gr.desvio;
        let cintila = if reduzir {
            0.5
        } else {
            0.5 + 0.5 * (t * 1.3 + gr.fase).sin()
        };
        let brilho = (0.2 + 0.5 * cintila + 0.7 * gr.luz).min(1.0);
        let nivel = ((brilho * 3.0) as usize).min(2);
        let tam = gr.tam * (1.0 + 0.45 * gr.luz);
        niveis[nivel].circle(p, tam);
        if nivel == 2 || gr.luz > 0.08 {
            brilho_largo.circle(p, tam * 2.1);
        }
    }
    f.fill(&brilho_largo.build(), tema::alfa(cor, 0.1 * chega));
    for (b, a) in niveis.into_iter().zip(NIVEIS) {
        f.fill(&b.build(), tema::alfa(cor, a * chega));
    }
}

/// Os ícones `tela` e `cam` da web, redesenhados no canvas (traço de 2/24 do tamanho).
fn icone(f: &mut Frame, c: Point, r: f32, camera: bool, cor: Color) {
    let e = r / 12.0; // o viewBox é 24x24, centrado em (12, 12)
    let p = |x: f32, y: f32| Point::new(c.x + (x - 12.0) * e, c.y + (y - 12.0) * e);
    let traco = Stroke::default()
        .with_color(cor)
        .with_width((2.0 * e).max(1.0))
        .with_line_cap(canvas::LineCap::Round)
        .with_line_join(canvas::LineJoin::Round);
    let caminho = if camera {
        Path::new(|b| {
            b.move_to(p(16.0, 13.0));
            b.line_to(p(21.5, 16.6));
            b.line_to(p(21.5, 7.4));
            b.line_to(p(16.0, 11.0));
            b.rounded_rectangle(p(2.0, 6.0), Size::new(14.0 * e, 12.0 * e), (2.0 * e).into());
        })
    } else {
        Path::new(|b| {
            b.move_to(p(13.0, 3.0));
            b.line_to(p(4.0, 3.0));
            b.arc_to(p(2.0, 3.0), p(2.0, 5.0), 2.0 * e);
            b.line_to(p(2.0, 15.0));
            b.arc_to(p(2.0, 17.0), p(4.0, 17.0), 2.0 * e);
            b.line_to(p(20.0, 17.0));
            b.arc_to(p(22.0, 17.0), p(22.0, 15.0), 2.0 * e);
            b.line_to(p(22.0, 12.0));
            b.move_to(p(8.0, 21.0));
            b.line_to(p(16.0, 21.0));
            b.move_to(p(12.0, 17.0));
            b.line_to(p(12.0, 21.0));
            b.move_to(p(17.0, 8.0));
            b.line_to(p(22.0, 3.0));
            b.move_to(p(17.0, 3.0));
            b.line_to(p(22.0, 3.0));
            b.line_to(p(22.0, 8.0));
        })
    };
    f.stroke(&caminho, traco);
}

/// Ícones vetoriais das 5 pétalas do menu radial.
fn icone_radial(
    f: &mut Frame,
    c: Point,
    r: f32,
    item: ItemRadial,
    radial: &EstadoRadial,
    cor: Color,
) {
    let e = r / 12.0;
    let p = |x: f32, y: f32| Point::new(c.x + (x - 12.0) * e, c.y + (y - 12.0) * e);
    let traco = Stroke::default()
        .with_color(cor)
        .with_width((2.0 * e).max(1.1))
        .with_line_cap(canvas::LineCap::Round)
        .with_line_join(canvas::LineJoin::Round);
    match item {
        ItemRadial::Tela if radial.tela_ativa || radial.tela_abrindo => {
            f.fill(
                &Path::rounded_rectangle(
                    p(6.5, 6.5),
                    Size::new(11.0 * e, 11.0 * e),
                    (2.5 * e).into(),
                ),
                cor,
            );
        }
        ItemRadial::Tela => icone(f, c, r, false, cor),
        ItemRadial::Camera if radial.camera_ativa || radial.camera_abrindo => {
            f.fill(
                &Path::rounded_rectangle(
                    p(6.5, 6.5),
                    Size::new(11.0 * e, 11.0 * e),
                    (2.5 * e).into(),
                ),
                cor,
            );
        }
        ItemRadial::Camera => icone(f, c, r, true, cor),
        ItemRadial::Som => {
            let caminho = Path::new(|b| {
                b.move_to(p(11.0, 5.0));
                b.line_to(p(6.0, 8.5));
                b.line_to(p(2.5, 8.5));
                b.line_to(p(2.5, 15.5));
                b.line_to(p(6.0, 15.5));
                b.line_to(p(11.0, 19.0));
                b.close();
                if radial.silenciado {
                    b.move_to(p(16.0, 9.0));
                    b.line_to(p(21.5, 15.0));
                    b.move_to(p(21.5, 9.0));
                    b.line_to(p(16.0, 15.0));
                } else {
                    b.move_to(p(15.5, 9.0));
                    b.quadratic_curve_to(p(18.5, 12.0), p(15.5, 15.0));
                    b.move_to(p(18.5, 6.5));
                    b.quadratic_curve_to(p(22.5, 12.0), p(18.5, 17.5));
                }
            });
            f.stroke(&caminho, traco);
        }
        ItemRadial::Ajustes => {
            // Sliders (3 trilhos com controles) — nítido e elegante em 24x24
            let caminho = Path::new(|b| {
                b.move_to(p(4.0, 7.0));
                b.line_to(p(20.0, 7.0));
                b.move_to(p(4.0, 12.0));
                b.line_to(p(20.0, 12.0));
                b.move_to(p(4.0, 17.0));
                b.line_to(p(20.0, 17.0));
            });
            f.stroke(&caminho, traco);
            for (x, y) in [(9.0, 7.0), (15.0, 12.0), (10.5, 17.0)] {
                f.fill(&Path::circle(p(x, y), 2.3 * e), cor);
            }
        }
        ItemRadial::Convidar => {
            let caminho = if radial.link_copiado {
                Path::new(|b| {
                    b.move_to(p(5.0, 12.5));
                    b.line_to(p(10.0, 17.5));
                    b.line_to(p(19.5, 7.0));
                })
            } else {
                Path::new(|b| {
                    b.move_to(p(10.0, 13.0));
                    b.line_to(p(14.0, 9.0));
                    b.rounded_rectangle(
                        p(3.0, 10.5),
                        Size::new(8.5 * e, 8.5 * e),
                        (4.0 * e).into(),
                    );
                    b.rounded_rectangle(
                        p(12.5, 4.5),
                        Size::new(8.5 * e, 8.5 * e),
                        (4.0 * e).into(),
                    );
                })
            };
            f.stroke(&caminho, traco);
        }
    }
}

/// Desenha o feixe/explosão de partículas de uma reação no grafo.
fn desenhar_feixe_reacao(f: &mut Frame, fx: &FeixeReacao, centro: Point) {
    let u = (fx.idade / fx.duracao).clamp(0.0, 1.0);
    let fade = if u < 0.15 {
        u / 0.15
    } else {
        (1.0 - ((u - 0.15) / 0.85)).powi(2)
    };
    let mut rng = Sorteio(fx.semente);
    match fx.destino {
        Some(dest) => {
            // Arco suave da pessoa até o satélite alvo, com 16 faíscas e o ícone na ponta.
            let meio = Point::new(
                (fx.origem.x + dest.x) * 0.5,
                (fx.origem.y + dest.y) * 0.5,
            );
            let dir = meio - centro;
            let len = (dir.x * dir.x + dir.y * dir.y).sqrt().max(1.0);
            let ctrl = meio + Vector::new(dir.x / len, dir.y / len) * 54.0;
            let ponto = |s: f32| {
                let m = 1.0 - s;
                Point::new(
                    m * m * fx.origem.x + 2.0 * m * s * ctrl.x + s * s * dest.x,
                    m * m * fx.origem.y + 2.0 * m * s * ctrl.y + s * s * dest.y,
                )
            };
            let mut graos = canvas::path::Builder::new();
            for k in 0..16 {
                let atraso = k as f32 * 0.022;
                let s = movimento::sai(((u * 1.25) - atraso).clamp(0.0, 1.0));
                let p = ponto(s);
                let jx = rng.entre(-7.0, 7.0) * (1.0 - s * 0.6);
                let jy = rng.entre(-7.0, 7.0) * (1.0 - s * 0.6);
                graos.circle(Point::new(p.x + jx, p.y + jy), (2.4 - k as f32 * 0.09).max(0.8));
            }
            f.fill(&graos.build(), tema::alfa(fx.cor, 0.88 * fade));
            let ponta = ponto(movimento::sai((u * 1.2).clamp(0.0, 1.0)));
            f.fill(&Path::circle(ponta, 11.0), tema::alfa(tema::CHAO, 0.72 * fade));
            f.stroke(
                &Path::circle(ponta, 11.0),
                Stroke::default()
                    .with_color(tema::alfa(fx.cor, 0.9 * fade))
                    .with_width(1.4),
            );
            crate::enfeites::desenhar_simbolo_reacao(f, ponta, 5.4, fx.tipo, tema::alfa(fx.cor, fade));
        }
        None => {
            // Reação geral: explosão radial de faíscas + ícone subindo sobre o nó.
            let mut graos = canvas::path::Builder::new();
            for k in 0..14 {
                let ang = TAU * k as f32 / 14.0 + rng.entre(-0.2, 0.2);
                let rr = 24.0 + movimento::sai(u) * rng.entre(30.0, 68.0);
                let p = Point::new(fx.origem.x + ang.cos() * rr, fx.origem.y + ang.sin() * rr);
                graos.circle(p, (2.2 - u * 1.2).max(0.7));
            }
            f.fill(&graos.build(), tema::alfa(fx.cor, 0.85 * fade));
            let p = Point::new(fx.origem.x, fx.origem.y - 26.0 - movimento::sai(u) * 34.0);
            f.fill(&Path::circle(p, 11.5), tema::alfa(tema::CHAO, 0.74 * fade));
            f.stroke(
                &Path::circle(p, 11.5),
                Stroke::default()
                    .with_color(tema::alfa(fx.cor, 0.9 * fade))
                    .with_width(1.4),
            );
            crate::enfeites::desenhar_simbolo_reacao(f, p, 5.6, fx.tipo, tema::alfa(fx.cor, fade));
        }
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    fn radial_padrao() -> EstadoRadial {
        EstadoRadial {
            pode_transmitir: true,
            tela_ativa: false,
            tela_abrindo: false,
            camera_ativa: false,
            camera_abrindo: false,
            silenciado: false,
            vu: 0.0,
            link_copiado: false,
            ajustes_abertos: false,
        }
    }

    fn grafo(n: usize, reduzir: bool) -> Grafo {
        let agora = Instant::now() - std::time::Duration::from_secs(5);
        Grafo {
            nos: (0..n)
                .map(|i| No {
                    id: i as PeerId + 1,
                    nome: format!("P{i}"),
                    cor: tema::CORES[i % 5],
                    voce: i == 0,
                    chegou: agora,
                    telas: vec![Satelite {
                        emissor: 100 + i as PeerId,
                        camera: false,
                        altura: Some(1080),
                        nasceu: agora,
                        sua: false,
                        assistindo: false,
                        vendo: Vec::new(),
                        vu: 0.0,
                    }],
                })
                .collect(),
            titulo: "x".into(),
            subtitulo: "y".into(),
            mensagem_desde: agora,
            radial: radial_padrao(),
            reduzir,
            pausado: false,
            fps: 60.0,
            reacoes: Vec::new(),
            troca_tela: None,
        }
    }

    #[test]
    fn nos_andam_ficam_no_palco_e_nao_se_sobrepoem() {
        let g = grafo(5, false);
        let tamanho = Size::new(980.0, 748.0);
        let mut p = Palco::default();
        p.passo(&g, tamanho, None, false, None, 0.0);
        let inicio: Vec<Point> = g.nos.iter().map(|n| p.nos[&n.id].pos).collect();
        for _ in 0..(60 * 40) {
            p.passo(&g, tamanho, None, false, None, 1.0 / 60.0);
        }
        let fim: Vec<Point> = g.nos.iter().map(|n| p.nos[&n.id].pos).collect();
        assert!(
            inicio.iter().zip(&fim).any(|(a, b)| a.distance(*b) > 5.0),
            "os nós deviam passear"
        );
        for (i, a) in fim.iter().enumerate() {
            assert!(a.x > 0.0 && a.x < tamanho.width && a.y > 0.0 && a.y < tamanho.height);
            for b in &fim[i + 1..] {
                assert!(
                    a.distance(*b) > 2.0 * CORPO_NO,
                    "nós sobrepostos: {a:?} {b:?}"
                );
            }
        }
    }

    #[test]
    fn com_poucos_quadros_anda_no_ritmo_do_relogio() {
        let g = grafo(3, false);
        let tamanho = Size::new(980.0, 748.0);
        let mut rapido = Palco::default();
        let mut lento = Palco::default();
        for _ in 0..600 {
            rapido.passo(&g, tamanho, None, false, None, 1.0 / 60.0);
        }
        for _ in 0..50 {
            lento.passo(&g, tamanho, None, false, None, 0.2);
        }
        assert!(
            (rapido.t - lento.t).abs() < 1e-3,
            "{} x {}",
            rapido.t,
            lento.t
        );
        for n in &g.nos {
            let (a, b) = (rapido.nos[&n.id].pos, lento.nos[&n.id].pos);
            assert!(a.distance(b) < 0.5, "{a:?} x {b:?}");
        }
    }

    #[test]
    fn quem_chega_nao_faz_ninguem_atravessar_a_mensagem() {
        let tamanho = Size::new(980.0, 748.0);
        let mut g = grafo(3, false);
        let todos = g.nos.clone();
        g.nos = vec![todos[1].clone()];
        let mut p = Palco::default();
        for _ in 0..(60 * 5) {
            p.passo(&g, tamanho, None, false, None, 1.0 / 60.0);
        }
        let (c, _) = mensagem_area(tamanho);
        assert!(p.nos[&2].pos.y > c.y);
        g.nos = todos;
        for _ in 0..(60 * 30) {
            p.passo(&g, tamanho, None, false, None, 1.0 / 60.0);
            assert!(p.nos[&2].pos.y > c.y, "atravessou: {:?}", p.nos[&2].pos);
        }
        let fim: Vec<Point> = g.nos.iter().map(|n| p.nos[&n.id].pos).collect();
        for (i, a) in fim.iter().enumerate() {
            assert!(empurrao_mensagem(*a, CORPO_NO, tamanho) == Vector::new(0.0, 0.0));
            for b in &fim[i + 1..] {
                assert!(a.distance(*b) > 2.0 * CORPO_NO);
            }
        }
    }

    #[test]
    fn mouse_espalha_o_anel_e_ele_volta() {
        let g = grafo(1, false);
        let tamanho = Size::new(900.0, 700.0);
        let mut p = Palco::default();
        p.passo(&g, tamanho, None, false, None, 0.0);
        let centro = p.nos[&1].pos;
        let mouse = Some(centro + Vector::new(ANEL, 0.0));
        for _ in 0..30 {
            p.passo(&g, tamanho, mouse, false, None, 1.0 / 60.0);
        }
        let desvio = |p: &Palco| {
            p.nos[&1]
                .graos
                .iter()
                .map(|g| (g.desvio.x * g.desvio.x + g.desvio.y * g.desvio.y).sqrt())
                .fold(0.0f32, f32::max)
        };
        assert!(desvio(&p) > 8.0, "o mouse devia espalhar os grãos");
        for _ in 0..(60 * 3) {
            p.passo(&g, tamanho, None, false, None, 1.0 / 60.0);
        }
        assert!(desvio(&p) < 1.0, "os grãos deviam voltar ao anel");
    }

    #[test]
    fn mouse_segura_o_no_e_o_clique_acerta_a_tela() {
        let g = grafo(2, false);
        let tamanho = Size::new(900.0, 700.0);
        let mut estado = Estado::default();
        estado.palco.passo(&g, tamanho, None, false, None, 0.0);
        for _ in 0..60 {
            estado
                .palco
                .passo(&g, tamanho, None, false, None, 1.0 / 60.0);
        }
        let sat = estado.palco.nos[&1].sats[0].0;
        for _ in 0..(60 * 4) {
            estado
                .palco
                .passo(&g, tamanho, Some(sat), false, None, 1.0 / 60.0);
        }
        let depois = estado.palco.nos[&1].sats[0].0;
        assert!(estado.palco.nos[&1].segura > 0.95);
        assert!(depois.distance(sat) < RAIO_SAT, "{sat:?} -> {depois:?}");
        let s = g.satelite_em(&estado, sat).expect("satélite sob o cursor");
        assert_eq!(s.emissor, 100);
    }

    #[test]
    fn menu_radial_abre_e_acerta_todas_as_petalas() {
        let g = grafo(1, false);
        let tamanho = Size::new(900.0, 700.0);
        let mut estado = Estado {
            radial_aberto: true,
            ..Default::default()
        };
        for _ in 0..60 {
            estado
                .palco
                .passo(&g, tamanho, None, true, None, 1.0 / 60.0);
        }
        assert!(estado.palco.radial_abertura > 0.95);
        let c = centro_radial(estado.palco.nos[&1].pos, tamanho);
        for (item, _, _, pt, _) in setores_radiais(c, estado.palco.radial_abertura) {
            assert!(pt.x > 0.0 && pt.x < tamanho.width && pt.y > 0.0 && pt.y < tamanho.height);
            let acertou = g.petala_em(&estado, tamanho, pt).map(|(i, _)| i);
            assert_eq!(acertou, Some(item));
        }
    }

    #[test]
    fn arrastar_no_e_efeitos_de_satelite() {
        let mut g = grafo(1, false);
        g.nos[0].telas.clear();
        let tamanho = Size::new(900.0, 700.0);
        let mut p = Palco::default();
        p.passo(&g, tamanho, None, false, None, 1.0 / 60.0);

        // Arrastar o nó leva ele fluidamente até o alvo
        let alvo = Point::new(220.0, 200.0);
        for _ in 0..45 {
            p.passo(&g, tamanho, Some(alvo), false, Some((1, alvo)), 1.0 / 60.0);
        }
        assert!(p.nos[&1].pos.distance(alvo) < 12.0);

        // Novo satélite dispara formação por partículas
        g.nos[0].telas.push(Satelite {
            emissor: 77,
            camera: false,
            altura: Some(1080),
            nasceu: Instant::now(),
            sua: true,
            assistindo: false,
            vendo: Vec::new(),
            vu: 0.0,
        });
        p.passo(&g, tamanho, None, false, None, 1.0 / 60.0);
        assert_eq!(p.formando.len(), 1);

        // Remover satélite dispara explosão/dissolução em partículas
        g.nos[0].telas.clear();
        p.passo(&g, tamanho, None, false, None, 1.0 / 60.0);
        assert_eq!(p.dissolvendo.len(), 1);
    }

    #[test]
    fn reduzir_movimento_deixa_tudo_parado() {
        let g = grafo(3, true);
        let tamanho = Size::new(900.0, 700.0);
        let mut p = Palco::default();
        p.passo(&g, tamanho, None, false, None, 0.0);
        let antes: Vec<Point> = g.nos.iter().map(|n| p.nos[&n.id].pos).collect();
        let mouse = Some(antes[0]);
        for _ in 0..120 {
            p.passo(&g, tamanho, mouse, false, None, 1.0 / 60.0);
        }
        let depois: Vec<Point> = g.nos.iter().map(|n| p.nos[&n.id].pos).collect();
        assert_eq!(antes, depois);
        assert!(p.nos[&1]
            .graos
            .iter()
            .all(|g| g.desvio == Vector::new(0.0, 0.0)));
    }
}
