//! Fundo do palco: as partículas do `bifrost-fx` dentro do widget `shader` do iced.
//!
//! - O widget pede o próximo quadro sozinho (`Action::request_redraw_at` no
//!   `RedrawRequested`, no ritmo das partículas e não no do monitor), sem mandar mensagem: a interface não é reconstruída a cada
//!   quadro, só redesenhada.
//! - O fps das partículas é separado do da tela ([`bifrost_fx::Config::fps_max`]): entre
//!   dois quadros de partículas o `bifrost-fx` só recompõe a última imagem.
//! - Pausado (janela minimizada), o widget para de pedir quadros. Perder o foco não
//!   pausa: a janela continua à vista. No Wayland a janela coberta ou minimizada já não
//!   recebe quadros do compositor (o winit só entrega `RedrawRequested` quando chega o
//!   `frame callback`), então ali ninguém precisa pausar nada.
//! - Com "reduzir movimento", as partículas desaceleram até parar (~2 s) e, paradas, o
//!   widget também para de pedir quadros.
//! - `BIFROST_QUADROS=1` escreve no log, a cada 2 s, quantos quadros por segundo o palco
//!   desenhou e quantos foram de partículas (para conferir pausas e travadas).

use std::sync::Mutex;
use std::time::{Duration, Instant};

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
    /// Desde quando "reduzir movimento" está ligado (as partículas param em ~2 s).
    reduzir_desde: Option<Instant>,
}

/// Tempo para o "reduzir movimento" do `bifrost-fx` chegar a zero (ritmo com constante
/// de 0,35 s até < 0,002: ~2,2 s), com folga.
const PARAR_REDUZIDO: Duration = Duration::from_millis(2600);

/// Quanto esperar para o próximo quadro a `fps`. Um pouco menos que o intervalo: pedir em
/// cima da hora num monitor de 60 Hz perderia o quadro e cairia para 30.
pub fn ate_o_proximo(fps: f32) -> Duration {
    Duration::from_secs_f32(0.75 / fps.max(1.0))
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
            Event::Window(iced::window::Event::RedrawRequested(agora)) => {
                if !self.reduzir {
                    estado.reduzir_desde = None;
                }
                if self.pausado {
                    return None;
                }
                if self.reduzir {
                    let desde = *estado.reduzir_desde.get_or_insert(*agora);
                    if agora.saturating_duration_since(desde) > PARAR_REDUZIDO {
                        return None;
                    }
                }
                Some(Action::request_redraw_at(*agora + ate_o_proximo(self.fps)))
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
    contagem: Option<Contagem>,
}

/// `BIFROST_QUADROS=1`: quadros do palco e de partículas por segundo, no log.
struct Contagem {
    desde: Instant,
    tela: u32,
    particulas: u32,
}

impl Contagem {
    fn talvez() -> Option<Self> {
        let ligado = std::env::var("BIFROST_QUADROS").is_ok_and(|v| !v.is_empty() && v != "0");
        ligado.then(|| Contagem {
            desde: Instant::now(),
            tela: 0,
            particulas: 0,
        })
    }

    fn contar(&mut self, particulas: bool, pausado: bool) {
        self.tela += 1;
        self.particulas += u32::from(particulas);
        let s = self.desde.elapsed().as_secs_f32();
        if s >= 2.0 {
            log::info!(
                "palco: {:.1} quadros/s na tela, {:.1} de partículas{}",
                self.tela as f32 / s,
                self.particulas as f32 / s,
                if pausado { " (pausado)" } else { "" }
            );
            self.desde = Instant::now();
            self.tela = 0;
            self.particulas = 0;
        }
    }
}

/// Que API gráfica o iced escolheu para a janela (o `Device` do widget é o dela).
/// Escrito uma vez no log: é o que diz se a GPU está em Vulkan/DX12 ou caiu para OpenGL.
fn registrar_api(device: &wgpu::Device) {
    use std::sync::Once;
    static UMA_VEZ: Once = Once::new();
    UMA_VEZ.call_once(|| {
        let api = api_do_device(device);
        if api.starts_with("OpenGL") {
            log::warn!(
                "GPU: a janela está em {api}, não em Vulkan/DX12; fica mais lento. \
                 Confira o driver Vulkan (vulkaninfo) ou force com WGPU_BACKEND=vulkan."
            );
        } else {
            log::info!("GPU: a janela usa {api}");
        }
    });
}

/// O backend do `Device`: cada `as_hal` só responde `Some` para a API certa.
#[allow(unsafe_code)]
fn api_do_device(device: &wgpu::Device) -> &'static str {
    // SAFETY: só pergunta se o device é daquela API e solta a guarda na hora, sem usar
    // o objeto do driver.
    unsafe {
        #[cfg(any(target_os = "linux", windows))]
        if device.as_hal::<wgpu::hal::api::Vulkan>().is_some() {
            return "Vulkan";
        }
        #[cfg(windows)]
        if device.as_hal::<wgpu::hal::api::Dx12>().is_some() {
            return "DX12";
        }
        #[cfg(any(target_os = "linux", windows))]
        if device.as_hal::<wgpu::hal::api::Gles>().is_some() {
            return "OpenGL (GLES)";
        }
    }
    let _ = device;
    "outra API"
}

impl shader::Pipeline for Pipeline {
    fn new(device: &wgpu::Device, _queue: &wgpu::Queue, formato: wgpu::TextureFormat) -> Self {
        registrar_api(device);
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
            contagem: Contagem::talvez(),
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
        let novo = fx.atualizar(queue, dt);
        if let Some(c) = &mut p.contagem {
            c.contar(novo, self.fundo.pausado);
        }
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
