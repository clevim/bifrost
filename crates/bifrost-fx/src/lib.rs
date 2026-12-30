//! # bifrost-fx
//!
//! Partículas reativas ao mouse na GPU, com wgpu: a versão nativa do fundo animado
//! do Bifrost atual (página web, Canvas 2D), agora com simulação em compute shader,
//! rastros com borda suave, luz em HDR com bloom e um leve parallax 3D.
//!
//! ## Como usar
//!
//! ```no_run
//! # fn exemplo(device: &wgpu::Device, queue: &wgpu::Queue, view: &wgpu::TextureView) {
//! use bifrost_fx::{Config, Particulas};
//!
//! let mut fx = Particulas::novo(
//!     device,
//!     wgpu::TextureFormat::Bgra8UnormSrgb,
//!     1280,
//!     720,
//!     Config::default(),
//! );
//! fx.mouse(400.0, 300.0);
//! // a cada quadro da tela:
//! fx.atualizar(queue, 1.0 / 60.0);
//! let mut encoder = device.create_command_encoder(&Default::default());
//! fx.desenhar(&mut encoder, view);
//! queue.submit([encoder.finish()]);
//! # }
//! ```
//!
//! ## Dentro do iced
//!
//! Pensado para o widget `shader` do iced: em `Primitive::prepare(device, queue, ...)`
//! chame [`Particulas::redimensionar`] com o tamanho do widget em pixels físicos (se
//! mudou) e [`Particulas::atualizar`]; em `Primitive::render(encoder, target,
//! clip_bounds)` chame [`Particulas::desenhar_em`] com o retângulo do widget. As
//! coordenadas de [`Particulas::mouse`] e [`Particulas::clique`] são relativas ao widget. A crate não depende do iced; ela usa a mesma versão maior
//! de wgpu do iced 0.14 (wgpu 27), por isso o `Device` do iced serve direto. O wgpu é
//! reexportado em [`wgpu`] para o app usar exatamente a mesma versão.
//!
//! ## Orçamento de GPU
//!
//! O app de transmissão não pode disputar GPU com o encoder de vídeo. Por isso:
//! - a simulação anda em passos fixos ([`Config::passo_fixo`]) e as partículas têm um
//!   limite de quadros próprio ([`Config::fps_max`]), separado do fps da tela; nos
//!   quadros da tela entre um quadro de partículas e outro, [`Particulas::desenhar`] só
//!   recompõe a última imagem (uma passada de tela cheia, barata);
//! - [`Particulas::pausar`] congela tudo (janela oculta, transmitindo em tela cheia);
//! - [`Particulas::reduzir_movimento`] congela devagar e, parado, não gasta nada além
//!   da recomposição.
//!
//! Requisitos do adaptador: compute shaders e textura `Rgba16Float` renderizável com
//! mistura (Vulkan, DX12 e Metal têm; WebGL2 não).

#![forbid(unsafe_code)]

use std::mem::size_of;
use std::num::NonZeroU64;

pub use wgpu;

/// Paleta provisória (sRGB 0..1), fria: azul, ciano, violeta, verde-água e branco
/// azulado. Troque aqui (ou em [`Config::paleta`]) pelas cores exatas do Bifrost.
pub const PALETA: [[f32; 3]; 5] = [
    [0.30, 0.55, 1.00], // azul
    [0.22, 0.86, 0.98], // ciano
    [0.60, 0.44, 1.00], // violeta
    [0.26, 0.90, 0.74], // verde-água
    [0.84, 0.91, 1.00], // branco azulado
];

/// Cor de fundo provisória (sRGB 0..1): azul-marinho bem escuro.
pub const FUNDO: [f32; 3] = [0.020, 0.028, 0.055];

/// Quantos passos fixos cabem num quadro de partículas (o resto é descartado, para
/// não entrar em espiral quando a máquina engasga).
const MAX_PASSOS: usize = 8;
/// Ondas de clique ao mesmo tempo.
const MAX_ONDAS: usize = 4;
/// Tamanho do grupo de trabalho do compute shader.
const GRUPO: u32 = 256;
/// Formato da textura de luz.
const FORMATO_HDR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// Velocidade do anel da onda de clique (pixels lógicos por segundo).
const VELOCIDADE_ONDA: f32 = 520.0;
/// Duração da onda de clique (segundos).
const DURACAO_ONDA: f32 = 1.4;
/// Margem (pixels lógicos) do domínio da simulação fora da tela, onde fica a emenda
/// da volta (ver `envolver` em sim.wgsl). Cobre o rastro mais longo (18 px) e o
/// deslocamento do parallax.
const MARGEM: f32 = 48.0;

