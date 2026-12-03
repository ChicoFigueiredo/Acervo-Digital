//! Apoio dos testes: Gateway falso em loopback (sem rede externa), relógio e cofre de teste.
#![allow(dead_code, clippy::unwrap_used)]

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use dag_core::{
    BibliotecaInfo, ContagemFila, EstadoExecucao, EstadoJob, ExecucaoId, JobInfo, ModoVarredura,
    OrigemJob, PapelRegistro, PedidoInfo, ResumoBiblioteca, StatusExecucao, StatusHash, TipoJob,
};
use dag_hub::token::Relogio;
use dag_scanner::Cofre;
use jsonschema::Validator;
use serde_json::{Value, json};

pub const SCHEMA_TELA: &str = include_str!("../fixtures/screen.schema.json");
pub const SCHEMA_ALERTA: &str = include_str!("../fixtures/alert-event.schema.json");
pub const SCHEMA_ENVIO: &str = include_str!("../fixtures/share.schema.json");
pub const SCHEMA_TAGS: &str = include_str!("../fixtures/tags.schema.json");

/// Validador de uma definição (`$defs/<nome>`) de um schema do Hub, sem as outras (os schemas
/// do Hub se referenciam por URL e só queremos a parte pedida).
pub fn validador_def(schema: &str, defs: &[&str], principal: &str) -> Validator {
    let doc: Value = serde_json::from_str(schema).unwrap();
    let mut mini = serde_json::Map::new();
    for d in defs {
        mini.insert((*d).to_string(), doc["$defs"][*d].clone());
    }
    let s = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": mini,
        "$ref": format!("#/$defs/{principal}"),
    });
    jsonschema::options()
        .should_validate_formats(true)
        .build(&s)
        .unwrap()
}

/// Validador de uma definição do schema inteiro (as definições se referenciam entre si).
pub fn validador_def_completo(schema: &str, principal: &str) -> Validator {
    let doc: Value = serde_json::from_str(schema).unwrap();
    let s = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "$defs": doc["$defs"].clone(),
        "$ref": format!("#/$defs/{principal}"),
    });
    // O schema de Envio referencia o de tags pelo $id; registra-o para não buscar na rede.
    let tags: Value = serde_json::from_str(SCHEMA_TAGS).unwrap();
    let recurso = jsonschema::Resource::from_contents(tags).unwrap();
    jsonschema::options()
        .should_validate_formats(true)
        .with_resource(
            "https://schemas.chico-hub.example.invalid/v1/tags.schema.json",
            recurso,
        )
        .build(&s)
        .unwrap()
}

/// Faixas de destaque: em UTF-16, ordenadas, sem sobreposição e dentro do texto.
pub fn conferir_destaques(texto: &str, hl: &Value) {
    let total = texto.encode_utf16().count();
    let mut fim_anterior = 0usize;
    for h in hl.as_array().unwrap() {
        let (ini, len) = (
            h["start"].as_u64().unwrap() as usize,
            h["length"].as_u64().unwrap() as usize,
        );
        assert!(ini >= fim_anterior, "faixas fora de ordem ou sobrepostas");
        assert!(len >= 1 && ini + len <= total, "faixa fora do texto");
        fim_anterior = ini + len;
    }
}

/// O link que o Host abriria: https, sem credencial nem espaço, até 2048.
pub fn conferir_link(url: &str) {
    assert!(url.starts_with("https://"), "{url}");
    assert!(
        url.len() <= 2048 && !url.contains(char::is_whitespace),
        "{url}"
    );
    let autoridade = url[8..].split(['/', '?', '#']).next().unwrap();
    assert!(!autoridade.is_empty() && !autoridade.contains('@'), "{url}");
}

pub fn validador(schema: &str) -> Validator {
    let s: Value = serde_json::from_str(schema).unwrap();
    jsonschema::options()
        .should_validate_formats(true)
        .build(&s)
        .unwrap()
}

