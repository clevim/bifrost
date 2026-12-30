//! O palco sem tela aberta: a mensagem ("A ponte está vazia" / "Uma tela no ar") e o
//! grafo de pessoas por cima das partículas. Cada pessoa é um nó com a bola colorida
//! (cor de `CORES` pelo hash do id, como na web); as telas dela são satélites da mesma
//! cor; clicar num satélite abre a transmissão.
//!
//! O grafo flutua devagar (cada nó com fase própria) e os nós novos chegam com as
//! animações da web: a pessoa "chega" (sobe e aparece) e a tela "brota" (cresce do zero).

use std::f32::consts::{PI, TAU};
use std::time::Instant;

use iced::alignment;
use iced::mouse;
use iced::widget::canvas::{self, Frame, Geometry, Path, Stroke, Text};
use iced::widget::text;
use iced::{Color, Event, Point, Rectangle, Renderer, Size, Theme, Vector};

use crate::motor::PeerId;
use crate::{movimento, tema};

#[derive(Debug, Clone)]
pub struct No {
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
    pub pausado: bool,
}

#[derive(Debug, Default)]
pub struct Estado {
    cursor: Option<Point>,
}

const RAIO_NO: f32 = 22.0;
const RAIO_SAT: f32 = 15.0;
const ORBITA: f32 = 76.0;

struct Posicao {
    centro: Point,
    sats: Vec<(Point, f32)>,
}

impl Grafo {
    /// Onde cada nó e satélite está em `agora` (o mesmo cálculo para desenhar e clicar).
    fn posicoes(&self, tamanho: Size, agora: Instant, base: Instant) -> Vec<Posicao> {
        let n = self.nos.len().max(1) as f32;
        let centro = Point::new(tamanho.width / 2.0, tamanho.height / 2.0 + 8.0);
        let rx = (tamanho.width * 0.34).clamp(140.0, 420.0);
        let ry = (tamanho.height * 0.30).clamp(110.0, 260.0);
        let t = if self.reduzir || self.pausado {
            0.0
        } else {
            movimento::decorrido(base, agora)
        };
        self.nos
            .iter()
            .enumerate()
            .map(|(i, no)| {
                // de baixo, no sentido horário: 1 pessoa fica embaixo da mensagem
                let ang = PI / 2.0 + TAU * i as f32 / n + if n > 1.0 { PI / n } else { 0.0 };
                let fase = i as f32 * 1.7;
                let flutua =
                    Vector::new((t * 0.21 + fase).sin() * 6.0, (t * 0.27 + fase).cos() * 5.0);
                let mut c =
                    Point::new(centro.x + ang.cos() * rx, centro.y + ang.sin() * ry) + flutua;
                // "chega": sobe 10 px enquanto aparece
                let chega = movimento::progresso(no.chegou, agora, 0.5, self.reduzir);
                c.y += 10.0 * (1.0 - chega);
                // satélites viram para fora do centro
                let fora = (c.y - centro.y).atan2(c.x - centro.x);
                let k = no.telas.len() as f32;
                let sats = no
                    .telas
                    .iter()
                    .enumerate()
                    .map(|(j, s)| {
                        let abre = 0.75;
                        let a = fora
                            + (j as f32 - (k - 1.0) / 2.0) * abre
                            + (t * 0.15 + fase).sin() * 0.06;
                        let brota = movimento::progresso(s.nasceu, agora, 0.5, self.reduzir);
                        let r = ORBITA * (0.6 + 0.4 * brota);
                        (Point::new(c.x + a.cos() * r, c.y + a.sin() * r), brota)
                    })
                    .collect();
                Posicao { centro: c, sats }
            })
            .collect()
    }

    fn satelite_em(
        &self,
        p: Point,
        tamanho: Size,
        agora: Instant,
        base: Instant,
    ) -> Option<&Satelite> {
        let pos = self.posicoes(tamanho, agora, base);
        for (no, ps) in self.nos.iter().zip(&pos) {
            for (s, (c, _)) in no.telas.iter().zip(&ps.sats) {
                if c.distance(p) <= RAIO_SAT + 4.0 {
                    return Some(s);
                }
            }
        }
        None
    }
}

