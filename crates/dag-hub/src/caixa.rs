//! A Caixa de Entrada e as Ações do Gateway vistas pelo DAG: os dados que chegam por long-poll e
//! a [`FonteGateway`], a implementação de [`FonteDeEnvios`] dos Guardados sobre o Gateway.

use std::sync::Arc;
use std::time::Duration;

use dag_core::ArquivoGuardado;
use dag_guardados::erro::{ErroGuardados, Resultado as ResultadoGuardados};
use dag_guardados::{ArquivoEmGravacao, Envio, FonteDeEnvios};
use serde_json::{Map, Value};

use crate::erro::{ErroHub, Resultado};
use crate::hub::Hub;
use crate::util::unix_de_iso;

/// Um Envio (`ShareRecord`) entregue pelo Gateway.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvioHub {
    pub share_id: String,
    /// O link. Vazio num Envio de arquivo (`kind: file`).
    pub url: String,
    /// O arquivo (nome, tipo, tamanho, SHA-256) de um Envio de arquivo; os bytes vêm de
    /// [`ClienteHub::baixar_arquivo`](crate::ClienteHub::baixar_arquivo).
    pub arquivo: Option<ArquivoGuardado>,
    /// Texto que o aparelho leu na foto (OCR), se mandou.
    pub ocr_texto: Option<String>,
    /// Quando a foto foi tirada (EXIF, ISO 8601), se mandou.
    pub capturado_em: Option<String>,
    pub tags: Vec<String>,
    /// Texto livre do usuário (digitado ou ditado).
    pub nota: Option<String>,
    /// `typed`, `voice_service` ou `voice_device` (selo de qualidade menor).
    pub origem_nota: Option<String>,
    /// Instante do toque em Enviar (ISO 8601), como veio.
    pub enviado_em: Option<String>,
    /// Quantas vezes o Gateway o entregou (> 1: reentrega após lease de 5 min sem ack).
    pub entregas: u32,
}

impl EnvioHub {
    pub(crate) fn de_json(v: &Value) -> Resultado<Self> {
        let texto = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        let obrigatorio = |k: &str| {
            texto(k)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| ErroHub::Invalido(format!("envio do Gateway sem `{k}`")))
        };
        let arquivo = if texto("kind").as_deref() == Some("file") {
            let f = v
                .get("file")
                .ok_or_else(|| ErroHub::Invalido("envio de arquivo sem `file`".into()))?;
            let fs = |k: &str| {
                f.get(k)
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .ok_or_else(|| ErroHub::Invalido(format!("arquivo do envio sem `{k}`")))
            };
            Some(ArquivoGuardado {
                nome: fs("name")?,
                mime: fs("mime")?,
                tamanho: f
                    .get("size")
                    .and_then(Value::as_u64)
                    .ok_or_else(|| ErroHub::Invalido("arquivo do envio sem `size`".into()))?,
                sha256: fs("sha256")?,
            })
        } else {
            None
        };
        Ok(Self {
            share_id: obrigatorio("shareId")?,
            url: if arquivo.is_some() {
                String::new()
            } else {
                obrigatorio("url")?
            },
            ocr_texto: texto("ocrText").filter(|t| !t.trim().is_empty()),
            capturado_em: texto("capturedAt"),
            arquivo,
            tags: v
                .get("tags")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|t| t.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
            nota: texto("note"),
            origem_nota: texto("noteSource"),
            enviado_em: texto("sharedAt"),
            entregas: v
                .get("deliveryCount")
                .and_then(Value::as_u64)
                .map_or(0, |n| u32::try_from(n).unwrap_or(u32::MAX)),
        })
    }

    /// O Envio como o Guardado o entende.
    #[must_use]
    pub fn como_envio(&self) -> Envio {
        Envio {
            id: self.share_id.clone(),
            url: self.url.clone(),
            texto: self.nota.clone().unwrap_or_default(),
            tags: self.tags.clone(),
            origem_texto: self.origem_nota.clone(),
            compartilhado_em: self.enviado_em.as_deref().and_then(unix_de_iso),
            arquivo: self.arquivo.clone(),
            ocr_texto: self.ocr_texto.clone(),
            capturado_em: self.capturado_em.as_deref().and_then(unix_de_iso),
        }
    }
}

