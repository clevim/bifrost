// Bloom barato em cadeia (filtro "dual"): reduz em 4-5 níveis e amplia somando.

@group(0) @binding(0) var fonte: texture_2d<f32>;
@group(0) @binding(1) var amostrador: sampler;

@fragment
fn fs_reduzir(e: Tela) -> @location(0) vec4f {
    let t = 1.0 / vec2f(textureDimensions(fonte));
    var soma = textureSample(fonte, amostrador, e.uv) * 4.0;
    soma += textureSample(fonte, amostrador, e.uv + t * vec2f(-1.0, -1.0));
    soma += textureSample(fonte, amostrador, e.uv + t * vec2f(1.0, -1.0));
    soma += textureSample(fonte, amostrador, e.uv + t * vec2f(-1.0, 1.0));
    soma += textureSample(fonte, amostrador, e.uv + t * vec2f(1.0, 1.0));
    return soma / 8.0;
}

@fragment
fn fs_ampliar(e: Tela) -> @location(0) vec4f {
    let t = 1.0 / vec2f(textureDimensions(fonte));
    var soma = textureSample(fonte, amostrador, e.uv + t * vec2f(-1.0, 0.0));
    soma += textureSample(fonte, amostrador, e.uv + t * vec2f(1.0, 0.0));
    soma += textureSample(fonte, amostrador, e.uv + t * vec2f(0.0, -1.0));
    soma += textureSample(fonte, amostrador, e.uv + t * vec2f(0.0, 1.0));
    soma += textureSample(fonte, amostrador, e.uv + t * vec2f(-0.5, -0.5)) * 2.0;
    soma += textureSample(fonte, amostrador, e.uv + t * vec2f(0.5, -0.5)) * 2.0;
    soma += textureSample(fonte, amostrador, e.uv + t * vec2f(-0.5, 0.5)) * 2.0;
    soma += textureSample(fonte, amostrador, e.uv + t * vec2f(0.5, 0.5)) * 2.0;
    return soma / 12.0;
}
