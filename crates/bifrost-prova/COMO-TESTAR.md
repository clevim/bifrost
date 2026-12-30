# Prova 1 — Linux → navegador (como testar no CachyOS)

O que a prova responde: **o app nativo pega a tela pelo portal e o som de um programa
pelo PipeWire, codifica por hardware e manda para o navegador por WebRTC, sem travar com
janela minimizada e com latência baixa.**

## 1. Pacotes (pacman)

```sh
sudo pacman -Syu --needed rust base-devel pkgconf cmake nasm \
  pipewire libpipewire wireplumber \
  gstreamer gst-plugins-base gst-plugins-good gst-plugins-bad gst-plugins-ugly \
  gst-plugin-pipewire gst-plugin-va gst-libav \
  libva-utils xdg-desktop-portal
```

O build **não precisa de clang/libclang**: nada no caminho padrão roda o `bindgen` (o
erro `Unable to find libclang ... libLLVM.so.NN: cannot open shared object file` não
acontece mais). O `pw-dump`, o `pw-link` e o `pw-cli`, que o Bifrost usa para achar os
programas com som, criar o sink virtual da captura e ligar o áudio deles, vêm no pacote
`pipewire`.

Só a feature opcional `pipewire-nativo` (implementação antiga direto no crate `pipewire`,
desligada por padrão) precisa de `clang` e `llvm-libs`, na mesma versão
(`pacman -Q clang llvm-libs`).

Mais o portal da sua sessão (pelo menos um):

```sh
sudo pacman -S --needed xdg-desktop-portal-kde        # KDE Plasma
sudo pacman -S --needed xdg-desktop-portal-hyprland   # Hyprland
```

Driver de vídeo para o VA-API (o `vah264enc`):

```sh
sudo pacman -S --needed intel-media-driver   # Intel (Broadwell em diante)
# AMD: o driver VA já vem no pacote mesa
```

Opcionais: `gstreamer-vaapi` (codificador antigo `vaapih264enc`), drivers NVIDIA
(`nvh264enc` vem no `gst-plugins-bad`), `vpl-gpu-rt` (Intel QSV, `qsvh264enc`).

Confira o VA: `vainfo` deve listar `VAProfileH264...  : VAEntrypointEncSlice` (ou
`EncSliceLP`). Se não tiver `Enc`, a placa/driver não codifica H.264 por VA.

## 2. Compilar

```sh
cd ~/bifrost-v2            # onde estiver o repositório
cargo build --release -p bifrost-prova
alias bp=./target/release/bifrost-prova
```

## 3. Primeiro: sem portal, sem PipeWire (só a pipeline e o WebRTC)

```sh
bp listar-codificadores
bp linux-navegador --teste
```

Depois, só o áudio de verdade (vídeo de teste, sem portal): deixe um programa tocando e

```sh
bp linux-navegador --teste-video --programa spotify
```

O terminal tem que mostrar `áudio N pacotes` subindo ~100 por segundo, e a página tem
que tocar o som do programa.

`listar-codificadores` mostra, na ordem de preferência, quais funcionam de verdade (cada
um passa por um teste de inicialização). O `--teste` usa bolinha + senoide de 440 Hz.
Abra `http://127.0.0.1:8640/`, clique **Conectar** e depois **Ligar som**.

## 4. A prova de verdade

Escolha o programa do som:

```sh
bp listar-programas        # deixe o programa tocando algo antes
```

Use o nome da 1ª coluna (ou o binário) — casa por pedaço do nome, sem maiúsculas:

```sh
bp linux-navegador --programa spotify
```

O portal pergunta qual tela/janela (só na 1ª vez; veja "token" abaixo). O terminal mostra:

```
codificador: vah264enc
WebRTC (UDP): 192.168.x.y:porta
abra no navegador: http://127.0.0.1:8640/
```

Abra a página (Chrome/Chromium ou Firefox), **Conectar**, **Ligar som**.

Outras formas:

| Quero | Comando |
| --- | --- |
| som de tudo menos o Discord e o navegador | `bp linux-navegador --sem-discord --excluir firefox` (troque pelo seu navegador) |
| microfone junto (2ª faixa) | `--microfone` |
| câmera em vez da tela | `--camera` |
| forçar um codificador | `--codificador vah264lpenc` (ou `vaapih264enc`, `nvh264enc`, `qsvh264enc`, `x264enc`) |
| memória comum em vez de DMA-BUF | `--sem-dmabuf` |
| bitrate inicial | `--bitrate 8000` |

