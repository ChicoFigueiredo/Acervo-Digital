//! Modo Hub (ADR 0010): chat síncrono no LiteLLM e transporte por jobs no miolo, contra um Hub
//! falso (servidor HTTP local com respostas roteirizadas). Nada aqui toca o Hub real.
#![allow(clippy::unwrap_used)]
mod comum;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use comum::{Falso, Req, Resp, campo, entrada_calculo, perfil_openai, saida};
use dag_biblio::Campo;
use dag_biblio_ia::hub::base_da_chave;
use dag_biblio_ia::{
    Classificador, ClienteLlm, ConfigCliente, ConfigIa, ConfigJobs, ErroIa, EstadoJobHub, JobHub,
    Mensagem, ModoTransporteHub, PapelModelo, PerfilHub, PerfilModelo, RegistroEmMemoria,
    RegistroJobsHub, config_cliente_do_perfil,
};
use serde_json::{Value, json};

const MODELO: &str = "llm-rapido";

fn env(n: &str) -> Option<String> {
    match n {
        "IA_HUB_CHAVE" => Some("sk-teste".into()),
        "IA_HUB_CHAVE_JOBS" => Some("ihk_teste".into()),
        _ => None,
    }
}

fn base_rapida() -> ConfigCliente {
    ConfigCliente {
        timeout: Duration::from_secs(5),
        tentativas: 1,
        espera_inicial: Duration::from_millis(5),
        ..ConfigCliente::default()
    }
}

fn perfil_hub(endpoint: &str, modo: ModoTransporteHub, url_jobs: Option<&str>) -> PerfilModelo {
    let mut p = perfil_openai(endpoint, MODELO, PapelModelo::Primario);
    p.hub = Some(Box::new(PerfilHub {
        modo,
        url_jobs: url_jobs.map(str::to_owned),
        ..PerfilHub::default()
    }));
    p
}

fn cliente_sincrono(f: &Falso) -> ClienteLlm {
    let p = perfil_hub(
        &format!("{}/v1", f.endpoint),
        ModoTransporteHub::Sincrono,
        None,
    );
    let cfg = config_cliente_do_perfil(&p, &base_rapida(), &env, None).unwrap();
    ClienteLlm::novo(p, cfg).unwrap()
}

fn cliente_jobs(
    f: &Falso,
    reg: &Arc<RegistroEmMemoria>,
    ajuste: impl FnOnce(&mut ConfigJobs),
) -> ClienteLlm {
    let p = perfil_hub(&f.endpoint, ModoTransporteHub::Jobs, Some(&f.endpoint));
    let registro: Arc<dyn RegistroJobsHub> = reg.clone();
    let mut cfg = config_cliente_do_perfil(&p, &base_rapida(), &env, Some(registro)).unwrap();
    let j = cfg.hub.as_mut().unwrap().jobs.as_mut().unwrap();
    j.intervalo_inicial = Duration::from_millis(5);
    j.intervalo_max = Duration::from_millis(20);
    j.espera_maxima = Duration::from_secs(10);
    ajuste(j);
    ClienteLlm::novo(p, cfg).unwrap()
}

fn msgs() -> Vec<Mensagem> {
    vec![Mensagem::sistema("s"), Mensagem::usuario("u")]
}

