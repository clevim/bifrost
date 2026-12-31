//! Servidor do Bifrost v2.
//!
//! - [`sinal`]: salas, convites e sinalização por WebSocket (JSON de `bifrost_core::proto`).
//! - [`convite`]: convites assinados com HMAC-SHA256.
//! - [`access`]: login pelo Cloudflare Access (JWT RS256 contra o JWKS do time).
//! - [`rotas`]: decide por onde a mídia chega a cada espectador.
//! - [`repasse`]: SFU com str0m num socket UDP só, furando NAT com STUN (sem TURN).
//! - [`stun`]: cliente STUN mínimo (RFC 5389) para o repasse descobrir o endereço público.
//! - [`limite`]: balde de fichas para limitar a taxa de mensagens por conexão.
//! - [`config`]: configuração por variáveis de ambiente.
//! - [`web`]: a página de quem assiste (`web/` do repositório), embutida no binário.

pub mod access;
pub mod config;
pub mod convite;
pub mod discord;
pub mod limite;
pub mod repasse;
pub mod rotas;
pub mod sinal;
pub mod stun;
pub mod web;
