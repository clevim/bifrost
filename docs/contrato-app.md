# Contrato entre o app (bifrost-app) e as crates de mídia/sinalização

Escrito antes de os dois lados existirem, para dois agentes trabalharem ao mesmo tempo.
Quem implementa pode acrescentar campos; não mude nomes nem remova.

## bifrost_media::receptor (Linux; GStreamer para decodificar)
```rust
pub struct ConfigReceptor { pub udp: SocketAddr /*0.0.0.0:0*/, pub stun: Vec<String>, pub decodificador: Option<String> /*None = melhor disponível*/ }
pub struct QuadroVideo { pub largura: u32, pub altura: u32, pub rgba: Arc<[u8]> /*RGBA8, linhas contíguas*/, pub pts_ns: u64 }
pub struct EstatisticaReceptor { pub fps: f32, pub kbps: u32, pub rtt_ms: Option<f32>, pub perda_pct: Option<f32>, pub atraso_ms: Option<f32>, pub decodificador: String, pub resolucao: (u32,u32) }
pub enum EventoReceptor { Conectado, Desconectado, PrimeiroQuadro, Estatistica(EstatisticaReceptor), CandidatoLocal(String), NivelAudio(f32 /*0..1, para o VU*/) }
impl Receptor {
  pub fn iniciar(cfg: ConfigReceptor) -> Result<Self, Erro>;
  pub fn criar_oferta(&self) -> Result<String, Erro>;          // recvonly H264 + Opus estéreo
  pub fn aceitar_resposta(&self, sdp_answer: &str) -> Result<(), Erro>;
  pub fn candidato_remoto(&self, candidato: &str);
  pub fn quadros(&self) -> flume::Receiver<QuadroVideo>;      // só o mais novo importa; descarte os velhos
  pub fn eventos(&self) -> flume::Receiver<EventoReceptor>;
  pub fn volume(&self, v: f32); pub fn mudo(&self, m: bool); pub fn pedir_chave(&self);
}
```

## bifrost_sinal::Espectador
```rust
pub struct ConfigEspectador { pub conexao: Conexao, pub entrada: Entrada, pub reconectar: bool }
pub enum EventoEspectador { Conectando{tentativa:u32}, NaSala{voce: PeerId, stun: Vec<String>}, Recusado{motivo: String},
  Entrou{quem: PeerId, nome: String, papel: Papel}, Saiu{quem: PeerId},
  TransmissaoNoAr{emissor: PeerId, nome: String}, TransmissaoFora{emissor: PeerId}, Caiu{motivo: String}, Encerrado }
impl Espectador {
  pub fn iniciar(cfg: ConfigEspectador) -> Espectador;
  pub fn eventos(&self) -> flume::Receiver<EventoEspectador>;
  pub fn assistir(&self, emissor: PeerId) -> Result<Assistindo, ErroSinal>;   // cria um Receptor e troca SDP com esse emissor
  pub async fn sair(self);
}
pub struct Assistindo { pub receptor: Arc<Receptor>, /* Drop = parar de assistir */ }
```
Uma sala pode ter várias pessoas transmitindo ao mesmo tempo (como no Bifrost web de hoje): cada emissor é identificado pelo PeerId da conexão de emissor.

## O app
- Ao transmitir, o app abre uma conexão de emissor (bifrost_sinal::Emissor + Transmissor); ao entrar na sala, sempre abre uma de espectador.
- Configuração em `~/.config/bifrost/config.toml` (Linux) / `%APPDATA%\Bifrost\config.toml` (Windows): servidor, nome, cabeçalhos do Cloudflare Access (service token) com permissão 0600; nunca no log.

## Acréscimos de quem implementou (nada acima mudou)
- `ConfigReceptor: Default` (`udp` 0.0.0.0:0, sem STUN, melhor decodificador). `QuadroVideo: Clone`; `EstatisticaReceptor`/`EventoReceptor: Debug + Clone + PartialEq`.
- `QuadroVideo::pts_ns` = captura estimada no relógio monotônico desta máquina (`bifrost_media::agora_ns`), pelo RTCP SR do emissor; antes do primeiro SR, a chegada. `EstatisticaReceptor::atraso_ms` = captura → quadro RGBA pronto.
- `Receptor`: `candidatos_locais()` (o `Espectador` consome; o app vê `EventoReceptor::CandidatoLocal`), `conectado()`, `quadros_decodificados()`, `decodificador()`, `definir_stun()`, `endereco_local()`.
- `bifrost_media::receptor::{preparar, melhor_decodificador, testar_decodificador, saida_de_som}`: `preparar()` adianta o teste do decodificador e da saída de som (~1 s na 1ª vez); o `Espectador` já chama ao iniciar. `BIFROST_SAIDA_SOM=<fábrica>` força a saída de som.
- `Espectador::iniciar_com_receptor(cfg, ConfigReceptor)` (socket/decodificador dos receptores), `Espectador::no_ar() -> Vec<(PeerId, String)>`, `Assistindo::emissor()`.
- `ErroSinal::{ForaDaSala, SemTransmissao(PeerId), Midia(String)}` (de `assistir`).
- `assistir` é síncrono e bloqueia o tempo de subir a pipeline (dezenas de ms).
