//! O palco sem tela aberta: a mensagem ("A ponte está vazia" / "Uma tela no ar") e o
//! grafo de pessoas por cima das partículas. Cada pessoa é um nó com a bola colorida
//! (cor de `CORES` pelo hash do id, como na web); as telas dela são satélites da mesma
//! cor; clicar num satélite abre a transmissão.
//!
//! O grafo é vivo, como na web antiga:
//! - cada pessoa passeia devagar pelo palco: uma mola fraca a puxa para um alvo que anda
//!   em curvas lentas em volta do lugar dela, e o nó é empurrado pelos outros nós, pelas
//!   bordas e pela mensagem do meio (os satélites contam como parte do corpo do nó);
//! - em volta de cada nó gira um anel de grãos de luz na cor da pessoa; o mouse espalha
//!   os grãos que estão perto (e os acende), e uma mola os traz de volta;
//! - os satélites (as telas) orbitam o nó devagar;
//! - com o mouse em cima de um nó ou de uma tela dele, o nó "segura": para de passear e
//!   a órbita para, para o clique não fugir.
//!
//! A simulação mora no estado do canvas (sobrevive às reconstruções da interface) e anda
//! em `update`, no `RedrawRequested`, com o tempo real entre quadros; o desenho, o clique
//! e o cursor usam as mesmas posições. São poucos corpos (dezenas de nós, ~40 grãos por
//! nó), então a CPU resolve em microssegundos; o custo é o desenho, feito com poucos
//! caminhos por nó (os grãos vão agrupados por brilho) e com a mensagem em cache.
//!
//! "Reduzir movimento": nada passeia nem gira; os nós ficam no lugar e os grãos parados.

use std::cell::RefCell;
use std::collections::HashMap;
use std::f32::consts::{PI, TAU};
use std::time::Instant;

use iced::alignment;
use iced::mouse;
use iced::widget::canvas::{self, Cache, Frame, Geometry, Path, Stroke, Text};
use iced::widget::text;
use iced::{Color, Event, Point, Rectangle, Renderer, Size, Theme, Vector};

use crate::motor::PeerId;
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
    /// A sua própria transmissão (não abre tile).
    pub sua: bool,
    pub assistindo: bool,
    /// Índices (em `Grafo::nos`) de quem está assistindo esta tela.
    pub vendo: Vec<usize>,
}

#[derive(Debug, Clone)]
pub struct Grafo {
    pub nos: Vec<No>,
    pub titulo: String,
    pub subtitulo: String,
    /// Quando a mensagem mudou (animação "chega").
    pub mensagem_desde: Instant,
    pub reduzir: bool,
    /// Janela oculta/minimizada: nada anda e nenhum quadro é pedido.
    pub pausado: bool,
}

const RAIO_NO: f32 = 22.0;
const RAIO_SAT: f32 = 15.0;
const ORBITA: f32 = 84.0;
/// Raio médio do anel de grãos.
const ANEL: f32 = 36.0;
/// Grãos por anel (a maioria numa faixa fina; alguns soltos por fora, mais lentos).
const GRAOS: usize = 60;
/// Alcance do mouse sobre os grãos (pixels lógicos).
const RAIO_MOUSE: f32 = 86.0;
/// O nome fica fora do anel, do lado oposto às telas (gira junto com a órbita).
const NOME_DIST: f32 = ANEL + 10.0;
/// Altura e largura média de letra do nome (13,5 px), para estimar o tamanho do rótulo.
const NOME_ALTURA: f32 = 17.0;
const NOME_LETRA: f32 = 6.9;
/// Corpo do nó para as colisões (bola + anel) e de cada satélite (com o rótulo).
const CORPO_NO: f32 = ANEL + 8.0;
const CORPO_SAT: f32 = RAIO_SAT + 12.0;
/// Velocidade da órbita dos satélites (rad/s; uma volta em ~1 min).
const GIRO_ORBITA: f32 = 0.105;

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

