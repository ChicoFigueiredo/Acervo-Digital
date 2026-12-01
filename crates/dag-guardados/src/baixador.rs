//! Download da mídia com o yt-dlp (processo externo, binário configurável).
//!
//! O yt-dlp roda com `cwd` na subpasta do Guardado e `-o` absoluto dentro dela: é ele que escreve
//! a mídia (e `midia.info.json`), nunca este crate. Vídeo até a altura configurada (1080 p).
//! Cookies de login (Instagram, Facebook) chegam por [`ArquivoDeCookies`], apagado ao terminar.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dag_core::CausaFalha;
use dag_store::guardados::MetadadosMidia;

use crate::cookies::ArquivoDeCookies;
use crate::executar::rodar;

/// O que baixar e onde.
#[derive(Debug, Clone)]
pub struct PedidoDownload<'a> {
    pub url: &'a str,
    /// Subpasta do Guardado (já criada, dentro da Pasta dos Guardados).
    pub destino: &'a Path,
    /// Cookies Netscape em claro, se houver (nunca registrados).
    pub cookies: Option<&'a str>,
    pub altura_maxima: u32,
}

/// Mídia baixada.
#[derive(Debug, Clone, PartialEq)]
pub struct MidiaBaixada {
    /// Nome do arquivo de mídia dentro de `destino`.
    pub arquivo: String,
    pub meta: MetadadosMidia,
}

/// Falha do download, já classificada.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErroDownload {
    pub causa: CausaFalha,
    pub mensagem: String,
}

/// Quem baixa. A implementação real é o [`YtDlp`]; os testes usam um yt-dlp falso (script).
pub trait Baixador: Send + Sync {
    /// # Errors
    /// [`ErroDownload`] com a causa classificada e a mensagem do processo.
    fn baixar(&self, pedido: &PedidoDownload<'_>) -> Result<MidiaBaixada, ErroDownload>;
}

/// yt-dlp como processo externo.
#[derive(Debug, Clone)]
pub struct YtDlp {
    binario: String,
    tempo: Duration,
}

impl YtDlp {
    #[must_use]
    pub fn novo(binario: impl Into<String>, tempo: Duration) -> Self {
        Self {
            binario: binario.into(),
            tempo,
        }
    }

    fn argumentos(pedido: &PedidoDownload<'_>, cookies: Option<&Path>) -> Vec<String> {
        let h = pedido.altura_maxima;
        let mut a: Vec<String> = vec![
            "--no-playlist".into(),
            "--no-progress".into(),
            "--no-colors".into(),
            "--write-info-json".into(),
            "--no-warnings".into(),
            "-f".into(),
            format!("bv*[height<={h}]+ba/b[height<={h}]/b"),
            "--merge-output-format".into(),
            "mp4/mkv".into(),
            "-o".into(),
            pedido
                .destino
                .join("midia.%(ext)s")
                .to_string_lossy()
                .into_owned(),
        ];
        if let Some(c) = cookies {
            a.push("--cookies".into());
            a.push(c.to_string_lossy().into_owned());
        }
        // `--` impede que um link com cara de opção seja lido como opção.
        a.push("--".into());
        a.push(pedido.url.to_string());
        a
    }
}

impl Baixador for YtDlp {
    fn baixar(&self, pedido: &PedidoDownload<'_>) -> Result<MidiaBaixada, ErroDownload> {
        let falha = |causa, m: String| ErroDownload { causa, mensagem: m };
        let cookies = pedido
            .cookies
            .map(ArquivoDeCookies::criar)
            .transpose()
            .map_err(|e| {
                falha(
                    CausaFalha::Outra,
                    format!("não consegui preparar os cookies: {e}"),
                )
            })?;
        let mut cmd = Command::new(&self.binario);
        cmd.args(Self::argumentos(
            pedido,
            cookies.as_ref().map(ArquivoDeCookies::caminho),
        ))
        .current_dir(pedido.destino);
        let saida = rodar(&mut cmd, self.tempo, 1024 * 1024).map_err(|e| {
            falha(
                CausaFalha::Outra,
                format!("não consegui executar `{}`: {e}", self.binario),
            )
        })?;
        // Os cookies já cumpriram o papel: o arquivo some aqui, antes de qualquer outra coisa.
        drop(cookies);
        let stderr = String::from_utf8_lossy(&saida.stderr).into_owned();
        if saida.estourou_tempo {
            return Err(falha(
                CausaFalha::Rede,
                format!("o yt-dlp passou de {:?} e foi encerrado", self.tempo),
            ));
        }
        if saida.codigo != Some(0) {
            let causa = classificar_erro(&stderr);
            return Err(falha(causa, resumir(&stderr)));
        }
        let arquivo = achar_midia(pedido.destino).ok_or_else(|| {
            falha(
                CausaFalha::Outra,
                "o yt-dlp terminou sem erro mas não deixou nenhuma mídia".into(),
            )
        })?;
        let meta = ler_info(&pedido.destino.join("midia.info.json")).unwrap_or_default();
        Ok(MidiaBaixada { arquivo, meta })
    }
}

fn achar_midia(dir: &Path) -> Option<String> {
    let mut melhor: Option<(u64, String)> = None;
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let nome = e.file_name().to_string_lossy().into_owned();
        let e_midia = nome.starts_with("midia.")
            && !nome.ends_with(".json")
            && !nome.ends_with(".part")
            && !nome.ends_with(".ytdl")
            && !nome.ends_with(".temp");
        let tam = e
            .metadata()
            .ok()
            .filter(|m| m.is_file())
            .map_or(0, |m| m.len());
        if e_midia && tam > 0 && melhor.as_ref().is_none_or(|(t, _)| tam > *t) {
            melhor = Some((tam, nome));
        }
    }
    melhor.map(|(_, n)| n)
}