/// Relógio comum do flutuar (fica igual entre reconstruções da interface).
fn base() -> Instant {
    use std::sync::OnceLock;
    static B: OnceLock<Instant> = OnceLock::new();
    *B.get_or_init(Instant::now)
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
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                estado.cursor = cursor.position_in(limites);
                None
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let p = cursor.position_in(limites)?;
                let s = self.satelite_em(p, limites.size(), Instant::now(), base())?;
                if s.sua {
                    return None;
                }
                Some(canvas::Action::publish(M::from(Acao::Assistir(s.emissor))).and_capture())
            }
            Event::Window(iced::window::Event::RedrawRequested(_))
                if !self.reduzir && !self.pausado && !self.nos.is_empty() =>
            {
                Some(canvas::Action::request_redraw())
            }
            _ => None,
        }
    }

    fn mouse_interaction(
        &self,
        _: &Estado,
        limites: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        match cursor.position_in(limites) {
            Some(p) => match self.satelite_em(p, limites.size(), Instant::now(), base()) {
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
        let mut f = Frame::new(renderer, limites.size());
        let tamanho = limites.size();

        // mensagem central ("chega": desliza da esquerda e aparece)
        let chega = movimento::progresso(self.mensagem_desde, agora, 0.5, self.reduzir);
        let dx = -8.0 * (1.0 - chega);
        let meio = Point::new(tamanho.width / 2.0 + dx, tamanho.height / 2.0 - 10.0);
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

        let pos = self.posicoes(tamanho, agora, base());
        // a ponte: de cada tela até quem está assistindo, tracejada na cor de quem transmite
        for (no, p) in self.nos.iter().zip(&pos) {
            for (s, &(c, brota)) in no.telas.iter().zip(&p.sats) {
                for &i in &s.vendo {
                    let Some(alvo) = pos.get(i) else { continue };
                    // um arco que se afasta do centro do palco (não passa pela mensagem)
                    let meio = Point::new((c.x + alvo.centro.x) / 2.0, (c.y + alvo.centro.y) / 2.0);
                    let centro = Point::new(tamanho.width / 2.0, tamanho.height / 2.0);
                    let fora = meio - centro;
                    let nf = (fora.x * fora.x + fora.y * fora.y).sqrt();
                    let dir = if nf < 40.0 {
                        Vector::new(0.0, 1.0)
                    } else {
                        Vector::new(fora.x / nf, fora.y / nf)
                    };
                    let dist = c.distance(alvo.centro);
                    let ctrl = meio + dir * (dist * 0.32 + 90.0);
                    let unit = |de: Point, para: Point| {
                        let v = para - de;
                        let n = (v.x * v.x + v.y * v.y).sqrt().max(1.0);
                        Vector::new(v.x / n, v.y / n)
                    };
                    let ini = c + unit(c, ctrl) * (RAIO_SAT + 4.0);
                    let fim = alvo.centro + unit(alvo.centro, ctrl) * (RAIO_NO + 6.0);
                    let fluxo = if self.reduzir || self.pausado {
                        0.0
                    } else {
                        movimento::decorrido(base(), agora) * 18.0
                    };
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
                                .with_color(tema::alfa(no.cor, 0.45 * brota))
                                .with_width(1.3)
                        },
                    );
                }
            }
        }
        let foco = estado
            .cursor
            .and_then(|p| self.satelite_em(p, tamanho, agora, base()))
            .map(|s| s.emissor);

        for (no, p) in self.nos.iter().zip(&pos) {
            let chega = movimento::progresso(no.chegou, agora, 0.5, self.reduzir);
            // arestas
            for (c, brota) in &p.sats {
                let a = (p.centro.y - c.y).atan2(p.centro.x - c.x);
                let ini = Point::new(c.x + a.cos() * RAIO_SAT, c.y + a.sin() * RAIO_SAT);
                let fim = Point::new(
                    p.centro.x - a.cos() * RAIO_NO,
                    p.centro.y - a.sin() * RAIO_NO,
                );
                f.stroke(
                    &Path::line(ini, fim),
                    Stroke::default()
                        .with_color(tema::alfa(no.cor, 0.35 * brota * chega))
                        .with_width(1.2),
                );
            }
            // a pessoa
            let r = RAIO_NO;
            f.fill(
                &Path::circle(p.centro, r + 6.0),
                tema::alfa(no.cor, 0.06 * chega),
            );
            f.fill(
                &Path::circle(p.centro, r),
                tema::alfa(tema::misturar(tema::SUP, no.cor, 0.16), chega),
            );
            f.stroke(
                &Path::circle(p.centro, r),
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
                position: p.centro,
                color: tema::alfa(no.cor, chega),
                size: 17.0.into(),
                font: tema::FONTE_600,
                align_x: text::Alignment::Center,
                align_y: alignment::Vertical::Center,
                ..Text::default()
            });
            let nome = if no.voce {
                format!("{} (você)", no.nome)
            } else {
                no.nome.clone()
            };
            f.fill_text(Text {
                content: nome,
                position: Point::new(p.centro.x, p.centro.y + r + 8.0),
                color: tema::alfa(tema::GEADA, 0.92 * chega),
                size: 13.5.into(),
                font: tema::FONTE_500,
                align_x: text::Alignment::Center,
                align_y: alignment::Vertical::Top,
                ..Text::default()
            });

            // as telas dela
            for (s, &(c, brota)) in no.telas.iter().zip(&p.sats) {
                let c = &c;
                let em_foco = foco == Some(s.emissor);
                let rs = RAIO_SAT * brota * if em_foco { 1.12 } else { 1.0 };
                if rs < 0.5 {
                    continue;
                }
                if em_foco || s.assistindo {
                    f.fill(&Path::circle(*c, rs + 7.0), tema::alfa(no.cor, 0.14));
                }
                f.fill(
                    &Path::circle(*c, rs),
                    tema::misturar(tema::CHAO, no.cor, if em_foco { 0.34 } else { 0.22 }),
                );
                f.stroke(
                    &Path::circle(*c, rs),
                    Stroke::default().with_color(no.cor).with_width(if em_foco {
                        2.0
                    } else {
                        1.5
                    }),
                );
                icone(
                    &mut f,
                    *c,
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
        vec![f.into_geometry()]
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