/// Um grão do anel: anda no seu ângulo; o desvio (empurrado pelo mouse) volta por mola.
struct Grao {
    ang: f32,
    giro: f32,
    raio: f32,
    tam: f32,
    fase: f32,
    desvio: Vector,
    vdesvio: Vector,
    /// Brilho extra perto do mouse (0..1, suavizado).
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
    /// 0..1: o mouse está segurando o nó.
    segura: f32,
    graos: Vec<Grao>,
    /// Posição e "brota" de cada satélite, na ordem de `No::telas`.
    sats: Vec<(Point, f32)>,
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
                        ANEL + s.entre(4.0, 13.0)
                    } else {
                        ANEL + s.entre(-2.5, 2.5)
                    },
                    tam: if solto {
                        s.entre(0.5, 1.05)
                    } else {
                        s.entre(0.75, 1.65)
                    },
                    fase: s.entre(0.0, TAU),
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
            ang_nome: PI / 2.0,
            nome: (pos, 0.0),
        }
    }
}

/// Tudo o que anda no palco.
#[derive(Default)]
struct Palco {
    nos: HashMap<PeerId, NoVivo>,
    /// Tempo da simulação (só anda quando a simulação anda: sem saltos depois de pausa).
    t: f32,
    ultimo: Option<Instant>,
}

/// Onde a mensagem do meio fica (centro e semi-eixos da elipse que os nós evitam).
fn mensagem_area(tamanho: Size) -> (Point, Vector) {
    (
        Point::new(tamanho.width / 2.0, tamanho.height / 2.0 - 6.0),
        Vector::new((tamanho.width * 0.5).min(290.0), 46.0),
    )
}