/// Últimas linhas do stderr, sem excesso (nunca contém cookies: o yt-dlp não os imprime).
fn resumir(stderr: &str) -> String {
    let linhas: Vec<&str> = stderr.lines().filter(|l| !l.trim().is_empty()).collect();
    let fim = linhas.len().saturating_sub(4);
    let t = linhas[fim..].join(" | ");
    if t.chars().count() > 600 {
        let cortado: String = t.chars().take(600).collect();
        format!("{cortado}…")
    } else if t.is_empty() {
        "o yt-dlp falhou sem mensagem".into()
    } else {
        t
    }
}

/// Classifica a saída de erro do yt-dlp. Login primeiro: é o que faz o Hub alertar.
#[must_use]
pub fn classificar_erro(stderr: &str) -> CausaFalha {
    let t = stderr.to_lowercase();
    let tem = |ps: &[&str]| ps.iter().any(|p| t.contains(p));
    if tem(&[
        "login required",
        "log in",
        "sign in",
        "cookies",
        "checkpoint",
        "authentication",
        "empty media response",
        "rate-limit reached",
    ]) {
        CausaFalha::Login
    } else if tem(&[
        "video unavailable",
        "private video",
        "has been removed",
        "does not exist",
        "not available",
        "no longer available",
        "unsupported url",
        "copyright",
        "http error 404",
    ]) {
        CausaFalha::Indisponivel
    } else if tem(&[
        "timed out",
        "temporary failure",
        "connection",
        "name or service not known",
        "unable to download",
        "http error 5",
        "http error 429",
        "network is unreachable",
    ]) {
        CausaFalha::Rede
    } else {
        CausaFalha::Outra
    }
}

fn ler_info(caminho: &Path) -> Option<MetadadosMidia> {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(caminho).ok()?).ok()?;
    let texto = |k: &str| {
        v.get(k)
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let plataforma = texto("extractor_key")
        .or_else(|| texto("extractor"))
        .map(|e| e.to_lowercase())
        .and_then(|e| {
            ["youtube", "instagram", "facebook", "tiktok", "twitter"]
                .iter()
                .find(|p| e.starts_with(*p))
                .map(|p| {
                    if *p == "twitter" {
                        "x".to_string()
                    } else {
                        (*p).to_string()
                    }
                })
        });
    Some(MetadadosMidia {
        titulo: texto("title").or_else(|| texto("fulltitle")),
        autor: texto("uploader")
            .or_else(|| texto("channel"))
            .or_else(|| texto("creator")),
        duracao_s: v.get("duration").and_then(serde_json::Value::as_f64),
        data_envio: texto("upload_date").and_then(|d| data_aaaammdd(&d)),
        plataforma,
    })
}

/// `20240131` para segundos Unix (meia-noite UTC).
fn data_aaaammdd(d: &str) -> Option<i64> {
    if d.len() != 8 || !d.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let (a, m, dia): (i64, i64, i64) = (
        d[..4].parse().ok()?,
        d[4..6].parse().ok()?,
        d[6..].parse().ok()?,
    );
    if !(1..=12).contains(&m) || !(1..=31).contains(&dia) {
        return None;
    }
    // Dias desde 1970-01-01 (algoritmo civil de Howard Hinnant).
    let a = if m <= 2 { a - 1 } else { a };
    let era = a.div_euclid(400);
    let yoe = a - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + dia - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some((era * 146_097 + doe - 719_468) * 86_400)
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn classifica_login_antes_do_resto() {
        assert_eq!(
            classificar_erro(
                "ERROR: [instagram] x: Instagram sent an empty media response. Use --cookies"
            ),
            CausaFalha::Login
        );
        assert_eq!(
            classificar_erro("ERROR: Sign in to confirm you're not a bot"),
            CausaFalha::Login
        );
        assert_eq!(
            classificar_erro("ERROR: [youtube] x: Video unavailable"),
            CausaFalha::Indisponivel
        );
        assert_eq!(
            classificar_erro("ERROR: Unable to download webpage: <urlopen error timed out>"),
            CausaFalha::Rede
        );
        assert_eq!(classificar_erro("ERROR: coisa estranha"), CausaFalha::Outra);
    }

    #[test]
    fn data_de_upload_vira_segundos_unix() {
        assert_eq!(data_aaaammdd("19700101"), Some(0));
        assert_eq!(data_aaaammdd("20240131"), Some(1_706_659_200));
        assert_eq!(data_aaaammdd("2024013"), None);
        assert_eq!(data_aaaammdd("20241301"), None);
    }

    #[test]
    fn argumentos_limitam_altura_e_isolam_a_url() {
        let p = PedidoDownload {
            url: "https://x.com/v",
            destino: Path::new("/g/000001-x"),
            cookies: None,
            altura_maxima: 1080,
        };
        let a = YtDlp::argumentos(&p, Some(Path::new("/run/c.txt")));
        assert!(a.contains(&"bv*[height<=1080]+ba/b[height<=1080]/b".to_string()));
        let i = a.iter().position(|x| x == "--").unwrap();
        assert_eq!(a[i + 1], "https://x.com/v");
        assert_eq!(i + 2, a.len());
        assert!(a.iter().any(|x| x == "/g/000001-x/midia.%(ext)s"));
    }
}
