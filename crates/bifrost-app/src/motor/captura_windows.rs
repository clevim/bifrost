//! Captura no Windows: o app mostra a lista de monitores e janelas ([`listar_telas`]) e a
//! própria pipeline abre a captura (`d3d11screencapturesrc`, `mfvideosrc`).

use std::future::Future;

use bifrost_media::FonteVideo;

use super::{AlvoTela, OpcaoTela};

pub type Id = isize;

/// A imagem escolhida: a fonte para a pipeline.
pub struct Aberta {
    pub video: FonteVideo,
    pub resolucao: Option<(u32, u32)>,
    pub sessao: Option<Sessao>,
}

/// No Windows não há sessão a manter: a pipeline é dona da captura.
pub enum Sessao {}

pub async fn fechar(s: Sessao) {
    match s {}
}

/// Roda fora da thread da interface: ela é STA e o `bifrost-win` precisa de MTA.
async fn no_fundo<T: Send + 'static>(
    f: impl FnOnce() -> bifrost_win::Resultado<T> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("O Windows não listou as telas ({e})."))
}

/// Monitores (o principal primeiro) e depois as janelas.
pub async fn listar_telas() -> Result<Vec<OpcaoTela>, String> {
    let monitores = no_fundo(bifrost_win::listar_monitores).await?;
    let janelas = no_fundo(bifrost_win::listar_janelas).await?;
    let meu = std::process::id();
    let monitores = monitores.into_iter().enumerate().map(|(i, m)| OpcaoTela {
        alvo: AlvoTela::Monitor(m.id),
        rotulo: format!(
            "Monitor {}{}",
            i + 1,
            if m.principal { " (principal)" } else { "" }
        ),
        detalhe: format!("{}×{}", m.largura, m.altura),
        minimizada: false,
        miniatura: None,
    });
    let janelas = janelas
        .into_iter()
        .filter(|j| j.pid != meu)
        .map(|j| OpcaoTela {
            alvo: AlvoTela::Janela(j.id),
            rotulo: j.titulo,
            detalhe: if j.minimizada {
                format!("{} · minimizada", j.programa)
            } else {
                j.programa
            },
            minimizada: j.minimizada,
            miniatura: None,
        });
    Ok(monitores.chain(janelas).collect())
}

pub async fn miniatura(alvo: AlvoTela) -> Option<iced::widget::image::Handle> {
    let a = match alvo {
        AlvoTela::Monitor(id) => bifrost_win::AlvoTela::Monitor(id),
        AlvoTela::Janela(id) => bifrost_win::AlvoTela::Janela(id),
    };
    match tokio::task::spawn_blocking(move || bifrost_win::miniatura(a, 480)).await {
        Ok(Ok(m)) => m.map(|m| iced::widget::image::Handle::from_rgba(m.largura, m.altura, m.rgba)),
        Ok(Err(e)) => {
            log::debug!("miniatura: {e}");
            None
        }
        Err(_) => None,
    }
}

pub async fn abrir_tela(
    alvo: Option<AlvoTela>,
    _cancelar: impl Future<Output = ()>,
    avisar: impl Fn(&'static str) + Send + Sync + 'static,
) -> Result<Aberta, String> {
    avisar("Abrindo a tela…");
    let (video, resolucao) = match alvo {
        Some(AlvoTela::Janela(id)) => (FonteVideo::Janela(id), None),
        outro => {
            let monitores = no_fundo(bifrost_win::listar_monitores).await?;
            let m = match outro {
                Some(AlvoTela::Monitor(id)) => monitores.iter().find(|m| m.id == id),
                _ => monitores.first(),
            }
            .ok_or("Esse monitor não está mais ligado.")?;
            (
                FonteVideo::Monitor(m.id),
                Some((m.largura.max(0) as u32, m.altura.max(0) as u32)),
            )
        }
    };
    Ok(Aberta {
        video,
        resolucao,
        sessao: None,
    })
}

pub async fn abrir_camera(_cancelar: impl Future<Output = ()>) -> Result<Aberta, String> {
    Ok(Aberta {
        video: FonteVideo::CameraWindows,
        resolucao: None,
        sessao: None,
    })
}