fn completion(conteudo: &str) -> String {
    json!({
        "model": "gpt-oss-20b-mxfp4",
        "choices": [{"message": {"role": "assistant", "content": conteudo,
                                 "reasoning_content": "pensando... {\"lixo\": true}"},
                     "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 90, "completion_tokens": 30}
    })
    .to_string()
}

fn json_resp(status: u16, v: &Value) -> Resp {
    Resp::Json(status, v.to_string())
}

fn job_json(id: &str, status: &str) -> Value {
    json!({"id": id, "object": "job", "status": status, "model": MODELO, "executed_on": "local"})
}

/// Chave de idempotência que o cliente usa para as mensagens de teste.
fn chave_de(c: &ClienteLlm, t: u32) -> String {
    let mut corpo = c.montar_corpo(&msgs(), None, &[]);
    corpo.as_object_mut().unwrap().remove("model");
    format!("{}-t{t}", base_da_chave(MODELO, &corpo))
}

/// Hub falso de um job só: o status devolve `sequencia` na ordem (o último valor se repete).
fn hub_de_um_job(sequencia: &'static [&'static str]) -> Falso {
    let leituras = AtomicUsize::new(0);
    Falso::novo_req(
        move |r: &Req| match (r.metodo.as_str(), r.caminho.as_str()) {
            ("POST", "/v1/jobs") => Some(Resp::JsonCab(
                202,
                job_json("job_1", "queued").to_string(),
                vec![],
            )),
            ("GET", "/v1/jobs/job_1") => {
                let i = leituras.fetch_add(1, Ordering::SeqCst);
                let st = sequencia[i.min(sequencia.len() - 1)];
                let mut j = job_json("job_1", st);
                if st == "failed" {
                    j["error"] = json!({"message": "engine_error: boom"});
                }
                Some(json_resp(200, &j))
            }
            ("GET", "/v1/jobs/job_1/result") => Some(Resp::JsonCab(
                200,
                completion("RESPOSTA"),
                vec![("X-IA-Hub-Executado-Em".into(), "local".into())],
            )),
            ("POST", "/v1/jobs/job_1/ack") => Some(json_resp(200, &job_json("job_1", "succeeded"))),
            _ => Some(Resp::Json(
                404,
                "{\"error\":{\"code\":\"job_not_found\"}}".into(),
            )),
        },
    )
}

// ---------------------------------------------------------------------------------------------
// Modo síncrono (LiteLLM)
// ---------------------------------------------------------------------------------------------

fn saida_boa() -> String {
    saida(json!({
        "titulo": campo(json!("Cálculo Volume 1"), 1.0, 3, "CÁLCULO\nVolume 1"),
        "isbn": campo(json!("978-85-359-0277-8"), 1.0, 3, "ISBN 978-85-359-0277-8")
    }))
}

#[test]
fn sincrono_envia_chave_e_transbordo_ignora_raciocinio_e_nao_pergunta_props() {
    let f = Falso::novo_req(|r| {
        (r.caminho == "/v1/chat/completions").then(|| {
            Resp::JsonCab(
                200,
                completion(&saida_boa()),
                vec![("X-IA-Hub-Executado-Em".into(), "local".into())],
            )
        })
    });
    let c = cliente_sincrono(&f); // endpoint COM /v1: não pode virar /v1/v1
    let cls = Classificador::novo(c, None);
    let r = cls.classificar(&entrada_calculo());

    let req = &f.reqs("POST", "/v1/chat/completions")[0];
    assert_eq!(req.cabecalhos["authorization"], "Bearer sk-teste");
    assert_eq!(req.cabecalhos["x-ia-hub-transbordo"], "proibir");
    assert_eq!(req.corpo["model"], MODELO);
    assert_eq!(req.corpo["temperature"], 0);
    assert_eq!(req.corpo["response_format"]["type"], "json_schema");

    // `reasoning_content` nunca chega ao validador: só `content` virou valor.
    let titulo = r.valores.iter().find(|v| v.campo == Campo::Titulo).unwrap();
    assert_eq!(titulo.valor.as_deref(), Some("Cálculo Volume 1"));
    let reg = &r.registros[0];
    assert!(!reg.resposta_bruta.as_deref().unwrap().contains("pensando"));

    // Proveniência sem /props nem /v1/models.
    assert_eq!(f.contagem("/props"), 0);
    assert_eq!(f.contagem("/v1/models"), 0);
    assert_eq!(f.contagem("/api/show"), 0);
    let info = reg.info_servidor.as_ref().unwrap();
    assert_eq!(reg.modelo, MODELO);
    assert_eq!(info.modelo_id.as_deref(), Some(MODELO));
    assert_eq!(info.executado_em.as_deref(), Some("local"));
    assert_eq!(info.modelo_reportado.as_deref(), Some("gpt-oss-20b-mxfp4"));
    assert!(info.versao_servidor.as_deref().unwrap().contains("ia-hub"));
    assert_eq!(
        info.multimodal,
        Some(false),
        "sem Capacidade de visão homologada"
    );
}

#[test]
fn sincrono_com_endpoint_sem_v1_tambem_funciona() {
    let f = Falso::novo(|c, _| {
        (c == "/v1/chat/completions").then(|| Resp::Json(200, completion("ok")))
    });
    let p = perfil_hub(&f.endpoint, ModoTransporteHub::Sincrono, None);
    let cfg = config_cliente_do_perfil(&p, &base_rapida(), &env, None).unwrap();
    let r = ClienteLlm::novo(p, cfg)
        .unwrap()
        .chat(&msgs(), None, &[])
        .unwrap();
    assert_eq!(r.conteudo, "ok");
}

#[test]
fn sem_chave_a_config_do_hub_falha_sem_vazar_nada() {
    let p = perfil_hub("http://127.0.0.1:1", ModoTransporteHub::Sincrono, None);
    let vazio = |_: &str| None;
    let e = config_cliente_do_perfil(&p, &base_rapida(), &vazio, None).unwrap_err();
    let t = e.to_string();
    assert!(matches!(e, ErroIa::Configuracao(_)));
    assert!(t.contains("IA_HUB_CHAVE"), "{t}");

    let pj = perfil_hub(
        "http://127.0.0.1:1",
        ModoTransporteHub::Jobs,
        Some("http://127.0.0.1:2"),
    );
    let e = config_cliente_do_perfil(&pj, &base_rapida(), &vazio, None).unwrap_err();
    assert!(e.to_string().contains("IA_HUB_CHAVE_JOBS"));
    // Jobs sem url do miolo.
    let pj = perfil_hub("http://127.0.0.1:1", ModoTransporteHub::Jobs, None);
    assert!(config_cliente_do_perfil(&pj, &base_rapida(), &env, None).is_err());
}

#[test]
fn raciocinio_que_estoura_o_limite_vira_saida_truncada() {
    let f = Falso::novo(|c, _| {
        (c == "/v1/chat/completions").then(|| {
            Resp::Json(
                200,
                json!({"choices": [{"message": {"role": "assistant", "content": null,
                       "reasoning_content": "pensando sem parar"}, "finish_reason": "length"}]})
                .to_string(),
            )
        })
    });
    let e = cliente_sincrono(&f).chat(&msgs(), None, &[]).unwrap_err();
    assert!(matches!(e, ErroIa::SaidaTruncada), "{e:?}");
}

#[test]
fn hub_fora_do_ar_e_erro_sem_cair_para_outro_endpoint() {
    // Porta fechada: o Hub "caiu".
    let morta = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", l.local_addr().unwrap())
    };
    // Um "Ollama local" que NÃO pode ser consultado.
    let local = Falso::novo(|_, _| Some(Resp::Json(200, completion(&saida_boa()))));
    let p = perfil_hub(&morta, ModoTransporteHub::Sincrono, None);
    let cfg = config_cliente_do_perfil(&p, &base_rapida(), &env, None).unwrap();
    let c = ClienteLlm::novo(p, cfg).unwrap();
    let e = c.chat(&msgs(), None, &[]).unwrap_err();
    assert!(matches!(e, ErroIa::Transporte(_)), "{e:?}");

    let r = Classificador::novo(c, None).classificar(&entrada_calculo());
    assert!(r.registros[0].erro.is_some());
    assert!(
        r.valores
            .iter()
            .all(|v| v.valor.is_none() && v.lista.is_empty())
    );
    assert!(!r.revisao_humana.is_empty(), "vira revisão humana");
    assert!(
        local.requisicoes.lock().unwrap().is_empty(),
        "nenhum fallback"
    );
}

