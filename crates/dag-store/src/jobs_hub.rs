//! Registro dos jobs enviados ao IA Hub (migração 0014, ADR 0010).
//!
//! O cliente de IA (`dag-biblio-ia`) não escreve em disco: ele chama um trait, e o agente o
//! implementa com estas funções. Cada função é uma instrução curta e idempotente, sem transação
//! longa. A chave de idempotência é determinística, então perder uma linha só custa uma consulta
//! a mais ao Hub.

use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::Resultado;

/// Estado de um job no registro.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EstadoJob {
    Pendente,
    Concluido,
    Falhou,
}

impl EstadoJob {
    fn texto(self) -> &'static str {
        match self {
            Self::Pendente => "pendente",
            Self::Concluido => "concluido",
            Self::Falhou => "falhou",
        }
    }

    fn de_texto(t: &str) -> Self {
        match t {
            "concluido" => Self::Concluido,
            "falhou" => Self::Falhou,
            _ => Self::Pendente,
        }
    }
}

/// Uma linha de `ia_hub_jobs`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JobHubLinha {
    pub chave: String,
    pub job_id: String,
    pub modelo: String,
    pub estado: EstadoJob,
    pub criado_em: i64,
    pub atualizado_em: i64,
}

fn linha(l: &Row<'_>) -> rusqlite::Result<JobHubLinha> {
    Ok(JobHubLinha {
        chave: l.get(0)?,
        job_id: l.get(1)?,
        modelo: l.get(2)?,
        estado: EstadoJob::de_texto(&l.get::<_, String>(3)?),
        criado_em: l.get(4)?,
        atualizado_em: l.get(5)?,
    })
}

const COLUNAS: &str = "chave, job_id, modelo, estado, criado_em, atualizado_em";

/// O job da chave, se houver.
///
/// # Errors
/// Falha do SQLite.
pub fn buscar(conn: &Connection, chave: &str) -> Resultado<Option<JobHubLinha>> {
    Ok(conn
        .query_row(
            &format!("SELECT {COLUNAS} FROM ia_hub_jobs WHERE chave = ?1"),
            [chave],
            linha,
        )
        .optional()?)
}

/// Grava (ou troca) o job da chave.
///
/// # Errors
/// Falha do SQLite.
pub fn gravar(conn: &Connection, j: &JobHubLinha) -> Resultado<()> {
    conn.execute(
        "INSERT INTO ia_hub_jobs (chave, job_id, modelo, estado, criado_em, atualizado_em)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(chave) DO UPDATE SET job_id = ?2, modelo = ?3, estado = ?4,
             criado_em = ?5, atualizado_em = ?6",
        params![
            j.chave,
            j.job_id,
            j.modelo,
            j.estado.texto(),
            j.criado_em,
            j.atualizado_em
        ],
    )?;
    Ok(())
}

/// Muda o estado da chave (sem efeito se ela não existe). Devolve se havia a linha.
///
/// # Errors
/// Falha do SQLite.
pub fn marcar(conn: &Connection, chave: &str, estado: EstadoJob, agora: i64) -> Resultado<bool> {
    Ok(conn.execute(
        "UPDATE ia_hub_jobs SET estado = ?2, atualizado_em = ?3 WHERE chave = ?1",
        params![chave, estado.texto(), agora],
    )? > 0)
}

/// Esquece a chave.
///
/// # Errors
/// Falha do SQLite.
pub fn esquecer(conn: &Connection, chave: &str) -> Resultado<()> {
    conn.execute("DELETE FROM ia_hub_jobs WHERE chave = ?1", [chave])?;
    Ok(())
}

/// Os jobs pendentes, do mais antigo ao mais novo.
///
/// # Errors
/// Falha do SQLite.
pub fn pendentes(conn: &Connection) -> Resultado<Vec<JobHubLinha>> {
    let mut st = conn.prepare(&format!(
        "SELECT {COLUNAS} FROM ia_hub_jobs WHERE estado = 'pendente' ORDER BY criado_em, chave"
    ))?;
    Ok(st
        .query_map([], linha)?
        .collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Apaga os já terminados (concluídos ou falhos) atualizados antes de `antes_de`; devolve quantos.
/// Pendentes nunca são apagados.
///
/// # Errors
/// Falha do SQLite.
pub fn podar(conn: &Connection, antes_de: i64) -> Resultado<usize> {
    Ok(conn.execute(
        "DELETE FROM ia_hub_jobs WHERE estado <> 'pendente' AND atualizado_em < ?1",
        [antes_de],
    )?)
}
