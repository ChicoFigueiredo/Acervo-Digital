//! Cliente HTTP síncrono para servidores de IA locais.
//!
//! Dois protocolos: OpenAI-compatível (`llama-server`, Ollama `/v1`) e API nativa do Ollama
//! (`/api/chat`). Temperatura 0, seed fixa, timeout, retries limitados e limite de tamanho da
//! resposta. Só HTTP puro em loopback: o texto dos livros nunca sai da máquina por acidente. A
//! única exceção é o modo Hub (ADR 0010): com `tailnet`, aceita também o IP da Tailscale
//! (100.64.0.0/10) e nomes da tailnet configurada, nunca outro endereço.
//!
//! Por que `ureq` (sem TLS)? É Rust puro, pequeno, síncrono (o agente já usa threads) e maduro;
//! com `default-features = false` não puxa rustls/ring/gzip. Não há TLS porque o servidor é local.

use std::fmt;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::erro::{ErroIa, Resultado, indica_falta_de_memoria};
use crate::hub::ConfigHubCliente;
use crate::modelo::{Backend, ModoSaida, PerfilModelo, quantizacao_do_nome};

/// Parâmetros de transporte.
#[derive(Clone)]
pub struct ConfigCliente {
    /// Tempo total por tentativa.
    pub timeout: Duration,
    pub timeout_conexao: Duration,
    /// Total de tentativas (1 = sem retry).
    pub tentativas: u32,
    /// Espera inicial entre tentativas (dobra a cada uma).
    pub espera_inicial: Duration,
    /// Máximo de bytes aceitos na resposta.
    pub limite_resposta: usize,
    /// Permite endpoint fora do loopback (o conteúdo dos livros sairia da máquina).
    pub permitir_nao_local: bool,
    /// Permite endpoint na **própria** tailnet, e só nela: `Some(domínio)` (por exemplo
    /// `tailaf0880.ts.net`) aceita IP em 100.64.0.0/10 e nomes `<máquina>.<domínio>`; `None` não
    /// libera nada. Nomes `*.ts.net` de outras tailnets podem ser públicos (Funnel) e são
    /// recusados. Não afrouxa o resto: qualquer outro endereço fora do loopback continua
    /// recusado. Só o modo Hub liga isto (ver [`crate::hub::config_cliente_do_perfil`]).
    pub tailnet: Option<String>,
    pub chave_api: Option<String>,
    /// Modo Hub: cabeçalho de Transbordo em toda chamada e, opcionalmente, transporte por jobs.
    pub hub: Option<Box<ConfigHubCliente>>,
}

// `Debug` à mão: a chave nunca aparece em `{:?}`, em log nem em erro.
impl fmt::Debug for ConfigCliente {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfigCliente")
            .field("timeout", &self.timeout)
            .field("timeout_conexao", &self.timeout_conexao)
            .field("tentativas", &self.tentativas)
            .field("espera_inicial", &self.espera_inicial)
            .field("limite_resposta", &self.limite_resposta)
            .field("permitir_nao_local", &self.permitir_nao_local)
            .field("tailnet", &self.tailnet)
            .field("chave_api", &self.chave_api.as_ref().map(|_| "***"))
            .field("hub", &self.hub)
            .finish()
    }
}

impl Default for ConfigCliente {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(300),
            timeout_conexao: Duration::from_secs(5),
            tentativas: 3,
            espera_inicial: Duration::from_millis(500),
            limite_resposta: 4 * 1024 * 1024,
            permitir_nao_local: false,
            tailnet: None,
            chave_api: None,
            hub: None,
        }
    }
}

/// Uma mensagem de chat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mensagem {
    pub papel: &'static str,
    pub conteudo: String,
}

impl Mensagem {
    #[must_use]
    pub fn sistema(c: impl Into<String>) -> Self {
        Self {
            papel: "system",
            conteudo: c.into(),
        }
    }
    #[must_use]
    pub fn usuario(c: impl Into<String>) -> Self {
        Self {
            papel: "user",
            conteudo: c.into(),
        }
    }
}

/// Métricas normalizadas dos dois protocolos.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Metricas {
    pub tokens_entrada: Option<u64>,
    pub tokens_saida: Option<u64>,
    pub ms_prompt: Option<f64>,
    pub ms_geracao: Option<f64>,
    pub tokens_por_segundo: Option<f64>,
}

/// Resposta de um chat.
#[derive(Debug, Clone)]
pub struct RespostaChat {
    pub conteudo: String,
    /// O modelo parou por limite de tokens.
    pub truncada: bool,
    pub metricas: Metricas,
    /// Tempo de parede da chamada bem-sucedida.
    pub tempo: Duration,
    pub modelo_reportado: Option<String>,
    /// Modo Hub: onde rodou (`X-IA-Hub-Executado-Em` ou `executed_on` do job: `local`, `nuvem:...`).
    pub executado_em: Option<String>,
    /// Modo Hub/jobs: id do job no Hub.
    pub job_id: Option<String>,
}

