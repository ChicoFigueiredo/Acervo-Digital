//! Pedidos pelo IA Hub (ADR 0018): a Capacidade do Hub no lugar de um servidor local.
//!
//! Dois modos. **Síncrono**: `POST /v1/chat/completions` no miolo, como um servidor
//! OpenAI-compatível. **Jobs** (padrão, para a varredura): `POST /v1/jobs` com uma
//! `Idempotency-Key` derivada do próprio pedido, espera o fim consultando `GET /v1/jobs/{id}`,
//! lê o resultado e confirma (`ack`). O `job_id` vai para um Diário em disco antes da espera: se o
//! agente reiniciar no meio, o mesmo pedido retoma o job que já existe em vez de enviar outro. Mesmo
//! sem o Diário, a chave de idempotência faz o Hub devolver o mesmo job.
//!
//! Todo pedido leva `X-IA-Hub-Transbordo: proibir`: o texto dos livros nunca vai para a nuvem,
//! qualquer que seja a política do projeto no Hub.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Como falar com o Hub.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ModoHub {
    /// `/v1/jobs`: entra na fila do Hub, sobrevive a reinícios (varredura em lote).
    #[default]
    Jobs,
    /// `/v1/chat/completions`: resposta na mesma conexão (uso interativo).
    Sincrono,
}

/// Perfil que fala com o IA Hub. Com ele, `PerfilModelo::nome` é a Capacidade (`llm-visao`) e
/// `endpoint` a URL do miolo (`http://100.82.105.82:8010`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ViaHub {
    #[serde(default)]
    pub modo: ModoHub,
    /// Variável de ambiente com a chave do projeto no miolo (`ihk_...`), usada quando a
    /// configuração do cliente não traz uma (CLI e benchmark). Padrão: [`CHAVE_ENV_PADRAO`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chave_env: Option<String>,
}

/// Variável de ambiente padrão da chave do Hub.
pub const CHAVE_ENV_PADRAO: &str = "DAG_IA_HUB_CHAVE";
/// Cabeçalho do Hub que proíbe o Transbordo para a nuvem neste pedido.
pub const CABECALHO_TRANSBORDO: &str = "X-IA-Hub-Transbordo";

/// Entradas mais velhas que isso saem do Diário (o Hub já terá expirado o job).
const VALIDADE_S: u64 = 7 * 86_400;

/// Estado de um pedido no Diário.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Entrada {
    /// Job em andamento no Hub (`None` = nenhum: o próximo envio cria um).
    #[serde(default)]
    pub job: Option<String>,
    /// Jobs desse pedido que já falharam: muda a chave de idempotência, senão o Hub devolveria
    /// o mesmo job falho.
    #[serde(default)]
    pub falhas: u32,
    #[serde(default)]
    pub desde: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Diario {
    #[serde(default)]
    jobs: BTreeMap<String, Entrada>,
}

/// Uma trava para todo o processo: o Diário é pequeno e as escritas são raras.
static TRAVA: Mutex<()> = Mutex::new(());
/// Diário em memória quando não há arquivo (CLI, testes).
static MEMORIA: Mutex<BTreeMap<String, Entrada>> = Mutex::new(BTreeMap::new());

fn agora_s() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Identidade estável de um pedido (corpo inteiro, com modelo, mensagens e esquema).
pub(crate) fn hash_pedido(corpo: &str) -> String {
    blake3::hash(corpo.as_bytes()).to_hex()[..32].to_owned()
}

/// Chave de idempotência do Hub para a enésima tentativa desse pedido.
pub(crate) fn chave_idempotencia(hash: &str, falhas: u32) -> String {
    format!("dag-{hash}-{falhas}")
}

fn ler(p: &Path) -> Diario {
    let mut d: Diario = std::fs::read_to_string(p)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    let limite = agora_s().saturating_sub(VALIDADE_S);
    d.jobs.retain(|_, e| e.desde >= limite);
    d
}

fn gravar(p: &Path, d: &Diario) -> std::io::Result<()> {
    let tmp = p.with_extension("tmp");
    let txt = serde_json::to_string_pretty(d).map_err(std::io::Error::other)?;
    std::fs::write(&tmp, txt)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, p)
}

/// O que o Diário sabe desse pedido (ou uma entrada nova).
pub(crate) fn consultar(diario: Option<&Path>, hash: &str) -> Entrada {
    let _g = TRAVA
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let achada = match diario {
        Some(p) => ler(p).jobs.remove(hash),
        None => MEMORIA
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(hash)
            .cloned(),
    };
    achada.unwrap_or_else(|| Entrada {
        desde: agora_s(),
        ..Entrada::default()
    })
}

