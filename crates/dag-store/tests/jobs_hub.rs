//! Registro dos jobs do IA Hub (migração 0014): ida e volta, estados, poda e migração a partir
//! de um Catálogo anterior sem perder dados.
#![allow(clippy::unwrap_used)]

use bancada_armazem::{Armazem, Escada, Pragmas};
use dag_store::jobs_hub::{self, EstadoJob, JobHubLinha};
use dag_store::{Catalogo, MIGRACOES, versao_do_esquema};

fn job(chave: &str, id: &str, t: i64) -> JobHubLinha {
    JobHubLinha {
        chave: chave.into(),
        job_id: id.into(),
        modelo: "llm-rapido".into(),
        estado: EstadoJob::Pendente,
        criado_em: t,
        atualizado_em: t,
    }
}

#[test]
fn grava_busca_marca_e_esquece() {
    let cat = Catalogo::em_memoria().unwrap();
    let c = cat.armazem().conexao();
    assert!(jobs_hub::buscar(c, "k1").unwrap().is_none());
    jobs_hub::gravar(c, &job("k1", "job_1", 10)).unwrap();
    jobs_hub::gravar(c, &job("k2", "job_2", 20)).unwrap();
    assert_eq!(jobs_hub::buscar(c, "k1").unwrap().unwrap().job_id, "job_1");
    assert_eq!(jobs_hub::pendentes(c).unwrap().len(), 2);

    // Regravar a mesma chave troca o job (idempotente, sem duplicar).
    jobs_hub::gravar(c, &job("k1", "job_9", 30)).unwrap();
    assert_eq!(jobs_hub::buscar(c, "k1").unwrap().unwrap().job_id, "job_9");
    assert_eq!(jobs_hub::pendentes(c).unwrap().len(), 2);

    assert!(jobs_hub::marcar(c, "k1", EstadoJob::Concluido, 40).unwrap());
    assert!(!jobs_hub::marcar(c, "nao-existe", EstadoJob::Concluido, 40).unwrap());
    let k1 = jobs_hub::buscar(c, "k1").unwrap().unwrap();
    assert_eq!((k1.estado, k1.atualizado_em), (EstadoJob::Concluido, 40));
    let p = jobs_hub::pendentes(c).unwrap();
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].chave, "k2");

    jobs_hub::esquecer(c, "k2").unwrap();
    assert!(jobs_hub::pendentes(c).unwrap().is_empty());
}

#[test]
fn poda_so_apaga_terminados_antigos() {
    let cat = Catalogo::em_memoria().unwrap();
    let c = cat.armazem().conexao();
    for (k, t) in [("a", 10), ("b", 10), ("c", 10), ("d", 500)] {
        jobs_hub::gravar(c, &job(k, "job", t)).unwrap();
    }
    jobs_hub::marcar(c, "a", EstadoJob::Concluido, 10).unwrap();
    jobs_hub::marcar(c, "b", EstadoJob::Falhou, 10).unwrap();
    jobs_hub::marcar(c, "d", EstadoJob::Concluido, 500).unwrap();
    // "c" é pendente antigo: nunca é podado.
    assert_eq!(jobs_hub::podar(c, 100).unwrap(), 2);
    assert!(jobs_hub::buscar(c, "a").unwrap().is_none());
    assert!(jobs_hub::buscar(c, "b").unwrap().is_none());
    assert!(jobs_hub::buscar(c, "c").unwrap().is_some());
    assert!(jobs_hub::buscar(c, "d").unwrap().is_some());
}

#[test]
fn estado_invalido_e_recusado_pelo_esquema() {
    let cat = Catalogo::em_memoria().unwrap();
    let r = cat.armazem().conexao().execute(
        "INSERT INTO ia_hub_jobs (chave, job_id, modelo, estado, criado_em, atualizado_em)
         VALUES ('k', 'j', 'm', 'talvez', 1, 1)",
        [],
    );
    assert!(r.is_err());
}

#[test]
fn migracao_a_partir_da_versao_13_preserva_dados_e_acrescenta_a_tabela() {
    let mut a = Armazem::em_memoria(&Pragmas::default()).unwrap();
    a.migrar_ate(&Escada::nova(MIGRACOES), 13).unwrap();
    a.conexao()
        .execute("INSERT INTO contadores (chave, valor) VALUES ('x', 5)", [])
        .unwrap();
    let existe = |a: &Armazem| -> i64 {
        a.conexao()
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'ia_hub_jobs'",
                [],
                |l| l.get(0),
            )
            .unwrap()
    };
    assert_eq!(existe(&a), 0);
    a.migrar(&Escada::nova(MIGRACOES)).unwrap();
    assert_eq!(a.versao().unwrap(), versao_do_esquema());
    assert_eq!(existe(&a), 1);
    let x: i64 = a
        .conexao()
        .query_row("SELECT valor FROM contadores WHERE chave = 'x'", [], |l| {
            l.get(0)
        })
        .unwrap();
    assert_eq!(x, 5);
    jobs_hub::gravar(a.conexao(), &job("k", "j", 1)).unwrap();
}
