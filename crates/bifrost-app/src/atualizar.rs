//! Auto-atualização pelo GitHub Releases (`clevim/bifrost`).
//!
//! - Linux AppImage: baixa a nova AppImage ao lado da atual, confere o cabeçalho ELF,
//!   substitui atomicamente e relança o processo.
//! - Windows instalador: baixa o instalador do Inno Setup e roda com
//!   `/SILENT /CLOSEAPPLICATIONS /RESTARTAPPLICATIONS`.
//! - Windows portable: baixa o `.zip` e aplica com um script PowerShell depois que o
//!   executável atual fechar.
//! - Pacotes do sistema (`.deb`, Arch) ou build local: abre a página da release no
//!   navegador para atualizar pelo gerenciador de pacotes.

use std::path::PathBuf;

use bifrost_sinal::atualizacao::{self, ReleaseInfo};

use crate::sistema;

const REPO: &str = "clevim/bifrost";
pub const VERSAO_ATUAL: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub enum ModoAtualizacao {
    AppImage(PathBuf),
    WindowsInstalador,
    WindowsPortable(PathBuf),
    Manual,
}

#[derive(Debug, Clone)]
pub struct Atualizacao {
    pub versao: String,
    pub url_pagina: String,
    pub ativo_url: Option<String>,
    pub modo: ModoAtualizacao,
}

impl Atualizacao {
    pub fn automatica(&self) -> bool {
        !matches!(self.modo, ModoAtualizacao::Manual) && self.ativo_url.is_some()
    }
}

/// Procura uma release mais recente no GitHub. Silencioso em caso de falta de rede.
pub async fn verificar() -> Option<Atualizacao> {
    if std::env::var_os("BIFROST_SEM_ATUALIZACAO").is_some() {
        return None;
    }
    match atualizacao::verificar_release(REPO, VERSAO_ATUAL).await {
        Ok(Some(rel)) => Some(montar(rel)),
        Ok(None) => None,
        Err(e) => {
            log::debug!("atualização: verificação falhou: {e}");
            None
        }
    }
}

fn montar(rel: ReleaseInfo) -> Atualizacao {
    #[cfg(target_os = "linux")]
    {
        if let Some(appimage) = std::env::var_os("APPIMAGE")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
        {
            if appimage.is_file() {
                if let Some(ativo) = rel
                    .ativos
                    .iter()
                    .find(|a| a.nome.ends_with(".AppImage"))
                {
                    return Atualizacao {
                        versao: rel.versao,
                        url_pagina: rel.url_pagina,
                        ativo_url: Some(ativo.url.clone()),
                        modo: ModoAtualizacao::AppImage(appimage),
                    };
                }
            }
        }
    }
    #[cfg(windows)]
    {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(pasta) = exe.parent() {
                let tem_desinstalador = pasta.join("unins000.exe").is_file()
                    || pasta.join("unins001.exe").is_file();
                if tem_desinstalador {
                    if let Some(ativo) = rel
                        .ativos
                        .iter()
                        .find(|a| a.nome.ends_with("-windows-instalador.exe"))
                    {
                        return Atualizacao {
                            versao: rel.versao,
                            url_pagina: rel.url_pagina,
                            ativo_url: Some(ativo.url.clone()),
                            modo: ModoAtualizacao::WindowsInstalador,
                        };
                    }
                } else if let Some(ativo) = rel
                    .ativos
                    .iter()
                    .find(|a| a.nome.ends_with("-windows-portable.zip"))
                {
                    return Atualizacao {
                        versao: rel.versao,
                        url_pagina: rel.url_pagina,
                        ativo_url: Some(ativo.url.clone()),
                        modo: ModoAtualizacao::WindowsPortable(pasta.to_path_buf()),
                    };
                }
            }
        }
    }
    Atualizacao {
        versao: rel.versao,
        url_pagina: rel.url_pagina,
        ativo_url: None,
        modo: ModoAtualizacao::Manual,
    }
}

/// Aplica a atualização. Devolve `Ok(true)` quando o app deve encerrar para a versão
/// nova assumir, ou `Ok(false)` quando apenas abriu a página da release no navegador.
pub async fn aplicar(a: Atualizacao) -> Result<bool, String> {
    match (&a.modo, &a.ativo_url) {
        #[cfg(target_os = "linux")]
        (ModoAtualizacao::AppImage(destino), Some(url)) => {
            aplicar_appimage(destino, url).await?;
            Ok(true)
        }
        #[cfg(windows)]
        (ModoAtualizacao::WindowsInstalador, Some(url)) => {
            aplicar_windows_instalador(&a.versao, url).await?;
            Ok(true)
        }
        #[cfg(windows)]
        (ModoAtualizacao::WindowsPortable(pasta), Some(url)) => {
            aplicar_windows_portable(pasta, &a.versao, url).await?;
            Ok(true)
        }
        _ => {
            sistema::abrir_no_navegador(&a.url_pagina);
            Ok(false)
        }
    }
}