/// O que o servidor diz sobre si e o modelo (B-23).
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct InfoServidor {
    pub modelo_id: Option<String>,
    pub caminho_modelo: Option<String>,
    pub quantizacao: Option<String>,
    pub n_ctx: Option<u64>,
    pub n_ctx_treino: Option<u64>,
    pub parametros: Option<String>,
    pub multimodal: Option<bool>,
    pub versao_servidor: Option<String>,
    /// Ollama `/api/ps`: bytes do modelo na VRAM.
    pub vram_modelo_bytes: Option<u64>,
    pub avisos: Vec<String>,
    /// Modo Hub: onde a chamada rodou (`local`, `nuvem:...`); preenchido pelo classificador.
    #[serde(default)]
    pub executado_em: Option<String>,
    /// Modo Hub: `model` devolvido na resposta (pode diferir do id da Capacidade).
    #[serde(default)]
    pub modelo_reportado: Option<String>,
    /// Modo Hub/jobs: id do job (rastreio no Hub).
    #[serde(default)]
    pub job_id: Option<String>,
}

/// Resposta HTTP crua de uma tentativa.
#[derive(Debug, Clone)]
pub(crate) struct RespostaHttp {
    pub status: u16,
    pub corpo: String,
    /// `X-IA-Hub-Executado-Em`, se vier.
    pub executado_em: Option<String>,
}

/// Para onde e com qual chave uma requisição vai (o chat síncrono e o miolo têm chaves e portas
/// diferentes).
pub(crate) struct Alvo<'a> {
    pub agente: &'a ureq::Agent,
    pub base: &'a str,
    pub chave: Option<&'a str>,
}

impl<'a> Alvo<'a> {
    fn sincrono(c: &'a ClienteLlm) -> Self {
        Self {
            agente: &c.agente,
            base: &c.base,
            chave: c.cfg.chave_api.as_deref(),
        }
    }
}

/// Cliente de um modelo (um endpoint + um perfil).
#[derive(Debug)]
pub struct ClienteLlm {
    perfil: PerfilModelo,
    pub(crate) cfg: ConfigCliente,
    base: String,
    agente: ureq::Agent,
    /// Miolo do Hub (porta 8010), só no transporte por jobs.
    pub(crate) jobs: Option<Box<crate::hub::AlvoJobs>>,
}

fn base_do_endpoint(endpoint: &str) -> Resultado<String> {
    let mut e = endpoint.trim().trim_end_matches('/').to_owned();
    if e.starts_with("https://") {
        return Err(ErroIa::Endpoint(
            "https não é suportado (sem TLS: o servidor deve ser local, em http://127.0.0.1)"
                .into(),
        ));
    }
    if !e.starts_with("http://") {
        return Err(ErroIa::Endpoint(format!(
            "esperado http://host:porta, veio `{endpoint}`"
        )));
    }
    for sufixo in ["/chat/completions", "/api/chat", "/v1", "/api"] {
        if let Some(s) = e.strip_suffix(sufixo) {
            e = s.trim_end_matches('/').to_owned();
        }
    }
    Ok(e)
}

/// Extrai o host de `http://host[:porta][/caminho]` com análise estrita da autoridade: recusa
/// `usuario@host` (o host real seria o que vem depois do `@`), barra invertida, espaços e
/// controles, e portas inválidas. Devolve o host sem colchetes (IPv6) e sem porta.
fn host_do_endpoint(url: &str) -> Option<&str> {
    let url = url.trim();
    let resto = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))?;
    let autoridade = resto.split(['/', '?', '#']).next().unwrap_or("");
    if autoridade.is_empty()
        || autoridade
            .chars()
            .any(|c| c == '@' || c == '\\' || c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let (host, porta) = if let Some(v6) = autoridade.strip_prefix('[') {
        let (h, r) = v6.split_once(']')?;
        (
            h,
            r.strip_prefix(':')
                .or(if r.is_empty() { Some("") } else { None }),
        )
    } else {
        match autoridade.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (autoridade, Some("")),
        }
    };
    match porta {
        Some(p) if p.is_empty() || (p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit())) => {}
        _ => return None,
    }
    Some(host)
}

