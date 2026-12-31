//! A parte pura da captura no Windows: escolher de quais processos gravar e somar as
//! gravações numa faixa só. Fica separada do WASAPI para ser testada em qualquer sistema.

use std::collections::VecDeque;

use crate::{BlocoAudio, Faixa, CANAIS, DURACAO_BLOCO_NS, QUADROS_POR_BLOCO, TAXA};

/// Quanto a saída anda atrás do relógio: tempo para os pacotes de todos os programas
/// chegarem (o WASAPI entrega a cada ~10 ms e preenche silêncio 30 ms atrasado).
const ATRASO_NS: u64 = 40_000_000;
/// Diferença entre o carimbo e a posição contínua a partir da qual a fonte é realinhada.
/// Abaixo disso é só tremor do carimbo, e realinhar daria um clique.
const TOLERANCIA: u64 = TAXA as u64 / 50; // 20 ms

/// Soma várias fontes numa linha do tempo de blocos de 10 ms.
pub(crate) struct Mistura {
    faixa: Faixa,
    inicio_ns: u64,
    /// Quadro (desde o início) em que `soma` começa.
    base: u64,
    soma: VecDeque<f32>,
}

impl Mistura {
    pub(crate) fn nova(faixa: Faixa, agora_ns: u64) -> Self {
        Self {
            faixa,
            inicio_ns: agora_ns,
            base: 0,
            soma: VecDeque::new(),
        }
    }

    /// Soma `amostras` (estéreo intercalado) capturadas em `ts_ns`. `posicao` é da fonte:
    /// onde o próximo bloco dela continua.
    pub(crate) fn somar(&mut self, posicao: &mut Option<u64>, ts_ns: u64, amostras: &[f32]) {
        let pelo_carimbo = ts_ns.saturating_sub(self.inicio_ns) * TAXA as u64 / 1_000_000_000;
        let pos = match *posicao {
            Some(p) if p.abs_diff(pelo_carimbo) <= TOLERANCIA => p,
            _ => pelo_carimbo,
        };
        *posicao = Some(pos + (amostras.len() / CANAIS) as u64);
        // O que chegou tarde demais (já saiu) é cortado.
        let atrasados = self.base.saturating_sub(pos) as usize * CANAIS;
        let Some(uteis) = amostras.get(atrasados..) else {
            return;
        };
        let de = pos.saturating_sub(self.base) as usize * CANAIS;
        // Carimbo absurdo no futuro: não deixa a memória crescer sem fim.
        if de > TAXA as usize * CANAIS {
            return;
        }
        if self.soma.len() < de + uteis.len() {
            self.soma.resize(de + uteis.len(), 0.0);
        }
        for (s, a) in self.soma.range_mut(de..).zip(uteis) {
            *s += a;
        }
    }

    /// O próximo bloco, se já deu tempo de todos chegarem. Sem som, sai silêncio.
    pub(crate) fn tirar(&mut self, agora_ns: u64) -> Option<BlocoAudio> {
        let ts_ns = self.inicio_ns + self.base / QUADROS_POR_BLOCO as u64 * DURACAO_BLOCO_NS;
        if ts_ns + DURACAO_BLOCO_NS + ATRASO_NS > agora_ns {
            return None;
        }
        let n = QUADROS_POR_BLOCO * CANAIS;
        if self.soma.len() < n {
            self.soma.resize(n, 0.0);
        }
        let amostras = self.soma.drain(..n).map(|a| a.clamp(-1.0, 1.0)).collect();
        let descontinuidade = self.base == 0;
        self.base += QUADROS_POR_BLOCO as u64;
        Some(BlocoAudio {
            faixa: self.faixa,
            amostras,
            ts_ns,
            descontinuidade,
        })
    }
}

/// Um processo: pid, pid do pai, executável.
pub(crate) type Processo = (u32, u32, String);

