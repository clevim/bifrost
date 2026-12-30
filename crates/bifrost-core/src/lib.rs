//! Núcleo do Bifrost v2.
//!
//! - [`proto`]: mensagens de sinalização entre app/página e `bifrost-server`.
//! - [`e2e`]: cifra ponta a ponta e assinatura dos quadros (formato documentado
//!   byte a byte no módulo; vetores fixos em `vetores/e2e-v1.json`).
//! - [`arvore`]: planejador incremental da árvore de espectadores.

#![forbid(unsafe_code)]

pub mod arvore;
pub mod e2e;
pub mod proto;
