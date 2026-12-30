//! Teste sem janela: roda a simulação num adaptador por software (lavapipe, Vulkan na
//! CPU), desenha numa textura 1280×720, lê de volta e grava `amostra.png` na raiz da
//! crate. Confere que a imagem tem partículas e que o mouse abre um vazio em volta dele.

use std::time::{Duration, Instant};

use bifrost_fx::{wgpu, Config, Particulas};

const LARGURA: u32 = 1280;
const ALTURA: u32 = 720;
const FORMATO: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;

struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    nome: String,
}

/// Prefere o adaptador por software (o que roda em qualquer máquina, inclusive aqui);
/// se não houver, usa o que tiver.
fn gpu() -> Option<Gpu> {
    let instancia = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::VULKAN | wgpu::Backends::GL,
        ..Default::default()
    });
    let pedir = |reserva: bool| {
        pollster::block_on(instancia.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::None,
            force_fallback_adapter: reserva,
            compatible_surface: None,
        }))
    };
    let adaptador = match pedir(true) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("sem adaptador por software ({e}); tentando qualquer um");
            pedir(false).ok()?
        }
    };
    let info = adaptador.get_info();
    let nome = format!("{} ({:?}, {:?})", info.name, info.backend, info.device_type);
    let (device, queue) = pollster::block_on(adaptador.request_device(&wgpu::DeviceDescriptor {
        label: Some("teste bifrost-fx"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        ..Default::default()
    }))
    .expect("request_device");
    Some(Gpu {
        device,
        queue,
        nome,
    })
}

fn alvo(device: &wgpu::Device) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("alvo do teste"),
        size: wgpu::Extent3d {
            width: LARGURA,
            height: ALTURA,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMATO,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}

fn ler(g: &Gpu, textura: &wgpu::Texture) -> Vec<u8> {
    let por_linha = LARGURA * 4; // 5120, já múltiplo de 256
    let buffer = g.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("leitura"),
        size: (por_linha * ALTURA) as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = g.device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        textura.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(por_linha),
                rows_per_image: Some(ALTURA),
            },
        },
        textura.size(),
    );
    g.queue.submit([enc.finish()]);
    buffer
        .slice(..)
        .map_async(wgpu::MapMode::Read, |r| r.expect("map"));
    g.device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
    let dados = buffer.slice(..).get_mapped_range().to_vec();
    buffer.unmap();
    dados
}

/// Roda `quadros` quadros a 60 Hz com o mouse parado em (mx, my) e devolve o tempo
/// por quadro (CPU gravando comandos, total até a GPU terminar).
fn rodar(
    g: &Gpu,
    fx: &mut Particulas,
    vista: &wgpu::TextureView,
    quadros: u32,
) -> (Duration, Duration) {
    let mut cpu = Duration::ZERO;
    let mut total = Duration::ZERO;
    for _ in 0..quadros {
        let t0 = Instant::now();
        fx.atualizar(&g.queue, 1.0 / 60.0);
        let mut enc = g.device.create_command_encoder(&Default::default());
        fx.desenhar(&mut enc, vista);
        let cmd = enc.finish();
        cpu += t0.elapsed();
        g.queue.submit([cmd]);
        g.device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("poll");
        total += t0.elapsed();
    }
    (cpu / quadros, total / quadros)
}

fn luminancia(px: &[u8; 4]) -> f32 {
    0.2126 * px[0] as f32 + 0.7152 * px[1] as f32 + 0.0722 * px[2] as f32
}

