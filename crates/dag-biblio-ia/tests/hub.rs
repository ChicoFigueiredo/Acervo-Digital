//! Cliente pelo IA Hub (ADR 0018): jobs com Diário, retomada após reinício, falha e síncrono.
#![allow(clippy::unwrap_used)]

mod comum;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use comum::{Falso, Resp, chat_openai};
use dag_biblio_ia::{
    ClienteLlm, ConfigCliente, ErroIa, Mensagem, ModoHub, PapelModelo, PerfilModelo, ViaHub,
};
use serde_json::json;

fn perfil(endpoint: &str, modo: ModoHub) -> PerfilModelo {
    let mut p = PerfilModelo::ollama("llm-visao", false, PapelModelo::Primario);
    p.backend = dag_biblio_ia::Backend::OpenAi;
    p.endpoint = endpoint.to_owned();
    p.hub = Some(ViaHub {
        modo,
        chave_env: None,
    });
    p
}

fn cfg(diario: Option<std::path::PathBuf>) -> ConfigCliente {
    ConfigCliente {
        timeout: Duration::from_secs(5),
        tentativas: 1,
        chave_api: Some("ihk_teste".into()),
        diario_hub: diario,
        espera_job: Duration::from_secs(10),
        ..ConfigCliente::default()
    }
}

fn msgs() -> Vec<Mensagem> {
    vec![Mensagem::usuario("Classifique o livro.")]
}

/// Hub falso: o job fica `running` nas primeiras `consultas_ate_fim` consultas e depois termina
/// com `fim` (`succeeded` ou `failed`).
fn hub(consultas_ate_fim: usize, fim: &'static str) -> (Falso, Arc<AtomicUsize>) {
    let n = Arc::new(AtomicUsize::new(0));
    let envios = Arc::new(AtomicUsize::new(0));
    let n2 = n.clone();
    let f = Falso::novo(move |c, _| match c {
        "/v1/jobs" => {
            let k = envios.fetch_add(1, Ordering::SeqCst) + 1;
            Some(Resp::Json(
                202,
                json!({"id": format!("job_{k}"), "status": "queued"}).to_string(),
            ))
        }
        c if c.ends_with("/result") => Some(chat_openai("{\"ok\":true}")),
        c if c.ends_with("/ack") => Some(Resp::Json(200, "{}".into())),
        c if c.starts_with("/v1/jobs/") => {
            let i = n2.fetch_add(1, Ordering::SeqCst);
            let status = if i < consultas_ate_fim {
                "running"
            } else {
                fim
            };
            Some(Resp::Json(
                200,
                json!({"id": &c[9..], "status": status,
                       "error": {"message": "llama-swap respondeu 500"}})
                .to_string(),
            ))
        }
        "/v1/models" => Some(Resp::Json(
            200,
            json!({"data": [{"id": "llm-visao"}]}).to_string(),
        )),
        _ => None,
    });
    (f, n)
}

#[test]
fn job_envia_espera_le_resultado_e_confirma() {
    let (f, _) = hub(2, "succeeded");
    let dir = tempfile::tempdir().unwrap();
    let diario = dir.path().join("cat.ia-hub-jobs.json");
    let c = ClienteLlm::novo(
        perfil(&f.endpoint, ModoHub::Jobs),
        cfg(Some(diario.clone())),
    )
    .unwrap();
    let r = c.chat(&msgs(), None, &[]).unwrap();
    assert_eq!(r.conteudo, "{\"ok\":true}");
    assert_eq!(f.contagem("/v1/jobs"), 1);
    assert_eq!(f.contagem("/v1/jobs/job_1/ack"), 1);
    let pedido = f.ultimo_corpo("/v1/jobs");
    assert_eq!(pedido["model"], "llm-visao");
    assert_eq!(pedido["priority"], "batch");
    assert!(pedido["input"].get("model").is_none());
    assert_eq!(
        pedido["input"]["messages"][0]["content"],
        "Classifique o livro."
    );
    let cab = f.cabecalhos.lock().unwrap();
    let envio = &cab.iter().find(|(c, _)| c == "/v1/jobs").unwrap().1;
    assert!(envio.contains("idempotency-key: dag-"));
    assert!(envio.contains("authorization: bearer ihk_teste"));
    assert!(envio.contains("x-ia-hub-transbordo: proibir"));
    drop(cab);
    assert_eq!(dag_biblio_ia::hub::jobs_abertos(&diario), 0);
}