/// Configuração das partículas. `Config::default()` reproduz o Bifrost atual com as
/// melhorias ligadas.
#[derive(Clone, Debug)]
pub struct Config {
    /// Teto de partículas (o buffer é alocado com esse tamanho). Até ~20 mil é barato.
    pub max_particulas: u32,
    /// Área (pixels lógicos²) por partícula. O original usa 900 com teto de 1600;
    /// com a profundidade, um pouco mais denso fica melhor.
    pub area_por_particula: f32,
    /// Cores (sRGB 0..1); a partícula `i` usa `paleta[i % 5]`.
    pub paleta: [[f32; 3]; 5],
    /// Pixels físicos por pixel lógico (fator de escala da tela). O campo de fluxo e o
    /// raio do mouse ficam em pixels lógicos, então a aparência não muda com o DPI.
    pub escala: f32,
    /// Passo fixo da simulação, em segundos (1/60 = idêntico ao original a 60 Hz).
    pub passo_fixo: f32,
    /// Limite de quadros por segundo das partículas (`None` = acompanha a tela).
    pub fps_max: Option<f32>,
    /// Raio de alcance do mouse (pixels lógicos).
    pub raio_mouse: f32,
    /// Força do empurrão do mouse (1.4 no original).
    pub forca_mouse: f32,
    /// Constante de tempo (s) da inércia do mouse: o campo segue o cursor suavemente.
    pub inercia_mouse: f32,
    /// Liga a onda de clique.
    pub onda_clique: bool,
    /// Força da onda de clique.
    pub forca_onda: f32,
    /// Inclinação máxima da câmera seguindo o mouse, em graus.
    pub inclinacao_graus: f32,
    /// Profundidade da cena (pixels lógicos) entre a camada da frente e a do fundo.
    pub profundidade: f32,
    /// Distância focal da câmera (pixels lógicos). Maior = perspectiva mais fraca.
    pub distancia_focal: f32,
    /// Multiplicador da luz das partículas.
    pub exposicao: f32,
    /// Força do bloom (0 desliga o efeito, mas a cadeia continua).
    pub forca_bloom: f32,
    /// Níveis do bloom (1 a 6; 5 é um bom meio-termo).
    pub niveis_bloom: u32,
    /// `Some(cor)` pinta o fundo (sRGB 0..1); `None` soma a luz por cima do que já
    /// está no alvo (mistura aditiva).
    pub fundo: Option<[f32; 3]>,
    /// Semente do gerador aleatório (mesma semente = mesma cena).
    pub semente: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            max_particulas: 20_000,
            area_por_particula: 450.0,
            paleta: PALETA,
            escala: 1.0,
            passo_fixo: 1.0 / 60.0,
            fps_max: Some(60.0),
            raio_mouse: 110.0,
            forca_mouse: 1.4,
            inercia_mouse: 0.12,
            onda_clique: true,
            forca_onda: 0.9,
            inclinacao_graus: 3.5,
            profundidade: 600.0,
            distancia_focal: 1400.0,
            exposicao: 1.0,
            forca_bloom: 0.55,
            niveis_bloom: 5,
            fundo: Some(FUNDO),
            semente: 0x00B1_F905,
        }
    }
}

/// Estado de uma partícula na GPU (mesmo layout de `Particula` em comum.wgsl).
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct Particula {
    pos: [f32; 2],
    vel: [f32; 2],
    z: f32,
    k: u32,
    semente: u32,
    brilho: f32,
}

/// Uniforme de um passo de simulação (mesmo layout de `Passo` em sim.wgsl).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct Passo {
    tela: [f32; 4],
    fases: [f32; 4],
    mouse: [f32; 4],
    camera: [f32; 4],
    extra: [f32; 4],
    contagem: [u32; 4],
    ondas: [[f32; 4]; MAX_ONDAS],
}

/// Uniforme do desenho dos rastros (mesmo layout de `Desenho` em rastro.wgsl).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct Desenho {
    tela: [f32; 4],
    camera: [f32; 4],
    visual: [f32; 4],
    paleta: [[f32; 4]; 5],
}

/// Uniforme da composição final (mesmo layout de `Final` em final.wgsl).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
struct Composicao {
    fundo: [f32; 4],
    params: [f32; 4],
}

#[derive(Clone, Copy, Debug)]
struct Onda {
    x: f32,
    y: f32,
    idade: f32,
}

/// Gerador aleatório pequeno (SplitMix64) para o estado inicial.
struct Aleatorio(u64);

impl Aleatorio {
    fn proximo(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn real(&mut self) -> f32 {
        (self.proximo() >> 40) as f32 / (1u64 << 24) as f32
    }
}

/// Texturas que dependem do tamanho da tela.
struct Alvos {
    hdr: wgpu::TextureView,
    niveis: Vec<wgpu::TextureView>,
    /// `grupos_bloom[0]` lê o HDR; `grupos_bloom[i]` lê `niveis[i - 1]`.
    grupos_bloom: Vec<wgpu::BindGroup>,
    grupo_final: wgpu::BindGroup,
}

/// Retângulo de desenho no alvo, em pixels físicos.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Retangulo {
    /// Canto esquerdo.
    pub x: f32,
    /// Canto de cima.
    pub y: f32,
    /// Largura (deve ser a dada em [`Particulas::redimensionar`]).
    pub largura: f32,
    /// Altura (deve ser a dada em [`Particulas::redimensionar`]).
    pub altura: f32,
}

/// O sistema de partículas: estado na GPU, pipelines e o relógio da simulação.
pub struct Particulas {
    config: Config,
    capacidade: u32,
    ativas: u32,
    largura: u32,
    altura: u32,
    passo_alinhado: u64,

