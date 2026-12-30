# Referência: interface web do Bifrost v1 (frost)

Copiado do /DATA/heimdal/public do homelab (leitura, 30/12/2026). Os arquivos logo.png, logo-preto.png, favicon.png e lobby.html originais ficam em assets/ quando chegarem.

Enviei os originais de `logo.png`, `logo-preto.png`, `favicon.png` e `lobby.html` como arquivos anexos. Nada foi alterado.

**Não colei os PNG em base64.** São cerca de 150 mil caracteres que eu teria de redigitar, e um só erro corromperia a imagem. Use os anexos, ou rode no homelab `base64 -w0 <arquivo>` e confira o hash abaixo. O `lobby.html` anexo tem o CSS e a interface completos; abaixo vão as partes principais.

## 1. Arquivos de `/DATA/heimdal/public`

| Arquivo | Bytes |
|---|---:|
| `audio-worklet.js` | 7.889 |
| `companion-chrome.zip` | 25.501 |
| `companion.xpi` | 26.752 |
| `comum.js` | 6.579 |
| `enviar.js` | 25.362 |
| `favicon.png` | 11.567 |
| `lobby.html` | 73.511 |
| `logo-preto.png` | 43.759 |
| `logo.png` | 58.913 |
| `probe.html` | 5.688 |
| `rtc.js` | 16.727 |
| `teste.html` | 2.600 |
| `tocar.js` | 9.665 |
| `vendor/livekit-client-2.23.0.umd.js` | 610.302 |
| `vendor/livekit-client.LICENSE` | 10.142 |

## 2. Logos e ícones

| Arquivo | Tamanho | Uso | SHA-256 |
|---|---|---|---|
| `logo.png` | 360×241 RGBA | cabeçalho, 24 px de altura | `7f3f00beb346292bd832caab705dc27c045c00d19b444c42d3e1812d674c6d32` |
| `logo-preto.png` | 360×241 RGBA | o `lobby.html` não o usa | `09ee65a6b6ed835a202083a5c363ea292c57f9264a1b60d459b8a14c84ff5050` |
| `favicon.png` | 128×128 RGBA | ícone da aba | `b6680f057ddbafdf0c461f0278ed872e55fcf92be1ba213d9b9236e7fbe500cc` |

Não há arquivos SVG nem ICO. Os ícones da interface são SVG inline:

```js
const ICONE = {
  som: '<svg class="i" viewBox="0 0 24 24" aria-hidden="true"><path d="M11 4.7a.7.7 0 0 0-1.2-.5L6.4 7.6a1.4 1.4 0 0 1-1 .4H3a1 1 0 0 0-1 1v6a1 1 0 0 0 1 1h2.4a1.4 1.4 0 0 1 1 .4l3.4 3.4a.7.7 0 0 0 1.2-.5z"/><path d="M16 9a5 5 0 0 1 0 6"/><path d="M19.4 18.4a9 9 0 0 0 0-12.8"/></svg>',
  mudo: '<svg class="i" viewBox="0 0 24 24" aria-hidden="true"><path d="M11 4.7a.7.7 0 0 0-1.2-.5L6.4 7.6a1.4 1.4 0 0 1-1 .4H3a1 1 0 0 0-1 1v6a1 1 0 0 0 1 1h2.4a1.4 1.4 0 0 1 1 .4l3.4 3.4a.7.7 0 0 0 1.2-.5z"/><path d="m22 9-6 6m0-6 6 6"/></svg>',
  cheia: '<svg class="i" viewBox="0 0 24 24" aria-hidden="true"><path d="M8 3H5a2 2 0 0 0-2 2v3m18 0V5a2 2 0 0 0-2-2h-3M3 16v3a2 2 0 0 0 2 2h3m8 0h3a2 2 0 0 0 2-2v-3"/></svg>',
  x: '<svg class="i" viewBox="0 0 24 24" aria-hidden="true"><path d="M18 6 6 18M6 6l12 12"/></svg>',
  destaque: '<svg class="i" viewBox="0 0 24 24" aria-hidden="true"><rect x="3" y="4" width="18" height="16" rx="2"/><path d="M15 4v16"/></svg>',
  solo: '<svg class="i" viewBox="0 0 24 24" aria-hidden="true"><path d="M3 14h3a2 2 0 0 1 2 2v3a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-7a9 9 0 0 1 18 0v7a2 2 0 0 1-2 2h-1a2 2 0 0 1-2-2v-3a2 2 0 0 1 2-2h3"/></svg>',
  tela: '<svg class="i" viewBox="0 0 24 24" aria-hidden="true"><path d="M13 3H4a2 2 0 0 0-2 2v10a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-3M8 21h8m-4-4v4M17 8l5-5m-5 0h5v5"/></svg>',
  parar: '<svg class="i" viewBox="0 0 24 24" aria-hidden="true"><rect x="6" y="6" width="12" height="12" rx="2.5"/></svg>',
  arquivo: '<svg class="i" viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="10"/><path d="m10 8.5 5.5 3.5-5.5 3.5z"/></svg>',
  cam: '<svg class="i" viewBox="0 0 24 24" aria-hidden="true"><path d="m16 13 5.2 3.5a.5.5 0 0 0 .8-.4V7.9a.5.5 0 0 0-.8-.4L16 11"/><rect x="2" y="6" width="14" height="12" rx="2"/></svg>',
  lapis: '<svg class="i" viewBox="0 0 24 24" aria-hidden="true"><path d="M21.2 6.8a2.8 2.8 0 0 0-4-4L3.8 16.2a2 2 0 0 0-.5.8l-1.3 4.4a.5.5 0 0 0 .6.6l4.4-1.3a2 2 0 0 0 .8-.5z"/></svg>',
  peca: '<svg class="i" viewBox="0 0 24 24" aria-hidden="true"><path d="M15.4 4.4a1 1 0 0 0 1.7-.5 2.5 2.5 0 1 1 3 3 1 1 0 0 0-.5 1.7l1.7 1.7a2.4 2.4 0 0 1 0 3.4l-1.7 1.7a1 1 0 0 1-1.7-.5 2.5 2.5 0 1 0-3 3 1 1 0 0 1 .5 1.7l-1.7 1.7a2.4 2.4 0 0 1-3.4 0l-1.7-1.7a1 1 0 0 0-1.7.5 2.5 2.5 0 1 1-3-3 1 1 0 0 0 .5-1.7l-1.7-1.7a2.4 2.4 0 0 1 0-3.4l1.7-1.7a1 1 0 0 1 1.7.5 2.5 2.5 0 1 0 3-3 1 1 0 0 1-.5-1.7l1.7-1.7a2.4 2.4 0 0 1 3.4 0z"/></svg>',
};
/* botão Convidar (elo), só no HTML */
<path d="M10 13a5 5 0 0 0 7.54.54l3-3a5 5 0 0 0-7.07-7.07l-1.72 1.71"/><path d="M14 11a5 5 0 0 0-7.54-.54l-3 3a5 5 0 0 0 7.07 7.07l1.71-1.71"/>
```