// ---------------------------------------------------------------------------------------------
// Modo jobs
// ---------------------------------------------------------------------------------------------

#[test]
fn jobs_envia_espera_busca_resultado_e_confirma() {
    let f = hub_de_um_job(&["queued", "running", "succeeded"]);
    let reg = Arc::new(RegistroEmMemoria::novo());
    let c = cliente_jobs(&f, &reg, |_| {});
    let r = c.chat(&msgs(), None, &[]).unwrap();
    assert_eq!(r.conteudo, "RESPOSTA");
    assert_eq!(r.job_id.as_deref(), Some("job_1"));
    assert_eq!(r.executado_em.as_deref(), Some("local"));
    assert_eq!(r.metricas.tokens_saida, Some(30));

    let post = &f.reqs("POST", "/v1/jobs")[0];
    assert_eq!(post.cabecalhos["authorization"], "Bearer ihk_teste");
    assert_eq!(post.cabecalhos["x-ia-hub-transbordo"], "proibir");
    assert_eq!(post.cabecalhos["idempotency-key"], chave_de(&c, 1));
    assert!(post.cabecalhos["idempotency-key"].starts_with("dag-"));
    assert_eq!(post.corpo["model"], MODELO);
    assert_eq!(post.corpo["priority"], "batch");
    assert!(post.corpo["input"].get("model").is_none());
    assert_eq!(post.corpo["input"]["messages"][1]["content"], "u");
    assert_eq!(post.corpo["input"]["seed"], 42);

    assert_eq!(f.reqs("GET", "/v1/jobs/job_1").len(), 3);
    assert_eq!(f.reqs("GET", "/v1/jobs/job_1/result").len(), 1);
    assert_eq!(f.reqs("POST", "/v1/jobs/job_1/ack").len(), 1);
    let j = reg.buscar(&chave_de(&c, 1)).unwrap();
    assert_eq!(
        (j.job_id.as_str(), j.estado),
        ("job_1", EstadoJobHub::Concluido)
    );
}

#[test]
fn jobs_grava_o_job_no_registro_antes_de_esperar() {
    let reg = Arc::new(RegistroEmMemoria::novo());
    let reg2 = reg.clone();
    // Quando o primeiro GET de status chega, o registro já tem o job.
    let visto = Arc::new(Mutex::new(None));
    let v2 = visto.clone();
    let f = Falso::novo_req(
        move |r: &Req| match (r.metodo.as_str(), r.caminho.as_str()) {
            ("POST", "/v1/jobs") => Some(json_resp(202, &job_json("job_1", "queued"))),
            ("GET", "/v1/jobs/job_1") => {
                *v2.lock().unwrap() = Some(reg2.pendentes().len());
                Some(json_resp(200, &job_json("job_1", "succeeded")))
            }
            ("GET", "/v1/jobs/job_1/result") => Some(Resp::Json(200, completion("x"))),
            _ => Some(Resp::Json(200, "{}".into())),
        },
    );
    cliente_jobs(&f, &reg, |_| {})
        .chat(&msgs(), None, &[])
        .unwrap();
    assert_eq!(*visto.lock().unwrap(), Some(1));
}

#[test]
fn jobs_retoma_job_pendente_do_registro_sem_novo_post() {
    let f = hub_de_um_job(&["running", "succeeded"]);
    let reg = Arc::new(RegistroEmMemoria::novo());
    let c = cliente_jobs(&f, &reg, |_| {});
    reg.gravar(JobHub::novo(&chave_de(&c, 1), "job_1", MODELO));

    let r = c.chat(&msgs(), None, &[]).unwrap();
    assert_eq!(r.conteudo, "RESPOSTA");
    assert!(
        f.reqs("POST", "/v1/jobs").is_empty(),
        "retomou, não reenviou"
    );
    assert_eq!(f.reqs("GET", "/v1/jobs/job_1").len(), 2);
    assert_eq!(
        reg.buscar(&chave_de(&c, 1)).unwrap().estado,
        EstadoJobHub::Concluido
    );
}