pub fn erros_do_schema(v: &Validator, instancia: &Value) -> Vec<String> {
    v.iter_errors(instancia)
        .map(|e| format!("{e} em {}", e.instance_path))
        .collect()
}

// ------------------------------------------------------------------------------ cofre e relógio

/// Cofre de teste: XOR (basta para provar que o claro não vai a disco).
pub struct CofreDeTeste(pub bool);

impl Cofre for CofreDeTeste {
    fn disponivel(&self) -> bool {
        self.0
    }
    fn cifrar(&self, senha: &str) -> Option<Vec<u8>> {
        self.0.then(|| senha.bytes().map(|b| b ^ 0x5a).collect())
    }
    fn decifrar(&self, blob: &[u8]) -> Option<String> {
        self.0
            .then(|| String::from_utf8(blob.iter().map(|b| b ^ 0x5a).collect()).ok())
            .flatten()
    }
}

/// Relógio que só anda quando o teste manda.
#[derive(Clone)]
pub struct RelogioFalso {
    base: Instant,
    avancado: Arc<AtomicU64>,
}

impl RelogioFalso {
    pub fn novo() -> Self {
        Self {
            base: Instant::now(),
            avancado: Arc::new(AtomicU64::new(0)),
        }
    }
    pub fn avancar(&self, s: u64) {
        self.avancado.fetch_add(s, Ordering::SeqCst);
    }
    pub fn relogio(&self) -> Relogio {
        let r = self.clone();
        Arc::new(move || r.base + Duration::from_secs(r.avancado.load(Ordering::SeqCst)))
    }
}

// ------------------------------------------------------------------------- Gateway falso

#[derive(Debug, Clone)]
pub struct Req {
    pub metodo: String,
    pub caminho: String,
    pub cab: HashMap<String, String>,
    pub corpo: String,
}

#[derive(Debug, Clone)]
pub struct AlertaFalso {
    pub event_id: String,
    pub alert_id: String,
    pub resolvido: bool,
    pub corpo: Value,
}

pub struct Estado {
    pub client_id: String,
    pub segredo: String,
    pub expira_em: u64,
    pub tokens: Vec<String>,
    pub emitidos: u32,
    pub reqs: Vec<Req>,
    pub telas: HashMap<String, (u64, Value)>,
    pub alertas: Vec<AlertaFalso>,
    /// Caixa de Entrada: cada Envio com seu estado (`pending`, `delivered`, `confirmed`,
    /// `rejected`) e quantas vezes foi entregue.
    pub envios: Vec<EnvioFalso>,
    /// Entrega de novo o que está `delivered` sem ack (lease vencido).
    pub reentregar: bool,
    /// Falha o próximo ack com 500 (o agente grava, não consegue confirmar e recebe de novo).
    pub falhar_acks: u32,
    pub tags: Option<Vec<String>>,
    pub publicacoes_de_tags: u32,
    /// Ações pendentes (como o Gateway as entrega) e os resultados recebidos.
    pub acoes: VecDeque<Value>,
    pub resultados: Vec<(String, Value)>,
    /// Aceita a conexão e a derruba sem responder (rede caída).
    pub derrubar: bool,
    /// Status a devolver nas próximas chamadas autenticadas (injeção de falhas).
    pub falhar_proximas: VecDeque<u16>,
    /// `Retry-After` mandado junto de cada 429 (`None`: sem o cabeçalho).
    pub retry_after: Option<u64>,
    /// Bytes dos Envios de arquivo, por `shareId` (o Gateway os apaga no ack).
    pub arquivos: HashMap<String, Vec<u8>>,
    /// O Gateway não aceita `Range`: responde sempre `200` com o arquivo inteiro.
    pub ignorar_range: bool,
    /// Corta o corpo do arquivo depois de N bytes e fecha a conexão (queda no meio), uma vez.
    pub cortar_arquivo_em: Option<usize>,
    /// Resposta binária que `tratar` deixa para `atender` escrever: status, corpo, `Content-Range`
    /// e se a conexão cai antes do fim.
    resposta_binaria: Option<(u16, Vec<u8>, Option<String>, bool)>,
    tela_v: Validator,
    alerta_v: Validator,
    ack_v: Validator,
    tags_v: Validator,
    tela_efemera_v: Validator,
}

