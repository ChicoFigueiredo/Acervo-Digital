//! Cliente M2M do Gateway: publica a Tela, publica e resolve Alertas. Só chamadas de saída.

use std::sync::Arc;
use std::time::Duration;

use dag_guardados::ArquivoEmGravacao;
use serde_json::{Value, json};

use crate::caixa::{AcaoHub, EnvioHub};
use crate::config::{ConfigHub, Credencial};
use crate::erro::{ErroHub, Resultado};
use crate::http::{Http, Metodo, RespostaFluxo, RespostaHttp};
use crate::token::{ProvedorToken, Relogio, relogio_real};
use crate::util::linha_segura;

/// Tamanho máximo da Tela serializada (contrato do Gateway: 256 KiB).
pub const MAX_BYTES_TELA: usize = 256 * 1024;

/// Maior `waitMs` que o Gateway aceita nos long-polls (`MAX_SHARE_WAIT_MS`, `MAX_ACTION_WAIT_MS`).
pub const ESPERA_MAXIMA: Duration = Duration::from_secs(30);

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
    /// Para as esperas longas (long-poll da Caixa de Entrada e das Ações): prazo maior que o
    /// `waitMs` máximo do Gateway (30 s).
    http_longo: Http,
    /// Para baixar o arquivo de um Envio (até 2 GB): prazo de horas, não de segundos.
    http_arquivo: Http,
    /// Intervalo mínimo entre pedidos ao Gateway, somado em todo o processo ([`esperar_vez`]).
    ritmo: Duration,
    /// Ligado quando o agente encerra: nenhum pedido novo sai (cada um custaria 250 ms de ritmo
    /// e até o prazo da rede).
    cancelado: Arc<std::sync::atomic::AtomicBool>,
}

/// Prazo total de um download de arquivo de Envio.
const PRAZO_DO_ARQUIVO: Duration = Duration::from_secs(6 * 3600);

/// Intervalo mínimo entre dois pedidos do DAG ao Gateway. O Caddy da VPS limita a 60 pedidos em
/// 3 s por IP e o fail2ban bane o IP de casa (onde também rodam os outros plugins e o Serviço de
/// Voz) quando passa disso: com 250 ms o DAG fica em no máximo 12 pedidos em 3 s, mesmo numa
/// rajada de Alertas.
pub const RITMO_PADRAO: Duration = Duration::from_millis(250);

/// Espera padrão quando o Gateway responde 429 sem `Retry-After`.
pub const ESPERA_429_PADRAO: Duration = Duration::from_secs(10);

/// Teto para um `Retry-After` (um valor absurdo não para o DAG por horas).
const ESPERA_429_MAXIMA: Duration = Duration::from_secs(15 * 60);

/// Ritmo e pausa por 429, valendo para todos os [`ClienteHub`] do processo.
struct Vez {
    ultimo: Option<std::time::Instant>,
    /// Depois de um 429: nenhum pedido sai antes deste instante.
    pausa_ate: Option<std::time::Instant>,
}

static VEZ: std::sync::Mutex<Vez> = std::sync::Mutex::new(Vez {
    ultimo: None,
    pausa_ate: None,
});

fn vez() -> std::sync::MutexGuard<'static, Vez> {
    VEZ.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Pede a vez de mandar um pedido: recusa com [`ErroHub::Limite`] enquanto vale a pausa de um
/// 429; senão espera até ter passado `ritmo` desde o último pedido do processo e marca este.
fn esperar_vez(ritmo: Duration) -> Resultado<()> {
    let mut v = vez();
    let agora = std::time::Instant::now();
    if let Some(ate) = v.pausa_ate {
        if agora < ate {
            return Err(ErroHub::Limite {
                segundos: (ate - agora).as_secs().max(1),
            });
        }
        v.pausa_ate = None;
    }
    if !ritmo.is_zero() {
        if let Some(antes) = v.ultimo {
            let passou = antes.elapsed();
            if passou < ritmo {
                std::thread::sleep(ritmo - passou);
            }
        }
        v.ultimo = Some(std::time::Instant::now());
    }
    Ok(())
}

