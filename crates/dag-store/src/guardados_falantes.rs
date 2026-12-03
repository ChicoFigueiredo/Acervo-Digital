//! Falantes e Captura da Página no Catálogo (ADR 0015, migração 0021).
//!
//! * **Falantes.** Depois da Transcrição, a diarização diz de quem é cada trecho. Cada segmento
//!   ganha o rótulo ("Falante 1"...), cada Falante guarda a impressão de voz (embedding) e o nome
//!   que o usuário der. A voz de um Falante **nomeado** serve de referência para propor
//!   **Falantes Sugeridos** em outros Guardados; só valem depois de aceitos, e o recusado nunca
//!   volta (como a Tag Sugerida). O nome entra no índice FTS junto com o trecho, para achar "o que
//!   Fulano falou".
//! * **Captura da Página.** Estágio próprio da fila; o texto e os comentários capturados entram
//!   no índice (`origem = 'pagina'`, mantido por `guardados::reindexar_texto`).
//!
//! Como em `guardados`, funções recebem `&Connection` e o instante `agora` vem do chamador.

use dag_core::{CapturaInfo, FalanteInfo, FalanteSugeridoPendente, SugestaoDeFalante};
use rusqlite::{Connection, OptionalExtension, params};

use crate::Resultado;

/// No máximo isto de nomes sugeridos por Falante.
pub const MAX_SUGESTOES_POR_FALANTE: usize = 3;
/// Limite do texto e dos comentários guardados no Catálogo (caracteres cada).
pub const MAX_TEXTO_CAPTURA: usize = 200_000;

// ------------------------------------------------------------------------------- embeddings

/// Vetor de `f32` em bytes (little-endian), como fica na coluna `embedding`.
#[must_use]
pub fn embedding_para_bytes(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// Inverso de [`embedding_para_bytes`]; `None` se o tamanho não fecha ou há valor não finito.
#[must_use]
pub fn bytes_para_embedding(b: &[u8]) -> Option<Vec<f32>> {
    if b.is_empty() || !b.len().is_multiple_of(4) {
        return None;
    }
    let v: Vec<f32> = b
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect();
    v.iter().all(|x| x.is_finite()).then_some(v)
}

/// Cosseno entre dois vetores (-1 a 1). `None` se as dimensões diferem ou algum é nulo.
#[must_use]
pub fn cosseno(a: &[f32], b: &[f32]) -> Option<f64> {
    if a.len() != b.len() || a.is_empty() {
        return None;
    }
    let (mut ab, mut aa, mut bb) = (0.0f64, 0.0f64, 0.0f64);
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (f64::from(*x), f64::from(*y));
        ab += x * y;
        aa += x * x;
        bb += y * y;
    }
    if aa <= 0.0 || bb <= 0.0 {
        return None;
    }
    Some(ab / (aa.sqrt() * bb.sqrt()))
}

/// Nome de Falante limpo: espaços únicos, até 80 caracteres. `None` se vazio.
#[must_use]
pub fn limpar_nome(n: &str) -> Option<String> {
    let juntos = n.split_whitespace().collect::<Vec<_>>().join(" ");
    let cortado: String = juntos.chars().take(80).collect();
    (!cortado.is_empty()).then_some(cortado)
}

/// Chave de comparação do nome (minúsculas).
#[must_use]
pub fn chave_do_nome(n: &str) -> String {
    n.to_lowercase()
}

// ------------------------------------------------------------------------- fila: Falantes

