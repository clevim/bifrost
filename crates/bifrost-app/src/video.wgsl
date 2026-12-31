// Tile de vídeo: um quadrado com a textura do quadro, opacidade e desfoque de entrada.
//
// Dois formatos: RGBA (a vista própria) e NV12 (o que o decodificador entrega: Y numa
// textura, UV em meia resolução noutra), convertido aqui.

struct Uniforme {
    // x = opacidade, y/z = raio do desfoque em uv, w = espelhar (1 = sim)
    params: vec4<f32>,
    // pedaço visível da imagem (u0, v0, u1, v1)
    recorte: vec4<f32>,
    // x = quanto somar ao Y, y = ganho do Y, z = 1 se NV12, w = 1 se o alvo é sRGB
    luma: vec4<f32>,
    // R←V, G←U, G←V, B←U
    croma: vec4<f32>,
};

@group(0) @binding(0) var textura: texture_2d<f32>;
@group(0) @binding(1) var amostrador: sampler;
@group(0) @binding(2) var<uniform> u: Uniforme;
@group(0) @binding(3) var textura_uv: texture_2d<f32>;

struct Saida {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs(@builtin(vertex_index) i: u32) -> Saida {
    var cantos = array<vec2<f32>, 4>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(1.0, -1.0),
        vec2<f32>(-1.0, 1.0),
        vec2<f32>(1.0, 1.0),
    );
    let c = cantos[i];
    var s: Saida;
    s.pos = vec4<f32>(c, 0.0, 1.0);
    var uv = mix(u.recorte.xy, u.recorte.zw, vec2<f32>((c.x + 1.0) * 0.5, (1.0 - c.y) * 0.5));
    if (u.params.w > 0.5) {
        uv.x = 1.0 - uv.x;
    }
    s.uv = uv;
    return s;
}

fn cor_em(uv: vec2<f32>) -> vec3<f32> {
    let t = textureSampleLevel(textura, amostrador, uv, 0.0);
    if (u.luma.z < 0.5) {
        return t.rgb;
    }
    // No H.264 a amostra de croma fica alinhada à coluna par do Y, não entre as duas.
    let meia = vec2<f32>(0.5 / f32(textureDimensions(textura).x), 0.0);
    let c = textureSampleLevel(textura_uv, amostrador, uv + meia, 0.0).rg - 128.0 / 255.0;
    let y = (t.r + u.luma.x) * u.luma.y;
    let rgb = clamp(
        vec3<f32>(y + u.croma.x * c.y, y + u.croma.y * c.x + u.croma.z * c.y, y + u.croma.w * c.x),
        vec3<f32>(0.0),
        vec3<f32>(1.0),
    );
    if (u.luma.w < 0.5) {
        return rgb;
    }
    return select(pow((rgb + 0.055) / 1.055, vec3<f32>(2.4)), rgb / 12.92, rgb <= vec3<f32>(0.04045));
}

@fragment
fn fs(s: Saida) -> @location(0) vec4<f32> {
    // Vídeo reduzido (tira de câmeras, grade): uma amostra só pula pixels e o texto e as
    // bordas ficam serrilhados. Quatro cobrem a área do pixel; em 1:1 as quatro coincidem
    // e a imagem sai intacta.
    let dim = vec2<f32>(textureDimensions(textura));
    let por_pixel = max(abs(vec2<f32>(dpdx(s.uv.x), dpdy(s.uv.y))) * dim, vec2<f32>(1.0));
    let d = min(por_pixel * 0.25, (por_pixel - 1.0) * 0.5) / dim;
    let raio = u.params.yz;
    var cor: vec3<f32>;
    if (raio.x > 0.0005) {
        cor = cor_em(s.uv);
        // disco de Vogel (ângulo de ouro): 24 amostras bem espalhadas, sem padrão visível
        var soma = cor;
        var peso = 1.0;
        for (var k = 0; k < 24; k = k + 1) {
            let fk = f32(k);
            let ang = fk * 2.39996323;
            let r = sqrt((fk + 0.5) / 24.0);
            let desvio = vec2<f32>(cos(ang), sin(ang)) * r * raio;
            let w = 1.0 - 0.5 * r;
            soma = soma + cor_em(s.uv + desvio) * w;
            peso = peso + w;
        }
        cor = soma / peso;
    } else if (max(por_pixel.x, por_pixel.y) > 1.01) {
        cor = (cor_em(s.uv + d) + cor_em(s.uv - d)
            + cor_em(s.uv + vec2<f32>(d.x, -d.y)) + cor_em(s.uv + vec2<f32>(-d.x, d.y))) * 0.25;
    } else {
        cor = cor_em(s.uv);
    }
    let a = clamp(u.params.x, 0.0, 1.0);
    return vec4<f32>(cor * a, a);
}
