//! Portais xdg-desktop-portal: ScreenCast (tela/janela) e Camera.
//!
//! Funções `async` que precisam de um runtime **tokio** (o `ashpd` está com o recurso
//! `tokio`: a conexão D-Bus dele é única no processo e fica presa ao runtime em que foi
//! criada, então use sempre o mesmo runtime, vivo enquanto o programa usar o portal).
//!
//! Cada passo é registrado no log (`info`), sem dados sensíveis: o restore token nunca
//! aparece, só se havia um guardado.

use ashpd::desktop::camera::Camera;
use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};
use ashpd::desktop::{PersistMode, ResponseError, Session};

use std::collections::HashMap;
use std::future::Future;
use std::os::fd::{AsRawFd, OwnedFd};
use std::pin::Pin;
use std::time::Duration;

use gstreamer as gst;
use gstreamer::prelude::*;

use crate::{apagar_token, ler_token, salvar_token, Erro, FontePipeWire, TipoFonte};

fn erro_portal(e: ashpd::Error) -> Erro {
    match e {
        ashpd::Error::Response(ResponseError::Cancelled) => Erro::Cancelado,
        ashpd::Error::Response(ResponseError::Other) => {
            Erro::Portal("o portal respondeu que não deu certo, sem dizer o motivo".into())
        }
        outro => Erro::Portal(outro.to_string()),
    }
}

/// Uma chamada ao portal que não envolve a pessoa: tem que voltar em `prazo`.
async fn com_prazo<T>(
    prazo: Duration,
    passo: &'static str,
    f: impl Future<Output = Result<T, ashpd::Error>>,
) -> Result<T, Erro> {
    match tokio::time::timeout(prazo, f).await {
        Ok(r) => r.map_err(erro_portal),
        Err(_) => {
            log::warn!("portal: sem resposta em {prazo:?} ({passo})");
            Err(Erro::SemResposta(passo))
        }
    }
}

/// Quanto esperar o portal.
#[derive(Debug, Clone, Copy)]
pub struct Prazos {
    /// Chamadas que não mostram nada à pessoa (criar sessão, abrir o remote...).
    pub chamada: Duration,
    /// Depois disso com a janela de escolha aberta, avisa [`Passo::Demorando`].
    pub aviso: Duration,
    /// Limite para a pessoa escolher; depois a sessão é fechada (a janela some).
    pub escolha: Duration,
}

impl Default for Prazos {
    fn default() -> Self {
        Self {
            chamada: Duration::from_secs(15),
            aviso: Duration::from_secs(10),
            escolha: Duration::from_secs(5 * 60),
        }
    }
}

/// Em que ponto o pedido está (para a interface dizer o que esperar).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Passo {
    /// A janela de escolha do sistema deve estar aberta (ou o token liberou direto).
    Escolhendo,
    /// A janela está aberta há [`Prazos::aviso`] sem resposta.
    Demorando,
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
/// de "compartilhando tela" fica aceso).
///
/// Prefira [`SessaoTela::fechar`]. Soltar sem fechar também pede o fechamento ao portal
/// (numa tarefa no runtime em que a sessão foi criada): a conexão D-Bus do `ashpd` vive
/// o programa todo, então sem isso a sessão ficaria aberta até o app sair.
pub struct SessaoTela {
    pub fontes: Vec<FontePipeWire>,
    /// Token novo devolvido pelo portal (já salvo em disco se `nome_token` foi dado).
    pub restore_token: Option<String>,
    proxy: Screencast,
    sessao: Option<Session<Screencast>>,
    runtime: tokio::runtime::Handle,
}

impl SessaoTela {
    /// Fecha a sessão no portal.
    pub async fn fechar(mut self) -> Result<(), Erro> {
        let _ = &self.proxy;
        match self.sessao.take() {
            Some(s) => fechar_sessao(s, "fim da transmissão").await,
            None => Ok(()),
        }
    }