**Cuidado com eco**: no modo "tudo menos", o navegador que toca a página também é um
programa com som. Exclua-o (`--excluir chrome`/`--excluir firefox`) ou use `--programa`,
senão o som volta em laço.

### Conferir no PipeWire (opcional)

```sh
pw-link -l | grep -B1 -A2 bifrost-mistura  # programa -> bifrost-mistura-*:playback_FL/FR
                                           # e bifrost-mistura-*:monitor_FL/FR -> captura
pw-metadata 0 | grep default.audio.sink    # a saída padrão continua a sua (nunca bifrost-*)
```

O sink virtual `bifrost-mistura-*` e os links só existem enquanto a prova roda: ao parar
ela apaga os links (`pw-link -d`), fecha a captura e encerra o `pw-cli` dono do sink; se
ela cair, o `pw-cli` morre junto (SIGKILL pelo kernel) e o PipeWire apaga o sink e todos
os links que chegam nele.

## 5. O que observar para dizer que **passou**

1. **Codificador por hardware**: o terminal diz `codificador: vah264enc` (ou outro de
   hardware) e a página mostra "codificador (emissor): … (hardware)". Se cair em
   `x264enc`, rode `bp listar-codificadores` e `vainfo` e me mande a saída.
2. **Sem cópia (DMA-BUF)**: no log, a linha `vídeo da fonte: video/x-raw(memory:DMABuf)…`.
   Se aparecer `pipeline com DMA-BUF falhou (…); tentando com memória comum`, a prova
   segue em memória comum; me mande essa linha (é o caso que precisa de ajuste).
   O uso de CPU do `bifrost-prova` no `top` deve ficar baixo (poucos %) com VA.
3. **Não trava minimizado**: o emissor não tem janela; a captura é movida pelos quadros
   do PipeWire, não por timer. Teste:
   - tela: minimize o terminal e todas as janelas, troque de área de trabalho; a página
     continua atualizando (fps estável, "quadros (dec/perd/cong.)" sem congelamentos novos);
   - câmera (`--camera`): mesma coisa por 2 minutos — é o caso que trava hoje no Bifrost
     do navegador. O terminal imprime os fps do emissor a cada 5 s: devem ficar
     constantes mesmo com a página minimizada.
   - Obs.: capturando **uma janela**, alguns compositores param de desenhá-la quando ela
     mesma é minimizada (não há o que capturar); isso é do compositor, não da prova.
4. **Só gasta quando muda**: deixe a tela parada. O terminal mostra fps caindo para ~1 e
   `kbit/s` perto de zero (ou "iguais pulados" subindo); mexa o mouse/role uma página e
   volta na hora.
5. **Áudio do programa**: a página mostra "áudio: audio/opus … 128 kbit/s" e você ouve só o
   programa escolhido (o Discord/notificações não entram). "ocultados" deve ficar parado
   (crescendo = perda/buracos).
6. **Latência**: a página estima rede+tocador (`RTT/2 + jitter buffer + decodificação`);
   local deve ficar < 100 ms. Para a latência total (vidro a vidro): abra um cronômetro
   com milissegundos na tela capturada, ponha a janela do navegador ao lado e tire um
   print — a diferença entre o cronômetro e a imagem dele no vídeo é a latência real.
   Mande o print.
7. **Token do portal**: rode a prova de novo — o portal **não** deve perguntar a tela
   (usa `~/.local/state/bifrost/prova-tela.token`). Para escolher outra tela, apague o
   arquivo.

## 6. Problemas comuns

- `HTTP em 127.0.0.1:8640: Address already in use` → `--porta 8650`.
- Página conecta mas fica "checking"/"failed" → rode com `--udp 127.0.0.1` (Chrome) ou
  confira o IP mostrado em "WebRTC (UDP)". O Firefox recusa 127.0.0.1, por isso o padrão é
  o IP da rede local.
- `portal: …` → falta o `xdg-desktop-portal-kde`/`-hyprland`, ou a sessão não exportou
  o ambiente para o portal (Hyprland: `exec-once = dbus-update-activation-environment
  --systemd WAYLAND_DISPLAY XDG_CURRENT_DESKTOP`).
- `falta o elemento opusenc` → `gst-plugins-base` incompleto.
- `pipewiresrc` não existe (ou `pipewiredeviceprovider não encontrado` com `--camera`) →
  `gst-plugin-pipewire`.
- `pw-dump não encontrado` / `pw-link não encontrado` → pacote `pipewire`.
- Logs detalhados: `RUST_LOG=debug bp linux-navegador …`; do GStreamer:
  `GST_DEBUG=3,pipewiresrc:5,vah264enc:4`.
