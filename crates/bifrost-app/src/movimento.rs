//! Tempo das animações e "reduzir movimento".
//!
//! As curvas são as da web: `--sai: cubic-bezier(.16,1,.3,1)` para quase tudo e
//! `cubic-bezier(.2,.7,.2,1)` na faixa do espectro do cabeçalho.

use std::time::Instant;

/// `cubic-bezier(x1, y1, x2, y2)` do CSS avaliada em `t` (0..1).
pub fn bezier(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t <= 0.0 || t >= 1.0 {
        return t;
    }
    let curva = |a: f32, b: f32, s: f32| {
        let m = 1.0 - s;
        3.0 * m * m * s * a + 3.0 * m * s * s * b + s * s * s
    };
    let derivada = |a: f32, b: f32, s: f32| {
        let m = 1.0 - s;
        3.0 * m * m * a + 6.0 * m * s * (b - a) + 3.0 * s * s * (1.0 - b)
    };
    // Newton a partir de t, com bissecção de reserva.
    let mut s = t;
    for _ in 0..8 {
        let x = curva(x1, x2, s) - t;
        if x.abs() < 1e-5 {
            return curva(y1, y2, s);
        }
        let d = derivada(x1, x2, s);
        if d.abs() < 1e-6 {
            break;
        }
        s = (s - x / d).clamp(0.0, 1.0);
    }
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    s = t;
    for _ in 0..30 {
        let x = curva(x1, x2, s);
        if (x - t).abs() < 1e-5 {
            break;
        }
        if x < t {
            lo = s;
        } else {
            hi = s;
        }
        s = (lo + hi) / 2.0;
    }
    curva(y1, y2, s)
}

/// `var(--sai)`.
pub fn sai(t: f32) -> f32 {
    bezier(0.16, 1.0, 0.3, 1.0, t)
}

/// Segundos de animação entre `inicio` e `agora`. `BIFROST_ANIMACAO_LENTA=10` deixa as
/// animações 10x mais lentas (para conferir quadro a quadro; não muda o vídeo nem a rede).
pub fn decorrido(inicio: Instant, agora: Instant) -> f32 {
    use std::sync::OnceLock;
    static LENTA: OnceLock<f32> = OnceLock::new();
    let f = *LENTA.get_or_init(|| {
        std::env::var("BIFROST_ANIMACAO_LENTA")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .filter(|f| *f >= 1.0)
            .unwrap_or(1.0)
    });
    agora.saturating_duration_since(inicio).as_secs_f32() / f
}

/// Progresso (já com a curva `--sai`) de uma animação de `duracao` segundos que começou em
/// `inicio`. Com "reduzir movimento" a animação pula para o fim, como o
/// `animation-duration:.01ms` da web.
pub fn progresso(inicio: Instant, agora: Instant, duracao: f32, reduzir: bool) -> f32 {
    if reduzir {
        return 1.0;
    }
    sai(decorrido(inicio, agora) / duracao.max(1e-3))
}

/// Progresso cru (linear, 0..1).
pub fn linear(inicio: Instant, agora: Instant, duracao: f32) -> f32 {
    (decorrido(inicio, agora) / duracao.max(1e-3)).clamp(0.0, 1.0)
}

/// O sistema pede menos movimento? Linux: `AnimationDurationFactor=0` no KDE ou
/// `enable-animations=false` no GNOME; Windows: "Efeitos de animação" desligado; qualquer
/// sistema: `BIFROST_MENOS_MOVIMENTO=1`.
pub fn sistema_pede_menos_movimento() -> bool {
    if let Ok(v) = std::env::var("BIFROST_MENOS_MOVIMENTO") {
        return !matches!(v.trim(), "" | "0" | "false" | "nao" | "não");
    }
    #[cfg(target_os = "linux")]
    {
        if kde_sem_animacao() || gnome_sem_animacao() {
            return true;
        }
    }
    #[cfg(windows)]
    {
        if bifrost_win::sem_animacoes() {
            return true;
        }
    }
    false
}

#[cfg(target_os = "linux")]
fn kde_sem_animacao() -> bool {
    let Some(base) = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")))
    else {
        return false;
    };
    let Ok(t) = std::fs::read_to_string(base.join("kdeglobals")) else {
        return false;
    };
    t.lines().any(|l| {
        l.trim()
            .strip_prefix("AnimationDurationFactor=")
            .and_then(|v| v.trim().parse::<f32>().ok())
            .is_some_and(|f| f <= 0.0)
    })
}

#[cfg(target_os = "linux")]
fn gnome_sem_animacao() -> bool {
    // Só pergunta se o gsettings existe e o GNOME está em uso (evita 1 s de espera à toa).
    let desktop = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .to_lowercase();
    if !desktop.contains("gnome") && !desktop.contains("unity") && !desktop.contains("cinnamon") {
        return false;
    }
    std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "enable-animations"])
        .output()
        .ok()
        .is_some_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "false")
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn curva_sai() {
        assert_eq!(sai(0.0), 0.0);
        assert_eq!(sai(1.0), 1.0);
        // começa rápida: na metade do tempo já passou de 90 %
        assert!(sai(0.5) > 0.9, "{}", sai(0.5));
        let mut ant = 0.0;
        for i in 1..=100 {
            let v = sai(i as f32 / 100.0);
            assert!(v + 1e-4 >= ant, "não é monótona em {i}");
            ant = v;
        }
        // ease (.25,.1,.25,1) do CSS em 0.5 ≈ 0.8024
        assert!((bezier(0.25, 0.1, 0.25, 1.0, 0.5) - 0.8024).abs() < 0.002);
    }

    #[test]
    fn reduzir_pula_para_o_fim() {
        let t = Instant::now();
        assert_eq!(progresso(t, t, 1.0, true), 1.0);
        assert_eq!(progresso(t, t, 1.0, false), 0.0);
    }
}
