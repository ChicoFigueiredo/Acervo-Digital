//! Cliente M2M do Gateway: publica a Tela, publica e resolve Alertas. Só chamadas de saída.

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;

use crate::config::{ConfigHub, Credencial};
use crate::erro::{ErroHub, Resultado};
use crate::http::{Http, Metodo, RespostaHttp};
use crate::token::{ProvedorToken, Relogio, relogio_real};
use crate::util::linha_segura;

/// Tamanho máximo da Tela serializada (contrato do Gateway: 256 KiB).
pub const MAX_BYTES_TELA: usize = 256 * 1024;

/// Resposta de `POST .../alerts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlertaPublicado {
    pub alert_id: String,
    /// `true` se o Gateway já tinha esse `eventId`.
    pub deduplicado: bool,
}

#[derive(Debug)]
pub struct ClienteHub {
    base: String,
    plugin_id: String,
    token: ProvedorToken,
    http: Http,
}

impl ClienteHub {
    /// # Errors
    /// Configuração inválida.
    pub fn novo(config: &ConfigHub, segredo: Credencial) -> Resultado<Self> {
        Self::com_relogio(config, segredo, relogio_real(), Duration::from_secs(20))
    }

    /// Como [`novo`](Self::novo), com relógio e prazo injetáveis (testes).
    ///
    /// # Errors
    /// Configuração inválida.
    pub fn com_relogio(
        config: &ConfigHub,
        segredo: Credencial,
        relogio: Relogio,
        timeout: Duration,
    ) -> Resultado<Self> {
        let config = config.clone().validada()?;
        let http = Http::novo(timeout);
        let token = ProvedorToken::novo(
            &config.url,
            &config.client_id,
            segredo,
            http.clone(),
            Arc::clone(&relogio),
        );
        Ok(Self {
            base: config.url,
            plugin_id: config.plugin_id,
            token,
            http,
        })
    }

    #[must_use]
    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    /// Força a próxima chamada a pedir token novo (usado pelos testes e após rotação de segredo).
    pub fn esquecer_token(&self) {
        self.token.invalidar();
    }

    /// Chama com Bearer; num 401 invalida o token e repete uma vez.
    fn com_token(
        &self,
        metodo: Metodo,
        caminho: &str,
        extra: &[(&str, &str)],
        corpo: &str,
    ) -> Resultado<RespostaHttp> {
        let url = format!("{}{caminho}", self.base);
        for tentativa in 0..2 {
            let t = self.token.obter()?;
            let auth = format!("Bearer {}", t.expor());
            let mut cab: Vec<(&str, &str)> = vec![
                ("Authorization", &auth),
                ("Content-Type", "application/json"),
                ("Accept", "application/json"),
            ];
            cab.extend_from_slice(extra);
            let r = self.http.enviar(metodo, &url, &cab, corpo)?;
            if r.status == 401 && tentativa == 0 {
                self.token.invalidar();
                continue;
            }
            return Ok(r);
        }
        Err(ErroHub::Credenciais)
    }

    /// Publica a Tela inteira (`PUT .../screens/{screenId}`). `tela` já traz `version`.
    ///
    /// # Errors
    /// Tela grande demais, rede, credenciais ou recusa do Gateway; [`ErroHub::VersaoAntiga`]
    /// quando a versão não passa a que o Gateway guarda.
    pub fn publicar_tela(&self, tela: &Value) -> Resultado<()> {
        let id = tela
            .get("screenId")
            .and_then(Value::as_str)
            .ok_or_else(|| ErroHub::Invalido("a Tela não tem screenId".into()))?;
        let corpo = serde_json::to_string(tela).map_err(|e| ErroHub::Invalido(e.to_string()))?;
        if corpo.len() > MAX_BYTES_TELA {
            return Err(ErroHub::Invalido(format!(
                "a Tela tem {} bytes; o limite é {MAX_BYTES_TELA}",
                corpo.len()
            )));
        }
        let caminho = format!("/v1/plugins/{}/screens/{id}", self.plugin_id);
        let r = self.com_token(Metodo::Put, &caminho, &[], &corpo)?;
        if (200..300).contains(&r.status) {
            return Ok(());
        }
        Err(erro_do_gateway(&r))
    }

