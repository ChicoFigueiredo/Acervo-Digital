//! Modo Hub (ADR 0010): a IA vem do IA Hub, o gateway local de IA na Tailscale, em vez de um
//! Ollama/llama-server do próprio DAG.
//!
//! Dois transportes, ambos sem fallback para outro endpoint (se o Hub cair, a chamada falha e o
//! pipeline segue sem IA / com revisão humana, como já era):
//!
//! * **síncrono**: o backend OpenAI existente apontado para o LiteLLM (`/v1/chat/completions`,
//!   chave virtual `sk-...`), mais o cabeçalho `X-IA-Hub-Transbordo: proibir`;
//! * **jobs**: cada chamada de chat vira `POST /v1/jobs` no miolo (chave `ihk_...`), com
//!   `Idempotency-Key` determinística, espera por polling, resultado, `ack`. O id do job é gravado
//!   num [`RegistroJobsHub`] antes da espera, então um reinício retoma o job em vez de reenviar.
//!
//! Este crate **não escreve em disco**: o registro é um trait. A implementação persistente fica no
//! agente (Catálogo); aqui só há a de memória ([`RegistroEmMemoria`]), usada em testes e no
//! benchmark.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::cliente::recortar;
use crate::cliente::{
    Alvo, ClienteLlm, ConfigCliente, RespostaChat, agente_http, interpretar_openai,
};
use crate::erro::{ErroIa, Resultado, indica_falta_de_memoria};
use crate::modelo::{Backend, ModoTransporteHub, PerfilModelo};

/// Cabeçalho que proíbe o Transbordo para a nuvem (o texto dos livros não pode sair).
pub const CABECALHO_TRANSBORDO: &str = "X-IA-Hub-Transbordo";
/// Cabeçalho de resposta: onde rodou (`local` ou `nuvem:<provedor>`).
pub const CABECALHO_EXECUTADO_EM: &str = "x-ia-hub-executado-em";
/// Variável de ambiente padrão da chave virtual do LiteLLM (`sk-...`).
/// Domínio da tailnet quando o perfil não traz `dominio_tailnet`.
pub const DOMINIO_TAILNET_PADRAO: &str = "tailaf0880.ts.net";

pub const ENV_CHAVE_PADRAO: &str = "IA_HUB_CHAVE";
/// Variável de ambiente padrão da chave do miolo (`ihk_...`).
pub const ENV_CHAVE_JOBS_PADRAO: &str = "IA_HUB_CHAVE_JOBS";
/// Teto de números de tentativa (`-t<n>`) percorridos para uma mesma chamada.
const LIMITE_TENTATIVAS_CHAVE: u32 = 20;

fn agora_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

// ---------------------------------------------------------------------------------------------
// Registro de jobs
// ---------------------------------------------------------------------------------------------

/// Situação de um job no registro.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EstadoJobHub {
    /// Enviado; resultado ainda não recebido (retomável).
    Pendente,
    /// Resultado recebido e confirmado (`ack`).
    Concluido,
    /// `failed`, `expired`, `canceled` ou resultado perdido: esta chave não vale mais.
    Falhou,
}

/// Um job conhecido do Hub.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobHub {
    /// `Idempotency-Key` enviada (`dag-<hash>-t<n>`).
    pub chave: String,
    /// `job_...` devolvido pelo Hub.
    pub job_id: String,
    /// Id da Capacidade (`llm-rapido`).
    pub modelo: String,
    pub estado: EstadoJobHub,
    /// Segundos Unix.
    pub criado_em: i64,
    pub atualizado_em: i64,
}

impl JobHub {
    /// Registro novo, `Pendente`, com a hora de agora.
    #[must_use]
    pub fn novo(chave: &str, job_id: &str, modelo: &str) -> Self {
        let agora = agora_s();
        Self {
            chave: chave.to_owned(),
            job_id: job_id.to_owned(),
            modelo: modelo.to_owned(),
            estado: EstadoJobHub::Pendente,
            criado_em: agora,
            atualizado_em: agora,
        }
    }
}

