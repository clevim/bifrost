<p align="center">
  <img src="assets/discord-faixa.png" alt="Bifröst" width="100%" />
</p>

<h1 align="center">Bifröst</h1>

<p align="center">
  <strong>Transmissão de tela, câmera e áudio por programa em tempo real — direto P2P, sem porta aberta, com app nativo em Rust para Linux e Windows.</strong>
</p>

<p align="center">
  <a href="https://github.com/clevim/bifrost/releases/latest">
    <img src="https://img.shields.io/github/v/release/clevim/bifrost?style=for-the-badge&color=5ec4ff&labelColor=0d1220" alt="Última versão" />
  </a>
  <a href="https://github.com/clevim/bifrost/actions/workflows/build.yml">
    <img src="https://img.shields.io/github/actions/workflow/status/clevim/bifrost/build.yml?style=for-the-badge&labelColor=0d1220" alt="Build" />
  </a>
  <img src="https://img.shields.io/badge/Rust-Linux%20%26%20Windows-a68bff?style=for-the-badge&labelColor=0d1220" alt="Plataformas" />
</p>

---

## Por que o Bifröst?

O **Bifröst** foi feito para jogar e compartilhar tela com amigos sem a compressão pesada, o atraso ou as limitações de planos pagos:

- **Codificação por placa de vídeo (GPU):** NVENC (NVIDIA), VA-API (AMD/Intel no Linux) e Media Foundation / AMF / QSV (Windows), com fallback automático.
- **Áudio por programa:** compartilhe o som de jogos ou apps específicos (excluindo o Discord automaticamente por padrão) no PipeWire (Linux) e WASAPI por processo (Windows).
- **Baixa latência real (WebRTC P2P + SFU + Árvore P2P):** até 4 espectadores recebem direto P2P; acima disso, o app escala automaticamente usando retransmissão zero-reencode em árvore e repasse leve (SFU `str0m`) no servidor.
- **Palco vivo na GPU (`wgpu`):** sem sidebar fixa — fundo com partículas reativas ao mouse, grafo interativo arrastável com anel reativo ao som, menu radial no seu nó e satélites para tela e câmera.
- **Interatividade durante a live:**
  - **Ping na tela:** clique em qualquer ponto do vídeo (no app ou na web) para apontar com anel de partículas para todo mundo.
  - **Reações em partículas:** barra nos vídeos ou teclas `1`–`5` disparam feixes de luz no grafo e partículas sobre o vídeo.
  - **Troca de tela a quente:** mude o monitor ou janela transmitida sem derrubar quem está assistindo.
  - **PiP flutuante (detach):** destaque qualquer live ou câmera para janela própria, sempre no topo, com opacidade ajustável e moldura limpa arrastável.
- **Zero atrito para convidados:**
  - Links de convite abrem direto no app nativo via protocolo **`bifrost://`** (com instância única) — e quem não tem o app assiste na hora pelo navegador.
  - **Auto-atualização integrada:** novas versões publicadas no GitHub Releases aparecem no app com atualização em 1 clique (Linux AppImage e Windows instalador/portable).

---

## Integração com o Discord

<table>
  <tr>
    <td width="160" align="center">
      <img src="assets/discord-rich-presence.png" alt="Bifröst Rich Presence" width="136" />
    </td>
    <td>
      <h3>Comando <code>/live</code> + Rich Presence</h3>
      <ul>
        <li><strong><code>/live [jogo] [modo]</code></strong> direto em qualquer DM, grupo privado ou servidor: cria a sala na hora e envia um card com botões <strong>Entrar e transmitir</strong> (co-stream pros dois!) e <strong>Só assistir</strong>.</li>
        <li><strong>Rich Presence nativo:</strong> exibe automaticamente no perfil do Discord quando você está no ar (<em>Tela</em>, <em>Câmera</em> e contagem de pessoas na sala) e aceita convites pelo botão <code>+</code> do Discord.</li>
      </ul>
    </td>
  </tr>
