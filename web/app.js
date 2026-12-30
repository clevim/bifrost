// Página de quem assiste: entra na sala pelo WebSocket do bifrost-server, faz a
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
  const RECUSAS_DEFINITIVAS = ["convite inválido", "sala encerrada", "sala inválida", "login necessário"];

  // ---------- Estado ----------
  const est = {
    sala: null,
    convite: null,
    nome: "",
    ws: null,
    eu: null,
    stun: [],
    emissor: null,          // { id, nome }
    rota: null,             // rota que o servidor deu
    pessoas: new Map(),     // id -> { nome, papel }
    pc: null,
    alvo: undefined,        // PeerId do outro lado (null = repasse)
    candidatosPendentes: [],   // nossos, antes da oferta sair
    remotosPendentes: [],      // do outro lado, antes do answer
    tentativas: 0,
    parado: false,
    timers: {},
    anterior: {},
    ultimoBytes: 0,
    ultimoProgresso: 0,
    conectadoEm: 0,
    pediuChaveEm: 0,
    resumo: { kbps: 0, rtt: null, perda: 0 },
    motivo: null,           // por que a última conexão caiu (para o aviso)
  };

  // ---------- Interface ----------
  function estado(texto, tipo) {
    const e = $("estado");
    e.textContent = texto;
    e.dataset.tipo = tipo || "neutro";
  }
  function aviso(texto) {
    const a = $("aviso");
    if (texto) {
      $("aviso-texto").textContent = texto;
      a.classList.remove("some");
    } else {
      a.classList.add("some");
    }
  }
  function erroEntrada(texto) {
    const e = $("erro-entrada");
    e.textContent = texto || "";
    e.hidden = !texto;
  }
  function mostrarPublico() {
    let n = 0;
    for (const p of est.pessoas.values()) if (p.papel === "espectador") n++;
    if (est.eu !== null) n++; // eu
    const el = $("publico");
    el.hidden = est.eu === null;
    el.textContent = n === 1 ? "1 assistindo" : `${n} assistindo`;
    $("titulo-transmissao").textContent = est.emissor ? `Transmissão de ${est.emissor.nome}` : "";
  }

  const linhasEstat = {};
  function estat(chave, valor) {
    let dd = linhasEstat[chave];
    if (!dd) {
      const div = document.createElement("div");
      const dt = document.createElement("dt");
      dd = document.createElement("dd");
      dt.textContent = chave;
      div.append(dt, dd);
      $("lista-estatisticas").append(div);
      linhasEstat[chave] = dd;
    }
    dd.textContent = valor;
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
    let convite = conviteValido(doHash) ? doHash : conviteValido(daBusca) ? daBusca : null;
    let sala = salaCaminho || (convite ? salaDoConvite(convite) : null);
    if (convite && sala) {
      // Tira o convite da barra de endereço (e do histórico); guarda só nesta aba.
      try { sessionStorage.setItem("bifrost.convite." + sala, convite); } catch (_) {}
      history.replaceState(null, "", "/sala/" + sala);
    } else if (sala) {
      try { convite = sessionStorage.getItem("bifrost.convite." + sala); } catch (_) {}
      if (!conviteValido(convite)) convite = null;
    }
    return { sala, convite };
  }

  // ---------- WebSocket ----------
  function enviar(m) {
    if (est.ws && est.ws.readyState === WebSocket.OPEN) est.ws.send(JSON.stringify(m));
  }

  function limparTimer(nome) {
    if (est.timers[nome]) {
      clearTimeout(est.timers[nome]);
      clearInterval(est.timers[nome]);
      est.timers[nome] = 0;
    }
  }

  function conectar() {
    if (est.parado) return;
    limparTimer("reconectar");
    estado(est.tentativas ? "reconectando…" : "conectando…", "alerta");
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
      limparTimer("ping");
      limparTimer("estatServidor");
      fecharPc();
      est.eu = null;
      est.emissor = null;
      est.rota = null;
      est.pessoas.clear();
      mostrarPublico();
      const motivo = est.motivo || ev.reason || "conexão caiu";
      est.motivo = null;
      if (!est.parado) agendarReconexao(motivo);
    };
  }

  function agendarReconexao(motivo) {
    est.tentativas++;
    const espera = Math.min(1000 * 2 ** Math.min(est.tentativas - 1, 4), ESPERA_MAX_MS);
    estado("sem conexão", "erro");
    aviso(`${motivo}. Tentando de novo em ${Math.round(espera / 1000)} s…`);
    est.timers.reconectar = setTimeout(conectar, espera);
  }

  function parar(motivo) {
    est.parado = true;
    limparTimer("reconectar");
    fecharPc();
    if (est.ws) { const w = est.ws; est.ws = null; w.close(1000); }
    estado("fora da sala", "erro");
    // Volta para a entrada mostrando o motivo.
    $("tela-palco").hidden = true;
    $("tela-entrada").hidden = false;
    $("bloco-convite").hidden = false;
    $("botao-entrar").disabled = false;
    erroEntrada(motivo);
  }

  function tratar(m) {
    switch (m.t) {
      case "bemvindo":
        est.eu = m.voce;
        est.stun = Array.isArray(m.stun) ? m.stun.filter((s) => typeof s === "string" && s.startsWith("stun:")) : [];
        est.tentativas = 0;
        estado("na sala", "neutro");
        aviso("Esperando quem transmite…");
        mostrarPublico();
        limparTimer("ping");
        est.timers.ping = setInterval(() => enviar({ t: "ping" }), PING_MS);
        limparTimer("estatServidor");
        est.timers.estatServidor = setInterval(estatisticaServidor, ESTATISTICA_MS);
        break;
      case "recusado": {
        const motivo = String(m.motivo || "recusado");
        if (est.eu === null) {
          if (RECUSAS_DEFINITIVAS.includes(motivo)) parar(`Não deu para entrar: ${motivo}.`);
          else est.motivo = `Não deu para entrar (${motivo})`; // ex.: sala cheia; o Close vem e reconecta
        } else {
          // Já na sala (ex.: repasse indisponível): refaz a oferta mais tarde.
          aviso(`Aviso do servidor: ${motivo}`);
          fecharPc();
          setTimeout(talvezOfertar, 3000);
        }
        break;
      }
      case "entrou":
        est.pessoas.set(m.quem, { nome: String(m.nome || ""), papel: m.papel });
        if (m.papel === "emissor") {
          est.emissor = { id: m.quem, nome: String(m.nome || "") };
          talvezOfertar();
        }
        mostrarPublico();
        break;
      case "saiu":
        est.pessoas.delete(m.quem);
        if (est.emissor && est.emissor.id === m.quem) {
          est.emissor = null;
          fecharPc();
          estado("na sala", "neutro");
          aviso("Quem transmite saiu. Esperando voltar…");
        } else if (est.alvo === m.quem) {
          fecharPc();
          talvezOfertar();
        }
        mostrarPublico();
        break;
      case "rota":
        est.rota = m.rota;
        fecharPc();
        talvezOfertar();
        break;
      case "sdp":
        if (est.pc && m.de === est.alvo) respostaRecebida(m.sdp);
        break;
      case "candidato":
        if (est.pc && m.de === est.alvo) candidatoRemoto(m.candidato);
        break;
      case "filhos":
      case "pong":
      default:
        break;
    }
  }

  // ---------- WebRTC ----------
  /** Para quem mandar a oferta, pela rota que o servidor deu. */
  function alvoDaRota() {
    const r = est.rota;
    if (r === "direto") return est.emissor ? est.emissor.id : undefined;
    if (r === "repasse") return null;
    if (r && typeof r === "object" && r.arvore) return r.arvore.pai;
    return undefined; // sem rota ainda, ou reserva (não implementada)
  }

  function talvezOfertar() {
    if (est.pc || !est.ws || est.ws.readyState !== WebSocket.OPEN || est.eu === null) return;
    if (!est.emissor) { aviso("Esperando quem transmite…"); return; }
    if (est.rota === "reserva") { aviso("Rota de reserva ainda não disponível nesta página."); return; }
    const alvo = alvoDaRota();
    if (alvo === undefined) return;
    ofertar(alvo).catch((e) => {
      console.warn("oferta falhou", e);
      fecharPc();
      setTimeout(talvezOfertar, 2000);
    });
  }

  async function ofertar(alvo) {
    est.alvo = alvo;
    est.candidatosPendentes = [];
    est.remotosPendentes = [];
    est.anterior = {};
    est.ultimoBytes = 0;
    est.conectadoEm = 0;
    est.ultimoProgresso = performance.now();
    estado("conectando mídia…", "alerta");
    aviso("Conectando ao vídeo…");

    const pc = new RTCPeerConnection({
      iceServers: est.stun.length ? [{ urls: est.stun }] : [],
      bundlePolicy: "max-bundle",
      rtcpMuxPolicy: "require",
    });
    est.pc = pc;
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
        if ($("video").srcObject !== tela) $("video").srcObject = tela;
        tocar();
      } else {
        $("microfone").srcObject = new MediaStream([e.track]);
      }
    };
    pc.onicecandidate = (e) => {
      if (!e.candidate || !e.candidate.candidate) return;
      const c = { t: "candidato", para: alvo, candidato: e.candidate.candidate };
      if (ofertaEnviada) enviar(c); else est.candidatosPendentes.push(c);
    };
    pc.onconnectionstatechange = () => {
      if (est.pc !== pc) return;
      const s = pc.connectionState;
      if (s === "connected") {
        est.conectadoEm = performance.now();
        estado("ao vivo", "ok");
        aviso(null);
        limparTimer("resposta");
        window.BifrostParticulas?.assistindo(true);
      } else if (s === "failed") {
        refazer("a conexão de mídia falhou");
      } else if (s === "disconnected") {
        estado("instável", "alerta");
        limparTimer("desconectado");
        est.timers.desconectado = setTimeout(() => {
          if (est.pc === pc && pc.connectionState !== "connected") refazer("a conexão de mídia caiu");
        }, 5000);
      }
    };

    const oferta = await pc.createOffer();
    // Sem stereo=1 no SDP de quem recebe, o Chrome mistura o Opus para mono.
    oferta.sdp = oferta.sdp.replace(/useinbandfec=1/g, "useinbandfec=1;stereo=1;sprop-stereo=1");
    await pc.setLocalDescription(oferta);
    if (est.pc !== pc) return;
    enviar({ t: "sdp", para: alvo, sdp: pc.localDescription.sdp });
    ofertaEnviada = true;
    for (const c of est.candidatosPendentes) enviar(c);
    est.candidatosPendentes = [];

    limparTimer("resposta");
    est.timers.resposta = setTimeout(() => {
      if (est.pc === pc && !pc.remoteDescription) refazer("quem transmite não respondeu");
    }, RESPOSTA_MS);
    limparTimer("estatisticas");
    est.timers.estatisticas = setInterval(estatisticas, 1000);
  }

  async function respostaRecebida(sdp) {
    const pc = est.pc;
    if (!pc || pc.signalingState !== "have-local-offer") return;
    try {
      await pc.setRemoteDescription({ type: "answer", sdp });
      for (const c of est.remotosPendentes) await adicionarCandidato(pc, c);
      est.remotosPendentes = [];
    } catch (e) {
      console.warn("answer inválido", e);
      refazer("resposta inválida");
    }
  }

  function candidatoRemoto(c) {
    if (typeof c !== "string" || c.length > 512) return;
    const pc = est.pc;
    if (!pc.remoteDescription) est.remotosPendentes.push(c);
    else adicionarCandidato(pc, c);
  }

  async function adicionarCandidato(pc, c) {
    try {
      await pc.addIceCandidate({ candidate: c.replace(/^a=/, ""), sdpMLineIndex: 0 });
    } catch (e) {
      console.debug("candidato ignorado", e);
    }
  }

  function fecharPc() {
    limparTimer("resposta");
    limparTimer("estatisticas");
    limparTimer("desconectado");
    if (est.pc) {
      const pc = est.pc;
      est.pc = null;
      pc.ontrack = pc.onicecandidate = pc.onconnectionstatechange = null;
      pc.close();
    }
    est.alvo = undefined;
    window.BifrostParticulas?.assistindo(false);
  }

  let refazendo = 0;
  function refazer(motivo) {
    fecharPc();
    estado("reconectando mídia…", "alerta");
    aviso(`${motivo[0].toUpperCase()}${motivo.slice(1)}. Tentando de novo…`);
    clearTimeout(refazendo);
    refazendo = setTimeout(talvezOfertar, 1500);
  }

  // ---------- Som ----------
  function tocar() {
    const v = $("video");
    const p = v.play();
    if (p && p.catch) {
      p.then(() => atualizarSom()).catch(() => {
        // Sem gesto do usuário o navegador só deixa tocar mudo.
        v.muted = true;
        v.play().catch(() => {});
        $("botao-ativar-som").hidden = false;
        atualizarSom();
      });
    }
  }
  function atualizarSom() {
    const v = $("video");
    const mudo = v.muted || v.volume === 0;
    $("icone-som").setAttribute("d", mudo
      ? "M4 9v6h4l5 4V5L8 9H4zm12.6 3 2.7-2.7-1.4-1.4-2.7 2.7-2.7-2.7-1.4 1.4 2.7 2.7-2.7 2.7 1.4 1.4 2.7-2.7 2.7 2.7 1.4-1.4z"
      : "M4 9v6h4l5 4V5L8 9H4zm11.5 3a4.5 4.5 0 0 0-2.5-4v8a4.5 4.5 0 0 0 2.5-4zM13 3.2v2.1a7 7 0 0 1 0 13.4v2.1a9 9 0 0 0 0-17.6z");
    $("botao-som").setAttribute("aria-pressed", String(!mudo));
  }
  function definirMudo(mudo) {
    const v = $("video");
    v.muted = mudo;
    $("microfone").muted = mudo;
    if (!mudo) {
      v.play().catch(() => {});
      $("microfone").play().catch(() => {});
      $("botao-ativar-som").hidden = true;
    }
    atualizarSom();
  }

  // ---------- Estatísticas ----------
  async function estatisticas() {
    const pc = est.pc;
    if (!pc) return;
    let s;
    try { s = await pc.getStats(); } catch (_) { return; }
    if (est.pc !== pc) return;
    const porId = {};
    s.forEach((r) => { porId[r.id] = r; });
    let rtt = null, jitter = null, decod = null, bytes = 0, kbpsTotal = 0, perdidos = 0, recebidos = 0;
    let quadros = null;
    s.forEach((r) => {
      if (r.type === "candidate-pair" && r.state === "succeeded" && (r.nominated || r.selected) && r.currentRoundTripTime !== undefined) {
        rtt = r.currentRoundTripTime * 1000;
        const remoto = porId[r.remoteCandidateId];
        if (remoto) estat("caminho", remoto.candidateType === "host" ? "rede local" : remoto.candidateType === "relay" ? "relay" : "internet (P2P)");
      }
      if (r.type !== "inbound-rtp") return;
      bytes += r.bytesReceived || 0;
      perdidos += r.packetsLost || 0;
      recebidos += r.packetsReceived || 0;
      const ant = est.anterior[r.id];
      const dt = ant ? (r.timestamp - ant.timestamp) / 1000 : 0;
      const kbps = ant && dt > 0 ? ((r.bytesReceived - ant.bytesReceived) * 8) / dt / 1000 : 0;
      kbpsTotal += kbps;
      if (r.kind === "video") {
        const codec = porId[r.codecId];
        estat("vídeo", `${r.frameWidth || "?"}×${r.frameHeight || "?"} · ${Math.round(r.framesPerSecond || 0)} fps`);
        estat("codec", codec ? codec.mimeType.replace("video/", "") : "?");
        estat("taxa do vídeo", `${Math.round(kbps)} kbit/s`);
        estat("quadros perdidos", `${r.framesDropped ?? 0} · travadas ${r.freezeCount ?? 0}`);
        if (r.jitterBufferEmittedCount) jitter = (r.jitterBufferDelay / r.jitterBufferEmittedCount) * 1000;
        if (ant && r.framesDecoded > ant.framesDecoded && r.totalDecodeTime !== undefined)
          decod = ((r.totalDecodeTime - ant.totalDecodeTime) / (r.framesDecoded - ant.framesDecoded)) * 1000;
        quadros = r.framesDecoded || 0;
      }
      est.anterior[r.id] = r;
    });
    const agora = performance.now();
    if (bytes > est.ultimoBytes) {
      est.ultimoBytes = bytes;
      est.ultimoProgresso = agora;
    } else if (pc.connectionState === "connected" && agora - est.ultimoProgresso > TRAVADO_MS) {
      refazer("o vídeo parou de chegar");
      return;
    }
    // Conectado e sem quadro decodificado: pede quadro-chave (o servidor limita a taxa).
    if (pc.connectionState === "connected" && est.conectadoEm && !quadros &&
        agora - est.conectadoEm > SEM_QUADRO_MS && agora - est.pediuChaveEm > SEM_QUADRO_MS) {
      est.pediuChaveEm = agora;
      enviar({ t: "pedir_chave" });
    }
    const perdaPct = recebidos + perdidos > 0 ? (100 * perdidos) / (recebidos + perdidos) : 0;
    est.resumo = { kbps: kbpsTotal, rtt, perda: perdaPct };
    estat("recebendo", `${Math.round(kbpsTotal)} kbit/s`);
    if (rtt !== null) estat("ida e volta", `${rtt.toFixed(0)} ms`);
    estat("perda", `${perdaPct.toFixed(1)} %`);
    if (jitter !== null) estat("buffer do tocador", `${jitter.toFixed(0)} ms`);
    if (decod !== null) estat("decodificação", `${decod.toFixed(1)} ms/quadro`);
    if (rtt !== null && jitter !== null) estat("atraso de rede + tocador", `≈ ${(rtt / 2 + jitter + (decod || 0)).toFixed(0)} ms`);
  }

  function estatisticaServidor() {
    if (!est.pc || est.pc.connectionState !== "connected") return;
    const r = est.resumo;
    enviar({
      t: "estatistica",
      perda_pct: Math.round(r.perda * 10) / 10,
      rtt_ms: r.rtt === null ? 0 : Math.round(r.rtt),
      recebido_kbps: Math.round(r.kbps),
    });
  }

  // ---------- Início ----------
  function entrar(e) {
    e.preventDefault();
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
    $("tela-palco").hidden = false;
    // O clique em "Entrar" é o gesto que libera o som.
    definirMudo(false);
    aviso("Conectando…");
    conectar();
  }

  function iniciar() {
    const { sala, convite } = lerDoEndereco();
    est.sala = sala;
    est.convite = convite;
    if (convite && sala) {
      $("bloco-convite").hidden = true;
      $("entrada-sala").textContent = "Você foi convidado. Digite o seu nome para assistir.";
    }
    try { $("campo-nome").value = localStorage.getItem("bifrost.nome") || ""; } catch (_) {}
    $("form-entrada").addEventListener("submit", entrar);
    $("botao-som").addEventListener("click", () => definirMudo(!$("video").muted));
    $("botao-ativar-som").addEventListener("click", () => definirMudo(false));
    $("volume").addEventListener("input", (e) => {
      const v = Number(e.target.value);
      $("video").volume = v;
      $("microfone").volume = v;
      if (v > 0 && $("video").muted) definirMudo(false); else atualizarSom();
    });
    $("botao-info").addEventListener("click", () => {
      const painel = $("estatisticas");
      painel.hidden = !painel.hidden;
      $("botao-info").setAttribute("aria-pressed", String(!painel.hidden));
    });
    $("botao-tela").addEventListener("click", () => {
      const m = $("moldura");
      if (document.fullscreenElement) document.exitFullscreen().catch(() => {});
      else (m.requestFullscreen || m.webkitRequestFullscreen)?.call(m);
    });
    $("video").addEventListener("dblclick", () => $("botao-tela").click());
    // Toque em celular mostra os controles por alguns segundos.
    let esconder = 0;
    $("moldura").addEventListener("pointerdown", () => {
      $("moldura").classList.add("mostrar");
      clearTimeout(esconder);
      esconder = setTimeout(() => $("moldura").classList.remove("mostrar"), 3000);
    });
    window.addEventListener("pagehide", () => {
      enviar({ t: "sair" });
    });
    (convite ? $("campo-nome") : $("campo-convite")).focus();
  }

  iniciar();
})();