/// Ids a diarizar agora (Transcrição pronta, vozes pendentes, espera vencida).
///
/// # Errors
/// Falha do SQLite.
pub fn proximos_falantes(conn: &Connection, agora: i64, limite: u32) -> Resultado<Vec<i64>> {
    let mut st = conn.prepare(
        "SELECT id FROM guardados
         WHERE falantes_estado = 'pendente' AND transcricao_estado = 'pronta'
           AND estado = 'com_midia' AND COALESCE(falantes_proxima, 0) <= ?1
         ORDER BY falantes_proxima, id LIMIT ?2",
    )?;
    Ok(st
        .query_map(params![agora, i64::from(limite)], |l| l.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Registra a falha dos Falantes (`proxima = None` = desistiu).
///
/// # Errors
/// Falha do SQLite.
pub fn registrar_falha_falantes(
    conn: &Connection,
    id: i64,
    erro: &str,
    proxima: Option<i64>,
) -> Resultado<()> {
    match proxima {
        Some(p) => conn.execute(
            "UPDATE guardados SET falantes_tentativas = falantes_tentativas + 1,
                falantes_proxima = ?2, falantes_erro = ?3 WHERE id = ?1",
            params![id, p, erro],
        )?,
        None => conn.execute(
            "UPDATE guardados SET falantes_tentativas = falantes_tentativas + 1,
                falantes_estado = 'desistiu', falantes_proxima = NULL, falantes_erro = ?2
             WHERE id = ?1",
            params![id, erro],
        )?,
    };
    Ok(())
}

/// Quantas tentativas dos Falantes já houve.
///
/// # Errors
/// Falha do SQLite.
pub fn tentativas_falantes(conn: &Connection, id: i64) -> Resultado<u32> {
    Ok(conn
        .query_row(
            "SELECT falantes_tentativas FROM guardados WHERE id = ?1",
            [id],
            |l| l.get::<_, i64>(0),
        )?
        .try_into()
        .unwrap_or(0))
}

/// Reabre os Falantes de um Guardado que desistiu (ou refaz os pendentes agora).
///
/// # Errors
/// Falha do SQLite.
pub fn reagendar_falantes(conn: &Connection, id: i64, agora: i64) -> Resultado<bool> {
    Ok(conn.execute(
        "UPDATE guardados SET falantes_estado = 'pendente', falantes_tentativas = 0,
            falantes_proxima = ?2
         WHERE id = ?1 AND transcricao_estado = 'pronta'
           AND falantes_estado IN ('desistiu','pendente')",
        params![id, agora],
    )? > 0)
}

/// O que a diarização trouxe de um Falante: o rótulo e a impressão de voz, se veio.
#[derive(Debug, Clone, PartialEq)]
pub struct VozDoFalante {
    pub rotulo: String,
    pub embedding: Option<Vec<f32>>,
}

/// Grava o resultado da diarização: o rótulo de cada segmento (na ordem da Transcrição) e os
/// Falantes com a voz. Substitui o que havia (nomes e sugestões inclusive), reindexa os segmentos
/// e deixa a proposta de Falantes Sugeridos pendente.
///
/// # Errors
/// Falha do SQLite.
pub fn gravar_falantes(
    conn: &Connection,
    id: i64,
    rotulo_por_segmento: &[String],
    vozes: &[VozDoFalante],
) -> Resultado<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute("DELETE FROM guardado_falantes WHERE guardado_id = ?1", [id])?;
    tx.execute(
        "DELETE FROM guardado_falantes_sugeridos WHERE guardado_id = ?1",
        [id],
    )?;
    {
        let ordens: Vec<i64> = {
            let mut st = tx.prepare(
                "SELECT ordem FROM guardado_segmentos WHERE guardado_id = ?1 ORDER BY ordem",
            )?;
            st.query_map([id], |l| l.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        let mut up = tx.prepare(
            "UPDATE guardado_segmentos SET falante = ?3 WHERE guardado_id = ?1 AND ordem = ?2",
        )?;
        for (ordem, rotulo) in ordens.iter().zip(rotulo_por_segmento) {
            up.execute(params![id, ordem, rotulo])?;
        }
        let mut ins = tx.prepare(
            "INSERT OR REPLACE INTO guardado_falantes (guardado_id, rotulo, embedding)
             VALUES (?1, ?2, ?3)",
        )?;
        for v in vozes {
            let bytes = v.embedding.as_deref().map(embedding_para_bytes);
            ins.execute(params![id, v.rotulo, bytes])?;
        }
    }
    tx.execute(
        "UPDATE guardados SET falantes_estado = 'pronta', falantes_erro = NULL,
            falantes_proxima = NULL, falantes_sugestao_pendente = 1 WHERE id = ?1",
        [id],
    )?;
    reindexar_segmentos(&tx, id)?;
    tx.commit()?;
    Ok(())
}

/// Reescreve as linhas de Transcrição do índice: cada segmento com falante entra como
/// `Nome: texto` (o nome do usuário, ou o rótulo), então "Fulano" + palavra acha o trecho dele.
///
/// # Errors
/// Falha do SQLite.
pub fn reindexar_segmentos(conn: &Connection, id: i64) -> Resultado<()> {
    // SAVEPOINT (e não transação): pode ser chamada de dentro de outra transação.
    conn.execute_batch("SAVEPOINT seg")?;
    match reindexar_segmentos_interno(conn, id) {
        Ok(()) => conn.execute_batch("RELEASE seg")?,
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK TO seg; RELEASE seg");
            return Err(e);
        }
    }
    Ok(())
}

fn reindexar_segmentos_interno(conn: &Connection, id: i64) -> Resultado<()> {
    let tx = conn;
    tx.execute(
        "DELETE FROM guardados_fts WHERE guardado_id = ?1 AND origem = 'transcricao'",
        [id],
    )?;
    let removido: bool = tx
        .query_row(
            "SELECT estado = 'removido' FROM guardados WHERE id = ?1",
            [id],
            |l| l.get(0),
        )
        .optional()?
        .unwrap_or(true);
    if !removido {
        let mut st = tx.prepare(
            "SELECT s.inicio_s, s.texto, COALESCE(f.nome, s.falante)
             FROM guardado_segmentos s
             LEFT JOIN guardado_falantes f ON f.guardado_id = s.guardado_id AND f.rotulo = s.falante
             WHERE s.guardado_id = ?1 ORDER BY s.ordem",
        )?;
        let linhas: Vec<(f64, String, Option<String>)> = st
            .query_map([id], |l| Ok((l.get(0)?, l.get(1)?, l.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        drop(st);
        let mut fts = tx.prepare(
            "INSERT INTO guardados_fts (texto, guardado_id, origem, inicio_s)
             VALUES (?1, ?2, 'transcricao', ?3)",
        )?;
        for (inicio, texto, quem) in linhas {
            let t = match quem {
                Some(q) => format!("{q}: {texto}"),
                None => texto,
            };
            fts.execute(params![t, id, inicio])?;
        }
    }
    Ok(())
}

/// Um segmento da Transcrição com o Falante a que pertence.
#[derive(Debug, Clone, PartialEq)]
pub struct SegmentoComFalante {
    pub inicio_s: f64,
    pub fim_s: f64,
    pub texto: String,
    /// "Falante 1"...; `None` = Transcrição ainda sem diarização.
    pub rotulo: Option<String>,
    /// O nome dado ao Falante pelo usuário, se houver.
    pub nome: Option<String>,
}

/// Os segmentos da Transcrição em ordem, com rótulo e nome do Falante.
///
/// # Errors
/// Falha do SQLite.
pub fn segmentos_com_falantes(conn: &Connection, id: i64) -> Resultado<Vec<SegmentoComFalante>> {
    let mut st = conn.prepare(
        "SELECT s.inicio_s, s.fim_s, s.texto, s.falante, f.nome
         FROM guardado_segmentos s
         LEFT JOIN guardado_falantes f ON f.guardado_id = s.guardado_id AND f.rotulo = s.falante
         WHERE s.guardado_id = ?1 ORDER BY s.ordem",
    )?;
    Ok(st
        .query_map([id], |l| {
            Ok(SegmentoComFalante {
                inicio_s: l.get(0)?,
                fim_s: l.get(1)?,
                texto: l.get(2)?,
                rotulo: l.get(3)?,
                nome: l.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// O estado dos Falantes do Guardado (`sem_transcricao`, `pendente`, `pronta`, `desistiu`).
///
/// # Errors
/// Falha do SQLite.
pub fn estado_falantes(conn: &Connection, id: i64) -> Resultado<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT falantes_estado FROM guardados WHERE id = ?1",
            [id],
            |l| l.get(0),
        )
        .optional()?)
}

/// Os Falantes do Guardado, com trechos, duração e os nomes sugeridos ainda por decidir.
///
/// # Errors
/// Falha do SQLite.
pub fn listar_falantes(conn: &Connection, id: i64) -> Resultado<Vec<FalanteInfo>> {
    let mut st = conn.prepare(
        "SELECT f.rotulo, f.nome,
                (SELECT COUNT(*) FROM guardado_segmentos s
                  WHERE s.guardado_id = f.guardado_id AND s.falante = f.rotulo),
                (SELECT COALESCE(SUM(MAX(s.fim_s - s.inicio_s, 0)), 0) FROM guardado_segmentos s
                  WHERE s.guardado_id = f.guardado_id AND s.falante = f.rotulo)
         FROM guardado_falantes f WHERE f.guardado_id = ?1",
    )?;
    let mut falantes: Vec<FalanteInfo> = st
        .query_map([id], |l| {
            Ok(FalanteInfo {
                rotulo: l.get(0)?,
                nome: l.get(1)?,
                trechos: l.get::<_, i64>(2)?.try_into().unwrap_or(0),
                duracao_s: l.get(3)?,
                sugeridos: Vec::new(),
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    falantes.sort_by_key(|f| numero_do_rotulo(&f.rotulo));
    let mut sug = conn.prepare(
        "SELECT nome, similaridade FROM guardado_falantes_sugeridos
         WHERE guardado_id = ?1 AND rotulo = ?2 AND estado = 'sugerido'
         ORDER BY similaridade DESC, nome",
    )?;
    for f in &mut falantes {
        f.sugeridos = sug
            .query_map(params![id, f.rotulo], |l| {
                Ok(SugestaoDeFalante {
                    nome: l.get(0)?,
                    similaridade: l.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
    }
    Ok(falantes)
}

/// Ordena "Falante 2" antes de "Falante 10".
fn numero_do_rotulo(r: &str) -> (u32, String) {
    let n = r
        .rsplit(' ')
        .next()
        .and_then(|x| x.parse().ok())
        .unwrap_or(u32::MAX);
    (n, r.to_string())
}

/// Dá (ou tira, com `None`) o nome do Falante, reindexa a Transcrição e reabre a proposta de
/// Falantes Sugeridos nos outros Guardados. As sugestões deste Falante deixam de valer: a igual
/// ao nome dado vira aceita, as outras viram recusadas. `false` se o Falante não existe.
///
/// # Errors
/// Falha do SQLite.
pub fn nomear_falante(
    conn: &Connection,
    id: i64,
    rotulo: &str,
    nome: Option<&str>,
    agora: i64,
) -> Resultado<bool> {
    let nome = nome.and_then(limpar_nome);
    let chave = nome.as_deref().map(chave_do_nome);
    let tx = conn.unchecked_transaction()?;
    let n = tx.execute(
        "UPDATE guardado_falantes SET nome = ?3, nome_chave = ?4
         WHERE guardado_id = ?1 AND rotulo = ?2",
        params![id, rotulo, nome, chave],
    )?;
    if n == 0 {
        return Ok(false);
    }
    tx.execute(
        "UPDATE guardado_falantes_sugeridos
            SET estado = CASE WHEN nome_chave = ?3 THEN 'aceito' ELSE 'recusado' END,
                decidido_em = ?4
         WHERE guardado_id = ?1 AND rotulo = ?2 AND estado = 'sugerido'",
        params![id, rotulo, chave, agora],
    )?;
    reindexar_segmentos(&tx, id)?;
    if chave.is_some() {
        // Uma voz nomeada pode ser reconhecida em Guardados que já estavam prontos.
        tx.execute(
            "UPDATE guardados SET falantes_sugestao_pendente = 1
             WHERE id <> ?1 AND falantes_estado = 'pronta' AND estado <> 'removido'
               AND EXISTS (SELECT 1 FROM guardado_falantes f
                            WHERE f.guardado_id = guardados.id AND f.nome_chave IS NULL
                              AND f.embedding IS NOT NULL)",
            [id],
        )?;
    }
    tx.commit()?;
    Ok(true)
}

/// Os Falantes (rótulos) do Guardado que têm sugestão por decidir, e o nome que cada um teria
/// (a mais parecida, ou a de `nome` se pedida).
fn alvo_de_sugestoes(
    conn: &Connection,
    id: i64,
    rotulos: &[String],
    nome: Option<&str>,
) -> Resultado<Vec<(String, String)>> {
    let chave = nome.map(chave_do_nome);
    let mut st = conn.prepare(
        "SELECT rotulo, nome FROM guardado_falantes_sugeridos
         WHERE guardado_id = ?1 AND estado = 'sugerido' AND (?2 IS NULL OR nome_chave = ?2)
         ORDER BY rotulo, similaridade DESC, nome",
    )?;
    let linhas: Vec<(String, String)> = st
        .query_map(params![id, chave], |l| Ok((l.get(0)?, l.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut vistos: Vec<String> = Vec::new();
    let mut saida = Vec::new();
    for (r, n) in linhas {
        if (rotulos.is_empty() || rotulos.contains(&r)) && !vistos.contains(&r) {
            vistos.push(r.clone());
            saida.push((r, n));
        }
    }
    Ok(saida)
}

/// Aceita Falantes Sugeridos: o Falante recebe o nome proposto (o mais parecido de cada rótulo,
/// ou o de `nome`). Devolve `(rótulo, nome)` dos aceitos.
///
/// # Errors
/// Falha do SQLite.
pub fn aceitar_falantes_sugeridos(
    conn: &Connection,
    id: i64,
    rotulos: &[String],
    nome: Option<&str>,
    agora: i64,
) -> Resultado<Vec<(String, String)>> {
    let alvo = alvo_de_sugestoes(conn, id, rotulos, nome)?;
    for (r, n) in &alvo {
        nomear_falante(conn, id, r, Some(n), agora)?;
    }
    Ok(alvo)
}

/// Recusa Falantes Sugeridos; nunca voltam a ser propostos para esse Falante. Devolve
/// `(rótulo, nome)` dos recusados.
///
/// # Errors
/// Falha do SQLite.
pub fn recusar_falantes_sugeridos(
    conn: &Connection,
    id: i64,
    rotulos: &[String],
    nome: Option<&str>,
    agora: i64,
) -> Resultado<Vec<(String, String)>> {
    let chave = nome.map(chave_do_nome);
    let mut recusados = Vec::new();
    let mut st = conn.prepare(
        "SELECT rotulo, nome FROM guardado_falantes_sugeridos
         WHERE guardado_id = ?1 AND estado = 'sugerido' AND (?2 IS NULL OR nome_chave = ?2)",
    )?;
    let linhas: Vec<(String, String)> = st
        .query_map(params![id, chave], |l| Ok((l.get(0)?, l.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    drop(st);
    for (r, n) in linhas {
        if !rotulos.is_empty() && !rotulos.contains(&r) {
            continue;
        }
        conn.execute(
            "UPDATE guardado_falantes_sugeridos SET estado = 'recusado', decidido_em = ?4
             WHERE guardado_id = ?1 AND rotulo = ?2 AND nome_chave = ?3",
            params![id, r, chave_do_nome(&n), agora],
        )?;
        recusados.push((r, n));
    }
    Ok(recusados)
}

/// Falantes Sugeridos por decidir, em todos os Guardados (para o Hub), os mais parecidos primeiro.
///
/// # Errors
/// Falha do SQLite.
pub fn sugestoes_pendentes(
    conn: &Connection,
    limite: u32,
) -> Resultado<Vec<FalanteSugeridoPendente>> {
    let mut st = conn.prepare(
        "SELECT s.guardado_id, g.titulo, s.rotulo, s.nome, s.similaridade
         FROM guardado_falantes_sugeridos s JOIN guardados g ON g.id = s.guardado_id
         WHERE s.estado = 'sugerido' AND g.estado <> 'removido'
         ORDER BY s.guardado_id DESC, s.rotulo, s.similaridade DESC LIMIT ?1",
    )?;
    Ok(st
        .query_map([i64::from(limite)], |l| {
            Ok(FalanteSugeridoPendente {
                guardado_id: l.get(0)?,
                titulo: l.get(1)?,
                rotulo: l.get(2)?,
                nome: l.get(3)?,
                similaridade: l.get(4)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// Ids com a proposta de Falantes Sugeridos por fazer.
///
/// # Errors
/// Falha do SQLite.
pub fn proximos_a_sugerir_falantes(conn: &Connection, limite: u32) -> Resultado<Vec<i64>> {
    let mut st = conn.prepare(
        "SELECT id FROM guardados
         WHERE falantes_sugestao_pendente = 1 AND falantes_estado = 'pronta'
           AND estado <> 'removido'
         ORDER BY id LIMIT ?1",
    )?;
    Ok(st
        .query_map([i64::from(limite)], |l| l.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Vozes de referência: uma por nome, a média das impressões dos Falantes nomeados (de todos os
/// Guardados, menos `exceto`). `(nome para exibir, chave, vetor médio)`.
fn vozes_nomeadas(conn: &Connection, exceto: i64) -> Resultado<Vec<(String, String, Vec<f32>)>> {
    let mut st = conn.prepare(
        "SELECT f.nome, f.nome_chave, f.embedding FROM guardado_falantes f
         JOIN guardados g ON g.id = f.guardado_id
         WHERE f.nome_chave IS NOT NULL AND f.embedding IS NOT NULL
           AND f.guardado_id <> ?1 AND g.estado <> 'removido'
         ORDER BY f.nome_chave, f.guardado_id, f.rotulo",
    )?;
    let linhas: Vec<(String, String, Vec<u8>)> = st
        .query_map([exceto], |l| Ok((l.get(0)?, l.get(1)?, l.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    // (nome, chave, soma dos vetores unitários, quantos); só juntam vetores da mesma dimensão.
    let mut grupos: Vec<(String, String, Vec<f64>, u32)> = Vec::new();
    for (nome, chave, bytes) in linhas {
        let Some(v) = bytes_para_embedding(&bytes) else {
            continue;
        };
        let norma = v.iter().map(|x| f64::from(*x).powi(2)).sum::<f64>().sqrt();
        if norma <= 0.0 {
            continue;
        }
        match grupos
            .iter_mut()
            .find(|g| g.1 == chave && g.2.len() == v.len())
        {
            Some(g) => {
                for (s, x) in g.2.iter_mut().zip(&v) {
                    *s += f64::from(*x) / norma;
                }
                g.3 += 1;
            }
            None => grupos.push((
                nome,
                chave,
                v.iter().map(|x| f64::from(*x) / norma).collect(),
                1,
            )),
        }
    }
    Ok(grupos
        .into_iter()
        .map(|(n, c, soma, q)| {
            let media = soma.iter().map(|s| (*s / f64::from(q)) as f32).collect();
            (n, c, media)
        })
        .collect())
}

/// Propõe Falantes Sugeridos para os Falantes **sem nome** do Guardado: cada voz de referência
/// com cosseno de pelo menos `limiar` vira sugestão (até [`MAX_SUGESTOES_POR_FALANTE`] por
/// Falante). Sugestão já existente (inclusive recusada) não é refeita. Encerra a proposta do
/// Guardado e devolve quantas sugestões novas nasceram.
///
/// # Errors
/// Falha do SQLite.
pub fn calcular_sugestoes_de_falantes(
    conn: &Connection,
    id: i64,
    limiar: f64,
    agora: i64,
) -> Resultado<u32> {
    let referencias = vozes_nomeadas(conn, id)?;
    let tx = conn.unchecked_transaction()?;
    let mut novas = 0u32;
    if !referencias.is_empty() {
        let mut st = tx.prepare(
            "SELECT rotulo, embedding FROM guardado_falantes
             WHERE guardado_id = ?1 AND nome_chave IS NULL AND embedding IS NOT NULL",
        )?;
        let candidatos: Vec<(String, Vec<u8>)> = st
            .query_map([id], |l| Ok((l.get(0)?, l.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        drop(st);
        for (rotulo, bytes) in candidatos {
            let Some(v) = bytes_para_embedding(&bytes) else {
                continue;
            };
            let mut parecidos: Vec<(&str, &str, f64)> = referencias
                .iter()
                .filter_map(|(n, c, r)| Some((n.as_str(), c.as_str(), cosseno(&v, r)?)))
                .filter(|(_, _, s)| *s >= limiar)
                .collect();
            parecidos.sort_by(|a, b| b.2.total_cmp(&a.2));
            for (nome, chave, sim) in parecidos.into_iter().take(MAX_SUGESTOES_POR_FALANTE) {
                novas += u32::try_from(tx.execute(
                    "INSERT OR IGNORE INTO guardado_falantes_sugeridos
                        (guardado_id, rotulo, nome, nome_chave, similaridade, sugerido_em)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![id, rotulo, nome, chave, sim.min(1.0), agora],
                )?)
                .unwrap_or(0);
            }
        }
    }
    tx.execute(
        "UPDATE guardados SET falantes_sugestao_pendente = 0 WHERE id = ?1",
        [id],
    )?;
    tx.commit()?;
    Ok(novas)
}

// -------------------------------------------------------------------------------- Captura

/// Ids a capturar agora (pendentes com espera vencida, sem os removidos).
///
/// # Errors
/// Falha do SQLite.
pub fn proximas_capturas(conn: &Connection, agora: i64, limite: u32) -> Resultado<Vec<i64>> {
    let mut st = conn.prepare(
        "SELECT id FROM guardados
         WHERE captura_estado = 'pendente' AND estado <> 'removido'
           AND COALESCE(captura_proxima, 0) <= ?1
         ORDER BY captura_proxima, id LIMIT ?2",
    )?;
    Ok(st
        .query_map(params![agora, i64::from(limite)], |l| l.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

fn cortar(t: &str) -> String {
    t.chars().take(MAX_TEXTO_CAPTURA).collect()
}

/// Grava o texto da Captura (substitui a anterior), marca a etapa pronta e põe o texto e os
/// comentários no índice.
///
/// # Errors
/// Falha do SQLite.
pub fn gravar_captura(
    conn: &Connection,
    id: i64,
    titulo: Option<&str>,
    texto: &str,
    comentarios: &str,
    imagens: u32,
    agora: i64,
) -> Resultado<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "INSERT INTO guardado_capturas (guardado_id, titulo, texto, comentarios, imagens, capturado_em)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(guardado_id) DO UPDATE SET titulo = ?2, texto = ?3, comentarios = ?4,
            imagens = ?5, capturado_em = ?6",
        params![id, titulo, cortar(texto), cortar(comentarios), i64::from(imagens), agora],
    )?;
    tx.execute(
        "UPDATE guardados SET captura_estado = 'pronta', captura_erro = NULL,
            captura_proxima = NULL WHERE id = ?1",
        [id],
    )?;
    crate::guardados::reindexar_texto(&tx, id)?;
    tx.commit()?;
    Ok(())
}

/// Registra a falha da Captura (`proxima = None` = desistiu).
///
/// # Errors
/// Falha do SQLite.
pub fn registrar_falha_captura(
    conn: &Connection,
    id: i64,
    erro: &str,
    proxima: Option<i64>,
) -> Resultado<()> {
    match proxima {
        Some(p) => conn.execute(
            "UPDATE guardados SET captura_tentativas = captura_tentativas + 1,
                captura_proxima = ?2, captura_erro = ?3 WHERE id = ?1",
            params![id, p, erro],
        )?,
        None => conn.execute(
            "UPDATE guardados SET captura_tentativas = captura_tentativas + 1,
                captura_estado = 'desistiu', captura_proxima = NULL, captura_erro = ?2
             WHERE id = ?1",
            params![id, erro],
        )?,
    };
    Ok(())
}

/// Quantas tentativas da Captura já houve.
///
/// # Errors
/// Falha do SQLite.
pub fn tentativas_captura(conn: &Connection, id: i64) -> Resultado<u32> {
    Ok(conn
        .query_row(
            "SELECT captura_tentativas FROM guardados WHERE id = ?1",
            [id],
            |l| l.get::<_, i64>(0),
        )?
        .try_into()
        .unwrap_or(0))
}

/// Reabre a Captura (desistiu, ou refaz) para tentar agora.
///
/// # Errors
/// Falha do SQLite.
pub fn reagendar_captura(conn: &Connection, id: i64, agora: i64) -> Resultado<bool> {
    Ok(conn.execute(
        "UPDATE guardados SET captura_estado = 'pendente', captura_tentativas = 0,
            captura_proxima = ?2
         WHERE id = ?1 AND estado <> 'removido' AND captura_estado IN ('desistiu','pendente')",
        params![id, agora],
    )? > 0)
}

/// O texto da Captura que o índice usa: texto e comentários, juntos.
///
/// # Errors
/// Falha do SQLite.
pub fn texto_para_indice(conn: &Connection, id: i64) -> Resultado<String> {
    let r: Option<(String, String)> = conn
        .query_row(
            "SELECT texto, comentarios FROM guardado_capturas WHERE guardado_id = ?1",
            [id],
            |l| Ok((l.get(0)?, l.get(1)?)),
        )
        .optional()?;
    Ok(r.map(|(t, c)| format!("{t}\n{c}")).unwrap_or_default())
}

/// O estado da Captura de um Guardado.
///
/// # Errors
/// Falha do SQLite.
pub fn captura_info(conn: &Connection, id: i64) -> Resultado<Option<CapturaInfo>> {
    let Some((estado, tentativas, proxima, erro)): Option<(
        String,
        i64,
        Option<i64>,
        Option<String>,
    )> = conn
        .query_row(
            "SELECT captura_estado, captura_tentativas, captura_proxima, captura_erro
             FROM guardados WHERE id = ?1",
            [id],
            |l| Ok((l.get(0)?, l.get(1)?, l.get(2)?, l.get(3)?)),
        )
        .optional()?
    else {
        return Ok(None);
    };
    let cap: Option<(Option<String>, i64, i64, i64, i64)> = conn
        .query_row(
            "SELECT titulo, length(texto), length(comentarios), imagens, capturado_em
             FROM guardado_capturas WHERE guardado_id = ?1",
            [id],
            |l| Ok((l.get(0)?, l.get(1)?, l.get(2)?, l.get(3)?, l.get(4)?)),
        )
        .optional()?;
    let u = |n: i64| u32::try_from(n).unwrap_or(0);
    Ok(Some(CapturaInfo {
        guardado_id: id,
        estado,
        tentativas: u(tentativas),
        proxima_tentativa: proxima,
        ultimo_erro: erro,
        titulo_da_pagina: cap.as_ref().and_then(|c| c.0.clone()),
        texto_caracteres: cap.as_ref().map_or(0, |c| u(c.1)),
        comentarios_caracteres: cap.as_ref().map_or(0, |c| u(c.2)),
        imagens: cap.as_ref().map_or(0, |c| u(c.3)),
        capturado_em: cap.map(|c| c.4),
    }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod testes {
    use super::*;

    #[test]
    fn embedding_ida_e_volta_e_cosseno() {
        let v = vec![0.5f32, -1.0, 2.25];
        assert_eq!(bytes_para_embedding(&embedding_para_bytes(&v)).unwrap(), v);
        assert!(bytes_para_embedding(&[1, 2, 3]).is_none());
        assert!(bytes_para_embedding(&[]).is_none());
        assert!((cosseno(&[1.0, 0.0], &[2.0, 0.0]).unwrap() - 1.0).abs() < 1e-9);
        assert!(cosseno(&[1.0, 0.0], &[0.0, 3.0]).unwrap().abs() < 1e-9);
        assert!(cosseno(&[1.0], &[1.0, 2.0]).is_none());
        assert!(cosseno(&[0.0, 0.0], &[1.0, 2.0]).is_none());
    }

    #[test]
    fn nome_limpo_e_chave() {
        assert_eq!(limpar_nome("  Ana   Maria ").as_deref(), Some("Ana Maria"));
        assert_eq!(limpar_nome("   "), None);
        assert_eq!(chave_do_nome("ANA"), "ana");
    }

    #[test]
    fn rotulos_ordenam_por_numero() {
        assert!(numero_do_rotulo("Falante 2") < numero_do_rotulo("Falante 10"));
    }
}
