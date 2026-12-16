//! Falantes (ADR 0015): a **diarização** separa as vozes da mídia e diz quem fala quando. Fica
//! num serviço local à parte (GPU do cerebro; um exemplo em `deploy/diarizacao/`), como a
//! Transcrição: este módulo só define a porta ([`Diarizador`]), o cliente HTTP
//! ([`HttpDiarizador`]) e a regra que junta o resultado à Transcrição ([`atribuir`]).
//!
//! **Contrato do serviço.** `POST {base}/diarizar`, `multipart/form-data` com o campo `file` (o
//! áudio: mono 16 kHz em mp3 se o ffmpeg estiver configurado). Resposta `200` em JSON:
//!
//! ```json
//! {"trechos": [{"inicio": 0.4, "fim": 3.1, "falante": "SPEAKER_00"}],
//!  "falantes": [{"id": "SPEAKER_00", "embedding": [0.01, -0.2]}]}
//! ```
//!
//! `embedding` (a impressão de voz do falante, qualquer dimensão fixa) é opcional; sem ele o
//! Falante existe, mas não gera nem recebe sugestões.

use std::path::Path;
use std::time::Duration;

use dag_store::guardados::SegmentoTranscricao;
use dag_store::guardados_falantes::VozDoFalante;

use crate::transcritor::{audio_para_envio, corpo_multipart};

/// Um trecho de fala de um falante, em segundos desde o início da mídia.
#[derive(Debug, Clone, PartialEq)]
pub struct TrechoDeFalante {
    pub inicio_s: f64,
    pub fim_s: f64,
    /// O rótulo do próprio serviço (`SPEAKER_00`...).
    pub falante: String,
}

/// O que o serviço devolveu.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Diarizacao {
    pub trechos: Vec<TrechoDeFalante>,
    /// Impressão de voz por falante (rótulo do serviço).
    pub vozes: Vec<(String, Vec<f32>)>,
}

/// Falha da diarização; o Guardado tenta de novo mais tarde.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ErroDiarizacao(pub String);

/// Quem separa as vozes.
pub trait Diarizador: Send + Sync {
    /// # Errors
    /// [`ErroDiarizacao`] com o motivo.
    fn diarizar(&self, midia: &Path) -> Result<Diarizacao, ErroDiarizacao>;
}

/// Maior dimensão de embedding aceita (proteção contra resposta absurda).
const MAX_DIMENSAO: usize = 4096;
const MAX_FALANTES: usize = 64;

