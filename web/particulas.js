// Fundo de partículas reativas ao mouse (canvas 2D, sem bibliotecas), nas cores do
// espectro do Bifröst (as mesmas de CORES em app.js e de --espectro no estilo.css).
"use strict";

(() => {
  /** Cores das partículas e das ligações (o espectro do Bifröst). */
  const CORES = ["#ff7a7a", "#ffc56b", "#7fe0a0", "#5ec4ff", "#a68bff"];

  const AJUSTES = {
    densidade: 11000,     // px² de tela por partícula
    maximo: 170,          // teto de partículas
    distanciaLigacao: 120, // px: partículas mais perto que isso ganham uma linha
    raioMouse: 160,       // px: alcance do mouse
    forcaMouse: 0.9,      // empurrão do mouse
    velocidade: 0.25,     // deriva base
    atrito: 0.965,
    fps: 60,              // teto: em monitor de 144 Hz o resto só gastava CPU
    fpsAssistindo: 30,    // com o vídeo tocando, o fundo anda mais devagar (poupa CPU)
  };

  const canvas = document.getElementById("fundo");
  if (!canvas || !canvas.getContext) return;
  const ctx = canvas.getContext("2d", { alpha: true });
  const reduzir = window.matchMedia("(prefers-reduced-motion: reduce)");

  let largura = 0, altura = 0, escala = 1;
  let particulas = [];
  const mouse = { x: -1e4, y: -1e4, ativo: false };
  let assistindo = false;
  let ultimoQuadro = 0;
  let pedido = 0;

  // Cores em RGB para montar rgba() rápido.
  const rgb = CORES.map((c) => {
    const n = parseInt(c.slice(1), 16);
    return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
  });

  function criar(n) {
    const v = [];
    for (let i = 0; i < n; i++) {
      v.push({
        x: Math.random() * largura,
        y: Math.random() * altura,
        vx: (Math.random() - 0.5) * AJUSTES.velocidade * 2,
        vy: (Math.random() - 0.5) * AJUSTES.velocidade * 2,
        r: 0.8 + Math.random() * 1.8,
        c: (Math.random() * rgb.length) | 0,
        fase: Math.random() * Math.PI * 2,
      });
    }
    return v;
  }

  function redimensionar() {
    escala = Math.min(window.devicePixelRatio || 1, 2);
    largura = window.innerWidth;
    altura = window.innerHeight;
    canvas.width = Math.round(largura * escala);
    canvas.height = Math.round(altura * escala);
    ctx.setTransform(escala, 0, 0, escala, 0, 0);
    const alvo = Math.min(AJUSTES.maximo, Math.round((largura * altura) / AJUSTES.densidade));
    if (particulas.length > alvo) particulas.length = alvo;
    else particulas = particulas.concat(criar(alvo - particulas.length));
    if (reduzir.matches) desenhar(0);
  }

  function passo(dt) {
    const rm = AJUSTES.raioMouse, rm2 = rm * rm;
    for (const p of particulas) {
      if (mouse.ativo) {
        const dx = p.x - mouse.x, dy = p.y - mouse.y;
        const d2 = dx * dx + dy * dy;
        if (d2 < rm2 && d2 > 0.01) {
          const d = Math.sqrt(d2);
          const f = (1 - d / rm) * AJUSTES.forcaMouse;
          p.vx += (dx / d) * f;
          p.vy += (dy / d) * f;
        }
      }
      p.vx *= AJUSTES.atrito;
      p.vy *= AJUSTES.atrito;
      // Deriva mínima para nunca parar de vez.
      p.vx += Math.cos(p.fase) * 0.004;
      p.vy += Math.sin(p.fase) * 0.004;
      p.fase += 0.002 * dt;
      p.x += p.vx * dt;
      p.y += p.vy * dt;
      if (p.x < -20) p.x = largura + 20; else if (p.x > largura + 20) p.x = -20;
      if (p.y < -20) p.y = altura + 20; else if (p.y > altura + 20) p.y = -20;
    }
  }

  function desenhar() {
    ctx.clearRect(0, 0, largura, altura);
    const dl = AJUSTES.distanciaLigacao, dl2 = dl * dl;
    const n = particulas.length;
    ctx.lineWidth = 1;
    // Uma linha por vez custava centenas de `stroke` por quadro: junta as de mesma cor e
    // mesma força (em passos de 0,02) e risca cada grupo de uma vez.
    const grupos = new Map();
    for (let i = 0; i < n; i++) {
      const a = particulas[i];
      for (let j = i + 1; j < n; j++) {
        const b = particulas[j];
        const dx = a.x - b.x, dy = a.y - b.y;
        const d2 = dx * dx + dy * dy;
        if (d2 > dl2) continue;
        let alfa = (1 - Math.sqrt(d2) / dl) * 0.14;
        // Perto do mouse as ligações acendem.
        if (mouse.ativo) {
          const mx = (a.x + b.x) / 2 - mouse.x, my = (a.y + b.y) / 2 - mouse.y;
          const dm = Math.sqrt(mx * mx + my * my);
          if (dm < AJUSTES.raioMouse) alfa += (1 - dm / AJUSTES.raioMouse) * 0.35;
        }
        const forca = Math.round(alfa * 50);
        if (!forca) continue;
        const chave = a.c * 100 + forca;
        let linhas = grupos.get(chave);
        if (!linhas) grupos.set(chave, linhas = new Path2D());
        linhas.moveTo(a.x, a.y);
        linhas.lineTo(b.x, b.y);
      }
    }
    for (const [chave, linhas] of grupos) {
      const c = rgb[(chave / 100) | 0];
      ctx.strokeStyle = `rgba(${c[0]},${c[1]},${c[2]},${(chave % 100) / 50})`;
      ctx.stroke(linhas);
    }
    for (const p of particulas) {
      const c = rgb[p.c];
      ctx.fillStyle = `rgba(${c[0]},${c[1]},${c[2]},0.7)`;
      ctx.beginPath();
      ctx.arc(p.x, p.y, p.r, 0, Math.PI * 2);
      ctx.fill();
    }
  }

  function quadro(t) {
    pedido = 0;
    if (document.hidden || reduzir.matches) return;
    // 4 ms de folga: sem ela, um monitor de 60 Hz perderia quadros por arredondamento.
    const intervalo = 1000 / (assistindo ? AJUSTES.fpsAssistindo : AJUSTES.fps) - 4;
    if (t - ultimoQuadro >= intervalo) {
      // dt em "quadros de 60 Hz", limitado para não pular depois de uma pausa.
      const dt = ultimoQuadro ? Math.min((t - ultimoQuadro) / 16.67, 3) : 1;
      ultimoQuadro = t;
      passo(dt);
      desenhar();
    }
    pedido = requestAnimationFrame(quadro);
  }

  function animar() {
    if (!pedido && !document.hidden && !reduzir.matches) {
      ultimoQuadro = 0;
      pedido = requestAnimationFrame(quadro);
    }
  }

  window.addEventListener("resize", redimensionar, { passive: true });
  window.addEventListener("pointermove", (e) => {
    mouse.x = e.clientX;
    mouse.y = e.clientY;
    mouse.ativo = true;
  }, { passive: true });
  window.addEventListener("pointerleave", () => { mouse.ativo = false; }, { passive: true });
  document.addEventListener("pointerout", (e) => { if (!e.relatedTarget) mouse.ativo = false; }, { passive: true });
  document.addEventListener("visibilitychange", animar);
  reduzir.addEventListener?.("change", () => { redimensionar(); animar(); });

  // A página avisa quando o vídeo está tocando (fundo mais calmo e mais leve).
  window.BifrostParticulas = {
    assistindo(sim) { assistindo = !!sim; },
  };

  redimensionar();
  animar();
})();
