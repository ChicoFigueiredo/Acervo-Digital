//! Acesso Direto (ADR 0014): servidor HTTP **só de leitura** que o agente roda em
//! `127.0.0.1:8796` para o app do Chico Hub buscar e abrir o acervo pela Tailscale. O contrato
//! é o `ACESSO-DIRETO-API.md` do Hub; veja o `README.md` deste crate.
//!
//! * Leituras: cada requisição abre uma conexão **somente leitura** do Catálogo.
//! * Escritas (parear, revogar, índice): só pelo [`Escritor`], que o agente liga ao escritor
//!   único (ADR 0004). O servidor nunca escreve no Catálogo nem no acervo.

#![cfg_attr(test, allow(clippy::unwrap_used))]

pub mod http;
pub mod itens;
pub mod servidor;
pub mod token;

pub use http::ServidorHttp;
pub use servidor::{Contexto, Escritor, iniciar};
