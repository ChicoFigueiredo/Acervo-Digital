//! A Tela `visao-geral` contra o `screen.schema.json` do Hub (copiado para `fixtures/`).
#![allow(clippy::unwrap_used)]

mod comum;

use comum::{
    SCHEMA_TELA, biblioteca, com_hash, erros_do_schema, execucao, job, pedido, resumo, validador,
};
use dag_core::{EstadoExecucao, EstadoJob, PapelRegistro, ResumoCatalogo, TipoJob};
use dag_hub::{EstadoChave, Instantaneo, MAX_BYTES_TELA, SituacaoChave, montar_tela};
use serde_json::Value;

fn completo() -> Instantaneo {
    Instantaneo {
        bibliotecas: Some(vec![
            biblioteca(PapelRegistro::Homologada, "Homologada", 12_345),
            biblioteca(PapelRegistro::AClassificar, "A Classificar", 678),
        ]),
        resumo_biblioteca: Some(resumo(321)),
        aguardando_ia: Some(15),
        catalogo: Some(ResumoCatalogo {
            volumes: 3,
            pastas: 1000,
            arquivos: 250_000,
            bytes_logicos: 7 * 1024_u64.pow(4),
            arquivos_com_hash: 200_000,
        }),
        execucoes: vec![
            com_hash(
                execucao(3, EstadoExecucao::EmAndamento, "em_andamento", &["/mnt/e2"]),
                400,
                600,
            ),
            execucao(
                2,
                EstadoExecucao::Concluida,
                "concluida_com_erros",
                &["/mnt/e1"],
            ),
        ],
        jobs: vec![
            job(1, TipoJob::FastScan, EstadoJob::Executando),
            job(2, TipoJob::Monitor, EstadoJob::Executando),
        ],
        pedidos: vec![pedido(9, "pedido_senha", "/mnt/e2/Backups/antigo.7z")],
        guardados: None,
        chaves: vec![
            EstadoChave {
                nome: "Varredura".into(),
                situacao: SituacaoChave::Rodando,
                motivo: None,
                desde: None,
            },
            EstadoChave {
                nome: "IA".into(),
                situacao: SituacaoChave::Autopausa,
                motivo: Some("abaixo de 20 tokens/s por 10 min".into()),
                desde: Some(1_796_000_000),
            },
        ],
    }
}

fn valida(v: &Value) {
    let validador = validador(SCHEMA_TELA);
    let erros = erros_do_schema(&validador, v);
    assert!(erros.is_empty(), "Tela inválida: {erros:#?}");
    assert!(serde_json::to_vec(v).unwrap().len() <= MAX_BYTES_TELA);
}

#[test]
fn tela_completa_obedece_ao_schema() {
    let t = dag_hub::tela::finalizar(montar_tela(&completo()), 1_796_000_000_000, 1_796_000_000);
    valida(&t);
    let texto = t.to_string();
    for esperado in [
        "Livros na Homologada",
        "A Classificar",
        "Aguardando IA",
        "Pendentes na fila",
        "Espaço recuperável",
        "Varredura (hash)",
        "Curadoria do acervo",
        "Raiz: /mnt/e2",
        "autopausa",
        "antigo.7z",
    ] {
        assert!(texto.contains(esperado), "faltou {esperado}");
    }
}

#[test]
fn tela_sem_dados_tambem_e_valida() {
    valida(&dag_hub::tela::finalizar(
        montar_tela(&Instantaneo::default()),
        1,
        0,
    ));
}

#[test]
fn tela_so_usa_componentes_do_kit() {
    fn tipos(v: &Value, out: &mut std::collections::BTreeSet<String>) {
        if let Some(t) = v.get("type").and_then(Value::as_str) {
            out.insert(t.to_string());
        }
        for k in ["components", "children"] {
            if let Some(a) = v.get(k).and_then(Value::as_array) {
                a.iter().for_each(|x| tipos(x, out));
            }
        }
    }
    let mut t = std::collections::BTreeSet::new();
    tipos(&montar_tela(&completo()), &mut t);
    for x in &t {
        assert!(
            [
                "section", "metric", "list", "text", "series", "action", "search"
            ]
            .contains(&x.as_str()),
            "{x}"
        );
    }
}

