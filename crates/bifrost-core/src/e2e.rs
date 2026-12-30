//! Cifra ponta a ponta e assinatura dos quadros de mídia.
//!
//! Quem repassa (espectadores da árvore e o repasse do homelab) recebe e reenvia
//! quadros que **não consegue ler nem alterar**: o conteúdo vai cifrado com
//! AES-128-GCM e o quadro inteiro vai assinado com Ed25519 pelo emissor.
//! Só usamos AES-GCM, HKDF-SHA256 e Ed25519 porque são o que a WebCrypto do
//! navegador oferece; a página `web/` implementa exatamente o mesmo formato.
//!
//! # Chaves
//!
//! - **Segredo da época**: 32 bytes aleatórios, conhecidos por quem está na sala.
//!   Quando alguém é expulso, o servidor/emissor sorteia um segredo novo, sobe o
//!   id da época (`u32`) e entrega o segredo novo só a quem fica. O expulso
//!   continua sabendo o segredo velho, mas os quadros novos usam a época nova.
//! - **Chave de assinatura do emissor**: Ed25519, **efêmera** (sorteada a cada
//!   [`Selador::novo`], ou seja, a cada transmissão). A chave pública (32 bytes)
//!   vai para os espectadores pela sinalização.
//! - **Chave AES e base do nonce**, por emissor e por época, com HKDF-SHA256:
//!
//! ```text
//! sal   = "bifrost-v2/e2e/v1"                       (17 bytes ASCII)
//! ikm   = segredo da época                          (32 bytes)
//! info1 = "bifrost-v2 chave aes-128-gcm" || época (u32 big-endian) || chave pública Ed25519 (32 bytes)
//! info2 = "bifrost-v2 nonce"             || época (u32 big-endian) || chave pública Ed25519 (32 bytes)
//! chave_aes  = HKDF-Expand(PRK, info1, 16 bytes)
//! base_nonce = HKDF-Expand(PRK, info2, 12 bytes)
//! ```
//!
//! Na WebCrypto: `importKey("raw", segredo, "HKDF")` e depois
//! `deriveBits({name:"HKDF", hash:"SHA-256", salt, info}, chave, 128)` (e `96` para o nonce).
//!
//! # Formato do quadro (versão 1), byte a byte
//!
//! ```text
//! deslocamento  tamanho  campo
//! 0             1        versão = 0x01
//! 1             1        flags: bit 0 (0x01) = quadro-chave; os outros bits PRECISAM ser 0
//! 2             1        id da faixa (u8: ex. 0 = vídeo da tela, 1 = áudio do sistema...)
//! 3             4        id da época (u32 big-endian)
//! 7             8        número do quadro (u64 big-endian), por faixa
//! ---- fim do cabeçalho em claro: 15 bytes (vai inteiro como AAD do AES-GCM) ----
//! 15            n        texto cifrado AES-128-GCM do payload (mesmo tamanho do payload)
//! 15+n          16       tag do AES-GCM
//! 31+n          64       assinatura Ed25519 (pura, sem pré-hash) sobre os bytes [0, 31+n)
//!                        = cabeçalho || texto cifrado || tag
//! total = payload + 95 bytes
//! ```
//!
//! Na WebCrypto o `encrypt` do AES-GCM já devolve `cifrado || tag`, então os
//! bytes de 15 até 31+n são exatamente a saída de
//! `encrypt({name:"AES-GCM", iv:nonce, additionalData:cabeçalho, tagLength:128}, chave, payload)`.
//!
//! # Nonce
//!
//! ```text
//! nonce (12 bytes) = base_nonce XOR (00 00 00 || faixa (1 byte) || número do quadro (8 bytes, big-endian))
//! ```
//!
//! Por que nunca se repete: a chave AES é única por (segredo da época, época,
//! chave pública do emissor). A chave pública é efêmera, então cada transmissão
//! (e cada reinício do app) tem uma chave AES nova, mesmo que a época não mude.
//! Dentro de uma chave, o nonce é uma função injetiva de (faixa, número), e o
//! [`Selador`] recusa qualquer número que não seja estritamente maior que o
//! último usado naquela faixa (contador guardado inclusive entre trocas de
//! época). Logo o par (chave, nonce) nunca se repete. Com 2^64 números por faixa
//! não há como esgotar o contador. O XOR com `base_nonce` (secreta) só evita que
//! o nonce seja previsível entre chaves diferentes; a unicidade vem do contador.
//! Reusar o nonce no GCM vazaria o XOR dos textos e permitiria forjar tags, por
//! isso o único jeito de fixar a chave de assinatura é [`Selador::com_chave_fixa`],
//! que existe só para vetores de teste.
//!
//! # Por que assinar se o GCM já autentica
//!
//! A tag do GCM só prova que quem selou conhece o segredo da sala, e todo
//! espectador conhece. A assinatura Ed25519 prova que foi **o emissor** e deixa
//! quem só repassa (sem o segredo) conferir a integridade com a chave pública,
//! sem decifrar nada ([`verificar_sem_abrir`] e [`Verificador`]).
//!
//! # Replay
//!
//! Quem abre (e, se quiser, quem repassa) guarda, por (época, faixa), uma janela
//! deslizante de [`JANELA_REPLAY`] números: aceita números novos acima do maior
//! já visto, aceita atrasados dentro da janela uma única vez e recusa os mais
//! velhos que a janela. A janela só avança depois que o quadro passou na
//! assinatura e na cifra, então lixo forjado não move a janela.