/// Registra um 429: pausa todos os pedidos do processo por `retry_after` (ou o padrão).
fn pausar_por_429(retry_after: Option<u64>) -> ErroHub {
    let espera = retry_after
        .map_or(ESPERA_429_PADRAO, Duration::from_secs)
        .min(ESPERA_429_MAXIMA);
    vez().pausa_ate = Some(std::time::Instant::now() + espera);
    ErroHub::Limite {
        segundos: espera.as_secs().max(1),
    }
}

/// Tira a pausa de 429 (testes).
#[doc(hidden)]
pub fn limpar_pausa_429() {
    vez().pausa_ate = None;
}

impl ClienteHub {
    /// # Errors
    /// Configuração inválida.
    pub fn novo(config: &ConfigHub, segredo: Credencial) -> Resultado<Self> {
        Self::com_relogio(config, segredo, relogio_real(), Duration::from_secs(20))
    }

    /// Espaça os pedidos deste cliente em pelo menos `ritmo` (contado no processo inteiro).
    #[must_use]
    pub fn com_ritmo(mut self, ritmo: Duration) -> Self {
        self.ritmo = ritmo;
        self
    }

    /// Faz o cliente recusar todo pedido novo quando `cancelado` for ligado.
    #[must_use]
    pub fn com_cancelamento(mut self, cancelado: Arc<std::sync::atomic::AtomicBool>) -> Self {
        self.cancelado = cancelado;
        self
    }