    /// Mais um remote do PipeWire para os nós desta sessão (cada consumidor precisa do
    /// seu: dois `pipewiresrc` no mesmo socket se atrapalham).
    pub async fn novo_remote(&self) -> Result<OwnedFd, Erro> {
        let Some(s) = &self.sessao else {
            return Err(Erro::Portal("sessão já fechada".into()));
        };
        com_prazo(
            Prazos::default().chamada,
            "abrir o remote do PipeWire",
            self.proxy.open_pipe_wire_remote(s, Default::default()),
        )
        .await
    }
}

impl Drop for SessaoTela {
    fn drop(&mut self) {
        if let Some(s) = self.sessao.take() {
            self.runtime.spawn(async move {
                let _ = fechar_sessao(s, "sessão solta sem fechar").await;
            });
        }
    }
}

async fn fechar_sessao(s: Session<Screencast>, motivo: &str) -> Result<(), Erro> {
    log::info!("portal de tela: fechando a sessão ({motivo})");
    match tokio::time::timeout(Duration::from_secs(3), s.close()).await {
        Ok(Ok(())) => Ok(()),
        // O portal já fecha sozinho a sessão de um Start cancelado ou que falhou.
        Ok(Err(e)) => {
            log::info!("portal de tela: fechar a sessão: {e} (já estava fechada?)");
            Ok(())
        }
        Err(_) => {
            log::warn!("portal de tela: fechar a sessão não respondeu em 3 s");
            Err(Erro::SemResposta("fechar a sessão"))
        }
    }
}

/// Pede a tela ao portal ScreenCast, com os prazos padrão e sem cancelamento.
pub async fn pedir_tela(op: OpcoesTela) -> Result<SessaoTela, Erro> {
    pedir_tela_com(op, Prazos::default(), std::future::pending(), |_| {}).await
}

/// Pede a tela ao portal ScreenCast.
///
/// Com `nome_token`, reusa o restore token salvo da vez anterior: o portal libera a mesma
/// tela/janela **sem mostrar o diálogo**. O token é de uso único; o portal devolve um novo
/// a cada início, que é salvo por cima (`PersistMode::ExplicitlyRevoked`: vale até o
/// usuário revogar nas configurações do sistema). Se o portal recusar o pedido com o
/// token, o token é apagado e o pedido é refeito uma vez sem ele (aí o diálogo aparece).
///
/// Quando `cancelar` termina (a pessoa clicou em Cancelar), a sessão é fechada no portal,
/// o que fecha a janela de escolha (spec do `org.freedesktop.portal.Session.Close`), e
/// volta [`Erro::Cancelado`]. A sessão também é fechada em qualquer outro erro.
pub async fn pedir_tela_com(
    op: OpcoesTela,
    prazos: Prazos,
    cancelar: impl Future<Output = ()>,
    mut passo: impl FnMut(Passo),
) -> Result<SessaoTela, Erro> {
    let mut cancelar = std::pin::pin!(cancelar);
    let token = op.nome_token.as_deref().and_then(ler_token);
    let tinha_token = token.is_some();
    match tentativa(&op, token, prazos, cancelar.as_mut(), &mut passo).await {
        Err(Erro::Portal(e)) if tinha_token => {
            log::warn!(
                "portal de tela: o pedido com o token guardado falhou ({e}); apagando o \
                 token e pedindo de novo com a janela de escolha"
            );
            if let Some(nome) = &op.nome_token {
                apagar_token(nome);
            }
            tentativa(&op, None, prazos, cancelar, &mut passo).await
        }
        r => r,
    }
}

