//! Cliente STUN mínimo (RFC 5389): só Binding Request / Binding Success Response.
//!
//! Cópia (síncrona, sem tokio) do cliente de `bifrost-server/src/stun.rs`, para não
//! acoplar as crates. O [`Transmissor`](crate::transmissor::Transmissor) manda o pedido
//! pelo MESMO socket UDP da mídia, para que o endereço público descoberto (candidato
//! srflx) seja o mapeamento NAT desse socket.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};

/// Cookie mágico do STUN (RFC 5389 §6).
pub const COOKIE: u32 = 0x2112_A442;
const BINDING_REQUEST: u16 = 0x0001;
const BINDING_SUCCESS: u16 = 0x0101;
const ATTR_MAPPED_ADDRESS: u16 = 0x0001;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;
const CABECALHO: usize = 20;

/// Identificador de transação (96 bits).
pub type Transacao = [u8; 12];

/// Transação aleatória a partir de fontes que já temos (sem crate de aleatoriedade):
/// o `RandomState` da std é semeado pelo sistema a cada criação.
fn transacao_aleatoria() -> Transacao {
    use std::hash::{BuildHasher, Hasher};
    let mut tid = [0u8; 12];
    for (i, pedaco) in tid.chunks_mut(8).enumerate() {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_usize(i);
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default(),
        );
        let b = h.finish().to_le_bytes();
        pedaco.copy_from_slice(&b[..pedaco.len()]);
    }
    tid
}

/// Monta um Binding Request com transação aleatória.
pub fn pedido_binding() -> (Transacao, Vec<u8>) {
    let tid = transacao_aleatoria();
    let mut p = Vec::with_capacity(CABECALHO);
    p.extend_from_slice(&BINDING_REQUEST.to_be_bytes());
    p.extend_from_slice(&0u16.to_be_bytes());
    p.extend_from_slice(&COOKIE.to_be_bytes());
    p.extend_from_slice(&tid);
    (tid, p)
}

/// O pacote é uma resposta STUN de sucesso para a transação `tid`?
pub fn eh_resposta_de(pacote: &[u8], tid: &Transacao) -> bool {
    pacote.len() >= CABECALHO
        && u16::from_be_bytes([pacote[0], pacote[1]]) == BINDING_SUCCESS
        && pacote[4..8] == COOKIE.to_be_bytes()
        && pacote[8..20] == tid[..]
}

/// Lê o endereço mapeado de uma Binding Success Response da transação `tid`.
/// Qualquer coisa fora do formato devolve `None` (nunca entra em pânico).
pub fn ler_resposta(pacote: &[u8], tid: &Transacao) -> Option<SocketAddr> {
    if !eh_resposta_de(pacote, tid) {
        return None;
    }
    let tamanho = usize::from(u16::from_be_bytes([pacote[2], pacote[3]]));
    let corpo = pacote.get(CABECALHO..CABECALHO.checked_add(tamanho)?)?;
    let mut xor = None;
    let mut simples = None;
    let mut i = 0usize;
    while i + 4 <= corpo.len() {
        let tipo = u16::from_be_bytes([corpo[i], corpo[i + 1]]);
        let len = usize::from(u16::from_be_bytes([corpo[i + 2], corpo[i + 3]]));
        let valor = corpo.get(i + 4..i + 4 + len)?;
        match tipo {
            ATTR_XOR_MAPPED_ADDRESS => xor = ler_endereco(valor, Some(tid)),
            ATTR_MAPPED_ADDRESS => simples = ler_endereco(valor, None),
            _ => {}
        }
        // Atributos são alinhados em 4 bytes.
        i += 4 + len.div_ceil(4) * 4;
    }
    xor.or(simples)
}

fn ler_endereco(v: &[u8], xor_tid: Option<&Transacao>) -> Option<SocketAddr> {
    if v.len() < 4 {
        return None;
    }
    let familia = v[1];
    let mut porta = u16::from_be_bytes([v[2], v[3]]);
    let cookie = COOKIE.to_be_bytes();
    if xor_tid.is_some() {
        porta ^= (COOKIE >> 16) as u16;
    }
    let ip = match familia {
        0x01 => {
            let b = v.get(4..8)?;
            let mut o = [b[0], b[1], b[2], b[3]];
            if xor_tid.is_some() {
                for (x, c) in o.iter_mut().zip(cookie) {
                    *x ^= c;
                }
            }
            IpAddr::V4(Ipv4Addr::from(o))
        }
        0x02 => {
            let b = v.get(4..20)?;
            let mut o = [0u8; 16];
            o.copy_from_slice(b);
            if let Some(tid) = xor_tid {
                let mut chave = [0u8; 16];
                chave[..4].copy_from_slice(&cookie);
                chave[4..].copy_from_slice(tid);
                for (x, c) in o.iter_mut().zip(chave) {
                    *x ^= c;
                }
            }
            IpAddr::V6(Ipv6Addr::from(o))
        }
        _ => return None,
    };
    Some(SocketAddr::new(ip, porta))
}