/// Onde o cliente lembra os jobs enviados ao Hub, para retomar depois de um reinício. Os métodos
/// não devolvem erro de propósito: a chave de idempotência é determinística, então perder um
/// registro só custa uma consulta a mais (o Hub devolve o mesmo job para a mesma chave).
pub trait RegistroJobsHub: Send + Sync + fmt::Debug {
    fn buscar(&self, chave: &str) -> Option<JobHub>;
    /// Grava (ou troca) o job da chave.
    fn gravar(&self, job: JobHub);
    /// Marca como `Concluido`.
    fn concluir(&self, chave: &str);
    /// Marca como `Falhou` (a chave não será mais reaproveitada).
    fn falhar(&self, chave: &str);
    /// Esquece a chave.
    fn esquecer(&self, chave: &str);
    /// Os `Pendente`.
    fn pendentes(&self) -> Vec<JobHub>;
    /// Apaga `Concluido`/`Falhou` atualizados antes de `antes_de` (segundos Unix); devolve quantos.
    fn podar(&self, antes_de: i64) -> usize;
}

/// Registro em memória (testes, benchmark): não sobrevive ao processo.
#[derive(Debug, Default)]
pub struct RegistroEmMemoria {
    jobs: Mutex<BTreeMap<String, JobHub>>,
}

impl RegistroEmMemoria {
    #[must_use]
    pub fn novo() -> Self {
        Self::default()
    }

    /// Todos os jobs (para conferência nos testes).
    #[must_use]
    pub fn todos(&self) -> Vec<JobHub> {
        self.travar().values().cloned().collect()
    }

    fn travar(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, JobHub>> {
        self.jobs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn marcar(&self, chave: &str, estado: EstadoJobHub) {
        if let Some(j) = self.travar().get_mut(chave) {
            j.estado = estado;
            j.atualizado_em = agora_s();
        }
    }
}

impl RegistroJobsHub for RegistroEmMemoria {
    fn buscar(&self, chave: &str) -> Option<JobHub> {
        self.travar().get(chave).cloned()
    }
    fn gravar(&self, job: JobHub) {
        self.travar().insert(job.chave.clone(), job);
    }
    fn concluir(&self, chave: &str) {
        self.marcar(chave, EstadoJobHub::Concluido);
    }
    fn falhar(&self, chave: &str) {
        self.marcar(chave, EstadoJobHub::Falhou);
    }
    fn esquecer(&self, chave: &str) {
        self.travar().remove(chave);
    }
    fn pendentes(&self) -> Vec<JobHub> {
        self.travar()
            .values()
            .filter(|j| j.estado == EstadoJobHub::Pendente)
            .cloned()
            .collect()
    }
    fn podar(&self, antes_de: i64) -> usize {
        let mut g = self.travar();
        let n = g.len();
        g.retain(|_, j| j.estado == EstadoJobHub::Pendente || j.atualizado_em >= antes_de);
        n - g.len()
    }
}

// ---------------------------------------------------------------------------------------------
// Configuração do cliente em modo Hub
// ---------------------------------------------------------------------------------------------

/// Transporte por jobs (miolo do Hub).
#[derive(Clone)]
pub struct ConfigJobs {
    /// Miolo: `http://cerebro.../` (porta 8010), com ou sem `/v1`.
    pub url: String,
    /// Chave `ihk_...`. Nunca aparece em `Debug`, log ou erro.
    pub chave: Option<String>,
    pub registro: Arc<dyn RegistroJobsHub>,
    /// Quantas vezes, no máximo, uma chamada vira um job novo (`-t1`, `-t2`...) depois de
    /// `expired`/`canceled`/`idempotency_key_reuse`.
    pub tentativas: u32,
    pub intervalo_inicial: Duration,
    pub intervalo_max: Duration,
    /// Teto total esperando o job (fila + execução) por chamada. Estourou: `Timeout`, e o job
    /// continua `Pendente` no registro para ser retomado.
    pub espera_maxima: Duration,
    /// Tempo de cada requisição curta (envio, status, resultado, ack).
    pub timeout_http: Duration,
    /// `batch` (cede a vez às conversas) ou `interactive`.
    pub prioridade: String,
    /// Vai no corpo do job; fica fixo para a mesma chamada gerar o mesmo corpo (idempotência).
    pub metadata: BTreeMap<String, String>,
    /// Jobs terminados há mais que isto são podados na reconciliação.
    pub retencao: Duration,
}

impl ConfigJobs {
    /// Padrões: 3 tentativas, polling de 0,5 s a 10 s, espera de até 30 min.
    #[must_use]
    pub fn nova(url: &str, chave: Option<String>, registro: Arc<dyn RegistroJobsHub>) -> Self {
        Self {
            url: url.to_owned(),
            chave,
            registro,
            tentativas: 3,
            intervalo_inicial: Duration::from_millis(500),
            intervalo_max: Duration::from_secs(10),
            espera_maxima: Duration::from_secs(1800),
            timeout_http: Duration::from_secs(30),
            prioridade: "batch".into(),
            metadata: BTreeMap::from([("origem".to_owned(), "dag-biblio-ia".to_owned())]),
            retencao: Duration::from_secs(7 * 24 * 3600),
        }
    }
}

impl fmt::Debug for ConfigJobs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfigJobs")
            .field("url", &self.url)
            .field("chave", &self.chave.as_ref().map(|_| "***"))
            .field("tentativas", &self.tentativas)
            .field("espera_maxima", &self.espera_maxima)
            .field("prioridade", &self.prioridade)
            .finish_non_exhaustive()
    }
}

