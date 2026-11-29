//! Sessão de Curadoria (migração 0016): o período contínuo de trabalho da curadoria, persistido
//! no Catálogo. Sobrevive a pausas, reinícios do agente e trocas de binário; só fecha com a fila
//! vazia ou com o cancelamento explícito do usuário.
//!
//! Os contadores são somados com duas escritas curtas (total e hora cheia) que o agente faz na
//! mesma transação da conclusão de cada item.

use dag_core::biblioteca::{
    ContadoresSessao, ContagemFila, DesfechoSessao, HoraSessao, MotivoPausaSessao, PausaSessao,
    SessaoCuradoria,
};
use rusqlite::{Connection, OptionalExtension, Row, params};

use super::{contagem_jobs, enum_de_texto, texto_enum};
use crate::Resultado;

/// Início da hora cheia (segundos Unix, UTC) que contém `agora`.
#[must_use]
pub const fn hora_cheia(agora: i64) -> i64 {
    agora - agora.rem_euclid(3600)
}

/// Quantos itens há na fila de trabalho (pendentes, em andamento e aguardando IA).
#[must_use]
pub const fn fila_de_trabalho(c: &ContagemFila) -> i64 {
    c.pendentes + c.em_andamento + c.aguardando_ia
}

/// A contagem da fila como a resposta a devolve.
///
/// # Errors
/// Falha do SQLite.
pub fn fila_atual(conn: &Connection) -> Resultado<ContagemFila> {
    let c = contagem_jobs(conn)?;
    Ok(ContagemFila {
        pendentes: c.pendentes,
        em_andamento: c.em_andamento,
        concluidos: c.concluidos,
        falhos: c.falhos,
        excecoes: c.excecoes,
        aguardando_ia: c.aguardando_ia,
    })
}

/// Id da sessão aberta, se houver.
///
/// # Errors
/// Falha do SQLite.
pub fn sessao_aberta(conn: &Connection) -> Resultado<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT id FROM sessoes_curadoria WHERE fechada_em IS NULL",
            [],
            |l| l.get(0),
        )
        .optional()?)
}

/// Abre uma sessão ou continua a aberta. Devolve `(id, nova)`. Ao continuar, a pausa em curso
/// termina (o trabalho voltou). Sem sessão aberta e sem nada na fila, não abre (`None`).
///
/// # Errors
/// Falha do SQLite.
pub fn abrir_ou_continuar_sessao(conn: &Connection, agora: i64) -> Resultado<Option<(i64, bool)>> {
    if let Some(id) = sessao_aberta(conn)? {
        fechar_pausa_sessao(conn, agora)?;
        return Ok(Some((id, false)));
    }
    let fila = fila_de_trabalho(&fila_atual(conn)?);
    if fila == 0 {
        return Ok(None);
    }
    conn.execute(
        "INSERT INTO sessoes_curadoria (aberta_em, fila_inicial) VALUES (?1, ?2)",
        params![agora, fila],
    )?;
    Ok(Some((conn.last_insert_rowid(), true)))
}

/// Soma `d` à sessão aberta e à hora cheia de `agora`. Sem sessão aberta, não faz nada.
///
/// # Errors
/// Falha do SQLite.
pub fn somar_sessao(conn: &Connection, agora: i64, d: &ContadoresSessao) -> Resultado<()> {
    if d.vazio() {
        return Ok(());
    }
    let Some(id) = sessao_aberta(conn)? else {
        return Ok(());
    };
    conn.prepare_cached(
        "UPDATE sessoes_curadoria SET concluidos = concluidos + ?2, excecoes = excecoes + ?3,
            falhas = falhas + ?4, duplicatas_exatas = duplicatas_exatas + ?5,
            bytes_lidos = bytes_lidos + ?6, paginas = paginas + ?7, paginas_ocr = paginas_ocr + ?8,
            chamadas_ia = chamadas_ia + ?9, tokens_ia = tokens_ia + ?10, ia_ms = ia_ms + ?11
         WHERE id = ?1",
    )?
    .execute(params![
        id,
        d.concluidos,
        d.excecoes,
        d.falhas,
        d.duplicatas_exatas,
        d.bytes_lidos,
        d.paginas,
        d.paginas_ocr,
        d.chamadas_ia,
        d.tokens_ia,
        d.ia_ms
    ])?;
    conn.prepare_cached(
        "INSERT INTO sessao_horas (sessao_id, hora, concluidos, excecoes, falhas,
            duplicatas_exatas, bytes_lidos, paginas, paginas_ocr, chamadas_ia, tokens_ia, ia_ms)
         VALUES (?1, ?12, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT (sessao_id, hora) DO UPDATE SET
            concluidos = concluidos + excluded.concluidos, excecoes = excecoes + excluded.excecoes,
            falhas = falhas + excluded.falhas,
            duplicatas_exatas = duplicatas_exatas + excluded.duplicatas_exatas,
            bytes_lidos = bytes_lidos + excluded.bytes_lidos,
            paginas = paginas + excluded.paginas, paginas_ocr = paginas_ocr + excluded.paginas_ocr,
            chamadas_ia = chamadas_ia + excluded.chamadas_ia,
            tokens_ia = tokens_ia + excluded.tokens_ia, ia_ms = ia_ms + excluded.ia_ms",
    )?
    .execute(params![
        id,
        d.concluidos,
        d.excecoes,
        d.falhas,
        d.duplicatas_exatas,
        d.bytes_lidos,
        d.paginas,
        d.paginas_ocr,
        d.chamadas_ia,
        d.tokens_ia,
        d.ia_ms,
        hora_cheia(agora)
    ])?;
    Ok(())
}