/// Monta uma Binding Success Response com XOR-MAPPED-ADDRESS (para o STUN falso
/// dos testes).
pub fn resposta_binding(tid: &Transacao, endereco: SocketAddr) -> Vec<u8> {
    let cookie = COOKIE.to_be_bytes();
    let porta = endereco.port() ^ (COOKIE >> 16) as u16;
    let mut valor = vec![0u8];
    match endereco.ip() {
        IpAddr::V4(ip) => {
            valor.push(0x01);
            valor.extend_from_slice(&porta.to_be_bytes());
            valor.extend(ip.octets().iter().zip(cookie).map(|(a, b)| a ^ b));
        }
        IpAddr::V6(ip) => {
            valor.push(0x02);
            valor.extend_from_slice(&porta.to_be_bytes());
            let mut chave = [0u8; 16];
            chave[..4].copy_from_slice(&cookie);
            chave[4..].copy_from_slice(tid);
            valor.extend(ip.octets().iter().zip(chave).map(|(a, b)| a ^ b));
        }
    }
    let mut p = Vec::with_capacity(CABECALHO + 4 + valor.len());
    p.extend_from_slice(&BINDING_SUCCESS.to_be_bytes());
    p.extend_from_slice(&((4 + valor.len()) as u16).to_be_bytes());
    p.extend_from_slice(&cookie);
    p.extend_from_slice(tid);
    p.extend_from_slice(&ATTR_XOR_MAPPED_ADDRESS.to_be_bytes());
    p.extend_from_slice(&(valor.len() as u16).to_be_bytes());
    p.extend_from_slice(&valor);
    p
}

/// Resolve `stun:host:porta` (ou `host:porta`, ou só `host`) para um endereço da
/// mesma família de `familia_de`. Recusa `turn:`/`turns:` (o Bifrost nunca usa TURN).
/// Bloqueia no DNS: chame fora do laço de mídia.
pub fn resolver(servidor: &str, familia_de: SocketAddr) -> Option<SocketAddr> {
    let s = servidor.trim();
    if s.starts_with("turn:") || s.starts_with("turns:") {
        return None;
    }
    let s = s.strip_prefix("stun:").unwrap_or(s);
    // `stun:host:porta?transport=udp` (forma de URL do WebRTC).
    let s = s.split('?').next().unwrap_or(s);
    let alvo = if s.parse::<SocketAddr>().is_ok()
        || s.rsplit_once(':')
            .is_some_and(|(h, p)| !h.is_empty() && !h.ends_with(':') && p.parse::<u16>().is_ok())
    {
        s.to_string()
    } else {
        format!("{s}:3478")
    };
    alvo.to_socket_addrs()
        .ok()?
        .find(|a| a.is_ipv4() == familia_de.is_ipv4())
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn ida_e_volta_v4_v6() {
        let (tid, pedido) = pedido_binding();
        assert_eq!(pedido.len(), 20);
        for end in [
            "203.0.113.7:40000".parse::<SocketAddr>().unwrap(),
            "[2001:db8::1]:5000".parse().unwrap(),
        ] {
            let r = resposta_binding(&tid, end);
            assert_eq!(ler_resposta(&r, &tid), Some(end));
            let outra: Transacao = [9; 12];
            assert_eq!(ler_resposta(&r, &outra), None);
        }
    }

    #[test]
    fn transacoes_diferentes() {
        let (a, _) = pedido_binding();
        let (b, _) = pedido_binding();
        assert_ne!(a, b);
    }

    #[test]
    fn lixo_nao_quebra() {
        let tid = [1u8; 12];
        let mut r = resposta_binding(&tid, "1.2.3.4:5".parse().unwrap());
        r[3] = 200;
        assert_eq!(ler_resposta(&r, &tid), None);
        for n in 0..r.len() {
            let _ = ler_resposta(&r[..n], &tid);
        }
        assert_eq!(ler_resposta(&[], &tid), None);
    }

    #[test]
    fn resolve_formas() {
        let v4: SocketAddr = "127.0.0.1:1".parse().unwrap();
        assert_eq!(
            resolver("stun:127.0.0.1:3479", v4),
            Some("127.0.0.1:3479".parse().unwrap())
        );
        assert_eq!(
            resolver("127.0.0.1", v4),
            Some("127.0.0.1:3478".parse().unwrap())
        );
        assert_eq!(resolver("turn:127.0.0.1:3478", v4), None);
    }
}
