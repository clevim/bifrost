//! A imagem de cada transmissão assistida, num widget `shader` próprio.
//!
//! Os quadros não passam pelas mensagens do iced (seriam 30 a 60 reconstruções da
//! interface por segundo, por tile): o motor publica o quadro mais novo num [`Painel`]
//! compartilhado e o widget, a cada redesenho, sobe para a GPU só se a geração mudou
//! (`queue.write_texture` numa textura que fica viva enquanto o tile existe).
//!
//! As animações da web vêm junto, no shader: o tile "entra" (escala .94 → 1 em .35 s) e
//! o primeiro quadro tira o desfoque (opacidade em .6 s, desfoque de 14 px em .8 s).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use iced::mouse;
use iced::wgpu;
use iced::widget::shader::{self, Action, Viewport};
use iced::{Event, Rectangle};

use bifrost_media::CorYuv;

use crate::movimento;

/// Como estão os pixels de um [`QuadroTela`] (linhas contíguas nos dois).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Formato {
    /// RGBA8: a vista própria, com a cor inteira (sem 4:2:0).
    Rgba,
    /// Plano Y e depois UV em meia resolução: o que o decodificador entrega.
    Nv12(CorYuv),
}

/// Um quadro pronto para a GPU.
#[derive(Debug)]
pub struct QuadroTela {
    pub largura: u32,
    pub altura: u32,
    pub formato: Formato,
    pub pixels: Arc<[u8]>,
}

impl QuadroTela {
    /// Tamanho do plano UV, em amostras (NV12).
    fn croma(&self) -> (u32, u32) {
        (self.largura.div_ceil(2), self.altura.div_ceil(2))
    }

    fn bytes(&self) -> usize {
        let y = self.largura as usize * self.altura as usize;
        match self.formato {
            Formato::Rgba => y * 4,
            Formato::Nv12(_) => {
                let (l, a) = self.croma();
                y + l as usize * a as usize * 2
            }
        }
    }
}

/// `luma` e `croma` do shader: YUV → RGB conforme a matriz e a faixa do vídeo.
fn conversao(cor: CorYuv, alvo_srgb: bool) -> ([f32; 4], [f32; 4]) {
    let (kr, kb) = if cor.bt709 {
        (0.2126, 0.0722)
    } else {
        (0.299, 0.114)
    };
    let kg = 1.0 - kr - kb;
    let (soma, ganho_y, ganho_c) = if cor.completa {
        (0.0, 1.0, 1.0)
    } else {
        (-16.0 / 255.0, 255.0 / 219.0, 255.0 / 224.0)
    };
    let (rv, bu) = (2.0 * (1.0 - kr) * ganho_c, 2.0 * (1.0 - kb) * ganho_c);
    (
        [soma, ganho_y, 1.0, if alvo_srgb { 1.0 } else { 0.0 }],
        [rv, -bu * kb / kg, -rv * kr / kg, bu],
    )
}

/// Onde o motor deixa o quadro mais novo de uma transmissão.
#[derive(Debug, Default)]
pub struct Painel {
    quadro: Mutex<Option<Arc<QuadroTela>>>,
    geracao: AtomicU64,
    primeiro: Mutex<Option<Instant>>,
    ritmo: Mutex<Ritmo>,
}

/// Quando os quadros chegam: o último e o intervalo médio (para o widget acordar perto
/// da hora do próximo, em vez de redesenhar a janela no ritmo do monitor).
#[derive(Debug, Default, Clone, Copy)]
struct Ritmo {
    ultimo: Option<Instant>,
    /// Segundos entre quadros (média móvel).
    intervalo: f32,
}

impl Ritmo {
    fn chegou(&mut self, agora: Instant) {
        if let Some(u) = self.ultimo {
            let d = agora
                .saturating_duration_since(u)
                .as_secs_f32()
                .clamp(1.0 / 240.0, 0.5);
            self.intervalo = if self.intervalo <= 0.0 {
                d
            } else {
                self.intervalo * 0.85 + d * 0.15
            };
        }
        self.ultimo = Some(agora);
    }