#[test]
fn listas_enormes_sao_truncadas_e_continuam_validas() {
    let mut i = completo();
    i.pedidos = (0..500)
        .map(|n| {
            pedido(
                n,
                "pedido_senha",
                &format!("/mnt/{}/arquivo.7z", "x".repeat(400)),
            )
        })
        .collect();
    i.chaves = (0..300)
        .map(|n| EstadoChave {
            nome: format!("Chave {n} {}", "y".repeat(300)),
            situacao: SituacaoChave::Rodando,
            motivo: Some("m".repeat(900)),
            desde: None,
        })
        .collect();
    i.execucoes = vec![execucao(
        1,
        EstadoExecucao::Concluida,
        "concluida",
        &["/muito/longo/".repeat(200).as_str()],
    )];
    valida(&dag_hub::tela::finalizar(montar_tela(&i), 1, 0));
}

#[test]
fn conteudo_nao_traz_versao_nem_data_para_comparar_mudancas() {
    let c = montar_tela(&completo());
    assert!(c.get("version").is_none());
    assert!(c.get("generatedAt").is_none());
    assert_eq!(c, montar_tela(&completo()));
}

#[test]
fn trabalhando_olha_jobs_e_execucoes() {
    let mut i = Instantaneo::default();
    assert!(!i.trabalhando());
    i.jobs = vec![job(1, TipoJob::Monitor, EstadoJob::Executando)];
    assert!(!i.trabalhando(), "o monitor sozinho não é trabalho");
    i.jobs = vec![job(1, TipoJob::FullScan, EstadoJob::Pausado)];
    assert!(!i.trabalhando(), "pausado não gasta disco");
    i.jobs = vec![job(1, TipoJob::FullScan, EstadoJob::Executando)];
    assert!(i.trabalhando());
}

#[test]
fn o_validador_de_teste_recusa_tela_invalida() {
    let v = validador(SCHEMA_TELA);
    let mut t = dag_hub::tela::finalizar(montar_tela(&Instantaneo::default()), 1, 0);
    t["components"] = serde_json::json!([{"type": "metric", "label": "sem valor"}]);
    assert!(!erros_do_schema(&v, &t).is_empty());
    let mut t2 = dag_hub::tela::finalizar(montar_tela(&Instantaneo::default()), 1, 0);
    t2["generatedAt"] = serde_json::json!("ontem");
    assert!(!erros_do_schema(&v, &t2).is_empty());
}

#[test]
fn progresso_no_topo_e_fila_de_servico_por_ultimo() {
    let t = montar_tela(&completo());
    let secoes: Vec<&str> = t["components"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert_eq!(secoes.first(), Some(&"progresso"));
    assert_eq!(secoes.last(), Some(&"pedidos"));

    let barras = t["components"][0]["children"].as_array().unwrap();
    let ids: Vec<&str> = barras.iter().map(|b| b["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["progresso-acervo", "varredura-progresso"]);
    for b in barras {
        assert_eq!(b["max"], 100);
        assert_eq!(
            b["band"], "ok",
            "barra de progresso não fica vermelha perto do fim"
        );
    }
    // Hash da execução 3: 400 feitos de 1.000.
    assert_eq!(barras[1]["value"], 40.0);
    assert!(
        barras[1]["caption"]
            .as_str()
            .unwrap()
            .starts_with("400 de 1.000 arquivos")
    );
}

#[test]
fn sem_dados_nao_ha_secao_de_progresso() {
    let t = montar_tela(&Instantaneo::default());
    assert_ne!(t["components"][0]["id"], "progresso");
}