/// O que torna um [`ConfigCliente`] "modo Hub".
#[derive(Debug, Clone)]
pub struct ConfigHubCliente {
    /// Valor de `X-IA-Hub-Transbordo` (`proibir`: o texto dos livros não vai à nuvem).
    pub transbordo: String,
    /// `Some` = chat por jobs; `None` = chat síncrono no LiteLLM.
    pub jobs: Option<ConfigJobs>,
}

impl ConfigHubCliente {
    /// Síncrono, com Transbordo proibido.
    #[must_use]
    pub fn sincrono() -> Self {
        Self {
            transbordo: "proibir".into(),
            jobs: None,
        }
    }
}

/// Destino das requisições de jobs (agente HTTP curto, miolo e chave).
#[derive(Debug)]
pub(crate) struct AlvoJobs {
    base: String,
    agente: ureq::Agent,
    chave: Option<String>,
}

impl AlvoJobs {
    pub(crate) fn novo(base: String, j: &ConfigJobs, timeout_conexao: Duration) -> Self {
        Self {
            agente: agente_http(timeout_conexao, j.timeout_http),
            chave: j.chave.clone(),
            base,
        }
    }

    pub(crate) fn alvo(&self) -> Alvo<'_> {
        Alvo {
            agente: &self.agente,
            base: &self.base,
            chave: self.chave.as_deref(),
        }
    }
}

/// Monta o [`ConfigCliente`] de um perfil em modo Hub a partir de `base` (timeouts, tentativas) e
/// das variáveis de ambiente (`env`) com as chaves. Perfil sem `hub` volta como `base`, intacto.
///
/// Libera só a própria tailnet (`tailnet`, domínio do perfil ou o padrão), liga o cabeçalho de Transbordo e, no modo `jobs`,
/// exige `url_jobs` e a chave do miolo (a do LiteLLM não é necessária). `registro` é o registro
/// de jobs (padrão: memória).
///
/// # Errors
/// `Configuracao` se faltar a chave (o texto cita só o **nome** da variável) ou a `url_jobs`.
pub fn config_cliente_do_perfil(
    perfil: &PerfilModelo,
    base: &ConfigCliente,
    env: &dyn Fn(&str) -> Option<String>,
    registro: Option<Arc<dyn RegistroJobsHub>>,
) -> Resultado<ConfigCliente> {
    let Some(h) = &perfil.hub else {
        return Ok(base.clone());
    };
    let ler = |nome: &str| {
        env(nome)
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let nome_chave = h.chave_env.as_deref().unwrap_or(ENV_CHAVE_PADRAO);
    let nome_chave_jobs = h.chave_jobs_env.as_deref().unwrap_or(ENV_CHAVE_JOBS_PADRAO);
    let mut cfg = base.clone();
    cfg.tailnet = Some(
        h.dominio_tailnet
            .clone()
            .unwrap_or_else(|| DOMINIO_TAILNET_PADRAO.to_owned()),
    );
    cfg.chave_api = ler(nome_chave);
    let mut hub = ConfigHubCliente::sincrono();
    match h.modo {
        ModoTransporteHub::Sincrono => {
            if cfg.chave_api.is_none() {
                return Err(ErroIa::Configuracao(format!(
                    "chave do IA Hub ausente: defina a variável de ambiente {nome_chave} (chave virtual do LiteLLM) no ambiente do agente"
                )));
            }
        }
        ModoTransporteHub::Jobs => {
            let url = h.url_jobs.as_deref().ok_or_else(|| {
                ErroIa::Configuracao(
                    "modo jobs do IA Hub sem `url_jobs` (miolo, porta 8010)".into(),
                )
            })?;
            let chave = ler(nome_chave_jobs).ok_or_else(|| {
                ErroIa::Configuracao(format!(
                    "chave do miolo do IA Hub ausente: defina a variável de ambiente {nome_chave_jobs} (chave `ihk_...`) no ambiente do agente"
                ))
            })?;
            let reg = registro.unwrap_or_else(|| Arc::new(RegistroEmMemoria::novo()));
            let mut j = ConfigJobs::nova(url, Some(chave), reg);
            if let Some(s) = h.espera_jobs_s {
                j.espera_maxima = Duration::from_secs(s.max(1));
            }
            hub.jobs = Some(j);
        }
    }
    cfg.hub = Some(Box::new(hub));
    Ok(cfg)
}

// ---------------------------------------------------------------------------------------------
// Chave de idempotência
// ---------------------------------------------------------------------------------------------

/// JSON canônico: chaves de objeto em ordem, sem espaços. Mesmo conteúdo, mesmos bytes.
fn canonico(v: &Value, out: &mut String) {
    match v {
        Value::Object(m) => {
            let mut chaves: Vec<&String> = m.keys().collect();
            chaves.sort();
            out.push('{');
            for (i, k) in chaves.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(k.clone()).to_string());
                out.push(':');
                canonico(&m[k], out);
            }
            out.push('}');
        }
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonico(x, out);
            }
            out.push(']');
        }
        outro => out.push_str(&outro.to_string()),
    }
}

