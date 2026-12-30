//! Reserva para câmera fora do portal: dispositivos V4L2 (`/dev/videoN`).
//!
//! Usado quando o portal Camera não existe (ex.: alguns setups de Hyprland sem
//! `xdg-desktop-portal-gnome`/`-kde` para câmera). Quem codifica abre o dispositivo
//! com `v4l2src device=/dev/videoN`, que também é movido pelos quadros do driver.

use std::path::{Path, PathBuf};

/// Um dispositivo de câmera V4L2.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispositivoV4l2 {
    pub caminho: PathBuf,
    pub nome: String,
}

/// Lista as câmeras V4L2 (só o nó principal de cada aparelho; os nós de metadata, com
/// `index` diferente de 0, ficam de fora).
pub fn cameras_v4l2() -> Vec<DispositivoV4l2> {
    listar_em(Path::new("/sys/class/video4linux"), Path::new("/dev"))
}

fn listar_em(sys: &Path, dev: &Path) -> Vec<DispositivoV4l2> {
    let Ok(dir) = std::fs::read_dir(sys) else {
        return Vec::new();
    };
    let mut v: Vec<DispositivoV4l2> = dir
        .flatten()
        .filter_map(|e| {
            let nome_no = e.file_name().into_string().ok()?;
            if !nome_no.starts_with("video") {
                return None;
            }
            let base = e.path();
            let indice = std::fs::read_to_string(base.join("index")).unwrap_or_else(|_| "0".into());
            if indice.trim() != "0" {
                return None;
            }
            let nome = std::fs::read_to_string(base.join("name"))
                .unwrap_or_default()
                .trim()
                .to_string();
            Some(DispositivoV4l2 {
                caminho: dev.join(&nome_no),
                nome,
            })
        })
        .collect();
    v.sort_by(|a, b| a.caminho.cmp(&b.caminho));
    v
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn ignora_nos_de_metadata() {
        let raiz = std::env::temp_dir().join(format!("bifrost-v4l2-{}", std::process::id()));
        for (no, idx, nome) in [
            ("video0", "0", "Webcam C920"),
            ("video1", "1", "Webcam C920"),
            ("video2", "0", "OBS"),
        ] {
            let d = raiz.join(no);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("index"), idx).unwrap();
            std::fs::write(d.join("name"), format!("{nome}\n")).unwrap();
        }
        let v = listar_em(&raiz, Path::new("/dev"));
        assert_eq!(
            v,
            vec![
                DispositivoV4l2 {
                    caminho: "/dev/video0".into(),
                    nome: "Webcam C920".into()
                },
                DispositivoV4l2 {
                    caminho: "/dev/video2".into(),
                    nome: "OBS".into()
                },
            ]
        );
        let _ = std::fs::remove_dir_all(raiz);
    }
}