/// De quais processos gravar, sabendo que o Windows grava um processo **e todos os
/// descendentes**.
///
/// - `alvos` (quem toca som e foi escolhido) sobem até o ancestral de mesmo executável:
///   navegador e Spotify tocam por processos filhos que vêm e vão;
/// - uma árvore que contenha um dos `proibidos` (o próprio Bifrost, o Discord) não serve:
///   traria eco. Acontece com o `explorer.exe`, pai de quase tudo;
/// - uma árvore dentro de outra já escolhida sai, senão o som entraria dobrado.
pub(crate) fn arvores(processos: &[Processo], alvos: &[u32], proibidos: &[u32]) -> Vec<u32> {
    let achar = |pid: u32| processos.iter().find(|p| p.0 == pid);
    // O pid do pai pode ter sido reaproveitado e formar um laço: 64 níveis bastam.
    let ancestrais = |pid: u32| {
        std::iter::successors(achar(pid), move |p| achar(p.1))
            .take(64)
            .map(|p| p.0)
    };
    let contem = |raiz: u32, pid: u32| raiz == pid || ancestrais(pid).any(|a| a == raiz);
    let livre = |raiz: u32| !proibidos.iter().any(|p| contem(raiz, *p));
    let mut raizes: Vec<u32> = alvos
        .iter()
        .filter_map(|&pid| {
            let nome = achar(pid).map(|p| p.2.to_lowercase());
            let raiz = ancestrais(pid)
                .take_while(|a| achar(*a).map(|p| p.2.to_lowercase()) == nome)
                .last()
                .unwrap_or(pid);
            [raiz, pid].into_iter().find(|r| livre(*r))
        })
        .collect();
    raizes.sort_unstable();
    raizes.dedup();
    let todas = raizes.clone();
    raizes.retain(|r| !todas.iter().any(|o| o != r && contem(*o, *r)));
    raizes
}

#[cfg(test)]
mod testes {
    use super::*;

    const MS: u64 = 1_000_000;

    #[test]
    fn soma_alinha_e_preenche_silencio() {
        let t0 = 5_000 * MS;
        let mut m = Mistura::nova(Faixa::Sistema, t0);
        let bloco = |v: f32| vec![v; QUADROS_POR_BLOCO * CANAIS];
        let (mut a, mut b) = (None, None);
        m.somar(&mut a, t0, &bloco(0.25));
        m.somar(&mut b, t0, &bloco(0.5));
        // Tremor de 3 ms no carimbo: continua colado no anterior.
        m.somar(&mut a, t0 + 13 * MS, &bloco(0.25));
        // Ainda não deu o atraso.
        assert!(m.tirar(t0 + 49 * MS).is_none());
        let p = m.tirar(t0 + 50 * MS).unwrap();
        assert_eq!((p.ts_ns, p.descontinuidade), (t0, true));
        assert!(p.amostras.iter().all(|x| *x == 0.75));
        let s = m.tirar(t0 + 60 * MS).unwrap();
        assert_eq!((s.ts_ns, s.descontinuidade), (t0 + 10 * MS, false));
        assert!(s.amostras.iter().all(|x| *x == 0.25));
        // Ninguém tocando: silêncio, sem parar o fluxo.
        let q = m.tirar(t0 + 70 * MS).unwrap();
        assert!(q.amostras.iter().all(|x| *x == 0.0));
        // Bloco que chega depois de já ter saído: só a parte que ainda cabe.
        let mut c = None;
        m.somar(&mut c, t0 + 25 * MS, &bloco(0.5));
        let r = m.tirar(t0 + 80 * MS).unwrap();
        assert_eq!(r.amostras[0], 0.5);
        assert_eq!(r.amostras[QUADROS_POR_BLOCO * CANAIS - 1], 0.0);
        // Soma alta não passa de 1.
        let (mut d, mut e) = (None, None);
        m.somar(&mut d, t0 + 40 * MS, &bloco(0.9));
        m.somar(&mut e, t0 + 40 * MS, &bloco(0.9));
        assert_eq!(m.tirar(t0 + 90 * MS).unwrap().amostras[0], 1.0);
    }

    #[test]
    fn arvores_sem_eco_nem_dobra() {
        let p = |pid, pai, n: &str| (pid, pai, n.to_string());
        let ps = [
            p(1, 0, "explorer.exe"),
            p(10, 1, "Spotify.exe"),
            p(11, 10, "spotify.exe"),
            p(20, 1, "steam.exe"),
            p(21, 20, "jogo.exe"),
            p(30, 1, "bifrost.exe"),
            p(40, 1, "Discord.exe"),
            p(41, 40, "Discord.exe"),
        ];
        // Sobe ao processo principal; o jogo já está na árvore do Steam.
        assert_eq!(arvores(&ps, &[11, 20, 21], &[30, 41]), [10, 20]);
        assert_eq!(arvores(&ps, &[21], &[30]), [21]);
        // O Explorer é pai do Bifrost e do Discord: fora.
        assert_eq!(arvores(&ps, &[1, 11], &[30]), [10]);
        // Laço por pid reaproveitado não trava.
        assert_eq!(arvores(&[p(5, 6, "a"), p(6, 5, "a")], &[5], &[]).len(), 1);
    }
}
