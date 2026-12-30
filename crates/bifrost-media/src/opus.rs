//! Utilidades de Opus: duração de um pacote pelo byte TOC (RFC 6716, seção 3.1).

/// Duração (µs) de cada quadro Opus, pela configuração do TOC.
pub fn duracao_quadro_us(toc: u8) -> u32 {
    let config = toc >> 3;
    match config {
        // SILK: 10, 20, 40, 60 ms
        0..=11 => [10_000, 20_000, 40_000, 60_000][(config % 4) as usize],
        // Híbrido: 10, 20 ms
        12..=15 => [10_000, 20_000][(config % 2) as usize],
        // CELT: 2,5, 5, 10, 20 ms
        _ => [2_500, 5_000, 10_000, 20_000][(config % 4) as usize],
    }
}

/// Quantos quadros o pacote tem (código `c` do TOC; para `c = 3` lê o byte seguinte).
pub fn quadros_no_pacote(pacote: &[u8]) -> Option<u32> {
    let toc = *pacote.first()?;
    Some(match toc & 0x3 {
        0 => 1,
        1 | 2 => 2,
        _ => (*pacote.get(1)? & 0x3f) as u32,
    })
}

/// Duração total (µs) do pacote.
pub fn duracao_pacote_us(pacote: &[u8]) -> Option<u32> {
    Some(duracao_quadro_us(*pacote.first()?) * quadros_no_pacote(pacote)?)
}

/// Pacote estéreo?
pub fn estereo(pacote: &[u8]) -> bool {
    pacote.first().is_some_and(|t| t & 0x4 != 0)
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn toc() {
        // CELT banda cheia 10 ms (config 30), estéreo, 1 quadro.
        let p = [(30 << 3) | 0x4, 0xff];
        assert_eq!(duracao_pacote_us(&p), Some(10_000));
        assert!(estereo(&p));
        // SILK NB 20 ms, 2 quadros.
        assert_eq!(duracao_pacote_us(&[(1 << 3) | 1]), Some(40_000));
    }
}
