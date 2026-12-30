// Composição final: luz (HDR) + bloom, mapeamento de tons e saída no formato da tela.
// `vs_tela` vem de tela.wgsl (concatenado antes deste arquivo).

struct Final {
    fundo: vec4f,    // cor de fundo em linear; w = 1 opaco, 0 aditivo
    params: vec4f,   // força do bloom, codificar sRGB no shader (1/0), 0, 0
}

@group(0) @binding(0) var hdr: texture_2d<f32>;
@group(0) @binding(1) var brilho: texture_2d<f32>;
@group(0) @binding(2) var amostrador_final: sampler;
@group(0) @binding(3) var<uniform> composicao: Final;

// Joelho suave no canal mais forte (preserva o tom) e o excesso vira branco,
// como luz forte estourando, em vez de cortar a cor.
fn mapear(c: vec3f) -> vec3f {
    let m = max(max(c.r, c.g), c.b);
    if m <= 0.0 {
        return c;
    }
    let joelho = 0.55;
    var mm = m;
    if m > joelho {
        mm = joelho + (1.0 - joelho) * (1.0 - exp(-(m - joelho) / (1.0 - joelho)));
    }
    let r = c * (mm / m);
    let branco = 1.0 - exp(-max(m - 1.0, 0.0) * 0.6);
    return mix(r, vec3f(mm), branco * 0.7);
}

// Ruído de gradiente intercalado: tira as faixas do degradê do bloom em 8 bits.
fn ruido(p: vec2f) -> f32 {
    return fract(52.9829189 * fract(dot(p, vec2f(0.06711056, 0.00583715))));
}

@fragment
fn fs_final(e: Tela) -> @location(0) vec4f {
    let luz = textureSample(hdr, amostrador_final, e.uv).rgb
        + textureSample(brilho, amostrador_final, e.uv).rgb * composicao.params.x;
    let opaco = composicao.fundo.w > 0.5;
    var c = luz;
    if opaco {
        c = c + composicao.fundo.rgb;
    }
    c = mapear(c);
    var cod = srgb(clamp(c, vec3f(0.0), vec3f(1.0)));
    var pontilhado = (ruido(e.posicao.xy) - 0.5) / 255.0;
    if !opaco && max(max(c.r, c.g), c.b) < 0.0001 {
        // aditivo sem luz: não soma ruído ao que já está no alvo
        pontilhado = 0.0;
    }
    cod = cod + pontilhado;
    cod = clamp(cod, vec3f(0.0), vec3f(1.0));
    var saida = cod;
    if composicao.params.y < 0.5 {
        // alvo sRGB: o hardware codifica, então devolve em linear
        saida = linear(cod);
    }
    if opaco {
        return vec4f(saida, 1.0);
    }
    return vec4f(saida, 0.0);
}
