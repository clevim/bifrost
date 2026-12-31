//! Captura no Linux, sempre por um nó do PipeWire. No KDE o app mostra a própria lista e
//! pede o nó direto ao KWin; nos outros ambientes (ou se o KWin recusar) quem pergunta e
//! entrega é o portal do sistema (xdg-desktop-portal).

use std::future::Future;

use bifrost_capture::kwin;
use bifrost_media::FonteVideo;

use super::{AlvoTela, OpcaoTela};

pub type Id = String;

/// A imagem aberta: a fonte para a pipeline e a sessão (mantém o acesso).
pub struct Aberta {
    pub video: FonteVideo,
    pub resolucao: Option<(u32, u32)>,
    pub sessao: Option<Sessao>,
}

pub enum Sessao {
    Tela(bifrost_capture::SessaoTela),
    Kwin(kwin::SessaoKwin),
    Camera(bifrost_capture::SessaoCamera),
}

pub async fn fechar(s: Sessao) {
    match s {
        Sessao::Tela(s) => {
            let _ = s.fechar().await;
        }
        Sessao::Kwin(s) => drop(s),
        Sessao::Camera(s) => drop(s),
    }
}

/// Quanto esperar o KWin antes de desistir.
const PRAZO_KWIN: std::time::Duration = std::time::Duration::from_secs(5);