    /// Recusa o pedido se o agente está encerrando (erro transitório: os laços param e saem).
    fn conferir_cancelado(&self) -> Resultado<()> {
        if self.cancelado.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(ErroHub::Rede("o agente está encerrando".into()));
        }
        Ok(())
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
        let http_longo = Http::novo(timeout.max(ESPERA_MAXIMA + Duration::from_secs(15)));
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
            http_longo,
            http_arquivo: Http::novo(PRAZO_DO_ARQUIVO),
            ritmo: Duration::ZERO,
            cancelado: Arc::default(),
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
        self.com_token_em(&self.http, metodo, caminho, extra, corpo)
    }

    fn com_token_em(
        &self,
        http: &Http,
        metodo: Metodo,
        caminho: &str,
        extra: &[(&str, &str)],
        corpo: &str,
    ) -> Resultado<RespostaHttp> {
        let url = format!("{}{caminho}", self.base);
        for tentativa in 0..2 {
            self.conferir_cancelado()?;
            esperar_vez(self.ritmo)?;
            let t = self.token.obter()?;
            let auth = format!("Bearer {}", t.expor());
            let mut cab: Vec<(&str, &str)> =
                vec![("Authorization", &auth), ("Accept", "application/json")];
            if metodo != Metodo::Get {
                cab.push(("Content-Type", "application/json"));
            }
            cab.extend_from_slice(extra);
            let r = http.enviar(metodo, &url, &cab, corpo)?;
            if r.status == 429 {
                return Err(pausar_por_429(r.retry_after));
            }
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

    /// Long-poll da Caixa de Entrada (`GET .../shares/next?waitMs=`, escopo `shares.consume`):
    /// o Envio mais antigo ainda sem desfecho, ou `None` se a espera acabou sem nada (204).
    /// A entrega é "pelo menos uma vez": um envio sem ack em 5 min volta (`delivery_count` > 1).
    ///
    /// # Errors
    /// Rede, credenciais ou recusa do Gateway (sem `share.receive` concedida: 403).
    pub fn proximo_envio(&self, espera: Duration) -> Resultado<Option<EnvioHub>> {
        let caminho = format!(
            "/v1/plugins/{}/shares/next?waitMs={}",
            self.plugin_id,
            espera.min(ESPERA_MAXIMA).as_millis()
        );
        let r = self.com_token_em(&self.http_longo, Metodo::Get, &caminho, &[], "")?;
        match r.status {
            204 => Ok(None),
            200..=299 => {
                let v: Value = serde_json::from_str(&r.corpo)
                    .map_err(|_| ErroHub::Invalido("resposta de envio ilegível".into()))?;
                EnvioHub::de_json(v.get("share").unwrap_or(&Value::Null)).map(Some)
            }
            _ => Err(erro_do_gateway(&r)),
        }
    }

    /// Baixa o arquivo de um Envio de arquivo (`GET .../shares/{shareId}/file`, escopo
    /// `shares.consume`, só enquanto o Envio está entregue) **em fluxo** para `destino`, sem
    /// carregá-lo na memória. Retoma de `destino.escrito()` com `Range` se o Gateway aceitar
    /// (`206`); se responder `200` com o arquivo inteiro, recomeça do zero. Não confere o
    /// SHA-256 nem confirma o Envio: quem chama faz isso depois de gravar.
    ///
    /// # Errors
    /// `shareId` inválido, rede (o que já foi gravado fica para a próxima retomada), credenciais
    /// ou recusa do Gateway (`404`: Envio sem arquivo, já confirmado ou de outro plugin).
    pub fn baixar_arquivo(&self, share_id: &str, destino: &mut ArquivoEmGravacao) -> Resultado<()> {
        if !id_valido(share_id, 16, 64) {
            return Err(ErroHub::Invalido("shareId inválido".into()));
        }
        let caminho = format!("/v1/plugins/{}/shares/{share_id}/file", self.plugin_id);
        let mut resp = self.pedir_arquivo(&caminho, destino.escrito())?;
        if resp.status == 416 {
            // O parcial passou do que o Gateway tem: começa de novo.
            destino.recomecar().map_err(es)?;
            resp = self.pedir_arquivo(&caminho, 0)?;
        }
        if !(200..300).contains(&resp.status) {
            return Err(erro_do_gateway(&RespostaHttp {
                status: resp.status,
                corpo: resp.corpo_erro,
                retry_after: resp.retry_after,
            }));
        }
        let continua = resp.status == 206
            && resp
                .content_range
                .as_deref()
                .and_then(inicio_do_content_range)
                == Some(destino.escrito());
        if !continua && destino.escrito() > 0 {
            // O Gateway ignorou o `Range` (ou respondeu outro trecho): o corpo é o arquivo inteiro.
            destino.recomecar().map_err(es)?;
        }
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            // O parcial fica no disco: a reentrega retoma de onde parou.
            self.conferir_cancelado()?;
            let n = resp
                .leitor
                .read(&mut buf)
                .map_err(|e| ErroHub::Rede(linha_segura(&e.to_string(), 200)))?;
            if n == 0 {
                break;
            }
            destino.gravar(&buf[..n]).map_err(es)?;
        }
        if destino.escrito() < destino.tamanho() {
            return Err(ErroHub::Rede(format!(
                "o download parou em {} de {} bytes",
                destino.escrito(),
                destino.tamanho()
            )));
        }
        Ok(())
    }

    fn pedir_arquivo(&self, caminho: &str, de: u64) -> Resultado<RespostaFluxo> {
        let url = format!("{}{caminho}", self.base);
        for tentativa in 0..2 {
            self.conferir_cancelado()?;
            esperar_vez(self.ritmo)?;
            let t = self.token.obter()?;
            let auth = format!("Bearer {}", t.expor());
            let faixa = format!("bytes={de}-");
            let mut cab: Vec<(&str, &str)> = vec![("Authorization", &auth), ("Accept", "*/*")];
            if de > 0 {
                cab.push(("Range", &faixa));
            }
            let r = self.http_arquivo.obter_em_fluxo(&url, &cab)?;
            if r.status == 429 {
                return Err(pausar_por_429(r.retry_after));
            }
            if r.status == 401 && tentativa == 0 {
                self.token.invalidar();
                continue;
            }
            return Ok(r);
        }
        Err(ErroHub::Credenciais)
    }

    /// Confirma o Envio (`confirmed`: recebido e guardado de forma durável). Só depois de o
    /// Guardado estar gravado no Catálogo.
    ///
    /// # Errors
    /// `shareId` inválido, rede, credenciais ou recusa do Gateway.
    pub fn confirmar_envio(&self, share_id: &str) -> Resultado<()> {
        self.ack(share_id, &json!({"outcome": "confirmed"}))
    }

    /// Recusa o Envio para sempre (`rejected`); `mensagem` (1 a 200 caracteres) é mostrada ao
    /// usuário no Hub.
    ///
    /// # Errors
    /// Como [`confirmar_envio`](Self::confirmar_envio).
    pub fn rejeitar_envio(&self, share_id: &str, mensagem: &str) -> Resultado<()> {
        let m = linha_segura(mensagem, 200);
        let m = if m.is_empty() {
            "link recusado".into()
        } else {
            m
        };
        self.ack(share_id, &json!({"outcome": "rejected", "message": m}))
    }

    fn ack(&self, share_id: &str, corpo: &Value) -> Resultado<()> {
        if !id_valido(share_id, 16, 64) {
            return Err(ErroHub::Invalido("shareId inválido".into()));
        }
        let caminho = format!("/v1/plugins/{}/shares/{share_id}/ack", self.plugin_id);
        let r = self.com_token(Metodo::Post, &caminho, &[], &corpo.to_string())?;
        if (200..300).contains(&r.status) {
            return Ok(());
        }
        Err(erro_do_gateway(&r))
    }

    /// Substitui a lista inteira de Tags do plugin (`PUT .../tags`, escopo `tags.publish`).
    /// Tags fora do contrato (40 caracteres, sem `, ; < >`, sem controle) são descartadas e
    /// repetidas (sem diferenciar maiúsculas) saem uma vez; no máximo 500.
    ///
    /// # Errors
    /// Rede, credenciais ou recusa do Gateway.
    pub fn publicar_tags(&self, tags: &[String]) -> Resultado<()> {
        let validas = tags_publicaveis(tags);
        let caminho = format!("/v1/plugins/{}/tags", self.plugin_id);
        let r = self.com_token(
            Metodo::Put,
            &caminho,
            &[],
            &json!({"tags": validas}).to_string(),
        )?;
        if (200..300).contains(&r.status) {
            return Ok(());
        }
        Err(erro_do_gateway(&r))
    }

    /// Long-poll das Ações (`GET .../actions/next?waitMs=`, escopo `actions.consume`): a mais
    /// antiga pendente, ou `None` (204). Cada Ação expira em 120 s sem resposta.
    ///
    /// # Errors
    /// Rede, credenciais ou recusa do Gateway.
    pub fn proxima_acao(&self, espera: Duration) -> Resultado<Option<AcaoHub>> {
        let caminho = format!(
            "/v1/plugins/{}/actions/next?waitMs={}",
            self.plugin_id,
            espera.min(ESPERA_MAXIMA).as_millis()
        );
        let r = self.com_token_em(&self.http_longo, Metodo::Get, &caminho, &[], "")?;
        match r.status {
            204 => Ok(None),
            200..=299 => {
                let v: Value = serde_json::from_str(&r.corpo)
                    .map_err(|_| ErroHub::Invalido("resposta de ação ilegível".into()))?;
                AcaoHub::de_json(v.get("action").unwrap_or(&Value::Null)).map(Some)
            }
            _ => Err(erro_do_gateway(&r)),
        }
    }

    /// Responde a Ação (`POST .../actions/{id}/result`). `tela` é a Tela efêmera (só com
    /// `ok: true`, até 64 KiB, Componentes passivos): o Hub a mostra e não a guarda.
    ///
    /// # Errors
    /// Tela efêmera grande demais ou com `ok: false`; rede, credenciais ou recusa do Gateway
    /// (`ACTION_EXPIRED` se passou de 120 s).
    pub fn responder_acao(
        &self,
        id: &str,
        ok: bool,
        mensagem: Option<&str>,
        tela: Option<&Value>,
    ) -> Resultado<()> {
        if !id_valido(id, 1, 64) {
            return Err(ErroHub::Invalido("actionRequestId inválido".into()));
        }
        let mut corpo = json!({"ok": ok});
        if let Some(m) = mensagem {
            corpo["message"] = json!(linha_segura(m, 200));
        }
        if let Some(t) = tela {
            if !ok {
                return Err(ErroHub::Invalido(
                    "a Tela efêmera só vale com ok: true".into(),
                ));
            }
            corpo["screen"] = t.clone();
        }
        let texto = corpo.to_string();
        if texto.len() > MAX_BYTES_TELA_EFEMERA + 1024 {
            return Err(ErroHub::Invalido(format!(
                "a Tela efêmera tem {} bytes; o limite é {MAX_BYTES_TELA_EFEMERA}",
                texto.len()
            )));
        }
        let caminho = format!("/v1/plugins/{}/actions/{id}/result", self.plugin_id);
        let r = self.com_token(Metodo::Post, &caminho, &[], &texto)?;
        if (200..300).contains(&r.status) {
            return Ok(());
        }
        Err(erro_do_gateway(&r))
    }
}