    buffer_particulas: wgpu::Buffer,
    buffer_passos: wgpu::Buffer,
    buffer_desenho: wgpu::Buffer,
    buffer_composicao: wgpu::Buffer,
    grupo_sim: wgpu::BindGroup,
    grupo_desenho: wgpu::BindGroup,
    layout_bloom: wgpu::BindGroupLayout,
    layout_final: wgpu::BindGroupLayout,
    amostrador: wgpu::Sampler,
    pipeline_sim: wgpu::ComputePipeline,
    pipeline_rastro: wgpu::RenderPipeline,
    pipeline_reduzir: wgpu::RenderPipeline,
    pipeline_ampliar: wgpu::RenderPipeline,
    pipeline_final: wgpu::RenderPipeline,
    alvos: Alvos,

    // relógio e estado do lado da CPU
    acumulador: f32,
    desde_quadro: f32,
    fase: [f64; 3],
    ritmo: f32,
    reduzir: bool,
    pausado: bool,
    mouse_alvo: Option<[f32; 2]>,
    mouse_suave: [f32; 2],
    presenca_mouse: f32,
    camera: [f32; 2],
    ondas: Vec<Onda>,
    reescala: [f32; 2],
    passos: Vec<Passo>,
    contador_passos: u32,
    passos_escritos: u32,
    quadro_devido: bool,
    forcar_quadro: bool,
}

