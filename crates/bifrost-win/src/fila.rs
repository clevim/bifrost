//! Fila limitada que descarta o item MAIS ANTIGO quando enche.
//!
//! Para transmissão ao vivo, quadro velho não tem valor: se quem consome atrasar, é melhor
//! perder o quadro de 50 ms atrás do que acumular atraso. A `std::sync::mpsc` só sabe recusar
//! o novo (ou bloquear quem produz, o que travaria a thread do Windows que entrega os quadros),
//! por isso esta fila pequena com `Mutex` + `Condvar`.

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Resultado de esperar o próximo item de um fluxo (quadros de tela ou blocos de áudio).
#[derive(Debug)]
pub enum Recebido<T> {
    /// Chegou um item.
    Item(T),
    /// O tempo de espera acabou e nada chegou (tela parada não gera quadro, por exemplo).
    NadaAinda,
    /// A captura terminou (janela fechada, dispositivo sumiu ou a captura foi parada).
    Encerrado,
}

struct Estado<T> {
    itens: VecDeque<T>,
    fechada: bool,
    descartados: u64,
}

pub(crate) struct Fila<T> {
    estado: Mutex<Estado<T>>,
    sinal: Condvar,
    capacidade: usize,
}

impl<T> Fila<T> {
    pub(crate) fn nova(capacidade: usize) -> Self {
        Self {
            estado: Mutex::new(Estado {
                itens: VecDeque::with_capacity(capacidade),
                fechada: false,
                descartados: 0,
            }),
            sinal: Condvar::new(),
            capacidade: capacidade.max(1),
        }
    }

    fn travar(&self) -> MutexGuard<'_, Estado<T>> {
        // Um pânico com a trava na mão não deixa o estado inconsistente (só VecDeque e contadores),
        // então seguimos com o valor mesmo "envenenado".
        self.estado.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Coloca um item. Se estiver cheia, joga fora o mais antigo. Fila fechada ignora o item.
    pub(crate) fn empurrar(&self, item: T) {
        let mut e = self.travar();
        if e.fechada {
            return;
        }
        if e.itens.len() >= self.capacidade {
            e.itens.pop_front();
            e.descartados += 1;
        }
        e.itens.push_back(item);
        drop(e);
        self.sinal.notify_one();
    }

    /// Marca o fim do fluxo. Itens que já estão na fila ainda podem ser lidos.
    pub(crate) fn fechar(&self) {
        self.travar().fechada = true;
        self.sinal.notify_all();
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn fechada(&self) -> bool {
        self.travar().fechada
    }

    pub(crate) fn descartados(&self) -> u64 {
        self.travar().descartados
    }

    /// Espera até `espera` pelo próximo item.
    pub(crate) fn tirar(&self, espera: Duration) -> Recebido<T> {
        let limite = Instant::now() + espera;
        let mut e = self.travar();
        loop {
            if let Some(item) = e.itens.pop_front() {
                return Recebido::Item(item);
            }
            if e.fechada {
                return Recebido::Encerrado;
            }
            let agora = Instant::now();
            if agora >= limite {
                return Recebido::NadaAinda;
            }
            e = self
                .sinal
                .wait_timeout(e, limite - agora)
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn descarta_o_mais_antigo() {
        let f = Fila::nova(2);
        f.empurrar(1);
        f.empurrar(2);
        f.empurrar(3);
        assert_eq!(f.descartados(), 1);
        assert!(matches!(f.tirar(Duration::ZERO), Recebido::Item(2)));
        assert!(matches!(f.tirar(Duration::ZERO), Recebido::Item(3)));
        assert!(matches!(
            f.tirar(Duration::from_millis(1)),
            Recebido::NadaAinda
        ));
        f.fechar();
        assert!(matches!(f.tirar(Duration::ZERO), Recebido::Encerrado));
    }
}
