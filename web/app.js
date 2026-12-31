// Página de quem assiste: entra na sala pelo WebSocket do bifrost-server, lista as
// transmissões no ar (uma sala pode ter várias) e, para cada uma aberta, faz uma
// oferta WebRTC (recvonly: vídeo H.264 + áudio Opus estéreo + microfone) ao emissor
// e toca o que chega, P2P. Reconecta sozinha.
"use strict";

(() => {
  const $ = (id) => document.getElementById(id);

  // ---------- Ajustes ----------
  const PING_MS = 20000;            // o servidor derruba depois de 60 s sem nada
  const ESTATISTICA_MS = 5000;      // estatística para o servidor
  const RESPOSTA_MS = 10000;        // prazo para o answer do emissor
  const TRAVADO_MS = 10000;         // sem bytes por isso = refaz a conexão
  const SEM_QUADRO_MS = 3000;       // conectado sem quadro = pede quadro-chave
  const ESPERA_MAX_MS = 15000;      // espera máxima entre reconexões
  const AVISO_MS = 8000;            // a faixa de aviso some sozinha
  const RECUSAS_DEFINITIVAS = ["convite inválido", "sala encerrada", "sala inválida", "login necessário"];

  const CORES = ["#ff7a7a", "#ffc56b", "#7fe0a0", "#5ec4ff", "#a68bff"];
  const cor = (id) => CORES[[...String(id)].reduce((a, c) => a + c.charCodeAt(0), 0) % CORES.length];

  const ICONE = {
    som: '<svg class="i" viewBox="0 0 24 24" aria-hidden="true"><path d="M11 4.7a.7.7 0 0 0-1.2-.5L6.4 7.6a1.4 1.4 0 0 1-1 .4H3a1 1 0 0 0-1 1v6a1 1 0 0 0 1 1h2.4a1.4 1.4 0 0 1 1 .4l3.4 3.4a.7.7 0 0 0 1.2-.5z"/><path d="M16 9a5 5 0 0 1 0 6"/><path d="M19.4 18.4a9 9 0 0 0 0-12.8"/></svg>',
    mudo: '<svg class="i" viewBox="0 0 24 24" aria-hidden="true"><path d="M11 4.7a.7.7 0 0 0-1.2-.5L6.4 7.6a1.4 1.4 0 0 1-1 .4H3a1 1 0 0 0-1 1v6a1 1 0 0 0 1 1h2.4a1.4 1.4 0 0 1 1 .4l3.4 3.4a.7.7 0 0 0 1.2-.5z"/><path d="m22 9-6 6m0-6 6 6"/></svg>',
    cheia: '<svg class="i" viewBox="0 0 24 24" aria-hidden="true"><path d="M8 3H5a2 2 0 0 0-2 2v3m18 0V5a2 2 0 0 0-2-2h-3M3 16v3a2 2 0 0 0 2 2h3m8 0h3a2 2 0 0 0 2-2v-3"/></svg>',
    x: '<svg class="i" viewBox="0 0 24 24" aria-hidden="true"><path d="M18 6 6 18M6 6l12 12"/></svg>',
    destaque: '<svg class="i" viewBox="0 0 24 24" aria-hidden="true"><rect x="3" y="4" width="18" height="16" rx="2"/><path d="M15 4v16"/></svg>',
    solo: '<svg class="i" viewBox="0 0 24 24" aria-hidden="true"><path d="M3 14h3a2 2 0 0 1 2 2v3a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-7a9 9 0 0 1 18 0v7a2 2 0 0 1-2 2h-1a2 2 0 0 1-2-2v-3a2 2 0 0 1 2-2h3"/></svg>',
    tela: '<svg class="i" viewBox="0 0 24 24" aria-hidden="true"><path d="M13 3H4a2 2 0 0 0-2 2v10a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-3M8 21h8m-4-4v4M17 8l5-5m-5 0h5v5"/></svg>',
    faisca: '<svg class="i" viewBox="0 0 24 24" aria-hidden="true"><path d="M12 3l2.2 5.8L20 11l-5.8 2.2L12 19l-2.2-5.8L4 11l5.8-2.2z"/></svg>',
  };

  const REACOES = [
    { tipo: 0, nome: "Fogo", simbolo: "🔥", cor: CORES[0] },
    { tipo: 1, nome: "Brilho", simbolo: "✦", cor: CORES[1] },
    { tipo: 2, nome: "Boa", simbolo: "✓", cor: CORES[2] },
    { tipo: 3, nome: "Raio", simbolo: "⚡", cor: CORES[3] },
    { tipo: 4, nome: "Amei", simbolo: "♥", cor: CORES[4] },
  ];

  // ---------- Estado ----------
  const est = {
    sala: null,
    convite: null,
    nome: "",
    ws: null,
    eu: null,
    stun: [],
    pessoas: new Map(),    // id -> { nome, papel }
    noAr: new Map(),       // emissor -> { nome, desde }
    rotas: new Map(),      // emissor -> rota (rota_de)
    rotaAntiga: null,      // `rota` sem emissor (servidor de um emissor só)
    telas: new Map(),      // emissor -> tela aberta
    fechadas: new Set(),   // fechadas pela pessoa (não reabrem sozinhas)
    reabrir: new Set(),    // abertas antes de a conexão cair
    destaque: null,
    tentativas: 0,
    parado: false,
    timers: {},
    motivo: null,
    som: null,             // AudioContext (para o VU)
  };

  // ---------- Utilidades ----------
  function el(tag, classe, texto) {
    const e = document.createElement(tag);
    if (classe) e.className = classe;
    if (texto !== undefined) e.textContent = texto;
    return e;
  }
  function bola(id, nome) {
    const b = el("span", "bola", (String(nome || "?").trim()[0] || "?").toUpperCase());
    b.style.setProperty("--cor", cor(id));
    return b;
  }
  function limparTimer(dono, nome) {
    if (dono.timers[nome]) {
      clearTimeout(dono.timers[nome]);
      clearInterval(dono.timers[nome]);
      dono.timers[nome] = 0;
    }
  }
  function mbps(kbps) {
    return kbps >= 1000 ? `${(kbps / 1000).toFixed(1)} Mbps` : `${Math.round(kbps)} kbps`;
  }

  // ---------- Interface ----------
  function estado(texto, tipo) {
    const e = $("estado");
    e.textContent = texto;
    e.className = tipo === "ok" ? "ok" : tipo === "erro" ? "ruim" : "";
    mostrarMeu();
  }
  let avisoTimer = 0;
  function aviso(texto) {
    const a = $("aviso");
    clearTimeout(avisoTimer);
    if (!texto) { a.hidden = true; return; }
    a.textContent = texto;
    a.hidden = false;
    avisoTimer = setTimeout(() => { a.hidden = true; }, AVISO_MS);
  }
  function erroEntrada(texto) {
    const e = $("erro-entrada");
    e.textContent = texto || "";
    e.hidden = !texto;
  }
  function mostrarMeu() {
    const partes = [];
    if (est.eu !== null) {
      let n = 1;
      for (const p of est.pessoas.values()) if (p.papel === "espectador") n++;
      partes.push(n === 1 ? "1 assistindo" : `${n} assistindo`);
      const abertas = [...est.telas.values()].filter((t) => t.conectada).length;
      if (abertas) partes.push(abertas === 1 ? "1 tela aberta" : `${abertas} telas abertas`);
    }
    const meu = $("meu");
    const e = $("estado");
    meu.textContent = "";
    if (partes.length) meu.append(partes.join(" · "), " · ");
    meu.append(e);
    document.body.classList.toggle("aoVivo", [...est.telas.values()].some((t) => t.conectada));
  }

  function transicao(f) {
    if (document.startViewTransition && !matchMedia("(prefers-reduced-motion: reduce)").matches) {
      document.startViewTransition(f);
    } else f();
  }

  /** Lista "Ao vivo" e "Na sala", e o palco vazio. */
  function desenharMenu() {
    const lista = $("lista-aovivo");
    lista.textContent = "";
    const emissores = [...est.noAr.keys()].sort((a, b) => a - b);
    $("cont-aovivo").textContent = String(emissores.length);
    if (!emissores.length) lista.append(el("p", "apagado nada", "Ninguém transmitindo."));
    for (const id of emissores) {
      const info = est.noAr.get(id);
      const b = el("button", "fonte" + (Date.now() - info.desde < 1000 ? " novo" : ""));
      b.type = "button";
      b.style.setProperty("--cor", cor(id));
      b.dataset.emissor = String(id);
      b.setAttribute("aria-pressed", String(est.telas.has(id)));
      b.title = est.telas.has(id) ? `Fechar ${info.nome}` : `Assistir ${info.nome}`;
      const bl = bola(id, info.nome);
      bl.innerHTML = ICONE.tela;
      b.append(bl, el("b", "", info.nome));
      const t = est.telas.get(id);
      b.append(el("small", "num", t && t.altura ? `${t.altura}p` : t ? "…" : "assistir"));
      b.append(el("span", "vivo"));
      b.addEventListener("click", () => {
        if (est.telas.has(id)) fecharTela(id, true);
        else { est.fechadas.delete(id); abrirTela(id); }
      });
      lista.append(b);
    }

    const sala = $("lista-sala");
    sala.textContent = "";
    const gente = [];
    if (est.eu !== null) gente.push([est.eu, { nome: est.nome, papel: "espectador" }]);
    // Quem transmite pelo app tem duas conexões com o mesmo nome (assiste e emite): é uma
    // pessoa só, a mesma regra de `Sala::dono` no app.
    const nomes = (papel) => new Set([...est.pessoas.values()].filter((p) => p.papel === papel).map((p) => p.nome));
    const assistem = nomes("espectador"), emitem = nomes("emissor");
    for (const [id, p] of [...est.pessoas.entries()].sort((a, b) => a[0] - b[0])) {
      if (p.papel !== "emissor" || !assistem.has(p.nome)) gente.push([id, p]);
    }
    $("cont-sala").textContent = String(gente.length);
    for (const [id, p] of gente) {
      const li = el("li");
      li.append(bola(id, p.nome), el("span", "nome", p.nome));
      if (id === est.eu) li.append(el("span", "voce", "você"));
      else if (emitem.has(p.nome)) li.append(el("span", "papel", "transmitindo"));
      sala.append(li);
    }
    desenharVazio();
  }

  function desenharVazio() {
    const grade = $("grade");
    let vazio = grade.querySelector(".vazio");
    if (est.telas.size) { if (vazio) vazio.remove(); return; }
    if (!vazio) { vazio = el("div", "vazio"); grade.append(vazio); }
    vazio.textContent = "";
    const caixa = el("div");
    const n = est.noAr.size;
    if (n) {
      caixa.append(el("h3", "", n === 1 ? "Uma tela no ar" : `${n} telas no ar`));
      caixa.append(el("p", "", "Clique numa para assistir. Dá para abrir várias ao mesmo tempo."));
    } else {
      caixa.append(el("h3", "", "A ponte está vazia"));
      caixa.append(el("p", "", "Quando alguém compartilhar a tela, ela aparece aqui."));
    }
    // Grafo: cada pessoa que transmite, com a tela dela ao lado.
    const nos = el("div", "nos");
    for (const [id, info] of [...est.noAr.entries()].sort((a, b) => a[0] - b[0])) {
      const g = el("div", "grafo");
      const hub = el("div", "nodo hub");
      hub.append(bola(id, info.nome), el("b", "", info.nome));
      const sat = el("button", "nodo sat");
      sat.type = "button";
      sat.style.setProperty("--cor", cor(id));
      sat.title = sat.ariaLabel = `Assistir ${info.nome}`;
      const bl = el("span", "bola");
      bl.style.setProperty("--cor", cor(id));
      bl.innerHTML = ICONE.tela;
      sat.append(bl, el("small", "num", "ao vivo"));
      sat.addEventListener("click", () => { est.fechadas.delete(id); abrirTela(id); });
      g.append(hub, sat);
      nos.append(g);
    }
    caixa.append(nos);
    vazio.append(caixa);
  }

  /** Grade: as telas cabem sem rolar; no destaque, uma grande e as outras ao lado. */
  function arrumarGrade() {
    const grade = $("grade");
    const n = est.telas.size;
    const largura = grade.clientWidth || innerWidth;
    const altura = grade.clientHeight || innerHeight;
    let melhor = 1, area = 0;
    for (let c = 1; c <= Math.max(1, n); c++) {
      const l = Math.ceil(n / c);
      const w = largura / c, h = altura / l;
      const a = Math.min(w, (h * 16) / 9) * Math.min(h, (w * 9) / 16);
      if (a > area) { area = a; melhor = c; }
    }
    grade.style.setProperty("--cols", String(melhor));
    const dest = est.destaque !== null && est.telas.has(est.destaque) && n > 1;
    grade.classList.toggle("destaque", dest);
    grade.style.setProperty("--lado", String(Math.max(1, n - 1)));
    for (const t of est.telas.values()) {
      t.el.classList.toggle("dest", dest && t.emissor === est.destaque);
      t.bDest.setAttribute("aria-pressed", String(dest && t.emissor === est.destaque));
    }
  }

  // ---------- Convite e sala ----------
  function b64urlJson(s) {
    try {
      let t = s.replace(/-/g, "+").replace(/_/g, "/");
      while (t.length % 4) t += "=";
      return JSON.parse(new TextDecoder().decode(Uint8Array.from(atob(t), (c) => c.charCodeAt(0))));
    } catch (_) {
      return null;
    }
  }
  const salaValida = (s) => typeof s === "string" && /^[A-Za-z0-9_-]{1,64}$/.test(s);
  const conviteValido = (c) => typeof c === "string" && c.length <= 512 && /^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+$/.test(c);

  /** Sala que está dentro do convite (o JSON assinado leva `s`). */
  function salaDoConvite(c) {
    const j = conviteValido(c) ? b64urlJson(c.split(".")[0]) : null;
    return j && salaValida(j.s) ? j.s : null;
  }

  /** Aceita o convite puro ou um link inteiro (`/sala/{id}#c=` ou `?c=`). */
  function lerConviteDigitado(texto) {
    const t = texto.trim();
    if (!t) return null;
    if (conviteValido(t)) return { convite: t, sala: salaDoConvite(t) };
    try {
      const u = new URL(t, location.href);
      const c = new URLSearchParams(u.hash.slice(1)).get("c") || u.searchParams.get("c");
      const m = u.pathname.match(/^\/sala\/([A-Za-z0-9_-]{1,64})\/?$/);
      if (conviteValido(c)) return { convite: c, sala: (m && m[1]) || salaDoConvite(c) };
    } catch (_) { /* não era link */ }
    return null;
  }

  function lerDoEndereco() {
    const m = location.pathname.match(/^\/sala\/([A-Za-z0-9_-]{1,64})\/?$/);
    const salaCaminho = m ? m[1] : null;
    const doHash = new URLSearchParams(location.hash.slice(1)).get("c");
    const daBusca = new URLSearchParams(location.search).get("c");
    const emHash = new URLSearchParams(location.hash.slice(1)).get("e");
    const emBusca = new URLSearchParams(location.search).get("e");
    const nomeLink = new URLSearchParams(location.hash.slice(1)).get("n");
    const soWeb = new URLSearchParams(location.search).has("web");
    let convite = conviteValido(doHash) ? doHash : conviteValido(daBusca) ? daBusca : null;
    let emissor = conviteValido(emHash) ? emHash : conviteValido(emBusca) ? emBusca : null;
    const sala = salaCaminho || (convite ? salaDoConvite(convite) : null);
    if (convite && sala) {
      // Tira o convite da barra de endereço (e do histórico); guarda só nesta aba.
      try {
        sessionStorage.setItem("bifrost.convite." + sala, convite);
        if (emissor) sessionStorage.setItem("bifrost.emissor." + sala, emissor);
      } catch (_) {}
      history.replaceState(null, "", "/sala/" + sala);
    } else if (sala) {
      try {
        convite = sessionStorage.getItem("bifrost.convite." + sala);
        emissor = sessionStorage.getItem("bifrost.emissor." + sala);
      } catch (_) {}
      if (!conviteValido(convite)) convite = null;
      if (!conviteValido(emissor)) emissor = null;
    }
    return { sala, convite, emissor, nomeLink, soWeb };
  }

  // ---------- WebSocket ----------
  function enviar(m) {
    if (est.ws && est.ws.readyState === WebSocket.OPEN) est.ws.send(JSON.stringify(m));
  }

  function conectar() {
    if (est.parado) return;
    limparTimer(est, "reconectar");
    estado(est.tentativas ? "reconectando…" : "conectando…");
    const url = (location.protocol === "https:" ? "wss://" : "ws://") + location.host + "/ws";
    let ws;
    try {
      ws = new WebSocket(url);
    } catch (e) {
      agendarReconexao("não consegui abrir a conexão");
      return;
    }
    est.ws = ws;
    ws.onopen = () => {
      enviar({
        t: "entrar",
        sala: est.sala,
        convite: est.convite,
        papel: "espectador",
        nome: est.nome,
        upload_kbps: null,
        ajuda_transmitir: false,
        nativo: false,
      });
    };
    ws.onmessage = (ev) => {
      let m;
      try { m = JSON.parse(ev.data); } catch (_) { return; }
      tratar(m);
    };
    ws.onclose = (ev) => {
      if (est.ws !== ws) return;
      est.ws = null;
      limparTimer(est, "ping");
      limparTimer(est, "estatServidor");
      // Quem estava aberto reabre quando a transmissão voltar.
      for (const id of est.telas.keys()) est.reabrir.add(id);
      for (const id of [...est.telas.keys()]) fecharTela(id, false);
      est.eu = null;
      est.pessoas.clear();
      est.noAr.clear();
      est.rotas.clear();
      est.rotaAntiga = null;
      desenharMenu();
      const motivo = est.motivo || ev.reason || "conexão caiu";
      est.motivo = null;
      if (!est.parado) agendarReconexao(motivo);
    };
  }

  function agendarReconexao(motivo) {
    est.tentativas++;
    const espera = Math.min(1000 * 2 ** Math.min(est.tentativas - 1, 4), ESPERA_MAX_MS);
    estado("sem conexão", "erro");
    aviso(`${motivo[0].toUpperCase()}${motivo.slice(1)}. Tentando de novo em ${Math.round(espera / 1000)} s…`);
    est.timers.reconectar = setTimeout(conectar, espera);
  }

  function parar(motivo) {
    est.parado = true;
    limparTimer(est, "reconectar");
    for (const id of [...est.telas.keys()]) fecharTela(id, false);
    if (est.ws) { const w = est.ws; est.ws = null; w.close(1000); }
    estado("fora da sala", "erro");
    $("tela-sala").hidden = true;
    $("tela-entrada").hidden = false;
    $("bloco-convite").hidden = false;
    $("botao-entrar").disabled = false;
    erroEntrada(motivo);
  }

  function noAr(emissor, nome) {
    if (!est.noAr.has(emissor)) est.noAr.set(emissor, { nome: String(nome || ""), desde: Date.now() });
    desenharMenu();
    // Reabre o que estava aberto antes da queda; com uma tela só no ar (e nada
    // fechado à mão), abre sozinha.
    if (est.reabrir.has(emissor)) { est.reabrir.delete(emissor); abrirTela(emissor); }
    else if (est.noAr.size === 1 && !est.telas.size && !est.fechadas.size) abrirTela(emissor);
  }

  function foraDoAr(emissor) {
    if (!est.noAr.delete(emissor)) return;
    est.rotas.delete(emissor);
    if (est.telas.has(emissor)) aviso(`${est.telas.get(emissor).nome} parou de transmitir.`);
    fecharTela(emissor, false);
    desenharMenu();
  }

  function tratar(m) {
    switch (m.t) {
      case "bemvindo":
        est.eu = m.voce;
        est.stun = Array.isArray(m.stun) ? m.stun.filter((s) => typeof s === "string" && s.startsWith("stun:")) : [];
        est.tentativas = 0;
        estado("na sala");
        aviso(null);
        desenharMenu();
        limparTimer(est, "ping");
        est.timers.ping = setInterval(() => enviar({ t: "ping" }), PING_MS);
        limparTimer(est, "estatServidor");
        est.timers.estatServidor = setInterval(estatisticaServidor, ESTATISTICA_MS);
        break;
      case "recusado": {
        const motivo = String(m.motivo || "recusado");
        if (est.eu === null) {
          if (RECUSAS_DEFINITIVAS.includes(motivo)) parar(`Não deu para entrar: ${motivo}.`);
          else est.motivo = `não deu para entrar (${motivo})`; // ex.: sala cheia; o Close vem e reconecta
        } else {
          // Já na sala (ex.: repasse indisponível): refaz as ofertas sem resposta.
          aviso(`Aviso do servidor: ${motivo}`);
          for (const t of est.telas.values()) if (t.pc && !t.pc.remoteDescription) refazer(t, motivo, 3000);
        }
        break;
      }
      case "entrou":
        est.pessoas.set(m.quem, { nome: String(m.nome || ""), papel: m.papel });
        // Servidor antigo (sem `no_ar`): emissor que entra está no ar.
        if (m.papel === "emissor") noAr(m.quem, m.nome);
        else desenharMenu();
        break;
      case "saiu":
        est.pessoas.delete(m.quem);
        foraDoAr(m.quem);
        for (const t of est.telas.values()) if (t.alvo === m.quem && t.emissor !== m.quem) refazer(t, "o caminho do vídeo mudou");
        desenharMenu();
        break;
      case "no_ar":
        noAr(m.emissor, m.nome);
        break;
      case "fora_do_ar":
        foraDoAr(m.emissor);
        break;
      case "rota":
        est.rotaAntiga = m.rota;
        break;
      case "rota_de": {
        const antes = est.rotas.get(m.emissor);
        est.rotas.set(m.emissor, m.rota);
        const t = est.telas.get(m.emissor);
        if (t && JSON.stringify(antes) !== JSON.stringify(m.rota)) {
          if (t.pc && t.alvo !== alvoDaRota(t.emissor)) refazer(t, "o caminho do vídeo mudou", 300);
          else if (!t.pc) talvezOfertar(t);
        }
        break;
      }
      case "sdp": {
        const t = telaDo(m.de);
        if (t) respostaRecebida(t, m.sdp);
        break;
      }
      case "candidato": {
        const t = telaDo(m.de);
        if (t) candidatoRemoto(t, m.candidato);
        break;
      }
      case "ping_tela": {
        const t = est.telas.get(m.emissor);
        if (t && typeof m.x === "number" && typeof m.y === "number") {
          mostrarPing(t, m.de, String(m.nome || ""), m.x, m.y, Boolean(m.traco), Boolean(m.inicio));
        }
        break;
      }
      case "reacao": {
        const t = m.alvo != null ? est.telas.get(m.alvo) : [...est.telas.values()][0];
        if (t) mostrarReacao(t, String(m.nome || ""), Number(m.tipo || 0));
        break;
      }
      default:
        break;
    }
  }

  /** Desenha um ping expansivo ou ponto de traço efêmero (laser pointer) sobre o vídeo. */
  function mostrarPing(t, de, nome, x, y, traco, inicio) {
    const cx = Math.max(0, Math.min(1, x));
    const cy = Math.max(0, Math.min(1, y));
    if (traco) {
      t.tracos.push({ de, nome, cor: cor(de), x: cx, y: cy, inicio: Boolean(inicio), em: performance.now() });
      if (t.tracos.length > 240) t.tracos.splice(0, t.tracos.length - 240);
      animarTracos(t);
      return;
    }
    // Ponto inicial também entra no histórico de traço para conectar se o autor arrastar.
    t.tracos.push({ de, nome, cor: cor(de), x: cx, y: cy, inicio: true, em: performance.now(), soPing: true });
    if (t.tracos.length > 240) t.tracos.splice(0, t.tracos.length - 240);
    const p = el("div", "ping-tela");
    p.style.left = `${cx * 100}%`;
    p.style.top = `${cy * 100}%`;
    p.style.setProperty("--cor", cor(de));
    p.append(el("span", "ping-anel"), el("span", "ping-ponto"), el("span", "ping-nome", nome));
    t.fx.append(p);
    setTimeout(() => p.remove(), 2200);
  }

  function animarTracos(t) {
    if (t.rafTracos || !t.laser) return;
    const DUR = 2400;
    const passo = (agora) => {
      t.rafTracos = 0;
      t.tracos = t.tracos.filter((p) => agora - p.em < DUR);
      const c = t.laser;
      const w = t.el.clientWidth || 1;
      const h = t.el.clientHeight || 1;
      const dpr = Math.min(devicePixelRatio || 1, 2);
      if (c.width !== Math.round(w * dpr) || c.height !== Math.round(h * dpr)) {
        c.width = Math.round(w * dpr);
        c.height = Math.round(h * dpr);
      }
      const ctx = c.getContext("2d");
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.clearRect(0, 0, w, h);
      const ult = new Map();
      let temDesenho = false;
      ctx.lineCap = "round";
      ctx.lineJoin = "round";
      for (const p of t.tracos) {
        const px = p.x * w, py = p.y * h;
        const fade = Math.pow(1 - Math.min(1, (agora - p.em) / DUR), 1.55);
        if (!p.soPing && !p.inicio && ult.has(p.de)) {
          const ant = ult.get(p.de);
          if (p.em - ant.em < 450) {
            temDesenho = true;
            ctx.save();
            ctx.strokeStyle = p.cor;
            ctx.globalAlpha = 0.32 * fade;
            ctx.lineWidth = 9 * (0.35 + 0.65 * fade);
            ctx.beginPath();
            ctx.moveTo(ant.px, ant.py);
            ctx.lineTo(px, py);
            ctx.stroke();
            ctx.strokeStyle = "#eef6ff";
            ctx.globalAlpha = 0.92 * fade;
            ctx.lineWidth = 3 * (0.35 + 0.65 * fade);
            ctx.stroke();
            ctx.restore();
          }
        }
        ult.set(p.de, { px, py, em: p.em });
      }
      if (temDesenho || t.tracos.some((p) => !p.soPing)) {
        t.rafTracos = requestAnimationFrame(passo);
      }
    };
    t.rafTracos = requestAnimationFrame(passo);
  }

  /** Sobe uma reação flutuante no canto direito do vídeo. */
  function mostrarReacao(t, nome, tipo) {
    const info = REACOES[tipo] || REACOES[0];
    const r = el("div", "reacao-flutuante");
    r.style.setProperty("--cor", info.cor);
    r.style.setProperty("--dx", `${(Math.random() - 0.5) * 44}px`);
    r.append(el("span", "reacao-bolha", info.simbolo), el("small", "", nome));
    t.fx.append(r);
    setTimeout(() => r.remove(), 2600);
  }

  /** A tela que espera resposta de `de` (`null` = repasse). */
  function telaDo(de) {
    for (const t of est.telas.values()) if (t.pc && t.alvo === de) return t;
    return null;
  }

  // ---------- Telas (uma por transmissão aberta) ----------
  function abrirTela(emissor) {
    if (est.telas.has(emissor) || !est.noAr.has(emissor)) return;
    const nome = est.noAr.get(emissor).nome;
    const t = {
      emissor, nome, pc: null, alvo: undefined, timers: {}, anterior: {},
      pendentes: [], remotos: [], ultimoBytes: 0, ultimoProgresso: 0, conectadoEm: 0,
      pediuChaveEm: 0, conectada: false, altura: 0, mudo: false, volume: 1,
      resumo: { kbps: 0, rtt: null, perda: 0 }, vu: null,
    };
    const tile = el("div", "tile parado");
    tile.style.setProperty("--cor", cor(emissor));
    tile.dataset.emissor = String(emissor);
    tile.dataset.quadros = "0";
    const video = el("video");
    video.playsInline = true;
    video.autoplay = true;
    const mic = el("audio");
    mic.autoplay = true;
    const espera = el("div", "espera");
    const caixa = el("div");
    caixa.append(el("div", "anel"), el("p", "", "Conectando…"));
    espera.append(caixa);
    const barra = el("div", "barra");
    const med = el("span", "med num", "conectando…");
    const ctl = el("span", "ctl");
    ctl.hidden = true;
    const bMudo = botao("ic bmudo", "Silenciar", ICONE.som);
    bMudo.setAttribute("aria-pressed", "false");
    const vol = el("input");
    vol.type = "range"; vol.min = "0"; vol.max = "100"; vol.step = "1"; vol.value = "100";
    vol.setAttribute("aria-label", "Volume");
    const bSolo = botao("ic bsolo", "Ouvir só esta", ICONE.solo, "Ouvir só esta (silencia as outras)");
    ctl.append(bMudo, vol, bSolo);
    const bDest = botao("ic bdest", "Destacar", ICONE.destaque, "Destacar (as outras vão para o lado)");
    bDest.setAttribute("aria-pressed", "false");
    const bReagir = el("span", "reacoes");
    for (const r of REACOES) {
      const br = el("button", "ic breacao", r.simbolo);
      br.type = "button";
      br.style.setProperty("--cor", r.cor);
      br.title = `${r.nome} (enviar reação)`;
      br.setAttribute("aria-label", r.nome);
      br.addEventListener("click", () => enviar({ t: "reacao", alvo: emissor, tipo: r.tipo }));
      bReagir.append(br);
    }
    const bCheia = botao("ic cheia", "Tela cheia", ICONE.cheia);
    const bX = botao("ic x", "Fechar", ICONE.x);
    barra.append(el("b", "", nome), med, ctl, bReagir, bDest, bCheia, bX);
    const fx = el("div", "fx-tile");
    fx.setAttribute("aria-hidden", "true");
    const laser = el("canvas", "fx-laser");
    fx.append(laser);
    const vu = el("div", "vu");
    vu.setAttribute("aria-hidden", "true");
    const vuI = el("i");
    vu.append(vuI);
    tile.append(video, mic, fx, espera, barra, vu);
    Object.assign(t, { el: tile, video, mic, fx, laser, tracos: [], rafTracos: 0, med, ctl, bMudo, vol, bDest, vuI, textoEspera: caixa.querySelector("p") });

    // Clique direito aponta; segurar e arrastar com o botão direito desenha traço laser efêmero.
    let desenhando = false, ultimoEnvio = 0, ultPt = null;
    const coord = (ev) => {
      const rect = tile.getBoundingClientRect();
      if (rect.width <= 0 || rect.height <= 0) return null;
      return {
        x: Math.max(0, Math.min(1, (ev.clientX - rect.left) / rect.width)),
        y: Math.max(0, Math.min(1, (ev.clientY - rect.top) / rect.height)),
      };
    };
    tile.addEventListener("contextmenu", (ev) => {
      if (!ev.target.closest(".barra")) ev.preventDefault();
    });
    tile.addEventListener("pointerdown", (ev) => {
      if (ev.button !== 2 || ev.target.closest(".barra")) return;
      const pt = coord(ev);
      if (!pt) return;
      desenhando = true;
      ultPt = { x: ev.clientX, y: ev.clientY };
      ultimoEnvio = performance.now();
      enviar({ t: "ping_tela", emissor, x: pt.x, y: pt.y, traco: false, inicio: true });
    });
    tile.addEventListener("pointermove", (ev) => {
      if (!desenhando || !(ev.buttons & 2)) { desenhando = false; return; }
      const agora = performance.now();
      if (agora - ultimoEnvio < 32) return;
      if (ultPt && Math.hypot(ev.clientX - ultPt.x, ev.clientY - ultPt.y) < 4) return;
      const pt = coord(ev);
      if (!pt) return;
      ultPt = { x: ev.clientX, y: ev.clientY };
      ultimoEnvio = agora;
      enviar({ t: "ping_tela", emissor, x: pt.x, y: pt.y, traco: true, inicio: false });
    });
    const pararDesenho = () => { desenhando = false; ultPt = null; };
    tile.addEventListener("pointerup", pararDesenho);
    tile.addEventListener("pointercancel", pararDesenho);

    bMudo.addEventListener("click", () => somDaTela(t, { mudo: !t.mudo }));
    vol.addEventListener("input", () => somDaTela(t, { volume: Number(vol.value) / 100, mudo: false }));
    bSolo.addEventListener("click", () => {
      for (const o of est.telas.values()) somDaTela(o, { mudo: o !== t });
    });
    bDest.addEventListener("click", () => {
      est.destaque = est.destaque === emissor ? null : emissor;
      transicao(arrumarGrade);
    });
    bCheia.addEventListener("click", () => {
      if (document.fullscreenElement) document.exitFullscreen().catch(() => {});
      else (tile.requestFullscreen || tile.webkitRequestFullscreen)?.call(tile);
    });
    video.addEventListener("dblclick", () => bCheia.click());
    bX.addEventListener("click", () => fecharTela(emissor, true));
    let esconder = 0;
    tile.addEventListener("pointerdown", () => {
      tile.classList.add("mostrar");
      clearTimeout(esconder);
      esconder = setTimeout(() => tile.classList.remove("mostrar"), 3000);
    });

    est.telas.set(emissor, t);
    transicao(() => {
      $("grade").append(tile);
      desenharVazio();
      arrumarGrade();
    });
    desenharMenu();
    talvezOfertar(t);
  }

  function botao(classe, rotulo, icone, titulo) {
    const b = el("button", classe);
    b.type = "button";
    b.setAttribute("aria-label", rotulo);
    b.title = titulo || rotulo;
    b.innerHTML = icone;
    return b;
  }

  function fecharTela(emissor, pelaPessoa) {
    const t = est.telas.get(emissor);
    if (!t) return;
    if (pelaPessoa) est.fechadas.add(emissor);
    fecharPc(t);
    limparTimer(t, "refazer");
    est.telas.delete(emissor);
    if (est.destaque === emissor) est.destaque = null;
    t.video.srcObject = null;
    t.mic.srcObject = null;
    if (t.rafTracos) { cancelAnimationFrame(t.rafTracos); t.rafTracos = 0; }
    if (t.vu) { cancelAnimationFrame(t.vu.pedido); try { t.vu.fonte.disconnect(); } catch (_) {} t.vu = null; }
    t.el.classList.add("sai");
    setTimeout(() => {
      t.el.remove();
      desenharVazio();
      arrumarGrade();
    }, 180);
    desenharMenu();
    mostrarMeu();
  }

  function somDaTela(t, { mudo, volume }) {
    if (mudo !== undefined) t.mudo = mudo;
    if (volume !== undefined) t.volume = volume;
    t.video.muted = t.mic.muted = t.mudo;
    t.video.volume = t.mic.volume = t.volume;
    t.bMudo.setAttribute("aria-pressed", String(t.mudo));
    t.bMudo.setAttribute("aria-label", t.mudo ? "Ligar o som" : "Silenciar");
    t.bMudo.innerHTML = t.mudo ? ICONE.mudo : ICONE.som;
    t.vol.value = String(Math.round(t.volume * 100));
    if (!t.mudo) {
      t.video.play().catch(() => {});
      t.mic.play().catch(() => {});
    }
  }

  // ---------- WebRTC ----------
  /** Para quem mandar a oferta, pela rota até este emissor. */
  function alvoDaRota(emissor) {
    const r = est.rotas.has(emissor) ? est.rotas.get(emissor) : est.noAr.size <= 1 ? est.rotaAntiga : null;
    if (r === "repasse") return null;
    if (r && typeof r === "object" && r.arvore) return r.arvore.pai;
    return emissor; // direto, ou rota ainda desconhecida
  }

  function talvezOfertar(t) {
    if (t.pc || !est.ws || est.ws.readyState !== WebSocket.OPEN || est.eu === null) return;
    if (!est.noAr.has(t.emissor) || est.telas.get(t.emissor) !== t) return;
    ofertar(t, alvoDaRota(t.emissor)).catch((e) => {
      console.warn("oferta falhou", e);
      refazer(t, "a oferta falhou", 2000);
    });
  }

  function espera(t, texto) {
    t.textoEspera.textContent = texto;
    t.el.classList.add("parado");
    t.med.textContent = texto.toLowerCase();
  }

  async function ofertar(t, alvo) {
    t.alvo = alvo;
    t.pendentes = [];
    t.remotos = [];
    t.anterior = {};
    t.ultimoBytes = 0;
    t.conectadoEm = 0;
    t.ultimoProgresso = performance.now();
    espera(t, "Conectando…");

    const pc = new RTCPeerConnection({
      iceServers: est.stun.length ? [{ urls: est.stun }] : [],
      bundlePolicy: "max-bundle",
      rtcpMuxPolicy: "require",
    });
    t.pc = pc;
    let ofertaEnviada = false;

    pc.addTransceiver("video", { direction: "recvonly" });
    pc.addTransceiver("audio", { direction: "recvonly" }); // som dos programas
    pc.addTransceiver("audio", { direction: "recvonly" }); // microfone (se houver)

    const tela = new MediaStream();
    let audios = 0;
    pc.ontrack = (e) => {
      // Menor atraso possível no tocador (Chrome).
      try { if ("jitterBufferTarget" in e.receiver) e.receiver.jitterBufferTarget = 0; } catch (_) {}
      try { if ("playoutDelayHint" in e.receiver) e.receiver.playoutDelayHint = 0; } catch (_) {}
      if (e.track.kind === "video" || audios++ === 0) {
        tela.addTrack(e.track);
        if (t.video.srcObject !== tela) t.video.srcObject = tela;
        if (e.track.kind === "audio") ligarVu(t, e.track);
        tocar(t);
      } else {
        t.mic.srcObject = new MediaStream([e.track]);
        t.mic.play().catch(() => {});
      }
    };
    pc.onicecandidate = (e) => {
      if (!e.candidate || !e.candidate.candidate) return;
      const c = { t: "candidato", para: alvo, candidato: e.candidate.candidate };
      if (ofertaEnviada) enviar(c); else t.pendentes.push(c);
    };
    pc.onconnectionstatechange = () => {
      if (t.pc !== pc) return;
      const s = pc.connectionState;
      if (s === "connected") {
        t.conectadoEm = performance.now();
        t.conectada = true;
        limparTimer(t, "resposta");
        t.ctl.hidden = false;
        estado("ao vivo", "ok");
        window.BifrostParticulas?.assistindo(true);
        mostrarMeu();
      } else if (s === "failed") {
        refazer(t, "a conexão de mídia falhou");
      } else if (s === "disconnected") {
        t.med.textContent = "instável…";
        limparTimer(t, "desconectado");
        t.timers.desconectado = setTimeout(() => {
          if (t.pc === pc && pc.connectionState !== "connected") refazer(t, "a conexão de mídia caiu");
        }, 5000);
      }
    };
    t.video.onplaying = () => { t.el.classList.remove("parado"); };

    const oferta = await pc.createOffer();
    // Sem stereo=1 no SDP de quem recebe, o Chrome mistura o Opus para mono.
    oferta.sdp = oferta.sdp.replace(/useinbandfec=1/g, "useinbandfec=1;stereo=1;sprop-stereo=1");
    await pc.setLocalDescription(oferta);
    if (t.pc !== pc) return;
    enviar({ t: "sdp", para: alvo, sdp: pc.localDescription.sdp });
    ofertaEnviada = true;
    for (const c of t.pendentes) enviar(c);
    t.pendentes = [];

    limparTimer(t, "resposta");
    t.timers.resposta = setTimeout(() => {
      if (t.pc === pc && !pc.remoteDescription) refazer(t, "quem transmite não respondeu");
    }, RESPOSTA_MS);
    limparTimer(t, "estatisticas");
    t.timers.estatisticas = setInterval(() => estatisticas(t), 1000);
  }

  async function respostaRecebida(t, sdp) {
    const pc = t.pc;
    if (!pc || pc.signalingState !== "have-local-offer") return;
    try {
      await pc.setRemoteDescription({ type: "answer", sdp });
      for (const c of t.remotos) await adicionarCandidato(pc, c);
      t.remotos = [];
    } catch (e) {
      console.warn("answer inválido", e);
      refazer(t, "resposta inválida");
    }
  }

  function candidatoRemoto(t, c) {
    if (typeof c !== "string" || c.length > 512) return;
    const pc = t.pc;
    if (!pc.remoteDescription) t.remotos.push(c);
    else adicionarCandidato(pc, c);
  }

  async function adicionarCandidato(pc, c) {
    try {
      await pc.addIceCandidate({ candidate: c.replace(/^a=/, ""), sdpMLineIndex: 0 });
    } catch (e) {
      console.debug("candidato ignorado", e);
    }
  }

  function fecharPc(t) {
    limparTimer(t, "resposta");
    limparTimer(t, "estatisticas");
    limparTimer(t, "desconectado");
    if (t.pc) {
      const pc = t.pc;
      t.pc = null;
      pc.ontrack = pc.onicecandidate = pc.onconnectionstatechange = null;
      pc.close();
    }
    t.alvo = undefined;
    t.conectada = false;
    if (![...est.telas.values()].some((o) => o !== t && o.conectada)) {
      window.BifrostParticulas?.assistindo(false);
    }
  }

  function refazer(t, motivo, ms) {
    fecharPc(t);
    espera(t, `${motivo[0].toUpperCase()}${motivo.slice(1)}. Tentando de novo…`);
    limparTimer(t, "refazer");
    t.timers.refazer = setTimeout(() => talvezOfertar(t), ms || 1500);
    mostrarMeu();
  }

  // ---------- Som e VU ----------
  function tocar(t) {
    const p = t.video.play();
    if (p && p.catch) {
      p.catch(() => {
        // Sem gesto da pessoa o navegador só deixa tocar mudo.
        t.video.muted = true;
        t.video.play().catch(() => {});
        somDaTela(t, { mudo: true });
        aviso("O navegador começou sem som. Clique no alto-falante da tela para ouvir.");
      });
    }
  }

  function ligarVu(t, faixa) {
    if (!est.som || t.vu) return;
    try {
      const fonte = est.som.createMediaStreamSource(new MediaStream([faixa]));
      const an = est.som.createAnalyser();
      an.fftSize = 512;
      fonte.connect(an);
      const dados = new Float32Array(an.fftSize);
      t.vu = { fonte, an, pedido: 0 };
      let ultimo = 0;
      const passo = (agora) => {
        if (!t.vu) return;
        t.vu.pedido = requestAnimationFrame(passo);
        if (agora - ultimo < 50) return; // 20 Hz basta para o VU
        ultimo = agora;
        an.getFloatTimeDomainData(dados);
        let pico = 0;
        for (let i = 0; i < dados.length; i++) pico = Math.max(pico, Math.abs(dados[i]));
        const n = t.mudo ? 0 : Math.min(1, pico * t.volume);
        t.vuI.style.transform = `scaleY(${n.toFixed(3)})`;
      };
      t.vu.pedido = requestAnimationFrame(passo);
    } catch (e) {
      console.debug("VU indisponível", e);
    }
  }

  // ---------- Estatísticas ----------
  async function estatisticas(t) {
    const pc = t.pc;
    if (!pc) return;
    let s;
    try { s = await pc.getStats(); } catch (_) { return; }
    if (t.pc !== pc) return;
    const porId = {};
    s.forEach((r) => { porId[r.id] = r; });
    let rtt = null, bytes = 0, kbpsTotal = 0, perdidos = 0, recebidos = 0, quadros = null, fps = 0, via = "";
    s.forEach((r) => {
      if (r.type === "candidate-pair" && r.state === "succeeded" && (r.nominated || r.selected) && r.currentRoundTripTime !== undefined) {
        rtt = r.currentRoundTripTime * 1000;
        const remoto = porId[r.remoteCandidateId];
        if (remoto) via = remoto.candidateType === "host" ? "rede local" : remoto.candidateType === "relay" ? "relay" : "P2P";
      }
      if (r.type !== "inbound-rtp") return;
      bytes += r.bytesReceived || 0;
      perdidos += r.packetsLost || 0;
      recebidos += r.packetsReceived || 0;
      const ant = t.anterior[r.id];
      const dt = ant ? (r.timestamp - ant.timestamp) / 1000 : 0;
      kbpsTotal += ant && dt > 0 ? ((r.bytesReceived - ant.bytesReceived) * 8) / dt / 1000 : 0;
      if (r.kind === "video") {
        quadros = r.framesDecoded || 0;
        fps = r.framesPerSecond || 0;
        if (r.frameHeight) t.altura = r.frameHeight;
      }
      t.anterior[r.id] = r;
    });
    t.el.dataset.quadros = String(quadros || 0);
    const agora = performance.now();
    if (bytes > t.ultimoBytes) {
      t.ultimoBytes = bytes;
      t.ultimoProgresso = agora;
    } else if (pc.connectionState === "connected" && agora - t.ultimoProgresso > TRAVADO_MS) {
      refazer(t, "o vídeo parou de chegar");
      return;
    }
    // Conectado e sem quadro decodificado: pede quadro-chave a ESTE emissor.
    if (pc.connectionState === "connected" && t.conectadoEm && !quadros &&
        agora - t.conectadoEm > SEM_QUADRO_MS && agora - t.pediuChaveEm > SEM_QUADRO_MS) {
      t.pediuChaveEm = agora;
      enviar({ t: "pedir_chave_de", emissor: t.emissor });
    }
    const perda = recebidos + perdidos > 0 ? (100 * perdidos) / (recebidos + perdidos) : 0;
    t.resumo = { kbps: kbpsTotal, rtt, perda };
    if (pc.connectionState === "connected") {
      const partes = [`${Math.round(fps)} fps`, mbps(kbpsTotal)];
      if (rtt !== null) partes.push(`${Math.round(rtt)} ms`);
      if (perda >= 0.5) partes.push(`${perda.toFixed(1)} % perda`);
      partes.push(via ? `UDP · ${via}` : "UDP");
      t.med.textContent = partes.join(" · ");
    }
    const botaoMenu = document.querySelector(`.fonte[data-emissor="${t.emissor}"] small`);
    if (botaoMenu && t.altura) botaoMenu.textContent = `${t.altura}p`;
  }

  function estatisticaServidor() {
    const abertas = [...est.telas.values()].filter((t) => t.pc && t.pc.connectionState === "connected");
    if (!abertas.length) return;
    const r = abertas.reduce((a, t) => ({
      kbps: a.kbps + t.resumo.kbps,
      rtt: Math.max(a.rtt, t.resumo.rtt || 0),
      perda: Math.max(a.perda, t.resumo.perda),
    }), { kbps: 0, rtt: 0, perda: 0 });
    enviar({
      t: "estatistica",
      perda_pct: Math.round(r.perda * 10) / 10,
      rtt_ms: Math.round(r.rtt),
      recebido_kbps: Math.round(r.kbps),
    });
  }

  // ---------- Início ----------
  function entrar(e) {
    if (e) e.preventDefault();
    erroEntrada("");
    const nome = $("campo-nome").value.replace(/[\u0000-\u001f\u007f]/g, "").trim().slice(0, 40);
    if (!nome) { erroEntrada("Digite o seu nome."); $("campo-nome").focus(); return; }
    if (!est.convite || !$("bloco-convite").hidden) {
      const lido = lerConviteDigitado($("campo-convite").value);
      if (!lido || !lido.sala) { erroEntrada("Convite inválido. Cole o link ou o convite que você recebeu."); return; }
      est.convite = lido.convite;
      est.sala = lido.sala;
      try { sessionStorage.setItem("bifrost.convite." + est.sala, est.convite); } catch (_) {}
      if (location.pathname !== "/sala/" + est.sala) history.replaceState(null, "", "/sala/" + est.sala);
    }
    est.nome = nome;
    try { localStorage.setItem("bifrost.nome", nome); } catch (_) {}
    est.parado = false;
    est.tentativas = 0;
    $("botao-entrar").disabled = true;
    $("tela-entrada").hidden = true;
    $("tela-sala").hidden = false;
    // O clique em "Entrar" é o gesto que libera o som (e o VU).
    try { est.som = est.som || new AudioContext(); est.som.resume().catch(() => {}); } catch (_) { est.som = null; }
    desenharMenu();
    conectar();
  }

  function iniciar() {
    const { sala, convite, emissor, nomeLink, soWeb } = lerDoEndereco();
    est.sala = sala;
    est.convite = convite;
    if (convite && sala) {
      $("bloco-convite").hidden = true;
      $("entrada-sala").textContent = "Você foi convidado. Digite o seu nome para assistir.";
      const linkCompleto = `${location.origin}/sala/${sala}#c=${convite}${emissor ? `&e=${emissor}` : ""}`;
      const linkApp = `bifrost://entrar?url=${encodeURIComponent(linkCompleto)}`;
      const blocoApp = $("abrir-app-bloco");
      const btnApp = $("botao-abrir-app");
      if (blocoApp && btnApp) {
        btnApp.href = linkApp;
        blocoApp.hidden = false;
      }
      if (!nomeLink && !soWeb) {
        const chave = `bifrost.abriu_app.${sala}.${convite.slice(-8)}`;
        let jaTentou = false;
        try { jaTentou = Boolean(sessionStorage.getItem(chave)); } catch (_) {}
        if (!jaTentou) {
          try { sessionStorage.setItem(chave, "1"); } catch (_) {}
          setTimeout(() => { location.href = linkApp; }, 120);
        }
      }
    }
    try { $("campo-nome").value = localStorage.getItem("bifrost.nome") || ""; } catch (_) {}
    $("form-entrada").addEventListener("submit", entrar);
    $("aviso").addEventListener("click", () => aviso(null));
    for (const b of document.querySelectorAll("button.titulo")) {
      b.addEventListener("click", () => {
        const s = b.closest(".secao");
        s.classList.toggle("recolhida");
        b.setAttribute("aria-expanded", String(!s.classList.contains("recolhida")));
      });
    }
    $("botao-convidar").addEventListener("click", async () => {
      const link = `${location.origin}/sala/${est.sala}#c=${est.convite}`;
      try {
        await navigator.clipboard.writeText(link);
        aviso("Link copiado.");
      } catch (_) {
        aviso("Não deu para copiar o link sozinho; copie da barra de endereço.");
      }
    });
    $("botao-trocar").addEventListener("click", () => {
      parar("");
      est.convite = null;
      $("campo-convite").value = "";
      history.replaceState(null, "", "/");
      $("campo-convite").focus();
    });
    addEventListener("resize", arrumarGrade, { passive: true });
    window.addEventListener("pagehide", () => enviar({ t: "sair" }));
    // `#c=...&n=Nome` entra direto (link pronto, ex.: telão).
    if (convite && sala && nomeLink) {
      $("campo-nome").value = nomeLink.slice(0, 40);
      entrar();
      return;
    }
    (convite ? $("campo-nome") : $("campo-convite")).focus();
  }

  iniciar();
})();
