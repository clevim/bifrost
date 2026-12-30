//! O fluxo do portal de ponta a ponta, contra um xdg-desktop-portal **falso** num
//! dbus-daemon só deste teste (o `ashpd` fala D-Bus de verdade com ele).
//!
//! Confere o que não dá para ver só lendo o código:
//! - o caminho feliz (CreateSession → SelectSources → Start → OpenPipeWireRemote) e o
//!   token novo salvo;
//! - Cancelar durante a janela de escolha fecha a sessão no portal (`Session.Close`, que
//!   no KDE fecha a janela: `Request::makeClosableDialogRequestWithSession`);
//! - portal que não responde: aviso de demora, erro claro e sessão fechada;
//! - token guardado que o portal recusa: apagado e pedido refeito com a janela;
//! - câmera: recusa do portal não cai na reserva; sem portal de câmera, vai ao PipeWire.
//!
//! Precisa do `dbus-daemon`; sem ele o teste avisa e passa.

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bifrost_capture::{Erro, OpcoesTela, Passo, Prazos};
use zbus::message::Header;
use zbus::{interface, Connection, OwnedObjectPath, OwnedVariant, Variant};

const CAMINHO: &str = "/org/freedesktop/portal/desktop";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Modo {
    Sucesso,
    /// A pessoa fecha a janela.
    Cancelar,
    /// Com restore token: "Other" (o portal não conseguiu restaurar); sem: sucesso.
    RecusarToken,
    /// A janela fica aberta para sempre.
    NuncaResponder,
}

#[derive(Debug, Default)]
struct Registro {
    modo: Option<Modo>,
    /// (tinha restore token, persist_mode, tipos, cursor) de cada SelectSources.
    selects: Vec<(bool, u32, u32, u32)>,
    fechadas: Vec<String>,
    starts: u32,
}

type Reg = Arc<Mutex<Registro>>;

fn remetente(h: &Header<'_>) -> String {
    h.sender()
        .map(|s| s.trim_start_matches(':').replace('.', "_"))
        .unwrap_or_default()
}

fn texto(op: &HashMap<String, OwnedVariant>, k: &str) -> Option<String> {
    op.get(k)
        .and_then(|v| v.downcast_ref::<&str>().ok().map(str::to_string))
}

fn numero(op: &HashMap<String, OwnedVariant>, k: &str) -> u32 {
    op.get(k)
        .and_then(|v| v.downcast_ref::<u32>().ok())
        .unwrap_or(0)
}

/// Responde no objeto Request depois de devolver o caminho (como o portal de verdade).
fn responder(
    conn: &Connection,
    destino: Option<String>,
    caminho: String,
    codigo: u32,
    resultados: HashMap<String, Variant<'static>>,
) {
    let conn = conn.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        conn.emit_signal(
            destino.as_deref(),
            caminho.as_str(),
            "org.freedesktop.portal.Request",
            "Response",
            &(codigo, resultados),
        )
        .await
        .unwrap();
    });
}

struct SessaoFalsa {
    reg: Reg,
    caminho: String,
}

#[interface(name = "org.freedesktop.portal.Session")]
impl SessaoFalsa {
    fn close(&self) {
        self.reg.lock().unwrap().fechadas.push(self.caminho.clone());
    }
}

struct TelaFalsa {
    reg: Reg,
}

