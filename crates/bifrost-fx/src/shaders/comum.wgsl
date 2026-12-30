// Funções comuns à simulação e ao desenho (concatenado antes dos outros shaders).

// Uma partícula no buffer de estado. Mesmo layout de `Particula` em lib.rs (32 bytes).
struct Particula {
    pos: vec2f,      // posição no plano da simulação (pixels lógicos)
    vel: vec2f,      // velocidade (pixels por quadro de referência, 60 Hz)
    z: f32,          // profundidade: 0 = fundo, 1 = frente
    k: u32,          // índice da cor na paleta (índice % 5)
    semente: u32,    // estado do gerador aleatório da partícula
    brilho: f32,     // 0..1, sobe devagar depois de renascer (sem "estalo")
}

// Projeta um ponto do plano da simulação na tela com o parallax 3D.
// `tela.xy` = tamanho lógico; `camera` = (guinada, arfagem, distância focal, profundidade).
// Com a câmera reta a projeção é a identidade: a camada do fundo é ampliada para
// cobrir a tela inteira e só se desloca quando a câmera inclina.
// Devolve (x, y, fator de perspectiva).
fn projetar(pos: vec2f, z: f32, tela: vec4f, camera: vec4f) -> vec3f {
    let c = tela.xy * 0.5;
    let f = camera.z;
    let prof = camera.w;
    let d = (1.0 - z) * prof;
    // pivô na metade da profundidade: frente e fundo andam em sentidos opostos
    var q = vec3f((pos - c) * ((f + d) / f), d - prof * 0.5);
    let cg = cos(camera.x);
    let sg = sin(camera.x);
    q = vec3f(q.x * cg + q.z * sg, q.y, -q.x * sg + q.z * cg);
    let ca = cos(camera.y);
    let sa = sin(camera.y);
    q = vec3f(q.x, q.y * ca - q.z * sa, q.y * sa + q.z * ca);
    let s = f / max(q.z + prof * 0.5 + f, 1.0);
    return vec3f(c + q.xy * s, s);
}

// sRGB (0..1) para linear.
fn linear(c: vec3f) -> vec3f {
    let baixo = c / 12.92;
    let alto = pow((c + 0.055) / 1.055, vec3f(2.4));
    return select(alto, baixo, c <= vec3f(0.04045));
}

// Linear para sRGB (0..1).
fn srgb(c: vec3f) -> vec3f {
    let baixo = c * 12.92;
    let alto = 1.055 * pow(c, vec3f(1.0 / 2.4)) - 0.055;
    return select(alto, baixo, c <= vec3f(0.0031308));
}