#[derive(Debug, Clone)]
pub struct EnvioFalso {
    pub registro: Value,
    pub estado: String,
    pub entregas: u32,
    pub mensagem: Option<String>,
}

pub struct Falso {
    pub url: String,
    pub estado: Arc<Mutex<Estado>>,
    parar: Arc<AtomicBool>,
    fio: Option<JoinHandle<()>>,
}

impl Falso {
    pub const CLIENT_ID: &'static str = "dag-agent";
    pub const SEGREDO: &'static str = "s3gr3do:com/caracteres+raros ç";

    pub fn iniciar() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let estado = Arc::new(Mutex::new(Estado {
            client_id: Self::CLIENT_ID.into(),
            segredo: Self::SEGREDO.into(),
            expira_em: 300,
            tokens: Vec::new(),
            emitidos: 0,
            reqs: Vec::new(),
            telas: HashMap::new(),
            alertas: Vec::new(),
            envios: Vec::new(),
            reentregar: false,
            falhar_acks: 0,
            tags: None,
            publicacoes_de_tags: 0,
            acoes: VecDeque::new(),
            resultados: Vec::new(),
            derrubar: false,
            falhar_proximas: VecDeque::new(),
            retry_after: None,
            arquivos: HashMap::new(),
            ignorar_range: false,
            cortar_arquivo_em: None,
            resposta_binaria: None,
            tela_v: validador(SCHEMA_TELA),
            alerta_v: validador(SCHEMA_ALERTA),
            ack_v: validador_def(SCHEMA_ENVIO, &["ack"], "ack"),
            tags_v: validador_def(SCHEMA_TAGS, &["tag", "publish"], "publish"),
            tela_efemera_v: validador_def_completo(SCHEMA_TELA, "resultScreen"),
        }));
        let parar = Arc::new(AtomicBool::new(false));
        let fio = {
            let estado = Arc::clone(&estado);
            let parar = Arc::clone(&parar);
            std::thread::spawn(move || {
                while !parar.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((s, _)) => atender(s, &estado),
                        Err(_) => std::thread::sleep(Duration::from_millis(5)),
                    }
                }
            })
        };
        Self {
            url,
            estado,
            parar,
            fio: Some(fio),
        }
    }

    pub fn est(&self) -> MutexGuard<'_, Estado> {
        self.estado.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Chamadas feitas (método, prefixo do caminho).
    pub fn contar(&self, metodo: &str, prefixo: &str) -> usize {
        self.est()
            .reqs
            .iter()
            .filter(|r| r.metodo == metodo && r.caminho.starts_with(prefixo))
            .count()
    }

    /// Põe um Envio na Caixa de Entrada (como o Host o criaria).
    pub fn enviar(&self, share_id: &str, url: &str, tags: &[&str], nota: Option<(&str, &str)>) {
        let mut r = json!({
            "shareId": share_id, "pluginId": "br.chico.dag", "targetId": "guardar",
            "kind": "url", "url": url, "tags": tags, "state": "pending",
            "createdAt": "2026-12-01T10:00:00Z", "sharedAt": "2026-12-01T09:59:30Z",
            "deliveredAt": null, "deliveryCount": 0, "resolvedAt": null,
        });
        if let Some((texto, origem)) = nota {
            r["note"] = json!(texto);
            r["noteSource"] = json!(origem);
        }
        self.est().envios.push(EnvioFalso {
            registro: r,
            estado: "pending".into(),
            entregas: 0,
            mensagem: None,
        });
    }

    /// Põe um Envio de arquivo (`kind: file`, já com os bytes enviados) na Caixa de Entrada.
    pub fn enviar_arquivo(
        &self,
        share_id: &str,
        nome: &str,
        mime: &str,
        bytes: &[u8],
        ocr: Option<&str>,
        capturado: Option<&str>,
    ) {
        use sha2::{Digest, Sha256};
        let sha: String = Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let mut r = json!({
            "shareId": share_id, "pluginId": "br.chico.dag", "targetId": "guardar",
            "kind": "file", "file": {"name": nome, "mime": mime, "size": bytes.len(), "sha256": sha},
            "tags": [], "state": "pending",
            "createdAt": "2026-12-01T10:00:00Z", "sharedAt": "2026-12-01T09:59:30Z",
            "deliveredAt": null, "deliveryCount": 0, "resolvedAt": null,
        });
        if let Some(o) = ocr {
            r["ocrText"] = json!(o);
        }
        if let Some(c) = capturado {
            r["capturedAt"] = json!(c);
        }
        let mut e = self.est();
        e.arquivos.insert(share_id.to_string(), bytes.to_vec());
        e.envios.push(EnvioFalso {
            registro: r,
            estado: "pending".into(),
            entregas: 0,
            mensagem: None,
        });
    }

    pub fn estado_do_envio(&self, share_id: &str) -> Option<(String, u32, Option<String>)> {
        self.est()
            .envios
            .iter()
            .find(|x| x.registro["shareId"] == share_id)
            .map(|x| (x.estado.clone(), x.entregas, x.mensagem.clone()))
    }

    /// Põe uma Ação na fila (como o Host a criaria).
    pub fn acao(&self, id: &str, acao_id: &str, params: Value) {
        self.est().acoes.push_back(json!({
            "actionRequestId": id, "pluginId": "br.chico.dag", "screenId": "guardados",
            "actionId": acao_id, "params": params, "state": "pending",
            "createdAt": "2026-12-01T10:00:00Z", "expiresAt": "2026-12-01T10:02:00Z",
        }));
    }

    pub fn telas_publicadas(&self) -> usize {
        self.contar("PUT", "/v1/plugins/")
    }
}

