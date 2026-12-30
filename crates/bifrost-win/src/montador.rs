//! Monta blocos PCM de exatamente 10 ms (480 quadros a 48 kHz, estéreo f32 intercalado)
//! a partir dos pacotes de tamanho variável que o WASAPI entrega.
//!
//! Também cuida do relógio: cada bloco leva o instante (em unidades de 100 ns do
//! QueryPerformanceCounter, o mesmo relógio do `SystemRelativeTime` dos quadros de tela)
//! do seu primeiro quadro de áudio. Quando há buraco (o loopback do Windows simplesmente
//! não entrega nada enquanto ninguém toca som), preenchemos com silêncio para o fluxo ficar
//! contínuo e o Opus/envio do outro lado não precisar adivinhar.

/// Taxa de amostragem da saída.
pub const TAXA: u32 = 48_000;
/// Canais da saída (estéreo).
pub const CANAIS: usize = 2;
/// Quadros de áudio (um quadro = uma amostra por canal) em cada bloco de 10 ms.
pub const QUADROS_POR_BLOCO: usize = 480;
/// Duração de um bloco em unidades de 100 ns.
pub const DURACAO_BLOCO_100NS: i64 = 100_000;

const AMOSTRAS_POR_BLOCO: usize = QUADROS_POR_BLOCO * CANAIS;
/// Diferença de relógio a partir da qual consideramos que houve buraco ou salto (20 ms).
const LIMIAR_SALTO_100NS: i64 = 200_000;
/// Maior buraco preenchido de uma vez (1 s); acima disso só pulamos o relógio.
const MAX_PREENCHER_QUADROS: i64 = TAXA as i64;

/// Um bloco de 10 ms de áudio.
#[derive(Clone, Debug)]
pub struct BlocoPcm {
    /// 960 amostras f32 intercaladas (E, D, E, D, ...), de -1.0 a 1.0.
    pub amostras: Vec<f32>,
    /// Instante do primeiro quadro, em 100 ns no relógio do QueryPerformanceCounter.
    pub tempo_100ns: i64,
    /// Todas as amostras são zero (silêncio de verdade ou preenchido por nós).
    pub silencio: bool,
    /// Houve buraco ou salto de relógio logo antes deste bloco.
    pub descontinuidade: bool,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl BlocoPcm {
    /// Instante em nanossegundos (mesma unidade do `ts_ns` do bifrost-audio no Linux; a base
    /// aqui é o QueryPerformanceCounter).
    pub fn ts_ns(&self) -> u64 {
        self.tempo_100ns.max(0) as u64 * 100
    }
}

fn quadros_para_100ns(quadros: i64) -> i64 {
    quadros * 10_000_000 / TAXA as i64
}

fn cem_ns_para_quadros(t: i64) -> i64 {
    t * TAXA as i64 / 10_000_000
}

#[derive(Default)]
pub(crate) struct Montador {
    pendente: Vec<f32>,
    /// Instante do primeiro quadro em `pendente`.
    inicio: Option<i64>,
    proximo_descontinuo: bool,
}

impl Montador {
    pub(crate) fn novo() -> Self {
        Self {
            pendente: Vec::with_capacity(AMOSTRAS_POR_BLOCO * 4),
            ..Default::default()
        }
    }

    fn quadros_pendentes(&self) -> i64 {
        (self.pendente.len() / CANAIS) as i64
    }

    /// Instante em que deveria começar o próximo quadro que chegar.
    pub(crate) fn esperado(&self) -> Option<i64> {
        self.inicio
            .map(|i| i + quadros_para_100ns(self.quadros_pendentes()))
    }

    /// Recebe um pacote (amostras intercaladas estéreo) cujo primeiro quadro aconteceu em `tempo`.
    pub(crate) fn empurrar(
        &mut self,
        amostras: &[f32],
        tempo: i64,
        descontinuidade: bool,
        saida: &mut impl FnMut(BlocoPcm),
    ) {
        if descontinuidade {
            self.proximo_descontinuo = true;
        }
        match self.esperado() {
            None => self.inicio = Some(tempo),
            Some(esperado) => {
                let diferenca = tempo - esperado;
                if diferenca > LIMIAR_SALTO_100NS {
                    // Buraco: ninguém tocou nada por um tempo. Completa com silêncio.
                    let quadros = cem_ns_para_quadros(diferenca);
                    if quadros <= MAX_PREENCHER_QUADROS {
                        self.pendente
                            .resize(self.pendente.len() + quadros as usize * CANAIS, 0.0);
                    } else {
                        // Buraco grande demais: descarta o que sobrou e recomeça no relógio novo.
                        self.pendente.clear();
                        self.inicio = Some(tempo);
                    }
                    self.proximo_descontinuo = true;
                } else if diferenca < -LIMIAR_SALTO_100NS {
                    // O relógio do pacote voltou (deriva entre o relógio da placa e o QPC, ou
                    // timestamp ruim): reancoramos mantendo a contagem de amostras.
                    self.inicio = Some(tempo - quadros_para_100ns(self.quadros_pendentes()));
                    self.proximo_descontinuo = true;
                }
            }
        }
        self.pendente.extend_from_slice(amostras);
        self.emitir(saida);
    }

