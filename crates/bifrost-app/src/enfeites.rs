//! O espectro, que significa uma coisa só: AO VIVO.
//!
//! - [`Faixa`]: a faixa de 2 px sob o cabeçalho, que corre da esquerda quando você entra
//!   no ar (`transform: scaleX` com `cubic-bezier(.2,.7,.2,1)` em .6 s na web);
//! - [`Varredura`]: a borda do cartão "Sua tela", que se desenha da esquerda para a
//!   direita (`clip-path: inset(0 100% 0 0)` → `inset(0)` em .8 s);
//! - [`Vu`]: o medidor do som. O nível chega por eventos (~15 por segundo); se eles
//!   param (o programa ficou em silêncio e o PipeWire parou de mandar blocos, ou a
//!   transmissão caiu), a barra cai sozinha em vez de ficar parada no último valor.

use std::time::{Duration, Instant};

use iced::mouse;
use iced::widget::canvas::{self, gradient, Fill, Frame, Geometry, Gradient, Path, Stroke};
use iced::{Event, Point, Rectangle, Renderer, Size, Theme};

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

/// O que o medidor mostra: o último nível recebido, caindo se nada novo chega.
#[derive(Debug, Default)]
pub struct EstadoVu {
    visto: f32,
    desde: Option<Instant>,
    exibido: f32,
}

/// Sem nível novo por este tempo, a barra começa a cair (os eventos vêm a cada ~66 ms).
const VU_SEGURA: Duration = Duration::from_millis(180);
/// Constante de tempo da queda (s).
const VU_QUEDA: f32 = 0.25;

impl EstadoVu {
    /// Atualiza com o nível de agora e diz quando o próximo quadro é preciso.
    fn atualizar(&mut self, nivel: f32, agora: Instant) -> Option<Instant> {
        if nivel != self.visto || self.desde.is_none() {
            self.visto = nivel;
            self.desde = Some(agora);
        }
        let desde = self.desde.unwrap_or(agora);
        let idade = agora.saturating_duration_since(desde);
        if idade <= VU_SEGURA {
            self.exibido = nivel;
            return (nivel > 0.0).then_some(desde + VU_SEGURA);
        }
        let s = (idade - VU_SEGURA).as_secs_f32();
        self.exibido = nivel * (-s / VU_QUEDA).exp();
        if self.exibido < 1e-4 {
            self.exibido = 0.0;
            None
        } else {
            Some(agora)
        }
    }
}

impl<M> canvas::Program<M> for Vu {
    type State = EstadoVu;

    fn update(
        &self,
        estado: &mut EstadoVu,
        evento: &Event,
        _: Rectangle,
        _: mouse::Cursor,
    ) -> Option<canvas::Action<M>> {
        let Event::Window(iced::window::Event::RedrawRequested(agora)) = evento else {
            return None;
        };
        let proximo = estado.atualizar(if self.mudo { 0.0 } else { self.nivel }, *agora)?;
        Some(if proximo <= *agora {
            canvas::Action::request_redraw()
        } else {
            canvas::Action::request_redraw_at(proximo)
        })
    }

    fn draw(
        &self,
        estado: &EstadoVu,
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
        let db = 20.0 * estado.exibido.max(1e-5).log10();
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

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn vu_cai_sozinho_quando_os_niveis_param() {
        let t0 = Instant::now();
        let mut e = EstadoVu::default();
        assert!(e.atualizar(0.8, t0).is_some());
        assert_eq!(e.exibido, 0.8);
        // logo depois, ainda segura o valor
        e.atualizar(0.8, t0 + Duration::from_millis(100));
        assert_eq!(e.exibido, 0.8);
        // sem nível novo, cai e para de pedir quadros
        e.atualizar(0.8, t0 + Duration::from_millis(600));
        assert!(e.exibido < 0.8 * 0.25);
        assert!(e.atualizar(0.8, t0 + Duration::from_secs(10)).is_none());
        assert_eq!(e.exibido, 0.0);
        // nível novo: sobe na hora
        e.atualizar(0.5, t0 + Duration::from_secs(11));
        assert_eq!(e.exibido, 0.5);
    }
}
