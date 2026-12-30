//! Utilidades de H.264 Annex-B (sequência de NALs separados por 00 00 01 / 00 00 00 01).
//!
//! Os encoders do Media Foundation entregam Annex-B, mas nem todo encoder de hardware repete
//! SPS/PPS (NAL 7 e 8) dentro de cada quadro-chave: alguns só colocam isso no atributo
//! `MF_MT_MPEG_SEQUENCE_HEADER` do tipo de saída. Quem entra na transmissão no meio precisa
//! de SPS/PPS antes do IDR, então garantimos isso aqui.

/// Percorre os NALs de um buffer Annex-B, devolvendo `(inicio_do_prefixo, inicio_do_nal, fim)`.
pub(crate) fn nals(dados: &[u8]) -> Vec<(usize, usize, usize)> {
    let mut inicios = Vec::new(); // (inicio do prefixo, inicio do NAL)
    let mut i = 0;
    while i + 3 <= dados.len() {
        if dados[i] == 0 && dados[i + 1] == 0 && dados[i + 2] == 1 {
            let prefixo = if i > 0 && dados[i - 1] == 0 { i - 1 } else { i };
            inicios.push((prefixo, i + 3));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut saida = Vec::with_capacity(inicios.len());
    for (k, &(prefixo, nal)) in inicios.iter().enumerate() {
        let fim = inicios.get(k + 1).map(|p| p.0).unwrap_or(dados.len());
        saida.push((prefixo, nal, fim));
    }
    saida
}

/// Tipo do NAL (5 bits baixos do primeiro byte).
pub(crate) fn tipo_nal(dados: &[u8], inicio_nal: usize) -> Option<u8> {
    dados.get(inicio_nal).map(|b| b & 0x1f)
}

pub(crate) fn tem_sps(dados: &[u8]) -> bool {
    nals(dados)
        .iter()
        .any(|&(_, n, _)| tipo_nal(dados, n) == Some(7))
}

pub(crate) fn tem_idr(dados: &[u8]) -> bool {
    nals(dados)
        .iter()
        .any(|&(_, n, _)| tipo_nal(dados, n) == Some(5))
}

/// Copia só os NALs SPS (7) e PPS (8), com prefixo de 4 bytes. Vazio se não houver.
pub(crate) fn extrair_sps_pps(dados: &[u8]) -> Vec<u8> {
    let mut saida = Vec::new();
    for (_, n, fim) in nals(dados) {
        if matches!(tipo_nal(dados, n), Some(7) | Some(8)) {
            saida.extend_from_slice(&[0, 0, 0, 1]);
            saida.extend_from_slice(&dados[n..fim]);
        }
    }
    saida
}

/// O `MF_MT_MPEG_SEQUENCE_HEADER` costuma vir em Annex-B; se vier sem prefixo nenhum,
/// tratamos como um NAL só e colocamos o prefixo.
pub(crate) fn normalizar_cabecalho(bruto: &[u8]) -> Vec<u8> {
    if bruto.is_empty() {
        return Vec::new();
    }
    let extraido = extrair_sps_pps(bruto);
    if !extraido.is_empty() {
        return extraido;
    }
    let mut v = vec![0, 0, 0, 1];
    v.extend_from_slice(bruto);
    v
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn acha_sps_e_idr() {
        let dados = [
            0, 0, 0, 1, 0x67, 1, 2, 0, 0, 1, 0x68, 3, 0, 0, 0, 1, 0x65, 9, 9,
        ];
        assert!(tem_sps(&dados));
        assert!(tem_idr(&dados));
        assert_eq!(
            extrair_sps_pps(&dados),
            vec![0, 0, 0, 1, 0x67, 1, 2, 0, 0, 0, 1, 0x68, 3]
        );
        let so_p = [0, 0, 1, 0x41, 1, 2];
        assert!(!tem_sps(&so_p));
        assert!(!tem_idr(&so_p));
    }

    #[test]
    fn cabecalho_sem_prefixo() {
        assert_eq!(normalizar_cabecalho(&[0x67, 1]), vec![0, 0, 0, 1, 0x67, 1]);
        assert!(normalizar_cabecalho(&[]).is_empty());
    }
}
