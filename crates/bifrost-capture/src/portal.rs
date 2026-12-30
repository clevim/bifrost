//! Portais xdg-desktop-portal: ScreenCast (tela/janela) e Camera.
//!
//! Funções `async` (rodam em qualquer executor; o `ashpd` está com o recurso `tokio`,
//! então chame de dentro de um runtime tokio).

use ashpd::desktop::camera::Camera;
use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
use ashpd::desktop::{PersistMode, ResponseError, Session};

use crate::{ler_token, salvar_token, Erro, FontePipeWire, TipoFonte};

fn erro_portal(e: ashpd::Error) -> Erro {
    match e {
        ashpd::Error::Response(ResponseError::Cancelled) => Erro::Cancelado,
        outro => Erro::Portal(outro.to_string()),
    }
}

/// O que pedir ao portal de tela.
#[derive(Debug, Clone)]
pub struct OpcoesTela {
    /// Permitir escolher monitor.
    pub monitor: bool,
    /// Permitir escolher janela.
    pub janela: bool,
    /// Cursor desenhado dentro do quadro (quem assiste vê o mouse).
    pub cursor_embutido: bool,
    /// Nome do token guardado (`None` = não guardar nem reusar, o portal sempre pergunta).
    pub nome_token: Option<String>,
}

impl Default for OpcoesTela {
    fn default() -> Self {
        Self {
            monitor: true,
            janela: true,
            cursor_embutido: true,
            nome_token: Some("tela".into()),
        }
    }
}

/// Sessão de tela aberta. Enquanto existir, o portal mantém o compartilhamento (o ícone
/// de "compartilhando tela" fica aceso). Soltar fecha a sessão.
pub struct SessaoTela {
    pub fontes: Vec<FontePipeWire>,
    /// Token novo devolvido pelo portal (já salvo em disco se `nome_token` foi dado).
    pub restore_token: Option<String>,
    proxy: Screencast,
    sessao: Session<Screencast>,
}

impl SessaoTela {
    /// Fecha a sessão no portal (também acontece ao soltar a conexão D-Bus).
    pub async fn fechar(self) -> Result<(), Erro> {
        let _ = &self.proxy;
        self.sessao.close().await.map_err(erro_portal)
    }
}

