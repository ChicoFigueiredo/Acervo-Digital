//! Leitura do `midia.info.json` do yt-dlp para os metadados completos do Guardado (ADR 0017):
//! Autor, descrição, hashtags, data de publicação, contagens, legendas, plataforma e id na
//! plataforma. Só lê: nada é escrito em disco.

use std::path::Path;

use dag_core::{AutorInfo, DetalhesPlataforma, LegendaInfo};
use dag_store::guardados::{MetadadosMidia, normalizar_tag};
use dag_store::guardados_arquivo::InfoPlataforma;
use serde_json::Value;

/// Nome do arquivo que o yt-dlp deixa na subpasta (`--write-info-json`).
pub const ARQUIVO_INFO: &str = "midia.info.json";

/// Teto de hashtags e de legendas por Guardado (o yt-dlp lista centenas de idiomas de legenda
/// automática no YouTube).
const MAX_HASHTAGS: usize = 60;
const MAX_LEGENDAS: usize = 400;
const MAX_DESCRICAO: usize = 20_000;

fn texto(v: &Value, k: &str) -> Option<String> {
    v.get(k)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Inteiro que o yt-dlp às vezes grava como número decimal ou texto.
fn inteiro(v: &Value, k: &str) -> Option<i64> {
    match v.get(k)? {
        Value::Number(n) => n.as_i64().or_else(|| {
            n.as_f64()
                .filter(|f| f.is_finite() && *f >= 0.0)
                .map(|f| f as i64)
        }),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
    .filter(|n| *n >= 0)
}

fn plataforma_de(v: &Value) -> Option<String> {
    let e = texto(v, "extractor_key")
        .or_else(|| texto(v, "extractor"))?
        .to_lowercase();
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
}

/// `#palavra` dentro de um texto livre (descrição).
fn hashtags_do_texto(t: &str) -> Vec<String> {
    let mut v = Vec::new();
    let mut resto = t;
    while let Some(i) = resto.find('#') {
        let depois = &resto[i + 1..];
        let fim = depois
            .find(|c: char| !(c.is_alphanumeric() || c == '_'))
            .unwrap_or(depois.len());
        if fim > 0 {
            v.push(depois[..fim].to_string());
        }
        resto = &depois[fim..];
    }
    v
}

fn hashtags(v: &Value, descricao: Option<&str>) -> Vec<String> {
    let mut brutas: Vec<String> = v
        .get("tags")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|t| t.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    if let Some(d) = descricao {
        brutas.extend(hashtags_do_texto(d));
    }
    let mut saida: Vec<String> = Vec::new();
    for b in brutas {
        if let Some(n) = normalizar_tag(&b)
            && !saida.contains(&n)
        {
            saida.push(n);
        }
        if saida.len() >= MAX_HASHTAGS {
            break;
        }
    }
    saida
}

fn legendas(v: &Value) -> Vec<LegendaInfo> {
    let mut saida = Vec::new();
    for (campo, automatica) in [("subtitles", false), ("automatic_captions", true)] {
        if let Some(o) = v.get(campo).and_then(Value::as_object) {
            for (idioma, faixas) in o {
                let vazia = faixas.as_array().is_some_and(Vec::is_empty);
                if idioma == "live_chat" || idioma.trim().is_empty() || vazia {
                    continue;
                }
                saida.push(LegendaInfo {
                    idioma: idioma.trim().to_string(),
                    automatica,
                });
            }
        }
    }
    saida.truncate(MAX_LEGENDAS);
    saida
}

/// Instante de publicação (segundos Unix): `timestamp` (preciso) ou `upload_date` (`AAAAMMDD`).
fn publicado_em(v: &Value) -> Option<i64> {
    inteiro(v, "timestamp")
        .or_else(|| inteiro(v, "release_timestamp"))
        .or_else(|| texto(v, "upload_date").and_then(|d| data_aaaammdd(&d)))
}

/// Interpreta o conteúdo de um `midia.info.json`. `None` se não for um objeto JSON.
#[must_use]
pub fn interpretar(bytes: &[u8]) -> Option<InfoPlataforma> {
    let v: Value = serde_json::from_slice(bytes).ok()?;
    if !v.is_object() {
        return None;
    }
    let nome = texto(&v, "uploader")
        .or_else(|| texto(&v, "channel"))
        .or_else(|| texto(&v, "creator"))
        .or_else(|| texto(&v, "artist"));
    let usuario = texto(&v, "uploader_id");
    let canal = texto(&v, "channel");
    let canal_url = texto(&v, "channel_url").or_else(|| texto(&v, "uploader_url"));
    let chave = texto(&v, "channel_id")
        .or_else(|| usuario.clone())
        .or_else(|| nome.as_ref().map(|n| n.to_lowercase()));
    let tem_autor = nome.is_some() || usuario.is_some() || canal.is_some() || canal_url.is_some();
    let descricao = texto(&v, "description").map(|d| {
        if d.chars().count() > MAX_DESCRICAO {
            d.chars().take(MAX_DESCRICAO).collect()
        } else {
            d
        }
    });
    let hashtags = hashtags(&v, descricao.as_deref());
    let data_envio = publicado_em(&v);
    let titulo = texto(&v, "title").or_else(|| texto(&v, "fulltitle"));
    Some(InfoPlataforma {
        meta: MetadadosMidia {
            titulo,
            autor: nome.clone(),
            duracao_s: v.get("duration").and_then(Value::as_f64),
            data_envio,
            plataforma: plataforma_de(&v),
        },
        autor_chave: if tem_autor { chave } else { None },
        detalhes: DetalhesPlataforma {
            autor: tem_autor.then_some(AutorInfo {
                id: 0,
                nome,
                usuario,
                canal,
                canal_url,
            }),
            descricao,
            hashtags,
            id_plataforma: texto(&v, "id"),
            visualizacoes: inteiro(&v, "view_count"),
            curtidas: inteiro(&v, "like_count"),
            comentarios: inteiro(&v, "comment_count"),
            legendas: legendas(&v),
        },
    })
}

/// Lê e interpreta o `midia.info.json` de uma subpasta de Guardado. `None` se não existe ou não
/// é legível (um arquivo grande demais, de mais de 64 MiB, também é ignorado).
#[must_use]
pub fn ler(subpasta: &Path) -> Option<InfoPlataforma> {
    let caminho = subpasta.join(ARQUIVO_INFO);
    let md = std::fs::symlink_metadata(&caminho).ok()?;
    if !md.is_file() || md.len() > 64 * 1024 * 1024 {
        return None;
    }
    interpretar(&std::fs::read(caminho).ok()?)
}

/// `20240131` para segundos Unix (meia-noite UTC).
#[must_use]
pub fn data_aaaammdd(d: &str) -> Option<i64> {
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

    const INFO: &str = r#"{
        "id": "dQw4w9WgXcQ", "title": "Corrida histórica", "fulltitle": "Corrida histórica",
        "uploader": "Canal F1", "uploader_id": "@canalf1", "channel": "Canal F1 Oficial",
        "channel_id": "UC123", "channel_url": "https://www.youtube.com/channel/UC123",
        "description": "A volta mais rápida #F1 #Monza\nveja também #f1",
        "tags": ["Fórmula 1", "corrida", "f1"], "view_count": 1500, "like_count": 90.0,
        "comment_count": "12", "duration": 125.5, "upload_date": "20240131",
        "timestamp": 1706700000, "extractor_key": "Youtube",
        "subtitles": {"pt": [{"ext": "vtt"}], "live_chat": [{"ext": "json"}]},
        "automatic_captions": {"en": [{"ext": "vtt"}], "vazia": []}
    }"#;

    #[test]
    fn extrai_autor_descricao_hashtags_contagens_e_legendas() {
        let i = interpretar(INFO.as_bytes()).unwrap();
        let d = &i.detalhes;
        let a = d.autor.as_ref().unwrap();
        assert_eq!(a.nome.as_deref(), Some("Canal F1"));
        assert_eq!(a.usuario.as_deref(), Some("@canalf1"));
        assert_eq!(a.canal.as_deref(), Some("Canal F1 Oficial"));
        assert_eq!(
            a.canal_url.as_deref(),
            Some("https://www.youtube.com/channel/UC123")
        );
        assert_eq!(i.autor_chave.as_deref(), Some("UC123"));
        assert!(d.descricao.as_deref().unwrap().starts_with("A volta"));
        assert_eq!(
            d.hashtags,
            ["fórmula 1", "corrida", "f1", "monza"],
            "tags da plataforma e #hashtags da descrição, sem repetir"
        );
        assert_eq!(d.id_plataforma.as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(d.visualizacoes, Some(1500));
        assert_eq!(d.curtidas, Some(90));
        assert_eq!(d.comentarios, Some(12));
        assert_eq!(
            d.legendas,
            [
                LegendaInfo {
                    idioma: "pt".into(),
                    automatica: false
                },
                LegendaInfo {
                    idioma: "en".into(),
                    automatica: true
                }
            ]
        );
        assert_eq!(i.meta.data_envio, Some(1_706_700_000));
        assert_eq!(i.meta.plataforma.as_deref(), Some("youtube"));
        assert_eq!(i.meta.titulo.as_deref(), Some("Corrida histórica"));
    }

    #[test]
    fn campos_ausentes_ficam_vazios_sem_inventar() {
        let i = interpretar(br#"{"title":"x"}"#).unwrap();
        assert_eq!(i.detalhes.autor, None);
        assert_eq!(i.autor_chave, None);
        assert_eq!(i.detalhes.visualizacoes, None);
        assert!(i.detalhes.hashtags.is_empty());
        assert!(i.detalhes.legendas.is_empty());
        assert_eq!(i.meta.data_envio, None);
        assert!(interpretar(b"[1]").is_none());
        assert!(interpretar(b"nao e json").is_none());
    }

    #[test]
    fn sem_timestamp_usa_a_data_de_upload_e_sem_canal_usa_o_nome_como_chave() {
        let i = interpretar(
            br#"{"uploader":"Maria Silva","upload_date":"20240131","extractor":"instagram"}"#,
        )
        .unwrap();
        assert_eq!(i.meta.data_envio, Some(1_706_659_200));
        assert_eq!(i.autor_chave.as_deref(), Some("maria silva"));
        assert_eq!(i.meta.plataforma.as_deref(), Some("instagram"));
    }

    #[test]
    fn data_de_upload_vira_segundos_unix() {
        assert_eq!(data_aaaammdd("19700101"), Some(0));
        assert_eq!(data_aaaammdd("20240131"), Some(1_706_659_200));
        assert_eq!(data_aaaammdd("2024013"), None);
        assert_eq!(data_aaaammdd("20241301"), None);
    }
}