/// Base da chave de idempotência: `dag-` + BLAKE3(modelo + corpo canônico)[..32 hex]. O sufixo
/// `-t<tentativa>` é acrescentado por quem envia.
#[must_use]
pub fn base_da_chave(modelo: &str, input: &Value) -> String {
    let mut c = String::new();
    canonico(input, &mut c);
    let h = blake3::hash(format!("{modelo}\n{c}").as_bytes()).to_hex();
    format!("dag-{}", &h.as_str()[..32])
}

// ---------------------------------------------------------------------------------------------
// Transporte por jobs
// ---------------------------------------------------------------------------------------------

/// Como terminou uma tentativa (uma chave).
enum Fim {
    Resposta(Box<RespostaChat>),
    /// Esta chave não serve (expirou, cancelaram, chave reutilizada): tentar `-t<n+1>`.
    Refazer(String),
}

/// Resumo da reconciliação depois de um reinício.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelatorioReconciliacao {
    /// Jobs pendentes que o registro tinha.
    pub pendentes: usize,
    /// Terminaram com sucesso no Hub: o resultado é buscado (sem GPU) quando o item voltar.
    pub prontos: usize,
    /// Ainda na fila ou rodando no Hub.
    pub em_andamento: usize,
    /// Sumidos, expirados, cancelados ou falhos: esquecidos.
    pub esquecidos: usize,
    /// Registros terminados antigos apagados.
    pub podados: usize,
    /// Hub inalcançável etc. (o job continua no registro).
    pub erros: Vec<String>,
}

impl RelatorioReconciliacao {
    /// Uma linha para o log.
    #[must_use]
    pub fn resumo(&self) -> String {
        let mut s = format!(
            "IA Hub: {} job(s) pendente(s) no registro: {} pronto(s), {} em andamento, {} esquecido(s), {} registro(s) antigo(s) podado(s)",
            self.pendentes, self.prontos, self.em_andamento, self.esquecidos, self.podados
        );
        if !self.erros.is_empty() {
            s.push_str(&format!(
                "; {} erro(s): {}",
                self.erros.len(),
                self.erros[0]
            ));
        }
        s
    }
}

impl ClienteLlm {
    fn jobs_cfg(&self) -> Option<&ConfigJobs> {
        self.cfg.hub.as_ref().and_then(|h| h.jobs.as_ref())
    }

