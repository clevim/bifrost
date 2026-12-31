//! O espectro, que significa uma coisa só: AO VIVO.
//!
//! - [`Faixa`]: a faixa de 2 px sob o cabeçalho, que corre da esquerda quando você entra
//!   no ar (`transform: scaleX` com `cubic-bezier(.2,.7,.2,1)` em .6 s na web);
//! - [`Varredura`]: a borda do cartão "Sua tela", que se desenha da esquerda para a
//!   direita (`clip-path: inset(0 100% 0 0)` → `inset(0)` em .8 s);
//! - [`Vu`]: o medidor do som. O nível chega por eventos (~15 por segundo); se eles
//!   param (o programa ficou em silêncio e o PipeWire parou de mandar blocos, ou a
//!   transmissão caiu), a barra cai sozinha em vez de ficar parada no último valor.

use std::f32::consts::TAU;
use std::time::{Duration, Instant};

use iced::alignment;
use iced::mouse;
use iced::widget::canvas::{self, gradient, Fill, Frame, Geometry, Gradient, Path, Stroke, Text};
use iced::widget::text;
use iced::{window, Color, Event, Point, Rectangle, Renderer, Size, Theme};

use crate::motor::PeerId;
use crate::{movimento, tema, Message};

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

/// Ping de partículas exibido sobre um vídeo.
#[derive(Debug, Clone)]
pub struct PingOverlay {
    pub nome: String,
    pub cor: Color,
    pub x: f32,
    pub y: f32,
    pub criado: Instant,
}

/// Reação flutuante exibida sobre um vídeo.
#[derive(Debug, Clone)]
pub struct ReacaoOverlay {
    pub id: u64,
    pub nome: String,
    pub cor: Color,
    pub tipo: u8,
    pub criado: Instant,
}

pub const DURACAO_PING_S: f32 = 2.2;
pub const DURACAO_REACAO_S: f32 = 2.6;

/// Camada leve sobre cada tile de vídeo:
/// - clique direito aponta um ponto na tela (`Message::PingTela`);
/// - clique esquerdo em janela PiP sem moldura permite arrastar a janela (`Message::ArrastarJanela`);
/// - só pede redesenho enquanto há algum ping ou reação ativa (custo zero ocioso).
#[derive(Debug, Clone)]
pub struct OverlayTile {
    pub emissor_ping: Option<PeerId>,
    pub arrastar_janela: Option<window::Id>,
    pub pings: Vec<PingOverlay>,
    pub reacoes: Vec<ReacaoOverlay>,
    pub pausado: bool,
    pub reduzir: bool,
}

impl canvas::Program<Message> for OverlayTile {
    type State = ();