#[test]
fn reinicio_retoma_o_job_do_diario_sem_reenviar() {
    let dir = tempfile::tempdir().unwrap();
    let diario = dir.path().join("cat.ia-hub-jobs.json");
    // 1º processo: o job não termina dentro da espera; fica no Diário.
    let (f, _) = hub(usize::MAX, "succeeded");
    let mut c1 = cfg(Some(diario.clone()));
    c1.espera_job = Duration::from_millis(1200);
    let a = ClienteLlm::novo(perfil(&f.endpoint, ModoHub::Jobs), c1).unwrap();
    assert!(matches!(
        a.chat(&msgs(), None, &[]),
        Err(ErroIa::Timeout(_))
    ));
    assert_eq!(dag_biblio_ia::hub::jobs_abertos(&diario), 1);
    drop(a);
    // 2º processo (outro cliente, mesmo Diário, mesmo pedido): consulta o job_1, não envia outro.
    let (g, _) = hub(0, "succeeded");
    let b = ClienteLlm::novo(
        perfil(&g.endpoint, ModoHub::Jobs),
        cfg(Some(diario.clone())),
    )
    .unwrap();
    let r = b.chat(&msgs(), None, &[]).unwrap();
    assert_eq!(r.conteudo, "{\"ok\":true}");
    assert_eq!(
        g.contagem("/v1/jobs"),
        0,
        "não pode reenviar o que já está no Hub"
    );
    assert_eq!(g.contagem("/v1/jobs/job_1/result"), 1);
    assert_eq!(dag_biblio_ia::hub::jobs_abertos(&diario), 0);
}

#[test]
fn job_falho_vira_erro_e_a_proxima_tentativa_usa_outra_chave() {
    let (f, _) = hub(0, "failed");
    let dir = tempfile::tempdir().unwrap();
    let diario = dir.path().join("d.json");
    let c = ClienteLlm::novo(perfil(&f.endpoint, ModoHub::Jobs), cfg(Some(diario))).unwrap();
    let e = c.chat(&msgs(), None, &[]).unwrap_err();
    assert!(matches!(e, ErroIa::Http { status: 502, .. }), "{e}");
    let _ = c.chat(&msgs(), None, &[]);
    let cab = f.cabecalhos.lock().unwrap();
    let chaves: Vec<String> = cab
        .iter()
        .filter(|(c, _)| c == "/v1/jobs")
        .filter_map(|(_, h)| {
            h.lines()
                .find_map(|l| l.strip_prefix("idempotency-key: ").map(str::to_owned))
        })
        .collect();
    assert_eq!(chaves.len(), 2);
    assert!(
        chaves[0].ends_with("-0") && chaves[1].ends_with("-1"),
        "{chaves:?}"
    );
}

#[test]
fn sincrono_usa_chat_completions_com_os_cabecalhos() {
    let f = Falso::novo(|c, _| (c == "/v1/chat/completions").then(|| chat_openai("{}")));
    let c = ClienteLlm::novo(perfil(&f.endpoint, ModoHub::Sincrono), cfg(None)).unwrap();
    c.chat(&msgs(), Some(&json!({"type": "object"})), &[])
        .unwrap();
    assert_eq!(f.contagem("/v1/jobs"), 0);
    let corpo = f.ultimo_corpo("/v1/chat/completions");
    assert_eq!(corpo["model"], "llm-visao");
    assert_eq!(corpo["response_format"]["type"], "json_schema");
    let cab = f.cabecalhos.lock().unwrap();
    assert!(cab[0].1.contains("x-ia-hub-transbordo: proibir"));
}

#[test]
fn capacidade_fora_do_projeto_e_modelo_ausente() {
    let f = Falso::novo(|c, _| {
        (c == "/v1/models")
            .then(|| Resp::Json(200, json!({"data": [{"id": "llm-rapido"}]}).to_string()))
    });
    let c = ClienteLlm::novo(perfil(&f.endpoint, ModoHub::Jobs), cfg(None)).unwrap();
    assert!(matches!(c.info_servidor(), Err(ErroIa::ModeloAusente(_))));
}

#[test]
fn hub_exige_chave_e_endereco_privado() {
    let mut sem_chave = cfg(None);
    sem_chave.chave_api = None;
    let mut p = perfil("http://100.82.105.82:8010", ModoHub::Jobs);
    p.hub.as_mut().unwrap().chave_env = Some("DAG_TESTE_VARIAVEL_QUE_NAO_EXISTE".into());
    assert!(matches!(
        ClienteLlm::novo(p, sem_chave),
        Err(ErroIa::Configuracao(_))
    ));
    assert!(matches!(
        ClienteLlm::novo(perfil("http://8.8.8.8:8010", ModoHub::Jobs), cfg(None)),
        Err(ErroIa::Endpoint(_))
    ));
    assert!(
        ClienteLlm::novo(
            perfil("http://cerebro.tailaf0880.ts.net:8010", ModoHub::Jobs),
            cfg(None)
        )
        .is_ok()
    );
}