impl Particulas {
    /// Cria o sistema para um alvo de `largura` × `altura` pixels físicos no formato
    /// `formato_saida` (o formato da textura onde [`Particulas::desenhar`] vai escrever).
    pub fn novo(
        device: &wgpu::Device,
        formato_saida: wgpu::TextureFormat,
        largura: u32,
        altura: u32,
        config: Config,
    ) -> Self {
        let mut config = config;
        config.max_particulas = config.max_particulas.max(1);
        config.niveis_bloom = config.niveis_bloom.clamp(1, 6);
        config.escala = config.escala.max(0.1);
        config.passo_fixo = config.passo_fixo.clamp(1.0 / 480.0, 0.1);
        let largura = largura.max(1);
        let altura = altura.max(1);
        let capacidade = config.max_particulas;

        // estado inicial na CPU, uma vez só
        let (lw, lh) = (
            largura as f32 / config.escala,
            altura as f32 / config.escala,
        );
        let mut rng = Aleatorio(config.semente);
        let iniciais: Vec<Particula> = (0..capacidade)
            .map(|i| Particula {
                pos: [
                    rng.real() * (lw + 2.0 * MARGEM) - MARGEM,
                    rng.real() * (lh + 2.0 * MARGEM) - MARGEM,
                ],
                vel: [0.0, 0.0],
                z: rng.real(),
                k: i % 5,
                semente: rng.proximo() as u32,
                brilho: rng.real(),
            })
            .collect();
        let buffer_particulas = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("bifrost-fx partículas"),
            size: (size_of::<Particula>() as u64) * capacidade as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::VERTEX,
            mapped_at_creation: true,
        });
        buffer_particulas
            .slice(..)
            .get_mapped_range_mut()
            .copy_from_slice(bytemuck::cast_slice(&iniciais));
        buffer_particulas.unmap();

        let alinhamento = device.limits().min_uniform_buffer_offset_alignment as u64;
        let passo_alinhado = (size_of::<Passo>() as u64).div_ceil(alinhamento) * alinhamento;
        let buffer_passos = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("bifrost-fx passos"),
            size: passo_alinhado * MAX_PASSOS as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let buffer_desenho = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("bifrost-fx desenho"),
            size: size_of::<Desenho>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let buffer_composicao = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("bifrost-fx composição"),
            size: size_of::<Composicao>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: true,
        });
        {
            let fundo = config.fundo.map(linear3);
            let comp = Composicao {
                fundo: match fundo {
                    Some(c) => [c[0], c[1], c[2], 1.0],
                    None => [0.0; 4],
                },
                params: [
                    config.forca_bloom,
                    if formato_saida.is_srgb() { 0.0 } else { 1.0 },
                    0.0,
                    0.0,
                ],
            };
            buffer_composicao
                .slice(..)
                .get_mapped_range_mut()
                .copy_from_slice(bytemuck::bytes_of(&comp));
        }
        buffer_composicao.unmap();

        // shaders
        let comum = include_str!("shaders/comum.wgsl");
        let tela = include_str!("shaders/tela.wgsl");
        let modulo = |rotulo: &str, partes: &[&str]| {
            device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(rotulo),
                source: wgpu::ShaderSource::Wgsl(partes.concat().into()),
            })
        };
        let mod_sim = modulo("bifrost-fx sim", &[comum, include_str!("shaders/sim.wgsl")]);
        let mod_rastro = modulo(
            "bifrost-fx rastro",
            &[comum, include_str!("shaders/rastro.wgsl")],
        );
        let mod_bloom = modulo(
            "bifrost-fx bloom",
            &[tela, include_str!("shaders/bloom.wgsl")],
        );
        let mod_final = modulo(
            "bifrost-fx final",
            &[comum, tela, include_str!("shaders/final.wgsl")],
        );

        // simulação
        let layout_sim = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bifrost-fx sim"),
            entries: &[
                entrada_uniforme(0, wgpu::ShaderStages::COMPUTE, true, size_of::<Passo>()),
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::COMPUTE,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: false },
                        has_dynamic_offset: false,
                        min_binding_size: NonZeroU64::new(size_of::<Particula>() as u64),
                    },
                    count: None,
                },
            ],
        });
        let grupo_sim = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bifrost-fx sim"),
            layout: &layout_sim,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &buffer_passos,
                        offset: 0,
                        size: NonZeroU64::new(size_of::<Passo>() as u64),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: buffer_particulas.as_entire_binding(),
                },
            ],
        });
        let pipeline_sim = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: Some("bifrost-fx sim"),
            layout: Some(
                &device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("bifrost-fx sim"),
                    bind_group_layouts: &[&layout_sim],
                    push_constant_ranges: &[],
                }),
            ),
            module: &mod_sim,
            entry_point: Some("passo_sim"),
            compilation_options: Default::default(),
            cache: None,
        });

        // rastros
        let layout_desenho = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bifrost-fx desenho"),
            entries: &[entrada_uniforme(
                0,
                wgpu::ShaderStages::VERTEX,
                false,
                size_of::<Desenho>(),
            )],
        });
        let grupo_desenho = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bifrost-fx desenho"),
            layout: &layout_desenho,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: buffer_desenho.as_entire_binding(),
            }],
        });
        let aditivo = wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::One,
                operation: wgpu::BlendOperation::Add,
            },
        };
        let atributos = [
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x2,
                offset: 0,
                shader_location: 0,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32x2,
                offset: 8,
                shader_location: 1,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32,
                offset: 16,
                shader_location: 2,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Uint32,
                offset: 20,
                shader_location: 3,
            },
            wgpu::VertexAttribute {
                format: wgpu::VertexFormat::Float32,
                offset: 28,
                shader_location: 4,
            },
        ];
        let pipeline_rastro = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("bifrost-fx rastro"),
            layout: Some(
                &device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("bifrost-fx rastro"),
                    bind_group_layouts: &[&layout_desenho],
                    push_constant_ranges: &[],
                }),
            ),
            vertex: wgpu::VertexState {
                module: &mod_rastro,
                entry_point: Some("vs_rastro"),
                compilation_options: Default::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: size_of::<Particula>() as u64,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &atributos,
                }],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &mod_rastro,
                entry_point: Some("fs_rastro"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: FORMATO_HDR,
                    blend: Some(aditivo),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview: None,
            cache: None,
        });

        // bloom
        let layout_bloom = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bifrost-fx bloom"),
            entries: &[entrada_textura(0), entrada_amostrador(1)],
        });
        let layout_pl_bloom = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("bifrost-fx bloom"),
            bind_group_layouts: &[&layout_bloom],
            push_constant_ranges: &[],
        });
        let pipeline_tela = |rotulo: &str,
                             layout: &wgpu::PipelineLayout,
                             modulo: &wgpu::ShaderModule,
                             fs: &str,
                             formato: wgpu::TextureFormat,
                             mistura: Option<wgpu::BlendState>| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(rotulo),
                layout: Some(layout),
                vertex: wgpu::VertexState {
                    module: modulo,
                    entry_point: Some("vs_tela"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: modulo,
                    entry_point: Some(fs),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: formato,
                        blend: mistura,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview: None,
                cache: None,
            })
        };
        let pipeline_reduzir = pipeline_tela(
            "bifrost-fx reduzir",
            &layout_pl_bloom,
            &mod_bloom,
            "fs_reduzir",
            FORMATO_HDR,
            None,
        );
        let pipeline_ampliar = pipeline_tela(
            "bifrost-fx ampliar",
            &layout_pl_bloom,
            &mod_bloom,
            "fs_ampliar",
            FORMATO_HDR,
            Some(aditivo),
        );

        // composição
        let layout_final = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("bifrost-fx final"),
            entries: &[
                entrada_textura(0),
                entrada_textura(1),
                entrada_amostrador(2),
                entrada_uniforme(
                    3,
                    wgpu::ShaderStages::FRAGMENT,
                    false,
                    size_of::<Composicao>(),
                ),
            ],
        });
        let pipeline_final = pipeline_tela(
            "bifrost-fx final",
            &device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("bifrost-fx final"),
                bind_group_layouts: &[&layout_final],
                push_constant_ranges: &[],
            }),
            &mod_final,
            "fs_final",
            formato_saida,
            if config.fundo.is_some() {
                None
            } else {
                Some(aditivo)
            },
        );

        let amostrador = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("bifrost-fx linear"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let alvos = criar_alvos(
            device,
            largura,
            altura,
            config.niveis_bloom,
            &layout_bloom,
            &layout_final,
            &amostrador,
            &buffer_composicao,
        );

        let mut fx = Self {
            capacidade,
            ativas: 0,
            largura,
            altura,
            passo_alinhado,
            buffer_particulas,
            buffer_passos,
            buffer_desenho,
            buffer_composicao,
            grupo_sim,
            grupo_desenho,
            layout_bloom,
            layout_final,
            amostrador,
            pipeline_sim,
            pipeline_rastro,
            pipeline_reduzir,
            pipeline_ampliar,
            pipeline_final,
            alvos,
            acumulador: 0.0,
            desde_quadro: f32::MAX,
            fase: [0.0; 3],
            ritmo: 1.0,
            reduzir: false,
            pausado: false,
            mouse_alvo: None,
            mouse_suave: [lw * 0.5, lh * 0.5],
            presenca_mouse: 0.0,
            camera: [0.0; 2],
            ondas: Vec::with_capacity(MAX_ONDAS),
            reescala: [1.0, 1.0],
            passos: Vec::with_capacity(MAX_PASSOS),
            contador_passos: 0,
            passos_escritos: 0,
            quadro_devido: false,
            forcar_quadro: true,
            config,
        };
        fx.ativas = fx.calcular_ativas();
        fx
    }

    /// Muda o tamanho do alvo (pixels físicos). As partículas são esticadas para o
    /// novo tamanho no próximo passo, sem saltos.
    pub fn redimensionar(&mut self, device: &wgpu::Device, largura: u32, altura: u32) {
        let largura = largura.max(1);
        let altura = altura.max(1);
        if largura == self.largura && altura == self.altura {
            return;
        }
        self.reescala[0] *= largura as f32 / self.largura as f32;
        self.reescala[1] *= altura as f32 / self.altura as f32;
        let fx = largura as f32 / self.largura as f32;
        let fy = altura as f32 / self.altura as f32;
        self.mouse_suave = [self.mouse_suave[0] * fx, self.mouse_suave[1] * fy];
        for onda in &mut self.ondas {
            onda.x *= fx;
            onda.y *= fy;
        }
        self.largura = largura;
        self.altura = altura;
        self.ativas = self.calcular_ativas();
        self.alvos = criar_alvos(
            device,
            largura,
            altura,
            self.config.niveis_bloom,
            &self.layout_bloom,
            &self.layout_final,
            &self.amostrador,
            &self.buffer_composicao,
        );
        // as texturas novas começam vazias: refaz o quadro mesmo se o movimento estiver parado
        self.forcar_quadro = true;
    }

    /// Muda o fator de escala (pixels físicos por lógico).
    pub fn definir_escala(&mut self, escala: f32) {
        let escala = escala.max(0.1);
        if (escala - self.config.escala).abs() < f32::EPSILON {
            return;
        }
        let f = self.config.escala / escala;
        self.reescala = [self.reescala[0] * f, self.reescala[1] * f];
        self.mouse_suave = [self.mouse_suave[0] * f, self.mouse_suave[1] * f];
        self.config.escala = escala;
        self.ativas = self.calcular_ativas();
        self.forcar_quadro = true;
    }

    /// Posição do cursor, em pixels físicos do alvo.
    pub fn mouse(&mut self, x: f32, y: f32) {
        let e = self.config.escala;
        let alvo = [x / e, y / e];
        if self.mouse_alvo.is_none() && self.presenca_mouse <= 0.001 {
            // o cursor acabou de entrar: começa dali, sem varrer a tela
            self.mouse_suave = alvo;
        }
        self.mouse_alvo = Some(alvo);
    }

    /// O cursor saiu da janela: a força some devagar e a câmera volta ao centro.
    pub fn mouse_saiu(&mut self) {
        self.mouse_alvo = None;
    }

    /// Clique em (x, y), pixels físicos: solta uma onda, se [`Config::onda_clique`].
    pub fn clique(&mut self, x: f32, y: f32) {
        if !self.config.onda_clique || self.ritmo <= 0.0 {
            return;
        }
        if self.ondas.len() >= MAX_ONDAS {
            self.ondas.remove(0);
        }
        let e = self.config.escala;
        self.ondas.push(Onda {
            x: x / e,
            y: y / e,
            idade: 0.0,
        });
    }

    /// Liga ou desliga "reduzir movimento". Ligado, tudo desacelera em ~1 s até parar
    /// e fica parado (sem custo de simulação); desligado, volta a andar devagar.
    pub fn reduzir_movimento(&mut self, reduzir: bool) {
        self.reduzir = reduzir;
    }

    /// Pausa total (janela oculta, transmitindo em tela cheia). Pausado,
    /// [`Particulas::atualizar`] não faz nada e [`Particulas::desenhar`] só recompõe a
    /// última imagem.
    pub fn pausar(&mut self, pausado: bool) {
        if self.pausado && !pausado {
            // não tenta recuperar o tempo parado
            self.acumulador = 0.0;
        }
        self.pausado = pausado;
    }

    /// Muda o limite de quadros por segundo das partículas (`None` = acompanha a tela).
    pub fn definir_fps_max(&mut self, fps: Option<f32>) {
        self.config.fps_max = fps.filter(|f| *f > 0.0);
    }

    /// Quantas partículas estão ativas no tamanho atual.
    pub fn ativas(&self) -> u32 {
        self.ativas
    }

    /// A configuração em uso.
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Está parado (pausado, ou movimento reduzido já congelado)? Parado, o app pode
    /// parar de pedir quadros.
    pub fn parado(&self) -> bool {
        self.pausado || self.congelado()
    }

    /// Avança o relógio em `dt` segundos (o tempo real desde o último quadro da tela) e
    /// prepara os uniformes. Devolve `true` se o próximo [`Particulas::desenhar`] vai
    /// produzir um quadro novo de partículas (útil para decidir se a tela precisa
    /// redesenhar).
    pub fn atualizar(&mut self, queue: &wgpu::Queue, dt: f32) -> bool {
        if self.pausado {
            return false;
        }
        let dt = if dt.is_finite() {
            dt.clamp(0.0, 0.25)
        } else {
            0.0
        };
        let h = self.config.passo_fixo;

        self.acumulador += dt;
        while self.acumulador >= h {
            self.acumulador -= h;
            if self.passos.len() < MAX_PASSOS && !self.congelado() {
                self.gerar_passo(h);
            } else {
                // sem espiral: o tempo que não cabe é descartado
                self.avancar_relogio(h);
            }
        }

        self.desde_quadro += dt;
        let intervalo = self.config.fps_max.map(|f| 1.0 / f).unwrap_or(0.0);
        let devido = self.forcar_quadro
            || (!self.passos.is_empty() && self.desde_quadro + 0.0005 >= intervalo);
        if !devido {
            return false;
        }

        if !self.passos.is_empty() {
            let mut bytes = vec![0u8; self.passo_alinhado as usize * self.passos.len()];
            for (i, p) in self.passos.iter().enumerate() {
                let ini = i * self.passo_alinhado as usize;
                bytes[ini..ini + size_of::<Passo>()].copy_from_slice(bytemuck::bytes_of(p));
            }
            queue.write_buffer(&self.buffer_passos, 0, &bytes);
        }
        self.passos_escritos = self.passos.len() as u32;
        self.passos.clear();

        let paleta = self.config.paleta.map(|c| {
            let l = linear3(c);
            [l[0], l[1], l[2], 1.0]
        });
        let (lw, lh) = self.tamanho_logico();
        let desenho = Desenho {
            tela: [lw, lh, self.config.escala, 0.0],
            camera: self.uniforme_camera(),
            visual: [self.config.exposicao, 0.0, 0.0, 0.0],
            paleta,
        };
        queue.write_buffer(&self.buffer_desenho, 0, bytemuck::bytes_of(&desenho));

        self.desde_quadro = if intervalo > 0.0 {
            (self.desde_quadro - intervalo).clamp(0.0, intervalo)
        } else {
            0.0
        };
        self.forcar_quadro = false;
        self.quadro_devido = true;
        true
    }

    /// Desenha no alvo inteiro (ver [`Particulas::desenhar_em`]).
    pub fn desenhar(&mut self, encoder: &mut wgpu::CommandEncoder, destino: &wgpu::TextureView) {
        self.desenhar_em(encoder, destino, None);
    }

    /// Grava no `encoder` o quadro de partículas (se [`Particulas::atualizar`] pediu um)
    /// e a composição final em `destino`. O destino precisa ter o `formato_saida` dado
    /// em [`Particulas::novo`]. Sem `area`, o destino deve ter o tamanho dado em
    /// [`Particulas::redimensionar`]; com `area` (o retângulo do widget, por exemplo), o
    /// destino pode ser maior, a imagem vai só para a área, e a área precisa caber
    /// inteira dentro do destino.
    pub fn desenhar_em(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        destino: &wgpu::TextureView,
        area: Option<Retangulo>,
    ) {
        if self.quadro_devido {
            self.quadro_devido = false;
            self.gravar_quadro(encoder);
        }

        let mut passe = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("bifrost-fx composição"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: destino,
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
        if let Some(r) = area {
            passe.set_viewport(r.x, r.y, r.largura, r.altura, 0.0, 1.0);
            passe.set_scissor_rect(
                r.x.max(0.0) as u32,
                r.y.max(0.0) as u32,
                r.largura.max(1.0) as u32,
                r.altura.max(1.0) as u32,
            );
        }
        passe.set_pipeline(&self.pipeline_final);
        passe.set_bind_group(0, &self.alvos.grupo_final, &[]);
        passe.draw(0..3, 0..1);
    }

    fn gravar_quadro(&self, encoder: &mut wgpu::CommandEncoder) {
        if self.passos_escritos > 0 {
            let mut passe = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("bifrost-fx simulação"),
                timestamp_writes: None,
            });
            passe.set_pipeline(&self.pipeline_sim);
            let grupos = self.capacidade.div_ceil(GRUPO);
            for i in 0..self.passos_escritos {
                let deslocamento = (i as u64 * self.passo_alinhado) as u32;
                passe.set_bind_group(0, &self.grupo_sim, &[deslocamento]);
                passe.dispatch_workgroups(grupos, 1, 1);
            }
        }

        {
            let mut passe = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("bifrost-fx rastros"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.alvos.hdr,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            passe.set_pipeline(&self.pipeline_rastro);
            passe.set_bind_group(0, &self.grupo_desenho, &[]);
            passe.set_vertex_buffer(0, self.buffer_particulas.slice(..));
            passe.draw(0..4, 0..self.ativas);
        }

        // reduz: HDR -> nível 0 -> ... -> nível n-1
        for (i, alvo) in self.alvos.niveis.iter().enumerate() {
            self.passe_tela(
                encoder,
                alvo,
                &self.pipeline_reduzir,
                &self.alvos.grupos_bloom[i],
                true,
            );
        }
        // amplia somando: nível n-1 -> n-2 -> ... -> 0
        for i in (1..self.alvos.niveis.len()).rev() {
            self.passe_tela(
                encoder,
                &self.alvos.niveis[i - 1],
                &self.pipeline_ampliar,
                &self.alvos.grupos_bloom[i + 1],
                false,
            );
        }
    }

    fn passe_tela(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        alvo: &wgpu::TextureView,
        pipeline: &wgpu::RenderPipeline,
        grupo: &wgpu::BindGroup,
        limpar: bool,
    ) {
        let mut passe = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("bifrost-fx bloom"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: alvo,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: if limpar {
                        wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
                    } else {
                        wgpu::LoadOp::Load
                    },
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        passe.set_pipeline(pipeline);
        passe.set_bind_group(0, grupo, &[]);
        passe.draw(0..3, 0..1);
    }

    fn tamanho_logico(&self) -> (f32, f32) {
        (
            self.largura as f32 / self.config.escala,
            self.altura as f32 / self.config.escala,
        )
    }

    fn calcular_ativas(&self) -> u32 {
        let (lw, lh) = self.tamanho_logico();
        // a margem também tem partículas, para a densidade visível ser a configurada
        let area = (lw + 2.0 * MARGEM) * (lh + 2.0 * MARGEM);
        let n = (area / self.config.area_por_particula.max(1.0)) as u32;
        n.clamp(1, self.capacidade)
    }

    /// Parado de vez: movimento reduzido chegou a zero (as ondas também congelam).
    fn congelado(&self) -> bool {
        self.reduzir && self.ritmo <= 0.0
    }

    fn uniforme_camera(&self) -> [f32; 4] {
        [
            self.camera[0],
            self.camera[1],
            self.config.distancia_focal.max(1.0),
            self.config.profundidade.max(0.0),
        ]
    }

    /// Avança o ritmo (reduzir movimento) e as fases do campo.
    fn avancar_relogio(&mut self, h: f32) {
        let alvo = if self.reduzir { 0.0 } else { 1.0 };
        let a = 1.0 - (-h / 0.35).exp();
        self.ritmo += (alvo - self.ritmo) * a;
        if (self.ritmo - alvo).abs() < 0.002 {
            self.ritmo = alvo;
        }
        let ms = h as f64 * 1000.0 * self.ritmo as f64;
        let tau = std::f64::consts::TAU;
        self.fase[0] = (self.fase[0] + ms * 0.00011) % tau;
        self.fase[1] = (self.fase[1] + ms * 0.00009) % tau;
        self.fase[2] = (self.fase[2] + ms * 0.00007) % tau;
    }

    fn gerar_passo(&mut self, h: f32) {
        self.avancar_relogio(h);
        let ritmo = self.ritmo;
        // h relativo a um quadro de 60 Hz, que é a unidade das regras originais
        let hq = h * 60.0 * ritmo;
        let (lw, lh) = self.tamanho_logico();

        // inércia do mouse e presença do cursor
        let a = 1.0 - (-h / self.config.inercia_mouse.max(0.001)).exp();
        if let Some(alvo) = self.mouse_alvo {
            self.mouse_suave[0] += (alvo[0] - self.mouse_suave[0]) * a;
            self.mouse_suave[1] += (alvo[1] - self.mouse_suave[1]) * a;
        }
        let presenca_alvo = if self.mouse_alvo.is_some() { 1.0 } else { 0.0 };
        self.presenca_mouse += (presenca_alvo - self.presenca_mouse) * (1.0 - (-h / 0.25).exp());

        // câmera inclina alguns graus seguindo o mouse (e congela com o movimento)
        let inc = self.config.inclinacao_graus.to_radians();
        let alvo_cam = [
            -((self.mouse_suave[0] / lw) - 0.5) * 2.0 * inc * self.presenca_mouse,
            ((self.mouse_suave[1] / lh) - 0.5) * 2.0 * inc * self.presenca_mouse,
        ];
        let ac = (1.0 - (-h / 0.45).exp()) * ritmo;
        self.camera[0] += (alvo_cam[0] - self.camera[0]) * ac;
        self.camera[1] += (alvo_cam[1] - self.camera[1]) * ac;

        // ondas de clique
        let mut ondas = [[0.0f32; 4]; MAX_ONDAS];
        for onda in &mut self.ondas {
            onda.idade += h * ritmo;
        }
        self.ondas.retain(|o| o.idade < DURACAO_ONDA);
        for (i, o) in self.ondas.iter().enumerate() {
            let vida = 1.0 - o.idade / DURACAO_ONDA;
            ondas[i] = [
                o.x,
                o.y,
                o.idade * VELOCIDADE_ONDA,
                vida * vida * self.config.forca_onda * hq,
            ];
        }

        self.contador_passos = self.contador_passos.wrapping_add(1);
        let semente = self
            .contador_passos
            .wrapping_mul(0x9E37_79B9)
            .wrapping_add(self.config.semente as u32);
        let passo = Passo {
            tela: [lw, lh, MARGEM, 0.0],
            fases: [
                self.fase[0] as f32,
                self.fase[1] as f32,
                self.fase[2] as f32,
                hq,
            ],
            mouse: [
                self.mouse_suave[0],
                self.mouse_suave[1],
                self.config.forca_mouse * self.presenca_mouse,
                self.config.raio_mouse,
            ],
            camera: self.uniforme_camera(),
            extra: [
                self.reescala[0],
                self.reescala[1],
                1.0 - 0.997f32.powf(hq),
                1.0 - 0.96f32.powf(hq),
            ],
            contagem: [
                self.ativas,
                self.capacidade,
                semente,
                self.ondas.len() as u32,
            ],
            ondas,
        };
        self.reescala = [1.0, 1.0];
        self.passos.push(passo);
    }
}

