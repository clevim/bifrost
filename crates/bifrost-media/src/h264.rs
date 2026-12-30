//! Utilidades de H.264 Annex B: separar NALs, achar SPS/PPS/IDR e o perfil.

/// Tipo de NAL: fatia IDR (quadro-chave).
pub const NAL_IDR: u8 = 5;
/// Tipo de NAL: SPS.
pub const NAL_SPS: u8 = 7;
/// Tipo de NAL: PPS.
pub const NAL_PPS: u8 = 8;

/// Separa as NALs de um trecho Annex B (códigos de início `00 00 01` ou `00 00 00 01`).
pub fn nals(dados: &[u8]) -> Vec<&[u8]> {
    let mut inicios = Vec::new();
    let mut i = 0;
    while i + 3 <= dados.len() {
        if dados[i] == 0 && dados[i + 1] == 0 && dados[i + 2] == 1 {
            inicios.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut v = Vec::with_capacity(inicios.len());
    for (n, &ini) in inicios.iter().enumerate() {
        let mut fim = inicios.get(n + 1).map_or(dados.len(), |&p| p - 3);
        // Tira os zeros do código de início de 4 bytes seguinte.
        while fim > ini && dados[fim - 1] == 0 {
            fim -= 1;
        }
        if fim > ini {
            v.push(&dados[ini..fim]);
        }
    }
    v
}

/// Tipos das NALs (5 bits baixos do primeiro byte).
pub fn tipos(dados: &[u8]) -> Vec<u8> {
    nals(dados).iter().map(|n| n[0] & 0x1f).collect()
}

/// Tem SPS, PPS e IDR (quadro decodificável sozinho)?
pub fn eh_chave_completa(dados: &[u8]) -> bool {
    let t = tipos(dados);
    t.contains(&NAL_SPS) && t.contains(&NAL_PPS) && t.contains(&NAL_IDR)
}

/// `(profile_idc, constraint_flags, level_idc)` do primeiro SPS.
pub fn perfil(dados: &[u8]) -> Option<(u8, u8, u8)> {
    nals(dados)
        .into_iter()
        .find(|n| n[0] & 0x1f == NAL_SPS && n.len() >= 4)
        .map(|n| (n[1], n[2], n[3]))
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn separa_nals() {
        let d = [
            0, 0, 0, 1, 0x67, 0x64, 0, 0x1f, 0, 0, 1, 0x68, 0xee, 0, 0, 0, 1, 0x65, 0x88, 0x84,
        ];
        assert_eq!(tipos(&d), vec![7, 8, 5]);
        assert!(eh_chave_completa(&d));
        assert_eq!(perfil(&d), Some((0x64, 0, 0x1f)));
        assert!(!eh_chave_completa(&[0, 0, 1, 0x41, 0x9a]));
    }
}