    /// Quando olhar de novo se há quadro novo.
    fn proxima_olhada(&self, agora: Instant) -> Instant {
        use std::time::Duration;
        let intervalo = if self.intervalo > 0.0 {
            self.intervalo.clamp(1.0 / 120.0, 0.1)
        } else {
            1.0 / 30.0
        };
        let Some(u) = self.ultimo else {
            return agora + Duration::from_millis(50);
        };
        let previsto = u + Duration::from_secs_f32(intervalo);
        if previsto > agora + Duration::from_millis(1) {
            return previsto;
        }
        // atrasado: olha mais vezes por um tempo; parado (tela estática, conexão
        // presa), olha devagar
        if agora.saturating_duration_since(u).as_secs_f32() > 3.0 * intervalo {
            agora + Duration::from_millis(50)
        } else {
            agora + Duration::from_secs_f32((intervalo / 4.0).max(0.002))
        }
    }
}

static PROXIMO_ID: AtomicU64 = AtomicU64::new(1);

impl Painel {
    pub fn novo() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Troca o quadro (o anterior é descartado: só o mais novo importa).
    pub fn publicar(&self, q: QuadroTela) {
        if q.largura == 0 || q.altura == 0 || q.pixels.len() < q.bytes() {
            return;
        }
        if let Ok(mut s) = self.quadro.lock() {
            *s = Some(Arc::new(q));
        }
        let agora = Instant::now();
        if let Ok(mut p) = self.primeiro.lock() {
            p.get_or_insert(agora);
        }
        if let Ok(mut r) = self.ritmo.lock() {
            r.chegou(agora);
        }
        self.geracao.fetch_add(1, Ordering::Release);
    }

    pub fn geracao(&self) -> u64 {
        self.geracao.load(Ordering::Acquire)
    }

    pub fn primeiro_quadro(&self) -> Option<Instant> {
        self.primeiro.lock().ok().and_then(|p| *p)
    }

    /// Largura e altura do quadro mais novo.
    pub fn tamanho(&self) -> Option<(u32, u32)> {
        self.quadro
            .lock()
            .ok()
            .and_then(|q| q.as_ref().map(|q| (q.largura, q.altura)))
    }

    fn atual(&self) -> Option<Arc<QuadroTela>> {
        self.quadro.lock().ok().and_then(|q| q.clone())
    }
}

/// O programa do widget de um tile.
#[derive(Debug, Clone)]
pub struct Tela {
    pub painel: Arc<Painel>,
    /// Quando o tile apareceu (animação "entra").
    pub criado: Instant,
    /// A própria câmera aparece espelhada.
    pub espelhar: bool,
    pub reduzir: bool,
    /// Janela minimizada: para de pedir redesenho e envio de textura à GPU.
    pub pausado: bool,
    /// Opacidade do PiP flutuante (`1.0` normal).
    pub opacidade: f32,
}

#[derive(Debug)]
pub struct Estado {
    id: u64,
    /// A geração do último quadro que este widget mandou desenhar.
    visto: u64,
}

impl Default for Estado {
    fn default() -> Self {
        Self {
            id: PROXIMO_ID.fetch_add(1, Ordering::Relaxed),
            visto: u64::MAX,
        }
    }
}

impl<M> shader::Program<M> for Tela {
    type State = Estado;
    type Primitive = Primitivo;

