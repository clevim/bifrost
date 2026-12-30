//! Balde de fichas (token bucket) para limitar a taxa de mensagens.

use std::time::Instant;

/// Balde de fichas: começa cheio, enche `por_segundo` fichas por segundo até `capacidade`.
#[derive(Debug, Clone)]
pub struct Balde {
    capacidade: f64,
    por_segundo: f64,
    fichas: f64,
    ultimo: Instant,
}

impl Balde {
    /// Cria um balde cheio.
    pub fn novo(capacidade: u32, por_segundo: u32, agora: Instant) -> Self {
        Self {
            capacidade: f64::from(capacidade),
            por_segundo: f64::from(por_segundo),
            fichas: f64::from(capacidade),
            ultimo: agora,
        }
    }

    /// Tenta gastar uma ficha. `false` = passou do limite.
    pub fn gastar(&mut self, agora: Instant) -> bool {
        let passou = agora.saturating_duration_since(self.ultimo).as_secs_f64();
        self.ultimo = agora;
        self.fichas = (self.fichas + passou * self.por_segundo).min(self.capacidade);
        if self.fichas >= 1.0 {
            self.fichas -= 1.0;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod testes {
    use super::*;
    use std::time::Duration;

    #[test]
    fn esvazia_e_enche() {
        let t0 = Instant::now();
        let mut b = Balde::novo(3, 2, t0);
        assert!(b.gastar(t0));
        assert!(b.gastar(t0));
        assert!(b.gastar(t0));
        assert!(!b.gastar(t0));
        // Meio segundo depois entra uma ficha.
        assert!(b.gastar(t0 + Duration::from_millis(500)));
        assert!(!b.gastar(t0 + Duration::from_millis(500)));
    }
}
