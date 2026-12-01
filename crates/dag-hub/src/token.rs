//! Token M2M (`client_credentials`, `client_secret_basic`): JWT de ~5 min guardado só em memória,
//! renovado 30 s antes de vencer e invalidado num 401.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::config::Credencial;
use crate::erro::{ErroHub, Resultado};
use crate::http::{Http, Metodo};
use crate::util::{base64, codificar_componente, linha_segura};

/// Antecedência da renovação.
pub const FOLGA_RENOVACAO: Duration = Duration::from_secs(30);

/// Escopos que o DAG pede (o Gateway entrega a interseção com os da credencial).
pub const ESCOPOS: [&str; 6] = [
    "alerts.publish",
    "alerts.resolve",
    "screens.publish",
    "actions.consume",
    "shares.consume",
    "tags.publish",
];

/// Relógio injetável (os testes avançam o tempo sem dormir).
pub type Relogio = Arc<dyn Fn() -> Instant + Send + Sync>;

#[must_use]
pub fn relogio_real() -> Relogio {
    Arc::new(Instant::now)
}

struct Guardado {
    token: Credencial,
    vence: Instant,
}

pub(crate) struct ProvedorToken {
    url: String,
    client_id: String,
    segredo: Credencial,
    http: Http,
    relogio: Relogio,
    cache: Mutex<Option<Guardado>>,
}

impl fmt::Debug for ProvedorToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProvedorToken")
            .field("url", &self.url)
            .field("client_id", &self.client_id)
            .finish_non_exhaustive()
    }
}

impl ProvedorToken {
    pub(crate) fn novo(
        base: &str,
        client_id: &str,
        segredo: Credencial,
        http: Http,
        relogio: Relogio,
    ) -> Self {
        Self {
            url: format!("{base}/v1/oauth/token"),
            client_id: client_id.to_string(),
            segredo,
            http,
            relogio,
            cache: Mutex::new(None),
        }
    }

    /// Token válido: o do cache, ou um novo se faltam menos de 30 s para vencer.
    pub(crate) fn obter(&self) -> Resultado<Credencial> {
        let agora = (self.relogio)();
        {
            let g = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(t) = g.as_ref()
                && agora + FOLGA_RENOVACAO < t.vence
            {
                return Ok(t.token.clone());
            }
        }
        let novo = self.buscar()?;
        let mut g = self.cache.lock().unwrap_or_else(PoisonError::into_inner);
        *g = Some(Guardado {
            token: novo.0.clone(),
            vence: novo.1,
        });
        Ok(novo.0)
    }

    /// Esquece o token (um 401 o invalida).
    pub(crate) fn invalidar(&self) {
        *self.cache.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    fn buscar(&self) -> Resultado<(Credencial, Instant)> {
        let basico = base64(
            format!(
                "{}:{}",
                codificar_componente(&self.client_id),
                codificar_componente(self.segredo.expor())
            )
            .as_bytes(),
        );
        let autorizacao = format!("Basic {basico}");
        let corpo = format!(
            "grant_type=client_credentials&scope={}",
            codificar_componente(&ESCOPOS.join(" "))
        );
        let resp = self.http.enviar(
            Metodo::Post,
            &self.url,
            &[
                ("Authorization", &autorizacao),
                ("Content-Type", "application/x-www-form-urlencoded"),
                ("Accept", "application/json"),
            ],
            &corpo,
        )?;
        match resp.status {
            200..=299 => {}
            400 | 401 => return Err(ErroHub::Credenciais),
            s => {
                return Err(ErroHub::Gateway {
                    status: s,
                    codigo: "token".into(),
                    mensagem: "o endpoint de token não respondeu com sucesso".into(),
                });
            }
        }
        let v: Value = serde_json::from_str(&resp.corpo)
            .map_err(|_| ErroHub::Invalido("resposta de token ilegível".into()))?;
        let token = v
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| ErroHub::Invalido("resposta de token sem access_token".into()))?;
        let segundos = v
            .get("expires_in")
            .and_then(Value::as_u64)
            .ok_or_else(|| ErroHub::Invalido("resposta de token sem expires_in".into()))?;
        let tipo = v.get("token_type").and_then(Value::as_str).unwrap_or("");
        if !tipo.eq_ignore_ascii_case("bearer") {
            return Err(ErroHub::Invalido(format!(
                "tipo de token inesperado: {}",
                linha_segura(tipo, 20)
            )));
        }
        Ok((
            Credencial::nova(token),
            (self.relogio)() + Duration::from_secs(segundos),
        ))
    }
}