async fn tentativa(
    op: &OpcoesTela,
    token: Option<String>,
    prazos: Prazos,
    mut cancelar: Pin<&mut impl Future<Output = ()>>,
    passo: &mut impl FnMut(Passo),
) -> Result<SessaoTela, Erro> {
    log::info!("portal de tela: conectando ao xdg-desktop-portal");
    let proxy = tokio::select! {
        r = com_prazo(prazos.chamada, "conectar ao portal de tela", Screencast::new()) => r?,
        _ = cancelar.as_mut() => return Err(Erro::Cancelado),
    };
    log::info!("portal de tela: versão {} da interface", proxy.version());
    let sessao = tokio::select! {
        r = com_prazo(prazos.chamada, "criar a sessão", proxy.create_session(Default::default())) => r?,
        _ = cancelar.as_mut() => return Err(Erro::Cancelado),
    };
    log::info!("portal de tela: sessão criada");

    let r = tokio::select! {
        r = escolher(&proxy, &sessao, op, token, prazos, passo) => r,
        _ = cancelar.as_mut() => {
            log::info!("portal de tela: cancelado por quem pediu");
            Err(Erro::Cancelado)
        }
    };
    match r {
        Ok((fontes, restore_token)) => Ok(SessaoTela {
            fontes,
            restore_token,
            proxy,
            sessao: Some(sessao),
            runtime: tokio::runtime::Handle::current(),
        }),
        Err(e) => {
            // Fecha a janela de escolha (se ainda aberta) e a sessão no portal.
            let _ = fechar_sessao(sessao, "pedido não terminou").await;
            Err(e)
        }
    }
}

/// O que pedir ao portal, dado o que ele anuncia.
pub(crate) fn tipos_e_cursor(
    op: &OpcoesTela,
    tipos_disp: Option<SourceType>,
    cursores_disp: Option<CursorMode>,
) -> (SourceType, CursorMode) {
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
    if let Some(disp) = tipos_disp {
        if !(disp & tipos).is_empty() {
            tipos &= disp;
        }
    }
    let mut cursor = if op.cursor_embutido {
        CursorMode::EMBEDDED
    } else {
        CursorMode::HIDDEN
    };
    if let Some(disp) = cursores_disp {
        if !disp.contains(cursor) {
            log::warn!("portal não oferece o modo de cursor {cursor:?}; usando o padrão dele");
            cursor = if disp.contains(CursorMode::EMBEDDED) {
                CursorMode::EMBEDDED
            } else if disp.contains(CursorMode::HIDDEN) {
                CursorMode::HIDDEN
            } else if disp.contains(CursorMode::METADATA) {
                CursorMode::METADATA
            } else {
                // Nada anunciado: deixa o portal decidir pelo padrão (oculto).
                CursorMode::HIDDEN
            };
        }
    }
    (tipos, cursor)
}

