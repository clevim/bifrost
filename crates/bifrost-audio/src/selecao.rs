//! Quais programas entram na captura.

use crate::Programa;

/// Casa um programa pelo nome (sem diferenciar maiúsculas), procurando em
/// `application.name`, `application.process.binary` e `node.name`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filtro {
    /// Trecho do nome, em minúsculas.
    pub nome: String,
}

impl Filtro {
    pub fn nome(nome: impl AsRef<str>) -> Self {
        Self {
            nome: nome.as_ref().to_lowercase(),
        }
    }

    /// O Discord (app, Vesktop/Vencord e WebCord).
    pub fn discord() -> Vec<Self> {
        ["discord", "vesktop", "webcord", "legcord", "armcord"]
            .iter()
            .map(Self::nome)
            .collect()
    }

    pub fn casa(&self, p: &Programa) -> bool {
        if self.nome.is_empty() {
            return false;
        }
        let tem = |s: &str| s.to_lowercase().contains(&self.nome);
        tem(&p.nome) || tem(&p.nome_no) || p.binario.as_deref().is_some_and(tem)
    }
}

/// Modo de captura dos programas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selecao {
    /// Todo programa que toca som, menos estes (o próprio Bifrost é sempre excluído).
    TudoMenos(Vec<Filtro>),
    /// Só estes programas.
    So(Vec<Filtro>),
}

impl Default for Selecao {
    fn default() -> Self {
        Selecao::TudoMenos(Vec::new())
    }
}

/// Decide se um programa entra na captura. `meu_pid` é o pid do próprio processo:
/// nunca capturamos a nós mesmos (sem eco do que o Bifrost tocar).
pub fn deve_capturar(sel: &Selecao, p: &Programa, meu_pid: u32) -> bool {
    if p.pid == Some(meu_pid) {
        return false;
    }
    match sel {
        Selecao::TudoMenos(fora) => !fora.iter().any(|f| f.casa(p)),
        Selecao::So(dentro) => dentro.iter().any(|f| f.casa(p)),
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    fn prog(nome: &str, bin: Option<&str>, pid: u32) -> Programa {
        Programa {
            id_no: 1,
            nome: nome.into(),
            binario: bin.map(Into::into),
            pid: Some(pid),
            icone: None,
            nome_no: format!("{nome}-no"),
            midia: None,
        }
    }

    #[test]
    fn exclui_a_si_mesmo_e_discord() {
        let sel = Selecao::TudoMenos(Filtro::discord());
        assert!(!deve_capturar(
            &sel,
            &prog("Firefox", Some("firefox"), 10),
            10
        ));
        assert!(deve_capturar(
            &sel,
            &prog("Firefox", Some("firefox"), 10),
            99
        ));
        assert!(!deve_capturar(
            &sel,
            &prog("WEBRTC VoiceEngine", Some("Discord"), 11),
            99
        ));
        assert!(!deve_capturar(&sel, &prog("vesktop", None, 12), 99));
    }

    #[test]
    fn so_os_escolhidos() {
        let sel = Selecao::So(vec![Filtro::nome("spotify")]);
        assert!(deve_capturar(
            &sel,
            &prog("Spotify", Some("spotify"), 3),
            99
        ));
        assert!(!deve_capturar(
            &sel,
            &prog("Firefox", Some("firefox"), 4),
            99
        ));
        assert!(!deve_capturar(
            &Selecao::So(vec![Filtro::nome("")]),
            &prog("x", None, 5),
            99
        ));
    }
}