use std::collections::HashMap;

use aes_gcm::aead::{AeadInPlace, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce, Tag};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::Zeroizing;

/// Versão do formato do quadro.
pub const VERSAO: u8 = 1;
/// Tamanho do cabeçalho em claro.
pub const TAM_CABECALHO: usize = 15;
/// Tamanho da tag do AES-GCM.
pub const TAM_TAG: usize = 16;
/// Tamanho da assinatura Ed25519.
pub const TAM_ASSINATURA: usize = 64;
/// Bytes que o selo acrescenta ao payload.
pub const SOBRECARGA: usize = TAM_CABECALHO + TAM_TAG + TAM_ASSINATURA;
/// Flag de quadro-chave no byte 1.
pub const FLAG_CHAVE: u8 = 0x01;
/// Quantos números de quadro para trás ainda são aceitos (fora de ordem) por faixa.
pub const JANELA_REPLAY: u64 = 128;
/// Quantas épocas o [`Abridor`] guarda ao mesmo tempo (a atual e a anterior,
/// para a troca não perder quadros em trânsito).
pub const MAX_EPOCAS: usize = 2;

const SAL: &[u8] = b"bifrost-v2/e2e/v1";
const INFO_CHAVE: &[u8] = b"bifrost-v2 chave aes-128-gcm";
const INFO_NONCE: &[u8] = b"bifrost-v2 nonce";

/// Erros de selar/abrir/verificar.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Erro {
    #[error("quadro curto demais")]
    Curto,
    #[error("versão de quadro desconhecida: {0}")]
    Versao(u8),
    #[error("flags desconhecidas: {0:#04x}")]
    Flags(u8),
    #[error("época desconhecida: {0}")]
    EpocaDesconhecida(u32),
    #[error("quadro repetido ou velho demais (faixa {faixa}, número {numero})")]
    Replay { faixa: u8, numero: u64 },
    #[error("assinatura inválida")]
    Assinatura,
    #[error("falha ao decifrar (quadro alterado ou chave errada)")]
    Cifra,
    #[error("número de quadro não aumentou (faixa {faixa}, número {numero}); reusaria o nonce")]
    NumeroNaoAumentou { faixa: u8, numero: u64 },
    #[error("chave pública Ed25519 inválida")]
    ChavePublica,
    #[error("sem fonte de aleatoriedade do sistema")]
    Aleatorio,
}

/// Cabeçalho em claro de um quadro.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cabecalho {
    /// Quadro-chave (o repasse pode usar para saber onde um novo filho começa).
    pub chave: bool,
    pub faixa: u8,
    pub epoca: u32,
    pub numero: u64,
}

impl Cabecalho {
    fn escrever(&self) -> [u8; TAM_CABECALHO] {
        let mut c = [0u8; TAM_CABECALHO];
        c[0] = VERSAO;
        c[1] = if self.chave { FLAG_CHAVE } else { 0 };
        c[2] = self.faixa;
        c[3..7].copy_from_slice(&self.epoca.to_be_bytes());
        c[7..15].copy_from_slice(&self.numero.to_be_bytes());
        c
    }

