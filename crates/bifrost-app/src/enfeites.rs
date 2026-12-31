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

/// A linha do cabeçalho com o espectro por cima — quando no ar, um feixe luminoso
/// suave desliza continuamente ao longo da ponte e pulsa com o VU do áudio.
#[derive(Debug, Clone, Copy)]
pub struct Faixa {
    pub progresso: f32,
    pub vu: f32,
    pub pausado: bool,
    pub reduzir: bool,
}

#[derive(Debug, Default)]
pub struct EstadoFaixa {
    fase: f32,
    ultimo: Option<Instant>,
}

impl<M> canvas::Program<M> for Faixa {
    type State = EstadoFaixa;

    fn update(
        &self,
        estado: &mut EstadoFaixa,
        evento: &Event,
        _: Rectangle,
        _: mouse::Cursor,
    ) -> Option<canvas::Action<M>> {
        let Event::Window(window::Event::RedrawRequested(agora)) = evento else {
            return None;
        };
        if self.pausado || self.reduzir || self.progresso < 0.98 {
            estado.ultimo = None;
            return None;
        }
        let dt = estado
            .ultimo
            .map(|u| agora.saturating_duration_since(u).as_secs_f32().min(0.1))
            .unwrap_or(1.0 / 30.0);
        estado.ultimo = Some(*agora);
        estado.fase = (estado.fase + dt * (0.22 + self.vu * 0.35)).fract();
        Some(canvas::Action::request_redraw_at(
            *agora + crate::particulas::ate_o_proximo(30.0),
        ))
    }

    fn draw(
        &self,
        estado: &EstadoFaixa,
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
            if !self.reduzir && self.progresso >= 0.98 && b.width > 40.0 {
                let cx = estado.fase * (b.width + 260.0) - 130.0;
                let x0 = (cx - 120.0).max(0.0);
                let x1 = (cx + 120.0).min(b.width);
                if x1 > x0 {
                    let g = gradient::Linear::new(
                        Point::new(cx - 120.0, 0.0),
                        Point::new(cx + 120.0, 0.0),
                    )
                    .add_stop(0.0, tema::alfa(Color::WHITE, 0.0))
                    .add_stop(0.5, tema::alfa(Color::WHITE, 0.48 + self.vu * 0.32))
                    .add_stop(1.0, tema::alfa(Color::WHITE, 0.0));
                    f.fill_rectangle(
                        Point::new(x0, 0.0),
                        Size::new(x1 - x0, b.height),
                        Fill {
                            style: canvas::Style::Gradient(Gradient::Linear(g)),
                            ..Fill::default()
                        },
                    );
                }
            }
        }
        vec![f.into_geometry()]
    }
}

/// Fundo/aura viva da dock inferior: cápsula escura translúcida com borda em gradiente
/// espectral e micro-partículas sutis deslizando quando você está no ar.
#[derive(Debug, Clone, Copy)]
pub struct AuraDock {
    pub no_ar: bool,
    pub vu: f32,
    pub pausado: bool,
    pub reduzir: bool,
}

#[derive(Debug, Default)]
pub struct EstadoAuraDock {
    fase: f32,
    ultimo: Option<Instant>,
}

impl<M> canvas::Program<M> for AuraDock {
    type State = EstadoAuraDock;

    fn update(
        &self,
        estado: &mut EstadoAuraDock,
        evento: &Event,
        _: Rectangle,
        _: mouse::Cursor,
    ) -> Option<canvas::Action<M>> {
        let Event::Window(window::Event::RedrawRequested(agora)) = evento else {
            return None;
        };
        if self.pausado || self.reduzir || !self.no_ar {
            estado.ultimo = None;
            return None;
        }
        let dt = estado
            .ultimo
            .map(|u| agora.saturating_duration_since(u).as_secs_f32().min(0.1))
            .unwrap_or(1.0 / 30.0);
        estado.ultimo = Some(*agora);
        estado.fase = (estado.fase + dt * (0.35 + self.vu * 0.9)) % TAU;
        Some(canvas::Action::request_redraw_at(
            *agora + crate::particulas::ate_o_proximo(30.0),
        ))
    }