#[test]
fn jobs_concluido_no_registro_busca_o_resultado_sem_gpu_nem_novo_ack() {
    let f = hub_de_um_job(&["succeeded"]);
    let reg = Arc::new(RegistroEmMemoria::novo());
    let c = cliente_jobs(&f, &reg, |_| {});
    c.chat(&msgs(), None, &[]).unwrap();
    // Mesmo item reprocessado: mesma chave, job já concluído.
    let r = c.chat(&msgs(), None, &[]).unwrap();
    assert_eq!(r.conteudo, "RESPOSTA");
    assert_eq!(f.reqs("POST", "/v1/jobs").len(), 1);
    assert_eq!(f.reqs("POST", "/v1/jobs/job_1/ack").len(), 1);
    assert_eq!(f.reqs("GET", "/v1/jobs/job_1/result").len(), 2);
}

#[test]
fn jobs_replay_idempotente_do_hub_e_aceito() {
    // O Hub já conhecia a chave (o DAG caiu entre o POST e a gravação): devolve o mesmo job com
    // `Idempotent-Replayed: true`.
    let f = Falso::novo_req(|r: &Req| match (r.metodo.as_str(), r.caminho.as_str()) {
        ("POST", "/v1/jobs") => Some(Resp::JsonCab(
            202,
            job_json("job_9", "running").to_string(),
            vec![("Idempotent-Replayed".into(), "true".into())],
        )),
        ("GET", "/v1/jobs/job_9") => Some(json_resp(200, &job_json("job_9", "succeeded"))),
        ("GET", "/v1/jobs/job_9/result") => Some(Resp::Json(200, completion("de novo"))),
        _ => Some(Resp::Json(200, "{}".into())),
    });
    let reg = Arc::new(RegistroEmMemoria::novo());
    let r = cliente_jobs(&f, &reg, |_| {})
        .chat(&msgs(), None, &[])
        .unwrap();
    assert_eq!(r.conteudo, "de novo");
    assert_eq!(r.job_id.as_deref(), Some("job_9"));
}

#[test]
fn jobs_failed_vira_erro_e_a_chave_nao_e_reaproveitada() {
    let f = hub_de_um_job(&["running", "failed"]);
    let reg = Arc::new(RegistroEmMemoria::novo());
    let c = cliente_jobs(&f, &reg, |_| {});
    let e = c.chat(&msgs(), None, &[]).unwrap_err();
    assert!(
        matches!(&e, ErroIa::Hub(m) if m.contains("engine_error")),
        "{e:?}"
    );
    assert_eq!(
        reg.buscar(&chave_de(&c, 1)).unwrap().estado,
        EstadoJobHub::Falhou
    );

    // Reprocessar o item: a chave -t1 já falhou, o envio usa -t2.
    let _ = c.chat(&msgs(), None, &[]);
    let chaves: Vec<String> = f
        .reqs("POST", "/v1/jobs")
        .iter()
        .map(|r| r.cabecalhos["idempotency-key"].clone())
        .collect();
    assert_eq!(chaves, vec![chave_de(&c, 1), chave_de(&c, 2)]);
}

#[test]
fn jobs_failed_por_falta_de_memoria_vira_memoria_insuficiente() {
    let f = Falso::novo_req(|r: &Req| match (r.metodo.as_str(), r.caminho.as_str()) {
        ("POST", "/v1/jobs") => Some(json_resp(202, &job_json("job_1", "queued"))),
        ("GET", "/v1/jobs/job_1") => {
            let mut j = job_json("job_1", "failed");
            j["error"] = json!({"message": "engine_error: CUDA out of memory"});
            Some(json_resp(200, &j))
        }
        _ => Some(Resp::Json(200, "{}".into())),
    });
    let reg = Arc::new(RegistroEmMemoria::novo());
    let e = cliente_jobs(&f, &reg, |_| {})
        .chat(&msgs(), None, &[])
        .unwrap_err();
    assert!(matches!(e, ErroIa::MemoriaInsuficiente(_)), "{e:?}");
}

#[test]
fn jobs_expired_faz_nova_tentativa_com_nova_chave() {
    let posts = Arc::new(AtomicUsize::new(0));
    let p2 = posts.clone();
    let f = Falso::novo_req(
        move |r: &Req| match (r.metodo.as_str(), r.caminho.as_str()) {
            ("POST", "/v1/jobs") => {
                let n = p2.fetch_add(1, Ordering::SeqCst) + 1;
                Some(json_resp(202, &job_json(&format!("job_{n}"), "queued")))
            }
            ("GET", "/v1/jobs/job_1") => Some(json_resp(200, &job_json("job_1", "expired"))),
            ("GET", "/v1/jobs/job_2") => Some(json_resp(200, &job_json("job_2", "succeeded"))),
            ("GET", "/v1/jobs/job_2/result") => Some(Resp::Json(200, completion("segunda"))),
            _ => Some(Resp::Json(200, "{}".into())),
        },
    );
    let reg = Arc::new(RegistroEmMemoria::novo());
    let c = cliente_jobs(&f, &reg, |_| {});
    let r = c.chat(&msgs(), None, &[]).unwrap();
    assert_eq!(r.conteudo, "segunda");
    let posts = f.reqs("POST", "/v1/jobs");
    assert_eq!(posts[0].cabecalhos["idempotency-key"], chave_de(&c, 1));
    assert_eq!(posts[1].cabecalhos["idempotency-key"], chave_de(&c, 2));
    assert_eq!(
        reg.buscar(&chave_de(&c, 1)).unwrap().estado,
        EstadoJobHub::Falhou
    );
    assert_eq!(
        reg.buscar(&chave_de(&c, 2)).unwrap().estado,
        EstadoJobHub::Concluido
    );
}