#[interface(name = "org.freedesktop.portal.ScreenCast")]
impl TelaFalsa {
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        5
    }

    #[zbus(property)]
    fn available_source_types(&self) -> u32 {
        1 | 2 | 4
    }

    #[zbus(property)]
    fn available_cursor_modes(&self) -> u32 {
        1 | 2 | 4
    }

    async fn create_session(
        &self,
        #[zbus(header)] h: Header<'_>,
        #[zbus(connection)] conn: &Connection,
        options: HashMap<String, OwnedVariant>,
    ) -> zbus::fdo::Result<OwnedObjectPath> {
        let quem = remetente(&h);
        let req = format!(
            "{CAMINHO}/request/{quem}/{}",
            texto(&options, "handle_token").unwrap_or_default()
        );
        let sessao = format!(
            "{CAMINHO}/session/{quem}/{}",
            texto(&options, "session_handle_token").unwrap_or_default()
        );
        conn.object_server()
            .at(
                sessao.as_str(),
                SessaoFalsa {
                    reg: self.reg.clone(),
                    caminho: sessao.clone(),
                },
            )
            .await?;
        let mut r = HashMap::new();
        r.insert("session_handle".to_string(), Variant::from(sessao));
        responder(conn, h.sender().map(|s| s.to_string()), req.clone(), 0, r);
        Ok(OwnedObjectPath::try_from(req).unwrap())
    }

    async fn select_sources(
        &self,
        #[zbus(header)] h: Header<'_>,
        #[zbus(connection)] conn: &Connection,
        _sessao: OwnedObjectPath,
        options: HashMap<String, OwnedVariant>,
    ) -> zbus::fdo::Result<OwnedObjectPath> {
        let req = format!(
            "{CAMINHO}/request/{}/{}",
            remetente(&h),
            texto(&options, "handle_token").unwrap_or_default()
        );
        self.reg.lock().unwrap().selects.push((
            texto(&options, "restore_token").is_some(),
            numero(&options, "persist_mode"),
            numero(&options, "types"),
            numero(&options, "cursor_mode"),
        ));
        responder(
            conn,
            h.sender().map(|s| s.to_string()),
            req.clone(),
            0,
            HashMap::new(),
        );
        Ok(OwnedObjectPath::try_from(req).unwrap())
    }

    async fn start(
        &self,
        #[zbus(header)] h: Header<'_>,
        #[zbus(connection)] conn: &Connection,
        _sessao: OwnedObjectPath,
        _janela: String,
        options: HashMap<String, OwnedVariant>,
    ) -> zbus::fdo::Result<OwnedObjectPath> {
        let req = format!(
            "{CAMINHO}/request/{}/{}",
            remetente(&h),
            texto(&options, "handle_token").unwrap_or_default()
        );
        let (modo, com_token) = {
            let mut r = self.reg.lock().unwrap();
            r.starts += 1;
            (
                r.modo.unwrap_or(Modo::Sucesso),
                r.selects.last().is_some_and(|s| s.0),
            )
        };
        let destino = h.sender().map(|s| s.to_string());
        let sucesso = || {
            let mut props: HashMap<String, Variant<'static>> = HashMap::new();
            props.insert("size".into(), Variant::from((1920i32, 1080i32)));
            props.insert("source_type".into(), Variant::from(1u32));
            let streams: Vec<(u32, HashMap<String, Variant<'static>>)> = vec![(42u32, props)];
            let mut r = HashMap::new();
            r.insert("streams".to_string(), Variant::from(streams));
            r.insert(
                "restore_token".to_string(),
                Variant::from("token-novo".to_string()),
            );
            r
        };
        match modo {
            Modo::Sucesso => responder(conn, destino, req.clone(), 0, sucesso()),
            Modo::Cancelar => responder(conn, destino, req.clone(), 1, HashMap::new()),
            Modo::RecusarToken if com_token => {
                responder(conn, destino, req.clone(), 2, HashMap::new())
            }
            Modo::RecusarToken => responder(conn, destino, req.clone(), 0, sucesso()),
            Modo::NuncaResponder => {}
        }
        Ok(OwnedObjectPath::try_from(req).unwrap())
    }

    fn open_pipe_wire_remote(
        &self,
        _sessao: OwnedObjectPath,
        _options: HashMap<String, OwnedVariant>,
    ) -> zbus::fdo::Result<zbus::OwnedFd> {
        let f = std::fs::File::open("/dev/null")
            .map_err(|e| zbus::fdo::Error::IOError(e.to_string()))?;
        Ok(zbus::OwnedFd::from(OwnedFd::from(f)))
    }
}

struct CameraFalsa;

