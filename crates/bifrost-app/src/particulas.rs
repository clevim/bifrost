//! Fundo do palco: as partículas do `bifrost-fx` dentro do widget `shader` do iced.
//!
//! - O widget pede o próximo quadro sozinho (`Action::request_redraw` no
//!   `RedrawRequested`), sem mandar mensagem: a interface não é reconstruída a cada
//!   quadro, só redesenhada.
//! - O fps das partículas é separado do da tela ([`bifrost_fx::Config::fps_max`]): entre
//!   dois quadros de partículas o `bifrost-fx` só recompõe a última imagem.
//! - Pausado (janela oculta, você no ar com a janela em segundo plano, tela cheia
//!   assistindo), o widget para de pedir quadros e a GPU fica livre para o codificador.

use std::sync::Mutex;
use std::time::Instant;

use bifrost_fx::{Config, Particulas, Retangulo};
use iced::mouse;
use iced::wgpu;
use iced::widget::shader::{self, Action, Viewport};
use iced::{Event, Point, Rectangle};

use crate::tema;

/// Paleta das partículas: as cores frias da marca (o espectro fica para o "ao vivo").
fn paleta() -> [[f32; 3]; 5] {
    let c = |c: iced::Color| [c.r, c.g, c.b];
    [
        c(iced::color!(0x4d8cff)),
        c(tema::FOCO),
        c(iced::color!(0xa68bff)),
        c(tema::OK),
        c(tema::GEADA),
    ]
}

/// O programa do widget. Barato de criar: o estado pesado mora no [`Pipeline`].
#[derive(Debug, Clone, Copy)]
pub struct Fundo {
    pub pausado: bool,
    pub reduzir: bool,
    /// Limite de quadros por segundo das partículas.
    pub fps: f32,
}

#[derive(Debug, Default)]
pub struct Estado {
    /// Cursor relativo ao widget (pixels lógicos).
    mouse: Option<Point>,
    clique: Option<(u64, Point)>,
}

impl<M> shader::Program<M> for Fundo {
    type State = Estado;
    type Primitive = Primitivo;

    fn update(
        &self,
        estado: &mut Estado,
        evento: &Event,
        limites: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Option<Action<M>> {
        match evento {
            // A posição vem do próprio evento: o cursor pode estar "levitando" sobre o
            // grafo (que fica por cima) e as partículas devem reagir mesmo assim.
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                estado.mouse = limites
                    .contains(*position)
                    .then(|| Point::new(position.x - limites.x, position.y - limites.y));
                None
            }
            Event::Mouse(mouse::Event::CursorLeft) => {
                estado.mouse = None;
                None
            }
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if let Some(p) = estado.mouse {
                    let seq = estado.clique.map(|(s, _)| s + 1).unwrap_or(1);
                    estado.clique = Some((seq, p));
                }
                None
            }
            Event::Window(iced::window::Event::RedrawRequested(_)) if !self.pausado => {
                Some(Action::request_redraw())
            }
            _ => None,
        }
    }

    fn draw(&self, estado: &Estado, _cursor: mouse::Cursor, _limites: Rectangle) -> Primitivo {
        Primitivo {
            fundo: *self,
            mouse: estado.mouse,
            clique: estado.clique,
        }
    }
}

#[derive(Debug)]
pub struct Primitivo {
    fundo: Fundo,
    mouse: Option<Point>,
    clique: Option<(u64, Point)>,
}

pub struct Pipeline {
    formato: wgpu::TextureFormat,
    fx: Mutex<Option<Particulas>>,
    area: Retangulo,
    ultimo: Instant,
    ultimo_clique: u64,
}

impl shader::Pipeline for Pipeline {
    fn new(_device: &wgpu::Device, _queue: &wgpu::Queue, formato: wgpu::TextureFormat) -> Self {
        Pipeline {
            formato,
            fx: Mutex::new(None),
            area: Retangulo {
                x: 0.0,
                y: 0.0,
                largura: 1.0,
                altura: 1.0,
            },
            ultimo: Instant::now(),
            ultimo_clique: 0,
        }
    }
}

impl shader::Primitive for Primitivo {
    type Pipeline = Pipeline;

    fn prepare(
        &self,
        p: &mut Pipeline,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        limites: &Rectangle,
        viewport: &Viewport,
    ) {
        let escala = viewport.scale_factor();
        let x = (limites.x * escala).round().max(0.0);
        let y = (limites.y * escala).round().max(0.0);
        // A área tem de caber inteira no alvo (arredondamento pode passar 1 px).
        let largura = ((limites.width * escala).round())
            .min(viewport.physical_width() as f32 - x)
            .max(1.0) as u32;
        let altura = ((limites.height * escala).round())
            .min(viewport.physical_height() as f32 - y)
            .max(1.0) as u32;
        p.area = Retangulo {
            x,
            y,
            largura: largura as f32,
            altura: altura as f32,
        };
        let agora = Instant::now();
        let dt = agora.duration_since(p.ultimo).as_secs_f32();
        p.ultimo = agora;

        let formato = p.formato;
        let fx = p.fx.get_mut().unwrap_or_else(|e| e.into_inner());
        let fx = fx.get_or_insert_with(|| {
            Particulas::novo(
                device,
                formato,
                largura,
                altura,
                Config {
                    paleta: paleta(),
                    fundo: Some([tema::CHAO.r, tema::CHAO.g, tema::CHAO.b]),
                    escala,
                    fps_max: Some(self.fundo.fps),
                    ..Config::default()
                },
            )
        });
        fx.definir_escala(escala);
        fx.redimensionar(device, largura, altura);
        fx.definir_fps_max(Some(self.fundo.fps));
        fx.reduzir_movimento(self.fundo.reduzir);
        fx.pausar(self.fundo.pausado);
        match self.mouse {
            Some(m) => fx.mouse(m.x * escala, m.y * escala),
            None => fx.mouse_saiu(),
        }
        if let Some((seq, c)) = self.clique {
            if seq != p.ultimo_clique {
                p.ultimo_clique = seq;
                fx.clique(c.x * escala, c.y * escala);
            }
        }
        fx.atualizar(queue, dt);
    }

    fn render(
        &self,
        p: &Pipeline,
        encoder: &mut wgpu::CommandEncoder,
        alvo: &wgpu::TextureView,
        _recorte: &Rectangle<u32>,
    ) {
        if let Ok(mut fx) = p.fx.lock() {
            if let Some(fx) = fx.as_mut() {
                fx.desenhar_em(encoder, alvo, Some(p.area));
            }
        }
    }
}