/// A elipse das vagas, em volta da mensagem: centro e semi-eixos.
fn elipse(tamanho: Size) -> (Point, f32, f32) {
    (
        Point::new(tamanho.width / 2.0, tamanho.height / 2.0 + 8.0),
        (tamanho.width * 0.34).clamp(140.0, 420.0),
        (tamanho.height * 0.30).clamp(110.0, 260.0),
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
        (TAU / k as f32).min(0.8)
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
    // direção da normal da elipse; no centro exato, para baixo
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
    let m = 10.0;
    let mut a = Vector::new(0.0, 0.0);
    let k = 9.0;
    a.x += (r + m - p.x).max(0.0) * k;
    a.x -= (p.x - (tamanho.width - r - m)).max(0.0) * k;
    a.y += (r + m - p.y).max(0.0) * k;
    a.y -= (p.y - (tamanho.height - r - m)).max(0.0) * k;
    a
}

impl Palco {
    /// A casa de cada pessoa (na ordem de `g.nos`). As vagas da elipse vão para os nós na
    /// ordem em que eles já estão em volta do centro, girando o mínimo: quem chega ou sai
    /// não faz ninguém atravessar o palco (nem passar pela mensagem).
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

    /// Põe a simulação em dia com o grafo (entra quem chegou, sai quem saiu) e, se
    /// `dt > 0`, avança `dt` segundos.
    fn passo(&mut self, g: &Grafo, tamanho: Size, mouse: Option<Point>, dt: f32) {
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

        let parado = g.reduzir;
        if parado {
            // tudo no lugar, satélites virados para fora, grãos parados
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
            return;
        }

        // Passos de no máximo 1/60 s: com poucos quadros por segundo (a GPU ocupada com o
        // codificador, ou uma janela que voltou a aparecer) tudo anda no ritmo do relógio,
        // em vez de ficar em câmera lenta; e um salto grande não desmancha a física.
        let total = dt.clamp(0.0, 0.25);
        let n = ((total * 60.0).ceil() as usize).max(1);
        for _ in 0..n {
            self.avancar(g, tamanho, mouse, &casas, total / n as f32);
        }
        self.posicionar(g, 0.0, true);
    }

    /// Um passo da física (`dt` ≤ 1/60 s): passeio, colisões, órbita e o anel.
    fn avancar(
        &mut self,
        g: &Grafo,
        tamanho: Size,
        mouse: Option<Point>,
        casas: &[Point],
        dt: f32,
    ) {
        self.t += dt;
        let t = self.t;
        let amplitude = (tamanho.width.min(tamanho.height) * 0.075).clamp(18.0, 52.0);

        // satélites e nome na posição atual (entram nas colisões)
        self.posicionar(g, dt, true);

        // forças entre corpos: (pos do nó, corpos dele [centro, raio])
        let corpos: Vec<(PeerId, Vec<(Point, f32)>)> = g
            .nos
            .iter()
            .map(|no| {
                let v = &self.nos[&no.id];
                let mut c = vec![(v.pos, CORPO_NO), (v.nome.0, v.nome.1.max(10.0) + 2.0)];
                c.extend(v.sats.iter().map(|&(p, _)| (p, CORPO_SAT)));
                (no.id, c)
            })
            .collect();

        for (no, &casa) in g.nos.iter().zip(casas) {
            let v = self.nos.get_mut(&no.id).expect("inserido acima");
            // o mouse segura o nó (perto dele ou de uma tela dele)
            let perto = mouse.is_some_and(|m| {
                m.distance(v.pos) < CORPO_NO + 6.0
                    || v.sats.iter().any(|&(p, _)| m.distance(p) < RAIO_SAT + 12.0)
            });
            let alvo_segura = if perto { 1.0 } else { 0.0 };
            v.segura += (alvo_segura - v.segura) * (1.0 - (-dt * 7.0).exp());

            // passeio: um alvo em curvas lentas em volta da casa
            let f = v.fases;
            let passeio = Vector::new(
                (t * 0.13 + f[0]).sin() * amplitude + (t * 0.05 + f[1]).sin() * amplitude * 0.5,
                (t * 0.11 + f[2]).cos() * amplitude * 0.8
                    + (t * 0.045 + f[3]).cos() * amplitude * 0.4,
            );
            // a casa pode estar do outro lado da mensagem: o alvo vai pela elipse, no
            // máximo ~40° à frente do nó, em vez de cortar caminho pelo meio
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

            // colisões: cada corpo deste nó contra os corpos dos outros, mensagem e bordas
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
                    // escorrega pela borda da mensagem para o lado da casa, em vez de
                    // ficar parado entre a mola e o empurrão (um mínimo local)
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

            // segurado, o nó fica onde está (os outros é que desviam dele)
            a = a * (1.0 - v.segura) - v.vel * (1.9 + 14.0 * v.segura);
            v.vel += a * dt;
            let vel = (v.vel.x * v.vel.x + v.vel.y * v.vel.y).sqrt();
            if vel > 70.0 {
                v.vel *= 70.0 / vel;
            }
            v.pos += v.vel * dt;
            // nunca sai do palco, aconteça o que acontecer (janela pequena demais)
            let (mx, my) = (
                CORPO_NO.min(tamanho.width / 2.0),
                CORPO_NO.min(tamanho.height / 2.0),
            );
            v.pos.x = v.pos.x.clamp(mx, tamanho.width - mx);
            v.pos.y = v.pos.y.clamp(my, tamanho.height - my);

            v.orbita += v.sentido * GIRO_ORBITA * dt * (1.0 - v.segura);

            // o anel
            for gr in &mut v.graos {
                gr.ang += gr.giro * dt * (1.0 - 0.7 * v.segura);
                let r = gr.raio + 1.6 * (t * 0.8 + gr.fase).sin();
                let local = Vector::new(gr.ang.cos() * r, gr.ang.sin() * r);
                let mundo = v.pos + local + gr.desvio;
                let mut ac = gr.desvio * -22.0 - gr.vdesvio * 5.0;
                let mut luz = 0.0;
                if let Some(m) = mouse {
                    let d = mundo - m;
                    let dist = (d.x * d.x + d.y * d.y).sqrt();
                    if dist < RAIO_MOUSE && dist > 0.1 {
                        let s = 1.0 - dist / RAIO_MOUSE;
                        ac += d * (s * s * 2600.0 / dist);
                        luz = s;
                    }
                }
                gr.vdesvio += ac * dt;
                gr.desvio += gr.vdesvio * dt;
                let n = (gr.desvio.x * gr.desvio.x + gr.desvio.y * gr.desvio.y).sqrt();
                if n > 70.0 {
                    gr.desvio *= 70.0 / n;
                }
                gr.luz += (luz - gr.luz) * (1.0 - (-dt * 8.0).exp());
            }
        }
        self.posicionar(g, 0.0, true);
    }

    /// Satélites na órbita e o nome do lado oposto a eles. `suave`: o nome gira até o
    /// lado novo em vez de pular (com `dt` segundos).
    fn posicionar(&mut self, g: &Grafo, dt: f32, suave: bool) {
        let agora = Instant::now();
        for no in &g.nos {
            let Some(v) = self.nos.get_mut(&no.id) else {
                continue;
            };
            let k = no.telas.len();
            let espaco = espaco_sats(k);
            v.sats = no
                .telas
                .iter()
                .enumerate()
                .map(|(j, s)| {
                    let a = v.orbita + j as f32 * espaco;
                    let brota = movimento::progresso(s.nasceu, agora, 0.5, g.reduzir);
                    let r = ORBITA * (0.6 + 0.4 * brota);
                    (
                        Point::new(v.pos.x + a.cos() * r, v.pos.y + a.sin() * r),
                        brota,
                    )
                })
                .collect();
            // o nome: embaixo sem telas; com telas, do lado oposto ao meio delas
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

#[derive(Default)]
pub struct Estado {
    cursor: Option<Point>,
    palco: Palco,
    /// Satélite sob o cursor no último quadro (para redesenhar quando muda, mesmo parado).
    foco: Option<PeerId>,
    /// A mensagem do meio, que só muda quando o texto ou o tamanho mudam.
    mensagem: Cache,
    chave_mensagem: RefCell<Option<(String, String, u32, u32)>>,
}

impl Grafo {
    fn satelite_em<'a>(&'a self, estado: &Estado, p: Point) -> Option<&'a Satelite> {
        for no in &self.nos {
            let Some(v) = estado.palco.nos.get(&no.id) else {
                continue;
            };
            for (s, &(c, _)) in no.telas.iter().zip(&v.sats) {
                if c.distance(p) <= RAIO_SAT + 5.0 {
                    return Some(s);
                }
            }
        }
        None
    }

    fn desenhar_mensagem(&self, f: &mut Frame, tamanho: Size, chega: f32) {
        let dx = -8.0 * (1.0 - chega);
        let meio = Point::new(tamanho.width / 2.0 + dx, tamanho.height / 2.0 - 10.0);
        // um véu escuro em degraus por trás do texto, para ler por cima das partículas
        for k in 0..6 {
            let e = 1.0 + k as f32 * 0.22;
            f.fill(
                &Path::new(|b| {
                    b.ellipse(canvas::path::arc::Elliptical {
                        center: Point::new(tamanho.width / 2.0, meio.y + 4.0),
                        radii: Vector::new(230.0 * e, 34.0 * e),
                        rotation: iced::Radians(0.0),
                        start_angle: iced::Radians(0.0),
                        end_angle: iced::Radians(TAU),
                    })
                }),
                tema::alfa(tema::CHAO, 0.16 * chega),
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

/// Mensagem do grafo para o app.
#[derive(Debug, Clone)]
pub enum Acao {
    Assistir(PeerId),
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
        match evento {
            Event::Mouse(mouse::Event::CursorMoved { .. })
            | Event::Mouse(mouse::Event::CursorLeft) => {
                estado.cursor = cursor.position_in(limites);
                let foco = estado
                    .cursor
                    .and_then(|p| self.satelite_em(estado, p))
                    .map(|s| s.emissor);
                if foco != estado.foco {
                    estado.foco = foco;
                    // parado (reduzir movimento), o realce só aparece com um quadro novo
                    return Some(canvas::Action::request_redraw());
                }
                None
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let p = cursor.position_in(limites)?;
                let s = self.satelite_em(estado, p)?;
                if s.sua {
                    return None;
                }
                Some(canvas::Action::publish(M::from(Acao::Assistir(s.emissor))).and_capture())
            }
            Event::Window(iced::window::Event::RedrawRequested(agora)) => {
                let dt = match estado.palco.ultimo {
                    Some(u) if !self.pausado => agora.saturating_duration_since(u).as_secs_f32(),
                    _ => 0.0,
                };
                estado.palco.ultimo = Some(*agora);
                let mouse = estado.cursor;
                estado.palco.passo(self, limites.size(), mouse, dt);
                // as telas andam: com o cursor parado, uma pode chegar (ou sair) debaixo dele
                estado.foco = mouse
                    .and_then(|p| self.satelite_em(estado, p))
                    .map(|s| s.emissor);
                (!self.reduzir && !self.pausado && !self.nos.is_empty())
                    .then(canvas::Action::request_redraw)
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
        match cursor.position_in(limites) {
            Some(p) => match self.satelite_em(estado, p) {
                Some(s) if !s.sua => mouse::Interaction::Pointer,
                _ => mouse::Interaction::None,
            },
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

        // mensagem central ("chega": desliza da esquerda e aparece); depois, em cache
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
        // posição de cada nó (com a "chega": sobe 10 px enquanto aparece)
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
        let fluxo = if self.reduzir { 0.0 } else { t * 18.0 };

        // a ponte: de cada tela até quem está assistindo, tracejada na cor de quem transmite
        let centro = Point::new(tamanho.width / 2.0, tamanho.height / 2.0);
        for (no, &(_, sats, chega)) in self.nos.iter().zip(&vivos) {
            for (s, &(c, brota)) in no.telas.iter().zip(sats) {
                for &i in &s.vendo {
                    let Some(&(alvo, _, _)) = vivos.get(i) else {
                        continue;
                    };
                    // um arco que se afasta do centro do palco (não passa pela mensagem)
                    let meio = Point::new((c.x + alvo.x) / 2.0, (c.y + alvo.y) / 2.0);
                    let fora = meio - centro;
                    let nf = (fora.x * fora.x + fora.y * fora.y).sqrt();
                    let dir = if nf < 40.0 {
                        Vector::new(0.0, 1.0)
                    } else {
                        Vector::new(fora.x / nf, fora.y / nf)
                    };
                    let dist = c.distance(alvo);
                    let ctrl = meio + dir * (dist * 0.32 + 90.0);
                    let unit = |de: Point, para: Point| {
                        let v = para - de;
                        let n = (v.x * v.x + v.y * v.y).sqrt().max(1.0);
                        Vector::new(v.x / n, v.y / n)
                    };
                    let ini = c + unit(c, ctrl) * (RAIO_SAT + 4.0);
                    let fim = alvo + unit(alvo, ctrl) * (ANEL + 6.0);
                    f.stroke(
                        &Path::new(|b| {
                            b.move_to(ini);
                            b.quadratic_curve_to(ctrl, fim);
                        }),
                        Stroke {
                            line_dash: canvas::LineDash {
                                segments: &[5.0, 7.0],
                                offset: (1000.0 - fluxo % 1000.0) as usize,
                            },
                            ..Stroke::default()
                                .with_color(tema::alfa(no.cor, 0.45 * brota * chega))
                                .with_width(1.3)
                        },
                    );
                }
            }
        }

        let foco = estado.foco;
        for (no, &(centro_no, sats, chega)) in self.nos.iter().zip(&vivos) {
            let vivo = palco.nos.get(&no.id);
            // arestas até as telas
            for &(c, brota) in sats {
                let d = c - centro_no;
                let n = (d.x * d.x + d.y * d.y).sqrt().max(1.0);
                let u = Vector::new(d.x / n, d.y / n);
                f.stroke(
                    &Path::line(centro_no + u * (RAIO_NO + 3.0), c - u * RAIO_SAT),
                    Stroke::default()
                        .with_color(tema::alfa(no.cor, 0.3 * brota * chega))
                        .with_width(1.2),
                );
            }

            // o anel de grãos (agrupados em poucos caminhos: halo e três brilhos)
            if let Some(v) = vivo {
                anel(&mut f, centro_no, v, no.cor, chega, t, self.reduzir);
            }

            // a pessoa
            let r = RAIO_NO;
            f.fill(
                &Path::circle(centro_no, r + 6.0),
                tema::alfa(no.cor, 0.06 * chega),
            );
            f.fill(
                &Path::circle(centro_no, r),
                tema::alfa(tema::misturar(tema::SUP, no.cor, 0.16), chega),
            );
            f.stroke(
                &Path::circle(centro_no, r),
                Stroke::default()
                    .with_color(tema::alfa(no.cor, 0.7 * chega))
                    .with_width(1.5),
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
                size: 17.0.into(),
                font: tema::FONTE_600,
                align_x: text::Alignment::Center,
                align_y: alignment::Vertical::Center,
                ..Text::default()
            });
            let pos_nome = match vivo {
                Some(v) => v.nome.0 + (centro_no - v.pos),
                None => Point::new(centro_no.x, centro_no.y + NOME_DIST + NOME_ALTURA / 2.0),
            };
            f.fill_text(Text {
                content: texto_nome(no),
                position: pos_nome,
                color: tema::alfa(tema::GEADA, 0.92 * chega),
                size: 13.5.into(),
                font: tema::FONTE_500,
                align_x: text::Alignment::Center,
                align_y: alignment::Vertical::Center,
                ..Text::default()
            });

            // as telas dela
            for (s, &(c, brota)) in no.telas.iter().zip(sats) {
                let em_foco = foco == Some(s.emissor) && !s.sua;
                let rs = RAIO_SAT * brota * if em_foco { 1.12 } else { 1.0 };
                if rs < 0.5 {
                    continue;
                }
                if em_foco || s.assistindo {
                    f.fill(&Path::circle(c, rs + 7.0), tema::alfa(no.cor, 0.14));
                }
                f.fill(
                    &Path::circle(c, rs),
                    tema::misturar(tema::CHAO, no.cor, if em_foco { 0.34 } else { 0.22 }),
                );
                f.stroke(
                    &Path::circle(c, rs),
                    Stroke::default().with_color(no.cor).with_width(if em_foco {
                        2.0
                    } else {
                        1.5
                    }),
                );
                icone(
                    &mut f,
                    c,
                    rs * 0.55,
                    s.camera,
                    tema::alfa(tema::GEADA, brota),
                );
                let rotulo = match s.altura {
                    Some(h) => format!("{h}p"),
                    None => "…".into(),
                };
                f.fill_text(Text {
                    content: rotulo,
                    position: Point::new(c.x, c.y + rs + 5.0),
                    color: tema::alfa(tema::APAGADO, brota),
                    size: 11.5.into(),
                    font: tema::FONTE_500,
                    align_x: text::Alignment::Center,
                    align_y: alignment::Vertical::Top,
                    ..Text::default()
                });
            }
        }
        vec![mensagem, f.into_geometry()]
    }
}

/// O anel de um nó: um traço finíssimo da órbita, os grãos em três níveis de brilho e um
/// brilho em volta só dos grãos acesos (um caminho por nível, em vez de um por grão).
fn anel(f: &mut Frame, centro: Point, v: &NoVivo, cor: Color, chega: f32, t: f32, reduzir: bool) {
    const NIVEIS: [f32; 3] = [0.3, 0.58, 0.95];
    let escala = 0.55 + 0.45 * chega;
    f.stroke(
        &Path::circle(centro, ANEL * escala),
        Stroke::default()
            .with_color(tema::alfa(cor, 0.07 * chega))
            .with_width(1.0),
    );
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

#[cfg(test)]
mod testes {
    use super::*;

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
                    }],
                })
                .collect(),
            titulo: "x".into(),
            subtitulo: "y".into(),
            mensagem_desde: agora,
            reduzir,
            pausado: false,
        }
    }

    #[test]
    fn nos_andam_ficam_no_palco_e_nao_se_sobrepoem() {
        let g = grafo(5, false);
        let tamanho = Size::new(980.0, 748.0);
        let mut p = Palco::default();
        p.passo(&g, tamanho, None, 0.0);
        let inicio: Vec<Point> = g.nos.iter().map(|n| p.nos[&n.id].pos).collect();
        for _ in 0..(60 * 40) {
            p.passo(&g, tamanho, None, 1.0 / 60.0);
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
        // 10 s a 60 quadros/s e 10 s a 5 quadros/s (GPU ocupada) dão o mesmo lugar
        let g = grafo(3, false);
        let tamanho = Size::new(980.0, 748.0);
        let mut rapido = Palco::default();
        let mut lento = Palco::default();
        for _ in 0..600 {
            rapido.passo(&g, tamanho, None, 1.0 / 60.0);
        }
        for _ in 0..50 {
            lento.passo(&g, tamanho, None, 0.2);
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
        // a pessoa 2 está sozinha (embaixo da mensagem); chegam 1 e 3 e, pela ordem da
        // lista, a vaga de cima seria dela: ela não pode cruzar a mensagem para chegar lá
        let tamanho = Size::new(980.0, 748.0);
        let mut g = grafo(3, false);
        let todos = g.nos.clone();
        g.nos = vec![todos[1].clone()];
        let mut p = Palco::default();
        for _ in 0..(60 * 5) {
            p.passo(&g, tamanho, None, 1.0 / 60.0);
        }
        let (c, _) = mensagem_area(tamanho);
        assert!(p.nos[&2].pos.y > c.y);
        g.nos = todos;
        for _ in 0..(60 * 30) {
            p.passo(&g, tamanho, None, 1.0 / 60.0);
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
        p.passo(&g, tamanho, None, 0.0);
        let centro = p.nos[&1].pos;
        let mouse = Some(centro + Vector::new(ANEL, 0.0));
        for _ in 0..30 {
            p.passo(&g, tamanho, mouse, 1.0 / 60.0);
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
            p.passo(&g, tamanho, None, 1.0 / 60.0);
        }
        assert!(desvio(&p) < 1.0, "os grãos deviam voltar ao anel");
    }

    #[test]
    fn mouse_segura_o_no_e_o_clique_acerta_a_tela() {
        let g = grafo(2, false);
        let tamanho = Size::new(900.0, 700.0);
        let mut estado = Estado::default();
        estado.palco.passo(&g, tamanho, None, 0.0);
        for _ in 0..60 {
            estado.palco.passo(&g, tamanho, None, 1.0 / 60.0);
        }
        let sat = estado.palco.nos[&1].sats[0].0;
        for _ in 0..(60 * 4) {
            estado.palco.passo(&g, tamanho, Some(sat), 1.0 / 60.0);
        }
        let depois = estado.palco.nos[&1].sats[0].0;
        assert!(estado.palco.nos[&1].segura > 0.95);
        // segurado, o satélite fica debaixo do cursor e o clique acerta
        assert!(depois.distance(sat) < RAIO_SAT, "{sat:?} -> {depois:?}");
        let s = g.satelite_em(&estado, sat).expect("satélite sob o cursor");
        assert_eq!(s.emissor, 100);
    }

    #[test]
    fn reduzir_movimento_deixa_tudo_parado() {
        let g = grafo(3, true);
        let tamanho = Size::new(900.0, 700.0);
        let mut p = Palco::default();
        p.passo(&g, tamanho, None, 0.0);
        let antes: Vec<Point> = g.nos.iter().map(|n| p.nos[&n.id].pos).collect();
        let mouse = Some(antes[0]);
        for _ in 0..120 {
            p.passo(&g, tamanho, mouse, 1.0 / 60.0);
        }
        let depois: Vec<Point> = g.nos.iter().map(|n| p.nos[&n.id].pos).collect();
        assert_eq!(antes, depois);
        assert!(p.nos[&1]
            .graos
            .iter()
            .all(|g| g.desvio == Vector::new(0.0, 0.0)));
    }
}