#[interface(name = "org.freedesktop.portal.Camera")]
impl CameraFalsa {
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        1
    }

    #[zbus(property)]
    fn is_camera_present(&self) -> bool {
        true
    }

    /// Recusa (como o xdg-desktop-portal quando a pessoa nega ou a permissão está "não").
    async fn access_camera(
        &self,
        #[zbus(header)] h: Header<'_>,
        #[zbus(connection)] conn: &Connection,
        options: HashMap<String, OwnedVariant>,
    ) -> zbus::fdo::Result<OwnedObjectPath> {
        let req = format!(
            "{CAMINHO}/request/{}/{}",
            remetente(&h),
            texto(&options, "handle_token").unwrap_or_default()
        );
        responder(
            conn,
            h.sender().map(|s| s.to_string()),
            req.clone(),
            1,
            HashMap::new(),
        );
        Ok(OwnedObjectPath::try_from(req).unwrap())
    }
}

struct Barramento(Child);

impl Drop for Barramento {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn subir_barramento(dir: &std::path::Path) -> Option<Barramento> {
    let sock = dir.join("bus");
    let filho = Command::new("dbus-daemon")
        .args(["--session", "--nofork", "--nopidfile"])
        .arg(format!("--address=unix:path={}", sock.display()))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let b = Barramento(filho);
    for _ in 0..100 {
        if sock.exists() {
            std::env::set_var(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}", sock.display()),
            );
            return Some(b);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn portal_de_ponta_a_ponta() {
    let _ = env_logger::builder().is_test(true).try_init();
    let dir = std::env::temp_dir().join(format!("bifrost-portal-falso-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let Some(_barramento) = subir_barramento(&dir) else {
        eprintln!("sem dbus-daemon aqui; pulando");
        return;
    };
    // Os tokens deste teste ficam na pasta dele.
    std::env::set_var("XDG_STATE_HOME", dir.join("estado"));
    // A reserva da câmera procura o PipeWire aqui (não existe: tem que dar erro claro).
    std::env::set_var("PIPEWIRE_REMOTE", dir.join("sem-pipewire"));

    let reg: Reg = Arc::default();
    let _portal = zbus::connection::Builder::session()
        .name("org.freedesktop.portal.Desktop")
        .serve_at(CAMINHO, TelaFalsa { reg: reg.clone() })
        .build()
        .await
        .unwrap();

    let rapido = Prazos {
        chamada: Duration::from_secs(5),
        aviso: Duration::from_millis(200),
        escolha: Duration::from_millis(600),
    };
    let modo = |m| reg.lock().unwrap().modo = Some(m);
    let fechadas = || reg.lock().unwrap().fechadas.len();
    let op = OpcoesTela {
        nome_token: Some("teste".into()),
        ..Default::default()
    };

    // 1. Caminho feliz, sem token: pede monitor+janela, cursor embutido, guardar.
    modo(Modo::Sucesso);
    let s = bifrost_capture::pedir_tela_com(op.clone(), rapido, std::future::pending(), |_| {})
        .await
        .expect("caminho feliz");
    assert_eq!(s.fontes.len(), 1);
    assert_eq!(s.fontes[0].no, 42);
    assert_eq!(s.fontes[0].tamanho, Some((1920, 1080)));
    assert_eq!(reg.lock().unwrap().selects[0], (false, 2, 1 | 2, 2));
    assert_eq!(
        bifrost_capture::ler_token("teste").as_deref(),
        Some("token-novo")
    );
    // Um remote a mais para outro consumidor.
    s.novo_remote().await.expect("segundo remote");
    s.fechar().await.unwrap();
    assert_eq!(fechadas(), 1, "fechar() tem que fechar a sessão");

    // 2. Soltar a sessão sem fechar também fecha (antes ela ficava aberta até o app sair).
    let s = bifrost_capture::pedir_tela_com(op.clone(), rapido, std::future::pending(), |_| {})
        .await
        .unwrap();
    assert!(
        reg.lock().unwrap().selects[1].0,
        "o token salvo vai no pedido"
    );
    drop(s);
    esperar(|| fechadas() == 2, "drop fecha a sessão").await;

    // 3. Cancelar com a janela aberta: Session.Close e Erro::Cancelado.
    modo(Modo::NuncaResponder);
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let pedido = tokio::spawn(bifrost_capture::pedir_tela_com(
        op.clone(),
        Prazos {
            escolha: Duration::from_secs(60),
            aviso: Duration::from_secs(30),
            ..rapido
        },
        async move {
            let _ = rx.await;
        },
        |_| {},
    ));
    esperar(|| reg.lock().unwrap().starts == 3, "Start chamado").await;
    tx.send(()).unwrap();
    let r = tokio::time::timeout(Duration::from_secs(5), pedido)
        .await
        .expect("cancelar não voltou")
        .unwrap();
    assert!(matches!(r, Err(Erro::Cancelado)), "{:?}", r.err());
    assert_eq!(
        fechadas(),
        3,
        "cancelar tem que fechar a sessão (e a janela)"
    );

    // 4. Ninguém responde: aviso de demora, SemResposta e sessão fechada.
    let passos = Arc::new(Mutex::new(Vec::new()));
    let p = passos.clone();
    let r = bifrost_capture::pedir_tela_com(op.clone(), rapido, std::future::pending(), move |x| {
        p.lock().unwrap().push(x)
    })
    .await;
    assert!(
        matches!(r, Err(Erro::SemResposta("escolher a tela"))),
        "{:?}",
        r.err()
    );
    assert_eq!(
        *passos.lock().unwrap(),
        vec![Passo::Escolhendo, Passo::Demorando]
    );
    assert_eq!(fechadas(), 4);

    // 5. A pessoa fecha a janela.
    modo(Modo::Cancelar);
    let r =
        bifrost_capture::pedir_tela_com(op.clone(), rapido, std::future::pending(), |_| {}).await;
    assert!(matches!(r, Err(Erro::Cancelado)), "{:?}", r.err());

    // 6. Token guardado que o portal não restaura: apaga e pede de novo, sem token.
    bifrost_capture::salvar_token("teste", "token-velho").unwrap();
    modo(Modo::RecusarToken);
    let antes = reg.lock().unwrap().selects.len();
    let s = bifrost_capture::pedir_tela_com(op.clone(), rapido, std::future::pending(), |_| {})
        .await
        .expect("refazer sem o token");
    let selects = reg.lock().unwrap().selects[antes..].to_vec();
    assert_eq!(selects.len(), 2);
    assert!(selects[0].0 && !selects[1].0, "{selects:?}");
    assert_eq!(
        bifrost_capture::ler_token("teste").as_deref(),
        Some("token-novo")
    );
    s.fechar().await.unwrap();

    // 6b. Como o app pede (sem guardar): persist_mode 0 e nenhum token vai, mesmo com um
    // guardado; nada é salvo. Assim o portal sempre mostra a janela de escolha.
    modo(Modo::Sucesso);
    let sem_guardar = OpcoesTela {
        nome_token: None,
        ..Default::default()
    };
    let s = bifrost_capture::pedir_tela_com(sem_guardar, rapido, std::future::pending(), |_| {})
        .await
        .expect("sem guardar");
    let ultimo = *reg.lock().unwrap().selects.last().unwrap();
    assert_eq!(ultimo, (false, 0, 1 | 2, 2));
    assert_eq!(
        bifrost_capture::ler_token("teste").as_deref(),
        Some("token-novo"),
        "sem nome_token, o token de outro nome fica como está"
    );
    s.fechar().await.unwrap();

    // 7. Câmera sem portal de câmera: vai ao PipeWire direto (que aqui não existe).
    let r = bifrost_capture::pedir_camera().await;
    match r {
        Err(Erro::PipeWire(m)) => assert!(m.contains("sem-pipewire"), "{m}"),
        outro => panic!("esperava erro do PipeWire direto: {:?}", outro.err()),
    }

    // 8. Câmera com portal que recusa: Cancelado, sem contornar pela reserva.
    _portal
        .object_server()
        .at(CAMINHO, CameraFalsa)
        .await
        .unwrap();
    let r = bifrost_capture::pedir_camera().await;
    assert!(matches!(r, Err(Erro::Cancelado)), "{:?}", r.err());

    let _ = std::fs::remove_dir_all(&dir);
}

async fn esperar(cond: impl Fn() -> bool, o_que: &str) {
    for _ in 0..250 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("tempo esgotado: {o_que}");
}