impl Drop for Falso {
    fn drop(&mut self) {
        self.parar.store(true, Ordering::SeqCst);
        if let Some(f) = self.fio.take() {
            let _ = f.join();
        }
    }
}

fn ler_requisicao(s: &mut TcpStream) -> Option<Req> {
    s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let fim = loop {
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
        let n = s.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let cabecalho = String::from_utf8_lossy(&buf[..fim]).to_string();
    let mut linhas = cabecalho.lines();
    let mut primeira = linhas.next()?.split(' ');
    let metodo = primeira.next()?.to_string();
    let caminho = primeira.next()?.to_string();
    let cab: HashMap<String, String> = linhas
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    let tam: usize = cab
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    while buf.len() < fim + tam {
        let n = s.read(&mut tmp).ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let corpo = String::from_utf8_lossy(&buf[fim..(fim + tam).min(buf.len())]).to_string();
    Some(Req {
        metodo,
        caminho,
        cab,
        corpo,
    })
}

fn atender(mut s: TcpStream, estado: &Arc<Mutex<Estado>>) {
    let _ = s.set_nonblocking(false);
    let Some(req) = ler_requisicao(&mut s) else {
        return;
    };
    let (status, corpo, retry_after) = {
        let mut e = estado.lock().unwrap_or_else(PoisonError::into_inner);
        if e.derrubar {
            return; // fecha sem responder
        }
        e.reqs.push(req.clone());
        let (status, corpo) = tratar(&mut e, &req);
        if let Some((st, bytes, faixa, cai)) = e.resposta_binaria.take() {
            drop(e);
            let faixa = faixa.map_or(String::new(), |f| format!("Content-Range: {f}\r\n"));
            let cab = format!(
                "HTTP/1.1 {st} X\r\n{faixa}Content-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                // Cai no meio: promete o total e entrega menos.
                if cai { bytes.len() + 1 } else { bytes.len() }
            );
            let _ = s.write_all(cab.as_bytes());
            let _ = s.write_all(&bytes);
            let _ = s.flush();
            return;
        }
        (status, corpo, e.retry_after)
    };
    let extra = match (status, retry_after) {
        (429, Some(n)) => format!("Retry-After: {n}\r\n"),
        _ => String::new(),
    };
    let resp = if status == 204 {
        "HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n".to_string()
    } else {
        format!(
            "HTTP/1.1 {status} X\r\n{extra}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{corpo}",
            corpo.len()
        )
    };
    let _ = s.write_all(resp.as_bytes());
    let _ = s.flush();
}

fn erro(status: u16, codigo: &str, msg: &str) -> (u16, String) {
    (status, json!({"code": codigo, "message": msg}).to_string())
}

fn decodificar(s: &str) -> String {
    let b = s.as_bytes();
    let mut o = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16)
        {
            o.push(v);
            i += 3;
            continue;
        }
        o.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&o).to_string()
}

