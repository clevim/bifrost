//! O que só faz sentido para um sistema: o GStreamer que vai junto no pacote do Windows e o
//! ícone na barra de tarefas (Windows e Linux).

use iced::window;
use iced::Task;

use crate::Message;

/// Chame no começo do `main`, antes de qualquer thread: mexe no ambiente do processo.
///
/// No Windows, usa o GStreamer que está ao lado do `Bifrost.exe` (as DLLs o Windows já acha
/// ali) e ignora o que outra instalação tenha deixado no ambiente. Sem ele (rodando pelo
/// `cargo run`), vale o GStreamer instalado no sistema.
pub fn preparar() {
    #[cfg(windows)]
    {
        let Some(pasta) = std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(|p| p.to_path_buf()))
        else {
            return;
        };
        let plugins = pasta.join("lib").join("gstreamer-1.0");
        if !plugins.join("gstcoreelements.dll").exists() {
            return;
        }
        for v in [
            "GST_PLUGIN_PATH",
            "GST_PLUGIN_PATH_1_0",
            "GST_PLUGIN_SYSTEM_PATH",
            "GST_PLUGIN_SCANNER",
            "GST_REGISTRY",
        ] {
            std::env::remove_var(v);
        }
        std::env::set_var("GST_PLUGIN_SYSTEM_PATH_1_0", &plugins);
        std::env::set_var(
            "GST_PLUGIN_SCANNER_1_0",
            pasta.join("gst-plugin-scanner.exe"),
        );
        if let Some(l) = std::env::var_os("LOCALAPPDATA") {
            let cache = std::path::Path::new(&l).join("Bifrost");
            let _ = std::fs::create_dir_all(&cache);
            std::env::set_var("GST_REGISTRY_1_0", cache.join("gstreamer-registro.bin"));
        }
    }
}

/// O winit só põe o ícone pequeno (o da barra de título). O da barra de tarefas e do
/// Alt+Tab é o grande, tirado do próprio executável.
pub fn icone_da_barra(id: window::Id) -> Task<Message> {
    #[cfg(windows)]
    {
        use window::raw_window_handle::RawWindowHandle;
        window::run(id, |w| {
            if let Ok(RawWindowHandle::Win32(h)) = w.window_handle().map(|h| h.as_raw()) {
                bifrost_win::icone_da_janela(h.hwnd.get());
            }
        })
        .discard()
    }
    #[cfg(not(windows))]
    {
        let _ = id;
        Task::none()
    }
}

/// Opacidade real da janela destacada (PiP) no Windows (`WS_EX_LAYERED` + `LWA_ALPHA`),
/// onde o swapchain DX12 do wgpu é sempre opaco. No Linux a transparência vem do compositor
/// por canal alfa do swapchain.
pub fn opacidade_da_janela(id: window::Id, opacidade: f32) -> Task<Message> {
    #[cfg(windows)]
    {
        use window::raw_window_handle::RawWindowHandle;
        window::run(id, move |w| {
            if let Ok(RawWindowHandle::Win32(h)) = w.window_handle().map(|h| h.as_raw()) {
                bifrost_win::opacidade_da_janela(h.hwnd.get(), opacidade);
            }
        })
        .discard()
    }
    #[cfg(not(windows))]
    {
        let _ = (id, opacidade);
        Task::none()
    }
}

/// No Wayland (e no X11 com GNOME/KDE) o ícone da barra de tarefas e o protocolo
/// `bifrost://` vêm do `bifrost.desktop`. No Windows, o protocolo `bifrost://` fica em
/// `HKCU\Software\Classes\bifrost` (não exige administrador, vale também para o portable).
pub fn instalar_atalho() {
    #[cfg(target_os = "linux")]
    if let Err(e) = linux::instalar_atalho() {
        log::warn!("atalho: não deu para gravar o bifrost.desktop: {e}");
    }
    #[cfg(windows)]
    if let Err(e) = windows::registrar_protocolo() {
        log::warn!("protocolo bifrost://: não deu para registrar: {e}");
    }
}

