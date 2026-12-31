//! Configuração lembrada entre aberturas.
//!
//! `~/.config/bifrost/config.toml` (Linux, respeita `XDG_CONFIG_HOME`) ou
//! `%APPDATA%\Bifrost\config.toml` (Windows). Tem o service token do Cloudflare Access e
//! os convites da última sala, então o arquivo é gravado com permissão 0600 e nada
//! disso vai para o log (o `Debug` esconde os valores).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Base HTTP(S) do bifrost-server.
    pub servidor: String,
    pub nome: String,
    /// Service token do Cloudflare Access (vazio = sem Access, ex.: servidor em `--dev`).
    pub access: Access,
    /// Última sala, para entrar de novo com um clique.
    pub ultima_sala: Option<UltimaSala>,
    pub transmissao: PreferenciasTransmissao,
    /// Força "reduzir movimento" (além do que o sistema disser).
    pub reduzir_movimento: bool,
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Access {
    pub client_id: String,
    pub client_secret: String,
}

impl Access {
    pub fn vazio(&self) -> bool {
        self.client_id.trim().is_empty() || self.client_secret.trim().is_empty()
    }

    /// Cabeçalhos para o `bifrost_sinal::Conexao`.
    pub fn cabecalhos(&self) -> Vec<(String, String)> {
        if self.vazio() {
            return Vec::new();
        }
        vec![
            ("CF-Access-Client-Id".into(), self.client_id.trim().into()),
            (
                "CF-Access-Client-Secret".into(),
                self.client_secret.trim().into(),
            ),
        ]
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct UltimaSala {
    pub sala: String,
    pub convite_espectador: String,
    /// Só quando foi você quem criou a sala.
    #[serde(default)]
    pub convite_emissor: Option<String>,
    /// Expiração dos convites (segundos Unix), quando conhecida.
    #[serde(default)]
    pub expira: Option<u64>,
}

fn volume_padrao() -> f32 {
    1.0
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PreferenciasTransmissao {
    pub conteudo: Conteudo,
    pub qualidade: Qualidade,
    /// Programas escolhidos para o som (vazio = todos, menos o Discord e o próprio Bifrost).
    pub programas: Vec<String>,
    pub silenciado: bool,
    /// Ganho do som da tela transmitida (`0.0..=1.5`, padrão `1.0`).
    #[serde(default = "volume_padrao")]
    pub volume: f32,
}

impl Default for PreferenciasTransmissao {
    fn default() -> Self {
        Self {
            conteudo: Conteudo::Jogo,
            qualidade: Qualidade::Automatica,
            programas: Vec::new(),
            silenciado: false,
            volume: 1.0,
        }
    }
}

/// "Conteúdo: Jogo ou vídeo | Texto ou código" (o `contentHint` da web).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Conteudo {
    Jogo,
    Texto,
}

/// Qualidade automática (pela banda de quem assiste) ou fixa.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Qualidade {
    Automatica,
    Fixa { fps: u32, kbps: u32 },
}

/// As qualidades fixas oferecidas no menu.
pub const QUALIDADES_FIXAS: [(u32, u32); 4] = [(60, 12_000), (60, 8_000), (30, 6_000), (30, 3_000)];

impl Qualidade {
    pub fn rotulo(&self) -> String {
        match self {
            Qualidade::Automatica => "Qualidade automática".into(),
            Qualidade::Fixa { fps, kbps } => {
                format!("{fps} fps, {:.1} Mbps", *kbps as f32 / 1000.0)
            }
        }
    }
}

impl std::fmt::Debug for Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Config")
            .field("servidor", &self.servidor)
            .field("nome", &self.nome)
            .field("access", &(!self.access.vazio()).then_some("<definido>"))
            .field(
                "ultima_sala",
                &self.ultima_sala.as_ref().map(|s| s.sala.as_str()),
            )
            .finish_non_exhaustive()
    }
}

pub fn caminho() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("Bifrost").join("config.toml"))
    }
    #[cfg(not(windows))]
    {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
        Some(base.join("bifrost").join("config.toml"))
    }
}

impl Config {
    /// Lê a configuração (ausente ou com erro = padrão; o erro vai para o log sem conteúdo).
    pub fn carregar() -> Self {
        let Some(c) = caminho() else {
            return Self::padrao();
        };
        match std::fs::read_to_string(&c) {
            Ok(t) => match toml::from_str::<Config>(&t) {
                Ok(cfg) => cfg,
                Err(e) => {
                    log::warn!(
                        "config: {} ilegível ({}); usando o padrão",
                        c.display(),
                        e.message()
                    );
                    Self::padrao()
                }
            },
            Err(_) => Self::padrao(),
        }
    }

    pub fn padrao() -> Self {
        Self {
            servidor: "http://127.0.0.1:8090".into(),
            ..Default::default()
        }
    }

    /// Grava em um temporário 0600 e troca pelo arquivo (nunca fica meio escrito).
    pub fn salvar(&self) -> std::io::Result<()> {
        let c = caminho().ok_or_else(|| std::io::Error::other("sem pasta de configuração"))?;
        self.salvar_em(&c)
    }

    pub fn salvar_em(&self, c: &std::path::Path) -> std::io::Result<()> {
        if let Some(dir) = c.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let texto = toml::to_string_pretty(self).map_err(std::io::Error::other)?;
        let tmp = c.with_extension("toml.tmp");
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
            f.write_all(texto.as_bytes())?;
            f.sync_all()?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
        }
        std::fs::rename(tmp, c)
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn ida_e_volta_com_permissao() {
        let dir = std::env::temp_dir().join(format!("bifrost-app-cfg-{}", std::process::id()));
        let c = dir.join("config.toml");
        let cfg = Config {
            servidor: "https://b.exemplo.com".into(),
            nome: "Clevs".into(),
            access: Access {
                client_id: "id".into(),
                client_secret: "segredo".into(),
            },
            ultima_sala: Some(UltimaSala {
                sala: "abc".into(),
                convite_espectador: "x.y".into(),
                convite_emissor: None,
                expira: Some(10),
            }),
            transmissao: PreferenciasTransmissao {
                qualidade: Qualidade::Fixa {
                    fps: 30,
                    kbps: 6000,
                },
                ..Default::default()
            },
            reduzir_movimento: true,
        };
        cfg.salvar_em(&c).unwrap();
        let lido: Config = toml::from_str(&std::fs::read_to_string(&c).unwrap()).unwrap();
        assert_eq!(lido, cfg);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&c).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert!(!format!("{cfg:?}").contains("segredo"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn arquivo_parcial_usa_padroes() {
        let cfg: Config = toml::from_str("nome = \"Ana\"").unwrap();
        assert_eq!(cfg.nome, "Ana");
        assert_eq!(cfg.transmissao.conteudo, Conteudo::Jogo);
        assert_eq!(
            Qualidade::Fixa {
                fps: 30,
                kbps: 6000
            }
            .rotulo(),
            "30 fps, 6.0 Mbps"
        );
    }
}
