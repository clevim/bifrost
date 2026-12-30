// Simulação: um passo fixo por despacho. Porta das regras do Bifrost atual
// (Canvas 2D, por quadro) para passos de tempo: `h` = dt * 60 * ritmo, então com
// dt = 1/60 s e ritmo 1 o resultado é o mesmo do original a 60 Hz.

struct Passo {
    tela: vec4f,       // largura, altura (lógicas), margem fora da tela, 0
    fases: vec4f,      // fase A, fase B, fase C do campo (já em radianos), h
    mouse: vec4f,      // x, y (lógicos), força (já com a presença do cursor), raio
    camera: vec4f,     // guinada, arfagem, distância focal, profundidade
    extra: vec4f,      // reescala x, reescala y, chance de renascer, fator de relaxação
    contagem: vec4u,   // ativas, capacidade, semente do passo, número de ondas
    ondas: array<vec4f, 4>, // x, y, raio atual, força (já com h)
}

@group(0) @binding(0) var<uniform> passo: Passo;
@group(0) @binding(1) var<storage, read_write> particulas: array<Particula>;

fn pcg(v: u32) -> u32 {
    let s = v * 747796405u + 2891336453u;
    let w = ((s >> ((s >> 28u) + 4u)) ^ s) * 277803737u;
    return (w >> 22u) ^ w;
}

fn aleatorio(estado: ptr<function, u32>) -> f32 {
    *estado = pcg(*estado);
    return f32(*estado >> 8u) / 16777216.0;
}

// O domínio da simulação é a tela com uma margem em volta. O campo de fluxo não é
// periódico na largura da tela, então na emenda da volta ele pode empurrar a partícula
// de volta para a borda e ela fica indo e vindo ali; com a emenda fora da tela,
// esse acúmulo não aparece.
fn envolver(p: vec2f, tela: vec2f, margem: f32) -> vec2f {
    let dominio = tela + vec2f(2.0 * margem);
    let q = p + vec2f(margem);
    return q - floor(q / dominio) * dominio - vec2f(margem);
}

@compute @workgroup_size(256)
fn passo_sim(@builtin(global_invocation_id) gid: vec3u) {
    let i = gid.x;
    if i >= passo.contagem.y {
        return;
    }
    let tela = passo.tela.xy;
    let margem = passo.tela.z;
    var p = particulas[i];
    p.pos = envolver(p.pos * passo.extra.xy, tela, margem);
    if i >= passo.contagem.x {
        // inativa: só acompanha o redimensionamento, para entrar no lugar certo
        particulas[i] = p;
        return;
    }
    let h = passo.fases.w;
    var rng = pcg(p.semente ^ passo.contagem.z);

    // campo de fluxo (curl), igual ao original
    let a = p.pos.x * 0.004 + passo.fases.x;
    let b = p.pos.y * 0.004 - passo.fases.y;
    let cc = cos((p.pos.x - p.pos.y) * 0.003 + passo.fases.z) * 0.3;
    // camadas do fundo andam mais devagar (parallax também no movimento)
    let ritmo_z = mix(0.6, 1.15, p.z);
    let alvo = vec2f(-sin(a) * sin(b) - cc, -cos(a) * cos(b) - cc) * (0.8 * ritmo_z);
    p.vel += (alvo - p.vel) * passo.extra.w;

    // mouse: empurra e gira; a distância é medida na tela, onde a partícula aparece
    let proj = projetar(p.pos, p.z, passo.tela, passo.camera).xy;
    let raio = passo.mouse.w;
    let dm = proj - passo.mouse.xy;
    let d = length(dm);
    if d < raio && d > 0.001 && passo.mouse.z > 0.0 {
        let f = (1.0 - d / raio) * passo.mouse.z * h;
        let n = dm / d;
        p.vel += vec2f(n.x * f - n.y * f * 0.5, n.y * f + n.x * f * 0.5);
    }

    // ondas de clique: um anel que cresce e empurra para fora
    for (var o = 0u; o < passo.contagem.w; o++) {
        let onda = passo.ondas[o];
        let dw = proj - onda.xy;
        let dd = length(dw);
        if dd > 0.001 {
            let faixa = (dd - onda.z) / 42.0;
            p.vel += (dw / dd) * (exp(-faixa * faixa) * onda.w);
        }
    }

    // renasce em lugar aleatório (chance .003 por quadro de referência)
    if aleatorio(&rng) < passo.extra.z {
        p.pos = vec2f(aleatorio(&rng), aleatorio(&rng)) * (tela + vec2f(2.0 * margem)) - vec2f(margem);
        p.brilho = 0.0;
    }
    p.brilho = min(1.0, p.brilho + h / 30.0);

    p.pos = envolver(p.pos + p.vel * h, tela, margem);
    p.semente = rng;
    particulas[i] = p;
}
