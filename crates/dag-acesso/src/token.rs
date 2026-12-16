//! Base64 sem preenchimento (alfabeto de URL), SHA-256 e o token de conteúdo (HMAC-SHA256).

use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

/// Validade do token de conteúdo.
pub const VALIDADE_TOKEN_S: i64 = 3600;

const ALFABETO: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

#[must_use]
pub fn base64url(dados: &[u8]) -> String {
    let mut o = String::with_capacity(dados.len().div_ceil(3) * 4);
    for bloco in dados.chunks(3) {
        let b = [
            bloco[0],
            *bloco.get(1).unwrap_or(&0),
            *bloco.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..=bloco.len() {
            o.push(ALFABETO[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    o
}

#[must_use]
pub fn de_base64url(t: &str) -> Option<Vec<u8>> {
    let mut o = Vec::with_capacity(t.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0;
    for c in t.bytes() {
        let v = ALFABETO.iter().position(|a| *a == c)? as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            o.push(((acc >> bits) & 0xff) as u8);
        }
    }
    Some(o)
}

#[must_use]
pub fn sha256(dados: &[u8]) -> [u8; 32] {
    Sha256::digest(dados).into()
}

#[must_use]
pub fn hex(dados: &[u8]) -> String {
    use std::fmt::Write as _;
    dados.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// Bytes aleatórios do sistema.
///
/// # Panics
/// Nunca em prática: sem fonte de aleatoriedade o servidor nem deveria subir.
#[must_use]
pub fn aleatorios<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("sem fonte de aleatoriedade do sistema");
    b
}

fn mac(segredo: &[u8; 32], dados: &[u8]) -> Hmac<Sha256> {
    // Chave de 32 bytes é sempre aceita pelo HMAC.
    let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(segredo)
        .unwrap_or_else(|_| unreachable!("HMAC aceita qualquer tamanho de chave"));
    m.update(dados);
    m
}

/// Token do conteúdo `conteudo_id`, amarrado ao aparelho, válido até `expira` (segundos Unix).
#[must_use]
pub fn emitir(segredo: &[u8; 32], conteudo_id: &str, aparelho_id: &str, expira: i64) -> String {
    let carga = format!("{conteudo_id}|{aparelho_id}|{expira}");
    let assinatura = mac(segredo, carga.as_bytes()).finalize().into_bytes();
    format!("{}.{}", base64url(carga.as_bytes()), base64url(&assinatura))
}

/// Confere assinatura e validade; devolve `(conteudo_id, aparelho_id)`.
#[must_use]
pub fn verificar(segredo: &[u8; 32], token: &str, agora: i64) -> Option<(String, String)> {
    let (carga_b64, ass_b64) = token.split_once('.')?;
    let carga = de_base64url(carga_b64)?;
    let ass = de_base64url(ass_b64)?;
    // Comparação em tempo constante (do próprio HMAC).
    mac(segredo, &carga).verify_slice(&ass).ok()?;
    let texto = String::from_utf8(carga).ok()?;
    let mut p = texto.split('|');
    let (cid, ap, exp) = (p.next()?, p.next()?, p.next()?);
    (exp.parse::<i64>().ok()? > agora).then(|| (cid.to_string(), ap.to_string()))
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn base64_ida_e_volta_e_tamanho_da_chave() {
        for n in 0..40usize {
            let d: Vec<u8> = (0..n as u8).collect();
            assert_eq!(de_base64url(&base64url(&d)).unwrap(), d);
        }
        assert_eq!(base64url(&[0u8; 32]).len(), 43);
        assert_eq!(base64url(b"Man"), "TWFu");
    }

    #[test]
    fn sha256_conhecido() {
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn token_vale_adulterado_ou_vencido_nao() {
        let seg = [9u8; 32];
        let t = emitir(&seg, "a5", "ap_1", 2000);
        assert_eq!(
            verificar(&seg, &t, 1000),
            Some(("a5".into(), "ap_1".into()))
        );
        assert_eq!(verificar(&seg, &t, 2000), None);
        assert_eq!(verificar(&[8u8; 32], &t, 1000), None);
        let outro = emitir(&seg, "a6", "ap_1", 2000);
        let mix = format!(
            "{}.{}",
            t.split('.').next().unwrap(),
            outro.split('.').nth(1).unwrap()
        );
        assert_eq!(verificar(&seg, &mix, 1000), None);
        assert_eq!(verificar(&seg, "lixo", 1000), None);
    }
}