    fn update(
        &self,
        estado: &mut Estado,
        evento: &Event,
        _limites: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Option<Action<M>> {
        let Event::Window(iced::window::Event::RedrawRequested(agora)) = evento else {
            return None;
        };
        if self.pausado {
            return None;
        }
        // Durante a entrada (escala, opacidade, desfoque), todo quadro da tela.
        let animando = !self.reduzir
            && (movimento::decorrido(self.criado, *agora) < 0.4
                || self
                    .painel
                    .primeiro_quadro()
                    .is_some_and(|t| movimento::decorrido(t, *agora) < 0.85));
        estado.visto = self.painel.geracao();
        if animando {
            return Some(Action::request_redraw());
        }
        // Depois, só perto de quando o próximo quadro deve chegar: a janela não
        // redesenha no ritmo do monitor (144 Hz) por causa de um vídeo de 30 fps.
        let ritmo = self.painel.ritmo.lock().map(|r| *r).unwrap_or_default();
        Some(Action::request_redraw_at(ritmo.proxima_olhada(*agora)))
    }

    fn draw(&self, estado: &Estado, _cursor: mouse::Cursor, _limites: Rectangle) -> Primitivo {
        let agora = Instant::now();
        let entrada = movimento::progresso(self.criado, agora, 0.35, self.reduzir);
        let (opacidade, desfoque) = match self.painel.primeiro_quadro() {
            Some(t) => (
                movimento::progresso(t, agora, 0.6, self.reduzir),
                14.0 * (1.0 - movimento::progresso(t, agora, 0.8, self.reduzir)),
            ),
            None => (0.0, 14.0),
        };
        Primitivo {
            id: estado.id,
            geracao: self.painel.geracao(),
            quadro: self.painel.atual(),
            escala: 0.94 + 0.06 * entrada,
            opacidade: opacidade * entrada * self.opacidade.clamp(0.2, 1.0),
            desfoque: desfoque + 6.0 * (1.0 - entrada),
            espelhar: self.espelhar,
        }
    }
}

#[derive(Debug)]
pub struct Primitivo {
    id: u64,
    geracao: u64,
    quadro: Option<Arc<QuadroTela>>,
    escala: f32,
    opacidade: f32,
    /// Raio do desfoque, em pixels da tela.
    desfoque: f32,
    espelhar: bool,
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Uniforme {
    /// x = opacidade, y/z = raio do desfoque em uv, w = espelhar.
    params: [f32; 4],
    /// O pedaço da imagem que cabe na área visível (u0, v0, u1, v1): o viewport do wgpu
    /// não pode sair da janela, então o que sai é cortado aqui, não esticado.
    recorte: [f32; 4],
    /// Conversão de NV12 (ver [`conversao`]); zeros em RGBA.
    luma: [f32; 4],
    croma: [f32; 4],
}

struct Entrada {
    /// RGBA ou só o Y; no NV12, o UV vem na segunda.
    textura: wgpu::Texture,
    textura_uv: wgpu::Texture,
    /// O formato muda a textura; a matriz de cor, não.
    nv12: bool,
    grupo: wgpu::BindGroup,
    uniforme: wgpu::Buffer,
    tamanho: (u32, u32),
    geracao: u64,
    /// Retângulo de destino (pixels físicos), já com a proporção mantida.
    destino: [f32; 4],
    visivel: bool,
    /// Último `prepare` que usou esta entrada.
    usado: Instant,
}

/// Quanto tempo uma textura sem uso fica guardada antes de ser liberada.
const SEM_USO: std::time::Duration = std::time::Duration::from_secs(2);

pub struct Pipeline {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    amostrador: wgpu::Sampler,
    formato_textura: wgpu::TextureFormat,
    entradas: HashMap<u64, Entrada>,
    contagem: Option<Contagem>,
}

/// `BIFROST_QUADROS=1`: desenhos por segundo (somando as janelas) e quanto de imagem
/// sobe para a GPU, no log a cada 2 s. Mostra que cada quadro decodificado sobe uma vez
/// só, com uma janela destacada ou não.
struct Contagem {
    desde: Instant,
    desenhos: u32,
    envios: u32,
    bytes: u64,
}

impl Contagem {
    fn talvez() -> Option<Self> {
        let ligado = std::env::var("BIFROST_QUADROS").is_ok_and(|v| !v.is_empty() && v != "0");
        ligado.then(|| Contagem {
            desde: Instant::now(),
            desenhos: 0,
            envios: 0,
            bytes: 0,
        })
    }

    fn desenho(&mut self, texturas: usize) {
        self.desenhos += 1;
        let s = self.desde.elapsed().as_secs_f32();
        if s >= 2.0 {
            log::info!(
                "vídeo: {:.1} desenhos/s (todas as janelas), {:.1} quadros subidos/s, {:.1} MB/s, {} texturas",
                self.desenhos as f32 / s,
                self.envios as f32 / s,
                self.bytes as f32 / s / 1e6,
                texturas
            );
            *self = Contagem {
                desde: Instant::now(),
                desenhos: 0,
                envios: 0,
                bytes: 0,
            };
        }
    }
}

impl shader::Pipeline for Pipeline {
    fn new(device: &wgpu::Device, _queue: &wgpu::Queue, formato: wgpu::TextureFormat) -> Self {
        let modulo = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("bifrost tile"),
            source: wgpu::ShaderSource::Wgsl(include_str!("video.wgsl").into()),
        });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bifrost tile"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("bifrost tile"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("bifrost tile"),
            layout: Some(&pl),
            vertex: wgpu::VertexState {
                module: &modulo,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &modulo,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: formato,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });
        let amostrador = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("bifrost tile"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        // O quadro chega em sRGB: com alvo sRGB, a textura sRGB faz a conversão certa (em
        // NV12, quem faz é o shader); com alvo linear, passamos os valores direto.
        let formato_textura = if formato.is_srgb() {
            wgpu::TextureFormat::Rgba8UnormSrgb
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        };
        Self {
            pipeline,
            layout,
            amostrador,
            formato_textura,
            entradas: HashMap::new(),
            contagem: Contagem::talvez(),
        }
    }