async fn escolher(
    proxy: &Screencast,
    sessao: &Session<Screencast>,
    op: &OpcoesTela,
    token: Option<String>,
    prazos: Prazos,
    passo: &mut impl FnMut(Passo),
) -> Result<(Vec<FontePipeWire>, Option<String>), Erro> {
    let tipos_disp = proxy.available_source_types().await.ok();
    let cursores_disp = proxy.available_cursor_modes().await.ok();
    let (tipos, cursor) = tipos_e_cursor(op, tipos_disp, cursores_disp);
    let persistir = if op.nome_token.is_some() {
        PersistMode::ExplicitlyRevoked
    } else {
        PersistMode::DoNot
    };
    log::info!(
        "portal de tela: escolhendo fontes {tipos:?} (anunciadas {tipos_disp:?}), cursor \
         {cursor:?}, guardar {persistir:?}, token guardado: {}",
        if token.is_some() { "sim" } else { "não" }
    );
    com_prazo(
        prazos.chamada,
        "escolher as fontes (SelectSources)",
        async {
            proxy
                .select_sources(
                    sessao,
                    SelectSourcesOptions::default()
                        .set_cursor_mode(cursor)
                        .set_sources(tipos)
                        .set_multiple(false)
                        .set_persist_mode(persistir)
                        .set_restore_token(token.as_deref()),
                )
                .await?
                .response()
        },
    )
    .await?;

    // Start: aqui o portal mostra a janela de escolha (ou libera direto com o token).
    log::info!("portal de tela: esperando a escolha (Start)");
    passo(Passo::Escolhendo);
    let start = async {
        proxy
            .start(sessao, None, Default::default())
            .await?
            .response()
    };
    let mut start = std::pin::pin!(start);
    let resposta = tokio::select! {
        r = &mut start => r.map_err(erro_portal),
        _ = tokio::time::sleep(prazos.aviso) => {
            log::info!(
                "portal de tela: a janela de escolha está aberta há {:?} sem resposta",
                prazos.aviso
            );
            passo(Passo::Demorando);
            match tokio::time::timeout(prazos.escolha.saturating_sub(prazos.aviso), start).await {
                Ok(r) => r.map_err(erro_portal),
                Err(_) => {
                    log::warn!("portal de tela: ninguém escolheu em {:?}", prazos.escolha);
                    Err(Erro::SemResposta("escolher a tela"))
                }
            }
        }
    };
    let resposta = match resposta {
        Ok(r) => r,
        Err(Erro::Cancelado) => {
            log::info!("portal de tela: a pessoa fechou a janela de escolha");
            return Err(Erro::Cancelado);
        }
        Err(e) => return Err(e),
    };
    log::info!(
        "portal de tela: escolha feita, {} fonte(s), token novo: {}",
        resposta.streams().len(),
        if resposta.restore_token().is_some() {
            "sim"
        } else {
            "não"
        }
    );

    let restore_token = resposta.restore_token().map(str::to_string);
    if let Some(nome) = &op.nome_token {
        match &restore_token {
            Some(t) => {
                if let Err(e) = salvar_token(nome, t) {
                    log::warn!("não consegui salvar o restore token: {e}");
                }
            }
            // O token antigo já foi gasto: não adianta guardá-lo.
            None => apagar_token(nome),
        }
    }

    let fd = com_prazo(
        prazos.chamada,
        "abrir o remote do PipeWire",
        proxy.open_pipe_wire_remote(sessao, Default::default()),
    )
    .await?;
    log::info!("portal de tela: remote do PipeWire aberto");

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
        "tela liberada: nó {} {:?} {:?}",
        fontes[0].no,
        fontes[0].tipo,
        fontes[0].tamanho,
    );
    Ok((fontes, restore_token))
}

// ---------------------------------------------------------------- câmera

/// Por onde a câmera foi aberta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrigemCamera {
    /// Portal `org.freedesktop.portal.Camera` (o caminho certo: respeita a permissão do
    /// sistema e só mostra os nós de câmera).
    Portal,
    /// Socket do PipeWire direto (reserva quando o portal não existe nesta sessão).
    PipeWire,
}

/// Câmeras liberadas.
pub struct SessaoCamera {
    /// Uma fonte por câmera. Todas usam o mesmo remote, aberto só para a transmissão:
    /// para outro consumidor ao mesmo tempo, peça [`SessaoCamera::novo_remote`].
    pub cameras: Vec<(FontePipeWire, String)>,
    pub origem: OrigemCamera,
    proxy: Option<Camera>,
}

impl SessaoCamera {
    /// Mais um remote do PipeWire com acesso às câmeras (cada `pipewiresrc` precisa do
    /// seu: o protocolo do PipeWire é um cliente por socket, e um segundo cliente no
    /// mesmo socket reinicia o primeiro).
    pub async fn novo_remote(&self) -> Result<OwnedFd, Erro> {
        match &self.proxy {
            Some(p) => {
                com_prazo(
                    Prazos::default().chamada,
                    "abrir o remote da câmera",
                    p.open_pipe_wire_remote(Default::default()),
                )
                .await
            }
            None => conectar_pipewire(),
        }
    }
}

/// O portal de câmera existe nesta sessão? `Err` = sem portal (vale a reserva);
/// `Ok(None)` = existe, mas não há câmera.
async fn camera_do_portal(prazos: Prazos) -> Result<Option<Camera>, Erro> {
    let proxy = com_prazo(
        prazos.chamada,
        "conectar ao portal de câmera",
        Camera::new(),
    )
    .await?;
    let presente = com_prazo(prazos.chamada, "ver se há câmera", proxy.is_present()).await?;
    log::info!(
        "portal de câmera: versão {}, câmera presente: {presente}",
        proxy.version()
    );
    Ok(presente.then_some(proxy))
}