#[test]
fn simula_desenha_e_grava_amostra() {
    let Some(g) = gpu() else {
        eprintln!("nenhum adaptador wgpu disponível; teste pulado");
        return;
    };
    println!("adaptador: {}", g.nome);

    let textura = alvo(&g.device);
    let vista = textura.create_view(&Default::default());
    let config = Config {
        fps_max: None,
        ..Config::default()
    };
    let mut fx = Particulas::novo(&g.device, FORMATO, LARGURA, ALTURA, config);
    let (mx, my) = (640.0f32, 360.0f32);
    fx.mouse(mx, my);
    println!("partículas ativas: {}", fx.ativas());

    let (cpu, total) = rodar(&g, &mut fx, &vista, 120);
    println!(
        "120 quadros a 1280x720, {} partículas: CPU {:.3} ms/quadro, total (CPU + GPU por software) {:.2} ms/quadro",
        fx.ativas(),
        cpu.as_secs_f64() * 1000.0,
        total.as_secs_f64() * 1000.0
    );

    let dados = ler(&g, &textura);
    let caminho = concat!(env!("CARGO_MANIFEST_DIR"), "/amostra.png");
    let arquivo = std::fs::File::create(caminho).expect("criar amostra.png");
    let mut png = png::Encoder::new(std::io::BufWriter::new(arquivo), LARGURA, ALTURA);
    png.set_color(png::ColorType::Rgba);
    png.set_depth(png::BitDepth::Eight);
    png.write_header()
        .expect("cabeçalho")
        .write_image_data(&dados)
        .expect("gravar amostra.png");
    println!("amostra gravada em {caminho}");

    // fundo = mediana da luminância; "partícula" = pixel bem acima do fundo
    let lums: Vec<f32> = dados.as_chunks::<4>().0.iter().map(luminancia).collect();
    let mut ordenados = lums.clone();
    ordenados.sort_by(f32::total_cmp);
    let fundo = ordenados[ordenados.len() / 2];
    let limiar = fundo + 40.0;
    let acesos = lums.iter().filter(|l| **l > limiar).count();
    let fracao = acesos as f32 / lums.len() as f32;
    println!(
        "fundo {fundo:.1}, pixels acesos {acesos} ({:.2}%)",
        fracao * 100.0
    );
    assert!(fracao > 0.005, "imagem praticamente vazia: {fracao}");
    assert!(fracao < 0.6, "imagem estourada: {fracao}");

    // densidade perto do mouse x longe dele
    let densidade = |r0: f32, r1: f32| {
        let (mut dentro, mut total) = (0usize, 0usize);
        for y in 0..ALTURA {
            for x in 0..LARGURA {
                let d = ((x as f32 - mx).powi(2) + (y as f32 - my).powi(2)).sqrt();
                if d >= r0 && d < r1 {
                    total += 1;
                    if lums[(y * LARGURA + x) as usize] > limiar {
                        dentro += 1;
                    }
                }
            }
        }
        dentro as f32 / total.max(1) as f32
    };
    let perto = densidade(0.0, 60.0);
    let longe = densidade(170.0, 330.0);
    println!(
        "densidade perto do mouse (r < 60): {:.3}%, longe (170..330): {:.3}%",
        perto * 100.0,
        longe * 100.0
    );
    assert!(
        perto < longe * 0.5,
        "o mouse deveria abrir um vazio: perto {perto}, longe {longe}"
    );

    // só a recomposição (o que um quadro da tela custa entre dois quadros de partículas)
    let t0 = Instant::now();
    for _ in 0..30 {
        let mut enc = g.device.create_command_encoder(&Default::default());
        fx.desenhar(&mut enc, &vista);
        g.queue.submit([enc.finish()]);
        g.device
            .poll(wgpu::PollType::wait_indefinitely())
            .expect("poll");
    }
    println!(
        "só recomposição (sem quadro novo de partículas): {:.2} ms/quadro",
        t0.elapsed().as_secs_f64() * 1000.0 / 30.0
    );

    // referência de custo no teto de 20 mil partículas
    let config = Config {
        fps_max: None,
        area_por_particula: 1.0,
        ..Config::default()
    };
    let mut fx = Particulas::novo(&g.device, FORMATO, LARGURA, ALTURA, config);
    fx.mouse(mx, my);
    let (cpu, total) = rodar(&g, &mut fx, &vista, 30);
    println!(
        "30 quadros a 1280x720, {} partículas: CPU {:.3} ms/quadro, total {:.2} ms/quadro",
        fx.ativas(),
        cpu.as_secs_f64() * 1000.0,
        total.as_secs_f64() * 1000.0
    );
}

#[test]
fn limite_de_fps_e_pausa() {
    let Some(g) = gpu() else {
        eprintln!("nenhum adaptador wgpu disponível; teste pulado");
        return;
    };
    let config = Config {
        fps_max: Some(30.0),
        max_particulas: 2000,
        ..Config::default()
    };
    let mut fx = Particulas::novo(&g.device, FORMATO, 320, 180, config);
    let textura = g.device.create_texture(&wgpu::TextureDescriptor {
        label: None,
        size: wgpu::Extent3d {
            width: 320,
            height: 180,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: FORMATO,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let vista = textura.create_view(&Default::default());
    let quadro = |fx: &mut Particulas, dt: f32| {
        let novo = fx.atualizar(&g.queue, dt);
        let mut enc = g.device.create_command_encoder(&Default::default());
        fx.desenhar(&mut enc, &vista);
        g.queue.submit([enc.finish()]);
        novo
    };

    // tela a 144 Hz, partículas limitadas a 30: ~30 quadros novos em 1 s
    let novos = (0..144).filter(|_| quadro(&mut fx, 1.0 / 144.0)).count();
    assert!((28..=32).contains(&novos), "quadros novos: {novos}");

    // pausado não produz quadros
    fx.pausar(true);
    assert!(fx.parado());
    assert_eq!((0..60).filter(|_| quadro(&mut fx, 1.0 / 60.0)).count(), 0);
    fx.pausar(false);

    // reduzir movimento: congela em pouco tempo e para de produzir quadros
    fx.reduzir_movimento(true);
    for _ in 0..240 {
        quadro(&mut fx, 1.0 / 60.0);
    }
    assert!(fx.parado(), "deveria ter congelado");
    assert_eq!((0..60).filter(|_| quadro(&mut fx, 1.0 / 60.0)).count(), 0);
    fx.reduzir_movimento(false);
    assert!(quadro(&mut fx, 1.0 / 60.0) || quadro(&mut fx, 1.0 / 60.0));

    // redimensionar continua funcionando
    fx.redimensionar(&g.device, 160, 90);
    g.device
        .poll(wgpu::PollType::wait_indefinitely())
        .expect("poll");
}
