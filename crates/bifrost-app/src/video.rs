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

use crate::movimento;

/// Um quadro decodificado (RGBA8, linhas contíguas).
#[derive(Debug)]
pub struct QuadroTela {
    pub largura: u32,
    pub altura: u32,
    pub rgba: Arc<[u8]>,
}

/// Onde o motor deixa o quadro mais novo de uma transmissão.
#[derive(Debug, Default)]
pub struct Painel {
    quadro: Mutex<Option<Arc<QuadroTela>>>,
    geracao: AtomicU64,
    primeiro: Mutex<Option<Instant>>,
}

static PROXIMO_ID: AtomicU64 = AtomicU64::new(1);

impl Painel {
    pub fn novo() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Troca o quadro (o anterior é descartado: só o mais novo importa).
    pub fn publicar(&self, q: QuadroTela) {
        if q.largura == 0 || q.altura == 0 || q.rgba.len() < (q.largura * q.altura * 4) as usize {
            return;
        }
        if let Ok(mut s) = self.quadro.lock() {
            *s = Some(Arc::new(q));
        }
        if let Ok(mut p) = self.primeiro.lock() {
            p.get_or_insert_with(Instant::now);
        }
        self.geracao.fetch_add(1, Ordering::Release);
    }

    pub fn geracao(&self) -> u64 {
        self.geracao.load(Ordering::Acquire)
    }

    pub fn primeiro_quadro(&self) -> Option<Instant> {
        self.primeiro.lock().ok().and_then(|p| *p)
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
}

#[derive(Debug)]
pub struct Estado {
    id: u64,
}

impl Default for Estado {
    fn default() -> Self {
        Self {
            id: PROXIMO_ID.fetch_add(1, Ordering::Relaxed),
        }
    }
}

impl<M> shader::Program<M> for Tela {
    type State = Estado;
    type Primitive = Primitivo;

    fn update(
        &self,
        _estado: &mut Estado,
        evento: &Event,
        _limites: Rectangle,
        _cursor: mouse::Cursor,
    ) -> Option<Action<M>> {
        // Vídeo vivo: redesenha no ritmo da tela; o upload só acontece com quadro novo.
        matches!(
            evento,
            Event::Window(iced::window::Event::RedrawRequested(_))
        )
        .then(Action::request_redraw)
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
            opacidade: opacidade * entrada,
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
}

struct Entrada {
    textura: wgpu::Texture,
    grupo: wgpu::BindGroup,
    uniforme: wgpu::Buffer,
    tamanho: (u32, u32),
    geracao: u64,
    /// Retângulo de destino (pixels físicos), já com a proporção mantida.
    destino: [f32; 4],
    visivel: bool,
    usado: bool,
}

pub struct Pipeline {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    amostrador: wgpu::Sampler,
    formato_textura: wgpu::TextureFormat,
    entradas: HashMap<u64, Entrada>,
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
        // O quadro chega em sRGB: com alvo sRGB, a textura sRGB faz a conversão certa;
        // com alvo linear, passamos os valores direto.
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
        }
    }

    fn trim(&mut self) {
        // Tiles que sumiram liberam a textura.
        self.entradas.retain(|_, e| std::mem::take(&mut e.usado));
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
                e.usado = true;
                e.visivel = false;
            }
            return;
        };
        let precisa_nova = p
            .entradas
            .get(&self.id)
            .is_none_or(|e| e.tamanho != (q.largura, q.altura));
        if precisa_nova {
            let textura = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("bifrost tile"),
                size: wgpu::Extent3d {
                    width: q.largura,
                    height: q.altura,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: p.formato_textura,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let uniforme = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("bifrost tile"),
                size: std::mem::size_of::<Uniforme>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let vista = textura.create_view(&Default::default());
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
                ],
            });
            p.entradas.insert(
                self.id,
                Entrada {
                    textura,
                    grupo,
                    uniforme,
                    tamanho: (q.largura, q.altura),
                    geracao: u64::MAX,
                    destino: [0.0; 4],
                    visivel: false,
                    usado: true,
                },
            );
        }
        let Some(e) = p.entradas.get_mut(&self.id) else {
            return;
        };
        e.usado = true;
        if e.geracao != self.geracao {
            e.geracao = self.geracao;
            queue.write_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &e.textura,
                    mip_level: 0,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                },
                &q.rgba[..(q.largura * q.altura * 4) as usize],
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(q.largura * 4),
                    rows_per_image: Some(q.altura),
                },
                wgpu::Extent3d {
                    width: q.largura,
                    height: q.altura,
                    depth_or_array_layers: 1,
                },
            );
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
        e.destino = [x, y, w, h];
        e.visivel = w >= 1.0 && h >= 1.0 && self.opacidade > 0.001;
        let u = Uniforme {
            params: [
                self.opacidade.clamp(0.0, 1.0),
                self.desfoque / w.max(1.0),
                self.desfoque / h.max(1.0),
                if self.espelhar { 1.0 } else { 0.0 },
            ],
        };
        queue.write_buffer(&e.uniforme, 0, bytemuck::bytes_of(&u));
    }

    fn render(
        &self,
        p: &Pipeline,
        encoder: &mut wgpu::CommandEncoder,
        alvo: &wgpu::TextureView,
        recorte: &Rectangle<u32>,
    ) {
        let Some(e) = p.entradas.get(&self.id) else {
            return;
        };
        if !e.visivel || recorte.width == 0 || recorte.height == 0 {
            return;
        }
        // O retângulo de destino recortado pelos limites visíveis do widget.
        let [x, y, w, h] = e.destino;
        let x0 = x.max(recorte.x as f32).floor();
        let y0 = y.max(recorte.y as f32).floor();
        let x1 = (x + w).min((recorte.x + recorte.width) as f32).ceil();
        let y1 = (y + h).min((recorte.y + recorte.height) as f32).ceil();
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let mut passe = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("bifrost tile"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: alvo,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        passe.set_viewport(x, y, w, h, 0.0, 1.0);
        passe.set_scissor_rect(x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32);
        passe.set_pipeline(&p.pipeline);
        passe.set_bind_group(0, &e.grupo, &[]);
        passe.draw(0..4, 0..1);
    }
}
