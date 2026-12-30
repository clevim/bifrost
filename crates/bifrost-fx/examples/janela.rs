//! Janela de teste das partículas.
//!
//! `cargo run -p bifrost-fx --example janela --release`
//!
//! Mouse mexe nas partículas, clique solta uma onda. Teclas:
//! - `M`: liga/desliga "reduzir movimento"
//! - `F`: alterna o limite de fps das partículas (60, 30, sem limite)
//! - `P`: pausa (como se estivesse transmitindo em tela cheia)
//! - `Esc`: sai
//!
//! O título mostra os fps da tela e quantos quadros de partículas foram feitos.

use std::sync::Arc;
use std::time::Instant;

use bifrost_fx::{wgpu, Config, Particulas};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowId};

struct Estado {
    janela: Arc<Window>,
    superficie: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config_sup: wgpu::SurfaceConfiguration,
    fx: Particulas,
    ultimo: Instant,
    contagem: (u32, u32, Instant),
    fps_opcao: usize,
    reduzir: bool,
    pausado: bool,
    oculto: bool,
    cursor: Option<(f32, f32)>,
}

#[derive(Default)]
struct App {
    estado: Option<Estado>,
}

const OPCOES_FPS: [Option<f32>; 3] = [Some(60.0), Some(30.0), None];