    /// Lê o cabeçalho (sem verificar nada além do formato).
    pub fn ler(quadro: &[u8]) -> Result<Self, Erro> {
        if quadro.len() < SOBRECARGA {
            return Err(Erro::Curto);
        }
        if quadro[0] != VERSAO {
            return Err(Erro::Versao(quadro[0]));
        }
        if quadro[1] & !FLAG_CHAVE != 0 {
            return Err(Erro::Flags(quadro[1]));
        }
        let mut ep = [0u8; 4];
        ep.copy_from_slice(&quadro[3..7]);
        let mut num = [0u8; 8];
        num.copy_from_slice(&quadro[7..15]);
        Ok(Self {
            chave: quadro[1] & FLAG_CHAVE != 0,
            faixa: quadro[2],
            epoca: u32::from_be_bytes(ep),
            numero: u64::from_be_bytes(num),
        })
    }
}

/// Quadro aberto pelo espectador.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuadroAberto {
    pub cabecalho: Cabecalho,
    pub payload: Vec<u8>,
}

/// Chave AES e base do nonce de um emissor numa época.
struct ChavesEpoca {
    id: u32,
    cifra: Aes128Gcm,
    base_nonce: Zeroizing<[u8; 12]>,
}

impl ChavesEpoca {
    fn derivar(epoca: u32, segredo: &[u8; 32], emissor: &VerifyingKey) -> Self {
        let (chave, base_nonce) = derivar_material(epoca, segredo, emissor);
        Self {
            id: epoca,
            cifra: Aes128Gcm::new((&*chave).into()),
            base_nonce,
        }
    }

    fn nonce(&self, faixa: u8, numero: u64) -> [u8; 12] {
        let mut n = *self.base_nonce;
        n[3] ^= faixa;
        for (b, x) in n[4..].iter_mut().zip(numero.to_be_bytes()) {
            *b ^= x;
        }
        n
    }
}

/// HKDF-SHA256 conforme o comentário do módulo: (chave AES-128, base do nonce).
fn derivar_material(
    epoca: u32,
    segredo: &[u8; 32],
    emissor: &VerifyingKey,
) -> (Zeroizing<[u8; 16]>, Zeroizing<[u8; 12]>) {
    let hk = Hkdf::<Sha256>::new(Some(SAL), segredo);
    let info = |rotulo: &[u8]| {
        let mut v = Vec::with_capacity(rotulo.len() + 36);
        v.extend_from_slice(rotulo);
        v.extend_from_slice(&epoca.to_be_bytes());
        v.extend_from_slice(emissor.as_bytes());
        v
    };
    let mut chave = Zeroizing::new([0u8; 16]);
    let mut base = Zeroizing::new([0u8; 12]);
    // Os tamanhos pedidos (16 e 12) estão muito abaixo do limite do HKDF (255*32).
    hk.expand(&info(INFO_CHAVE), &mut *chave)
        .expect("tamanho válido para HKDF");
    hk.expand(&info(INFO_NONCE), &mut *base)
        .expect("tamanho válido para HKDF");
    (chave, base)
}

fn chave_publica(bytes: &[u8; 32]) -> Result<VerifyingKey, Erro> {
    VerifyingKey::from_bytes(bytes).map_err(|_| Erro::ChavePublica)
}

/// Confere a assinatura de um quadro inteiro e devolve o cabeçalho.
fn conferir_assinatura(publica: &VerifyingKey, quadro: &[u8]) -> Result<Cabecalho, Erro> {
    let cab = Cabecalho::ler(quadro)?;
    let (assinado, assinatura) = quadro.split_at(quadro.len() - TAM_ASSINATURA);
    let mut sig = [0u8; TAM_ASSINATURA];
    sig.copy_from_slice(assinatura);
    publica
        .verify_strict(assinado, &Signature::from_bytes(&sig))
        .map_err(|_| Erro::Assinatura)?;
    Ok(cab)
}

/// Lado do emissor: cifra e assina quadros.
pub struct Selador {
    assinatura: SigningKey,
    epoca: ChavesEpoca,
    /// Último número usado em cada faixa (nunca volta, nem ao trocar de época).
    ultimo: Box<[Option<u64>; 256]>,
}