/// Começa uma pausa na sessão aberta. Se já há uma em curso com o mesmo motivo, nada muda; com
/// outro motivo, a anterior termina e a nova começa. Devolve se registrou uma pausa nova.
///
/// # Errors
/// Falha do SQLite.
pub fn abrir_pausa_sessao(
    conn: &Connection,
    agora: i64,
    motivo: MotivoPausaSessao,
    detalhe: Option<&str>,
) -> Resultado<bool> {
    let Some(id) = sessao_aberta(conn)? else {
        return Ok(false);
    };
    let atual: Option<(i64, String, Option<String>)> = conn
        .query_row(
            "SELECT id, motivo, detalhe FROM sessao_pausas WHERE sessao_id = ?1 AND fim IS NULL",
            [id],
            |l| Ok((l.get(0)?, l.get(1)?, l.get(2)?)),
        )
        .optional()?;
    let texto = texto_enum(&motivo);
    if let Some((pid, m, d)) = atual {
        if m == texto {
            if d.as_deref() != detalhe {
                conn.execute(
                    "UPDATE sessao_pausas SET detalhe = ?2 WHERE id = ?1",
                    params![pid, detalhe],
                )?;
            }
            return Ok(false);
        }
        conn.execute(
            "UPDATE sessao_pausas SET fim = ?2 WHERE id = ?1",
            params![pid, agora],
        )?;
    }
    conn.execute(
        "INSERT INTO sessao_pausas (sessao_id, motivo, detalhe, inicio) VALUES (?1, ?2, ?3, ?4)",
        params![id, texto, detalhe, agora],
    )?;
    Ok(true)
}

/// Termina a pausa em curso da sessão aberta. Devolve se havia uma.
///
/// # Errors
/// Falha do SQLite.
pub fn fechar_pausa_sessao(conn: &Connection, agora: i64) -> Resultado<bool> {
    Ok(conn.execute(
        "UPDATE sessao_pausas SET fim = ?1 WHERE fim IS NULL
           AND sessao_id IN (SELECT id FROM sessoes_curadoria WHERE fechada_em IS NULL)",
        [agora],
    )? > 0)
}

/// Fecha a sessão aberta (e a pausa em curso). Devolve se havia uma.
///
/// # Errors
/// Falha do SQLite.
pub fn fechar_sessao(conn: &Connection, agora: i64, desfecho: DesfechoSessao) -> Resultado<bool> {
    fechar_pausa_sessao(conn, agora)?;
    Ok(conn.execute(
        "UPDATE sessoes_curadoria SET fechada_em = ?1, desfecho = ?2 WHERE fechada_em IS NULL",
        params![agora, texto_enum(&desfecho)],
    )? > 0)
}

fn contadores(l: &Row<'_>, de: usize) -> rusqlite::Result<ContadoresSessao> {
    Ok(ContadoresSessao {
        concluidos: l.get(de)?,
        excecoes: l.get(de + 1)?,
        falhas: l.get(de + 2)?,
        duplicatas_exatas: l.get(de + 3)?,
        bytes_lidos: l.get(de + 4)?,
        paginas: l.get(de + 5)?,
        paginas_ocr: l.get(de + 6)?,
        chamadas_ia: l.get(de + 7)?,
        tokens_ia: l.get(de + 8)?,
        ia_ms: l.get(de + 9)?,
    })
}

/// A sessão aberta ou, sem ela, a última fechada, com todas as pausas e as últimas `horas`
/// horas cheias que tiveram atividade (da mais antiga à mais recente). `None` se nunca houve.
///
/// # Errors
/// Falha do SQLite.
pub fn ler_sessao(conn: &Connection, agora: i64, horas: u32) -> Resultado<Option<SessaoCuradoria>> {
    let Some(mut s) = conn
        .query_row(
            "SELECT id, aberta_em, fechada_em, desfecho, fila_inicial,
                    concluidos, excecoes, falhas, duplicatas_exatas, bytes_lidos, paginas,
                    paginas_ocr, chamadas_ia, tokens_ia, ia_ms
             FROM sessoes_curadoria ORDER BY (fechada_em IS NULL) DESC, id DESC LIMIT 1",
            [],
            |l| {
                let desfecho: Option<String> = l.get(3)?;
                Ok(SessaoCuradoria {
                    id: l.get(0)?,
                    aberta_em: l.get(1)?,
                    fechada_em: l.get(2)?,
                    desfecho: desfecho.map(|d| enum_de_texto(&d)).transpose()?,
                    fila_inicial: l.get(4)?,
                    contadores: contadores(l, 5)?,
                    pausas: Vec::new(),
                    horas: Vec::new(),
                    agora,
                    fila: ContagemFila::default(),
                })
            },
        )
        .optional()?
    else {
        return Ok(None);
    };
    s.pausas = conn
        .prepare(
            "SELECT motivo, detalhe, inicio, fim FROM sessao_pausas
             WHERE sessao_id = ?1 ORDER BY inicio, id",
        )?
        .query_map([s.id], |l| {
            Ok(PausaSessao {
                motivo: enum_de_texto(&l.get::<_, String>(0)?)?,
                detalhe: l.get(1)?,
                inicio: l.get(2)?,
                fim: l.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut h: Vec<HoraSessao> = conn
        .prepare(
            "SELECT hora, concluidos, excecoes, falhas, duplicatas_exatas, bytes_lidos, paginas,
                    paginas_ocr, chamadas_ia, tokens_ia, ia_ms
             FROM sessao_horas WHERE sessao_id = ?1 ORDER BY hora DESC LIMIT ?2",
        )?
        .query_map(params![s.id, i64::from(horas)], |l| {
            Ok(HoraSessao {
                hora: l.get(0)?,
                contadores: contadores(l, 1)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    h.reverse();
    s.horas = h;
    s.fila = fila_atual(conn)?;
    Ok(Some(s))
}