#[cfg(target_os = "linux")]
async fn aplicar_appimage(destino: &std::path::Path, url: &str) -> Result<(), String> {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};

    let novo = destino.with_extension("AppImage.novo");
    let tamanho = atualizacao::baixar_ativo(url, &novo, VERSAO_ATUAL).await?;
    if tamanho < 1_000_000 {
        let _ = std::fs::remove_file(&novo);
        return Err("AppImage baixada parece incompleta.".into());
    }
    let mut cab = [0u8; 4];
    let ok = std::fs::File::open(&novo)
        .and_then(|mut f| f.read_exact(&mut cab))
        .is_ok()
        && cab == *b"\x7fELF";
    if !ok {
        let _ = std::fs::remove_file(&novo);
        return Err("o arquivo baixado não é uma AppImage válida.".into());
    }
    std::fs::set_permissions(&novo, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| format!("permissão da AppImage: {e}"))?;
    std::fs::rename(&novo, destino)
        .map_err(|e| format!("não deu para substituir a AppImage: {e}"))?;
    crate::instancia::liberar();
    Command::new(destino)
        .env_remove("APPIMAGE")
        .env_remove("APPDIR")
        .env_remove("ARGV0")
        .env_remove("OWD")
        .env_remove("LD_LIBRARY_PATH")
        .env_remove("GST_PLUGIN_PATH")
        .env_remove("GST_PLUGIN_PATH_1_0")
        .env_remove("GST_PLUGIN_SYSTEM_PATH")
        .env_remove("GST_PLUGIN_SYSTEM_PATH_1_0")
        .env_remove("GST_PLUGIN_SCANNER")
        .env_remove("GST_PLUGIN_SCANNER_1_0")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("AppImage atualizada, mas não abriu sozinha: {e}"))?;
    Ok(())
}

#[cfg(windows)]
async fn aplicar_windows_instalador(versao: &str, url: &str) -> Result<(), String> {
    use std::io::Read;
    use std::process::{Command, Stdio};

    let tmp = std::env::temp_dir().join(format!("Bifrost-{versao}-instalador.exe"));
    let tamanho = atualizacao::baixar_ativo(url, &tmp, VERSAO_ATUAL).await?;
    if tamanho < 1_000_000 {
        let _ = std::fs::remove_file(&tmp);
        return Err("instalador baixado parece incompleto.".into());
    }
    let mut cab = [0u8; 2];
    let ok = std::fs::File::open(&tmp)
        .and_then(|mut f| f.read_exact(&mut cab))
        .is_ok()
        && cab == *b"MZ";
    if !ok {
        let _ = std::fs::remove_file(&tmp);
        return Err("o arquivo baixado não é um instalador válido.".into());
    }
    crate::instancia::liberar();
    Command::new(&tmp)
        .args(["/SILENT", "/CLOSEAPPLICATIONS", "/RESTARTAPPLICATIONS"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("não deu para iniciar o instalador: {e}"))?;
    Ok(())
}

#[cfg(windows)]
async fn aplicar_windows_portable(
    pasta: &std::path::Path,
    versao: &str,
    url: &str,
) -> Result<(), String> {
    use std::io::Read;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let zip = std::env::temp_dir().join(format!("Bifrost-{versao}-portable.zip"));
    let tamanho = atualizacao::baixar_ativo(url, &zip, VERSAO_ATUAL).await?;
    if tamanho < 1_000_000 {
        let _ = std::fs::remove_file(&zip);
        return Err("pacote portátil baixado parece incompleto.".into());
    }
    let mut cab = [0u8; 4];
    let ok = std::fs::File::open(&zip)
        .and_then(|mut f| f.read_exact(&mut cab))
        .is_ok()
        && cab == *b"PK\x03\x04";
    if !ok {
        let _ = std::fs::remove_file(&zip);
        return Err("o arquivo baixado não é um .zip válido.".into());
    }
    let script = std::env::temp_dir().join("bifrost-atualizar.ps1");
    let esc = |s: &std::path::Path| s.to_string_lossy().replace('\'', "''");
    let pid = std::process::id();
    let corpo = format!(
        "Wait-Process -Id {pid} -ErrorAction SilentlyContinue\r\n\
         Start-Sleep -Milliseconds 600\r\n\
         Expand-Archive -LiteralPath '{zip}' -DestinationPath '{pasta}' -Force\r\n\
         Start-Process -FilePath '{exe}'\r\n\
         Remove-Item -LiteralPath '{zip}' -Force -ErrorAction SilentlyContinue\r\n\
         Remove-Item -LiteralPath $PSCommandPath -Force -ErrorAction SilentlyContinue\r\n",
        zip = esc(&zip),
        pasta = esc(pasta),
        exe = esc(&pasta.join("Bifrost.exe")),
    );
    std::fs::write(&script, corpo)
        .map_err(|e| format!("não deu para preparar a atualização: {e}"))?;
    crate::instancia::liberar();
    Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-WindowStyle",
            "Hidden",
            "-File",
        ])
        .arg(&script)
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("não deu para iniciar a atualização portátil: {e}"))?;
    Ok(())
}