impl Selador {
    /// Novo selador com chave de assinatura efêmera sorteada pelo sistema.
    pub fn novo(epoca: u32, segredo: &[u8; 32]) -> Result<Self, Erro> {
        let mut semente = Zeroizing::new([0u8; 32]);
        getrandom::fill(&mut *semente).map_err(|_| Erro::Aleatorio)?;
        Ok(Self::com_chave_fixa(&semente, epoca, segredo))
    }

    /// Selador com chave de assinatura dada. **Só para testes e vetores**: dois
    /// seladores com a mesma semente e a mesma época reusariam nonces.
    pub fn com_chave_fixa(semente: &[u8; 32], epoca: u32, segredo: &[u8; 32]) -> Self {
        let assinatura = SigningKey::from_bytes(semente);
        let epoca = ChavesEpoca::derivar(epoca, segredo, &assinatura.verifying_key());
        Self {
            assinatura,
            epoca,
            ultimo: Box::new([None; 256]),
        }
    }

    /// Chave pública Ed25519 (vai para os espectadores pela sinalização).
    pub fn chave_publica(&self) -> [u8; 32] {
        self.assinatura.verifying_key().to_bytes()
    }

    /// Época em uso.
    pub fn epoca(&self) -> u32 {
        self.epoca.id
    }

    /// Passa a selar com a época nova (depois de expulsar alguém).
    pub fn trocar_epoca(&mut self, epoca: u32, segredo: &[u8; 32]) {
        self.epoca = ChavesEpoca::derivar(epoca, segredo, &self.assinatura.verifying_key());
    }

    /// Cifra e assina um quadro. `numero` precisa ser estritamente maior que o
    /// último usado na mesma faixa (senão o nonce se repetiria).
    pub fn selar(
        &mut self,
        faixa: u8,
        numero: u64,
        chave: bool,
        payload: &[u8],
    ) -> Result<Vec<u8>, Erro> {
        let ultimo = &mut self.ultimo[faixa as usize];
        if ultimo.is_some_and(|u| numero <= u) {
            return Err(Erro::NumeroNaoAumentou { faixa, numero });
        }
        let cab = Cabecalho {
            chave,
            faixa,
            epoca: self.epoca.id,
            numero,
        }
        .escrever();
        let mut q = Vec::with_capacity(payload.len() + SOBRECARGA);
        q.extend_from_slice(&cab);
        q.extend_from_slice(payload);
        let nonce = self.epoca.nonce(faixa, numero);
        let tag = self
            .epoca
            .cifra
            .encrypt_in_place_detached(Nonce::from_slice(&nonce), &cab, &mut q[TAM_CABECALHO..])
            .map_err(|_| Erro::Cifra)?;
        q.extend_from_slice(&tag);
        let sig = self.assinatura.sign(&q);
        q.extend_from_slice(&sig.to_bytes());
        *ultimo = Some(numero);
        Ok(q)
    }
}

/// Janela deslizante anti-replay (estilo IPsec/DTLS) de [`JANELA_REPLAY`] números.
#[derive(Debug, Clone, Default)]
struct JanelaReplay {
    maior: Option<u64>,
    /// Bit `i` = número `maior - i` já visto.
    mapa: u128,
}

impl JanelaReplay {
    fn aceita(&self, n: u64) -> bool {
        match self.maior {
            None => true,
            Some(m) if n > m => true,
            Some(m) => {
                let d = m - n;
                d < JANELA_REPLAY && self.mapa & (1u128 << d) == 0
            }
        }
    }

    fn marcar(&mut self, n: u64) {
        match self.maior {
            Some(m) if n <= m => self.mapa |= 1u128 << (m - n),
            Some(m) => {
                let s = n - m;
                self.mapa = if s >= JANELA_REPLAY {
                    0
                } else {
                    self.mapa << s
                };
                self.mapa |= 1;
                self.maior = Some(n);
            }
            None => {
                self.mapa = 1;
                self.maior = Some(n);
            }
        }
    }
}

/// Janelas por (época, faixa).
#[derive(Default)]
struct Janelas(HashMap<(u32, u8), JanelaReplay>);