    fn trim(&mut self) {
        // Tiles que sumiram liberam a textura. Por idade, não por "usado desde o último
        // trim": o iced_wgpu tem um armazenamento de primitivos só para todas as janelas e
        // chama `trim` depois de desenhar CADA uma; contar por trim apagaria a textura da
        // janela destacada a cada quadro da principal (e vice-versa), e cada quadro
        // recriaria a textura e subiria a imagem de novo.
        let agora = Instant::now();
        self.entradas
            .retain(|_, e| agora.saturating_duration_since(e.usado) < SEM_USO);
        let n = self.entradas.len();
        if let Some(c) = &mut self.contagem {
            c.desenho(n);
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
        let Some(q) = &self.quadro else {
            if let Some(e) = p.entradas.get_mut(&self.id) {
                e.usado = Instant::now();
                e.visivel = false;
            }
            return;
        };
        let nv12 = q.formato != Formato::Rgba;
        let precisa_nova = p
            .entradas
            .get(&self.id)
            .is_none_or(|e| e.tamanho != (q.largura, q.altura) || e.nv12 != nv12);
        if precisa_nova {
            let criar = |(width, height), format| {
                device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("bifrost tile"),
                    size: wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                })
            };
            let tamanho = (q.largura, q.altura);
            let (textura, textura_uv) = if nv12 {
                (
                    criar(tamanho, wgpu::TextureFormat::R8Unorm),
                    criar(q.croma(), wgpu::TextureFormat::Rg8Unorm),
                )
            } else {
                // o shader não lê o UV em RGBA, mas o lugar dele tem de estar ocupado
                (
                    criar(tamanho, p.formato_textura),
                    criar((1, 1), wgpu::TextureFormat::Rg8Unorm),
                )
            };
            let uniforme = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("bifrost tile"),
                size: std::mem::size_of::<Uniforme>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let vista = textura.create_view(&Default::default());
            let vista_uv = textura_uv.create_view(&Default::default());
            let grupo = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("bifrost tile"),
                layout: &p.layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&vista),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(&p.amostrador),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: uniforme.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(&vista_uv),
                    },
                ],
            });
            p.entradas.insert(
                self.id,
                Entrada {
                    textura,
                    textura_uv,
                    nv12,
                    grupo,
                    uniforme,
                    tamanho: (q.largura, q.altura),
                    geracao: u64::MAX,
                    destino: [0.0; 4],
                    visivel: false,
                    usado: Instant::now(),
                },
            );
        }
        let Some(e) = p.entradas.get_mut(&self.id) else {
            return;
        };
        e.usado = Instant::now();
        if e.geracao != self.geracao {
            e.geracao = self.geracao;
            if let Some(c) = &mut p.contagem {
                c.envios += 1;
                c.bytes += q.bytes() as u64;
            }
            let subir = |textura, dados: &[u8], (width, height), passo| {
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: textura,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    dados,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(passo),
                        rows_per_image: Some(height),
                    },
                    wgpu::Extent3d {
                        width,
                        height,
                        depth_or_array_layers: 1,
                    },
                );
            };
            let tamanho = (q.largura, q.altura);
            let pixels = &q.pixels[..q.bytes()];
            if nv12 {
                let (y, uv) = pixels.split_at(q.largura as usize * q.altura as usize);
                subir(&e.textura, y, tamanho, q.largura);
                subir(&e.textura_uv, uv, q.croma(), q.croma().0 * 2);
            } else {
                subir(&e.textura, pixels, tamanho, q.largura * 4);
            }
        }

        // "contain": cabe inteiro, centralizado, com a escala da animação de entrada.
        let s = viewport.scale_factor();
        let (bw, bh) = (limites.width * s, limites.height * s);
        let proporcao = q.largura as f32 / q.altura as f32;
        let (mut w, mut h) = if bw / bh > proporcao {
            (bh * proporcao, bh)
        } else {
            (bw, bw / proporcao)
        };
        w *= self.escala;
        h *= self.escala;
        let x = limites.x * s + (bw - w) / 2.0;
        let y = limites.y * s + (bh - h) / 2.0;
        // a parte visível: dentro do widget e dentro da janela
        let alvo = viewport.physical_size();
        let x0 = x.max(limites.x * s).max(0.0);
        let y0 = y.max(limites.y * s).max(0.0);
        let x1 = (x + w).min(limites.x * s + bw).min(alvo.width as f32);
        let y1 = (y + h).min(limites.y * s + bh).min(alvo.height as f32);
        e.destino = [x0, y0, x1 - x0, y1 - y0];
        e.visivel =
            w >= 1.0 && h >= 1.0 && x1 - x0 >= 1.0 && y1 - y0 >= 1.0 && self.opacidade > 0.001;
        let (luma, croma) = match q.formato {
            Formato::Rgba => Default::default(),
            Formato::Nv12(cor) => conversao(cor, p.formato_textura.is_srgb()),
        };
        let u = Uniforme {
            luma,
            croma,
            params: [
                self.opacidade.clamp(0.0, 1.0),
                self.desfoque / w.max(1.0),
                self.desfoque / h.max(1.0),
                if self.espelhar { 1.0 } else { 0.0 },
            ],
            recorte: [
                (x0 - x) / w.max(1.0),
                (y0 - y) / h.max(1.0),
                (x1 - x) / w.max(1.0),
                (y1 - y) / h.max(1.0),
            ],
        };
        queue.write_buffer(&e.uniforme, 0, bytemuck::bytes_of(&u));
    }

    // Desenha dentro do passe de render do próprio iced (`draw`), sem abrir outro: um
    // passe a mais por tile custava, em cada quadro, terminar o passe do iced, abrir o
    // nosso e abrir de novo o dele (no lavapipe, cada passe relê e regrava a janela
    // inteira).
    fn draw(&self, p: &Pipeline, passe: &mut wgpu::RenderPass<'_>) -> bool {
        let Some(e) = p.entradas.get(&self.id) else {
            return true;
        };
        if !e.visivel {
            return true;
        }
        let [x, y, w, h] = e.destino;
        passe.set_viewport(x, y, w, h, 0.0, 1.0);
        passe.set_pipeline(&p.pipeline);
        passe.set_bind_group(0, &e.grupo, &[]);
        passe.draw(0..4, 0..1);
        true
    }
}