fn base64_dec(s: &str) -> Vec<u8> {
    let val = |c: u8| match c {
        b'A'..=b'Z' => c - b'A',
        b'a'..=b'z' => c - b'a' + 26,
        b'0'..=b'9' => c - b'0' + 52,
        b'+' => 62,
        b'/' => 63,
        _ => 255,
    };
    let mut o = Vec::new();
    let mut acc = 0u32;
    let mut bits = 0;
    for c in s.bytes().filter(|c| *c != b'=') {
        acc = (acc << 6) | u32::from(val(c));
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            o.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    o
}

fn tratar(e: &mut Estado, req: &Req) -> (u16, String) {
    if req.caminho == "/v1/oauth/token" {
        let basico = req
            .cab
            .get("authorization")
            .and_then(|a| a.strip_prefix("Basic "))
            .map(|b| String::from_utf8_lossy(&base64_dec(b)).to_string())
            .unwrap_or_default();
        let (id, seg) = basico.split_once(':').unwrap_or_default();
        let ok = req.corpo.contains("grant_type=client_credentials")
            && decodificar(id) == e.client_id
            && decodificar(seg) == e.segredo;
        if !ok {
            return (401, json!({"error": "invalid_client"}).to_string());
        }
        e.emitidos += 1;
        let t = format!("tok-{}", e.emitidos);
        e.tokens.push(t.clone());
        return (
            200,
            json!({"access_token": t, "token_type": "Bearer", "expires_in": e.expira_em,
                   "scope": "alerts.publish alerts.resolve screens.publish actions.consume shares.consume tags.publish"})
            .to_string(),
        );
    }
    let bearer = req
        .cab
        .get("authorization")
        .and_then(|a| a.strip_prefix("Bearer "))
        .unwrap_or_default();
    if !e.tokens.iter().any(|t| t == bearer) {
        return erro(
            401,
            "UNAUTHENTICATED",
            "Missing, invalid or expired service credential.",
        );
    }
    if let Some(s) = e.falhar_proximas.pop_front() {
        return erro(s, "INTERNAL_ERROR", "Internal error.");
    }
    let prefixo = "/v1/plugins/br.chico.dag/";
    let Some(resto) = req.caminho.strip_prefix(prefixo) else {
        return erro(
            403,
            "PLUGIN_FORBIDDEN",
            "Credential is not valid for this plugin.",
        );
    };
    let corpo: Value = serde_json::from_str(&req.corpo).unwrap_or(Value::Null);
    if let (Some(tela_id), "PUT") = (resto.strip_prefix("screens/"), req.metodo.as_str()) {
        let erros = erros_do_schema(&e.tela_v, &corpo);
        if !erros.is_empty() {
            return erro(400, "VALIDATION_ERROR", &erros.join("; "));
        }
        if corpo["screenId"] != tela_id {
            return erro(400, "VALIDATION_ERROR", "screenId in path and body differ.");
        }
        let v = corpo["version"].as_u64().unwrap_or(0);
        if let Some((atual, conteudo)) = e.telas.get(tela_id) {
            if v == *atual && *conteudo == corpo {
                return (200, json!({"screenId": tela_id, "version": v}).to_string());
            }
            if v <= *atual {
                return erro(
                    409,
                    "STALE_VERSION",
                    &format!("Version must be greater than {atual}."),
                );
            }
        }
        e.telas.insert(tela_id.to_string(), (v, corpo));
        return (200, json!({"screenId": tela_id, "version": v}).to_string());
    }
    if resto == "alerts" && req.metodo == "POST" {
        let erros = erros_do_schema(&e.alerta_v, &corpo);
        if !erros.is_empty() {
            return erro(400, "VALIDATION_ERROR", &erros.join("; "));
        }
        let event_id = corpo["eventId"].as_str().unwrap_or_default().to_string();
        if req.cab.get("idempotency-key") != Some(&event_id) {
            return erro(
                400,
                "VALIDATION_ERROR",
                "Idempotency-Key must equal eventId.",
            );
        }
        if let Some(a) = e.alertas.iter().find(|a| a.event_id == event_id) {
            if a.resolvido {
                return erro(409, "ALREADY_RESOLVED", "Alert already resolved.");
            }
            return (
                200,
                json!({"alertId": a.alert_id, "deduplicated": true}).to_string(),
            );
        }
        let alert_id = format!("al_{}", e.alertas.len() + 1);
        e.alertas.push(AlertaFalso {
            event_id,
            alert_id: alert_id.clone(),
            resolvido: false,
            corpo,
        });
        return (
            201,
            json!({"alertId": alert_id, "deduplicated": false, "requestId": "r"}).to_string(),
        );
    }
    if let Some(id) = resto
        .strip_prefix("alerts/")
        .and_then(|r| r.strip_suffix("/resolve"))
    {
        return match e.alertas.iter_mut().find(|a| a.alert_id == id) {
            Some(a) => {
                a.resolvido = true;
                (
                    200,
                    json!({"alert": {"alertId": id, "state": "resolved"}}).to_string(),
                )
            }
            None => erro(404, "NOT_FOUND", "Alert not found."),
        };
    }
    // ------------------------------------------------------------------ Caixa de Entrada
    let (rota, _query) = resto.split_once('?').unwrap_or((resto, ""));
    if rota == "shares/next" && req.metodo == "GET" {
        let reentregar = e.reentregar;
        let proximo = e
            .envios
            .iter_mut()
            .find(|x| x.estado == "pending" || (reentregar && x.estado == "delivered"));
        return match proximo {
            Some(x) => {
                x.estado = "delivered".into();
                x.entregas += 1;
                x.registro["state"] = json!("delivered");
                x.registro["deliveryCount"] = json!(x.entregas);
                (
                    200,
                    json!({"share": x.registro, "requestId": "r"}).to_string(),
                )
            }
            None => (204, String::new()),
        };
    }
    if let Some(id) = rota
        .strip_prefix("shares/")
        .and_then(|r| r.strip_suffix("/file"))
        && req.metodo == "GET"
    {
        let entregue = e
            .envios
            .iter()
            .any(|x| x.registro["shareId"] == id && x.estado == "delivered");
        let Some(bytes) = e.arquivos.get(id).cloned().filter(|_| entregue) else {
            return erro(404, "NOT_FOUND", "Share file not found.");
        };
        let de: usize = req
            .cab
            .get("range")
            .and_then(|r| r.strip_prefix("bytes="))
            .and_then(|r| r.split('-').next())
            .and_then(|n| n.parse().ok())
            .filter(|_| !e.ignorar_range)
            .unwrap_or(0);
        if de > bytes.len() {
            return erro(416, "RANGE_NOT_SATISFIABLE", "Range not satisfiable.");
        }
        let (status, faixa) = if de > 0 {
            (
                206,
                Some(format!("bytes {de}-{}/{}", bytes.len() - 1, bytes.len())),
            )
        } else {
            (200, None)
        };
        let mut corpo_bin = bytes[de..].to_vec();
        let cai = if let Some(n) = e.cortar_arquivo_em.take() {
            corpo_bin.truncate(n);
            true
        } else {
            false
        };
        e.resposta_binaria = Some((status, corpo_bin, faixa, cai));
        return (200, String::new());
    }
    if let Some(id) = rota
        .strip_prefix("shares/")
        .and_then(|r| r.strip_suffix("/ack"))
    {
        let erros = erros_do_schema(&e.ack_v, &corpo);
        if !erros.is_empty() {
            return erro(400, "VALIDATION_ERROR", &erros.join("; "));
        }
        if e.falhar_acks > 0 {
            e.falhar_acks -= 1;
            return erro(500, "INTERNAL_ERROR", "Internal error.");
        }
        let Some(x) = e.envios.iter_mut().find(|x| x.registro["shareId"] == id) else {
            return erro(404, "NOT_FOUND", "Share not found.");
        };
        let desfecho = corpo["outcome"].as_str().unwrap_or_default().to_string();
        if x.estado == "confirmed" || x.estado == "rejected" {
            if x.estado == desfecho {
                return (200, json!({"share": x.registro}).to_string());
            }
            return erro(
                409,
                "IDEMPOTENCY_CONFLICT",
                "Share already has a different outcome.",
            );
        }
        x.estado = desfecho;
        x.mensagem = corpo["message"].as_str().map(str::to_string);
        x.registro["state"] = json!(x.estado);
        let registro = x.registro.clone();
        // O ack apaga o arquivo (ADR-0017 do Hub).
        e.arquivos.remove(id);
        return (200, json!({"share": registro}).to_string());
    }
    if rota == "tags" && req.metodo == "PUT" {
        let erros = erros_do_schema(&e.tags_v, &corpo);
        if !erros.is_empty() {
            return erro(400, "VALIDATION_ERROR", &erros.join("; "));
        }
        let lista: Vec<String> = corpo["tags"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t.as_str().unwrap().to_string())
            .collect();
        let mut minusculas: Vec<String> = lista.iter().map(|t| t.to_lowercase()).collect();
        minusculas.sort();
        minusculas.dedup();
        if minusculas.len() != lista.len() {
            return erro(
                400,
                "VALIDATION_ERROR",
                "Tags must be unique ignoring case.",
            );
        }
        e.tags = Some(lista);
        e.publicacoes_de_tags += 1;
        return (
            200,
            json!({"tags": corpo["tags"], "updatedAt": "2026-12-01T00:00:00Z"}).to_string(),
        );
    }
    // ------------------------------------------------------------------------------ Ações
    if rota == "actions/next" && req.metodo == "GET" {
        return match e.acoes.pop_front() {
            Some(a) => (200, json!({"action": a, "requestId": "r"}).to_string()),
            None => (204, String::new()),
        };
    }
    if let Some(id) = rota
        .strip_prefix("actions/")
        .and_then(|r| r.strip_suffix("/result"))
    {
        let ok = corpo["ok"].is_boolean()
            && corpo
                .get("message")
                .is_none_or(|m| m.as_str().is_some_and(|m| m.chars().count() <= 200));
        if !ok {
            return erro(400, "VALIDATION_ERROR", "invalid result");
        }
        if let Some(tela) = corpo.get("screen") {
            let erros = erros_do_schema(&e.tela_efemera_v, tela);
            if !erros.is_empty() || corpo["ok"] != true || req.corpo.len() > 64 * 1024 + 1024 {
                return erro(400, "VALIDATION_ERROR", &erros.join("; "));
            }
        }
        e.resultados.push((id.to_string(), corpo));
        return (200, json!({"requestId": "r"}).to_string());
    }
    erro(404, "NOT_FOUND", "Route not found.")
}

// ------------------------------------------------------------------------ dados de teste

pub fn execucao(id: i64, estado: EstadoExecucao, detalhe: &str, raizes: &[&str]) -> StatusExecucao {
    StatusExecucao {
        id: ExecucaoId(id),
        modo: ModoVarredura::FastScan,
        estado,
        etapa: None,
        itens_processados: 0,
        erros: u64::from(detalhe == "concluida_com_erros" || estado == EstadoExecucao::Falhou) * 3,
        estado_detalhe: detalhe.into(),
        raizes: raizes.iter().map(ToString::to_string).collect(),
        iniciada_em: 1_796_000_000 + id * 100,
        encerrada_em: (estado != EstadoExecucao::EmAndamento).then_some(1_796_000_050 + id * 100),
        pastas: 10,
        arquivos: 1234,
        especiais: 0,
        bytes_logicos: 5 * 1024 * 1024 * 1024,
        ignorados: 0,
        hash: None,
        retomando: false,
    }
}

pub fn com_hash(mut e: StatusExecucao, feitos: u64, pendentes: u64) -> StatusExecucao {
    e.hash = Some(StatusHash {
        em_andamento: true,
        arquivos_hasheados: feitos,
        arquivos_pendentes: pendentes,
        arquivos_com_erro: 0,
        bytes_hasheados: feitos * 1000,
        bytes_pendentes: pendentes * 1000,
        bytes_por_seg: Some(1_000_000),
        discos: Vec::new(),
    });
    e
}

pub fn pedido(id: i64, tipo: &str, objeto: &str) -> PedidoInfo {
    PedidoInfo {
        id,
        tipo: tipo.into(),
        arquivo: Some(id),
        objeto: Some(objeto.into()),
        motivo: "senha necessária".into(),
        estado: "aberto".into(),
        criado_em: 1_796_000_000,
        resolvido_em: None,
    }
}

pub fn biblioteca(papel: PapelRegistro, nome: &str, livros: i64) -> BibliotecaInfo {
    BibliotecaInfo {
        id: 1,
        caminho: format!("/livros/{nome}"),
        papel,
        nome: nome.into(),
        estado: "ok".into(),
        versao_calibre: None,
        library_uuid: None,
        livros,
        formatos: livros * 2,
        ultima_sincronizacao: Some(1_796_000_000),
        ultimo_resultado: None,
    }
}

pub fn resumo(pendentes: i64) -> ResumoBiblioteca {
    ResumoBiblioteca {
        de: 0,
        ate: 1,
        alertas_por_tipo: Vec::new(),
        livros_novos_na_fila: 0,
        fila: ContagemFila {
            pendentes,
            em_andamento: 2,
            concluidos: 100,
            falhos: 1,
            excecoes: 0,
            aguardando_ia: 0,
        },
        revisoes_pendentes: 4,
        candidatos_duplicidade_abertos: 7,
        bytes_recuperaveis_exatos: 3 * 1024 * 1024 * 1024,
        alertas_nao_vistos: 2,
        jobs_concluidos_periodo: 0,
        classificados_periodo: 0,
        decisoes_periodo: 0,
        duplicatas_periodo: 0,
        duplicatas_exatas_periodo: 0,
    }
}

pub fn job(id: u64, tipo: TipoJob, estado: EstadoJob) -> JobInfo {
    JobInfo {
        id,
        tipo,
        origem: OrigemJob::Cli,
        raizes: Vec::new(),
        estado,
        execucao: None,
        etapa: Some("hash completo".into()),
        progresso: Vec::new(),
        criado_em: 1_796_000_000,
        passo: None,
        agente_pid: None,
    }
}
