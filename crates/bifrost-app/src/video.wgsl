// Tile de vídeo: um quadrado com a textura do quadro, opacidade e desfoque de entrada.

struct Uniforme {
    // x = opacidade, y/z = raio do desfoque em uv, w = espelhar (1 = sim)
    params: vec4<f32>,
    // pedaço visível da imagem (u0, v0, u1, v1)
    recorte: vec4<f32>,
};

@group(0) @binding(0) var textura: texture_2d<f32>;
@group(0) @binding(1) var amostrador: sampler;
@group(0) @binding(2) var<uniform> u: Uniforme;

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

@fragment
fn fs(s: Saida) -> @location(0) vec4<f32> {
    var cor = textureSampleLevel(textura, amostrador, s.uv, 0.0);
    let raio = u.params.yz;
    if (raio.x > 0.0005) {
        // disco de Vogel (ângulo de ouro): 24 amostras bem espalhadas, sem padrão visível
        var soma = cor;
        var peso = 1.0;
        for (var k = 0; k < 24; k = k + 1) {
            let fk = f32(k);
            let ang = fk * 2.39996323;
            let r = sqrt((fk + 0.5) / 24.0);
            let d = vec2<f32>(cos(ang), sin(ang)) * r * raio;
            let w = 1.0 - 0.5 * r;
            soma = soma + textureSampleLevel(textura, amostrador, s.uv + d, 0.0) * w;
            peso = peso + w;
        }
        cor = soma / peso;
    }
    let a = clamp(u.params.x, 0.0, 1.0);
    return vec4<f32>(cor.rgb * a, a);
}
