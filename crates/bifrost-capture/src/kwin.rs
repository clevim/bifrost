//! Lista e captura telas e janelas direto no KWin (KDE Plasma), sem a janela do portal: é o
//! caminho que o próprio xdg-desktop-portal-kde usa. O KWin só libera os protocolos para o
//! programa cujo `.desktop` os pede (`X-KDE-Wayland-Interfaces`,
//! `X-KDE-DBUS-Restricted-Interfaces`) e aponta, com caminho absoluto, para o executável em
//! uso. Sem isso, ou fora do KDE, [`listar`] devolve [`Erro::NaoSuportado`] e quem chama usa
//! o portal.
//!
//! [`listar`] e [`abrir`] bloqueiam (ida e volta ao compositor): chame fora da interface.

use std::collections::HashMap;
use std::io::Read;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use ashpd::zbus;
use ashpd::zbus::{Fd, OwnedVariant, Variant};
use wayland_client::globals::{registry_queue_init, GlobalListContents};
use wayland_client::protocol::{wl_output, wl_registry};
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols_plasma::plasma_window_management::client::{
    org_kde_plasma_window as pw, org_kde_plasma_window_management as pwm,
};
use wayland_protocols_plasma::screencast::v1::client::{
    zkde_screencast_stream_unstable_v1 as fluxo, zkde_screencast_unstable_v1 as cast,
};

use crate::Erro;

/// O que capturar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Alvo {
    /// Nome da saída, ex.: `DP-1`.
    Tela(String),
    /// UUID da janela no KWin.
    Janela(String),
}

#[derive(Debug, Clone)]
pub struct Opcao {
    pub alvo: Alvo,
    pub titulo: String,
    /// Tamanho (tela) ou nome do programa (janela).
    pub detalhe: String,
}

#[derive(Debug, Default)]
struct Saida {
    nome: String,
    modelo: String,
    deitada: bool,
    tamanho: (i32, i32),
}

#[derive(Debug, Default)]
struct Janela {
    uuid: String,
    titulo: String,
    app: String,
    pid: u32,
    fora_da_barra: bool,
    fechada: bool,
}

#[derive(Default)]
struct Estado {
    saidas: Vec<(wl_output::WlOutput, Saida)>,
    janelas: Vec<Janela>,
    fluxo: Option<Result<u32, String>>,
}

fn erro(e: impl std::fmt::Display) -> Erro {
    Erro::Kwin(e.to_string())
}

/// Conexão própria (o KWin guarda a permissão por conexão), já com as saídas descritas.
fn conectar() -> Result<
    (
        Connection,
        wayland_client::globals::GlobalList,
        EventQueue<Estado>,
        Estado,
    ),
    Erro,
> {
    let con = Connection::connect_to_env().map_err(|_| Erro::NaoSuportado)?;
    let (globais, mut fila) = registry_queue_init::<Estado>(&con).map_err(erro)?;
    let qh = fila.handle();
    let mut estado = Estado::default();
    for g in globais.contents().clone_list() {
        if g.interface == wl_output::WlOutput::interface().name && g.version >= 4 {
            let i = estado.saidas.len();
            let o = globais.registry().bind(g.name, 4, &qh, i);
            estado.saidas.push((o, Saida::default()));
        }
    }
    fila.roundtrip(&mut estado).map_err(erro)?;
    Ok((con, globais, fila, estado))
}

/// Telas e depois janelas (menos as deste programa e as que não aparecem na barra).
pub fn listar() -> Result<Vec<Opcao>, Erro> {
    let (_con, globais, mut fila, mut estado) = conectar()?;
    let qh = fila.handle();
    let _cast: cast::ZkdeScreencastUnstableV1 = globais
        .bind(&qh, 1..=1, ())
        .map_err(|_| Erro::NaoSuportado)?;
    let _janelas: pwm::OrgKdePlasmaWindowManagement = globais
        .bind(&qh, 13..=16, ())
        .map_err(|_| Erro::NaoSuportado)?;
    // Uma volta traz os UUIDs; a outra, os dados de cada janela pedida na primeira.
    fila.roundtrip(&mut estado).map_err(erro)?;
    fila.roundtrip(&mut estado).map_err(erro)?;

    let telas = estado.saidas.iter().enumerate().map(|(i, (_, s))| {
        let (l, a) = if s.deitada {
            (s.tamanho.1, s.tamanho.0)
        } else {
            s.tamanho
        };
        Opcao {
            alvo: Alvo::Tela(s.nome.clone()),
            titulo: format!("Tela {}", i + 1),
            detalhe: format!("{} · {l}×{a}", s.modelo),
        }
    });
    let meu = std::process::id();
    let mut nomes = HashMap::new();
    let janelas = estado
        .janelas
        .iter()
        .filter(|j| j.pid != meu && !j.fora_da_barra && !j.fechada && !j.titulo.is_empty())
        .map(|j| Opcao {
            alvo: Alvo::Janela(j.uuid.clone()),
            titulo: j.titulo.clone(),
            detalhe: nomes
                .entry(j.app.as_str())
                .or_insert_with(|| nome_do_programa(&j.app))
                .clone(),
        });
    Ok(telas.chain(janelas).collect())
}

