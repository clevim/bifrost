//! bifrost-capture: tela e câmera.
//!
//! No Linux (Wayland: KDE Plasma, Hyprland, GNOME...):
//!
//! - **Tela**: portal `org.freedesktop.portal.ScreenCast` (crate `ashpd`) com o cursor
//!   **embutido** nos quadros e **restore token** guardado em disco (`PersistMode::
//!   ExplicitlyRevoked`), para o portal não perguntar toda vez ([`pedir_tela`]).
//! - **Câmera**: portal `org.freedesktop.portal.Camera` ([`pedir_camera`]) e, como
//!   reserva fora do portal, a lista dos dispositivos V4L2 ([`cameras_v4l2`]).
//!
//! O que sai daqui é uma [`FontePipeWire`]: o **fd** do remote do PipeWire que o portal
//! abriu + o **id do nó**. Quem codifica usa isso direto (no GStreamer:
//! `pipewiresrc fd=<fd> path=<nó>`, que negocia DMA-BUF com o VA-API sem copiar para a
//! CPU). O portal de tela devolve o nó; o de câmera só devolve o fd, e os nós de câmera
//! visíveis por ele são listados pelo `pipewiredeviceprovider` do GStreamer.
//!
//! Com a feature opcional `pipewire-nativo` (desligada por padrão: ela usa o crate
//! `pipewire`, que roda o `bindgen` no build e precisa de clang/libclang), há também o
//! receptor nativo (`Receptor`) para pegar os quadros direto como DMA-BUF (com o
//! modificador) ou memória comum.
//!
//! # Por que a captura não trava com a janela minimizada
//!
//! O Bifrost atual roda no navegador e pega os quadros com timer da aba
//! (`requestAnimationFrame`/`setTimeout`). O navegador estrangula ou para esses timers
//! quando a janela é minimizada ou a aba fica em segundo plano, e a câmera "congela".
//!
//! Aqui **não existe timer na captura**: quem manda é o PipeWire. O compositor (para a
//! tela) ou o driver da câmera (para a câmera) **empurra** um buffer quando há quadro
//! novo, e o PipeWire chama o nosso `process` (ou o `pipewiresrc` solta o buffer na
//! pipeline). O estado da janela do Bifrost não participa de nada disso: minimizada,
//! em outra área de trabalho ou atrás de outras janelas, os quadros continuam chegando
//! no ritmo do compositor/câmera. Pelo mesmo motivo a tela parada não gasta nada: o
//! compositor só manda quadro quando algo muda (dano), e a metadata `VideoDamage`
//! diz o que mudou ([`Dano`]).

#[cfg(target_os = "linux")]
pub mod kwin;
#[cfg(target_os = "linux")]
mod portal;
#[cfg(all(target_os = "linux", feature = "pipewire-nativo"))]
mod receptor;
mod v4l2;

#[cfg(target_os = "linux")]
pub use portal::{
    pedir_camera, pedir_tela, pedir_tela_com, OpcoesTela, OrigemCamera, Passo, Prazos,
    SessaoCamera, SessaoTela,
};
#[cfg(all(target_os = "linux", feature = "pipewire-nativo"))]
pub use receptor::{OpcoesReceptor, Receptor};
pub use v4l2::{cameras_v4l2, DispositivoV4l2};

use std::path::PathBuf;

/// Tipo da fonte de vídeo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TipoFonte {
    Monitor,
    Janela,
    Virtual,
    Camera,
}

/// Uma fonte de vídeo no PipeWire, pronta para quem codifica.
///
/// O `fd` é o remote do PipeWire que o portal abriu: só os nós liberados pelo portal são
/// visíveis por ele. **Precisa ficar aberto** enquanto a captura roda.
#[derive(Debug)]
pub struct FontePipeWire {
    #[cfg(unix)]
    pub fd: std::os::fd::OwnedFd,
    /// Id do nó no PipeWire (`path` do `pipewiresrc`).
    pub no: u32,
    /// `object.serial` do nó, quando o portal informa (`target-object`).
    pub serial: Option<u64>,
    /// Tamanho informado pelo portal (pode mudar depois, ex.: janela redimensionada).
    pub tamanho: Option<(i32, i32)>,
    pub tipo: TipoFonte,
}

#[cfg(unix)]
impl FontePipeWire {
    /// Cópia do fd para entregar a outro dono (ex.: ao GStreamer), mantendo este.
    pub fn duplicar_fd(&self) -> std::io::Result<std::os::fd::OwnedFd> {
        self.fd.try_clone()
    }
}

/// Formato de pixel dos quadros do receptor nativo (feature `pipewire-nativo`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatoPixel {
    Bgrx,
    Bgra,
    Rgbx,
    Rgba,
    Nv12,
    /// Outro formato SPA (valor bruto de `spa_video_format`).
    Outro(u32),
}

/// Retângulo de dano (o que mudou na tela).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retangulo {
    pub x: i32,
    pub y: i32,
    pub largura: u32,
    pub altura: u32,
}

/// O que mudou no quadro, segundo o compositor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Dano {
    /// Sem metadata de dano: trate como tudo mudou.
    Desconhecido,
    /// O compositor disse que nada mudou (só cursor/metadata): pode pular a codificação.
    Nenhum,
    /// Só estas regiões mudaram.
    Regioes(Vec<Retangulo>),
}