/// Uma Ação (`ActionRecord`) que o usuário disparou numa Tela do plugin.
#[derive(Debug, Clone, PartialEq)]
pub struct AcaoHub {
    pub id: String,
    pub tela: String,
    pub acao: String,
    pub params: Map<String, Value>,
}

impl AcaoHub {
    pub(crate) fn de_json(v: &Value) -> Resultado<Self> {
        let texto = |k: &str| {
            v.get(k)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .ok_or_else(|| ErroHub::Invalido(format!("ação do Gateway sem `{k}`")))
        };
        Ok(Self {
            id: texto("actionRequestId")?,
            tela: texto("screenId")?,
            acao: texto("actionId")?,
            params: v
                .get("params")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default(),
        })
    }

    /// Parâmetro de texto.
    #[must_use]
    pub fn texto(&self, nome: &str) -> Option<&str> {
        self.params.get(nome).and_then(Value::as_str)
    }

    /// Parâmetro inteiro (o Hub pode entregar número ou texto).
    #[must_use]
    pub fn inteiro(&self, nome: &str) -> Option<i64> {
        match self.params.get(nome)? {
            Value::Number(n) => n.as_i64(),
            Value::String(s) => s.trim().parse().ok(),
            _ => None,
        }
    }
}

/// A Caixa de Entrada do Gateway como [`FonteDeEnvios`]: `proximos` é um long-poll (espera até
/// `espera` pelo primeiro envio e recolhe os que já estiverem na fila, sem esperar mais),
/// `confirmar` manda `confirmed` e `rejeitar` manda `rejected` com a mensagem. Quem chama só
/// confirma **depois** de gravar o Guardado no Catálogo (nada se perde se o agente cair no meio:
/// o Gateway entrega de novo após 5 min).
pub struct FonteGateway {
    hub: Arc<Hub>,
    espera: Duration,
}

impl std::fmt::Debug for FonteGateway {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FonteGateway")
            .field("espera", &self.espera)
            .finish_non_exhaustive()
    }
}

impl FonteGateway {
    #[must_use]
    pub fn nova(hub: Arc<Hub>, espera: Duration) -> Self {
        Self { hub, espera }
    }

    fn cliente(&self) -> ResultadoGuardados<Arc<crate::ClienteHub>> {
        self.hub
            .cliente()
            .map_err(fonte)?
            .ok_or_else(|| ErroGuardados::Fonte(ErroHub::NaoConfigurado.to_string()))
    }

    /// O próximo Envio como o Gateway o entregou (dados completos; `proximos` o reduz a
    /// [`Envio`]).
    ///
    /// # Errors
    /// Hub sem configuração, rede ou recusa do Gateway.
    pub fn proximo(&self, espera: Duration) -> ResultadoGuardados<Option<EnvioHub>> {
        self.cliente()?.proximo_envio(espera).map_err(fonte)
    }
}

fn fonte(e: ErroHub) -> ErroGuardados {
    ErroGuardados::Fonte(e.to_string())
}

impl FonteDeEnvios for FonteGateway {
    fn proximos(&mut self, max: usize) -> ResultadoGuardados<Vec<Envio>> {
        let mut v = Vec::new();
        let mut espera = self.espera;
        while v.len() < max {
            match self.proximo(espera)? {
                Some(e) => v.push(e.como_envio()),
                None => break,
            }
            espera = Duration::ZERO;
        }
        Ok(v)
    }

    fn confirmar(&mut self, ids: &[String]) -> ResultadoGuardados<()> {
        let c = self.cliente()?;
        for id in ids {
            c.confirmar_envio(id).map_err(fonte)?;
        }
        Ok(())
    }

    fn rejeitar(&mut self, id: &str, motivo: &str) -> ResultadoGuardados<()> {
        self.cliente()?.rejeitar_envio(id, motivo).map_err(fonte)
    }

    fn baixar_arquivo(
        &mut self,
        id: &str,
        destino: &mut ArquivoEmGravacao,
    ) -> ResultadoGuardados<()> {
        self.cliente()?.baixar_arquivo(id, destino).map_err(fonte)
    }
}