#[cfg(test)]
mod testes {
    use super::*;
    use std::time::Duration;

    #[test]
    fn yuv_vira_rgb() {
        let rgb = |bt709, completa, [y, u, v]: [f32; 3]| {
            let (l, c) = conversao(CorYuv { bt709, completa }, false);
            let y = (y / 255.0 + l[0]) * l[1];
            let (u, v) = ((u - 128.0) / 255.0, (v - 128.0) / 255.0);
            [y + c[0] * v, y + c[1] * u + c[2] * v, y + c[3] * u].map(|x| (x * 255.0).round())
        };
        assert_eq!(rgb(true, false, [235.0, 128.0, 128.0]), [255.0; 3]);
        assert_eq!(rgb(false, false, [16.0, 128.0, 128.0]), [0.0; 3]);
        assert_eq!(rgb(true, true, [200.0, 128.0, 128.0]), [200.0; 3]);
        // vermelho puro nas duas matrizes (valores arredondados para 8 bits)
        for (bt709, yuv) in [(true, [63.0, 102.0, 240.0]), (false, [81.0, 90.0, 240.0])] {
            let [r, g, b] = rgb(bt709, false, yuv);
            assert!(
                r >= 253.0 && g.abs() <= 2.0 && b.abs() <= 2.0,
                "{r} {g} {b}"
            );
        }
    }

    #[test]
    fn acorda_perto_do_proximo_quadro() {
        let t0 = Instant::now();
        let mut r = Ritmo::default();
        // 30 fps
        for i in 0..20 {
            r.chegou(t0 + Duration::from_millis(33 * i));
        }
        let ultimo = t0 + Duration::from_millis(33 * 19);
        assert!((r.intervalo - 0.033).abs() < 0.003, "{}", r.intervalo);
        // logo depois de um quadro: dorme até perto do próximo (não redesenha no ritmo do
        // monitor)
        let p = r.proxima_olhada(ultimo + Duration::from_millis(2));
        let espera = p.saturating_duration_since(ultimo).as_secs_f32();
        assert!((0.028..0.04).contains(&espera), "{espera}");
        // atrasado: olha a cada ~8 ms
        let agora = ultimo + Duration::from_millis(40);
        let d = r
            .proxima_olhada(agora)
            .saturating_duration_since(agora)
            .as_secs_f32();
        assert!((0.005..0.012).contains(&d), "{d}");
        // parado (tela estática): olha devagar, 20 vezes por segundo
        let agora = ultimo + Duration::from_millis(500);
        let d = r
            .proxima_olhada(agora)
            .saturating_duration_since(agora)
            .as_secs_f32();
        assert!((d - 0.05).abs() < 0.001, "{d}");
    }
}