/// Pede acesso à câmera. Devolve as câmeras (fonte + nome legível).
///
/// 1. Portal `org.freedesktop.portal.Camera`, quando existe: é ele quem decide a
///    permissão (no KDE/GNOME, a pessoa pode negar ou revogar nas configurações). Uma
///    recusa vira [`Erro::Cancelado`] e **não** cai na reserva: contornar a recusa da
///    pessoa seria errado.
/// 2. Sem o portal (o xdg-desktop-portal só exporta a interface Camera quando há um
///    backend de "Access" para perguntar, o que falta em alguns setups de Hyprland/wlroots;
///    ou não há xdg-desktop-portal), o socket do PipeWire direto, com o mesmo filtro de
///    nós de câmera.
///
/// Sem nenhum nó de câmera no PipeWire, [`Erro::SemCamera`] (quem chama pode tentar o
/// V4L2, [`crate::cameras_v4l2`]).
pub async fn pedir_camera() -> Result<SessaoCamera, Erro> {
    let prazos = Prazos::default();
    match camera_do_portal(prazos).await {
        Ok(None) => {
            log::info!("portal de câmera: o PipeWire não tem nenhuma câmera");
            Err(Erro::SemCamera)
        }
        Ok(Some(proxy)) => {
            log::info!("portal de câmera: pedindo acesso (AccessCamera)");
            com_prazo(prazos.escolha, "liberar a câmera", async {
                proxy.request_access(Default::default()).await?.response()
            })
            .await
            .inspect_err(|e| log::info!("portal de câmera: acesso não liberado: {e}"))?;
            log::info!("portal de câmera: acesso liberado");
            let lista = com_prazo(
                prazos.chamada,
                "abrir o remote da câmera",
                proxy.open_pipe_wire_remote(Default::default()),
            )
            .await?;
            let cameras = listar_cameras(lista).await?;
            let sessao = SessaoCamera {
                cameras: Vec::new(),
                origem: OrigemCamera::Portal,
                proxy: Some(proxy),
            };
            completar(sessao, cameras).await
        }
        Err(e) => {
            log::info!("portal de câmera indisponível ({e}); usando o PipeWire direto (reserva)");
            let cameras = listar_cameras(conectar_pipewire()?).await?;
            let sessao = SessaoCamera {
                cameras: Vec::new(),
                origem: OrigemCamera::PipeWire,
                proxy: None,
            };
            completar(sessao, cameras).await
        }
    }
}

/// Liga a lista de nós ao remote da transmissão (um remote novo, só dela).
async fn completar(
    mut sessao: SessaoCamera,
    cameras: Vec<(u32, String)>,
) -> Result<SessaoCamera, Erro> {
    if cameras.is_empty() {
        log::info!("câmera: nenhum nó de câmera visível ({:?})", sessao.origem);
        return Err(Erro::SemCamera);
    }
    for (no, nome) in &cameras {
        log::info!("câmera: nó {no} \"{nome}\" ({:?})", sessao.origem);
    }
    let fd = sessao.novo_remote().await?;
    for (no, nome) in cameras {
        sessao.cameras.push((
            FontePipeWire {
                fd: fd.try_clone()?,
                no,
                serial: None,
                tamanho: None,
                tipo: TipoFonte::Camera,
            },
            nome,
        ));
    }
    Ok(sessao)
}

/// Caminho do socket do PipeWire, como a libpipewire procura (`PIPEWIRE_REMOTE`, em
/// `PIPEWIRE_RUNTIME_DIR` ou `XDG_RUNTIME_DIR`, padrão `pipewire-0`).
pub(crate) fn socket_pipewire(
    remoto: Option<&str>,
    dir_pw: Option<&str>,
    dir_xdg: Option<&str>,
) -> Option<std::path::PathBuf> {
    let nome = remoto.filter(|s| !s.is_empty()).unwrap_or("pipewire-0");
    let nome = std::path::Path::new(nome);
    if nome.is_absolute() {
        return Some(nome.to_path_buf());
    }
    let dir = dir_pw
        .filter(|s| !s.is_empty())
        .or(dir_xdg.filter(|s| !s.is_empty()))?;
    Some(std::path::Path::new(dir).join(nome))
}