    /// Chat por job: ver o módulo. `corpo` é o corpo de chat OpenAI completo (com `model`).
    pub(crate) fn chat_por_job(&self, corpo: &Value) -> Resultado<RespostaChat> {
        let (Some(alvo), Some(jc)) = (&self.jobs, self.jobs_cfg()) else {
            return Err(ErroIa::Configuracao(
                "transporte por jobs não configurado".into(),
            ));
        };
        if self.perfil().backend != Backend::OpenAi {
            return Err(ErroIa::Configuracao(
                "o IA Hub fala o protocolo OpenAI (backend open_ai)".into(),
            ));
        }
        let modelo = self.perfil().nome.clone();
        let mut input = corpo.clone();
        if let Some(o) = input.as_object_mut() {
            o.remove("model");
        }
        let base = base_da_chave(&modelo, &input);
        let inicio = Instant::now();
        let limite = inicio + jc.espera_maxima;
        let mut novas = 0_u32;
        let mut motivo = String::from("nenhuma tentativa");
        for t in 1..=LIMITE_TENTATIVAS_CHAVE {
            let chave = format!("{base}-t{t}");
            // Uma chave que já falhou não é reenviada: o Hub devolveria o mesmo job falho.
            if jc
                .registro
                .buscar(&chave)
                .is_some_and(|j| j.estado == EstadoJobHub::Falhou)
            {
                continue;
            }
            if novas >= jc.tentativas.max(1) {
                break;
            }
            novas += 1;
            match self.executar_job(alvo, jc, &chave, &modelo, &input, limite)? {
                Fim::Resposta(mut r) => {
                    r.tempo = inicio.elapsed();
                    return Ok(*r);
                }
                Fim::Refazer(m) => motivo = m,
            }
        }
        Err(ErroIa::Hub(format!(
            "o job não terminou depois de {novas} tentativa(s): {motivo}"
        )))
    }

    fn executar_job(
        &self,
        alvo: &AlvoJobs,
        jc: &ConfigJobs,
        chave: &str,
        modelo: &str,
        input: &Value,
        limite: Instant,
    ) -> Resultado<Fim> {
        let reg = &jc.registro;
        let mut job_id = match reg.buscar(chave) {
            Some(j) if j.estado == EstadoJobHub::Concluido => {
                // Resultado já recebido antes (item reprocessado): busca de novo, sem GPU.
                return Ok(match self.resultado_do_job(alvo, &j.job_id) {
                    Ok(mut r) => {
                        r.job_id = Some(j.job_id);
                        Fim::Resposta(Box::new(r))
                    }
                    Err(e) if e.e_transitorio() => return Err(e),
                    Err(e) => {
                        reg.falhar(chave);
                        Fim::Refazer(format!("resultado do job {} indisponível: {e}", j.job_id))
                    }
                });
            }
            Some(j) => j.job_id, // pendente: retoma
            None => match self.enviar_job(alvo, jc, chave, modelo, input, limite)? {
                Ok(id) => id,
                Err(refazer) => return Ok(Fim::Refazer(refazer)),
            },
        };
        let mut intervalo = jc.intervalo_inicial;
        loop {
            let st = match self.status_do_job(alvo, &job_id) {
                Ok(s) => s,
                Err(ErroIa::Http { status: 404, .. }) => {
                    // O Hub não conhece mais o job: esquece e reenvia com a mesma chave.
                    reg.esquecer(chave);
                    match self.enviar_job(alvo, jc, chave, modelo, input, limite)? {
                        Ok(id) => {
                            job_id = id;
                            continue;
                        }
                        Err(refazer) => return Ok(Fim::Refazer(refazer)),
                    }
                }
                Err(e) => return Err(e),
            };
            match st["status"].as_str().unwrap_or("") {
                "succeeded" => match self.resultado_do_job(alvo, &job_id) {
                    Ok(mut r) => {
                        r.job_id = Some(job_id.clone());
                        if r.executado_em.is_none() {
                            r.executado_em = st["executed_on"].as_str().map(str::to_owned);
                        }
                        // O recebimento é confirmado, mas um `ack` perdido não perde o resultado.
                        let _ = self.http_com_retries_em(
                            &alvo.alvo(),
                            &format!("/v1/jobs/{job_id}/ack"),
                            Some(""),
                            &[],
                        );
                        reg.concluir(chave);
                        return Ok(Fim::Resposta(Box::new(r)));
                    }
                    // Corrida: o status já diz `succeeded`, mas o resultado ainda não saiu.
                    Err(ErroIa::Http { status: 409, .. }) => {}
                    Err(e) => return Err(e),
                },
                "failed" => {
                    reg.falhar(chave);
                    let msg = st
                        .pointer("/error/message")
                        .and_then(Value::as_str)
                        .unwrap_or("sem detalhe");
                    return Err(if indica_falta_de_memoria(msg) {
                        ErroIa::MemoriaInsuficiente(recortar(msg, 300))
                    } else {
                        ErroIa::Hub(format!("o job {job_id} falhou: {}", recortar(msg, 300)))
                    });
                }
                s @ ("expired" | "canceled") => {
                    reg.falhar(chave);
                    return Ok(Fim::Refazer(format!("o job {job_id} está `{s}`")));
                }
                _ => {} // queued, running
            }
            let agora = Instant::now();
            if agora >= limite {
                // O job segue `Pendente` no registro: a próxima chamada o retoma.
                return Err(ErroIa::Timeout(jc.espera_maxima));
            }
            std::thread::sleep(intervalo.min(limite - agora));
            intervalo = intervalo
                .saturating_mul(3)
                .checked_div(2)
                .unwrap_or(intervalo)
                .min(jc.intervalo_max);
        }
    }