impl Janelas {
    fn aceita(&self, c: &Cabecalho) -> bool {
        self.0
            .get(&(c.epoca, c.faixa))
            .is_none_or(|j| j.aceita(c.numero))
    }
    fn marcar(&mut self, c: &Cabecalho) {
        self.0
            .entry((c.epoca, c.faixa))
            .or_default()
            .marcar(c.numero);
    }
    fn esquecer_epoca(&mut self, epoca: u32) {
        self.0.retain(|(e, _), _| *e != epoca);
    }
}

/// Lado do espectador: confere e decifra quadros de um emissor.
pub struct Abridor {
    publica: VerifyingKey,
    epocas: Vec<ChavesEpoca>,
    janelas: Janelas,
}

impl Abridor {
    /// `chave_publica` do emissor (veio pela sinalização) e a época atual.
    pub fn novo(
        chave_publica_emissor: &[u8; 32],
        epoca: u32,
        segredo: &[u8; 32],
    ) -> Result<Self, Erro> {
        let publica = chave_publica(chave_publica_emissor)?;
        let mut a = Self {
            publica,
            epocas: Vec::new(),
            janelas: Janelas::default(),
        };
        a.adicionar_epoca(epoca, segredo);
        Ok(a)
    }

    /// Acrescenta uma época (a nova, na troca de chave). Guarda no máximo
    /// [`MAX_EPOCAS`]; a mais antiga é esquecida.
    pub fn adicionar_epoca(&mut self, epoca: u32, segredo: &[u8; 32]) {
        self.esquecer_epoca(epoca);
        self.epocas
            .push(ChavesEpoca::derivar(epoca, segredo, &self.publica));
        while self.epocas.len() > MAX_EPOCAS {
            let velha = self.epocas.remove(0).id;
            self.janelas.esquecer_epoca(velha);
        }
    }

    /// Esquece uma época (ex.: a anterior, passado o tempo de transição).
    pub fn esquecer_epoca(&mut self, epoca: u32) {
        self.epocas.retain(|e| e.id != epoca);
        self.janelas.esquecer_epoca(epoca);
    }

    /// Confere assinatura, replay e cifra; devolve o payload em claro.
    pub fn abrir(&mut self, quadro: &[u8]) -> Result<QuadroAberto, Erro> {
        let cab = Cabecalho::ler(quadro)?;
        let chaves = self
            .epocas
            .iter()
            .find(|e| e.id == cab.epoca)
            .ok_or(Erro::EpocaDesconhecida(cab.epoca))?;
        if !self.janelas.aceita(&cab) {
            return Err(Erro::Replay {
                faixa: cab.faixa,
                numero: cab.numero,
            });
        }
        conferir_assinatura(&self.publica, quadro)?;
        let fim_cifrado = quadro.len() - TAM_ASSINATURA - TAM_TAG;
        let mut payload = quadro[TAM_CABECALHO..fim_cifrado].to_vec();
        let tag = Tag::from_slice(&quadro[fim_cifrado..fim_cifrado + TAM_TAG]);
        let nonce = chaves.nonce(cab.faixa, cab.numero);
        chaves
            .cifra
            .decrypt_in_place_detached(
                Nonce::from_slice(&nonce),
                &quadro[..TAM_CABECALHO],
                &mut payload,
                tag,
            )
            .map_err(|_| Erro::Cifra)?;
        self.janelas.marcar(&cab);
        Ok(QuadroAberto {
            cabecalho: cab,
            payload,
        })
    }
}

/// Para quem só repassa e tem só a chave pública: confere a assinatura (logo,
/// a integridade de cabeçalho, cifrado e tag) sem decifrar. Sem estado, sem replay.
pub fn verificar_sem_abrir(
    chave_publica_emissor: &[u8; 32],
    quadro: &[u8],
) -> Result<Cabecalho, Erro> {
    conferir_assinatura(&chave_publica(chave_publica_emissor)?, quadro)
}

/// Verificador com estado para quem repassa: assinatura + janela anti-replay,
/// para não reenviar lixo nem repetição aos filhos.
pub struct Verificador {
    publica: VerifyingKey,
    janelas: Janelas,
}

impl Verificador {
    pub fn novo(chave_publica_emissor: &[u8; 32]) -> Result<Self, Erro> {
        Ok(Self {
            publica: chave_publica(chave_publica_emissor)?,
            janelas: Janelas::default(),
        })
    }