#[test]
fn jobs_expired_em_todas_as_tentativas_e_erro() {
    let n = Arc::new(AtomicUsize::new(0));
    let n2 = n.clone();
    let f = Falso::novo_req(
        move |r: &Req| match (r.metodo.as_str(), r.caminho.as_str()) {
            ("POST", "/v1/jobs") => {
                let i = n2.fetch_add(1, Ordering::SeqCst) + 1;
                Some(json_resp(202, &job_json(&format!("job_{i}"), "queued")))
            }
            ("GET", c) if c.starts_with("/v1/jobs/") => {
                let id = c.rsplit('/').next().unwrap();
                Some(json_resp(200, &job_json(id, "canceled")))
            }
            _ => Some(Resp::Json(200, "{}".into())),
        },
    );
    let reg = Arc::new(RegistroEmMemoria::novo());
    let e = cliente_jobs(&f, &reg, |j| j.tentativas = 2)
        .chat(&msgs(), None, &[])
        .unwrap_err();
    assert!(
        matches!(&e, ErroIa::Hub(m) if m.contains("2 tentativa")),
        "{e:?}"
    );
    assert_eq!(f.reqs("POST", "/v1/jobs").len(), 2);
}

#[test]
fn jobs_chave_reutilizada_409_passa_para_a_tentativa_seguinte() {
    let f = Falso::novo_req(|r: &Req| match (r.metodo.as_str(), r.caminho.as_str()) {
        ("POST", "/v1/jobs") => {
            if r.cabecalhos["idempotency-key"].ends_with("-t1") {
                Some(json_resp(
                    409,
                    &json!({"error": {"code": "idempotency_key_reuse", "message": "x"}}),
                ))
            } else {
                Some(json_resp(202, &job_json("job_2", "queued")))
            }
        }
        ("GET", "/v1/jobs/job_2") => Some(json_resp(200, &job_json("job_2", "succeeded"))),
        ("GET", "/v1/jobs/job_2/result") => Some(Resp::Json(200, completion("t2"))),
        _ => Some(Resp::Json(200, "{}".into())),
    });
    let reg = Arc::new(RegistroEmMemoria::novo());
    let r = cliente_jobs(&f, &reg, |_| {})
        .chat(&msgs(), None, &[])
        .unwrap();
    assert_eq!(r.conteudo, "t2");
    assert_eq!(f.reqs("POST", "/v1/jobs").len(), 2);
}

#[test]
fn jobs_fila_cheia_429_espera_e_repete() {
    let n = Arc::new(AtomicUsize::new(0));
    let n2 = n.clone();
    let f = Falso::novo_req(
        move |r: &Req| match (r.metodo.as_str(), r.caminho.as_str()) {
            ("POST", "/v1/jobs") => {
                if n2.fetch_add(1, Ordering::SeqCst) < 4 {
                    Some(json_resp(
                        429,
                        &json!({"error": {"code": "queue_full", "message": "cheia"}}),
                    ))
                } else {
                    Some(json_resp(202, &job_json("job_1", "queued")))
                }
            }
            ("GET", "/v1/jobs/job_1") => Some(json_resp(200, &job_json("job_1", "succeeded"))),
            ("GET", "/v1/jobs/job_1/result") => Some(Resp::Json(200, completion("ok"))),
            _ => Some(Resp::Json(200, "{}".into())),
        },
    );
    let reg = Arc::new(RegistroEmMemoria::novo());
    let r = cliente_jobs(&f, &reg, |_| {})
        .chat(&msgs(), None, &[])
        .unwrap();
    assert_eq!(r.conteudo, "ok");
    assert_eq!(f.reqs("POST", "/v1/jobs").len(), 5);
}

#[test]
fn jobs_fila_sempre_cheia_estoura_o_prazo() {
    let f = Falso::novo(|c, _| {
        (c == "/v1/jobs").then(|| Resp::Json(429, "{\"error\":{\"code\":\"queue_full\"}}".into()))
    });
    let reg = Arc::new(RegistroEmMemoria::novo());
    let c = cliente_jobs(&f, &reg, |j| j.espera_maxima = Duration::from_millis(150));
    let e = c.chat(&msgs(), None, &[]).unwrap_err();
    assert!(matches!(&e, ErroIa::Hub(m) if m.contains("429")), "{e:?}");
    assert!(reg.todos().is_empty(), "nada foi enviado");
}