    fn update(
        &self,
        _: &mut (),
        evento: &Event,
        limites: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        match evento {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)) => {
                let emissor = self.emissor_ping?;
                let p = cursor.position_in(limites)?;
                if limites.width > 1.0 && limites.height > 1.0 {
                    let x = (p.x / limites.width).clamp(0.0, 1.0);
                    let y = (p.y / limites.height).clamp(0.0, 1.0);
                    return Some(
                        canvas::Action::publish(Message::PingTela(emissor, x, y)).and_capture(),
                    );
                }
                None
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let wid = self.arrastar_janela?;
                let p = cursor.position_in(limites)?;
                // Deixa a faixa inferior livre para a barra de controles do tile.
                if p.y < (limites.height - 54.0).max(0.0) {
                    return Some(canvas::Action::publish(Message::ArrastarJanela(wid)));
                }
                None
            }
            Event::Window(window::Event::RedrawRequested(agora)) => {
                if self.pausado {
                    return None;
                }
                let tem_ativo = self
                    .pings
                    .iter()
                    .any(|p| movimento::decorrido(p.criado, *agora) < DURACAO_PING_S)
                    || self
                        .reacoes
                        .iter()
                        .any(|r| movimento::decorrido(r.criado, *agora) < DURACAO_REACAO_S);
                if tem_ativo {
                    Some(canvas::Action::request_redraw_at(
                        *agora + crate::particulas::ate_o_proximo(60.0),
                    ))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        _: &(),
        renderer: &Renderer,
        _: &Theme,
        limites: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<Geometry> {
        let agora = Instant::now();
        let mut f = Frame::new(renderer, limites.size());

        // 1. Pings na tela (anéis aurora expansivos + faíscas orbitando + nome)
        for p in &self.pings {
            let idade = movimento::decorrido(p.criado, agora);
            if idade >= DURACAO_PING_S {
                continue;
            }
            let u = (idade / DURACAO_PING_S).clamp(0.0, 1.0);
            let fade = if u < 0.12 {
                u / 0.12
            } else {
                (1.0 - ((u - 0.12) / 0.88)).powi(2)
            };
            let cx = p.x.clamp(0.0, 1.0) * limites.width;
            let cy = p.y.clamp(0.0, 1.0) * limites.height;
            let c = Point::new(cx, cy);

            for onda in 0..2 {
                let lu = ((u * 1.35) - onda as f32 * 0.22).clamp(0.0, 1.0);
                if lu <= 0.0 || lu >= 1.0 {
                    continue;
                }
                let r = 8.0 + movimento::sai(lu) * 44.0;
                let a = (1.0 - lu) * (1.0 - lu) * 0.78 * fade;
                f.stroke(
                    &Path::circle(c, r),
                    Stroke::default()
                        .with_color(tema::alfa(p.cor, a))
                        .with_width(2.2 * (1.0 - 0.45 * lu)),
                );
            }
            f.fill(&Path::circle(c, 5.5), tema::alfa(p.cor, 0.9 * fade));
            f.fill(&Path::circle(c, 2.5), tema::alfa(tema::GEADA, 0.95 * fade));

            if !self.reduzir {
                let mut graos = canvas::path::Builder::new();
                for k in 0..8 {
                    let ang = TAU * k as f32 / 8.0 + idade * 2.4;
                    let rr = 10.0 + movimento::sai(u) * (24.0 + (k % 3) as f32 * 7.0);
                    let pt = Point::new(c.x + ang.cos() * rr, c.y + ang.sin() * rr);
                    graos.circle(pt, (2.4 - u * 1.4).max(0.6));
                }
                f.fill(&graos.build(), tema::alfa(p.cor, 0.85 * fade));
            }

            let largura_tag = (p.nome.chars().count() as f32 * 7.2 + 16.0).clamp(42.0, 180.0);
            let tx = (cx + 14.0).min((limites.width - largura_tag - 8.0).max(8.0));
            let ty = (cy - 12.0).clamp(8.0, (limites.height - 28.0).max(8.0));
            f.fill(
                &Path::rounded_rectangle(
                    Point::new(tx, ty),
                    Size::new(largura_tag, 22.0),
                    11.0.into(),
                ),
                tema::alfa(tema::CHAO, 0.82 * fade),
            );
            f.stroke(
                &Path::rounded_rectangle(
                    Point::new(tx, ty),
                    Size::new(largura_tag, 22.0),
                    11.0.into(),
                ),
                Stroke::default()
                    .with_color(tema::alfa(p.cor, 0.72 * fade))
                    .with_width(1.2),
            );
            f.fill_text(Text {
                content: p.nome.clone(),
                position: Point::new(tx + largura_tag * 0.5, ty + 11.0),
                color: tema::alfa(tema::GEADA, 0.96 * fade),
                size: 11.5.into(),
                font: tema::FONTE_600,
                align_x: text::Alignment::Center,
                align_y: alignment::Vertical::Center,
                ..Text::default()
            });
        }

        // 2. Reações subindo no canto direito do vídeo
        for r in &self.reacoes {
            let idade = movimento::decorrido(r.criado, agora);
            if idade >= DURACAO_REACAO_S {
                continue;
            }
            let u = (idade / DURACAO_REACAO_S).clamp(0.0, 1.0);
            let sobe = movimento::sai(u);
            let fade = if u < 0.12 {
                u / 0.12
            } else {
                (1.0 - ((u - 0.12) / 0.88)).powf(1.6)
            };
            let faixa = ((r.id % 5) as f32 - 2.0) * 14.0;
            let osc = if self.reduzir {
                0.0
            } else {
                (idade * 3.8 + r.id as f32).sin() * 10.0
            };
            let x = (limites.width - 42.0 + faixa + osc).clamp(24.0, (limites.width - 24.0).max(24.0));
            let y = (limites.height - 56.0) - sobe * (limites.height * 0.42).clamp(90.0, 240.0);
            let c = Point::new(x, y);

            f.fill(&Path::circle(c, 16.0), tema::alfa(r.cor, 0.22 * fade));
            f.fill(&Path::circle(c, 12.0), tema::alfa(tema::CHAO, 0.72 * fade));
            f.stroke(
                &Path::circle(c, 12.0),
                Stroke::default()
                    .with_color(tema::alfa(r.cor, 0.88 * fade))
                    .with_width(1.4),
            );
            desenhar_simbolo_reacao(&mut f, c, 6.2, r.tipo, tema::alfa(r.cor, fade));
            if !self.reduzir {
                for k in 1..=3 {
                    let fk = k as f32;
                    let pt = Point::new(
                        c.x - osc * 0.18 * fk + (fk * 1.9 + idade * 5.0).cos() * 4.5,
                        c.y + fk * 9.0,
                    );
                    f.fill(
                        &Path::circle(pt, (2.2 - fk * 0.45).max(0.7)),
                        tema::alfa(r.cor, (0.65 - fk * 0.16) * fade),
                    );
                }
            }
            if !r.nome.is_empty() {
                f.fill_text(Text {
                    content: r.nome.clone(),
                    position: Point::new(c.x, c.y + 16.0),
                    color: tema::alfa(tema::GEADA, 0.82 * fade),
                    size: 10.5.into(),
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

/// Ícone vetorial limpo para cada tipo de reação (0..=4): funciona igual em qualquer fonte/SO.
pub fn desenhar_simbolo_reacao(f: &mut Frame, c: Point, r: f32, tipo: u8, cor: Color) {
    let traco = Stroke::default()
        .with_color(cor)
        .with_width(1.7)
        .with_line_cap(canvas::LineCap::Round)
        .with_line_join(canvas::LineJoin::Round);
    match tipo {
        0 => {
            let p = Path::new(|b| {
                b.move_to(Point::new(c.x, c.y - r));
                b.quadratic_curve_to(
                    Point::new(c.x + r * 0.95, c.y - r * 0.1),
                    Point::new(c.x + r * 0.55, c.y + r * 0.72),
                );
                b.quadratic_curve_to(
                    Point::new(c.x, c.y + r * 1.05),
                    Point::new(c.x - r * 0.55, c.y + r * 0.72),
                );
                b.quadratic_curve_to(
                    Point::new(c.x - r * 0.95, c.y - r * 0.1),
                    Point::new(c.x, c.y - r),
                );
            });
            f.fill(&p, cor);
        }
        1 => {
            let p = Path::new(|b| {
                b.move_to(Point::new(c.x, c.y - r));
                b.line_to(Point::new(c.x + r * 0.3, c.y - r * 0.3));
                b.line_to(Point::new(c.x + r, c.y));
                b.line_to(Point::new(c.x + r * 0.3, c.y + r * 0.3));
                b.line_to(Point::new(c.x, c.y + r));
                b.line_to(Point::new(c.x - r * 0.3, c.y + r * 0.3));
                b.line_to(Point::new(c.x - r, c.y));
                b.line_to(Point::new(c.x - r * 0.3, c.y - r * 0.3));
                b.close();
            });
            f.fill(&p, cor);
        }
        2 => {
            let p = Path::new(|b| {
                b.move_to(Point::new(c.x - r * 0.7, c.y + r * 0.05));
                b.line_to(Point::new(c.x - r * 0.15, c.y + r * 0.6));
                b.line_to(Point::new(c.x + r * 0.78, c.y - r * 0.55));
            });
            f.stroke(&p, traco);
        }
        3 => {
            let p = Path::new(|b| {
                b.move_to(Point::new(c.x + r * 0.15, c.y - r));
                b.line_to(Point::new(c.x - r * 0.55, c.y + r * 0.08));
                b.line_to(Point::new(c.x + r * 0.05, c.y + r * 0.08));
                b.line_to(Point::new(c.x - r * 0.18, c.y + r));
                b.line_to(Point::new(c.x + r * 0.55, c.y - r * 0.12));
                b.line_to(Point::new(c.x - r * 0.05, c.y - r * 0.12));
                b.close();
            });
            f.fill(&p, cor);
        }
        _ => {
            let p = Path::new(|b| {
                b.move_to(Point::new(c.x, c.y + r * 0.85));
                b.quadratic_curve_to(
                    Point::new(c.x - r * 1.15, c.y + r * 0.05),
                    Point::new(c.x - r * 0.55, c.y - r * 0.62),
                );
                b.quadratic_curve_to(
                    Point::new(c.x - r * 0.1, c.y - r * 0.9),
                    Point::new(c.x, c.y - r * 0.25),
                );
                b.quadratic_curve_to(
                    Point::new(c.x + r * 0.1, c.y - r * 0.9),
                    Point::new(c.x + r * 0.55, c.y - r * 0.62),
                );
                b.quadratic_curve_to(
                    Point::new(c.x + r * 1.15, c.y + r * 0.05),
                    Point::new(c.x, c.y + r * 0.85),
                );
            });
            f.fill(&p, cor);
        }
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