/// Uma conexão nova ao PipeWire, para o `pipewiresrc fd=`.
fn conectar_pipewire() -> Result<OwnedFd, Erro> {
    let var = |k: &str| std::env::var(k).ok();
    let caminho = socket_pipewire(
        var("PIPEWIRE_REMOTE").as_deref(),
        var("PIPEWIRE_RUNTIME_DIR").as_deref(),
        var("XDG_RUNTIME_DIR").as_deref(),
    )
    .ok_or_else(|| Erro::PipeWire("sem XDG_RUNTIME_DIR para achar o PipeWire".into()))?;
    let s = std::os::unix::net::UnixStream::connect(&caminho)
        .map_err(|e| Erro::PipeWire(format!("{}: {e}", caminho.display())))?;
    Ok(OwnedFd::from(s))
}

/// Lista as câmeras do remote (fora do laço do tokio: o provedor faz idas e voltas
/// bloqueantes ao PipeWire). O remote é só desta listagem e fecha no fim.
async fn listar_cameras(fd: OwnedFd) -> Result<Vec<(u32, String)>, Erro> {
    let t = tokio::task::spawn_blocking(move || cameras_do_remote(&fd));
    match tokio::time::timeout(Duration::from_secs(10), t).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => Err(Erro::PipeWire(format!("a listagem das câmeras parou: {e}"))),
        Err(_) => Err(Erro::SemResposta("listar as câmeras no PipeWire")),
    }
}

/// Nós de câmera (`media.role = Camera`) visíveis pelo remote `fd`, com nome legível.
/// Usa o `pipewiredeviceprovider` do GStreamer (plugin `gst-plugin-pipewire`, o mesmo do
/// `pipewiresrc`) com a propriedade `fd`: o mesmo filtro que o ashpd fazia com o
/// pipewire-rs, sem o crate `pipewire`.
fn cameras_do_remote(fd: &OwnedFd) -> Result<Vec<(u32, String)>, Erro> {
    gst::init().map_err(|e| Erro::PipeWire(e.to_string()))?;
    let provedor =
        gst::DeviceProviderFactory::by_name("pipewiredeviceprovider").ok_or_else(|| {
            Erro::PipeWire(
                "pipewiredeviceprovider não encontrado (pacote gst-plugin-pipewire)".into(),
            )
        })?;
    if provedor.find_property("fd").is_none() {
        return Err(Erro::PipeWire(
            "pipewiredeviceprovider antigo, sem a propriedade fd".into(),
        ));
    }
    // Só o número: o provedor duplica o fd para a conexão dele.
    provedor.set_property("fd", fd.as_raw_fd());
    let mut vistos = std::collections::HashSet::new();
    let mut cameras = Vec::new();
    for dev in provedor.devices() {
        let props: HashMap<String, String> = dev
            .properties()
            .map(|st| {
                st.iter()
                    .filter_map(|(k, v)| Some((k.to_string(), v.get::<String>().ok()?)))
                    .collect()
            })
            .unwrap_or_default();
        let Some(no) = no_camera(
            &props,
            dev.find_property("id").map(|_| dev.property::<u32>("id")),
        ) else {
            continue;
        };
        if vistos.insert(no) {
            let nome = nome_camera(&props).unwrap_or_else(|| dev.display_name().to_string());
            cameras.push((no, nome));
        }
    }
    Ok(cameras)
}

/// Id do nó, se as propriedades são de uma câmera.
fn no_camera(props: &HashMap<String, String>, id_dev: Option<u32>) -> Option<u32> {
    if props.get("media.role").map(String::as_str) != Some("Camera") {
        return None;
    }
    id_dev
        .filter(|id| *id != u32::MAX)
        .or_else(|| props.get("object.id").and_then(|s| s.parse().ok()))
}