fn linear3(c: [f32; 3]) -> [f32; 3] {
    c.map(|v| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    })
}

fn entrada_uniforme(
    binding: u32,
    visibilidade: wgpu::ShaderStages,
    dinamico: bool,
    tamanho: usize,
) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: visibilidade,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: dinamico,
            min_binding_size: NonZeroU64::new(tamanho as u64),
        },
        count: None,
    }
}

fn entrada_textura(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2,
            multisampled: false,
        },
        count: None,
    }
}

fn entrada_amostrador(binding: u32) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
        count: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn criar_alvos(
    device: &wgpu::Device,
    largura: u32,
    altura: u32,
    niveis: u32,
    layout_bloom: &wgpu::BindGroupLayout,
    layout_final: &wgpu::BindGroupLayout,
    amostrador: &wgpu::Sampler,
    buffer_composicao: &wgpu::Buffer,
) -> Alvos {
    let textura = |rotulo: &str, l: u32, a: u32| {
        device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some(rotulo),
                size: wgpu::Extent3d {
                    width: l.max(1),
                    height: a.max(1),
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FORMATO_HDR,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default())
    };
    let hdr = textura("bifrost-fx hdr", largura, altura);
    let niveis: Vec<_> = (1..=niveis)
        .map(|i| textura("bifrost-fx bloom", largura >> i, altura >> i))
        .collect();
    let grupo_textura = |fonte: &wgpu::TextureView| {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("bifrost-fx bloom"),
            layout: layout_bloom,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(fonte),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(amostrador),
                },
            ],
        })
    };
    let grupos_bloom = std::iter::once(&hdr)
        .chain(niveis.iter())
        .map(grupo_textura)
        .collect();
    let grupo_final = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("bifrost-fx final"),
        layout: layout_final,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&hdr),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&niveis[0]),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(amostrador),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: buffer_composicao.as_entire_binding(),
            },
        ],
    });
    Alvos {
        hdr,
        niveis,
        grupos_bloom,
        grupo_final,
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn layouts_batem_com_o_wgsl() {
        assert_eq!(size_of::<Particula>(), 32);
        assert_eq!(size_of::<Passo>(), 10 * 16);
        assert_eq!(size_of::<Desenho>(), 8 * 16);
        assert_eq!(size_of::<Composicao>(), 2 * 16);
    }

    #[test]
    fn relaxacao_com_passo_de_60hz_igual_ao_original() {
        // com h = 1 quadro de referência, o fator de relaxação é .04 e a chance é .003
        let hq = 1.0f32;
        assert!((1.0 - 0.96f32.powf(hq) - 0.04).abs() < 1e-6);
        assert!((1.0 - 0.997f32.powf(hq) - 0.003).abs() < 1e-6);
        // dois passos de 1/120 s equivalem a um de 1/60 s
        let meio = 1.0 - 0.96f32.powf(0.5);
        let dois = 1.0 - (1.0 - meio) * (1.0 - meio);
        assert!((dois - 0.04).abs() < 1e-6);
    }

    #[test]
    fn shaders_validam_no_naga() {
        // valida os WGSL sem GPU (o wgpu também valida ao criar, mas aqui o erro é direto)
        let comum = include_str!("shaders/comum.wgsl");
        let tela = include_str!("shaders/tela.wgsl");
        for (nome, fonte) in [
            ("sim", [comum, include_str!("shaders/sim.wgsl")].concat()),
            (
                "rastro",
                [comum, include_str!("shaders/rastro.wgsl")].concat(),
            ),
            ("bloom", [tela, include_str!("shaders/bloom.wgsl")].concat()),
            (
                "final",
                [comum, tela, include_str!("shaders/final.wgsl")].concat(),
            ),
        ] {
            let modulo = wgpu::naga::front::wgsl::parse_str(&fonte)
                .unwrap_or_else(|e| panic!("{nome}: {}", e.emit_to_string(&fonte)));
            wgpu::naga::valid::Validator::new(
                wgpu::naga::valid::ValidationFlags::all(),
                wgpu::naga::valid::Capabilities::empty(),
            )
            .validate(&modulo)
            .unwrap_or_else(|e| panic!("{nome}: {e:?}"));
        }
    }
}
