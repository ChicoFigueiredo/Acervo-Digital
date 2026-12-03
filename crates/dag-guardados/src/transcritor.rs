//! Transcrição: trait [`Transcritor`] e a implementação HTTP compatível com a API
//! `POST /v1/audio/transcriptions` da OpenAI, com `response_format=verbose_json` (que
//! faster-whisper-server e speaches expõem), que devolve `segments` com `start` e `end`.
//!
//! Se o ffmpeg estiver configurado, o áudio é extraído **para a memória** (stdout do ffmpeg:
//! mono, 16 kHz, mp3) e enviado; nada é gravado em disco. Sem ffmpeg, envia o arquivo de mídia.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use dag_store::guardados::SegmentoTranscricao;

use crate::executar::rodar;

/// A Transcrição de um Guardado.
#[derive(Debug, Clone, PartialEq)]
pub struct Transcricao {
    pub idioma: Option<String>,
    pub segmentos: Vec<SegmentoTranscricao>,
}

/// Falha ao transcrever.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ErroTranscricao(pub String);

/// Quem transcreve.
pub trait Transcritor: Send + Sync {
    /// # Errors
    /// [`ErroTranscricao`] com o motivo; o Guardado tenta de novo mais tarde.
    fn transcrever(&self, midia: &Path) -> Result<Transcricao, ErroTranscricao>;
}

/// Limite do que se envia (áudio extraído, ou a mídia inteira sem ffmpeg).
const LIMITE_ENVIO: u64 = 512 * 1024 * 1024;

/// Cliente HTTP do serviço de transcrição.
#[derive(Debug, Clone)]
pub struct HttpTranscritor {
    url: String,
    modelo: String,
    idioma: Option<String>,
    ffmpeg: Option<String>,
    tempo: Duration,
    agente: ureq::Agent,
}

impl HttpTranscritor {
    /// `base`: `http://host:porta` ou `http://host:porta/v1`.
    #[must_use]
    pub fn novo(
        base: &str,
        modelo: &str,
        idioma: Option<String>,
        ffmpeg: Option<String>,
        tempo: Duration,
    ) -> Self {
        let base = base.trim_end_matches('/');
        let url = if base.ends_with("/v1") {
            format!("{base}/audio/transcriptions")
        } else {
            format!("{base}/v1/audio/transcriptions")
        };
        let cfg = ureq::config::Config::builder()
            .timeout_global(Some(tempo))
            .timeout_connect(Some(Duration::from_secs(10)))
            .max_redirects(0)
            .http_status_as_error(false)
            .build();
        Self {
            url,
            modelo: modelo.to_string(),
            idioma,
            ffmpeg,
            tempo,
            agente: ureq::Agent::new_with_config(cfg),
        }
    }

    /// Endereço completo do POST.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    fn audio(&self, midia: &Path) -> Result<(Vec<u8>, &'static str, String), ErroTranscricao> {
        audio_para_envio(self.ffmpeg.as_deref(), self.tempo, midia)
    }
}