#[test]
fn jobs_timeout_total_deixa_o_job_pendente_para_retomar() {
    let f = hub_de_um_job(&["running"]);
    let reg = Arc::new(RegistroEmMemoria::novo());
    let c = cliente_jobs(&f, &reg, |j| j.espera_maxima = Duration::from_millis(200));
    let t0 = std::time::Instant::now();
    let e = c.chat(&msgs(), None, &[]).unwrap_err();
    assert!(matches!(e, ErroIa::Timeout(_)), "{e:?}");
    assert!(t0.elapsed() < Duration::from_secs(3));
    assert_eq!(
        reg.buscar(&chave_de(&c, 1)).unwrap().estado,
        EstadoJobHub::Pendente,
        "o job fica no registro: a próxima chamada o retoma"
    );
    assert!(f.reqs("POST", "/v1/jobs/job_1/cancel").is_empty());
}

#[test]
fn jobs_hub_fora_do_ar_e_erro_de_transporte_e_o_job_fica_retomavel() {
    let f = hub_de_um_job(&["running"]);
    let reg = Arc::new(RegistroEmMemoria::novo());
    let c = cliente_jobs(&f, &reg, |_| {});
    reg.gravar(JobHub::novo(&chave_de(&c, 1), "job_1", MODELO));
    drop(f); // o Hub some
    // O servidor falso fecha o socket no Drop: a conexão passa a ser recusada.
    std::thread::sleep(Duration::from_millis(50));
    let e = c.chat(&msgs(), None, &[]).unwrap_err();
    assert!(
        matches!(e, ErroIa::Transporte(_) | ErroIa::Timeout(_)),
        "{e:?}"
    );
    assert_eq!(reg.pendentes().len(), 1);
}

#[test]
fn jobs_job_sumido_no_hub_e_reenviado_com_a_mesma_chave() {
    let enviados = Arc::new(AtomicUsize::new(0));
    let e2 = enviados.clone();
    let f = Falso::novo_req(
        move |r: &Req| match (r.metodo.as_str(), r.caminho.as_str()) {
            ("POST", "/v1/jobs") => {
                e2.fetch_add(1, Ordering::SeqCst);
                Some(json_resp(202, &job_json("job_novo", "queued")))
            }
            ("GET", "/v1/jobs/job_velho") => Some(Resp::Json(
                404,
                "{\"error\":{\"code\":\"job_not_found\"}}".into(),
            )),
            ("GET", "/v1/jobs/job_novo") => {
                Some(json_resp(200, &job_json("job_novo", "succeeded")))
            }
            ("GET", "/v1/jobs/job_novo/result") => Some(Resp::Json(200, completion("ok"))),
            _ => Some(Resp::Json(200, "{}".into())),
        },
    );
    let reg = Arc::new(RegistroEmMemoria::novo());
    let c = cliente_jobs(&f, &reg, |_| {});
    reg.gravar(JobHub::novo(&chave_de(&c, 1), "job_velho", MODELO));
    let r = c.chat(&msgs(), None, &[]).unwrap();
    assert_eq!(r.job_id.as_deref(), Some("job_novo"));
    assert_eq!(enviados.load(Ordering::SeqCst), 1);
    assert_eq!(
        f.reqs("POST", "/v1/jobs")[0].cabecalhos["idempotency-key"],
        chave_de(&c, 1)
    );
}

#[test]
fn jobs_lote_enfileira_todos_antes_de_coletar() {
    // O status só vira `succeeded` depois que os 3 POSTs chegaram: se o cliente enviasse um por
    // vez e esperasse, o primeiro job nunca terminaria (e a chamada estouraria o prazo).
    let posts = Arc::new(AtomicUsize::new(0));
    let p2 = posts.clone();
    let f = Falso::novo_req(
        move |r: &Req| match (r.metodo.as_str(), r.caminho.as_str()) {
            ("POST", "/v1/jobs") => {
                let n = p2.fetch_add(1, Ordering::SeqCst) + 1;
                Some(json_resp(202, &job_json(&format!("job_{n}"), "queued")))
            }
            ("GET", c) if c.starts_with("/v1/jobs/job_") && !c.ends_with("/result") => {
                let id = c.rsplit('/').next().unwrap();
                let st = if p2.load(Ordering::SeqCst) >= 3 {
                    "succeeded"
                } else {
                    "queued"
                };
                Some(json_resp(200, &job_json(id, st)))
            }
            ("GET", c) if c.ends_with("/result") => Some(Resp::Json(200, completion(&saida_boa()))),
            _ => Some(Resp::Json(200, "{}".into())),
        },
    );
    let reg = Arc::new(RegistroEmMemoria::novo());
    let cls = Classificador::novo(
        cliente_jobs(&f, &reg, |j| j.espera_maxima = Duration::from_secs(5)),
        None,
    );
    let mut entradas = vec![entrada_calculo(), entrada_calculo(), entrada_calculo()];
    entradas[1].id = "b".into();
    entradas[1].extracao.paginas[1].texto = "Prefácio B. Limites e séries.".into();
    entradas[2].id = "c".into();
    entradas[2].extracao.paginas[1].texto = "Prefácio C. Equações diferenciais.".into();
    let rs = cls.classificar_lote(&entradas);
    assert_eq!(rs.len(), 3);
    for r in &rs {
        let t = r.valores.iter().find(|v| v.campo == Campo::Titulo).unwrap();
        assert_eq!(
            t.valor.as_deref(),
            Some("Cálculo Volume 1"),
            "{:?}",
            r.registros[0].erro
        );
        assert!(
            r.registros[0]
                .info_servidor
                .as_ref()
                .unwrap()
                .job_id
                .is_some()
        );
    }
    assert_eq!(f.reqs("POST", "/v1/jobs").len(), 3);
    assert_eq!(reg.pendentes().len(), 0);
}

