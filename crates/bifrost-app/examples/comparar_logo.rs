//! Confere a logo vetorial contra o PNG original.
//!
//! `cargo run -p bifrost-app --example comparar_logo [-- svg png saida]`
//!
//! Renderiza o `assets/logo.svg` com o resvg no tamanho do `assets/logo.png` e monta
//! `assets/comparacao-logo.png`: original | vetor | diferença (vermelho = só no PNG,
//! azul = só no SVG), tudo ampliado 2x sobre o fundo do app, mais a logo grande (4x) para
//! ver a borda. Imprime o erro médio do alfa.

use std::path::PathBuf;

use resvg::{tiny_skia, usvg};

const FUNDO: [u8; 3] = [0x12, 0x18, 0x29];

fn main() {
    let raiz = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets");
    let mut args = std::env::args().skip(1);
    let svg = args
        .next()
        .map(PathBuf::from)
        .unwrap_or(raiz.join("logo.svg"));
    let png_original = args
        .next()
        .map(PathBuf::from)
        .unwrap_or(raiz.join("logo.png"));
    let saida = args
        .next()
        .map(PathBuf::from)
        .unwrap_or(raiz.join("comparacao-logo.png"));

    let original = tiny_skia::Pixmap::load_png(&png_original).expect("ler o PNG");
    let (w, h) = (original.width(), original.height());
    let dados = std::fs::read(&svg).expect("ler o SVG");
    let arvore = usvg::Tree::from_data(&dados, &usvg::Options::default()).expect("SVG válido");
    let render = |escala: f32| {
        let mut p =
            tiny_skia::Pixmap::new((w as f32 * escala) as u32, (h as f32 * escala) as u32).unwrap();
        let s = escala * w as f32 / arvore.size().width();
        resvg::render(
            &arvore,
            tiny_skia::Transform::from_scale(s, s),
            &mut p.as_mut(),
        );
        p
    };
    let vetor = render(1.0);
    let grande = render(4.0);

    // erro do alfa
    let mut soma = 0.0f64;
    let mut ruins = 0usize;
    for (a, b) in original.pixels().iter().zip(vetor.pixels()) {
        let d = (a.alpha() as f64 - b.alpha() as f64).abs() / 255.0;
        soma += d;
        if d > 0.5 {
            ruins += 1;
        }
    }
    let n = (w * h) as f64;
    println!(
        "erro médio do alfa: {:.4} · pixels com diferença > 50 %: {} de {} ({:.3} %)",
        soma / n,
        ruins,
        w * h,
        100.0 * ruins as f64 / n
    );

    // montagem: 3 painéis 2x em cima, a grande embaixo
    let z = 2u32;
    let margem = 24u32;
    let largura = margem + 3 * (w * z + margem);
    let altura = margem + h * z + margem + grande.height() + margem;
    let mut img = vec![0u8; (largura * altura * 4) as usize];
    for px in img.as_chunks_mut::<4>().0 {
        *px = [FUNDO[0], FUNDO[1], FUNDO[2], 255];
    }
    let mut pintar = |x: u32, y: u32, cor: [u8; 3], a: f32| {
        let i = ((y * largura + x) * 4) as usize;
        for k in 0..3 {
            img[i + k] = (img[i + k] as f32 * (1.0 - a) + cor[k] as f32 * a).round() as u8;
        }
    };
    let cor = |p: tiny_skia::PremultipliedColorU8| -> ([u8; 3], f32) {
        let a = p.alpha() as f32 / 255.0;
        if a <= 0.0 {
            return ([0; 3], 0.0);
        }
        let c = p.demultiply();
        ([c.red(), c.green(), c.blue()], a)
    };
    for y in 0..h {
        for x in 0..w {
            let i = (y * w + x) as usize;
            let (co, ao) = cor(original.pixels()[i]);
            let (cv, av) = cor(vetor.pixels()[i]);
            for dy in 0..z {
                for dx in 0..z {
                    let (px, py) = (x * z + dx, margem + y * z + dy);
                    pintar(margem + px, py, co, ao);
                    pintar(2 * margem + w * z + px, py, cv, av);
                    let d = ao - av;
                    let base = 3 * margem + 2 * w * z + px;
                    pintar(base, py, [0x8b, 0x97, 0xae], ao.min(av) * 0.35);
                    if d > 0.0 {
                        pintar(base, py, [0xff, 0x5a, 0x5a], d.min(1.0));
                    } else if d < 0.0 {
                        pintar(base, py, [0x5e, 0xc4, 0xff], (-d).min(1.0));
                    }
                }
            }
        }
    }
    let gx = (largura - grande.width()) / 2;
    let gy = margem + h * z + margem;
    for y in 0..grande.height() {
        for x in 0..grande.width() {
            let (c, a) = cor(grande.pixels()[(y * grande.width() + x) as usize]);
            pintar(gx + x, gy + y, c, a);
        }
    }
    let arq = std::fs::File::create(&saida).expect("criar a saída");
    let mut enc = png::Encoder::new(std::io::BufWriter::new(arq), largura, altura);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().unwrap().write_image_data(&img).unwrap();
    println!("salvo em {}", saida.display());
}