## 3. Visual

### Variáveis, cores e fontes
```html
<link rel="preconnect" href="https://fonts.googleapis.com">
<link rel="preconnect" href="https://fonts.gstatic.com" crossorigin>
<link href="https://fonts.googleapis.com/css2?family=Instrument+Sans:wght@400;500;600;700&display=swap" rel="stylesheet">
```
```css
/* O espectro e o unico enfeite, e significa uma coisa so: AO VIVO. */
:root{
 --ceu:#121829; --chao:#0d1220; --sup:#1a2236; --sup2:#222b42; --linha:#29324a;
 --geada:#e2e8f3; --apagado:#8b97ae; --foco:#5ec4ff; --alerta:#ffc56b; --erro:#ff7a7a;
 --espectro:linear-gradient(90deg,#ff7a7a,#ffc56b 25%,#7fe0a0 50%,#5ec4ff 75%,#a68bff);
 --r:10px;
 --sai:cubic-bezier(.16,1,.3,1);
}
body{background:var(--ceu);color:var(--geada);display:flex;flex-direction:column;overflow:hidden;
     font:15px/1.5 "Instrument Sans",system-ui,sans-serif;-webkit-font-smoothing:antialiased}
/* fora do :root: hover de borda #3a4562, item selecionado #18283f, ok #7fe0a0,
   aviso #2c2416, texto das medidas #c5cdda */
```
```js
const CORES = ['#ff7a7a', '#ffc56b', '#7fe0a0', '#5ec4ff', '#a68bff'];
const cor = id => CORES[[...String(id)].reduce((a, c) => a + c.charCodeAt(0), 0) % CORES.length];
```
`teste.html` e `probe.html` são páginas de diagnóstico, com paleta própria (fundo `#0f1115`, texto `#e6e9ef`).

### Estrutura das telas
É **uma página só**. Não há tela separada de lobby e sala: o código da sala vem do `#` da URL ou de um `prompt()` nativo ("Código da sala (quem usar o mesmo código entra na mesma sala):"). O nome também vem de um `prompt()` ("Seu nome:").

```
header:  [logo] Bifröst .................... #meu (resolução · Mbps · N assistindo · via · problema)
#aviso   (faixa amarela, some em 8 s ou no clique)
aside 300px                          | puxador | main#grade
  "Sua tela"  [fora do ar / no ar]
     (no ar: VU, status do som, [Silenciar], seletor de aba/app, dica)
     [ Compartilhar minha tela ]  → no ar: [ Parar de compartilhar ]
     [ Arquivo ]        [ Câmera ]     (Arquivo some no ar)
     Conteúdo: Jogo ou vídeo | Texto ou código
     Qualidade: Qualidade automática | "1080p, 30 fps, 8.0 Mbps" ...
  "Ao vivo" (n)   lista de telas, ou "Ninguém transmitindo."
  "Na sala" (n)   pessoas; na sua linha: "você" [câmera] [mudar nome]
     [ Convidar ] → "Link copiado"      [ Trocar sala ]
  "Câmeras"       (só com câmera aberta)
  "Mandar som de uma aba ou app"  (só sem a extensão)
```
As três primeiras seções e "Câmeras" funcionam assim: todas recolhem pelo título, menos "Na sala".