/// Tamanho máximo da Tela efêmera de resultado (contrato do Gateway: 64 KiB).
pub const MAX_BYTES_TELA_EFEMERA: usize = 64 * 1024;

fn id_valido(id: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Tags que o Gateway aceita: 1 a 40 caracteres, sem espaço nas pontas, sem controle e sem
/// `, ; < >`; sem repetição (maiúsculas e minúsculas valem igual); até 500.
#[must_use]
pub fn tags_publicaveis(tags: &[String]) -> Vec<String> {
    let mut vistas = std::collections::BTreeSet::new();
    let mut saida = Vec::new();
    for t in tags {
        let n = t.chars().count();
        let valida = (1..=40).contains(&n)
            && t.trim() == t
            && !t
                .chars()
                .any(|c| c.is_control() || matches!(c, ',' | ';' | '<' | '>'));
        if valida && vistas.insert(t.to_lowercase()) {
            saida.push(t.clone());
            if saida.len() == 500 {
                break;
            }
        }
    }
    saida
}

/// Converte uma resposta de erro do Gateway (`{ error: { code, message } }` ou variantes).
fn es(e: dag_guardados::ErroGuardados) -> ErroHub {
    ErroHub::Es(linha_segura(&e.to_string(), 200))
}

/// Primeiro byte de `Content-Range: bytes 100-199/200`.
fn inicio_do_content_range(v: &str) -> Option<u64> {
    v.trim()
        .strip_prefix("bytes ")?
        .split(['-', '/'])
        .next()?
        .trim()
        .parse()
        .ok()
}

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

#[cfg(test)]
mod testes_ritmo {
    use super::{esperar_vez, limpar_pausa_429, pausar_por_429};
    use crate::erro::ErroHub;
    use std::time::{Duration, Instant};

    // Um só teste: o estado é do processo e os testes do módulo rodam em paralelo.
    #[test]
    fn ritmo_e_pausa_por_429() {
        limpar_pausa_429();
        let inicio = Instant::now();
        for _ in 0..100 {
            esperar_vez(Duration::ZERO).unwrap();
        }
        assert!(
            inicio.elapsed() < Duration::from_millis(50),
            "ritmo zero não espera"
        );

        let ritmo = Duration::from_millis(40);
        let inicio = Instant::now();
        for _ in 0..4 {
            esperar_vez(ritmo).unwrap();
        }
        assert!(
            inicio.elapsed() >= ritmo * 3,
            "4 pedidos levam ao menos 3 intervalos"
        );

        assert!(matches!(
            pausar_por_429(Some(30)),
            ErroHub::Limite { segundos: 30 }
        ));
        assert!(matches!(
            esperar_vez(Duration::ZERO),
            Err(ErroHub::Limite { .. })
        ));
        assert!(matches!(
            pausar_por_429(Some(999_999)),
            ErroHub::Limite { segundos: 900 }
        ));
        limpar_pausa_429();
        esperar_vez(Duration::ZERO).unwrap();
    }
}