/// Grava (`Some`) ou tira (`None`) a entrada do pedido.
///
/// # Errors
/// Falha ao gravar o arquivo do Diário.
pub(crate) fn anotar(
    diario: Option<&Path>,
    hash: &str,
    entrada: Option<&Entrada>,
) -> std::io::Result<()> {
    let _g = TRAVA
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match diario {
        Some(p) => {
            let mut d = ler(p);
            match entrada {
                Some(e) => d.jobs.insert(hash.to_owned(), e.clone()),
                None => d.jobs.remove(hash),
            };
            gravar(p, &d)
        }
        None => {
            let mut m = MEMORIA
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match entrada {
                Some(e) => m.insert(hash.to_owned(), e.clone()),
                None => m.remove(hash),
            };
            Ok(())
        }
    }
}

/// Jobs ainda abertos no Diário (para `estado` e diagnóstico).
#[must_use]
pub fn jobs_abertos(diario: &Path) -> usize {
    let _g = TRAVA
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    ler(diario)
        .jobs
        .values()
        .filter(|e| e.job.is_some())
        .count()
}

/// Domínio MagicDNS da tailnet do usuário. Só nomes `<máquina>.` deste domínio passam: um `*.ts.net`
/// de outra tailnet pode ser público (Tailscale Funnel) e levaria o texto dos livros para a máquina
/// de um terceiro. Se a tailnet mudar, troque aqui ou use o IP `100.x` (que sempre serve).
pub const DOMINIO_TAILNET: &str = "tailaf0880.ts.net";

/// O endereço do Hub fica na rede do usuário? Aceita loopback, faixas privadas (RFC 1918), a
/// faixa CGNAT da Tailscale (`100.64.0.0/10`) e nomes MagicDNS da própria tailnet
/// (`<máquina>.`[`DOMINIO_TAILNET`]). Nada de internet.
#[must_use]
pub fn endpoint_privado(url: &str) -> bool {
    let Some(resto) = url.trim().strip_prefix("http://") else {
        return false;
    };
    let autoridade = resto.split(['/', '?', '#']).next().unwrap_or("");
    if autoridade.is_empty()
        || autoridade
            .chars()
            .any(|c| c == '@' || c == '\\' || c.is_whitespace() || c.is_control())
    {
        return false;
    }
    if crate::cliente::endpoint_e_loopback(url) {
        return true;
    }
    let host = match autoridade.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()) => h,
        Some(_) => return false,
        None => autoridade,
    };
    if let Ok(std::net::IpAddr::V4(ip)) = host.parse::<std::net::IpAddr>() {
        let [a, b, ..] = ip.octets();
        return ip.is_private() || (a == 100 && (64..128).contains(&b));
    }
    let h = host.to_ascii_lowercase();
    let Some(maquina) = h
        .strip_suffix(DOMINIO_TAILNET)
        .and_then(|m| m.strip_suffix('.'))
    else {
        return false;
    };
    !maquina.is_empty()
        && maquina.len() <= 63
        && !maquina.starts_with('-')
        && !maquina.ends_with('-')
        && maquina
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-')
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn so_enderecos_da_rede_do_usuario() {
        for ok in [
            "http://127.0.0.1:8010",
            "http://100.82.105.82:8010",
            "http://192.168.0.10:8010/",
            "http://cerebro.tailaf0880.ts.net:8010",
            "http://10.0.0.2",
        ] {
            assert!(endpoint_privado(ok), "{ok}");
        }
        for nao in [
            "https://100.82.105.82:8010",
            "http://8.8.8.8:8010",
            "http://100.128.0.1:8010",
            "http://api.openai.com",
            "http://evil.ts.net.example.com",
            "http://x@100.82.105.82:8010",
            "http://ts.net",
            "http://100.82.105.82:abc",
            // Outras tailnets (podem ser públicas pelo Funnel) e imitações do domínio.
            "http://maquina.tail1234.ts.net",
            "http://cerebro.ts.net",
            "http://tailaf0880.ts.net",
            "http://xtailaf0880.ts.net",
            "http://a.b.tailaf0880.ts.net",
            "http://cerebro.tailaf0880.ts.net.evil.com",
        ] {
            assert!(!endpoint_privado(nao), "{nao}");
        }
    }

    #[test]
    fn diario_guarda_retoma_e_esquece() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("diario.json");
        let mut e = consultar(Some(&p), "h1");
        assert_eq!(e.job, None);
        e.job = Some("job_1".into());
        anotar(Some(&p), "h1", Some(&e)).unwrap();
        assert_eq!(jobs_abertos(&p), 1);
        // "reinício": lido de novo do arquivo
        assert_eq!(consultar(Some(&p), "h1").job.as_deref(), Some("job_1"));
        anotar(Some(&p), "h1", None).unwrap();
        assert_eq!(consultar(Some(&p), "h1").job, None);
        assert_eq!(jobs_abertos(&p), 0);
    }

    #[test]
    fn chave_muda_a_cada_falha_e_e_estavel() {
        let h = hash_pedido("{\"a\":1}");
        assert_eq!(h, hash_pedido("{\"a\":1}"));
        assert_ne!(chave_idempotencia(&h, 0), chave_idempotencia(&h, 1));
    }
}