/// Lê a resposta do serviço.
///
/// # Errors
/// [`ErroDiarizacao`] se não for JSON ou não trouxer `trechos`.
pub fn interpretar_resposta(texto: &str) -> Result<Diarizacao, ErroDiarizacao> {
    let v: serde_json::Value = serde_json::from_str(texto)
        .map_err(|e| ErroDiarizacao(format!("resposta não é JSON: {e}")))?;
    let trechos = v
        .get("trechos")
        .and_then(|t| t.as_array())
        .ok_or_else(|| ErroDiarizacao("a resposta não tem `trechos`".into()))?;
    let trechos: Vec<TrechoDeFalante> = trechos
        .iter()
        .filter_map(|t| {
            let inicio_s = t.get("inicio")?.as_f64()?;
            let fim_s = t.get("fim")?.as_f64()?;
            let falante = t.get("falante")?.as_str()?.trim().to_string();
            (inicio_s.is_finite() && fim_s.is_finite() && fim_s >= inicio_s && !falante.is_empty())
                .then_some(TrechoDeFalante {
                    inicio_s,
                    fim_s,
                    falante,
                })
        })
        .collect();
    let vozes = v
        .get("falantes")
        .and_then(|f| f.as_array())
        .map(|a| {
            a.iter()
                .take(MAX_FALANTES)
                .filter_map(|f| {
                    let id = f.get("id")?.as_str()?.trim().to_string();
                    let e: Vec<f32> = f
                        .get("embedding")?
                        .as_array()?
                        .iter()
                        .map(|x| x.as_f64().map(|x| x as f32))
                        .collect::<Option<_>>()?;
                    (!id.is_empty()
                        && !e.is_empty()
                        && e.len() <= MAX_DIMENSAO
                        && e.iter().all(|x| x.is_finite()))
                    .then_some((id, e))
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Diarizacao { trechos, vozes })
}

/// Junta a diarização à Transcrição: cada segmento fica com o falante que mais se sobrepõe a ele
/// (sem sobreposição, o trecho mais próximo). Os Falantes se numeram na ordem em que aparecem
/// ("Falante 1", "Falante 2"...). Devolve o rótulo de cada segmento e os Falantes com a voz.
/// Sem nenhum trecho de fala (mídia muda), nada é atribuído.
#[must_use]
pub fn atribuir(
    segmentos: &[SegmentoTranscricao],
    d: &Diarizacao,
) -> (Vec<String>, Vec<VozDoFalante>) {
    if d.trechos.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let mut ordem: Vec<&str> = Vec::new();
    let mut rotulos = Vec::with_capacity(segmentos.len());
    for s in segmentos {
        let mut melhor: Option<(&str, f64)> = None;
        let mut soma: Vec<(&str, f64)> = Vec::new();
        for t in &d.trechos {
            let sobra = (s.fim_s.min(t.fim_s) - s.inicio_s.max(t.inicio_s)).max(0.0);
            if sobra > 0.0 {
                match soma.iter_mut().find(|(f, _)| *f == t.falante) {
                    Some((_, x)) => *x += sobra,
                    None => soma.push((t.falante.as_str(), sobra)),
                }
            }
        }
        for (f, x) in soma {
            if melhor.is_none_or(|(_, m)| x > m) {
                melhor = Some((f, x));
            }
        }
        let escolhido = melhor.map(|(f, _)| f).unwrap_or_else(|| {
            // Sem sobreposição: o trecho mais próximo do meio do segmento.
            let meio = f64::midpoint(s.inicio_s, s.fim_s);
            d.trechos
                .iter()
                .min_by(|a, b| distancia(a, meio).total_cmp(&distancia(b, meio)))
                .map_or("", |t| t.falante.as_str())
        });
        let n = match ordem.iter().position(|f| *f == escolhido) {
            Some(i) => i,
            None => {
                ordem.push(escolhido);
                ordem.len() - 1
            }
        };
        rotulos.push(format!("Falante {}", n + 1));
    }
    let vozes = ordem
        .iter()
        .enumerate()
        .map(|(i, f)| VozDoFalante {
            rotulo: format!("Falante {}", i + 1),
            embedding: d
                .vozes
                .iter()
                .find(|(id, _)| id == f)
                .map(|(_, e)| e.clone()),
        })
        .collect();
    (rotulos, vozes)
}

fn distancia(t: &TrechoDeFalante, instante: f64) -> f64 {
    if instante < t.inicio_s {
        t.inicio_s - instante
    } else if instante > t.fim_s {
        instante - t.fim_s
    } else {
        0.0
    }
}

/// Cliente HTTP do serviço de diarização.
#[derive(Debug, Clone)]
pub struct HttpDiarizador {
    url: String,
    ffmpeg: Option<String>,
    tempo: Duration,
    agente: ureq::Agent,
}

impl HttpDiarizador {
    /// `base`: `http://host:porta`.
    #[must_use]
    pub fn novo(base: &str, ffmpeg: Option<String>, tempo: Duration) -> Self {
        let base = base.trim_end_matches('/');
        let url = if base.ends_with("/diarizar") {
            base.to_string()
        } else {
            format!("{base}/diarizar")
        };
        let cfg = ureq::config::Config::builder()
            .timeout_global(Some(tempo))
            .timeout_connect(Some(Duration::from_secs(10)))
            .max_redirects(0)
            .http_status_as_error(false)
            .build();
        Self {
            url,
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
}

impl Diarizador for HttpDiarizador {
    fn diarizar(&self, midia: &Path) -> Result<Diarizacao, ErroDiarizacao> {
        let (audio, tipo, nome) = audio_para_envio(self.ffmpeg.as_deref(), self.tempo, midia)
            .map_err(|e| ErroDiarizacao(e.0))?;
        let fronteira = format!(
            "----dag-diarizacao-{:x}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        );
        let corpo = corpo_multipart(&fronteira, &[], &nome, tipo, &audio);
        drop(audio);
        let mut resp = self
            .agente
            .post(&self.url)
            .header(
                "Content-Type",
                &format!("multipart/form-data; boundary={fronteira}"),
            )
            .send(corpo.as_slice())
            .map_err(|e| ErroDiarizacao(format!("serviço de diarização: {e}")))?;
        let status = resp.status().as_u16();
        let texto = resp
            .body_mut()
            .with_config()
            .limit(64 * 1024 * 1024)
            .read_to_string()
            .map_err(|e| ErroDiarizacao(format!("lendo a resposta: {e}")))?;
        if !(200..300).contains(&status) {
            let t: String = texto.chars().take(300).collect();
            return Err(ErroDiarizacao(format!(
                "o serviço respondeu HTTP {status}: {t}"
            )));
        }
        interpretar_resposta(&texto)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod testes {
    use super::*;

    fn seg(a: f64, b: f64, t: &str) -> SegmentoTranscricao {
        SegmentoTranscricao {
            inicio_s: a,
            fim_s: b,
            texto: t.into(),
        }
    }

    fn trecho(a: f64, b: f64, f: &str) -> TrechoDeFalante {
        TrechoDeFalante {
            inicio_s: a,
            fim_s: b,
            falante: f.into(),
        }
    }

    #[test]
    fn interpreta_trechos_e_vozes_e_descarta_lixo() {
        let d = interpretar_resposta(
            r#"{"trechos":[{"inicio":0,"fim":2.5,"falante":"A"},
                           {"inicio":3,"fim":1,"falante":"B"},
                           {"inicio":4,"fim":5,"falante":""}],
                "falantes":[{"id":"A","embedding":[0.5,0.25]},
                            {"id":"B","embedding":[]},
                            {"id":"C"}]}"#,
        )
        .unwrap();
        assert_eq!(d.trechos, vec![trecho(0.0, 2.5, "A")]);
        assert_eq!(d.vozes, vec![("A".to_string(), vec![0.5, 0.25])]);
        assert!(interpretar_resposta("não é json").is_err());
        assert!(interpretar_resposta("{}").is_err());
    }

    #[test]
    fn atribui_pelo_maior_encontro_e_numera_na_ordem_de_aparicao() {
        let d = Diarizacao {
            trechos: vec![
                trecho(0.0, 5.0, "B"),
                trecho(5.0, 9.0, "A"),
                trecho(9.0, 20.0, "B"),
            ],
            vozes: vec![("A".into(), vec![1.0, 0.0]), ("B".into(), vec![0.0, 1.0])],
        };
        let segs = [
            seg(0.5, 4.0, "oi"),
            seg(4.0, 8.0, "tudo bem"),
            seg(10.0, 12.0, "tudo"),
        ];
        let (r, v) = atribuir(&segs, &d);
        // "B" abre a conversa: é o Falante 1; "A", o 2. No segundo segmento, 4 s de A contra 1 s de B.
        assert_eq!(r, vec!["Falante 1", "Falante 2", "Falante 1"]);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].rotulo, "Falante 1");
        assert_eq!(v[0].embedding.as_deref(), Some(&[0.0, 1.0][..]));
        assert_eq!(v[1].embedding.as_deref(), Some(&[1.0, 0.0][..]));
    }

    #[test]
    fn sem_sobreposicao_vale_o_trecho_mais_proximo_e_sem_fala_nada_se_atribui() {
        let d = Diarizacao {
            trechos: vec![trecho(0.0, 2.0, "A"), trecho(10.0, 12.0, "B")],
            vozes: vec![],
        };
        let (r, v) = atribuir(&[seg(3.0, 4.0, "x"), seg(8.0, 9.0, "y")], &d);
        assert_eq!(r, vec!["Falante 1", "Falante 2"]);
        assert!(v.iter().all(|x| x.embedding.is_none()));
        let (r, v) = atribuir(&[seg(0.0, 1.0, "x")], &Diarizacao::default());
        assert!(r.is_empty() && v.is_empty());
    }

    #[test]
    fn url_do_servico() {
        let d = HttpDiarizador::novo("http://127.0.0.1:8001/", None, Duration::from_secs(1));
        assert_eq!(d.url(), "http://127.0.0.1:8001/diarizar");
        let d = HttpDiarizador::novo("http://h:1/diarizar", None, Duration::from_secs(1));
        assert_eq!(d.url(), "http://h:1/diarizar");
    }
}