/// Nome legível da câmera, na mesma ordem de preferência de antes.
fn nome_camera(props: &HashMap<String, String>) -> Option<String> {
    ["node.description", "node.nick", "node.name"]
        .iter()
        .find_map(|k| props.get(*k).filter(|s| !s.is_empty()).cloned())
}

#[cfg(test)]
mod testes {
    use super::*;

    fn props(pares: &[(&str, &str)]) -> HashMap<String, String> {
        pares
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn so_camera_entra() {
        let cam = props(&[
            ("media.role", "Camera"),
            ("media.class", "Video/Source"),
            ("object.id", "57"),
            ("node.description", "HD Webcam C270"),
            ("node.name", "v4l2_input.pci-0000_00_14.0-usb-0_1_1.0"),
        ]);
        assert_eq!(no_camera(&cam, Some(57)), Some(57));
        assert_eq!(no_camera(&cam, None), Some(57));
        assert_eq!(nome_camera(&cam).as_deref(), Some("HD Webcam C270"));
        let tela = props(&[("media.class", "Video/Source"), ("object.id", "60")]);
        assert_eq!(no_camera(&tela, Some(60)), None);
        let so_nome = props(&[("media.role", "Camera"), ("node.name", "cam0")]);
        assert_eq!(nome_camera(&so_nome).as_deref(), Some("cam0"));
        assert_eq!(no_camera(&so_nome, None), None);
    }

    #[tokio::test]
    async fn listar_com_remote_que_nao_responde_volta_em_10_s() {
        // Um "remote" que não é o PipeWire: o provedor do GStreamer pode ficar esperando
        // para sempre (aconteceu aqui, de vez em quando). `listar_cameras` tem que voltar
        // assim mesmo, com erro ou lista, e nunca travar quem pediu.
        let f = OwnedFd::from(std::fs::File::open("/dev/null").unwrap());
        let r = tokio::time::timeout(Duration::from_secs(15), listar_cameras(f)).await;
        assert!(r.is_ok(), "listar_cameras travou");
    }

    #[test]
    fn caminho_do_socket() {
        let p = |r, d, x| socket_pipewire(r, d, x).map(|p| p.display().to_string());
        assert_eq!(
            p(None, None, Some("/run/user/1000")).as_deref(),
            Some("/run/user/1000/pipewire-0")
        );
        assert_eq!(
            p(Some("pw-1"), Some("/tmp/pw"), Some("/run/user/1000")).as_deref(),
            Some("/tmp/pw/pw-1")
        );
        assert_eq!(
            p(Some("/abs/sock"), None, None).as_deref(),
            Some("/abs/sock")
        );
        assert_eq!(p(Some(""), None, Some("")).as_deref(), None);
    }

    #[test]
    fn tipos_e_cursor_respeitam_o_portal() {
        let op = OpcoesTela::default();
        // KDE: tudo disponível.
        let (t, c) = tipos_e_cursor(
            &op,
            Some(SourceType::MONITOR | SourceType::WINDOW | SourceType::VIRTUAL),
            Some(CursorMode::HIDDEN | CursorMode::EMBEDDED | CursorMode::METADATA),
        );
        assert_eq!(t, SourceType::MONITOR | SourceType::WINDOW);
        assert_eq!(c, CursorMode::EMBEDDED);
        // Só monitor, só cursor oculto.
        let (t, c) = tipos_e_cursor(&op, Some(SourceType::MONITOR), Some(CursorMode::HIDDEN));
        assert_eq!(t, SourceType::MONITOR);
        assert_eq!(c, CursorMode::HIDDEN);
        // Nada anunciado: pede o que quer.
        let (t, c) = tipos_e_cursor(&op, None, None);
        assert_eq!(t, SourceType::MONITOR | SourceType::WINDOW);
        assert_eq!(c, CursorMode::EMBEDDED);
        // Anúncio vazio de cursores não vira um modo inválido (vários bits).
        let (_, c) = tipos_e_cursor(&op, None, Some(CursorMode::empty()));
        assert_eq!(c, CursorMode::HIDDEN);
    }
}