    fn draw(
        &self,
        estado: &EstadoAuraDock,
        r: &Renderer,
        _: &Theme,
        b: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut f = Frame::new(r, b.size());
        if !self.no_ar || b.width < 12.0 || b.height < 12.0 {
            return vec![f.into_geometry()];
        }
        let raio = (b.height * 0.48).min(26.0);
        let corpo = Path::rounded_rectangle(
            Point::new(0.75, 0.75),
            Size::new(b.width - 1.5, b.height - 1.5),
            raio.into(),
        );
        // Contorno espectral translúcido (centro transparente: botões abaixo continuam clicáveis)
        let forca = (0.50 + self.vu * 0.42).clamp(0.0, 0.94);
        f.stroke(
            &corpo,
            Stroke {
                style: canvas::Style::Gradient(espectro(
                    Point::ORIGIN,
                    Point::new(b.width, 0.0),
                    forca,
                )),
                width: 1.35,
                ..Stroke::default()
            },
        );
        // Filete inferior de luz suave sob a dock (assinatura da ponte Bifröst)
        let x0 = raio;
        let x1 = (b.width - raio).max(x0 + 1.0);
        f.stroke(
            &Path::line(Point::new(x0, b.height - 1.5), Point::new(x1, b.height - 1.5)),
            Stroke {
                style: canvas::Style::Gradient(espectro(
                    Point::new(x0, 0.0),
                    Point::new(x1, 0.0),
                    0.30 + self.vu * 0.38,
                )),
                width: 2.5,
                line_cap: canvas::LineCap::Round,
                ..Stroke::default()
            },
        );
        // Micro-partículas sutis deslizando nas bordas superior e inferior da cápsula
        if !self.reduzir {
            for k in 0..7 {
                let fk = k as f32;
                let u = ((fk / 7.0) + estado.fase / TAU * (0.52 + (k % 3) as f32 * 0.16)).fract();
                let px = x0 + u * (x1 - x0);
                let py = if k % 2 == 0 {
                    3.0 + (u * TAU + estado.fase + fk).sin() * 1.4
                } else {
                    b.height - 3.0 + (u * TAU - estado.fase + fk).cos() * 1.4
                };
                let cor = tema::CORES[k % tema::CORES.len()];
                let brilho = (u * std::f32::consts::PI).sin() * (0.36 + self.vu * 0.44);
                desenhar_halo(&mut f, Point::new(px, py), 3.8 + self.vu * 1.8, cor, brilho);
            }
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

/// Ping ou ponto de traço efêmero (laser pointer) exibido sobre um vídeo.
#[derive(Debug, Clone)]
pub struct PingOverlay {
    pub de: PeerId,
    pub nome: String,
    pub cor: Color,
    pub x: f32,
    pub y: f32,
    pub traco: bool,
    pub inicio: bool,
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

pub const DURACAO_PING_S: f32 = 2.4;
pub const DURACAO_REACAO_S: f32 = 2.6;

/// Estado local do ponteiro laser (arraste com botão direito sobre um tile).
#[derive(Debug, Default)]
pub struct EstadoOverlay {
    desenhando: bool,
    ultimo_envio: Option<Instant>,
    ultimo_ponto: Option<Point>,
}

/// Camada leve sobre cada tile de vídeo:
/// - clique direito aponta um ponto na tela (`Message::PingTela`);
/// - segurar e arrastar com o botão direito desenha um traço luminoso (laser pointer) que
///   vai sumindo aos poucos para todos na sala;
/// - clique esquerdo em janela PiP sem moldura permite arrastar a janela (`Message::ArrastarJanela`);
/// - só pede redesenho enquanto há algum ping, traço ou reação ativa (custo zero ocioso).
#[derive(Debug, Clone)]
pub struct OverlayTile {
    pub emissor_ping: Option<PeerId>,
    pub arrastar_janela: Option<window::Id>,
    pub pings: Vec<PingOverlay>,
    pub reacoes: Vec<ReacaoOverlay>,
    pub pausado: bool,
    pub reduzir: bool,
}

/// Halo luminoso macio em camadas concêntricas (suave em MSAA/PreMultiplied, sem rebarbas).
fn desenhar_halo(f: &mut Frame, centro: Point, raio: f32, cor: Color, alfa: f32) {
    if raio <= 0.5 || alfa <= 0.005 {
        return;
    }
    for (escala, peso) in [(1.0, 0.14), (0.72, 0.22), (0.46, 0.34), (0.24, 0.48)] {
        f.fill(&Path::circle(centro, raio * escala), tema::alfa(cor, alfa * peso));
    }
}

fn misturar(a: Color, b: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    Color {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
}

/// Desenha uma tag limpa de nome sem borda dupla degenerada (evita rebarbas brancas em MSAA/PreMultiplied).
fn desenhar_tag_nome(
    f: &mut Frame,
    nome: &str,
    cor: Color,
    ancora: Point,
    limites: Rectangle,
    fade: f32,
) {
    if nome.is_empty() || fade <= 0.02 {
        return;
    }
    let largura = (nome.chars().count() as f32 * 7.2 + 24.0).clamp(48.0, 184.0);
    let altura = 22.0;
    let tx = (ancora.x + 14.0).min((limites.width - largura - 8.0).max(8.0));
    let ty = (ancora.y - 11.0).clamp(8.0, (limites.height - altura - 8.0).max(8.0));
    // Raio 6.5 (< altura/2) e sem stroke colado no mesmo path: zero artefato de tesselação.
    f.fill(
        &Path::rounded_rectangle(Point::new(tx, ty), Size::new(largura, altura), 6.5.into()),
        tema::alfa(tema::CHAO, 0.88 * fade),
    );
    // Pontinho luminoso da cor do autor à esquerda do nome
    let ponto = Point::new(tx + 10.0, ty + altura * 0.5);
    desenhar_halo(f, ponto, 5.5, cor, 0.55 * fade);
    f.fill(&Path::circle(ponto, 2.8), tema::alfa(cor, 0.95 * fade));
    f.fill_text(Text {
        content: nome.to_string(),
        position: Point::new(tx + 18.0, ty + altura * 0.5),
        color: tema::alfa(tema::GEADA, 0.96 * fade),
        size: 11.5.into(),
        font: tema::FONTE_600,
        align_x: text::Alignment::Left,
        align_y: alignment::Vertical::Center,
        ..Text::default()
    });
}

impl canvas::Program<Message> for OverlayTile {
    type State = EstadoOverlay;

    fn update(
        &self,
        estado: &mut EstadoOverlay,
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
                    estado.desenhando = true;
                    estado.ultimo_ponto = Some(p);
                    estado.ultimo_envio = Some(Instant::now());
                    return Some(
                        canvas::Action::publish(Message::PingTela(emissor, x, y, false, true))
                            .and_capture(),
                    );
                }
                None
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) if estado.desenhando => {
                let emissor = self.emissor_ping?;
                let p = cursor.position_in(limites)?;
                if limites.width <= 1.0 || limites.height <= 1.0 {
                    return None;
                }
                let agora = Instant::now();
                let longe = estado
                    .ultimo_ponto
                    .is_none_or(|a| (p.x - a.x).hypot(p.y - a.y) >= 4.0);
                let tempo_ok = estado
                    .ultimo_envio
                    .is_none_or(|t| agora.saturating_duration_since(t) >= Duration::from_millis(28));
                if longe && tempo_ok {
                    estado.ultimo_ponto = Some(p);
                    estado.ultimo_envio = Some(agora);
                    let x = (p.x / limites.width).clamp(0.0, 1.0);
                    let y = (p.y / limites.height).clamp(0.0, 1.0);
                    return Some(
                        canvas::Action::publish(Message::PingTela(emissor, x, y, true, false))
                            .and_capture(),
                    );
                }
                None
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Right)) => {
                if estado.desenhando {
                    estado.desenhando = false;
                    estado.ultimo_ponto = None;
                    return Some(canvas::Action::capture());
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
        _: &EstadoOverlay,
        renderer: &Renderer,
        _: &Theme,
        limites: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<Geometry> {
        let agora = Instant::now();
        let mut f = Frame::new(renderer, limites.size());

        // 1a. Traços efêmeros (laser pointer com botão direito) agrupados por autor.
        // Mantemos o último ponto visto de cada autor para conectar segmentos contínuos.
        let mut ultimo_por_autor: std::collections::HashMap<PeerId, (Point, Instant, bool, Color, &str)> =
            std::collections::HashMap::new();
        let mut pontas_vivas: std::collections::HashMap<PeerId, (Point, f32, Color, &str)> =
            std::collections::HashMap::new();
        // Autores que têm pelo menos um segmento de traço ativo (para não mostrar ping duplicado).
        let mut tem_traco_no_inicio: std::collections::HashSet<usize> =
            std::collections::HashSet::new();

        for (idx, p) in self.pings.iter().enumerate() {
            let idade = movimento::decorrido(p.criado, agora);
            if idade >= DURACAO_PING_S {
                continue;
            }
            let pt = Point::new(
                p.x.clamp(0.0, 1.0) * limites.width,
                p.y.clamp(0.0, 1.0) * limites.height,
            );
            let u = (idade / DURACAO_PING_S).clamp(0.0, 1.0);
            let fade = (1.0 - u).powf(1.55);

            if p.traco && !p.inicio {
                if let Some((ant, t_ant, _, cor, _)) = ultimo_por_autor.get(&p.de) {
                    let dt = p.criado.saturating_duration_since(*t_ant).as_secs_f32();
                    if dt < 0.45 {
                        // Marca o ponto inicial anterior deste autor para evitar sobreposição.
                        for j in (0..idx).rev() {
                            if self.pings[j].de == p.de {
                                if !self.pings[j].traco {
                                    tem_traco_no_inicio.insert(j);
                                }
                                break;
                            }
                        }
                        let seg = Path::line(*ant, pt);
                        // Halo externo suave
                        f.stroke(
                            &seg,
                            Stroke::default()
                                .with_color(tema::alfa(*cor, 0.28 * fade))
                                .with_width(9.5 * (0.35 + 0.65 * fade))
                                .with_line_cap(canvas::LineCap::Round)
                                .with_line_join(canvas::LineJoin::Round),
                        );
                        // Núcleo laser luminoso
                        let nucleo = misturar(*cor, tema::GEADA, 0.55);
                        f.stroke(
                            &seg,
                            Stroke::default()
                                .with_color(tema::alfa(nucleo, 0.94 * fade))
                                .with_width(3.2 * (0.35 + 0.65 * fade))
                                .with_line_cap(canvas::LineCap::Round)
                                .with_line_join(canvas::LineJoin::Round),
                        );
                    }
                }
                pontas_vivas.insert(p.de, (pt, fade, p.cor, p.nome.as_str()));
            }
            ultimo_por_autor.insert(p.de, (pt, p.criado, p.traco, p.cor, p.nome.as_str()));
        }

        // Ponteira luminosa na ponta de cada laser pointer ativo
        for (_, (pt, fade, cor, nome)) in pontas_vivas {
            let r_halo = 18.0 * (0.5 + 0.5 * fade);
            desenhar_halo(&mut f, pt, r_halo, cor, 0.62 * fade);
            f.fill(
                &Path::circle(pt, 3.6 * (0.4 + 0.6 * fade)),
                tema::alfa(tema::GEADA, 0.95 * fade),
            );
            desenhar_tag_nome(&mut f, nome, cor, pt, limites, fade);
        }

        // 1b. Pings de clique simples (sem traço arrastado): glow radial liso + anéis suaves + partículas
        for (idx, p) in self.pings.iter().enumerate() {
            if p.traco || tem_traco_no_inicio.contains(&idx) {
                continue;
            }
            let idade = movimento::decorrido(p.criado, agora);
            if idade >= DURACAO_PING_S {
                continue;
            }
            let u = (idade / DURACAO_PING_S).clamp(0.0, 1.0);
            let fade = if u < 0.1 {
                u / 0.1
            } else {
                (1.0 - ((u - 0.1) / 0.9)).powi(2)
            };
            let cx = p.x.clamp(0.0, 1.0) * limites.width;
            let cy = p.y.clamp(0.0, 1.0) * limites.height;
            let c = Point::new(cx, cy);

            // Glow central macio na GPU (zero serrilhado)
            let r_glow = 22.0 + movimento::sai(u) * 14.0;
            desenhar_halo(&mut f, c, r_glow, p.cor, 0.52 * fade);

            for onda in 0..2 {
                let lu = ((u * 1.32) - onda as f32 * 0.24).clamp(0.0, 1.0);
                if lu <= 0.0 || lu >= 1.0 {
                    continue;
                }
                let r = 8.0 + movimento::sai(lu) * 44.0;
                let a = (1.0 - lu) * (1.0 - lu) * 0.72 * fade;
                f.stroke(
                    &Path::circle(c, r),
                    Stroke::default()
                        .with_color(tema::alfa(p.cor, a))
                        .with_width(2.0 * (1.0 - 0.4 * lu))
                        .with_line_cap(canvas::LineCap::Round),
                );
            }
            f.fill(&Path::circle(c, 4.6), tema::alfa(p.cor, 0.92 * fade));
            f.fill(&Path::circle(c, 2.2), tema::alfa(tema::GEADA, 0.96 * fade));

            if !self.reduzir {
                for k in 0..8 {
                    let ang = TAU * k as f32 / 8.0 + idade * 2.2;
                    let rr = 11.0 + movimento::sai(u) * (24.0 + (k % 3) as f32 * 7.0);
                    let pt = Point::new(c.x + ang.cos() * rr, c.y + ang.sin() * rr);
                    let rp = (5.2 - u * 2.6).max(2.0);
                    desenhar_halo(&mut f, pt, rp, p.cor, 0.85 * fade);
                }
            }

            desenhar_tag_nome(&mut f, &p.nome, p.cor, c, limites, fade);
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

/// Faísca emitida ao arrastar o dimmer de volume.
#[derive(Debug, Clone)]
struct FaiscaDimmer {
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    vida: f32,
    cor: Color,
}

#[derive(Debug, Default)]
pub struct EstadoDimmer {
    arrastando: bool,
    hover: bool,
    fase: f32,
    ultimo: Option<Instant>,
    faiscas: Vec<FaiscaDimmer>,
}

/// Barra de volume customizada com partículas reativas ao VU e ao arraste (`0%..=150%`).
#[derive(Debug, Clone, Copy)]
pub struct DimmerVolume {
    pub valor: f32,
    pub mudo: bool,
    pub vu: f32,
    pub reduzir: bool,
}

impl DimmerVolume {
    const MAX: f32 = 1.5;
    const MARGEM: f32 = 12.0;

    fn valor_em(limites: Rectangle, x: f32) -> f32 {
        let util = (limites.width - Self::MARGEM * 2.0).max(1.0);
        let frac = ((x - Self::MARGEM) / util).clamp(0.0, 1.0);
        (frac * Self::MAX * 20.0).round() / 20.0
    }

    fn cor_em(frac: f32) -> Color {
        let f = frac.clamp(0.0, 1.0);
        if f < 0.35 {
            misturar(tema::CORES[3], tema::CORES[2], f / 0.35)
        } else if f < 0.72 {
            misturar(tema::CORES[2], tema::CORES[1], (f - 0.35) / 0.37)
        } else {
            misturar(tema::CORES[1], tema::CORES[0], (f - 0.72) / 0.28)
        }
    }
}

impl EstadoDimmer {
    fn emitir(&mut self, x: f32, y: f32, frac: f32) {
        let cor = DimmerVolume::cor_em(frac);
        for k in 0..3 {
            let s = self.fase * 13.7 + k as f32 * 2.13;
            let ang = (s.sin() * 1.4) - std::f32::consts::FRAC_PI_2;
            let vel = 24.0 + (s.cos().abs()) * 36.0;
            self.faiscas.push(FaiscaDimmer {
                x,
                y,
                vx: ang.cos() * vel,
                vy: ang.sin() * vel * 0.75,
                vida: 1.0,
                cor,
            });
        }
        if self.faiscas.len() > 28 {
            let excesso = self.faiscas.len() - 28;
            self.faiscas.drain(..excesso);
        }
    }
}

impl canvas::Program<Message> for DimmerVolume {
    type State = EstadoDimmer;

    fn update(
        &self,
        estado: &mut EstadoDimmer,
        evento: &Event,
        limites: Rectangle,
        cursor: mouse::Cursor,
    ) -> Option<canvas::Action<Message>> {
        match evento {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                let p = cursor.position_in(limites)?;
                estado.arrastando = true;
                let novo = Self::valor_em(limites, p.x);
                if !self.reduzir {
                    estado.emitir(p.x, limites.height * 0.5, novo / Self::MAX);
                }
                Some(canvas::Action::publish(Message::VolumeTransmissao(novo)).and_capture())
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                estado.hover = cursor.position_in(limites).is_some();
                if estado.arrastando {
                    if let Some(p) = cursor.position() {
                        let local_x = p.x - limites.x;
                        let novo = Self::valor_em(limites, local_x);
                        if !self.reduzir {
                            let clamped = local_x.clamp(Self::MARGEM, limites.width - Self::MARGEM);
                            estado.emitir(clamped, limites.height * 0.5, novo / Self::MAX);
                        }
                        return Some(
                            canvas::Action::publish(Message::VolumeTransmissao(novo)).and_capture(),
                        );
                    }
                }
                None
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if estado.arrastando {
                    estado.arrastando = false;
                    return Some(canvas::Action::capture());
                }
                None
            }
            Event::Mouse(mouse::Event::WheelScrolled { delta }) => {
                let p = cursor.position_in(limites)?;
                let passo = match delta {
                    mouse::ScrollDelta::Lines { y, .. } => y.signum() * 0.05,
                    mouse::ScrollDelta::Pixels { y, .. } => y.signum() * 0.05,
                };
                if passo.abs() > 0.0 {
                    let atual = if self.mudo { 0.0 } else { self.valor };
                    let novo = (atual + passo).clamp(0.0, Self::MAX);
                    if !self.reduzir {
                        estado.emitir(p.x, limites.height * 0.5, novo / Self::MAX);
                    }
                    return Some(
                        canvas::Action::publish(Message::VolumeTransmissao(novo)).and_capture(),
                    );
                }
                None
            }
            Event::Window(window::Event::RedrawRequested(agora)) => {
                let dt = estado
                    .ultimo
                    .map(|u| agora.saturating_duration_since(u).as_secs_f32().min(0.05))
                    .unwrap_or(1.0 / 60.0);
                estado.ultimo = Some(*agora);
                let ativo = !self.mudo && self.valor > 0.005;
                if !self.reduzir {
                    let vel = 1.1 + self.vu * 2.6 + if estado.arrastando { 1.4 } else { 0.0 };
                    estado.fase += dt * vel;
                    for f in &mut estado.faiscas {
                        f.x += f.vx * dt;
                        f.y += f.vy * dt;
                        f.vy += 40.0 * dt;
                        f.vida -= dt * 2.4;
                    }
                    estado.faiscas.retain(|f| f.vida > 0.0);
                    if ativo || !estado.faiscas.is_empty() || estado.arrastando {
                        return Some(canvas::Action::request_redraw_at(
                            *agora + crate::particulas::ate_o_proximo(60.0),
                        ));
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn draw(
        &self,
        estado: &EstadoDimmer,
        renderer: &Renderer,
        _: &Theme,
        limites: Rectangle,
        _: mouse::Cursor,
    ) -> Vec<Geometry> {
        let mut f = Frame::new(renderer, limites.size());
        let cy = limites.height * 0.5;
        let x0 = Self::MARGEM;
        let util = (limites.width - Self::MARGEM * 2.0).max(1.0);
        let altura_trilha = 7.0;
        let ty = cy - altura_trilha * 0.5;

        // Trilha de fundo
        f.fill(
            &Path::rounded_rectangle(
                Point::new(x0, ty),
                Size::new(util, altura_trilha),
                3.5.into(),
            ),
            tema::CHAO,
        );

        // Marca sutil de 100% (escala vai até 150%)
        let x100 = x0 + util * (1.0 / Self::MAX);
        f.stroke(
            &Path::line(Point::new(x100, cy - 7.5), Point::new(x100, cy + 7.5)),
            Stroke::default()
                .with_color(tema::alfa(tema::APAGADO, 0.45))
                .with_width(1.2),
        );

        let exibido = if self.mudo {
            0.0
        } else {
            self.valor.clamp(0.0, Self::MAX)
        };
        let frac = (exibido / Self::MAX).clamp(0.0, 1.0);
        let w_cheio = util * frac;
        let knob_x = x0 + w_cheio;
        let cor_knob = if self.mudo {
            tema::ERRO
        } else {
            Self::cor_em(frac)
        };

        // Preenchimento em gradiente aurora + pulso leve de VU
        if w_cheio > 2.0 {
            let grad: Gradient = canvas::gradient::Linear::new(
                Point::new(x0, cy),
                Point::new(x0 + util, cy),
            )
            .add_stop(0.0, tema::CORES[3])
            .add_stop(0.45, tema::CORES[2])
            .add_stop(0.76, tema::CORES[1])
            .add_stop(1.0, tema::CORES[0])
            .into();
            f.fill(
                &Path::rounded_rectangle(
                    Point::new(x0, ty),
                    Size::new(w_cheio, altura_trilha),
                    3.5.into(),
                ),
                grad,
            );

            // Brilho sutil acompanhando a energia do áudio (VU)
            let energia = (0.18 + self.vu * 0.55).clamp(0.0, 0.8);
            f.stroke(
                &Path::line(Point::new(x0 + 3.0, cy), Point::new(knob_x, cy)),
                Stroke::default()
                    .with_color(tema::alfa(cor_knob, energia * 0.45))
                    .with_width(altura_trilha + 5.0 + self.vu * 4.0)
                    .with_line_cap(canvas::LineCap::Round),
            );

            // Partículas luminosas correndo suavemente ao longo da barra preenchida
            if !self.reduzir {
                let qtd = (4 + (frac * 8.0) as usize).min(12);
                for k in 0..qtd {
                    let fk = k as f32;
                    let u = ((fk / qtd as f32) + estado.fase * (0.14 + (k % 3) as f32 * 0.04))
                        .fract();
                    let px = x0 + 4.0 + u * (w_cheio - 6.0).max(1.0);
                    let amp = 4.5 + self.vu * 5.0;
                    let py = cy + (u * TAU * 1.5 + estado.fase * 1.6 + fk * 1.9).sin() * amp;
                    let c_part = Self::cor_em(u * frac);
                    let brilho = (0.45 + 0.55 * (u * std::f32::consts::PI).sin())
                        * (0.55 + self.vu * 0.45);
                    let rp = 3.2 + (k % 2) as f32 * 1.2 + self.vu * 1.5;
                    let pt = Point::new(px, py);
                    desenhar_halo(&mut f, pt, rp, c_part, brilho * 0.85);
                }
            }
        }

        // Faíscas soltas ao arrastar / usar scroll
        for s in &estado.faiscas {
            let pt = Point::new(s.x, s.y);
            let rp = (4.6 * s.vida).max(1.5);
            desenhar_halo(&mut f, pt, rp, s.cor, 0.9 * s.vida);
        }

        // Knob luminoso
        let centro_knob = Point::new(knob_x, cy);
        let r_halo = if estado.arrastando {
            16.0
        } else if estado.hover {
            13.5
        } else {
            10.5 + self.vu * 3.0
        };
        desenhar_halo(&mut f, centro_knob, r_halo, cor_knob, 0.65);
        let r_knob = if estado.arrastando { 7.4 } else { 6.4 };
        f.fill(&Path::circle(centro_knob, r_knob), cor_knob);
        f.fill(
            &Path::circle(centro_knob, r_knob * 0.48),
            tema::alfa(tema::GEADA, 0.95),
        );

        vec![f.into_geometry()]
    }

    fn mouse_interaction(
        &self,
        estado: &EstadoDimmer,
        limites: Rectangle,
        cursor: mouse::Cursor,
    ) -> mouse::Interaction {
        if estado.arrastando {
            mouse::Interaction::Grabbing
        } else if cursor.is_over(limites) {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::default()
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