</table>

---

## Instalação

Baixe o pacote da sua plataforma na página de [**Releases**](https://github.com/clevim/bifrost/releases/latest) (ou em `https://frost.clevs.dev.br/baixar`):

| Plataforma | Arquivo | Observações |
| --- | --- | --- |
| **Linux (universal)** | `Bifrost-x86_64.AppImage` | Pronto para rodar, registra ícone + `bifrost://` e atualiza sozinho |
| **Arch / CachyOS** | `bifrost-*.pkg.tar.zst` | Instale com `sudo pacman -U bifrost-*.pkg.tar.zst` |
| **Debian / Ubuntu** | `bifrost_*.deb` | Instale com `sudo apt install ./bifrost_*.deb` |
| **Windows (instalador)** | `Bifrost-*-windows-instalador.exe` | Instala atalhos, protocolo `bifrost://` e atualiza sozinho |
| **Windows (portátil)** | `Bifrost-windows-portable.zip` | Só extrair e abrir `Bifrost.exe` (também atualiza sozinho) |

---

## Arquitetura do repositório

<p align="center">
  <img src="assets/discord-bifrost.png" alt="Emblema Bifröst" width="110" />
</p>

| Crate / Pasta | Responsabilidade |
| --- | --- |
| `crates/bifrost-core` | Protocolo de sinalização, cifra ponta a ponta, assinatura e árvore de espectadores |
| `crates/bifrost-server` | Salas (com persistência opcional `BIFROST_ESTADO`), convites, Cloudflare Access, `/live` do Discord (Ed25519), sinalização e repasse SFU (`str0m`) |
| `crates/bifrost-capture` | Captura de tela e câmera no Linux (portal + PipeWire / KWin) |
| `crates/bifrost-win` | Captura de tela (WGC), câmera, áudio por processo (WASAPI) e ícone no Windows |
| `crates/bifrost-audio` | Captura de áudio do sistema e por programa no Linux (PipeWire) |
| `crates/bifrost-media` | Pipelines GStreamer com aceleração por GPU, troca de fonte a quente e transporte WebRTC (`str0m`) |
| `crates/bifrost-sinal` | Cliente HTTP/WebSocket, emissor/espectador em árvore e verificador/downloader de releases |
| `crates/bifrost-fx` | Shader de partículas reativas ao mouse na GPU (`wgpu`) |
| `crates/bifrost-app` | Aplicativo desktop (`iced` + `wgpu`), menu radial, PiP, `bifrost://`, instância única e Discord RPC |
| `web/` | Cliente web embutido no servidor (zero dependências externas, CSP restritiva, ponte `bifrost://`, `/termos` e `/privacidade`) |

---

## Rodando o servidor (self-hosted)

O servidor roda em um único binário leve (ou via Docker em [Dockerfile](crates/bifrost-server/Dockerfile)):

```bash
# Modo local / desenvolvimento
cargo run -p bifrost-server -- --dev
```

Principais variáveis de ambiente (detalhes completos em [crates/bifrost-server/README.md](crates/bifrost-server/README.md)):

- `BIFROST_ESCUTA`: endereço HTTP/WS (ex.: `127.0.0.1:8091`)
- `BIFROST_ORIGENS`: origens permitidas (ex.: `https://frost.clevs.dev.br`)
- `BIFROST_ESTADO`: caminho JSON para persistir salas entre reinícios (ex.: `/estado/salas.json`)
- `BIFROST_REPASSE`, `BIFROST_REPASSE_UDP`, `BIFROST_REPASSE_IP`: repasse SFU UDP com STUN
- `BIFROST_DISCORD_PUBLIC_KEY`, `BIFROST_DISCORD_BASE_URL`, `BIFROST_DISCORD_PERMITIDOS`: integração HTTP do `/live`

## Licença

[MIT](Cargo.toml)