/// Abre um link HTTPS no navegador padrão do sistema.
pub fn abrir_no_navegador(url: &str) {
    if !url.starts_with("https://") {
        return;
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
}

#[cfg(windows)]
mod windows {
    use std::os::windows::process::CommandExt;
    use std::process::Command;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    /// Registra o esquema `bifrost://` em HKCU (sem precisar de administrador).
    pub fn registrar_protocolo() -> std::io::Result<()> {
        let exe = std::env::current_exe()?;
        let exe_str = exe.to_string_lossy();
        let cmd_val = format!("\"{exe_str}\" \"%1\"");
        let reg = |args: &[&str]| -> std::io::Result<()> {
            let _ = Command::new("reg")
                .args(args)
                .creation_flags(CREATE_NO_WINDOW)
                .output()?;
            Ok(())
        };
        reg(&[
            "add",
            r"HKCU\Software\Classes\bifrost",
            "/ve",
            "/d",
            "URL:Bifrost Protocol",
            "/f",
        ])?;
        reg(&[
            "add",
            r"HKCU\Software\Classes\bifrost",
            "/v",
            "URL Protocol",
            "/d",
            "",
            "/f",
        ])?;
        reg(&[
            "add",
            r"HKCU\Software\Classes\bifrost\DefaultIcon",
            "/ve",
            "/d",
            &format!("\"{exe_str}\",0"),
            "/f",
        ])?;
        reg(&[
            "add",
            r"HKCU\Software\Classes\bifrost\shell\open\command",
            "/ve",
            "/d",
            &cmd_val,
            "/f",
        ])?;
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use std::path::{Path, PathBuf};

    const DESKTOP: &str = include_str!("../../../packaging/linux/bifrost.desktop");
    const PNG: &[u8] = include_bytes!("../../../packaging/linux/bifrost.png");
    const SVG: &[u8] = include_bytes!("../../../assets/logo.svg");
    /// Onde o .deb e o pacote do Arch põem o programa.
    const NO_PACOTE: &str = "/usr/bin/bifrost";
    /// Só mexemos num atalho que nós mesmos gravamos.
    const MARCA: &str = "X-Bifrost-Automatico=true";

    pub fn instalar_atalho() -> std::io::Result<()> {
        let var = |v: &str| std::env::var_os(v).filter(|v| !v.is_empty());
        let Some(dados) = var("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| Some(PathBuf::from(var("HOME")?).join(".local/share")))
        else {
            return Ok(());
        };
        let sistema = var("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        // O AppImage põe a própria pasta montada na lista: ela some quando ele fecha.
        let montada = var("APPDIR").map(PathBuf::from);
        let instalado = std::env::split_paths(&sistema)
            .filter(|p| !montada.as_ref().is_some_and(|m| p.starts_with(m)))
            .any(|p| p.join("applications/bifrost.desktop").exists());
        let real = std::env::current_exe()?;
        liberar_captura(&dados, &real)?;
        let exe = var("APPIMAGE").map_or(real, PathBuf::from);
        let (mudou_desktop, mudou_icone) = gravar(&dados, &exe, instalado)?;
        if mudou_desktop {
            // Registra o protocolo `bifrost://` no ambiente (ignora se xdg-mime faltar).
            let _ = std::process::Command::new("xdg-mime")
                .args(["default", "bifrost.desktop", "x-scheme-handler/bifrost"])
                .spawn();
        }
        if mudou_icone {
            let hicolor = dados.join("icons/hicolor");
            let _ = std::process::Command::new("gtk-update-icon-cache")
                .args(["-q", "-t", "-f"])
                .arg(&hicolor)
                .spawn();
            if let Some(cache) = var("XDG_CACHE_HOME")
                .map(PathBuf::from)
                .or_else(|| Some(PathBuf::from(var("HOME")?).join(".cache")))
            {
                let _ = std::fs::remove_file(cache.join("icon-cache.kcache"));
            }
        }
        Ok(())
    }

    /// O KWin só deixa listar e capturar telas sem o portal quem tem um `.desktop` que pede
    /// isso e aponta para o executável **em uso**. No AppImage ele muda de lugar a cada vez
    /// (`/tmp/.mount_…`), então este arquivo, fora do menu, acompanha.
    pub fn liberar_captura(dados: &Path, real: &Path) -> std::io::Result<()> {
        let f = dados.join("applications/bifrost-captura.desktop");
        if real == Path::new(NO_PACOTE) {
            // O `.desktop` do pacote já pede.
            return match f.exists() {
                true => std::fs::remove_file(&f),
                false => Ok(()),
            };
        }
        let chaves: String = DESKTOP
            .split_inclusive('\n')
            .filter(|l| l.starts_with("X-KDE-"))
            .collect();
        let novo = format!(
            "[Desktop Entry]\nType=Application\nName=Bifröst\nIcon=bifrost\nNoDisplay=true\n\
             Exec={}\n{MARCA}\n{chaves}",
            citar(real)
        );
        if std::fs::read_to_string(&f).is_ok_and(|t| t == novo) {
            return Ok(());
        }
        std::fs::create_dir_all(dados.join("applications"))?;
        std::fs::write(&f, novo)
    }

    /// Devolve `(mudou_desktop, mudou_icone)`. Os ícones são sempre conferidos por
    /// conteúdo: assim uma auto-atualização do AppImage no mesmo caminho troca o ícone
    /// na barra de tarefas mesmo sem o `.desktop` mudar.
    pub fn gravar(dados: &Path, exe: &Path, instalado: bool) -> std::io::Result<(bool, bool)> {
        let atalho = dados.join("applications/bifrost.desktop");
        let atual = std::fs::read_to_string(&atalho).ok();
        if atual.as_ref().is_some_and(|t| !t.contains(MARCA)) {
            return Ok((false, false));
        }
        if instalado {
            // O pacote do sistema chegou depois: o nosso esconderia o dele.
            if atual.is_some() {
                std::fs::remove_file(&atalho)?;
            }
            return Ok((false, false));
        }
        let icones = dados.join("icons/hicolor");
        let mut mudou_icone = false;
        for (pasta, nome, bytes) in [
            ("128x128/apps", "bifrost.png", PNG),
            ("scalable/apps", "bifrost.svg", SVG),
        ] {
            let p = icones.join(pasta);
            let destino = p.join(nome);
            if std::fs::read(&destino).ok().as_deref() != Some(bytes) {
                std::fs::create_dir_all(&p)?;
                std::fs::write(&destino, bytes)?;
                mudou_icone = true;
            }
        }
        let novo = DESKTOP.replace(
            &format!("Exec={NO_PACOTE} %u\n"),
            &format!("Exec={} %u\n{MARCA}\n", citar(exe)),
        );
        if atual.as_deref() == Some(novo.as_str()) {
            return Ok((false, mudou_icone));
        }
        std::fs::create_dir_all(dados.join("applications"))?;
        std::fs::write(&atalho, novo)?;
        log::info!("atalho: gravado em {}", atalho.display());
        Ok((true, mudou_icone))
    }

    /// O caminho entre aspas, como o `Exec=` do padrão pede (espaços, `%`, `$`…).
    fn citar(p: &Path) -> String {
        let mut s = String::from("\"");
        for c in p.to_string_lossy().chars() {
            match c {
                // escapado duas vezes: pelo valor do arquivo e pelas aspas
                '\\' => s.push_str("\\\\\\\\"),
                '"' | '`' | '$' => {
                    s.push_str("\\\\");
                    s.push(c);
                }
                '%' => s.push_str("%%"),
                _ => s.push(c),
            }
        }
        s.push('"');
        s
    }

    #[cfg(test)]
    mod testes {
        use super::*;

        #[test]
        fn atalho_do_usuario() {
            let d = std::env::temp_dir().join(format!("bifrost-atalho-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            let f = d.join("applications/bifrost.desktop");

            gravar(&d, Path::new("/opt/meu app/bifrost"), false).unwrap();
            let t = std::fs::read_to_string(&f).unwrap();
            assert!(t.contains("Exec=\"/opt/meu app/bifrost\" %u\n"), "{t}");
            assert!(t.contains("MimeType=x-scheme-handler/bifrost;\n"), "{t}");
            let ic_svg = d.join("icons/hicolor/scalable/apps/bifrost.svg");
            assert!(ic_svg.exists());

            // Mesmo com o .desktop igual, se o ícone em disco estiver velho ele é atualizado.
            std::fs::write(&ic_svg, b"velho").unwrap();
            let (mudou_desk, mudou_ic) =
                gravar(&d, Path::new("/opt/meu app/bifrost"), false).unwrap();
            assert!(!mudou_desk && mudou_ic);
            assert_eq!(std::fs::read(&ic_svg).unwrap(), SVG);

            let c = d.join("applications/bifrost-captura.desktop");
            liberar_captura(&d, Path::new("/tmp/.mount_x/usr/bin/bifrost")).unwrap();
            let t = std::fs::read_to_string(&c).unwrap();
            assert!(
                t.contains("Exec=\"/tmp/.mount_x/usr/bin/bifrost\"\n"),
                "{t}"
            );
            assert!(t.contains("\nX-KDE-Wayland-Interfaces=org_kde"), "{t}");
            assert!(
                t.contains("\nX-KDE-DBUS-Restricted-Interfaces=org.kde"),
                "{t}"
            );
            liberar_captura(&d, Path::new(NO_PACOTE)).unwrap();
            assert!(!c.exists());

            // mudou de lugar: acompanha
            gravar(&d, Path::new("/novo/100%$"), false).unwrap();
            let t = std::fs::read_to_string(&f).unwrap();
            assert!(t.contains("Exec=\"/novo/100%%\\\\$\" %u\n"), "{t}");

            // o pacote do sistema foi instalado: o nosso sai
            gravar(&d, Path::new("/novo/bifrost"), true).unwrap();
            assert!(!f.exists());

            // o que a pessoa fez à mão fica
            std::fs::write(&f, "[Desktop Entry]\n").unwrap();
            gravar(&d, Path::new("/novo/bifrost"), false).unwrap();
            assert_eq!(std::fs::read_to_string(&f).unwrap(), "[Desktop Entry]\n");
            let _ = std::fs::remove_dir_all(&d);
        }
    }
}
