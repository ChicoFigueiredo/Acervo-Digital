//! Link do Guardado: validação, forma canônica (para não guardar o mesmo vídeo duas vezes) e
//! plataforma. Sem dependência de crate de URL: só `http` e `https`, sem credencial embutida.

use crate::erro::{ErroGuardados, Resultado};

/// Parâmetros de rastreio que não identificam o conteúdo.
const RASTREIO: &[&str] = &[
    "fbclid", "igshid", "igsh", "si", "feature", "pp", "ref", "ref_src", "mibextid", "s",
];

/// Link canônico e plataforma (`youtube`, `instagram`, `facebook`, `tiktok`, `x`, `outra`).
///
/// # Errors
/// [`ErroGuardados::Invalido`] se não for um link `http(s)` utilizável.
pub fn analisar(bruto: &str) -> Resultado<(String, String)> {
    let url = bruto.trim();
    let invalido = |m: &str| ErroGuardados::Invalido(format!("link inválido ({m}): {url}"));
    if url.is_empty() || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(invalido("vazio ou com espaços"));
    }
    let lower = url.to_lowercase();
    let resto = if lower.starts_with("https://") {
        &url[8..]
    } else if lower.starts_with("http://") {
        &url[7..]
    } else {
        return Err(invalido("só http e https"));
    };
    let resto = resto.split('#').next().unwrap_or_default();
    let (autoridade, caminho_e_query) = match resto.find(['/', '?']) {
        Some(i) => (&resto[..i], &resto[i..]),
        None => (resto, ""),
    };
    if autoridade.contains('@') {
        return Err(invalido("credencial embutida"));
    }
    let host = autoridade
        .split(':')
        .next()
        .unwrap_or_default()
        .to_lowercase();
    if host.is_empty()
        || !host.contains('.')
        || !host
            .chars()
            .all(|c| c.is_alphanumeric() || c == '.' || c == '-')
    {
        return Err(invalido("servidor"));
    }
    let host = ["www.", "m.", "mobile.", "web."]
        .iter()
        .find_map(|p| host.strip_prefix(p))
        .unwrap_or(&host)
        .to_string();
    let (caminho, query) = match caminho_e_query.split_once('?') {
        Some((c, q)) => (c, q),
        None => (caminho_e_query, ""),
    };
    let caminho = caminho.trim_end_matches('/');
    let plataforma = plataforma_de(&host);

    // YouTube: o que identifica o vídeo é `v` (ou o id no caminho).
    if host == "youtu.be" {
        let id = caminho.trim_start_matches('/');
        if id.is_empty() {
            return Err(invalido("sem id do vídeo"));
        }
        return Ok((
            format!("https://youtube.com/watch?v={id}"),
            "youtube".into(),
        ));
    }
    if plataforma == "youtube" && caminho == "/watch" {
        let v = query
            .split('&')
            .find_map(|p| p.strip_prefix("v="))
            .filter(|v| !v.is_empty())
            .ok_or_else(|| invalido("sem id do vídeo"))?;
        return Ok((format!("https://youtube.com/watch?v={v}"), plataforma));
    }

    let mut canonica = format!("https://{host}{caminho}");
    let mantidos: Vec<&str> = query
        .split('&')
        .filter(|p| !p.is_empty())
        .filter(|p| {
            let k = p.split('=').next().unwrap_or_default().to_lowercase();
            !k.starts_with("utm_") && !RASTREIO.contains(&k.as_str())
        })
        .collect();
    // Instagram e afins: o conteúdo está no caminho; a query só atrapalha.
    if plataforma != "instagram" && !mantidos.is_empty() {
        canonica.push('?');
        canonica.push_str(&mantidos.join("&"));
    }
    Ok((canonica, plataforma))
}

fn plataforma_de(host: &str) -> String {
    let e = |d: &str| host == d || host.ends_with(&format!(".{d}"));
    if e("youtube.com") || e("youtu.be") {
        "youtube"
    } else if e("instagram.com") {
        "instagram"
    } else if e("facebook.com") || e("fb.watch") || e("fb.com") {
        "facebook"
    } else if e("tiktok.com") {
        "tiktok"
    } else if e("x.com") || e("twitter.com") {
        "x"
    } else {
        "outra"
    }
    .to_string()
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn youtube_em_todas_as_formas_vira_o_mesmo_link() {
        for u in [
            "https://www.youtube.com/watch?v=abc123&t=30s&feature=share",
            "http://m.youtube.com/watch?v=abc123",
            "https://youtu.be/abc123?si=zzz",
        ] {
            let (c, p) = analisar(u).unwrap();
            assert_eq!(c, "https://youtube.com/watch?v=abc123", "{u}");
            assert_eq!(p, "youtube");
        }
    }

    #[test]
    fn instagram_perde_query_e_barra_final() {
        let (c, p) =
            analisar("https://www.instagram.com/reel/XyZ/?igsh=abc&utm_source=ig").unwrap();
        assert_eq!(c, "https://instagram.com/reel/XyZ");
        assert_eq!(p, "instagram");
    }

    #[test]
    fn facebook_e_outras() {
        assert_eq!(
            analisar("https://www.facebook.com/watch/?v=99&fbclid=x").unwrap(),
            ("https://facebook.com/watch?v=99".into(), "facebook".into())
        );
        assert_eq!(analisar("https://exemplo.org/a/b").unwrap().1, "outra");
    }

    #[test]
    fn recusa_o_que_nao_e_link_web() {
        for u in [
            "",
            "ftp://x.com/a",
            "javascript:alert(1)",
            "https://usuario:senha@x.com/a",
            "https://x.com/a b",
            "-oexec",
            "https://semponto/a",
        ] {
            assert!(analisar(u).is_err(), "{u}");
        }
    }
}