    /// Sem pacotes há um tempo (loopback parado): gera silêncio até `ate` (blocos inteiros),
    /// para o fluxo não parar. Só preenche se o atraso passar de `folga`.
    pub(crate) fn preencher_silencio_ate(
        &mut self,
        ate: i64,
        folga: i64,
        saida: &mut impl FnMut(BlocoPcm),
    ) {
        let Some(esperado) = self.esperado() else {
            // Nunca chegou nada: começa o relógio agora.
            self.inicio = Some(ate);
            return;
        };
        if ate - esperado <= folga {
            return;
        }
        let quadros = cem_ns_para_quadros(ate - esperado).min(MAX_PREENCHER_QUADROS);
        // Arredonda para fechar blocos inteiros.
        let faltam_para_fechar = (QUADROS_POR_BLOCO as i64
            - self.quadros_pendentes() % QUADROS_POR_BLOCO as i64)
            % QUADROS_POR_BLOCO as i64;
        let quadros = if quadros < faltam_para_fechar {
            return;
        } else {
            faltam_para_fechar
                + (quadros - faltam_para_fechar) / QUADROS_POR_BLOCO as i64
                    * QUADROS_POR_BLOCO as i64
        };
        self.pendente
            .resize(self.pendente.len() + quadros as usize * CANAIS, 0.0);
        self.emitir(saida);
    }

    fn emitir(&mut self, saida: &mut impl FnMut(BlocoPcm)) {
        let mut consumidas = 0;
        while self.pendente.len() - consumidas >= AMOSTRAS_POR_BLOCO {
            let amostras = self.pendente[consumidas..consumidas + AMOSTRAS_POR_BLOCO].to_vec();
            consumidas += AMOSTRAS_POR_BLOCO;
            let tempo = self.inicio.unwrap_or(0);
            self.inicio = Some(tempo + DURACAO_BLOCO_100NS);
            let silencio = amostras.iter().all(|&a| a == 0.0);
            saida(BlocoPcm {
                amostras,
                tempo_100ns: tempo,
                silencio,
                descontinuidade: std::mem::take(&mut self.proximo_descontinuo),
            });
        }
        self.pendente.drain(..consumidas);
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    fn coletar(m: &mut Montador, amostras: &[f32], tempo: i64) -> Vec<BlocoPcm> {
        let mut v = Vec::new();
        m.empurrar(amostras, tempo, false, &mut |b| v.push(b));
        v
    }

    #[test]
    fn blocos_de_10ms_com_relogio() {
        let mut m = Montador::novo();
        // 7 ms (336 quadros) + 7 ms: sai um bloco de 10 ms no instante do primeiro pacote.
        let pacote = vec![0.5f32; 336 * 2];
        assert!(coletar(&mut m, &pacote, 1_000_000).is_empty());
        let b = coletar(&mut m, &pacote, 1_070_000);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].amostras.len(), 960);
        assert_eq!(b[0].tempo_100ns, 1_000_000);
        assert!(!b[0].silencio);
        assert_eq!(m.esperado(), Some(1_140_000));
    }

    #[test]
    fn buraco_vira_silencio() {
        let mut m = Montador::novo();
        let pacote = vec![0.5f32; 480 * 2];
        assert_eq!(coletar(&mut m, &pacote, 0).len(), 1);
        // Próximo pacote só 100 ms depois do esperado: 10 blocos de silêncio + 1 de som.
        let b = coletar(&mut m, &pacote, 100_000 + 1_000_000);
        assert_eq!(b.len(), 11);
        assert!(b[0].descontinuidade && b[0].silencio);
        assert_eq!(b[10].tempo_100ns, 1_100_000);
        assert!(!b[10].silencio);
    }

    #[test]
    fn preenche_quando_parado() {
        let mut m = Montador::novo();
        let mut v = Vec::new();
        m.preencher_silencio_ate(0, 0, &mut |b| v.push(b));
        assert!(v.is_empty());
        m.preencher_silencio_ate(300_000, 100_000, &mut |b| v.push(b));
        assert_eq!(v.len(), 3);
        assert!(v.iter().all(|b| b.silencio));
        assert_eq!(v[2].tempo_100ns, 200_000);
    }
}
