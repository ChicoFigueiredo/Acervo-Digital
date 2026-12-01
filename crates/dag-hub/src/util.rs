//! Pequenos utilitários sem dependência: base64, codificação de formulário e data ISO.

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Base64 padrão (com preenchimento).
pub(crate) fn base64(dados: &[u8]) -> String {
    let mut s = String::with_capacity(dados.len().div_ceil(3) * 4);
    for bloco in dados.chunks(3) {
        let b = [
            bloco[0],
            bloco.get(1).copied().unwrap_or(0),
            bloco.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        let c = |i: u32| B64[((n >> i) & 63) as usize] as char;
        s.push(c(18));
        s.push(c(12));
        s.push(if bloco.len() > 1 { c(6) } else { '=' });
        s.push(if bloco.len() > 2 { c(0) } else { '=' });
    }
    s
}

/// Equivalente a `encodeURIComponent` (o Gateway usa `decodeURIComponent` no Basic).
pub(crate) fn codificar_componente(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

/// `2026-12-01T10:20:30Z` a partir de segundos Unix (UTC).
pub fn iso_utc(segundos: i64) -> String {
    let dias = segundos.div_euclid(86_400);
    let resto = segundos.rem_euclid(86_400);
    // Dias desde 1970-01-01 para data civil (algoritmo de Howard Hinnant).
    let z = dias + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let dia = doy - (153 * mp + 2) / 5 + 1;
    let mes = if mp < 10 { mp + 3 } else { mp - 9 };
    let ano = yoe + era * 400 + i64::from(mes <= 2);
    format!(
        "{ano:04}-{mes:02}-{dia:02}T{:02}:{:02}:{:02}Z",
        resto / 3600,
        (resto % 3600) / 60,
        resto % 60
    )
}

/// Corta em `max` caracteres (o limite do schema conta pontos de código), com reticências.
pub(crate) fn truncar(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut o: String = s.chars().take(max.saturating_sub(1)).collect();
    o.push('…');
    o
}

/// Texto curto e de uma linha, seguro para mensagens de erro e log.
pub(crate) fn linha_segura(s: &str, max: usize) -> String {
    let limpo: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    truncar(limpo.trim(), max)
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn base64_confere_com_os_vetores_da_rfc() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn componente_codifica_como_o_navegador() {
        assert_eq!(codificar_componente("a b:c/ç"), "a%20b%3Ac%2F%C3%A7");
        assert_eq!(codificar_componente("A-z_0.!~*'()"), "A-z_0.!~*'()");
    }

    #[test]
    fn iso_utc_em_datas_conhecidas() {
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso_utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(iso_utc(1_796_119_230), "2026-12-01T10:00:30Z");
    }

    #[test]
    fn truncar_conta_caracteres() {
        assert_eq!(truncar("ação", 10), "ação");
        assert_eq!(truncar("abcdef", 4), "abc…");
        assert_eq!(truncar("ççççç", 3).chars().count(), 3);
    }
}