/// Um plano de um quadro DMA-BUF (fd emprestado durante o callback).
#[derive(Debug, Clone, Copy)]
pub struct PlanoDmaBuf {
    #[cfg(unix)]
    pub fd: std::os::fd::RawFd,
    pub offset: u32,
    pub stride: i32,
}

/// Conteúdo de um quadro: DMA-BUF (na GPU, sem cópia) ou memória comum.
#[derive(Debug)]
pub enum DadosQuadro<'a> {
    DmaBuf {
        planos: Vec<PlanoDmaBuf>,
        /// Modificador DRM (`DRM_FORMAT_MOD_LINEAR` = 0, implícito = `0x00ff_ffff_ffff_ffff`).
        modificador: u64,
    },
    Memoria {
        bytes: &'a [u8],
        stride: i32,
    },
}

/// Um quadro visto pelo receptor nativo (`Receptor`, feature `pipewire-nativo`).
/// **Só vale durante o callback**: depois o buffer
/// volta para o compositor, que pode reescrever o DMA-BUF. Quem quer guardar precisa
/// importar/copiar ali dentro (ex.: importar o DMA-BUF numa superfície VA ou textura).
#[derive(Debug)]
pub struct Quadro<'a> {
    /// Chegada do quadro no relógio monotônico (ns).
    pub ts_ns: u64,
    /// Número de sequência do produtor (metadata `Header`), se houver.
    pub seq: Option<u64>,
    pub largura: u32,
    pub altura: u32,
    pub formato: FormatoPixel,
    pub dano: Dano,
    pub dados: DadosQuadro<'a>,
}

/// Erros da captura.
#[derive(Debug, thiserror::Error)]
pub enum Erro {
    #[error("portal: {0}")]
    Portal(String),
    #[error("o usuário cancelou a escolha")]
    Cancelado,
    #[error("PipeWire: {0}")]
    PipeWire(String),
    #[error("KWin: {0}")]
    Kwin(String),
    #[error("nenhuma câmera disponível")]
    SemCamera,
    /// O portal (ou o PipeWire) não respondeu a tempo; diz em que passo.
    #[error("sem resposta ({0})")]
    SemResposta(&'static str),
    #[error("não suportado nesta plataforma por este crate")]
    NaoSuportado,
    #[error("E/S: {0}")]
    Es(#[from] std::io::Error),
}

/// Relógio monotônico em nanossegundos (`CLOCK_MONOTONIC`, mesma base do áudio e do
/// relógio de sistema do GStreamer).
pub fn agora_ns() -> u64 {
    #[cfg(unix)]
    {
        let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
    }
    #[cfg(not(unix))]
    {
        use std::sync::OnceLock;
        use std::time::Instant;
        static INICIO: OnceLock<Instant> = OnceLock::new();
        INICIO.get_or_init(Instant::now).elapsed().as_nanos() as u64
    }
}

/// Onde o restore token do portal é guardado: `$XDG_STATE_HOME/bifrost/<nome>.token`
/// (padrão `~/.local/state/bifrost/`).
pub fn caminho_token(nome: &str) -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    let nome: String = nome
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    Some(base.join("bifrost").join(format!("{nome}.token")))
}

/// Lê um token guardado (vazio/ausente = `None`).
pub fn ler_token(nome: &str) -> Option<String> {
    let t = std::fs::read_to_string(caminho_token(nome)?).ok()?;
    let t = t.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// Apaga o token guardado (ex.: o portal não aceitou mais).
pub fn apagar_token(nome: &str) {
    if let Some(c) = caminho_token(nome) {
        match std::fs::remove_file(&c) {
            Ok(()) => log::info!("token \"{nome}\" apagado"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log::warn!("não consegui apagar o token \"{nome}\": {e}"),
        }
    }
}

/// Guarda o token com permissão só do dono (é ele que dá acesso à tela sem perguntar).
pub fn salvar_token(nome: &str, token: &str) -> std::io::Result<()> {
    let caminho = caminho_token(nome).ok_or_else(|| std::io::Error::other("sem HOME"))?;
    if let Some(dir) = caminho.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = caminho.with_extension("tmp");
    {
        use std::io::Write;
        let mut op = std::fs::OpenOptions::new();
        op.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            op.mode(0o600);
        }
        let mut f = op.open(&tmp)?;
        f.write_all(token.as_bytes())?;
    }
    std::fs::rename(tmp, caminho)
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn token_ida_e_volta() {
        let dir = std::env::temp_dir().join(format!("bifrost-token-{}", std::process::id()));
        // Só este teste mexe nesta variável.
        std::env::set_var("XDG_STATE_HOME", &dir);
        assert_eq!(ler_token("tela/prova"), None);
        salvar_token("tela/prova", "abc-123\n").unwrap();
        assert_eq!(ler_token("tela/prova"), Some("abc-123".into()));
        apagar_token("tela/prova");
        assert_eq!(ler_token("tela/prova"), None);
        apagar_token("tela/prova");
        salvar_token("tela/prova", "abc-123\n").unwrap();
        let c = caminho_token("tela/prova").unwrap();
        assert!(c.ends_with("bifrost/tela_prova.token"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&c).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