/// O endpoint (`http://host[:porta][/caminho]`) é, de fato, a própria máquina? Só `localhost` e
/// IPs de loopback (v4 e v6) passam; nomes que só começam com `127.` ou `localhost`
/// (`127.evil.com`, `localhost.evil`) e `usuario@host` não.
#[must_use]
pub fn endpoint_e_loopback(url: &str) -> bool {
    let Some(host) = host_do_endpoint(url) else {
        return false;
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

/// O endpoint está na **própria** tailnet? Aceita IPv4 em 100.64.0.0/10 (CGNAT, onde a Tailscale
/// numera os aparelhos; sempre da própria tailnet) e nome `<máquina>.<dominio>` (MagicDNS), com
/// `dominio` o da tailnet configurada (por exemplo `tailaf0880.ts.net`); `None` recusa nomes.
/// Outras tailnets (`outro.tail1234.ts.net`) podem ser públicas (Funnel) e não passam. Mesma
/// análise estrita da autoridade que [`endpoint_e_loopback`]: `usuario@host`,
/// `<dominio>.evil.com`, `x<dominio>`, o domínio sozinho, `100.63.x.x`, `100.128.x.x` e IPv6 não
/// passam.
#[must_use]
pub fn endpoint_e_tailnet(url: &str, dominio: Option<&str>) -> bool {
    let Some(host) = host_do_endpoint(url) else {
        return false;
    };
    if let Ok(ip) = host.parse::<std::net::Ipv4Addr>() {
        let o = ip.octets();
        return o[0] == 100 && (64..=127).contains(&o[1]);
    }
    let Some(dominio) = dominio
        .map(|d| d.trim().trim_matches('.').to_ascii_lowercase())
        .filter(|d| !d.is_empty())
    else {
        return false;
    };
    let h = host.to_ascii_lowercase();
    let Some(prefixo) = h
        .strip_suffix(dominio.as_str())
        .and_then(|p| p.strip_suffix('.'))
    else {
        return false;
    };
    !prefixo.is_empty()
        && prefixo.split('.').all(|rotulo| {
            !rotulo.is_empty()
                && rotulo.len() <= 63
                && !rotulo.starts_with('-')
                && !rotulo.ends_with('-')
                && rotulo
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}

fn e_loopback(base: &str) -> bool {
    endpoint_e_loopback(base)
}

/// Política de destino: loopback; ou a própria tailnet com `tailnet`; ou qualquer um com
/// `permitir_nao_local` (o texto dos livros sairia da máquina: só por decisão explícita).
fn validar_destino(base: &str, cfg: &ConfigCliente) -> Resultado<()> {
    if cfg.permitir_nao_local
        || e_loopback(base)
        || (cfg.tailnet.is_some() && endpoint_e_tailnet(base, cfg.tailnet.as_deref()))
    {
        return Ok(());
    }
    let onde = match &cfg.tailnet {
        Some(d) => format!("nem da sua tailnet (100.64.0.0/10 ou *.{d})"),
        None => "e a rede da Tailscale não foi liberada".to_owned(),
    };
    Err(ErroIa::Endpoint(format!(
        "`{base}` não é local ({onde}); o conteúdo dos livros não pode sair da máquina sem permissão explícita"
    )))
}

/// Agente HTTP: sem redirecionamento (um 30x não pode levar o texto dos livros para outro host).
pub(crate) fn agente_http(timeout_conexao: Duration, timeout: Duration) -> ureq::Agent {
    let config = ureq::config::Config::builder()
        .timeout_global(Some(timeout))
        .timeout_connect(Some(timeout_conexao))
        .max_redirects(0)
        .http_status_as_error(false)
        .build();
    ureq::Agent::new_with_config(config)
}

impl ClienteLlm {
    /// Cria o cliente a partir de um perfil.
    ///
    /// # Errors
    /// `Endpoint` se o endpoint não for `http://` ou não for loopback (sem `permitir_nao_local`;
    /// com `tailnet`, o IP/nome da própria tailnet também passa). O mesmo vale para a URL do
    /// miolo no transporte por jobs.
    pub fn novo(perfil: PerfilModelo, cfg: ConfigCliente) -> Resultado<Self> {
        let base = base_do_endpoint(&perfil.endpoint)?;
        validar_destino(&base, &cfg)?;
        if cfg.hub.is_some() && perfil.backend != Backend::OpenAi {
            return Err(ErroIa::Configuracao(
                "o IA Hub fala o protocolo OpenAI: use backend `open_ai` no perfil".into(),
            ));
        }
        let jobs = match cfg.hub.as_ref().and_then(|h| h.jobs.as_ref()) {
            Some(j) => {
                let base_jobs = base_do_endpoint(&j.url)?;
                validar_destino(&base_jobs, &cfg)?;
                Some(Box::new(crate::hub::AlvoJobs::novo(
                    base_jobs,
                    j,
                    cfg.timeout_conexao,
                )))
            }
            None => None,
        };
        Ok(Self {
            perfil,
            base,
            agente: agente_http(cfg.timeout_conexao, cfg.timeout),
            jobs,
            cfg,
        })
    }

    #[must_use]
    pub fn perfil(&self) -> &PerfilModelo {
        &self.perfil
    }

    #[must_use]
    pub fn config(&self) -> &ConfigCliente {
        &self.cfg
    }

    /// Uma tentativa HTTP em `alvo`. `corpo = None` faz GET; `Some("")`, POST sem corpo.
    pub(crate) fn requisitar(
        &self,
        alvo: &Alvo<'_>,
        caminho: &str,
        corpo: Option<&str>,
        extras: &[(&str, &str)],
    ) -> Resultado<RespostaHttp> {
        let url = format!("{}{caminho}", alvo.base);
        let limite = self.cfg.limite_resposta;
        let transbordo = self.cfg.hub.as_ref().map(|h| h.transbordo.as_str());
        let resultado = if let Some(c) = corpo {
            let mut req = alvo
                .agente
                .post(&url)
                .header("Content-Type", "application/json");
            if let Some(k) = alvo.chave {
                req = req.header("Authorization", &format!("Bearer {k}"));
            }
            if let Some(t) = transbordo {
                req = req.header(crate::hub::CABECALHO_TRANSBORDO, t);
            }
            for (k, v) in extras {
                req = req.header(*k, *v);
            }
            if c.is_empty() {
                req.send_empty()
            } else {
                req.send(c)
            }
        } else {
            let mut req = alvo.agente.get(&url);
            if let Some(k) = alvo.chave {
                req = req.header("Authorization", &format!("Bearer {k}"));
            }
            if let Some(t) = transbordo {
                req = req.header(crate::hub::CABECALHO_TRANSBORDO, t);
            }
            req.call()
        };
        let mut resp = resultado.map_err(|e| self.mapear(&e))?;
        let status = resp.status().as_u16();
        let cab = |nome: &str| {
            resp.headers()
                .get(nome)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let executado_em = cab(crate::hub::CABECALHO_EXECUTADO_EM);
        let corpo = resp
            .body_mut()
            .with_config()
            .limit(limite as u64)
            .read_to_string()
            .map_err(|e| self.mapear(&e))?;
        Ok(RespostaHttp {
            status,
            corpo,
            executado_em,
        })
    }

    fn mapear(&self, e: &ureq::Error) -> ErroIa {
        match e {
            ureq::Error::Timeout(_) => ErroIa::Timeout(self.cfg.timeout),
            ureq::Error::BodyExceedsLimit(_) => ErroIa::RespostaGrande(self.cfg.limite_resposta),
            outro => ErroIa::Transporte(outro.to_string()),
        }
    }

    /// HTTP com retries limitados e tratamento de status.
    fn http_com_retries(&self, caminho: &str, corpo: Option<&str>) -> Resultado<String> {
        self.http_com_retries_em(&Alvo::sincrono(self), caminho, corpo, &[])
            .map(|r| r.corpo)
    }

    /// Como `http_com_retries`, em qualquer alvo. Só 2xx volta como `Ok`; 4xx/5xx viram erro
    /// (`MemoriaInsuficiente` se o texto indicar falta de memória).
    pub(crate) fn http_com_retries_em(
        &self,
        alvo: &Alvo<'_>,
        caminho: &str,
        corpo: Option<&str>,
        extras: &[(&str, &str)],
    ) -> Resultado<RespostaHttp> {
        let total = self.cfg.tentativas.max(1);
        let mut espera = self.cfg.espera_inicial;
        let mut ultimo: Option<ErroIa> = None;
        for tentativa in 1..=total {
            let r = self.requisitar(alvo, caminho, corpo, extras).and_then(|r| {
                if (200..300).contains(&r.status) {
                    Ok(r)
                } else if indica_falta_de_memoria(&r.corpo) {
                    Err(ErroIa::MemoriaInsuficiente(recortar(&r.corpo, 300)))
                } else {
                    Err(ErroIa::Http {
                        status: r.status,
                        corpo: recortar(&r.corpo, 300),
                    })
                }
            });
            match r {
                Ok(t) => return Ok(t),
                Err(e) if e.e_transitorio() && tentativa < total => {
                    ultimo = Some(e);
                    std::thread::sleep(espera);
                    espera = espera.saturating_mul(2);
                }
                Err(e) => return Err(e),
            }
        }
        Err(ultimo.unwrap_or_else(|| ErroIa::Transporte("sem tentativas".into())))
    }

    /// Corpo do pedido de chat (público para testes e para registrar o que foi enviado).
    #[must_use]
    pub fn montar_corpo(
        &self,
        mensagens: &[Mensagem],
        esquema: Option<&Value>,
        imagens_base64: &[String],
    ) -> Value {
        let p = &self.perfil;
        let ultimo_usuario = mensagens.iter().rposition(|m| m.papel == "user");
        let msgs: Vec<Value> = mensagens
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let com_imagem = Some(i) == ultimo_usuario && !imagens_base64.is_empty();
                match (p.backend, com_imagem) {
                    (Backend::Ollama, true) => {
                        json!({"role": m.papel, "content": m.conteudo, "images": imagens_base64})
                    }
                    (Backend::OpenAi, true) => {
                        let mut partes = vec![json!({"type": "text", "text": m.conteudo})];
                        for b in imagens_base64 {
                            let mime = if b.starts_with("iVBOR") {
                                "image/png"
                            } else {
                                "image/jpeg"
                            };
                            partes.push(json!({"type": "image_url",
                                "image_url": {"url": format!("data:{mime};base64,{b}")}}));
                        }
                        json!({"role": m.papel, "content": partes})
                    }
                    (_, false) => json!({"role": m.papel, "content": m.conteudo}),
                }
            })
            .collect();
        let mut corpo = match p.backend {
            Backend::Ollama => {
                let mut c = json!({
                    "model": p.nome,
                    "messages": msgs,
                    "stream": false,
                    "options": {
                        "temperature": 0,
                        "seed": p.seed,
                        "num_ctx": p.contexto,
                        "num_predict": p.max_tokens_saida,
                    },
                });
                if let Some(e) = esquema {
                    c["format"] = e.clone();
                }
                c
            }
            Backend::OpenAi => {
                let mut c = json!({
                    "model": p.nome,
                    "messages": msgs,
                    "stream": false,
                    "temperature": 0,
                    "seed": p.seed,
                    "max_tokens": p.max_tokens_saida,
                });
                if let Some(e) = esquema {
                    match &p.modo_saida {
                        ModoSaida::JsonSchema => {
                            c["response_format"] = json!({
                                "type": "json_schema",
                                "json_schema": {"name": "classificacao_bibliografica",
                                                "strict": true, "schema": e},
                            });
                        }
                        ModoSaida::JsonObjectComSchema => {
                            c["response_format"] = json!({"type": "json_object", "schema": e});
                        }
                        ModoSaida::JsonSchemaTopo => c["json_schema"] = e.clone(),
                        ModoSaida::Gramatica(g) => c["grammar"] = Value::String(g.clone()),
                        ModoSaida::SemRestricao => {}
                    }
                }
                c
            }
        };
        if let Some(obj) = corpo.as_object_mut() {
            for (k, v) in &p.extras {
                obj.insert(k.clone(), v.clone());
            }
        }
        corpo
    }

    /// Envia o chat e normaliza a resposta dos dois protocolos. No modo Hub com jobs, o pedido
    /// vira um job do miolo (fila durável, retomável); caso contrário é uma chamada síncrona.
    ///
    /// # Errors
    /// Qualquer `ErroIa` de transporte/HTTP/resposta; `SaidaTruncada` se o modelo foi cortado.
    pub fn chat(
        &self,
        mensagens: &[Mensagem],
        esquema: Option<&Value>,
        imagens_base64: &[String],
    ) -> Resultado<RespostaChat> {
        let corpo = self.montar_corpo(mensagens, esquema, imagens_base64);
        let r = if self.jobs.is_some() {
            self.chat_por_job(&corpo)?
        } else {
            self.chat_sincrono(&corpo)?
        };
        if r.truncada {
            return Err(ErroIa::SaidaTruncada);
        }
        Ok(r)
    }

    /// Há transporte por jobs (as chamadas de um lote podem ser enfileiradas em paralelo)?
    #[must_use]
    pub fn usa_jobs(&self) -> bool {
        self.jobs.is_some()
    }

    fn chat_sincrono(&self, corpo: &Value) -> Resultado<RespostaChat> {
        let caminho = match self.perfil.backend {
            Backend::Ollama => "/api/chat",
            Backend::OpenAi => "/v1/chat/completions",
        };
        let inicio = Instant::now();
        let resp = self.http_com_retries_em(
            &Alvo::sincrono(self),
            caminho,
            Some(&corpo.to_string()),
            &[],
        )?;
        let tempo = inicio.elapsed();
        let v: Value = serde_json::from_str(&resp.corpo)
            .map_err(|e| ErroIa::RespostaInvalida(format!("JSON: {e}")))?;
        let mut r = match self.perfil.backend {
            Backend::Ollama => interpretar_ollama(&v)?,
            Backend::OpenAi => interpretar_openai(&v)?,
        };
        r.tempo = tempo;
        r.executado_em = resp.executado_em;
        Ok(r)
    }

    fn get_json(&self, caminho: &str) -> Resultado<Value> {
        let t = self.http_com_retries(caminho, None)?;
        serde_json::from_str(&t).map_err(|e| ErroIa::RespostaInvalida(format!("{caminho}: {e}")))
    }

    /// O servidor responde? (`/health` do llama-server; `/api/version` do Ollama).
    ///
    /// # Errors
    /// Falha de transporte ou HTTP.
    pub fn saude(&self) -> Resultado<()> {
        if self.cfg.hub.is_some() {
            return self.saude_hub();
        }
        match self.perfil.backend {
            Backend::Ollama => self.get_json("/api/version").map(|_| ()),
            Backend::OpenAi => {
                self.http_com_retries("/health", None)
                    .map(|_| ())
                    .or_else(|e| match e {
                        // Ollama `/v1` e outros não têm /health.
                        ErroIa::Http { status: 404, .. } => self.get_json("/v1/models").map(|_| ()),
                        outro => Err(outro),
                    })
            }
        }
    }

    /// Lê as informações do servidor para registrar modelo, quantização e contexto.
    ///
    /// # Errors
    /// Só falha se o servidor estiver inalcançável; detalhes ausentes viram `avisos`.
    pub fn info_servidor(&self) -> Resultado<InfoServidor> {
        if self.cfg.hub.is_some() {
            return Ok(self.info_hub());
        }
        match self.perfil.backend {
            Backend::OpenAi => self.info_openai(),
            Backend::Ollama => self.info_ollama(),
        }
    }

    /// Modo Hub: `/health` do LiteLLM faz chamadas reais a todos os modelos e exige chave de
    /// administrador, então a sondagem é `GET /v1/models` (lista o que a chave pode usar). No
    /// transporte por jobs sonda o miolo: qualquer resposta que não seja 401/403/5xx conta como
    /// "alcançável e autenticado" (o miolo pode não ter `/v1/models`).
    fn saude_hub(&self) -> Resultado<()> {
        let Some(j) = &self.jobs else {
            return self.get_json("/v1/models").map(|_| ());
        };
        let r = self.requisitar(&j.alvo(), "/v1/models", None, &[])?;
        match r.status {
            200..=299 | 404 => Ok(()),
            status => Err(ErroIa::Http {
                status,
                corpo: recortar(&r.corpo, 300),
            }),
        }
    }

    /// Modo Hub: o LiteLLM e o miolo não têm `/props` nem `/api/show`, então nada é perguntado
    /// ao servidor (e nada falha com o Hub fora do ar). A proveniência (B-23) leva o id da
    /// Capacidade como modelo e, a cada resposta, `model`, onde rodou e o id do job.
    fn info_hub(&self) -> InfoServidor {
        let modo = if self.jobs.is_some() {
            "jobs (miolo)"
        } else {
            "síncrono (LiteLLM)"
        };
        InfoServidor {
            modelo_id: Some(self.perfil.nome.clone()),
            n_ctx: Some(u64::from(self.perfil.contexto)),
            multimodal: Some(self.perfil.multimodal),
            versao_servidor: Some(format!("ia-hub, {modo}")),
            avisos: vec![
                "modo Hub: sem /props nem /api/show; quantização e contexto reais do motor não \
                 são informados (o contexto acima é o pedido no perfil)"
                    .into(),
            ],
            ..InfoServidor::default()
        }
    }

    fn info_openai(&self) -> Resultado<InfoServidor> {
        let mut info = InfoServidor::default();
        let mut falhas = Vec::new();
        match self.get_json("/v1/models") {
            Ok(v) => {
                let m = v.pointer("/data/0");
                info.modelo_id = m.and_then(|m| m["id"].as_str()).map(str::to_owned);
                info.n_ctx_treino = m
                    .and_then(|m| m.pointer("/meta/n_ctx_train"))
                    .and_then(Value::as_u64);
                info.parametros = m
                    .and_then(|m| m.pointer("/meta/n_params"))
                    .and_then(Value::as_u64)
                    .map(|n| n.to_string());
            }
            Err(e) => falhas.push(format!("/v1/models: {e}")),
        }
        match self.get_json("/props") {
            Ok(v) => {
                info.n_ctx = v
                    .pointer("/default_generation_settings/n_ctx")
                    .or_else(|| v.get("n_ctx"))
                    .and_then(Value::as_u64);
                info.caminho_modelo = v["model_path"].as_str().map(str::to_owned);
                info.versao_servidor = v["build_info"].as_str().map(str::to_owned);
                info.multimodal = v.pointer("/modalities/vision").and_then(Value::as_bool);
            }
            Err(e) => falhas.push(format!("/props: {e}")),
        }
        if falhas.len() == 2 {
            return Err(ErroIa::Transporte(falhas.join("; ")));
        }
        info.avisos = falhas;
        let fonte = info
            .caminho_modelo
            .clone()
            .or_else(|| info.modelo_id.clone());
        info.quantizacao = fonte.as_deref().and_then(quantizacao_do_nome);
        Ok(info)
    }

    fn info_ollama(&self) -> Resultado<InfoServidor> {
        let mut info = InfoServidor::default();
        let versao = self.get_json("/api/version")?;
        info.versao_servidor = versao["version"].as_str().map(str::to_owned);
        // Presença do modelo: nunca baixamos nada sozinhos.
        let tags = self.get_json("/api/tags")?;
        let presente = tags["models"].as_array().is_some_and(|ms| {
            ms.iter().any(|m| {
                [m["name"].as_str(), m["model"].as_str()]
                    .into_iter()
                    .flatten()
                    .any(|n| nome_ollama_igual(n, &self.perfil.nome))
            })
        });
        if !presente {
            return Err(ErroIa::ModeloAusente(format!(
                "`{}` não está instalado no Ollama; peça ao usuário para rodar `ollama pull {}`",
                self.perfil.nome, self.perfil.nome
            )));
        }
        info.modelo_id = Some(self.perfil.nome.clone());
        let corpo = json!({"model": self.perfil.nome}).to_string();
        match self.http_com_retries("/api/show", Some(&corpo)) {
            Ok(t) => {
                if let Ok(v) = serde_json::from_str::<Value>(&t) {
                    info.quantizacao = v
                        .pointer("/details/quantization_level")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    info.parametros = v
                        .pointer("/details/parameter_size")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    if let Some(mi) = v["model_info"].as_object() {
                        for (k, val) in mi {
                            if k.ends_with(".context_length") {
                                info.n_ctx_treino = val.as_u64();
                            }
                        }
                    }
                    info.multimodal = v["capabilities"]
                        .as_array()
                        .map(|c| c.iter().any(|x| x.as_str() == Some("vision")));
                }
            }
            Err(e) => info.avisos.push(format!("/api/show: {e}")),
        }
        info.n_ctx = Some(u64::from(self.perfil.contexto));
        info.vram_modelo_bytes = self.vram_ollama();
        Ok(info)
    }

    /// Ollama `/api/ps`: bytes do modelo atual carregados na VRAM (`None` se não carregado/sem dado).
    #[must_use]
    pub fn vram_ollama(&self) -> Option<u64> {
        if self.perfil.backend != Backend::Ollama {
            return None;
        }
        let v = self.get_json("/api/ps").ok()?;
        v["models"].as_array()?.iter().find_map(|m| {
            let nome = m["name"].as_str().or_else(|| m["model"].as_str())?;
            if nome_ollama_igual(nome, &self.perfil.nome) {
                m["size_vram"].as_u64()
            } else {
                None
            }
        })
    }
}

/// `gemma3:12b` == `gemma3:12b`; `gemma3` == `gemma3:latest`.
fn nome_ollama_igual(a: &str, b: &str) -> bool {
    let norm = |s: &str| {
        if s.contains(':') {
            s.to_owned()
        } else {
            format!("{s}:latest")
        }
    };
    norm(a) == norm(b)
}

pub(crate) fn recortar(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

pub(crate) fn interpretar_openai(v: &Value) -> Resultado<RespostaChat> {
    let escolha = v
        .pointer("/choices/0")
        .ok_or_else(|| ErroIa::RespostaInvalida("sem choices[0]".into()))?;
    let truncada = escolha["finish_reason"].as_str() == Some("length");
    // Só `content` vale. Modelos com raciocínio (gpt-oss) trazem o pensamento em
    // `reasoning_content`/`reasoning`, que nunca vai ao validador. Se o raciocínio consumiu o
    // limite de tokens, `content` vem nulo com `finish_reason: length`: é saída truncada.
    let conteudo = match escolha.pointer("/message/content") {
        Some(Value::String(c)) => c.clone(),
        Some(Value::Null) | None if truncada => String::new(),
        _ => return Err(ErroIa::RespostaInvalida("sem message.content".into())),
    };
    let mut m = Metricas {
        tokens_entrada: v.pointer("/usage/prompt_tokens").and_then(Value::as_u64),
        tokens_saida: v
            .pointer("/usage/completion_tokens")
            .and_then(Value::as_u64),
        ..Metricas::default()
    };
    if let Some(t) = v.get("timings") {
        m.tokens_entrada = t["prompt_n"].as_u64().or(m.tokens_entrada);
        m.tokens_saida = t["predicted_n"].as_u64().or(m.tokens_saida);
        m.ms_prompt = t["prompt_ms"].as_f64();
        m.ms_geracao = t["predicted_ms"].as_f64();
        m.tokens_por_segundo = t["predicted_per_second"].as_f64();
    }
    Ok(RespostaChat {
        conteudo,
        truncada,
        metricas: m,
        tempo: Duration::ZERO,
        modelo_reportado: v["model"].as_str().map(str::to_owned),
        executado_em: None,
        job_id: None,
    })
}

#[allow(clippy::cast_precision_loss)]
fn interpretar_ollama(v: &Value) -> Resultado<RespostaChat> {
    if let Some(e) = v["error"].as_str() {
        return Err(if indica_falta_de_memoria(e) {
            ErroIa::MemoriaInsuficiente(recortar(e, 300))
        } else {
            ErroIa::RespostaInvalida(recortar(e, 300))
        });
    }
    let conteudo = v
        .pointer("/message/content")
        .and_then(Value::as_str)
        .ok_or_else(|| ErroIa::RespostaInvalida("sem message.content".into()))?
        .to_owned();
    let truncada = v["done_reason"].as_str() == Some("length");
    let ns = |k: &str| v[k].as_u64().map(|n| n as f64 / 1e6);
    let tokens_saida = v["eval_count"].as_u64();
    let ms_geracao = ns("eval_duration");
    let tps = match (tokens_saida, ms_geracao) {
        (Some(n), Some(ms)) if ms > 0.0 => Some(n as f64 / (ms / 1000.0)),
        _ => None,
    };
    Ok(RespostaChat {
        conteudo,
        truncada,
        metricas: Metricas {
            tokens_entrada: v["prompt_eval_count"].as_u64(),
            tokens_saida,
            ms_prompt: ns("prompt_eval_duration"),
            ms_geracao,
            tokens_por_segundo: tps,
        },
        tempo: Duration::ZERO,
        modelo_reportado: v["model"].as_str().map(str::to_owned),
        executado_em: None,
        job_id: None,
    })
}

#[cfg(test)]
mod testes {
    #[test]
    fn endpoint_loopback_estrito() {
        use super::endpoint_e_loopback as l;
        for ok in [
            "http://127.0.0.1:11434",
            "http://127.1.2.3/v1",
            "http://localhost:8080",
            "http://LOCALHOST",
            "http://[::1]:11434/api",
            "http://[::1]",
        ] {
            assert!(l(ok), "{ok}");
        }
        for ruim in [
            "http://127.evil.com:11434",
            "http://127.0.0.1@evil.com",
            "http://127.0.0.1:80@evil.com/",
            "http://localhost@evil.com",
            "http://localhost.evil.com",
            "http://127.0.0.1.evil.com",
            "http://[::1]@evil.com",
            "http://[::1]evil",
            "http://2130706433",
            "http://0.0.0.0",
            "http://10.0.0.1",
            "http://localhost\\@evil.com",
            "http://localhost:80a",
            "ftp://localhost",
            "http://",
        ] {
            assert!(!l(ruim), "{ruim}");
        }
    }

    #[test]
    fn endpoint_tailnet_estrito() {
        use super::endpoint_e_tailnet;
        const D: Option<&str> = Some("tailaf0880.ts.net");
        let t = |u: &str| endpoint_e_tailnet(u, D);
        for ok in [
            "http://100.82.105.82:4000/v1",
            "http://100.64.0.0",
            "http://100.127.255.255:8010",
            "http://cerebro.tailaf0880.ts.net:4000",
            "http://Cerebro.TailAF0880.TS.NET/v1",
        ] {
            assert!(t(ok), "{ok}");
        }
        for ruim in [
            "http://8.8.8.8",
            "http://exemplo.com",
            "http://100.63.0.1",
            "http://100.128.0.1",
            "http://cerebro.ts.net.evil.com",
            "http://a@cerebro.ts.net",
            "http://cerebro.ts.net@evil.com",
            "http://ts.net",
            "http://.ts.net",
            "http://x..ts.net",
            "http://127.0.0.1", // loopback é outra regra
            "http://outro.tail1234.ts.net",
            "http://tailaf0880.ts.net.evil.com",
            "http://xtailaf0880.ts.net",
            "http://tailaf0880.ts.net",
            "http://cerebro.ts.net",
            "http://a@cerebro.tailaf0880.ts.net",
        ] {
            assert!(!t(ruim), "{ruim}");
        }
        // Sem domínio configurado, nomes nunca passam; o IP da tailnet continua valendo.
        assert!(!endpoint_e_tailnet(
            "http://cerebro.tailaf0880.ts.net",
            None
        ));
        assert!(!endpoint_e_tailnet(
            "http://cerebro.tailaf0880.ts.net",
            Some("")
        ));
        assert!(endpoint_e_tailnet("http://100.82.105.82", None));
    }

    use super::*;
    use crate::modelo::PapelModelo;

    fn perfil_openai() -> PerfilModelo {
        let mut p = PerfilModelo::ollama("m", false, PapelModelo::Primario);
        p.backend = Backend::OpenAi;
        p.endpoint = "http://127.0.0.1:8080/v1".into();
        p
    }

    #[test]
    fn endpoint_normalizado_e_validado() {
        assert_eq!(
            base_do_endpoint("http://127.0.0.1:8080/v1/chat/completions").unwrap(),
            "http://127.0.0.1:8080"
        );
        assert_eq!(
            base_do_endpoint("http://localhost:11434/").unwrap(),
            "http://localhost:11434"
        );
        assert!(base_do_endpoint("https://x").is_err());
        assert!(base_do_endpoint("127.0.0.1").is_err());
        let mut p = perfil_openai();
        p.endpoint = "http://10.0.0.5:8080".into();
        assert!(ClienteLlm::novo(p, ConfigCliente::default()).is_err());
    }

    #[test]
    fn corpo_openai_cobre_os_modos_de_saida() {
        let esquema = json!({"type": "object"});
        let msgs = [Mensagem::sistema("s"), Mensagem::usuario("u")];
        let mut p = perfil_openai();
        let c = ClienteLlm::novo(p.clone(), ConfigCliente::default()).unwrap();
        let b = c.montar_corpo(&msgs, Some(&esquema), &[]);
        assert_eq!(b["temperature"], 0);
        assert_eq!(b["seed"], 42);
        assert_eq!(b["response_format"]["type"], "json_schema");
        assert_eq!(b["response_format"]["json_schema"]["schema"], esquema);

        p.modo_saida = ModoSaida::JsonObjectComSchema;
        let b = ClienteLlm::novo(p.clone(), ConfigCliente::default())
            .unwrap()
            .montar_corpo(&msgs, Some(&esquema), &[]);
        assert_eq!(b["response_format"]["schema"], esquema);

        p.modo_saida = ModoSaida::JsonSchemaTopo;
        let b = ClienteLlm::novo(p.clone(), ConfigCliente::default())
            .unwrap()
            .montar_corpo(&msgs, Some(&esquema), &[]);
        assert_eq!(b["json_schema"], esquema);

        p.modo_saida = ModoSaida::Gramatica("root ::= \"a\"".into());
        let b = ClienteLlm::novo(p, ConfigCliente::default())
            .unwrap()
            .montar_corpo(&msgs, Some(&esquema), &[]);
        assert_eq!(b["grammar"], "root ::= \"a\"");
    }

    #[test]
    fn corpo_ollama_usa_format_options_e_imagens() {
        let mut p = PerfilModelo::ollama("gemma3:12b", true, PapelModelo::Primario);
        p.extras.insert("think".into(), json!(false));
        let c = ClienteLlm::novo(p, ConfigCliente::default()).unwrap();
        let esquema = json!({"type": "object"});
        let b = c.montar_corpo(
            &[Mensagem::usuario("u")],
            Some(&esquema),
            &["QUJD".to_owned()],
        );
        assert_eq!(b["format"], esquema);
        assert_eq!(b["options"]["temperature"], 0);
        assert_eq!(b["options"]["seed"], 42);
        assert_eq!(b["options"]["num_ctx"], 8192);
        assert_eq!(b["messages"][0]["images"][0], "QUJD");
        assert_eq!(b["think"], false);
        assert_eq!(b["stream"], false);
    }

    #[test]
    fn interpreta_metricas_dos_dois_protocolos() {
        let o = interpretar_ollama(&json!({
            "message": {"content": "{}"}, "done_reason": "stop", "prompt_eval_count": 100,
            "eval_count": 50, "eval_duration": 2_000_000_000u64, "prompt_eval_duration": 500_000_000u64
        }))
        .unwrap();
        assert_eq!(o.metricas.tokens_saida, Some(50));
        assert!((o.metricas.tokens_por_segundo.unwrap() - 25.0).abs() < 1e-9);
        let l = interpretar_openai(&json!({
            "choices": [{"message": {"content": "{}"}, "finish_reason": "length"}],
            "usage": {"prompt_tokens": 7, "completion_tokens": 3},
            "timings": {"predicted_per_second": 40.5, "predicted_n": 3}
        }))
        .unwrap();
        assert!(l.truncada);
        assert_eq!(l.metricas.tokens_entrada, Some(7));
        assert_eq!(l.metricas.tokens_por_segundo, Some(40.5));
    }

    #[test]
    fn nomes_ollama() {
        assert!(nome_ollama_igual("gemma3", "gemma3:latest"));
        assert!(!nome_ollama_igual("gemma3:12b", "gemma3:4b"));
    }
}
