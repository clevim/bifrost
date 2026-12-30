//! Fatiador: junta o que o PipeWire entrega (blocos do tamanho do quantum do grafo,
//! ex.: 256, 1024 quadros) e corta em blocos fixos de 10 ms para o Opus, com carimbo de
//! tempo monotônico.
//!
//! Carimbo: quando um buffer chega no instante `agora`, a última amostra dele é "agora"
//! (a latência do grafo é pequena e constante, então não desloca a sincronia). A primeira
//! amostra então é `agora - n/48000`. Enquanto o fluxo é contínuo, os blocos seguintes
//! são carimbados somando 10 ms exatos (sem tremido); se a diferença entre o carimbo
//! esperado e o medido passar de [`Fatiador::TOLERANCIA_NS`] (xrun, programa pausou e
//! voltou), o relógio é reancorado e o bloco sai com `descontinuidade = true`.

use crate::{BlocoAudio, Faixa, CANAIS, DURACAO_BLOCO_NS, QUADROS_POR_BLOCO, TAXA};

/// Acumula amostras e emite blocos de 10 ms.
#[derive(Debug)]
pub struct Fatiador {
    faixa: Faixa,
    acumulado: Vec<f32>,
    /// Carimbo (ns) da primeira amostra em `acumulado`.
    ts_acumulado: Option<u64>,
    descontinuidade: bool,
}

impl Fatiador {
    /// Desvio máximo aceito entre o relógio contado e o medido antes de reancorar.
    pub const TOLERANCIA_NS: u64 = 20_000_000;

    pub fn new(faixa: Faixa) -> Self {
        Self {
            faixa,
            acumulado: Vec::with_capacity(QUADROS_POR_BLOCO * CANAIS * 4),
            ts_acumulado: None,
            descontinuidade: true,
        }
    }

    /// Dura `quadros` a 48 kHz, em ns.
    fn dur_ns(quadros: usize) -> u64 {
        quadros as u64 * 1_000_000_000 / TAXA as u64
    }

    /// Recebe amostras intercaladas com `canais_entrada` canais (1 = mono, duplicado
    /// para estéreo; 2 = estéreo; mais que 2 = só os dois primeiros), chegadas em
    /// `agora_ns`, e devolve os blocos completos.
    pub fn empurrar(
        &mut self,
        amostras: &[f32],
        canais_entrada: usize,
        agora_ns: u64,
    ) -> Vec<BlocoAudio> {
        let canais_entrada = canais_entrada.max(1);
        let quadros = amostras.len() / canais_entrada;
        if quadros == 0 {
            return Vec::new();
        }
        let inicio_medido = agora_ns.saturating_sub(Self::dur_ns(quadros));

        // Onde o relógio contado diz que estas amostras começam.
        let pendentes = self.acumulado.len() / CANAIS;
        let inicio_contado = self.ts_acumulado.map(|t| t + Self::dur_ns(pendentes));
        match inicio_contado {
            Some(c) if c.abs_diff(inicio_medido) <= Self::TOLERANCIA_NS => {}
            Some(_) => {
                // Buraco: descarta o resto incompleto e reancora.
                self.acumulado.clear();
                self.ts_acumulado = Some(inicio_medido);
                self.descontinuidade = true;
            }
            None => self.ts_acumulado = Some(inicio_medido),
        }

        for q in 0..quadros {
            let base = q * canais_entrada;
            let e = amostras[base];
            let d = if canais_entrada >= 2 {
                amostras[base + 1]
            } else {
                e
            };
            self.acumulado.push(e);
            self.acumulado.push(d);
        }

        let tam = QUADROS_POR_BLOCO * CANAIS;
        let mut saida = Vec::with_capacity(self.acumulado.len() / tam);
        let mut usado = 0;
        while self.acumulado.len() - usado >= tam {
            let ts = self.ts_acumulado.unwrap_or(inicio_medido);
            saida.push(BlocoAudio {
                faixa: self.faixa,
                amostras: self.acumulado[usado..usado + tam].to_vec(),
                ts_ns: ts,
                descontinuidade: std::mem::take(&mut self.descontinuidade),
            });
            usado += tam;
            self.ts_acumulado = Some(ts + DURACAO_BLOCO_NS);
        }
        self.acumulado.drain(..usado);
        saida
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    const MS: u64 = 1_000_000;

    #[test]
    fn corta_em_10ms_e_carimba_continuo() {
        let mut f = Fatiador::new(Faixa::Sistema);
        // Quantum de 1024 quadros (21,33 ms) chegando no tempo certo.
        let quantum = 1024;
        let buf = vec![0.25f32; quantum * 2];
        let mut t = 1_000 * MS;
        let mut blocos = Vec::new();
        for _ in 0..10 {
            t += Fatiador::dur_ns(quantum);
            blocos.extend(f.empurrar(&buf, 2, t));
        }
        // 10 * 1024 = 10240 quadros = 21 blocos completos.
        assert_eq!(blocos.len(), 21);
        assert!(blocos[0].descontinuidade);
        assert!(blocos[1..].iter().all(|b| !b.descontinuidade));
        for b in &blocos {
            assert_eq!(b.amostras.len(), QUADROS_POR_BLOCO * CANAIS);
        }
        for par in blocos.windows(2) {
            assert_eq!(par[1].ts_ns - par[0].ts_ns, DURACAO_BLOCO_NS);
        }
        assert_eq!(blocos[0].ts_ns, 1_000 * MS);
    }

    #[test]
    fn mono_vira_estereo() {
        let mut f = Fatiador::new(Faixa::Microfone);
        let mono: Vec<f32> = (0..480).map(|i| i as f32).collect();
        let b = f.empurrar(&mono, 1, 50 * MS);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].faixa, Faixa::Microfone);
        assert_eq!(&b[0].amostras[..6], &[0.0, 0.0, 1.0, 1.0, 2.0, 2.0]);
    }

    #[test]
    fn buraco_reancora() {
        let mut f = Fatiador::new(Faixa::Sistema);
        let buf = vec![0.0f32; 480 * 2];
        let b1 = f.empurrar(&buf, 2, 100 * MS);
        assert_eq!(b1.len(), 1);
        // Próximo chega 500 ms depois (programa pausou).
        let b2 = f.empurrar(&buf, 2, 600 * MS);
        assert_eq!(b2.len(), 1);
        assert!(b2[0].descontinuidade);
        assert_eq!(b2[0].ts_ns, 590 * MS);
        // Tremido pequeno (5 ms) não reancora.
        let b3 = f.empurrar(&buf, 2, 615 * MS);
        assert!(!b3[0].descontinuidade);
        assert_eq!(b3[0].ts_ns, 600 * MS);
    }
}