/// Pede a tela ao portal ScreenCast.
///
/// Com `nome_token`, reusa o restore token salvo da vez anterior: o portal libera a mesma
/// tela/janela **sem mostrar o diálogo**. O token é de uso único; o portal devolve um novo
/// a cada início, que é salvo por cima (`PersistMode::ExplicitlyRevoked`: vale até o
/// usuário revogar nas configurações do sistema). Se o token não servir mais (monitor
/// sumiu, janela fechou), o portal simplesmente mostra o diálogo de novo.
pub async fn pedir_tela(op: OpcoesTela) -> Result<SessaoTela, Erro> {
    let proxy = Screencast::new().await.map_err(erro_portal)?;
    let sessao = proxy
        .create_session(Default::default())
        .await
        .map_err(erro_portal)?;

    let mut tipos = SourceType::empty();
    if op.monitor {
        tipos |= SourceType::MONITOR;
    }
    if op.janela {
        tipos |= SourceType::WINDOW;
    }
    if tipos.is_empty() {
        tipos = SourceType::MONITOR;
    }
    // Só pede tipos que o portal anuncia (ex.: alguns não têm janela).
    if let Ok(disp) = proxy.available_source_types().await {
        if !(disp & tipos).is_empty() {
            tipos &= disp;
        }
    }

    let mut cursor = if op.cursor_embutido {
        CursorMode::EMBEDDED
    } else {
        CursorMode::HIDDEN
    };
    if let Ok(disp) = proxy.available_cursor_modes().await {
        if !disp.contains(cursor) {
            log::warn!("portal não oferece o modo de cursor {cursor:?}; usando o padrão dele");
            cursor = if disp.contains(CursorMode::EMBEDDED) {
                CursorMode::EMBEDDED
            } else {
                disp
            };
        }
    }

    let token = op.nome_token.as_deref().and_then(ler_token);
    let persistir = if op.nome_token.is_some() {
        PersistMode::ExplicitlyRevoked
    } else {
        PersistMode::DoNot
    };
    proxy
        .select_sources(
            &sessao,
            SelectSourcesOptions::default()
                .set_cursor_mode(cursor)
                .set_sources(tipos)
                .set_multiple(false)
                .set_persist_mode(persistir)
                .set_restore_token(token.as_deref()),
        )
        .await
        .map_err(erro_portal)?
        .response()
        .map_err(erro_portal)?;

    let resposta = proxy
        .start(&sessao, None, Default::default())
        .await
        .map_err(erro_portal)?
        .response()
        .map_err(erro_portal)?;

    let restore_token = resposta.restore_token().map(str::to_string);
    if let (Some(nome), Some(t)) = (&op.nome_token, &restore_token) {
        if let Err(e) = salvar_token(nome, t) {
            log::warn!("não consegui salvar o restore token: {e}");
        }
    }

    let fd = proxy
        .open_pipe_wire_remote(&sessao, Default::default())
        .await
        .map_err(erro_portal)?;

    let mut fontes = Vec::new();
    for s in resposta.streams() {
        let tipo = match s.source_type() {
            Some(t) if t.contains(SourceType::WINDOW) => TipoFonte::Janela,
            Some(t) if t.contains(SourceType::VIRTUAL) => TipoFonte::Virtual,
            _ => TipoFonte::Monitor,
        };
        fontes.push(FontePipeWire {
            fd: fd.try_clone()?,
            no: s.pipe_wire_node_id(),
            serial: s.pipewire_serial(),
            tamanho: s.size(),
            tipo,
        });
    }
    if fontes.is_empty() {
        return Err(Erro::Portal("o portal não devolveu nenhum stream".into()));
    }
    log::info!(
        "tela liberada: nó {} {:?} {:?} (token {})",
        fontes[0].no,
        fontes[0].tipo,
        fontes[0].tamanho,
        if restore_token.is_some() {
            "novo salvo"
        } else {
            "nenhum"
        }
    );
    Ok(SessaoTela {
        fontes,
        restore_token,
        proxy,
        sessao,
    })
}

/// Câmeras liberadas pelo portal Camera.
pub struct SessaoCamera {
    /// Uma fonte por câmera (todas compartilham o mesmo remote).
    pub cameras: Vec<(FontePipeWire, String)>,
    _proxy: Camera,
}

/// Pede acesso à câmera pelo portal. Devolve as câmeras (fonte + nome legível).
pub async fn pedir_camera() -> Result<SessaoCamera, Erro> {
    let proxy = Camera::new().await.map_err(erro_portal)?;
    proxy
        .request_access(Default::default())
        .await
        .map_err(erro_portal)?
        .response()
        .map_err(erro_portal)?;
    if !proxy.is_present().await.map_err(erro_portal)? {
        return Err(Erro::SemCamera);
    }
    let fd = proxy
        .open_pipe_wire_remote(Default::default())
        .await
        .map_err(erro_portal)?;
    // Lista os nós de câmera visíveis por esse remote (thread própria do ashpd).
    let streams = ashpd::desktop::camera::pipewire_streams(fd.try_clone()?)
        .await
        .map_err(|e| Erro::PipeWire(e.to_string()))?;
    let mut cameras = Vec::new();
    for s in streams {
        let props = s.properties();
        let nome = props
            .get("node.description")
            .or_else(|| props.get("node.nick"))
            .or_else(|| props.get("node.name"))
            .cloned()
            .unwrap_or_else(|| format!("câmera {}", s.node_id()));
        cameras.push((
            FontePipeWire {
                fd: fd.try_clone()?,
                no: s.node_id(),
                serial: None,
                tamanho: None,
                tipo: TipoFonte::Camera,
            },
            nome,
        ));
    }
    if cameras.is_empty() {
        return Err(Erro::SemCamera);
    }
    Ok(SessaoCamera {
        cameras,
        _proxy: proxy,
    })
}