    /// Publica um Alerta (`POST .../alerts`), idempotente por `eventId`.
    ///
    /// # Errors
    /// [`ErroHub::JaResolvido`] se o Gateway já resolveu esse `eventId`; demais como acima.
    pub fn publicar_alerta(&self, evento: &Value) -> Result<AlertaPublicado, ErroHub> {
        let event_id = evento
            .get("eventId")
            .and_then(Value::as_str)
            .ok_or_else(|| ErroHub::Invalido("o alerta não tem eventId".into()))?;
        let corpo = serde_json::to_string(evento).map_err(|e| ErroHub::Invalido(e.to_string()))?;
        let caminho = format!("/v1/plugins/{}/alerts", self.plugin_id);
        let r = self.com_token(
            Metodo::Post,
            &caminho,
            &[("Idempotency-Key", event_id)],
            &corpo,
        )?;
        if (200..300).contains(&r.status) {
            let v: Value = serde_json::from_str(&r.corpo)
                .map_err(|_| ErroHub::Invalido("resposta de alerta ilegível".into()))?;
            let alert_id = v
                .get("alertId")
                .and_then(Value::as_str)
                .ok_or_else(|| ErroHub::Invalido("resposta de alerta sem alertId".into()))?
                .to_string();
            return Ok(AlertaPublicado {
                alert_id,
                deduplicado: v.get("deduplicated").and_then(Value::as_bool) == Some(true),
            });
        }
        match erro_do_gateway(&r) {
            ErroHub::Gateway { codigo, .. } if codigo == "ALREADY_RESOLVED" => {
                Err(ErroHub::JaResolvido)
            }
            e => Err(e),
        }
    }

    /// Resolve o alerta (`POST .../alerts/{alertId}/resolve`); resolver de novo é inofensivo.
    ///
    /// # Errors
    /// [`ErroHub::NaoEncontrado`] se o Gateway não conhece o `alertId`; demais como acima.
    pub fn resolver_alerta(&self, alert_id: &str) -> Resultado<()> {
        if alert_id.is_empty()
            || !alert_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(ErroHub::Invalido("alertId inválido".into()));
        }
        let caminho = format!("/v1/plugins/{}/alerts/{alert_id}/resolve", self.plugin_id);
        let r = self.com_token(Metodo::Post, &caminho, &[], "{}")?;
        if (200..300).contains(&r.status) {
            return Ok(());
        }
        match erro_do_gateway(&r) {
            ErroHub::Gateway { status: 404, .. } => Err(ErroHub::NaoEncontrado),
            e => Err(e),
        }
    }
}

/// Converte uma resposta de erro do Gateway (`{ error: { code, message } }` ou variantes).
fn erro_do_gateway(r: &RespostaHttp) -> ErroHub {
    let v: Value = serde_json::from_str(&r.corpo).unwrap_or(Value::Null);
    let achar = |chave: &str| -> Option<String> {
        v.get(chave)
            .or_else(|| v.get("error").and_then(|e| e.get(chave)))
            .and_then(Value::as_str)
            .map(|s| linha_segura(s, 200))
    };
    let codigo = achar("code")
        .or_else(|| {
            v.get("error")
                .and_then(Value::as_str)
                .map(|s| linha_segura(s, 60))
        })
        .unwrap_or_else(|| "erro".into());
    let mensagem = achar("message").unwrap_or_default();
    if r.status == 409
        && codigo == "STALE_VERSION"
        && let Some(n) = mensagem
            .rsplit("than ")
            .next()
            .and_then(|s| s.trim().trim_end_matches('.').parse::<u64>().ok())
    {
        return ErroHub::VersaoAntiga { anterior: n };
    }
    ErroHub::Gateway {
        status: r.status,
        codigo,
        mensagem,
    }
}
