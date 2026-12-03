//! Transporte HTTP de saída (ureq, síncrono). Só `status` e corpo texto saem daqui; cabeçalhos
//! de autorização nunca são registrados.

use std::io::Read;
use std::time::Duration;

use crate::erro::{ErroHub, Resultado};
use crate::util::linha_segura;

/// Limite do corpo de resposta lido (o Gateway responde JSON pequeno).
const LIMITE_RESPOSTA: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Metodo {
    Get,
    Post,
    Put,
}

#[derive(Debug)]
pub(crate) struct RespostaHttp {
    pub status: u16,
    pub corpo: String,
    /// `Retry-After` em segundos (só a forma numérica), quando o Gateway mandou.
    pub retry_after: Option<u64>,
}

#[derive(Debug, Clone)]
pub(crate) struct Http {
    agente: ureq::Agent,
}

impl Http {
    pub(crate) fn novo(timeout: Duration) -> Self {
        let config = ureq::config::Config::builder()
            .timeout_global(Some(timeout))
            .timeout_connect(Some(Duration::from_secs(10)))
            // Redirecionar levaria a Authorization para outro lugar.
            .max_redirects(0)
            .http_status_as_error(false)
            .build();
        Self {
            agente: ureq::Agent::new_with_config(config),
        }
    }

    pub(crate) fn enviar(
        &self,
        metodo: Metodo,
        url: &str,
        cabecalhos: &[(&str, &str)],
        corpo: &str,
    ) -> Resultado<RespostaHttp> {
        let resultado = match metodo {
            Metodo::Get => {
                let mut r = self.agente.get(url);
                for (k, v) in cabecalhos {
                    r = r.header(*k, *v);
                }
                r.call()
            }
            Metodo::Post => {
                let mut r = self.agente.post(url);
                for (k, v) in cabecalhos {
                    r = r.header(*k, *v);
                }
                r.send(corpo)
            }
            Metodo::Put => {
                let mut r = self.agente.put(url);
                for (k, v) in cabecalhos {
                    r = r.header(*k, *v);
                }
                r.send(corpo)
            }
        };
        let mut resp = resultado.map_err(|e| mapear(&e))?;
        let status = resp.status().as_u16();
        let retry_after = resp
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok());
        let corpo = resp
            .body_mut()
            .with_config()
            .limit(LIMITE_RESPOSTA)
            .read_to_string()
            .map_err(|e| mapear(&e))?;
        Ok(RespostaHttp {
            status,
            corpo,
            retry_after,
        })
    }
}

/// Resposta cujo corpo vem em fluxo (arquivo grande). Com status de erro, o corpo já foi lido
/// (curto) para `corpo_erro` e o `leitor` fica vazio.
pub(crate) struct RespostaFluxo {
    pub status: u16,
    /// Cabeçalho `Content-Range`, se o Gateway respondeu parcialmente.
    pub content_range: Option<String>,
    pub retry_after: Option<u64>,
    pub corpo_erro: String,
    pub leitor: Box<dyn Read + Send>,
}

impl std::fmt::Debug for RespostaFluxo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RespostaFluxo")
            .field("status", &self.status)
            .field("content_range", &self.content_range)
            .finish_non_exhaustive()
    }
}

impl Http {
    /// `GET` com o corpo em fluxo, sem carregá-lo na memória.
    pub(crate) fn obter_em_fluxo(
        &self,
        url: &str,
        cabecalhos: &[(&str, &str)],
    ) -> Resultado<RespostaFluxo> {
        let mut r = self.agente.get(url);
        for (k, v) in cabecalhos {
            r = r.header(*k, *v);
        }
        let resp = r.call().map_err(|e| mapear(&e))?;
        let status = resp.status().as_u16();
        let cabecalho = |nome: &str| {
            resp.headers()
                .get(nome)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        let content_range = cabecalho("content-range");
        let retry_after = cabecalho("retry-after").and_then(|v| v.trim().parse::<u64>().ok());
        let mut corpo = resp.into_body();
        if (200..300).contains(&status) {
            let leitor = corpo.into_with_config().limit(u64::MAX).reader();
            return Ok(RespostaFluxo {
                status,
                content_range,
                retry_after,
                corpo_erro: String::new(),
                leitor: Box::new(leitor),
            });
        }
        let corpo_erro = corpo
            .with_config()
            .limit(LIMITE_RESPOSTA)
            .read_to_string()
            .unwrap_or_default();
        Ok(RespostaFluxo {
            status,
            content_range,
            retry_after,
            corpo_erro,
            leitor: Box::new(std::io::empty()),
        })
    }
}

fn mapear(e: &ureq::Error) -> ErroHub {
    match e {
        ureq::Error::Timeout(_) => ErroHub::Rede("tempo esgotado".into()),
        outro => ErroHub::Rede(linha_segura(&outro.to_string(), 200)),
    }
}