### Palco sem tela aberta
```js
`<div class="vazio"><div>` + (outros.length
  ? `<h3>${outros.length === 1 ? 'Uma tela no ar' : outros.length + ' telas no ar'}</h3>
     <p>Clique numa para assistir. Dá para abrir várias ao mesmo tempo.</p>`
  : `<h3>A ponte está vazia</h3>
     <p>Quando alguém compartilhar a tela, ela aparece aqui. Ou comece você.</p>`) + `</div></div>
  <div class="nos">${gente.map(p => `<div class="grafo" data-id="${esc(p.id)}">
    <div class="nodo hub" data-id="${esc(p.id)}">${bola(p.id, p.nome)}<b>${esc(p.nome)}</b></div>
    ${salas.filter(s => dono(s.id) === p.id).map(s => `<button class="fonte nodo sat${novo('no', s.id)}" data-id="${esc(s.id)}" style="--cor:${cor(p.id)}"
      title="Assistir ${esc(s.nome)}" aria-label="Assistir ${esc(s.nome)}"><span class="bola">${s.id.endsWith(CAM) ? ICONE.cam : ICONE.tela}</span>
      <small class="num">${s.altura ? s.altura + 'p' : '…'}</small></button>`).join('')}</div>`).join('')}</div>`;
```

### Assistindo: cada transmissão é um tile
```js
tile.innerHTML = `<canvas></canvas>
  <div class="barra"><b>${esc(nome)}</b><span class="med num">conectando…</span>
    <span class="ctl" hidden>
      <button class="ic bmudo" aria-label="Silenciar" aria-pressed="false">${ICONE.som}</button>
      <input type="range" min="0" max="100" step="1" aria-label="Volume">
      <button class="ic bsolo" aria-label="Ouvir só esta" title="Ouvir só esta (silencia as outras)">${ICONE.solo}</button>
    </span>
    <button class="ic bdest" aria-label="Destacar" aria-pressed="false" title="Destacar (as outras vão para o lado)">${ICONE.destaque}</button>
    <button class="ic cheia" aria-label="Tela cheia">${ICONE.cheia}</button>
    <button class="ic x" aria-label="Fechar">${ICONE.x}</button></div>
  <div class="vu" aria-hidden="true"><i></i></div>`;
// barra: "30 fps · 4.5 Mbps · 120 ms · som sincronizado · UDP"
```
- **Grade:** as telas se ajustam para caber sem rolar. No destaque, uma fica grande e as outras numa tira lateral.
- **Câmeras:** ficam no menu, em 4:3, e a própria aparece espelhada.
- **Celular (até 760 px):** o menu vai para cima e as telas ficam em uma coluna.

## 4. Animações

A logo **não tem animação**. As de entrada e transição são estas:

```css
.novo{animation:chega .4s var(--sai) both}
@keyframes chega{from{opacity:0;translate:-8px 0;filter:blur(3px)}}
.vazio{animation:chega .5s var(--sai) both}

::view-transition-group(*){animation-duration:.35s;animation-timing-function:cubic-bezier(.16,1,.3,1)}
::view-transition-new(*):only-child{animation:entra .35s cubic-bezier(.16,1,.3,1)}
::view-transition-old(*):only-child{animation:sai .18s ease-in forwards}
@keyframes entra{from{opacity:0;scale:.94;filter:blur(6px)}}
@keyframes sai{to{opacity:0;scale:.96}}

.fonte.nodo.novo .bola{animation:brota .5s var(--sai) both}
@keyframes brota{from{scale:0;opacity:0}}

/* faixa do espectro no cabeçalho ao entrar no ar */
header::after{content:"";position:absolute;left:0;right:0;bottom:-1px;height:2px;background:var(--espectro);
              transform:scaleX(0);transform-origin:left;transition:transform .6s cubic-bezier(.2,.7,.2,1)}
body.aoVivo header::after{transform:scaleX(1)}
/* varredura em volta do cartão "Sua tela" */
#eu{--varre:inset(0 100% 0 0 round 11px)}
.aoVivo #eu{--varre:inset(0 0 0 0 round 11px)}
#eu > .espectro{clip-path:var(--varre);transition:clip-path .8s var(--sai)}
/* primeiro quadro tira o desfoque */
.tile canvas,.tile video{transition:opacity .6s var(--sai),filter .8s var(--sai)}
.tile.parado canvas:not(.monta),.tile.parado video{opacity:.0;filter:blur(14px)}
/* menos movimento */
@media (prefers-reduced-motion:reduce){
 *,::before,::after{animation-duration:.01ms!important;transition-property:opacity,color,background-color,border-color!important}
}
```

O fundo de partículas e o movimento do grafo estão em `lobby.html`, linhas 508–647 (função `campo()`, canvas 2D). Colei os trechos principais dela no primeiro levantamento, e o arquivo anexo tem a função inteira.