/// O que se envia ao serviço de voz (Transcrição e diarização): com ffmpeg, o áudio extraído
/// **para a memória** (mono, 16 kHz, mp3); sem ele, a própria mídia (até o limite de envio).
/// Devolve `(bytes, tipo MIME, nome do arquivo)`.
///
/// # Errors
/// [`ErroTranscricao`] se o ffmpeg falhar ou a mídia passar do limite.
pub fn audio_para_envio(
    ffmpeg: Option<&str>,
    tempo: Duration,
    midia: &Path,
) -> Result<(Vec<u8>, &'static str, String), ErroTranscricao> {
    if let Some(ff) = ffmpeg {
        let mut cmd = Command::new(ff);
        cmd.args(["-nostdin", "-v", "error", "-i"])
            .arg(midia)
            .args([
                "-vn",
                "-ac",
                "1",
                "-ar",
                "16000",
                "-c:a",
                "libmp3lame",
                "-b:a",
                "48k",
            ])
            .args(["-f", "mp3", "pipe:1"]);
        let s = rodar(
            &mut cmd,
            tempo,
            usize::try_from(LIMITE_ENVIO).unwrap_or(usize::MAX),
        )
        .map_err(|e| ErroTranscricao(format!("não consegui executar o ffmpeg `{ff}`: {e}")))?;
        if s.codigo != Some(0) || s.stdout.is_empty() {
            return Err(ErroTranscricao(format!(
                "o ffmpeg não extraiu o áudio: {}",
                String::from_utf8_lossy(&s.stderr).trim()
            )));
        }
        return Ok((s.stdout, "audio/mpeg", "audio.mp3".into()));
    }
    let tam = std::fs::metadata(midia)
        .map_err(|e| ErroTranscricao(format!("{}: {e}", midia.display())))?
        .len();
    if tam > LIMITE_ENVIO {
        return Err(ErroTranscricao(format!(
            "a mídia tem {tam} bytes e passa do limite de envio; configure o ffmpeg para extrair só o áudio"
        )));
    }
    let bytes =
        std::fs::read(midia).map_err(|e| ErroTranscricao(format!("{}: {e}", midia.display())))?;
    let nome = midia
        .file_name()
        .map_or_else(|| "midia".to_string(), |n| n.to_string_lossy().into_owned());
    Ok((bytes, "application/octet-stream", nome))
}

/// Corpo `multipart/form-data` do pedido (público para os testes conferirem os campos).
#[must_use]
pub fn corpo_multipart(
    fronteira: &str,
    campos: &[(&str, &str)],
    nome_arquivo: &str,
    tipo: &str,
    arquivo: &[u8],
) -> Vec<u8> {
    let mut c = Vec::with_capacity(arquivo.len() + 1024);
    for (k, v) in campos {
        c.extend_from_slice(
            format!("--{fronteira}\r\nContent-Disposition: form-data; name=\"{k}\"\r\n\r\n{v}\r\n")
                .as_bytes(),
        );
    }
    c.extend_from_slice(
        format!(
            "--{fronteira}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{nome_arquivo}\"\r\nContent-Type: {tipo}\r\n\r\n"
        )
        .as_bytes(),
    );
    c.extend_from_slice(arquivo);
    c.extend_from_slice(format!("\r\n--{fronteira}--\r\n").as_bytes());
    c
}