#[test]
fn reconciliacao_apos_reinicio_classifica_os_pendentes() {
    let f = Falso::novo_req(|r: &Req| match (r.metodo.as_str(), r.caminho.as_str()) {
        ("GET", "/v1/jobs/job_ok") => Some(json_resp(200, &job_json("job_ok", "succeeded"))),
        ("GET", "/v1/jobs/job_roda") => Some(json_resp(200, &job_json("job_roda", "running"))),
        ("GET", "/v1/jobs/job_exp") => Some(json_resp(200, &job_json("job_exp", "expired"))),
        ("GET", "/v1/jobs/job_falho") => Some(json_resp(200, &job_json("job_falho", "failed"))),
        _ => Some(Resp::Json(
            404,
            "{\"error\":{\"code\":\"job_not_found\"}}".into(),
        )),
    });
    let reg = Arc::new(RegistroEmMemoria::novo());
    let c = cliente_jobs(&f, &reg, |_| {});
    for (k, id) in [
        ("k1", "job_ok"),
        ("k2", "job_roda"),
        ("k3", "job_exp"),
        ("k4", "job_falho"),
        ("k5", "job_sumiu"),
    ] {
        reg.gravar(JobHub::novo(k, id, MODELO));
    }
    // Um concluído antigo é podado.
    let mut velho = JobHub::novo("k6", "job_velho", MODELO);
    velho.estado = EstadoJobHub::Concluido;
    velho.atualizado_em = 1;
    reg.gravar(velho);

    let rel = c.reconciliar_hub().unwrap();
    assert_eq!(rel.pendentes, 5);
    assert_eq!(rel.prontos, 1);
    assert_eq!(rel.em_andamento, 1);
    assert_eq!(rel.esquecidos, 3);
    assert_eq!(rel.podados, 1);
    assert!(rel.erros.is_empty());
    // Pronto e em andamento seguem pendentes (retomáveis); o resto saiu da fila de pendentes.
    let mut p: Vec<String> = reg.pendentes().into_iter().map(|j| j.job_id).collect();
    p.sort();
    assert_eq!(p, vec!["job_ok", "job_roda"]);
    assert!(rel.resumo().contains("5 job(s)"));
}

#[test]
fn reconciliacao_com_hub_fora_do_ar_nao_perde_registros() {
    let morta = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", l.local_addr().unwrap())
    };
    let p = perfil_hub(&morta, ModoTransporteHub::Jobs, Some(&morta));
    let reg = Arc::new(RegistroEmMemoria::novo());
    let registro: Arc<dyn RegistroJobsHub> = reg.clone();
    let cfg = config_cliente_do_perfil(&p, &base_rapida(), &env, Some(registro)).unwrap();
    let c = ClienteLlm::novo(p, cfg).unwrap();
    reg.gravar(JobHub::novo("k1", "job_1", MODELO));
    let rel = c.reconciliar_hub().unwrap();
    assert_eq!(rel.erros.len(), 1);
    assert_eq!(reg.pendentes().len(), 1);
}

#[test]
fn cancelar_pendentes_pede_o_cancelamento_no_hub() {
    let f = Falso::novo_req(|r: &Req| match (r.metodo.as_str(), r.caminho.as_str()) {
        ("POST", c) if c.ends_with("/cancel") => Some(json_resp(202, &job_json("x", "canceled"))),
        _ => Some(Resp::Json(404, "{}".into())),
    });
    let reg = Arc::new(RegistroEmMemoria::novo());
    let c = cliente_jobs(&f, &reg, |_| {});
    reg.gravar(JobHub::novo("k1", "job_1", MODELO));
    reg.gravar(JobHub::novo("k2", "job_2", MODELO));
    assert_eq!(c.cancelar_pendentes_hub(), 2);
    assert_eq!(f.reqs("POST", "/v1/jobs/job_1/cancel").len(), 1);
    assert!(reg.pendentes().is_empty());
}

// ---------------------------------------------------------------------------------------------
// Validação de endpoint (privacidade) e configuração
// ---------------------------------------------------------------------------------------------

fn tentar(endpoint: &str, tailnet: bool) -> Result<ClienteLlm, ErroIa> {
    let p = perfil_openai(endpoint, MODELO, PapelModelo::Primario);
    ClienteLlm::novo(
        p,
        ConfigCliente {
            tailnet: tailnet.then(|| "tailaf0880.ts.net".to_owned()),
            ..ConfigCliente::default()
        },
    )
}

