//! Registro persistente dos jobs enviados ao IA Hub (ADR 0010), sobre a tabela `ia_hub_jobs` do
//! Catálogo (migração 0014).
//!
//! O cliente de IA (`dag-biblio-ia`) chama o trait `RegistroJobsHub` de threads do lote, e a
//! conexão principal do agente (`rusqlite::Connection`) não é `Sync`. Por isso este registro abre
//! uma **conexão própria** para o mesmo arquivo, protegida por `Mutex`, com `busy_timeout`. O
//! escritor continua sendo o agente (ADR 0004): é o mesmo processo, que segura a trava de
//! escritor; as escritas são instruções únicas e curtas, e a thread do agente fica bloqueada na
//! IA enquanto as threads do lote gravam, então não há disputa na prática.
//!
//! Falha de gravação nunca derruba a IA: o trait não devolve erro porque a chave de idempotência é
//! determinística (perder uma linha só custa uma consulta a mais ao Hub). A falha vai para o log.

use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use dag_biblio_ia::{EstadoJobHub, JobHub, RegistroJobsHub};
use dag_store::jobs_hub::{self, EstadoJob, JobHubLinha};
use rusqlite::Connection;

/// Registro de jobs do Hub gravado no Catálogo.
#[derive(Debug)]
pub struct RegistroJobsCatalogo {
    conn: Mutex<Connection>,
}

fn agora() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

fn estado_de(e: EstadoJob) -> EstadoJobHub {
    match e {
        EstadoJob::Pendente => EstadoJobHub::Pendente,
        EstadoJob::Concluido => EstadoJobHub::Concluido,
        EstadoJob::Falhou => EstadoJobHub::Falhou,
    }
}

fn estado_para(e: EstadoJobHub) -> EstadoJob {
    match e {
        EstadoJobHub::Pendente => EstadoJob::Pendente,
        EstadoJobHub::Concluido => EstadoJob::Concluido,
        EstadoJobHub::Falhou => EstadoJob::Falhou,
    }
}

fn de_linha(l: JobHubLinha) -> JobHub {
    JobHub {
        chave: l.chave,
        job_id: l.job_id,
        modelo: l.modelo,
        estado: estado_de(l.estado),
        criado_em: l.criado_em,
        atualizado_em: l.atualizado_em,
    }
}

impl RegistroJobsCatalogo {
    /// Abre o registro sobre o Catálogo em `caminho` (já migrado até a 0014 pelo agente).
    ///
    /// # Errors
    /// Falha do SQLite ao abrir o arquivo.
    pub fn abrir(caminho: &Path) -> Result<Self, String> {
        let conn = Connection::open(caminho).map_err(|e| e.to_string())?;
        conn.busy_timeout(Duration::from_secs(30))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn avisar(o_que: &str, e: &dag_store::Erro) {
        eprintln!("agente: registro de jobs do IA Hub: {o_que} falhou: {e}");
    }
}

impl RegistroJobsHub for RegistroJobsCatalogo {
    fn buscar(&self, chave: &str) -> Option<JobHub> {
        match jobs_hub::buscar(&self.conn(), chave) {
            Ok(l) => l.map(de_linha),
            Err(e) => {
                Self::avisar("leitura", &e);
                None
            }
        }
    }

    fn gravar(&self, job: JobHub) {
        let l = JobHubLinha {
            chave: job.chave,
            job_id: job.job_id,
            modelo: job.modelo,
            estado: estado_para(job.estado),
            criado_em: job.criado_em,
            atualizado_em: job.atualizado_em,
        };
        if let Err(e) = jobs_hub::gravar(&self.conn(), &l) {
            Self::avisar("gravação", &e);
        }
    }

    fn concluir(&self, chave: &str) {
        if let Err(e) = jobs_hub::marcar(&self.conn(), chave, EstadoJob::Concluido, agora()) {
            Self::avisar("conclusão", &e);
        }
    }

    fn falhar(&self, chave: &str) {
        if let Err(e) = jobs_hub::marcar(&self.conn(), chave, EstadoJob::Falhou, agora()) {
            Self::avisar("marca de falha", &e);
        }
    }

    fn esquecer(&self, chave: &str) {
        if let Err(e) = jobs_hub::esquecer(&self.conn(), chave) {
            Self::avisar("remoção", &e);
        }
    }

    fn pendentes(&self) -> Vec<JobHub> {
        match jobs_hub::pendentes(&self.conn()) {
            Ok(v) => v.into_iter().map(de_linha).collect(),
            Err(e) => {
                Self::avisar("listagem", &e);
                Vec::new()
            }
        }
    }

    fn podar(&self, antes_de: i64) -> usize {
        match jobs_hub::podar(&self.conn(), antes_de) {
            Ok(n) => n,
            Err(e) => {
                Self::avisar("poda", &e);
                0
            }
        }
    }
}

#[cfg(test)]
mod testes {
    use super::*;
    use dag_store::Catalogo;

    #[test]
    fn registro_sobrevive_a_reinicio_e_ao_fechamento_do_agente() {
        let dir = tempfile::tempdir().unwrap();
        let caminho = dir.path().join("catalogo.sqlite");
        drop(Catalogo::abrir(&caminho).unwrap()); // cria e migra (até a 0014)
        {
            let r = RegistroJobsCatalogo::abrir(&caminho).unwrap();
            r.gravar(JobHub::novo("dag-aaa-t1", "job_1", "llm-rapido"));
            r.gravar(JobHub::novo("dag-bbb-t1", "job_2", "llm-rapido"));
            r.concluir("dag-bbb-t1");
            assert_eq!(r.pendentes().len(), 1);
        }
        // "Reinício": outra conexão, mesmo arquivo.
        let r = RegistroJobsCatalogo::abrir(&caminho).unwrap();
        let p = r.pendentes();
        assert_eq!(p.len(), 1);
        assert_eq!(
            (p[0].chave.as_str(), p[0].job_id.as_str()),
            ("dag-aaa-t1", "job_1")
        );
        assert_eq!(
            r.buscar("dag-bbb-t1").unwrap().estado,
            EstadoJobHub::Concluido
        );
        r.falhar("dag-aaa-t1");
        assert!(r.pendentes().is_empty());
        assert_eq!(r.podar(agora() + 10), 2);
        assert!(r.buscar("dag-aaa-t1").is_none());
        r.esquecer("nada"); // sem efeito, sem erro
    }

    #[test]
    fn varias_threads_gravam_sem_perder_linhas() {
        let dir = tempfile::tempdir().unwrap();
        let caminho = dir.path().join("catalogo.sqlite");
        drop(Catalogo::abrir(&caminho).unwrap());
        let r = RegistroJobsCatalogo::abrir(&caminho).unwrap();
        std::thread::scope(|s| {
            for i in 0..8 {
                let r = &r;
                s.spawn(move || {
                    r.gravar(JobHub::novo(&format!("k{i}"), &format!("job_{i}"), "m"));
                });
            }
        });
        assert_eq!(r.pendentes().len(), 8);
    }
}