/// Lê a resposta `verbose_json`.
///
/// # Errors
/// [`ErroTranscricao`] se não for JSON ou não trouxer nem `segments` nem `text`.
pub fn interpretar_resposta(texto: &str) -> Result<Transcricao, ErroTranscricao> {
    let v: serde_json::Value = serde_json::from_str(texto)
        .map_err(|e| ErroTranscricao(format!("resposta não é JSON: {e}")))?;
    let idioma = v
        .get("language")
        .and_then(|x| x.as_str())
        .map(str::to_string);
    let mut segmentos: Vec<SegmentoTranscricao> = v
        .get("segments")
        .and_then(|s| s.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|s| {
                    Some(SegmentoTranscricao {
                        inicio_s: s.get("start")?.as_f64()?,
                        fim_s: s
                            .get("end")
                            .and_then(serde_json::Value::as_f64)
                            .unwrap_or_else(|| {
                                s.get("start")
                                    .and_then(serde_json::Value::as_f64)
                                    .unwrap_or(0.0)
                            }),
                        texto: s.get("text")?.as_str()?.trim().to_string(),
                    })
                })
                .filter(|s| !s.texto.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if segmentos.is_empty()
        && let Some(t) = v
            .get("text")
            .and_then(|x| x.as_str())
            .map(str::trim)
            .filter(|t| !t.is_empty())
    {
        // Servidor sem segmentos: um trecho só, do início ao fim.
        segmentos.push(SegmentoTranscricao {
            inicio_s: 0.0,
            fim_s: v
                .get("duration")
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(0.0),
            texto: t.to_string(),
        });
    }
    if segmentos.is_empty() && v.get("segments").is_none() && v.get("text").is_none() {
        return Err(ErroTranscricao(
            "a resposta não tem `segments` nem `text` (o serviço aceita response_format=verbose_json?)".into(),
        ));
    }
    Ok(Transcricao { idioma, segmentos })
}

impl Transcritor for HttpTranscritor {
    fn transcrever(&self, midia: &Path) -> Result<Transcricao, ErroTranscricao> {
        let (audio, tipo, nome) = self.audio(midia)?;
        let fronteira = format!(
            "----dag-guardados-{:x}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        );
        let mut campos = vec![
            ("model", self.modelo.as_str()),
            ("response_format", "verbose_json"),
            ("timestamp_granularities[]", "segment"),
        ];
        if let Some(i) = &self.idioma {
            campos.push(("language", i.as_str()));
        }
        let corpo = corpo_multipart(&fronteira, &campos, &nome, tipo, &audio);
        drop(audio);
        let mut resp = self
            .agente
            .post(&self.url)
            .header(
                "Content-Type",
                &format!("multipart/form-data; boundary={fronteira}"),
            )
            .send(corpo.as_slice())
            .map_err(|e| ErroTranscricao(format!("serviço de transcrição: {e}")))?;
        let status = resp.status().as_u16();
        let texto = resp
            .body_mut()
            .with_config()
            .limit(64 * 1024 * 1024)
            .read_to_string()
            .map_err(|e| ErroTranscricao(format!("lendo a resposta: {e}")))?;
        if !(200..300).contains(&status) {
            let t: String = texto.chars().take(300).collect();
            return Err(ErroTranscricao(format!(
                "o serviço respondeu HTTP {status}: {t}"
            )));
        }
        interpretar_resposta(&texto)
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn interpreta_verbose_json_com_segmentos() {
        let t = interpretar_resposta(
            r#"{"language":"pt","text":"a b","segments":[
                {"id":0,"start":0.0,"end":4.5,"text":" Olá "},
                {"id":1,"start":4.5,"end":9.0,"text":"Gilles Villeneuve"}]}"#,
        )
        .unwrap();
        assert_eq!(t.idioma.as_deref(), Some("pt"));
        assert_eq!(t.segmentos.len(), 2);
        assert_eq!(t.segmentos[1].inicio_s, 4.5);
        assert_eq!(t.segmentos[0].texto, "Olá");
    }

    #[test]
    fn sem_segmentos_vira_um_trecho_so_e_json_estranho_e_erro() {
        let t = interpretar_resposta(r#"{"text":"tudo junto","duration":12.0}"#).unwrap();
        assert_eq!(t.segmentos.len(), 1);
        assert_eq!(t.segmentos[0].fim_s, 12.0);
        assert!(interpretar_resposta(r#"{"outro":1}"#).is_err());
        assert!(interpretar_resposta("<html>").is_err());
    }

    #[test]
    fn url_aceita_base_com_ou_sem_v1() {
        let t = |b| HttpTranscritor::novo(b, "m", None, None, Duration::from_secs(1));
        assert_eq!(
            t("http://h:8000").url(),
            "http://h:8000/v1/audio/transcriptions"
        );
        assert_eq!(
            t("http://h:8000/v1/").url(),
            "http://h:8000/v1/audio/transcriptions"
        );
    }

    #[test]
    fn multipart_leva_campos_e_arquivo() {
        let c = corpo_multipart("XX", &[("model", "m")], "a.mp3", "audio/mpeg", b"BYTES");
        let t = String::from_utf8_lossy(&c);
        assert!(t.contains("name=\"model\"\r\n\r\nm\r\n"));
        assert!(t.contains("filename=\"a.mp3\""));
        assert!(t.contains("BYTES"));
        assert!(t.ends_with("--XX--\r\n"));
    }
}