/// O `Name=` do `.desktop` do programa; sem ele, o próprio app_id.
fn nome_do_programa(app: &str) -> String {
    let casa = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share")));
    let sistema =
        std::env::var_os("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    casa.into_iter()
        .chain(std::env::split_paths(&sistema))
        .find_map(|p| {
            let t = std::fs::read_to_string(p.join("applications").join(format!("{app}.desktop")))
                .ok()?;
            Some(t.lines().find_map(|l| l.strip_prefix("Name="))?.to_string())
        })
        .unwrap_or_else(|| app.to_string())
}

/// A captura aberta. O KWin transmite enquanto a conexão viver: guarde até parar.
pub struct SessaoKwin {
    _con: Connection,
    pub no: u32,
    pub tamanho: Option<(u32, u32)>,
}

impl SessaoKwin {
    /// Conexão nova com o PipeWire da sessão, para o `pipewiresrc`.
    pub fn fd(&self) -> Result<OwnedFd, Erro> {
        let pasta = std::env::var_os("PIPEWIRE_RUNTIME_DIR")
            .or_else(|| std::env::var_os("XDG_RUNTIME_DIR"))
            .ok_or_else(|| erro("sem XDG_RUNTIME_DIR"))?;
        Ok(UnixStream::connect(PathBuf::from(pasta).join("pipewire-0"))?.into())
    }
}

pub fn abrir(alvo: &Alvo) -> Result<SessaoKwin, Erro> {
    let (con, globais, mut fila, mut estado) = conectar()?;
    let qh = fila.handle();
    // Até a versão 5 o nó chega no evento `created`.
    let gerente: cast::ZkdeScreencastUnstableV1 = globais
        .bind(&qh, 1..=4, ())
        .map_err(|_| Erro::NaoSuportado)?;
    let ponteiro = cast::Pointer::Embedded.into();
    let mut tamanho = None;
    match alvo {
        Alvo::Tela(nome) => {
            let (o, s) = estado
                .saidas
                .iter()
                .find(|(_, s)| s.nome == *nome)
                .ok_or_else(|| erro("essa tela não está mais ligada"))?;
            let (l, a) = (s.tamanho.0.max(0) as u32, s.tamanho.1.max(0) as u32);
            tamanho = Some(if s.deitada { (a, l) } else { (l, a) });
            gerente.stream_output(o, ponteiro, &qh, ());
        }
        Alvo::Janela(uuid) => {
            gerente.stream_window(uuid.clone(), ponteiro, &qh, ());
        }
    }
    loop {
        fila.blocking_dispatch(&mut estado).map_err(erro)?;
        match estado.fluxo.take() {
            Some(Ok(no)) => {
                return Ok(SessaoKwin {
                    _con: con,
                    no,
                    tamanho,
                })
            }
            Some(Err(e)) => return Err(erro(e)),
            None => {}
        }
    }
}

/// Uma imagem pequena (RGBA8) de uma tela ou janela.
#[derive(Clone)]
pub struct Miniatura {
    pub largura: u32,
    pub altura: u32,
    pub rgba: Vec<u8>,
}

/// Fotografa o alvo pelo `org.kde.KWin.ScreenShot2` e reduz para no máximo `largura_max`.
pub async fn miniatura(alvo: &Alvo, largura_max: u32) -> Result<Miniatura, Erro> {
    let con = zbus::Connection::session().await.map_err(erro)?;
    let (mut leitor, escritor) = std::io::pipe()?;
    let opcoes: HashMap<&str, Variant<'_>> = HashMap::from([("include-shadow", false.into())]);
    let (metodo, id) = match alvo {
        Alvo::Tela(n) => ("CaptureScreen", n),
        Alvo::Janela(u) => ("CaptureWindow", u),
    };
    let resposta = con
        .call_method(
            Some("org.kde.KWin.ScreenShot2"),
            "/org/kde/KWin/ScreenShot2",
            Some("org.kde.KWin.ScreenShot2"),
            metodo,
            &(id.as_str(), opcoes, Fd::from(&escritor)),
        )
        .await
        .map_err(erro)?;
    drop(escritor);
    let r: HashMap<String, OwnedVariant> = resposta.body().deserialize().map_err(erro)?;
    let n = |k: &str| {
        r.get(k)
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| erro(format!("resposta sem {k}")))
    };
    let (l, a, passo, formato) = (n("width")?, n("height")?, n("stride")?, n("format")?);
    // QImage::Format: 4 a 6 são BGRA na memória; 16 a 18, RGBA.
    let bgra = match formato {
        4..=6 => true,
        16..=18 => false,
        f => return Err(erro(format!("formato de imagem {f}"))),
    };
    let total = passo as u64 * a as u64;
    if l == 0 || a == 0 || (passo as u64) < l as u64 * 4 || total > 1 << 30 {
        return Err(erro("imagem inválida"));
    }
    tokio::task::spawn_blocking(move || {
        let mut dados = Vec::with_capacity(total as usize);
        leitor.by_ref().take(total).read_to_end(&mut dados)?;
        if dados.len() as u64 != total {
            return Err(erro("imagem cortada"));
        }
        Ok(reduzir(&dados, l, a, passo, bgra, largura_max))
    })
    .await
    .map_err(erro)?
}

