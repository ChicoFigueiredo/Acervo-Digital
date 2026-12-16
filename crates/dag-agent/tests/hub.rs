//! O agente publica a Tela no Hub (Gateway falso em loopback) quando há configuração e não faz
//! nada quando não há.
#![allow(clippy::unwrap_used)]

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dag_agent::{CofreHub, ConfigServidor, Servidor};
use dag_hub::{ConfigHub, Credencial, salvar};
use dag_scanner::Cofre;

struct CofreXor;
impl Cofre for CofreXor {
    fn disponivel(&self) -> bool {
        true
    }
    fn cifrar(&self, s: &str) -> Option<Vec<u8>> {
        Some(s.bytes().map(|b| b ^ 0x5a).collect())
    }
    fn decifrar(&self, b: &[u8]) -> Option<String> {
        String::from_utf8(b.iter().map(|x| x ^ 0x5a).collect()).ok()
    }
}

/// Gateway mínimo: token, e 200/201 para o resto; guarda (método, caminho, corpo).
struct Falso {
    url: String,
    reqs: Arc<Mutex<Vec<(String, String, String)>>>,
    parar: Arc<AtomicBool>,
}

impl Falso {
    fn iniciar() -> Self {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.set_nonblocking(true).unwrap();
        let url = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
        let reqs: Arc<Mutex<Vec<(String, String, String)>>> = Arc::default();
        let parar = Arc::new(AtomicBool::new(false));
        let (r, p) = (Arc::clone(&reqs), Arc::clone(&parar));
        std::thread::spawn(move || {
            while !p.load(Ordering::SeqCst) {
                let Ok((mut s, _)) = l.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                s.set_nonblocking(false).unwrap();
                s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let (cab, corpo_ini) = loop {
                    let n = s.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break (String::new(), 0);
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break (String::from_utf8_lossy(&buf[..i]).to_string(), i + 4);
                    }
                };
                let tam: usize = cab
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse().unwrap_or(0))
                    })
                    .unwrap_or(0);
                while buf.len() < corpo_ini + tam {
                    let n = s.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let mut p1 = cab.lines().next().unwrap_or_default().split(' ');
                let (m, c) = (
                    p1.next().unwrap_or_default().to_string(),
                    p1.next().unwrap_or_default().to_string(),
                );
                let corpo = String::from_utf8_lossy(&buf[corpo_ini.min(buf.len())..]).to_string();
                let resp = if c == "/v1/oauth/token" {
                    r#"{"access_token":"t","token_type":"Bearer","expires_in":300}"#
                } else {
                    r#"{"alertId":"al_1","deduplicated":false}"#
                };
                r.lock().unwrap().push((m, c, corpo));
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",
                    resp.len()
                );
            }
        });
        Self { url, reqs, parar }
    }

    fn contem(&self, m: &str, c: &str) -> Option<String> {
        self.reqs
            .lock()
            .unwrap()
            .iter()
            .find(|(mm, cc, _)| mm == m && cc == c)
            .map(|(_, _, b)| b.clone())
    }
}

impl Drop for Falso {
    fn drop(&mut self) {
        self.parar.store(true, Ordering::SeqCst);
    }
}

fn config(tmp: &tempfile::TempDir) -> (ConfigServidor, PathBuf) {
    let base = std::fs::canonicalize(tmp.path()).unwrap();
    let catalogo = base.join("dados/catalogo.sqlite");
    let mut cfg = ConfigServidor::novo(&catalogo, base.join("run/dag/agente.sock"));
    cfg.monitor = false;
    cfg.cofre_hub = Some(CofreHub(Arc::new(CofreXor)));
    (cfg, catalogo)
}

#[test]
fn agente_configurado_publica_a_tela_visao_geral() {
    let falso = Falso::iniciar();
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, catalogo) = config(&tmp);
    std::fs::create_dir_all(catalogo.parent().unwrap()).unwrap();
    salvar(
        &catalogo,
        ConfigHub {
            url: falso.url.clone(),
            plugin_id: "br.chico.dag".into(),
            client_id: "dag-agent".into(),
        },
        &Credencial::nova("segredo"),
        &CofreXor,
    )
    .unwrap();
    let srv = Servidor::iniciar(cfg).unwrap();
    let fim = Instant::now() + Duration::from_secs(30);
    let corpo = loop {
        if let Some(c) = falso.contem("PUT", "/v1/plugins/br.chico.dag/screens/visao-geral") {
            break c;
        }
        assert!(Instant::now() < fim, "o agente não publicou a Tela");
        std::thread::sleep(Duration::from_millis(50));
    };
    let tela: serde_json::Value = serde_json::from_str(&corpo).unwrap();
    assert_eq!(tela["screenId"], "visao-geral");
    assert!(tela["version"].as_u64().unwrap() > 0);
    // Veio das consultas do Catálogo: a seção de varredura e a de Chaves existem.
    assert!(
        corpo.contains("Varredura") && corpo.contains("Chaves"),
        "{corpo}"
    );
    srv.encerrar();
}

#[test]
fn agente_sem_configuracao_do_hub_nao_faz_chamada_nenhuma() {
    let falso = Falso::iniciar();
    let tmp = tempfile::tempdir().unwrap();
    let (cfg, _) = config(&tmp);
    let srv = Servidor::iniciar(cfg).unwrap();
    std::thread::sleep(Duration::from_secs(1));
    assert!(falso.reqs.lock().unwrap().is_empty());
    srv.encerrar();
}
