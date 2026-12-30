// Triângulo que cobre a tela inteira (usado pelo bloom e pela composição final).

struct Tela {
    @builtin(position) posicao: vec4f,
    @location(0) uv: vec2f,
}

@vertex
fn vs_tela(@builtin(vertex_index) vi: u32) -> Tela {
    let uv = vec2f(f32((vi << 1u) & 2u), f32(vi & 2u));
    var s: Tela;
    s.posicao = vec4f(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0, 0.0, 1.0);
    s.uv = uv;
    return s;
}