    /// `POST /v1/jobs`. `Ok(Ok(id))` = enviado e gravado no registro; `Ok(Err(motivo))` = chave
    /// inutilizável (409), tentar a seguinte. 429 (fila cheia) e falhas transitórias esperam e
    /// repetem até o fim do prazo.
    fn enviar_job(
        &self,
        alvo: &AlvoJobs,
        jc: &ConfigJobs,
        chave: &str,
        modelo: &str,
        input: &Value,
        limite: Instant,
    ) -> Resultado<Result<String, String>> {
        let corpo = json!({
            "model": modelo,
            "input": input,
            "priority": jc.prioridade,
            "metadata": jc.metadata,
        })
        .to_string();
        let mut intervalo = jc.intervalo_inicial;
        loop {
            match self.http_com_retries_em(
                &alvo.alvo(),
                "/v1/jobs",
                Some(&corpo),
                &[("Idempotency-Key", chave)],
            ) {
                Ok(r) => {
                    let v: Value = serde_json::from_str(&r.corpo)
                        .map_err(|e| ErroIa::RespostaInvalida(format!("job: JSON: {e}")))?;
                    let id = v["id"]
                        .as_str()
                        .ok_or_else(|| ErroIa::RespostaInvalida("job sem `id`".into()))?
                        .to_owned();
                    // Antes de esperar: se o processo morrer agora, o job é retomado.
                    jc.registro.gravar(JobHub::novo(chave, &id, modelo));
                    return Ok(Ok(id));
                }
                Err(ErroIa::Http { status: 409, corpo })
                    if corpo.contains("idempotency_key_reuse") =>
                {
                    return Ok(Err(format!(
                        "a chave `{chave}` já foi usada com outro corpo (idempotency_key_reuse)"
                    )));
                }
                Err(ErroIa::Http { status: 429, corpo }) => {
                    let agora = Instant::now();
                    if agora >= limite {
                        return Err(ErroIa::Hub(format!(
                            "a fila do Hub continuou cheia até o fim da espera (429): {}",
                            recortar(&corpo, 200)
                        )));
                    }
                    std::thread::sleep(intervalo.min(limite - agora));
                    intervalo = intervalo.saturating_mul(2).min(jc.intervalo_max);
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn status_do_job(&self, alvo: &AlvoJobs, id: &str) -> Resultado<Value> {
        let r = self.http_com_retries_em(&alvo.alvo(), &format!("/v1/jobs/{id}"), None, &[])?;
        serde_json::from_str(&r.corpo)
            .map_err(|e| ErroIa::RespostaInvalida(format!("status do job: JSON: {e}")))
    }

    fn resultado_do_job(&self, alvo: &AlvoJobs, id: &str) -> Resultado<RespostaChat> {
        let r =
            self.http_com_retries_em(&alvo.alvo(), &format!("/v1/jobs/{id}/result"), None, &[])?;
        let v: Value = serde_json::from_str(&r.corpo)
            .map_err(|e| ErroIa::RespostaInvalida(format!("resultado do job: JSON: {e}")))?;
        let mut resp = interpretar_openai(&v)?;
        resp.executado_em = r.executado_em;
        Ok(resp)
    }

    /// Reconcilia o registro com o Hub (chamar ao montar a IA, depois de um reinício): consulta
    /// cada job pendente; prontos e em andamento ficam (a chave idempotente bate quando o item
    /// voltar); sumidos, expirados, cancelados e falhos são esquecidos; terminados antigos são
    /// podados. `None` fora do modo jobs. Nunca falha: erros vão no relatório.
    #[must_use]
    pub fn reconciliar_hub(&self) -> Option<RelatorioReconciliacao> {
        let (alvo, jc) = (self.jobs.as_ref()?, self.jobs_cfg()?);
        let mut rel = RelatorioReconciliacao::default();
        for j in jc.registro.pendentes() {
            rel.pendentes += 1;
            match self.status_do_job(alvo, &j.job_id) {
                Ok(st) => match st["status"].as_str().unwrap_or("") {
                    "succeeded" => rel.prontos += 1,
                    "queued" | "running" => rel.em_andamento += 1,
                    _ => {
                        jc.registro.falhar(&j.chave);
                        rel.esquecidos += 1;
                    }
                },
                Err(ErroIa::Http { status: 404, .. }) => {
                    jc.registro.esquecer(&j.chave);
                    rel.esquecidos += 1;
                }
                Err(e) => rel.erros.push(format!("{}: {e}", j.job_id)),
            }
        }
        let corte =
            agora_s().saturating_sub(i64::try_from(jc.retencao.as_secs()).unwrap_or(i64::MAX));
        rel.podados = jc.registro.podar(corte);
        Some(rel)
    }

    /// Pede ao Hub o cancelamento dos jobs pendentes do registro (fila do DAG cancelada). Devolve
    /// quantos pedidos foram aceitos. Um job que já rodava termina no próximo ponto seguro.
    pub fn cancelar_pendentes_hub(&self) -> usize {
        let (Some(alvo), Some(jc)) = (self.jobs.as_ref(), self.jobs_cfg()) else {
            return 0;
        };
        let mut n = 0;
        for j in jc.registro.pendentes() {
            let ok = self
                .http_com_retries_em(
                    &alvo.alvo(),
                    &format!("/v1/jobs/{}/cancel", j.job_id),
                    Some(""),
                    &[],
                )
                .is_ok();
            if ok {
                jc.registro.falhar(&j.chave);
                n += 1;
            }
        }
        n
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn chave_e_deterministica_e_independe_da_ordem_dos_campos() {
        let a =
            json!({"messages": [{"role": "user", "content": "oi"}], "seed": 42, "temperature": 0});
        let b =
            json!({"temperature": 0, "seed": 42, "messages": [{"content": "oi", "role": "user"}]});
        assert_eq!(
            base_da_chave("llm-rapido", &a),
            base_da_chave("llm-rapido", &b)
        );
        assert_ne!(
            base_da_chave("llm-rapido", &a),
            base_da_chave("llm-forte", &a)
        );
        let k = base_da_chave("llm-rapido", &a);
        assert!(k.starts_with("dag-"));
        assert_eq!(k.len(), 4 + 32);
        let c = json!({"messages": [{"role": "user", "content": "tchau"}]});
        assert_ne!(
            base_da_chave("llm-rapido", &a),
            base_da_chave("llm-rapido", &c)
        );
    }

    #[test]
    fn registro_em_memoria_guarda_conclui_e_poda() {
        let r = RegistroEmMemoria::novo();
        r.gravar(JobHub::novo("k1", "job_1", "m"));
        r.gravar(JobHub::novo("k2", "job_2", "m"));
        assert_eq!(r.pendentes().len(), 2);
        r.concluir("k1");
        assert_eq!(r.buscar("k1").unwrap().estado, EstadoJobHub::Concluido);
        assert_eq!(r.pendentes().len(), 1);
        r.falhar("k2");
        assert!(r.pendentes().is_empty());
        assert_eq!(r.podar(0), 0, "nada é mais antigo que a época");
        assert_eq!(r.podar(agora_s() + 10), 2);
        assert!(r.buscar("k1").is_none());
    }

    #[test]
    fn debug_nao_vaza_chaves() {
        let reg: Arc<dyn RegistroJobsHub> = Arc::new(RegistroEmMemoria::novo());
        let j = ConfigJobs::nova("http://100.82.105.82:8010", Some("ihk_segredo".into()), reg);
        let c = ConfigCliente {
            chave_api: Some("sk-segredo".into()),
            hub: Some(Box::new(ConfigHubCliente {
                transbordo: "proibir".into(),
                jobs: Some(j),
            })),
            ..ConfigCliente::default()
        };
        let d = format!("{c:?}");
        assert!(!d.contains("segredo"), "{d}");
    }
}