impl Estado {
    fn novo(evento: &ActiveEventLoop) -> Self {
        let atributos = Window::default_attributes()
            .with_title("Bifrost · partículas")
            .with_inner_size(winit::dpi::LogicalSize::new(1280.0, 720.0));
        let janela = Arc::new(evento.create_window(atributos).expect("criar janela"));
        let instancia = wgpu::Instance::new(&wgpu::InstanceDescriptor::from_env_or_default());
        let superficie = instancia
            .create_surface(janela.clone())
            .expect("criar superfície");
        let adaptador =
            pollster::block_on(instancia.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                force_fallback_adapter: false,
                compatible_surface: Some(&superficie),
            }))
            .expect("nenhum adaptador compatível");
        let info = adaptador.get_info();
        println!("adaptador: {} ({:?})", info.name, info.backend);
        let (device, queue) =
            pollster::block_on(adaptador.request_device(&wgpu::DeviceDescriptor {
                label: Some("janela bifrost-fx"),
                ..Default::default()
            }))
            .expect("request_device");

        let tamanho = janela.inner_size();
        let caps = superficie.get_capabilities(&adaptador);
        let formato = caps
            .formats
            .iter()
            .copied()
            .find(|f| f.is_srgb())
            .unwrap_or(caps.formats[0]);
        let config_sup = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format: formato,
            width: tamanho.width.max(1),
            height: tamanho.height.max(1),
            present_mode: wgpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: 2,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
        };
        superficie.configure(&device, &config_sup);

        let fx = Particulas::novo(
            &device,
            formato,
            config_sup.width,
            config_sup.height,
            Config {
                escala: janela.scale_factor() as f32,
                ..Config::default()
            },
        );
        println!("partículas ativas: {}", fx.ativas());

        Self {
            janela,
            superficie,
            device,
            queue,
            config_sup,
            fx,
            ultimo: Instant::now(),
            contagem: (0, 0, Instant::now()),
            fps_opcao: 0,
            reduzir: false,
            pausado: false,
            oculto: false,
            cursor: None,
        }
    }

    fn redimensionar(&mut self, largura: u32, altura: u32) {
        if largura == 0 || altura == 0 {
            return;
        }
        self.config_sup.width = largura;
        self.config_sup.height = altura;
        self.superficie.configure(&self.device, &self.config_sup);
        self.fx.redimensionar(&self.device, largura, altura);
    }

    fn quadro(&mut self) {
        let agora = Instant::now();
        let dt = (agora - self.ultimo).as_secs_f32();
        self.ultimo = agora;
        if self.fx.atualizar(&self.queue, dt) {
            self.contagem.1 += 1;
        }

        let textura = match self.superficie.get_current_texture() {
            Ok(t) => t,
            Err(wgpu::SurfaceError::Outdated | wgpu::SurfaceError::Lost) => {
                self.superficie.configure(&self.device, &self.config_sup);
                return;
            }
            Err(e) => {
                eprintln!("superfície: {e}");
                return;
            }
        };
        let vista = textura.texture.create_view(&Default::default());
        let mut encoder = self.device.create_command_encoder(&Default::default());
        self.fx.desenhar(&mut encoder, &vista);
        self.queue.submit([encoder.finish()]);
        self.janela.pre_present_notify();
        textura.present();

        self.contagem.0 += 1;
        let passado = self.contagem.2.elapsed().as_secs_f32();
        if passado >= 1.0 {
            self.janela.set_title(&format!(
                "Bifrost · partículas · tela {:.0} fps · partículas {:.0} fps · limite {} · {}{}",
                self.contagem.0 as f32 / passado,
                self.contagem.1 as f32 / passado,
                match OPCOES_FPS[self.fps_opcao] {
                    Some(f) => format!("{f:.0}"),
                    None => "livre".into(),
                },
                if self.reduzir {
                    "movimento reduzido"
                } else {
                    "movimento normal"
                },
                if self.pausado { " · pausado" } else { "" },
            ));
            self.contagem = (0, 0, Instant::now());
        }
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, evento: &ActiveEventLoop) {
        if self.estado.is_none() {
            self.estado = Some(Estado::novo(evento));
        }
    }

    fn window_event(&mut self, evento: &ActiveEventLoop, _id: WindowId, ev: WindowEvent) {
        let Some(e) = self.estado.as_mut() else {
            return;
        };
        match ev {
            WindowEvent::CloseRequested => evento.exit(),
            WindowEvent::Resized(t) => e.redimensionar(t.width, t.height),
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                e.fx.definir_escala(scale_factor as f32);
            }
            WindowEvent::CursorMoved { position, .. } => {
                let (x, y) = (position.x as f32, position.y as f32);
                e.cursor = Some((x, y));
                e.fx.mouse(x, y);
            }
            WindowEvent::CursorLeft { .. } => {
                e.cursor = None;
                e.fx.mouse_saiu();
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                if let Some((x, y)) = e.cursor {
                    e.fx.clique(x, y);
                }
            }
            WindowEvent::Occluded(oculto) => {
                e.oculto = oculto;
                e.fx.pausar(oculto || e.pausado);
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                match event.logical_key.as_ref() {
                    Key::Named(NamedKey::Escape) => evento.exit(),
                    Key::Character(c) if c.eq_ignore_ascii_case("m") => {
                        e.reduzir = !e.reduzir;
                        e.fx.reduzir_movimento(e.reduzir);
                    }
                    Key::Character(c) if c.eq_ignore_ascii_case("f") => {
                        e.fps_opcao = (e.fps_opcao + 1) % OPCOES_FPS.len();
                        e.fx.definir_fps_max(OPCOES_FPS[e.fps_opcao]);
                    }
                    Key::Character(c) if c.eq_ignore_ascii_case("p") => {
                        e.pausado = !e.pausado;
                        e.fx.pausar(e.pausado || e.oculto);
                    }
                    _ => {}
                }
            }
            WindowEvent::RedrawRequested => e.quadro(),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, evento: &ActiveEventLoop) {
        if let Some(e) = self.estado.as_ref() {
            if e.oculto {
                // oculta: não gasta nada, espera um evento
                evento.set_control_flow(ControlFlow::Wait);
            } else {
                evento.set_control_flow(ControlFlow::Poll);
                e.janela.request_redraw();
            }
        }
    }
}

fn main() {
    let laco = EventLoop::new().expect("criar laço de eventos");
    let mut app = App::default();
    laco.run_app(&mut app).expect("laço de eventos");
}