#[test]
fn tailnet_so_vale_com_a_permissao_e_so_para_a_tailscale() {
    for ok in [
        "http://100.82.105.82:4000/v1",
        "http://cerebro.tailaf0880.ts.net:4000/v1",
        "http://CEREBRO.tailaf0880.TS.NET:8010",
        "http://100.64.0.1",
        "http://100.127.255.254:80",
        "http://127.0.0.1:4000", // loopback segue valendo
    ] {
        assert!(tentar(ok, true).is_ok(), "{ok}");
    }
    for ruim in [
        "http://8.8.8.8:4000",
        "http://exemplo.com:4000",
        "http://100.63.255.255:4000",
        "http://100.128.0.1:4000",
        "http://101.82.105.82:4000",
        "http://cerebro.ts.net.evil.com:4000",
        "http://outro.tail1234.ts.net:4000",
        "http://tailaf0880.ts.net.evil.com:4000",
        "http://xtailaf0880.ts.net:4000",
        "http://tailaf0880.ts.net:4000",
        "http://ts.net:4000",
        "http://.ts.net",
        "http://evilts.net",
        "http://a@cerebro.tailaf0880.ts.net:4000",
        "http://cerebro.tailaf0880.ts.net@evil.com:4000",
        "http://cerebro.tailaf0880.ts.net:4000@evil.com",
        "http://[fd7a:115c:a1e0::1]:4000",
        "https://cerebro.tailaf0880.ts.net:4000", // sem TLS neste cliente
        "http://cer ebro.ts.net",
        "http://-x.ts.net",
    ] {
        assert!(tentar(ruim, true).is_err(), "{ruim}");
    }
    // Sem a permissão, nem a Tailscale entra: o padrão continua só loopback.
    for e in [
        "http://100.82.105.82:4000",
        "http://cerebro.tailaf0880.ts.net:4000",
    ] {
        assert!(matches!(tentar(e, false), Err(ErroIa::Endpoint(_))), "{e}");
    }
}

#[test]
fn url_do_miolo_segue_a_mesma_politica() {
    let p = perfil_hub(
        "http://127.0.0.1:4000",
        ModoTransporteHub::Jobs,
        Some("http://8.8.8.8:8010"),
    );
    let cfg = config_cliente_do_perfil(&p, &base_rapida(), &env, None).unwrap();
    assert!(matches!(ClienteLlm::novo(p, cfg), Err(ErroIa::Endpoint(_))));
    let p = perfil_hub(
        "http://cerebro.tailaf0880.ts.net:4000/v1",
        ModoTransporteHub::Jobs,
        Some("http://cerebro.tailaf0880.ts.net:8010"),
    );
    let cfg = config_cliente_do_perfil(&p, &base_rapida(), &env, None).unwrap();
    assert!(ClienteLlm::novo(p, cfg).is_ok());
}

#[test]
fn perfil_hub_exige_backend_openai() {
    let mut p = PerfilModelo::ollama(MODELO, false, PapelModelo::Primario);
    p.endpoint = "http://127.0.0.1:1".into();
    p.hub = Some(Box::default());
    let cfg = config_cliente_do_perfil(&p, &base_rapida(), &env, None).unwrap();
    assert!(matches!(
        ClienteLlm::novo(p, cfg),
        Err(ErroIa::Configuracao(_))
    ));
}

#[test]
fn perfis_em_json_aceitam_o_bloco_hub_e_perfis_antigos_seguem_diretos() {
    let c = ConfigIa::de_json(include_str!("../exemplos/modelos-hub.json")).unwrap();
    assert!(c.modelos.iter().any(|m| m.hub.is_some()));
    assert!(
        c.modelos.iter().any(|m| m.hub.is_none()),
        "o exemplo compara direto x Hub"
    );
    let antigo = ConfigIa::de_json(include_str!("../exemplos/modelos.json")).unwrap();
    assert!(antigo.modelos.iter().all(|m| m.hub.is_none()));
    // O Hub nunca guarda chave no JSON: só o nome da variável.
    let txt = serde_json::to_string(&c).unwrap();
    assert!(!txt.contains("sk-") && !txt.contains("ihk_"));
}

#[test]
fn saude_do_hub_sonda_v1_models_e_nunca_o_health_do_litellm() {
    let f = Falso::novo(|c, _| {
        (c == "/v1/models").then(|| Resp::Json(200, json!({"data": [{"id": MODELO}]}).to_string()))
    });
    cliente_sincrono(&f).saude().unwrap();
    assert_eq!(f.contagem("/health"), 0);
    assert_eq!(f.contagem("/v1/models"), 1);
    // Jobs: o miolo responde 404 em /v1/models mas está de pé; 401 é chave errada.
    let reg = Arc::new(RegistroEmMemoria::novo());
    let miolo = Falso::novo(|_, _| Some(Resp::Json(404, "{}".into())));
    cliente_jobs(&miolo, &reg, |_| {}).saude().unwrap();
    let negado = Falso::novo(|_, _| Some(Resp::Json(401, "{}".into())));
    let e = cliente_jobs(&negado, &reg, |_| {}).saude().unwrap_err();
    assert!(matches!(e, ErroIa::Http { status: 401, .. }), "{e:?}");
}