/// Média dos pixels de cada bloco inteiro.
fn reduzir(dados: &[u8], l: u32, a: u32, passo: u32, bgra: bool, largura_max: u32) -> Miniatura {
    let k = l.div_ceil(largura_max).max(1).min(l).min(a);
    let (nl, na) = (l / k, a / k);
    let mut rgba = Vec::with_capacity((nl * na * 4) as usize);
    for y in 0..na {
        for x in 0..nl {
            let mut soma = [0u32; 4];
            for j in 0..k {
                let base = ((y * k + j) as usize) * passo as usize + (x * k) as usize * 4;
                for p in dados[base..base + k as usize * 4].as_chunks::<4>().0 {
                    for (s, v) in soma.iter_mut().zip(p) {
                        *s += *v as u32;
                    }
                }
            }
            let [b, g, r, _] = soma.map(|s| (s / (k * k)) as u8);
            rgba.extend(if bgra { [r, g, b, 255] } else { [b, g, r, 255] });
        }
    }
    Miniatura {
        largura: nl,
        altura: na,
        rgba,
    }
}

// ------------------------------------------------------------------------ eventos

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Estado {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<wl_output::WlOutput, usize> for Estado {
    fn event(
        e: &mut Self,
        _: &wl_output::WlOutput,
        ev: wl_output::Event,
        i: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some((_, s)) = e.saidas.get_mut(*i) else {
            return;
        };
        match ev {
            wl_output::Event::Name { name } => s.nome = name,
            wl_output::Event::Geometry {
                model, transform, ..
            } => {
                s.modelo = model;
                s.deitada = u32::from(transform) % 2 == 1;
            }
            wl_output::Event::Mode {
                flags,
                width,
                height,
                ..
            } if u32::from(flags) & 1 != 0 => s.tamanho = (width, height),
            _ => {}
        }
    }
}

impl Dispatch<pwm::OrgKdePlasmaWindowManagement, ()> for Estado {
    fn event(
        e: &mut Self,
        g: &pwm::OrgKdePlasmaWindowManagement,
        ev: pwm::Event,
        _: &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let pwm::Event::WindowWithUuid { uuid, .. } = ev {
            g.get_window_by_uuid(uuid.clone(), qh, e.janelas.len());
            e.janelas.push(Janela {
                uuid,
                ..Default::default()
            });
        }
    }
}

impl Dispatch<pw::OrgKdePlasmaWindow, usize> for Estado {
    fn event(
        e: &mut Self,
        _: &pw::OrgKdePlasmaWindow,
        ev: pw::Event,
        i: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(j) = e.janelas.get_mut(*i) else {
            return;
        };
        match ev {
            pw::Event::TitleChanged { title } => j.titulo = title,
            pw::Event::AppIdChanged { app_id } => j.app = app_id,
            pw::Event::PidChanged { pid } => j.pid = pid,
            // skiptaskbar
            pw::Event::StateChanged { flags } => j.fora_da_barra = flags & 0x1000 != 0,
            pw::Event::Unmapped => j.fechada = true,
            _ => {}
        }
    }
}

impl Dispatch<cast::ZkdeScreencastUnstableV1, ()> for Estado {
    fn event(
        _: &mut Self,
        _: &cast::ZkdeScreencastUnstableV1,
        _: cast::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<fluxo::ZkdeScreencastStreamUnstableV1, ()> for Estado {
    fn event(
        e: &mut Self,
        _: &fluxo::ZkdeScreencastStreamUnstableV1,
        ev: fluxo::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match ev {
            fluxo::Event::Created { node } => e.fluxo = Some(Ok(node)),
            fluxo::Event::Failed { error } => e.fluxo = Some(Err(error)),
            fluxo::Event::Closed => e.fluxo = Some(Err("a captura foi fechada".into())),
            _ => {}
        }
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn reduz_com_media_e_troca_canais() {
        // 4×2 em BGRA, com 4 bytes de sobra por linha; 1º bloco azul, 2º metade vermelho.
        let azul = [200, 0, 0, 255];
        let verm = [0, 0, 100, 255];
        let zero = [0; 4];
        let linha = |v: [[u8; 4]; 5]| v.concat();
        let d = [
            linha([azul, azul, verm, verm, zero]),
            linha([azul, azul, zero, zero, zero]),
        ]
        .concat();
        let m = reduzir(&d, 4, 2, 20, true, 2);
        assert_eq!((m.largura, m.altura), (2, 1));
        assert_eq!(m.rgba, [0, 0, 200, 255, 50, 0, 0, 255]);
        // já cabe: só copia
        assert_eq!(reduzir(&d, 4, 2, 20, false, 480).rgba[..4], azul);
    }
}
