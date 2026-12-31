# bifrost-server

Servidor leve do Bifrost v2, para rodar no homelab atrás do Cloudflare Tunnel +
Cloudflare Access:

- **Sinalização** (axum + tokio): salas em memória, convites assinados (HMAC-SHA256),
  login pelo Cloudflare Access, WebSocket JSON com `bifrost_core::proto`.
- **Repasse (SFU)** com [str0m](https://github.com/algesten/str0m): um socket UDP,
  recebe a mídia do emissor e repassa os quadros (sem decodificar) para os
  espectadores da mesma sala. Sem TURN e sem porta aberta: descobre o endereço
  público por STUN e anuncia candidato host + srflx para furar o NAT junto com o
  espectador.

## Rotas

| Rota | Login (Access) | O que faz |
| --- | --- | --- |
| `GET /saude` | não | `200 ok`, sem dados internos |
| `POST /api/salas` (corpo `{}`) | sim | cria sala; devolve `sala`, `convite_emissor`, `convite_espectador`, `expira` |
| `POST /api/salas/{sala}/convites` (`{"papel":"espectador","validade_s":3600}`) | sim, dono | convite novo |
| `DELETE /api/salas/{sala}` | sim, dono | encerra a sala, derruba todos e invalida os convites |
| `GET /ws` | opcional | WebSocket de sinalização (espectadores entram só com convite) |
| `GET /emissor/ws` | sim | o mesmo WebSocket, num caminho protegido pelo Access |
| `GET /` e `GET /sala/{sala}` | não | página de quem assiste (`web/` do repositório, embutida no binário) |
| `GET /web/{arquivo}` | não | CSS, JS e ícone da página |

O emissor precisa de **convite de emissor + login do Access + ser o dono da sala**
(com `BIFROST_EMISSORES_CONVIDADOS=1`, qualquer login que o Access deixou passar, com
o convite de emissor que só o dono gera). Espectador precisa só do convite de
espectador.

## Várias transmissões na mesma sala

Como no Bifröst de hoje, uma sala aceita várias pessoas transmitindo ao mesmo tempo
(até `BIFROST_MAX_EMISSORES`, padrão 8; o seguinte recebe `recusado` com "a sala já
tem transmissões demais"). Cada transmissão é o `PeerId` da conexão de emissor.
Mensagens novas (só acréscimos no `proto.rs`; as antigas continuam iguais):

| Mensagem | Sentido | O que é |
| --- | --- | --- |
| `{"t":"no_ar","emissor":7,"nome":"Ana"}` | servidor → todos | uma transmissão entrou no ar; quem entra na sala recebe uma por transmissão já no ar |
| `{"t":"fora_do_ar","emissor":7}` | servidor → todos | a transmissão saiu do ar (vem antes do `saiu`) |
| `{"t":"rota_de","emissor":7,"rota":"direto","reserva":"repasse"}` | servidor → espectador | rota da mídia de UM emissor até este espectador |
| `{"t":"pedir_chave_de","emissor":7}` | espectador → servidor | quadro-chave a UM emissor (o `pedir_chave` sem destino vai para todos) |

- **Rotas por emissor**: o planejador (`PlanejadorRotas::planejar_para`) decide a rota
  de cada espectador até cada emissor (hoje: os 4 primeiros direto, o resto pelo
  repasse, contados por emissor). Quando um emissor entra, os espectadores que já
  estão ganham uma rota até ele, em ordem de entrada.
- Cada emissor recebe os **próprios** `filhos` (só quando mudam) e o aviso de
  publicar no repasse (`rota: repasse`) quando algum espectador dele vai por lá.
- `sdp`/`candidato` com `para` já iam para o participante certo; `pedir_chave_de`
  vai só para o emissor indicado (com o limite de 500 ms por destino).
- O `rota` sem emissor continua indo na entrada (para quem só entende um emissor).
  Chega depois da lista de `no_ar`: quem reconecta usa isso para saber que a lista
  terminou.
- **Repasse**: cada transmissão tem o seu canal (`sala#emissor`). Um espectador usa
  o canal do primeiro emissor que o põe no repasse (por enquanto, um emissor por
  espectador no repasse; o protocolo do repasse ainda não diz para qual emissor é a
  oferta `para: null`). As rotas `/api` exigem
`Content-Type: application/json` (força preflight de CORS: protege contra CSRF com
o cookie do Access).

### Cloudflare Access

- Aplicação do Access no hostname do Bifrost v2, com política "Allow" só para você,
  cobrindo `/api/*` e `/emissor/*`.
- Política "Bypass" para `/ws`, `/saude`, `/`, `/sala/*` e `/web/*` (quem assiste
  não tem conta no Access; entra só com o convite).
- O app nativo (emissor) passa pelo Access com um *service token*
  (`CF-Access-Client-Id` / `CF-Access-Client-Secret`) ou com o token do
  `cloudflared access login`. O Access entrega à origem o header
  `Cf-Access-Jwt-Assertion`, que o servidor confere (RS256, `aud`, `iss`, `exp`)
  contra `https://<time>.cloudflareaccess.com/cdn-cgi/access/certs`.
- Se o servidor receber o header e ele for inválido, recusa (401) mesmo em `/ws`.

## Fluxo completo (app emissor → navegador)

Peças: `bifrost-sinal` (lado do app: `Api`, `Emissor`, `ClienteSinal`) e
`bifrost_media::Transmissor` (mídia P2P com str0m). Tudo abaixo está coberto pelo
teste `crates/bifrost-sinal/tests/ponta_a_ponta.rs`.

1. **Criar a sala** (app, com login do Access): `POST /api/salas` com corpo `{}` e
   `Content-Type: application/json` → `{"sala", "convite_emissor",
   "convite_espectador", "expira"}`. No app: `Api::criar_sala()`.
2. **Convites** extras (outra validade, mais tarde): `POST /api/salas/{sala}/convites`
   com `{"papel":"espectador","validade_s":3600}` → `{"convite","expira"}`
   (`Api::gerar_convite`). A validade é limitada a 7 dias; `DELETE /api/salas/{sala}`
   (`Api::encerrar_sala`) derruba todos e invalida todos os convites da sala.
3. **Emissor entra**: WebSocket em `/emissor/ws` (passa pelo Access), manda
   `{"t":"entrar","papel":"emissor","convite":<convite_emissor>,...}` e recebe
   `bemvindo` (com a lista de STUN). O servidor manda `entrou` de quem já está e
   `filhos` (espectadores que recebem direto). No app: `Emissor::iniciar(cfg,
   transmissor)`; ele reconecta sozinho.
4. **Link de quem assiste**: `https://<host>/sala/{sala}#c=<convite_espectador>`
   (`Api::link_espectador`). O convite vai no fragmento (`#`), que o navegador não
   manda ao servidor (não aparece em log do túnel). A página também aceita `?c=` e,
   na tela inicial (`/`), o convite ou o link colado. Ela tira o convite da barra de
   endereço e guarda só na aba (`sessionStorage`).
5. **Espectador abre o link**: a página pede o nome, conecta em `/ws`, manda
   `entrar` (papel `espectador`) e recebe `bemvindo`, `entrou` (o emissor) e `rota`.
6. **Rota `direto`** (os 4 primeiros, regra provisória do `PlanejadorSimples`): a
   página cria o `RTCPeerConnection` (vídeo + 2 áudios, `recvonly`, Opus estéreo) e
   manda `{"t":"sdp","para":<id do emissor>,"sdp":<offer>}`; os candidatos vão em
   `{"t":"candidato","para":<id do emissor>,...}` (trickle).
7. **Emissor responde**: só para quem está em `filhos`. O `Transmissor` cria um
   `Rtc` para o espectador e devolve o answer (candidatos host + srflx dentro do
   SDP); o `Emissor` manda `{"t":"sdp","para":<id do espectador>,...}`. Se o
   endereço público mudar depois, o candidato novo vai por `candidato`.
8. **Mídia P2P**: ICE + DTLS direto entre o navegador e o app (UDP, sem TURN, sem
   porta aberta: os dois lados mandam checagens e o NAT abre). O vídeo começa no
   próximo quadro-chave (o emissor pede um quando o espectador conecta). A página
   pede `pedir_chave` se ficar 3 s conectada sem quadro; o servidor repassa ao
   emissor (no máximo um a cada 500 ms por espectador).
9. **Saída**: `saiu` (ou o espectador deixar de ser filho) → o emissor tira o `Rtc`.
   Se o emissor cair, os espectadores recebem `saiu` e refazem a oferta quando ele
   voltar (`entrou`).

Para testar no navegador da própria máquina:

```sh
cargo run -p bifrost-server -- --dev
cargo run -p bifrost-sinal --example emissor   # imprime o link; abra no navegador
```

Para várias telas na mesma sala, o primeiro `emissor` imprime a linha
`--sala ... --convite ...`; rode outro com ela (e `--nome Bia --frequencia 880`, por
exemplo).

Espectadores com rota `repasse` (do 5º em diante) oferecem ao repasse
(`"para": null`), e o emissor publica nele ao receber `rota: repasse`. Quem tem rota
direta e refaz a oferta ao mesmo emissor três vezes em 2 minutos (o P2P não conecta,
como em CGNAT simétrico) recebe `rota_de` com `repasse`. A rota `arvore` não está pronta.

## Protocolo do repasse

Quem usa o repasse sempre **oferece**: manda `{"t":"sdp","para":null,"sdp":...}`.
O emissor oferece m-lines `sendonly` (vídeo + áudio); o espectador, m-lines
`recvonly`. O repasse responde com `{"t":"sdp","de":null,"sdp":...}` já com os
candidatos host e srflx. Candidatos trickle do cliente vão em
`{"t":"candidato","para":null,...}`; se o endereço público do repasse mudar, ele
manda `{"t":"candidato","de":null,...}`.

O servidor avisa o emissor que há espectador pelo repasse com
`{"t":"rota","rota":{"repasse"...},"reserva":null}` (o protocolo ainda não tem uma
mensagem própria para "publique no repasse").

O repasse só manda vídeo a um espectador novo a partir de um quadro-chave, e pede
PLI ao emissor quando um espectador conecta ou pede (no máximo um a cada 500 ms).

## Variáveis de ambiente

| Variável | Padrão | Uso |
| --- | --- | --- |
| `BIFROST_CHAVE` | — (obrigatória fora do dev) | chave dos convites, 32+ bytes em base64 ou hex. Gere com `openssl rand -base64 32` |
| `BIFROST_ACCESS_TIME` | — (obrigatória fora do dev) | nome do time: `<time>.cloudflareaccess.com` |
| `BIFROST_ACCESS_AUD` | — (obrigatória fora do dev) | "Application Audience (AUD) Tag" da aplicação do Access |
| `BIFROST_ESCUTA` | `127.0.0.1:8090` | endereço HTTP/WebSocket (o cloudflared encaminha para cá) |
| `BIFROST_STUN` | `stun:stun.cloudflare.com:3478` | STUN passado aos clientes (lista com vírgula; TURN é recusado). O primeiro também é usado pelo repasse |
| `BIFROST_ORIGENS` | vazio (qualquer) | origens aceitas no WebSocket (header `Origin`), ex.: `https://bifrost.exemplo.com` |
| `BIFROST_VALIDADE_CONVITE_S` | `43200` | validade dos convites criados com a sala (máx. 7 dias) |
| `BIFROST_MAX_SALAS` | `32` | salas ao mesmo tempo |
| `BIFROST_MAX_PARTICIPANTES` | `64` | participantes por sala |
| `BIFROST_MAX_EMISSORES` | `8` | transmissões ao mesmo tempo por sala |
| `BIFROST_EMISSORES_CONVIDADOS` | `0` | `1` = qualquer login do Access com convite de emissor transmite (não só o dono) |
| `BIFROST_MAX_CONEXOES` | `512` | conexões WebSocket ao mesmo tempo |
| `BIFROST_REPASSE` | `1` | `0` desliga o repasse |
| `BIFROST_REPASSE_UDP` | `0.0.0.0:40000` | socket UDP do repasse |
| `BIFROST_REPASSE_IP` | detecta | IP anunciado no candidato host (IP do homelab na LAN) |
| `BIFROST_REPASSE_MAX` / `BIFROST_REPASSE_MAX_SALA` | `256` / `64` | participantes no repasse (total / por sala) |
| `RUST_LOG` | `bifrost_server=info,str0m=warn` | nível de log |

Limites fixos: mensagem WebSocket de até 64 KiB; 50 mensagens/s por conexão (rajada
de 100); ping do servidor a cada 25 s e queda após 60 s sem nada do cliente (a
Cloudflare corta WebSocket ocioso em ~100 s); 10 s para mandar o `entrar`; sala
vazia some depois de 10 min. JSON inválido fecha só aquela conexão (código 1007).

Códigos no log (`conexão encerrada codigo=…`): 1009 = mensagem acima de 64 KiB, 1008 =
recusado, mensagens demais, fila cheia, sala encerrada ou mensagem antes do `entrar`,
1007 = JSON ou texto inválido, 1003 = mensagem binária, 1002 = erro de protocolo, 1001 =
tempo esgotado, 1011 = outro erro do WebSocket. Quem fecha o TCP sem o Close do
WebSocket (processo que sai com a conexão aberta, morto, rede caiu) aparece como
`conexão caiu sem fechamento` (o 1006 da RFC 6455, que nunca vai num Close); saída
educada (`sair` + Close) não deixa linha nenhuma. Antes todo erro de leitura saía como
`codigo=1009 motivo="erro no websocket"`, inclusive o app fechado.

## Modo dev

```sh
cargo run -p bifrost-server -- --dev
```

Em `--dev` o servidor **não valida o login do Access** (todo mundo vira dono) e gera
uma chave de convite aleatória se `BIFROST_CHAVE` faltar. Por isso ele se recusa a
escutar fora de `127.0.0.1`/`::1` e avisa no log. Para testar:

```sh
curl -s -X POST -H 'content-type: application/json' -d '{}' http://127.0.0.1:8090/api/salas
# conecte em ws://127.0.0.1:8090/ws e mande:
# {"t":"entrar","sala":"...","convite":"...","papel":"espectador","nome":"eu","upload_kbps":null,"ajuda_transmitir":false,"nativo":true}
```

Testes: `cargo test -p bifrost-server` (tudo em 127.0.0.1, STUN falso local, sem rede).
O teste `tests/repasse.rs` é a prova 4 (repasse de um emissor para dois espectadores)
e imprime a latência média com `-- --nocapture`.

## Container no ZimaOS

O `Dockerfile` deste diretório é multi-stage (compila com `rust:1-bookworm`, roda em
`distroless/cc` como usuário não-root, sem shell). O contexto é a raiz do workspace:

```sh
docker build -f crates/bifrost-server/Dockerfile -t bifrost-server:v2 .
```

`compose.yaml` sugerido (o Bifrost atual continua no ar; use outra porta e outro
hostname no túnel):

```yaml
services:
  bifrost-v2:
    image: bifrost-server:v2
    container_name: bifrost-v2
    restart: unless-stopped
    # Rede do host: o mapeamento NAT que o STUN descobre é o do socket de verdade
    # (com a rede bridge do Docker o NAT extra pode trocar a porta e quebrar o furo).
    network_mode: host
    read_only: true
    user: "65532:65532"
    cap_drop: [ALL]
    security_opt: ["no-new-privileges:true"]
    pids_limit: 128
    mem_limit: 256m
    environment:
      BIFROST_ESCUTA: "127.0.0.1:8091"
      BIFROST_CHAVE: "${BIFROST_CHAVE}"          # num .env com permissão 600, fora do git
      BIFROST_ACCESS_TIME: "meutime"
      BIFROST_ACCESS_AUD: "${BIFROST_ACCESS_AUD}"
      BIFROST_ORIGENS: "https://bifrost2.exemplo.com"
      BIFROST_REPASSE_UDP: "0.0.0.0:40000"
      BIFROST_REPASSE_IP: "192.168.0.10"         # IP do homelab na LAN
```

No túnel do cloudflared, aponte o hostname novo para `http://127.0.0.1:8091`. Nenhuma
porta é aberta no roteador. Para a verificação de saúde, use o próprio cloudflared ou
um `curl` de fora do container em `/saude` (a imagem distroless não tem shell).

## Página de quem assiste (`web/`)

HTML + CSS + JS puro, sem build e sem nada externo. Os arquivos ficam em `web/` na raiz
e entram no binário com `include_bytes!` (o container não depende de arquivos). Vão com
CSP restritiva (`default-src 'none'; script-src 'self'; style-src 'self'; font-src
'self'; connect-src 'self'; ...`, nada inline), `Referrer-Policy: no-referrer`,
`X-Frame-Options: DENY` e `ETag` (o navegador revalida barato).

Identidade do Bifröst de hoje (`docs/referencia-web-v1.md`): logo e ícone da aba
(cópias de `assets/logo.png` e `assets/favicon.png`), cores do bloco `:root` de
`web/estilo.css` (céu `#121829`, espectro), Instrument Sans servida pelo próprio
servidor (`web/instrument-sans.woff2`, subconjunto latino da fonte variável do
repositório google/fonts, com `web/instrument-sans-OFL.txt`) e o fundo de partículas
com `CORES = ['#ff7a7a','#ffc56b','#7fe0a0','#5ec4ff','#a68bff']`.

Estrutura (como a web de hoje): cabeçalho com logo e faixa do espectro (acende quando
há tela aberta), menu à esquerda com "Ao vivo" (as transmissões; clique abre/fecha) e
"Na sala" (pessoas, Convidar, Trocar sala), e o palco: cada transmissão aberta é um
tile com a barra de controles (silenciar, volume, ouvir só esta, destacar, tela
cheia, fechar), medidas (fps · Mbps · ms · UDP) e o VU. As telas se ajustam para caber
sem rolar; no destaque, uma grande e as outras numa tira ao lado. Com uma tela só no
ar ela abre sozinha; com várias, a pessoa escolhe (dá para abrir todas). `#n=Nome` no
link (junto do `#c=`) entra direto, sem digitar o nome.

## Limitações conhecidas

- Atrás de CGNAT simétrico o furo de NAT do repasse pode falhar; aí o espectador
  precisa da rota `reserva` (WebSocket + WebCodecs pelo túnel), que não está aqui.
- Rotas: regra provisória (4 diretos, o resto pelo repasse) atrás de
  `rotas::PlanejadorRotas`, até a árvore de `bifrost_core::arvore` ficar pronta.
- Salas e convites vivem só na memória: reiniciar derruba as salas.