async fn no_kwin<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, bifrost_capture::Erro> + Send + 'static,
) -> Result<T, String> {
    tokio::time::timeout(PRAZO_KWIN, tokio::task::spawn_blocking(f))
        .await
        .map_err(|_| "o KWin não respondeu".to_string())?
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

/// Vazia fora do KDE ou sem permissão do KWin: aí o portal pergunta.
pub async fn listar_telas() -> Result<Vec<OpcaoTela>, String> {
    let v = no_kwin(kwin::listar).await.unwrap_or_else(|e| {
        log::info!("telas: sem a lista do KWin ({e}); quem pergunta é o portal");
        Vec::new()
    });
    Ok(v.into_iter()
        .map(|o| OpcaoTela {
            alvo: match o.alvo {
                kwin::Alvo::Tela(n) => AlvoTela::Monitor(n),
                kwin::Alvo::Janela(u) => AlvoTela::Janela(u),
            },
            rotulo: o.titulo,
            detalhe: o.detalhe,
            // O KWin transmite até janela minimizada.
            minimizada: false,
            miniatura: None,
        })
        .collect())
}

fn alvo_kwin(a: AlvoTela) -> kwin::Alvo {
    match a {
        AlvoTela::Monitor(n) => kwin::Alvo::Tela(n),
        AlvoTela::Janela(u) => kwin::Alvo::Janela(u),
    }
}

pub async fn miniatura(alvo: AlvoTela) -> Option<iced::widget::image::Handle> {
    // Cada foto vem em tamanho cheio (8 MB num monitor 1080p): poucas por vez.
    static VEZ: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(3);
    let _vez = VEZ.acquire().await.ok()?;
    let alvo = alvo_kwin(alvo);
    let foto = kwin::miniatura(&alvo, 480);
    match tokio::time::timeout(PRAZO_KWIN, foto).await {
        Ok(Ok(m)) => Some(iced::widget::image::Handle::from_rgba(
            m.largura, m.altura, m.rgba,
        )),
        Ok(Err(e)) => {
            log::debug!("miniatura: {e}");
            None
        }
        Err(_) => None,
    }
}

/// O que pedir ao portal de tela: monitor ou janela, cursor no quadro e **sem guardar
/// a escolha**. Com um restore token (`PersistMode` 2), o portal do KDE/GNOME libera a
/// mesma tela de novo sem mostrar a janela de escolha, e a pessoa não tem como escolher
/// outra coisa ao clicar em "Compartilhar" (o Discord pergunta toda vez). O token "tela"
/// que a versão 0.2.0 guardava é apagado: ele dá acesso à tela sem perguntar.
fn opcoes_tela() -> bifrost_capture::OpcoesTela {
    bifrost_capture::apagar_token("tela");
    bifrost_capture::OpcoesTela {
        nome_token: None,
        ..Default::default()
    }
}

/// Abre a tela escolhida na lista ou, sem escolha, pede ao portal. `avisar` recebe o que
/// dizer à pessoa enquanto espera.
pub async fn abrir_tela(
    alvo: Option<AlvoTela>,
    cancelar: impl Future<Output = ()>,
    avisar: impl Fn(&'static str) + Send + Sync + 'static,
) -> Result<Aberta, String> {
    if let Some(a) = alvo {
        avisar("Abrindo a tela…");
        let a = alvo_kwin(a);
        let s = tokio::select! {
            r = no_kwin(move || kwin::abrir(&a)) => {
                r.map_err(|e| format!("Não deu para abrir essa tela: {e}."))?
            }
            _ = cancelar => return Err("cancelado".into()),
        };
        let fd = s.fd().map_err(|e| e.to_string())?;
        return Ok(Aberta {
            video: FonteVideo::PipeWire { fd, no: s.no },
            resolucao: s.tamanho,
            sessao: Some(Sessao::Kwin(s)),
        });
    }
    avisar(TEXTO_ESCOLHER_TELA);
    let s = bifrost_capture::pedir_tela_com(
        opcoes_tela(),
        bifrost_capture::Prazos::default(),
        cancelar,
        move |passo| {
            if passo == bifrost_capture::Passo::Demorando {
                avisar(TEXTO_JANELA_DEMORANDO);
            }
        },
    )
    .await
    .map_err(explicar_portal_tela)?;
    let f = s
        .fontes
        .first()
        .ok_or("O portal não devolveu nenhuma tela.")?;
    let resolucao = f.tamanho.map(|(w, h)| (w.max(0) as u32, h.max(0) as u32));
    let fd = f.duplicar_fd().map_err(|e| e.to_string())?;
    let video = FonteVideo::PipeWire { fd, no: f.no };
    Ok(Aberta {
        video,
        resolucao,
        sessao: Some(Sessao::Tela(s)),
    })
}

/// O erro do portal de tela em palavras para a pessoa.
fn explicar_portal_tela(e: bifrost_capture::Erro) -> String {
    use bifrost_capture::Erro as E;
    match e {
        E::Cancelado => "Você cancelou a escolha da tela.".into(),
        E::SemResposta("escolher a tela") => {
            "Ninguém escolheu a tela a tempo; a janela de escolha foi fechada. Tente de novo."
                .into()
        }
        E::SemResposta(passo) => format!(
            "O portal de tela do sistema não respondeu ({passo}). Confira se o \
             xdg-desktop-portal (e o xdg-desktop-portal-kde ou o do seu ambiente) está \
             rodando e tente de novo."
        ),
        outro => format!("O portal de tela falhou: {outro}"),
    }
}

/// O erro da câmera em palavras para a pessoa.
fn explicar_camera(e: bifrost_capture::Erro) -> String {
    use bifrost_capture::Erro as E;
    match e {
        E::SemCamera => "Nenhuma câmera encontrada.".into(),
        E::Cancelado => "A câmera não foi liberada. Libere o acesso à câmera nas \
                         configurações de privacidade do sistema e tente de novo."
            .into(),
        E::SemResposta(passo) => {
            format!("O sistema não respondeu ao abrir a câmera ({passo}).")
        }
        outro => format!("Não deu para abrir a câmera: {outro}"),
    }
}

const TEXTO_ESCOLHER_TELA: &str = "Escolha a tela na janela do sistema…";
const TEXTO_JANELA_DEMORANDO: &str = "A janela de escolha não apareceu? Procure por ela na barra de tarefas: ela pode ter aberto atrás desta.";

pub async fn abrir_camera(cancelar: impl Future<Output = ()>) -> Result<Aberta, String> {
    let r = tokio::select! {
        r = bifrost_capture::pedir_camera() => r,
        _ = cancelar => return Err("cancelado".into()),
    };
    match r {
        Ok(s) => {
            let (f, nome) = s.cameras.first().ok_or("Nenhuma câmera encontrada.")?;
            log::info!(
                "câmera: usando \"{nome}\" (nó {}, {:?}; {} câmera(s))",
                f.no,
                s.origem,
                s.cameras.len()
            );
            let fd = f.duplicar_fd().map_err(|e| e.to_string())?;
            Ok(Aberta {
                video: FonteVideo::PipeWire { fd, no: f.no },
                resolucao: None,
                sessao: Some(Sessao::Camera(s)),
            })
        }
        // Sem nó de câmera no PipeWire (ex.: sem o monitor V4L2 do WirePlumber): o
        // dispositivo V4L2 direto. Não é contornar uma recusa: recusa é `Cancelado`.
        Err(bifrost_capture::Erro::SemCamera) => {
            let Some(dev) = bifrost_capture::cameras_v4l2().into_iter().next() else {
                log::info!("câmera: nenhuma no PipeWire nem em /dev/video*");
                return Err(explicar_camera(bifrost_capture::Erro::SemCamera));
            };
            log::info!(
                "câmera: nenhuma no PipeWire; usando V4L2 \"{}\" ({})",
                dev.nome,
                dev.caminho.display()
            );
            Ok(Aberta {
                video: FonteVideo::V4l2 {
                    dispositivo: dev.caminho.display().to_string(),
                },
                resolucao: None,
                sessao: None,
            })
        }
        Err(e) => Err(explicar_camera(e)),
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn mensagens_do_portal() {
        use bifrost_capture::Erro as E;
        assert!(explicar_portal_tela(E::Cancelado).contains("cancelou"));
        assert!(explicar_portal_tela(E::SemResposta("escolher a tela")).contains("a tempo"));
        assert!(explicar_portal_tela(E::SemResposta("criar a sessão")).contains("não respondeu"));
        assert!(explicar_camera(E::Cancelado).contains("não foi liberada"));
        assert_eq!(explicar_camera(E::SemCamera), "Nenhuma câmera encontrada.");
    }
}
