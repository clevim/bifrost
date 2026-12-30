//! O espectro, que significa uma coisa só: AO VIVO.
//!
//! - [`Faixa`]: a faixa de 2 px sob o cabeçalho, que corre da esquerda quando você entra
//!   no ar (`transform: scaleX` com `cubic-bezier(.2,.7,.2,1)` em .6 s na web);
//! - [`Varredura`]: a borda do cartão "Sua tela", que se desenha da esquerda para a
//!   direita (`clip-path: inset(0 100% 0 0)` → `inset(0)` em .8 s);
//! - [`Vu`]: o medidor do som.

use std::time::Instant;

use iced::mouse;
use iced::widget::canvas::{self, gradient, Fill, Frame, Geometry, Gradient, Path, Stroke};
use iced::{Point, Rectangle, Renderer, Size, Theme};

use crate::{movimento, tema};

fn espectro(inicio: Point, fim: Point, alfa: f32) -> Gradient {
    let mut g = gradient::Linear::new(inicio, fim);
    for (o, c) in tema::ESPECTRO {
        g = g.add_stop(o, tema::alfa(c, alfa));
    }
    Gradient::Linear(g)
}

/// Quanto do espectro aparece (0..1), dado quando o "no ar" mudou.
pub fn quanto(
    mudou: Option<Instant>,
    no_ar: bool,
    agora: Instant,
    duracao: f32,
    reduzir: bool,
    curva: fn(f32) -> f32,
) -> f32 {
    let p = match mudou {
        Some(t) if !reduzir => curva(movimento::linear(t, agora, duracao)),
        _ => 1.0,
    };
    if no_ar {
        p
    } else {
        1.0 - p
    }
}

pub fn curva_faixa(t: f32) -> f32 {
    movimento::bezier(0.2, 0.7, 0.2, 1.0, t)
}

/// A linha do cabeçalho com o espectro por cima.
#[derive(Debug, Clone, Copy)]
pub struct Faixa {
    pub progresso: f32,
}

impl<M> canvas::Program<M> for Faixa {
    type State = ();

    fn draw(
        &self,
        _: &(),
        r: &Renderer,
        _: &Theme,
        b: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut f = Frame::new(r, b.size());
        f.fill_rectangle(Point::ORIGIN, Size::new(b.width, 1.0), tema::LINHA);
        let w = b.width * self.progresso.clamp(0.0, 1.0);
        if w > 0.5 {
            f.fill_rectangle(
                Point::ORIGIN,
                Size::new(w, b.height),
                Fill {
                    style: canvas::Style::Gradient(espectro(
                        Point::ORIGIN,
                        Point::new(b.width, 0.0),
                        1.0,
                    )),
                    ..Fill::default()
                },
            );
        }
        vec![f.into_geometry()]
    }
}

/// A borda em espectro do cartão "Sua tela".
#[derive(Debug, Clone, Copy)]
pub struct Varredura {
    pub progresso: f32,
}

impl<M> canvas::Program<M> for Varredura {
    type State = ();

    fn draw(
        &self,
        _: &(),
        r: &Renderer,
        _: &Theme,
        b: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut f = Frame::new(r, b.size());
        let p = self.progresso.clamp(0.0, 1.0);
        if p > 0.002 {
            let caminho = Path::rounded_rectangle(
                Point::new(0.75, 0.75),
                Size::new(b.width - 1.5, b.height - 1.5),
                (tema::RAIO + 1.0).into(),
            );
            let traco = Stroke {
                style: canvas::Style::Gradient(espectro(
                    Point::ORIGIN,
                    Point::new(b.width, 0.0),
                    1.0,
                )),
                width: 1.5,
                ..Stroke::default()
            };
            // um brilho largo e fraco por baixo do traço
            let brilho = Stroke {
                style: canvas::Style::Gradient(espectro(
                    Point::ORIGIN,
                    Point::new(b.width, 0.0),
                    0.16,
                )),
                width: 5.0,
                ..Stroke::default()
            };
            let recorte = Rectangle::new(Point::ORIGIN, Size::new(b.width * p, b.height));
            f.with_clip(recorte, |f| {
                f.stroke(&caminho, brilho);
                f.stroke(&caminho, traco);
            });
        }
        vec![f.into_geometry()]
    }
}

/// O medidor do som: barra fina que sobe rápido e desce devagar (o app suaviza o valor).
#[derive(Debug, Clone, Copy)]
pub struct Vu {
    pub nivel: f32,
    pub mudo: bool,
}

impl<M> canvas::Program<M> for Vu {
    type State = ();

    fn draw(
        &self,
        _: &(),
        r: &Renderer,
        _: &Theme,
        b: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut f = Frame::new(r, b.size());
        let raio = (b.height / 2.0).into();
        f.fill(
            &Path::rounded_rectangle(Point::ORIGIN, b.size(), raio),
            tema::SUP2,
        );
        // escala perceptual (o pico em dB, de -48 a 0)
        let db = 20.0 * self.nivel.max(1e-5).log10();
        let n = ((db + 48.0) / 48.0).clamp(0.0, 1.0);
        let w = b.width * n;
        if w > 1.0 && !self.mudo {
            let cor = if n > 0.92 { tema::ALERTA } else { tema::OK };
            f.fill(
                &Path::rounded_rectangle(Point::ORIGIN, Size::new(w, b.height), raio),
                cor,
            );
        }
        vec![f.into_geometry()]
    }
}
