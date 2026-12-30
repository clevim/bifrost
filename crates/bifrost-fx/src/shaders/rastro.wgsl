// Desenho dos rastros: um quad instanciado por partícula, lido direto do buffer
// de estado (como vertex buffer por instância). A borda é suave: o fragment calcula
// a distância até o segmento (cápsula, como o lineCap round do original).

struct Desenho {
    tela: vec4f,     // largura, altura (lógicas), escala (físico/lógico), 0
    camera: vec4f,   // guinada, arfagem, distância focal, profundidade
    visual: vec4f,   // exposição, 0, 0, 0
    paleta: array<vec4f, 5>, // cores em linear
}

@group(0) @binding(0) var<uniform> desenho: Desenho;

struct Saida {
    @builtin(position) posicao: vec4f,
    @location(0) local: vec2f,                       // (ao longo, de lado) em px físicos
    @location(1) @interpolate(flat) forma: vec3f,    // comprimento, raio, suavidade
    @location(2) @interpolate(flat) cor: vec3f,
}

@vertex
fn vs_rastro(
    @builtin(vertex_index) vi: u32,
    @location(0) pos: vec2f,
    @location(1) vel: vec2f,
    @location(2) z: f32,
    @location(3) k: u32,
    @location(4) brilho: f32,
) -> Saida {
    let esc = desenho.tela.z;
    let sp = length(vel);
    let rastro = min(4.0, 18.0 / max(sp, 0.0001));
    let a = projetar(pos - vel * rastro, z, desenho.tela, desenho.camera);
    let b = projetar(pos, z, desenho.tela, desenho.camera);
    let p0 = a.xy * esc;
    let p1 = b.xy * esc;

    // os 3 níveis de brilho do original (|v| > 2.2, > .9, resto) viram uma rampa suave
    let nivel = smoothstep(0.5, 2.6, sp);
    let alfa = mix(0.6, 0.95, nivel) * mix(0.4, 1.0, z) * brilho;
    let largura = mix(1.5, 2.1, nivel) * esc * b.z * mix(0.75, 1.15, z);
    // o fundo fica um pouco desfocado (borda mais macia), a frente fica nítida
    let suavidade = mix(1.7, 0.85, z) * esc;
    let r = largura * 0.5;
    let margem = r + suavidade;

    let dif = p1 - p0;
    let comp = length(dif);
    var dir = vec2f(1.0, 0.0);
    if comp > 0.001 {
        dir = dif / comp;
    }
    let nrm = vec2f(-dir.y, dir.x);
    let canto = vec2f(f32(vi & 1u), f32((vi >> 1u) & 1u));
    let ao_longo = mix(-margem, comp + margem, canto.x);
    let de_lado = mix(-margem, margem, canto.y);
    let px = p0 + dir * ao_longo + nrm * de_lado;

    let tam = desenho.tela.xy * esc;
    var s: Saida;
    s.posicao = vec4f(px.x / tam.x * 2.0 - 1.0, 1.0 - px.y / tam.y * 2.0, 0.0, 1.0);
    s.local = vec2f(ao_longo, de_lado);
    s.forma = vec3f(comp, r, suavidade);
    s.cor = desenho.paleta[k % 5u].rgb * (alfa * desenho.visual.x);
    return s;
}

@fragment
fn fs_rastro(e: Saida) -> @location(0) vec4f {
    let comp = e.forma.x;
    let t = clamp(e.local.x, 0.0, comp);
    let dist = length(vec2f(e.local.x - t, e.local.y));
    let cobertura = 1.0 - smoothstep(e.forma.y - e.forma.z * 0.5, e.forma.y + e.forma.z * 0.5, dist);
    // cauda mais fraca que a cabeça: parece um risco de luz, não um traço chapado
    var cauda = 1.0;
    if comp > 0.001 {
        cauda = mix(0.3, 1.0, t / comp);
    }
    return vec4f(e.cor * (cobertura * cauda), 0.0);
}