    /// Confere assinatura e replay; devolve o cabeçalho se o quadro pode seguir.
    pub fn verificar(&mut self, quadro: &[u8]) -> Result<Cabecalho, Erro> {
        let cab = Cabecalho::ler(quadro)?;
        if !self.janelas.aceita(&cab) {
            return Err(Erro::Replay {
                faixa: cab.faixa,
                numero: cab.numero,
            });
        }
        conferir_assinatura(&self.publica, quadro)?;
        self.janelas.marcar(&cab);
        Ok(cab)
    }

    /// Esquece as janelas de uma época que saiu de uso.
    pub fn esquecer_epoca(&mut self, epoca: u32) {
        self.janelas.esquecer_epoca(epoca);
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    const SEGREDO: [u8; 32] = [0x11; 32];
    const SEMENTE: [u8; 32] = [0x22; 32];

    fn par() -> (Selador, Abridor) {
        let s = Selador::com_chave_fixa(&SEMENTE, 1, &SEGREDO);
        let a = Abridor::novo(&s.chave_publica(), 1, &SEGREDO).unwrap();
        (s, a)
    }

    #[test]
    fn ida_e_volta() {
        let (mut s, mut a) = par();
        for (i, tam) in [0usize, 1, 15, 16, 17, 1200, 50_000]
            .into_iter()
            .enumerate()
        {
            let payload: Vec<u8> = (0..tam).map(|x| x as u8).collect();
            let q = s.selar(3, i as u64, i == 0, &payload).unwrap();
            assert_eq!(q.len(), tam + SOBRECARGA);
            // O payload não aparece em claro.
            if tam >= 16 {
                assert_ne!(&q[TAM_CABECALHO..TAM_CABECALHO + tam], &payload[..]);
            }
            let ab = a.abrir(&q).unwrap();
            assert_eq!(ab.payload, payload);
            assert_eq!(
                ab.cabecalho,
                Cabecalho {
                    chave: i == 0,
                    faixa: 3,
                    epoca: 1,
                    numero: i as u64
                }
            );
            assert_eq!(
                verificar_sem_abrir(&s.chave_publica(), &q).unwrap(),
                ab.cabecalho
            );
        }
    }

    #[test]
    fn qualquer_byte_alterado_e_recusado() {
        let (mut s, _) = par();
        let q = s
            .selar(0, 10, true, b"um quadro de video qualquer")
            .unwrap();
        for i in 0..q.len() {
            for bit in [0x01u8, 0x80] {
                let mut x = q.clone();
                x[i] ^= bit;
                // Abridor novo a cada vez para o replay não mascarar o resultado.
                let mut a = Abridor::novo(&s.chave_publica(), 1, &SEGREDO).unwrap();
                assert!(
                    a.abrir(&x).is_err(),
                    "byte {i} bit {bit:#x} passou no abrir"
                );
                assert!(
                    verificar_sem_abrir(&s.chave_publica(), &x).is_err(),
                    "byte {i} bit {bit:#x} passou no verificar"
                );
            }
        }
        // Cortar ou acrescentar bytes também.
        let mut a = Abridor::novo(&s.chave_publica(), 1, &SEGREDO).unwrap();
        assert!(a.abrir(&q[..q.len() - 1]).is_err());
        let mut maior = q.clone();
        maior.push(0);
        assert!(a.abrir(&maior).is_err());
        assert_eq!(a.abrir(&q[..10]), Err(Erro::Curto));
        assert!(a.abrir(&q).is_ok());
    }

    #[test]
    fn outro_emissor_e_recusado() {
        let (_, mut a) = par();
        // Mesmo segredo da sala (um espectador malicioso conhece), outra chave de assinatura.
        let mut intruso = Selador::com_chave_fixa(&[0x33; 32], 1, &SEGREDO);
        let q = intruso.selar(0, 1, true, b"falso").unwrap();
        assert_eq!(a.abrir(&q), Err(Erro::Assinatura));
        assert_eq!(
            verificar_sem_abrir(
                &Selador::com_chave_fixa(&SEMENTE, 1, &SEGREDO).chave_publica(),
                &q
            ),
            Err(Erro::Assinatura)
        );
        // Trocar só a assinatura por uma válida do intruso sobre o mesmo conteúdo
        // também não serve: a chave AES é derivada da chave pública do emissor.
        let (mut s, _) = par();
        let mut q = s.selar(0, 2, false, b"verdadeiro").unwrap();
        let n = q.len() - TAM_ASSINATURA;
        let sig = SigningKey::from_bytes(&[0x33; 32]).sign(&q[..n]);
        q[n..].copy_from_slice(&sig.to_bytes());
        assert_eq!(a.abrir(&q), Err(Erro::Assinatura));
    }

    #[test]
    fn replay_e_recusado() {
        let (mut s, mut a) = par();
        let q: Vec<_> = (0..300u64)
            .map(|n| s.selar(0, n, false, &n.to_be_bytes()).unwrap())
            .collect();
        a.abrir(&q[0]).unwrap();
        assert!(matches!(a.abrir(&q[0]), Err(Erro::Replay { .. })));
        // Fora de ordem dentro da janela: aceito uma vez.
        a.abrir(&q[200]).unwrap();
        a.abrir(&q[150]).unwrap();
        assert!(matches!(a.abrir(&q[150]), Err(Erro::Replay { .. })));
        // Mais velho que a janela: recusado.
        assert!(matches!(
            a.abrir(&q[200 - JANELA_REPLAY as usize]),
            Err(Erro::Replay { .. })
        ));
        a.abrir(&q[200 - JANELA_REPLAY as usize + 1]).unwrap();
        // Faixas têm janelas independentes.
        let outra = s.selar(1, 0, true, b"audio").unwrap();
        a.abrir(&outra).unwrap();
        // O verificador do repasse também barra repetição.
        let mut v = Verificador::novo(&s.chave_publica()).unwrap();
        v.verificar(&q[5]).unwrap();
        assert!(matches!(v.verificar(&q[5]), Err(Erro::Replay { .. })));
        // Quadro forjado não avança a janela.
        let mut forjado = q[299].clone();
        forjado[20] ^= 1;
        assert_eq!(a.abrir(&forjado), Err(Erro::Assinatura));
        a.abrir(&q[299]).unwrap();
    }

    #[test]
    fn selador_nao_reusa_numero() {
        let (mut s, _) = par();
        s.selar(0, 5, true, b"a").unwrap();
        assert_eq!(
            s.selar(0, 5, false, b"b"),
            Err(Erro::NumeroNaoAumentou {
                faixa: 0,
                numero: 5
            })
        );
        assert!(s.selar(0, 4, false, b"b").is_err());
        s.selar(1, 0, false, b"outra faixa").unwrap();
        // Trocar de época não zera o contador.
        s.trocar_epoca(2, &[0x44; 32]);
        assert!(s.selar(0, 5, false, b"c").is_err());
        s.selar(0, 6, false, b"c").unwrap();
    }

    #[test]
    fn troca_de_epoca() {
        let (mut s, mut a) = par();
        let velho = s.selar(0, 1, true, b"epoca 1").unwrap();
        let novo_segredo = [0x55; 32];
        s.trocar_epoca(2, &novo_segredo);
        let novo = s.selar(0, 2, true, b"epoca 2").unwrap();
        assert_eq!(Cabecalho::ler(&novo).unwrap().epoca, 2);

        // O expulso só tem o segredo velho: não abre a época nova.
        let mut expulso = Abridor::novo(&s.chave_publica(), 1, &SEGREDO).unwrap();
        assert_eq!(expulso.abrir(&novo), Err(Erro::EpocaDesconhecida(2)));
        // Nem chutando que o segredo velho vale para a época 2.
        let mut expulso2 = Abridor::novo(&s.chave_publica(), 2, &SEGREDO).unwrap();
        assert_eq!(expulso2.abrir(&novo), Err(Erro::Cifra));

        // Quem fica recebe a época nova e ainda abre quadros velhos em trânsito.
        a.adicionar_epoca(2, &novo_segredo);
        assert_eq!(a.abrir(&novo).unwrap().payload, b"epoca 2");
        assert_eq!(a.abrir(&velho).unwrap().payload, b"epoca 1");
        // Depois de esquecer a época velha, ela é recusada.
        let velho2 = {
            let mut s1 = Selador::com_chave_fixa(&SEMENTE, 1, &SEGREDO);
            s1.selar(0, 100, false, b"x").unwrap()
        };
        a.esquecer_epoca(1);
        assert_eq!(a.abrir(&velho2), Err(Erro::EpocaDesconhecida(1)));
        // Guarda no máximo MAX_EPOCAS.
        a.adicionar_epoca(3, &[0x66; 32]);
        a.adicionar_epoca(4, &[0x77; 32]);
        assert_eq!(a.abrir(&novo), Err(Erro::EpocaDesconhecida(2)));
    }

    #[test]
    fn flags_e_versao_desconhecidas() {
        let (mut s, mut a) = par();
        let q = s.selar(0, 1, false, b"x").unwrap();
        let mut v = q.clone();
        v[0] = 2;
        assert_eq!(a.abrir(&v), Err(Erro::Versao(2)));
        let mut f = q.clone();
        f[1] = 0x02;
        assert_eq!(a.abrir(&f), Err(Erro::Flags(0x02)));
    }

    #[test]
    fn selador_novo_sorteia_chaves_diferentes() {
        let a = Selador::novo(1, &SEGREDO).unwrap();
        let b = Selador::novo(1, &SEGREDO).unwrap();
        assert_ne!(a.chave_publica(), b.chave_publica());
    }

    /// Vetores fixos em `vetores/e2e-v1.json`, para a página web conferir a
    /// mesma derivação, nonce, cifra e assinatura com a WebCrypto.
    #[test]
    fn vetor_fixo() {
        let json: serde_json::Value =
            serde_json::from_str(include_str!("../vetores/e2e-v1.json")).unwrap();
        let h = |v: &serde_json::Value| hex::decode(v.as_str().unwrap()).unwrap();
        for caso in json["casos"].as_array().unwrap() {
            let segredo: [u8; 32] = h(&caso["segredo_epoca"]).try_into().unwrap();
            let semente: [u8; 32] = h(&caso["semente_ed25519"]).try_into().unwrap();
            let epoca = caso["epoca"].as_u64().unwrap() as u32;
            let faixa = caso["faixa"].as_u64().unwrap() as u8;
            let numero: u64 = caso["numero"].as_str().unwrap().parse().unwrap();
            let chave = caso["quadro_chave"].as_bool().unwrap();
            let payload = h(&caso["payload"]);

            let mut s = Selador::com_chave_fixa(&semente, epoca, &segredo);
            assert_eq!(s.chave_publica().to_vec(), h(&caso["chave_publica"]));
            let publica = VerifyingKey::from_bytes(&s.chave_publica()).unwrap();
            let (k, base) = derivar_material(epoca, &segredo, &publica);
            assert_eq!(k.to_vec(), h(&caso["chave_aes"]));
            assert_eq!(base.to_vec(), h(&caso["base_nonce"]));
            assert_eq!(s.epoca.nonce(faixa, numero).to_vec(), h(&caso["nonce"]));

            let q = s.selar(faixa, numero, chave, &payload).unwrap();
            assert_eq!(hex::encode(&q), caso["quadro"].as_str().unwrap());
            let mut a = Abridor::novo(&s.chave_publica(), epoca, &segredo).unwrap();
            assert_eq!(a.abrir(&q).unwrap().payload, payload);
        }
    }

    /// `cargo test -p bifrost-core --release -- --ignored --nocapture medir`
    #[test]
    #[ignore]
    fn medir_50kb() {
        use std::time::Instant;
        let (mut s, mut a) = par();
        let payload = vec![0xA5u8; 50 * 1024];
        let n = 2000u64;
        let mut quadros = Vec::with_capacity(n as usize);
        let t = Instant::now();
        for i in 0..n {
            quadros.push(s.selar(0, i, false, &payload).unwrap());
        }
        let selar = t.elapsed() / n as u32;
        let pk = s.chave_publica();
        let t = Instant::now();
        for q in &quadros {
            verificar_sem_abrir(&pk, q).unwrap();
        }
        let verificar = t.elapsed() / n as u32;
        let t = Instant::now();
        for q in &quadros {
            a.abrir(q).unwrap();
        }
        let abrir = t.elapsed() / n as u32;
        println!(
            "50 KB: selar {selar:?}, abrir {abrir:?}, verificar_sem_abrir {verificar:?} por quadro"
        );
    }
}
