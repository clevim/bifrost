# Como testar o bifrost-win no Windows (prova 2)

Nada desta crate foi executado no Windows ainda: ela só foi compilada (`cargo check` e
`cargo clippy` para `x86_64-pc-windows-msvc`) a partir do Linux. Esta prova é o primeiro
teste de verdade. Ela captura o monitor principal e o áudio de um programa, codifica o vídeo
em H.264 e grava dois arquivos por 10 segundos:

- `prova.h264`: vídeo H.264 Annex-B (o mesmo formato que vai para a transmissão);
- `prova.pcm`: áudio cru, float 32 bits little-endian, 48 kHz, estéreo.

## 1. O que precisa

- Windows 10 versão 2004 (build 19041) ou mais novo, ou Windows 11. Confira com `winver`.
- Driver de vídeo atualizado (NVIDIA, AMD ou Intel).
- Uns 6 GB livres para as ferramentas de compilação.

## 2. Instalar as ferramentas (uma vez só)

Abra o **PowerShell** (não precisa ser como administrador) e rode:

```powershell
# Compilador C++ da Microsoft e SDK do Windows (o Rust usa para linkar)
winget install --id Microsoft.VisualStudio.2022.BuildTools -e --override "--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended"

# Rust
winget install --id Rustlang.Rustup -e

# ffmpeg/ffplay para conferir os arquivos
winget install --id Gyan.FFmpeg -e

# Git (se ainda não tiver)
winget install --id Git.Git -e
```

Feche e abra o PowerShell de novo (para o PATH novo valer) e confira:

```powershell
rustc --version
cargo --version
ffplay -version
```

Se `rustc` reclamar de "link.exe not found", o Build Tools não instalou o C++: abra o
"Visual Studio Installer", clique em Modificar no Build Tools 2022 e marque
"Desenvolvimento para desktop com C++".

## 3. Pegar o código

Copie a pasta `bifrost-v2` para o Windows (por git, pasta compartilhada ou pendrive) e entre
nela:

```powershell
cd C:\caminho\para\bifrost-v2
```

## 4. Rodar

Primeiro, veja o que o Windows enxerga (monitores, janelas e programas com áudio):

```powershell
cargo run -p bifrost-win --example prova_windows --release -- --listar
```

A primeira compilação demora alguns minutos. Depois, com o Spotify aberto **e tocando**:

```powershell
cargo run -p bifrost-win --example prova_windows --release -- --programa spotify.exe
```

Durante os 10 s, **mexa coisas na tela** (arraste uma janela, role uma página, deixe um vídeo
rodando no navegador). Tela parada não gera quadro nenhum: o Windows só entrega quadro quando
algo muda, e isso é de propósito.

Outras variações para testar depois da primeira:

```powershell
# Áudio de tudo, menos desta prova (o modo "tudo menos o Bifrost")
cargo run -p bifrost-win --example prova_windows --release

# Loopback clássico da saída padrão (tudo misturado)
cargo run -p bifrost-win --example prova_windows --release -- --sistema

# Forçar o encoder de software (para comparar)
cargo run -p bifrost-win --example prova_windows --release -- --programa spotify.exe --software

# Mais tempo, outro fps e bitrate
cargo run -p bifrost-win --example prova_windows --release -- --programa spotify.exe --segundos 30 --fps 30 --kbps 4000

# Testes de unidade (fila, blocos de áudio e parser H.264)
cargo test -p bifrost-win
```

## 5. Conferir os arquivos

Os arquivos ficam na pasta onde você rodou o comando.

```powershell
# Vídeo
ffplay -f h264 prova.h264

# Áudio (ffmpeg 7 ou mais novo)
ffplay -f f32le -ar 48000 -ch_layout stereo prova.pcm
# Áudio (ffmpeg 6 ou mais velho)
ffplay -f f32le -ar 48000 -ac 2 prova.pcm

# Quantos quadros-chave saíram (deve dar pelo menos 2: o primeiro e o pedido no meio)
ffprobe -v error -select_streams v -show_entries frame=key_frame -of csv prova.h264 | findstr /c:"frame,1" | find /c /v ""

# Juntar num MP4 para ver os dois juntos (troque 60 pelo fps que a prova mostrou)
ffmpeg -y -f h264 -framerate 60 -i prova.h264 -f f32le -ar 48000 -ac 2 -i prova.pcm -c:v copy -c:a aac prova.mp4
```

## 6. O que observar (e me mandar)

Copie **toda a saída do console** e mande. Em especial:

| O que | Esperado | Se não for |
| --- | --- | --- |
| Linha `Encoder:` | Nome de MFT de hardware (ex.: "NVIDIA H.264 Encoder MFT", "Intel® Quick Sync Video H.264 Encoder MFT", "AMDh264Encoder") e `(Hardware)` | `(Software)` significa que todos os de hardware recusaram; as linhas `Encoder recusado:` logo acima dizem o motivo de cada um |
| `fps` por segundo | Perto de 60 enquanto algo se mexe; baixo com a tela parada (normal) | Se ficar baixo mesmo com vídeo rodando, mande |
| `codificar média` | Hardware: poucos ms (1 a 6). Software: bem mais | Valores de dezenas de ms no hardware indicam espera por evento do encoder |
| `captura→H.264` | Algo como 5 a 30 ms | Valores muito maiores indicam fila acumulando |
| `descartados` | 0 ou perto disso | Crescendo = a codificação não acompanha a captura |
| Borda amarela em volta da tela | No Windows 11 não deve aparecer; no 10 aparece (limitação do sistema) | |
| Cursor | Aparece no vídeo | |
| Minimizar o terminal durante a prova | A captura continua (o fps não cai a zero) | Se cair, mande: é exatamente o problema do Bifrost atual |
| `prova.pcm` com `--programa spotify.exe` | Só o Spotify, mesmo com YouTube tocando em outro programa | Se vier tudo misturado ou mudo, mande |
| Resumo `Áudio: N blocos` | ~1000 blocos em 10 s; "de silêncio" alto se o Spotify estava pausado | |
| `Início do áudio - início do vídeo` | Poucas dezenas de ms (os dois usam o mesmo relógio) | |
| `-> pedi quadro-chave` e o ffprobe | Pelo menos 2 quadros-chave | 1 só = o pedido de quadro-chave não funcionou nesse encoder |
| `-> bitrate mudou` | Os kbps das linhas seguintes caem para perto da metade | Se o encoder recusar, a linha diz "falhou" |

Se der **ERRO**, a mensagem diz qual chamada do Windows falhou e o HRESULT (ex.:
`SetInputType(NV12): ... (HRESULT 0xC00D36B4)`). Mande a linha inteira.

## Problemas comuns

- **"nenhum processo chamado spotify.exe"**: abra o programa antes; o nome é o do
  executável, como aparece em `--listar` ou no Gerenciador de Tarefas (aba Detalhes).
- **Áudio mudo com `--programa`**: o programa precisa estar tocando. Navegadores tocam som
  num processo filho; a prova escolhe o processo raiz, que inclui os filhos.
- **"Windows.Graphics.Capture não é suportado"**: Windows antigo demais ou sessão remota sem
  aceleração (alguns acessos remotos não têm WGC).
- **Antivírus bloqueando**: o executável fica em `target\release\examples\prova_windows.exe`;
  libere-o se o antivírus reclamar.
