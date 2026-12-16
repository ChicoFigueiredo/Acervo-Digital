//! Guardado de arquivo e metadados completos da plataforma (ADR 0017, migração 0020): inserção
//! do Guardado de arquivo, Autores, hashtags, legendas, contagens, texto de PDF e a fila de
//! extração. Funções recebem `&Connection`; `agora` (segundos Unix) vem do chamador. Só o agente
//! escreve (ADR 0004).

use dag_core::{ArquivoGuardado, AutorInfo, DetalhesPlataforma, EstadoExtracao, LegendaInfo};
use rusqlite::{Connection, OptionalExtension, params};

use crate::Resultado;
use crate::guardados::{Insercao, MetadadosMidia, reindexar_texto};

/// O que o `midia.info.json` (ou, no futuro, outra fonte) diz sobre um Guardado de link.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InfoPlataforma {
    /// Os campos que já existiam no Guardado (título, duração, data de publicação...).
    pub meta: MetadadosMidia,
    pub detalhes: DetalhesPlataforma,
    /// O que identifica o Autor na plataforma (id do canal, senão o do usuário, senão o nome em
    /// minúsculas). Sem ele o Autor não é guardado como entidade.
    pub autor_chave: Option<String>,
}

/// Prefixo do endereço sintético de um Guardado de arquivo.
pub const PREFIXO_ARQUIVO: &str = "arquivo:";

/// Cria o Guardado de arquivo, ou devolve o que já existe para o mesmo conteúdo (SHA-256). O
/// arquivo ainda não foi gravado: o Guardado fica `pendente` **fora** da fila de download
/// (`proxima_tentativa` nula).
///
/// # Errors
/// Falha do SQLite.
pub fn inserir_arquivo(
    conn: &Connection,
    arq: &ArquivoGuardado,
    ocr_texto: Option<&str>,
    capturado_em: Option<i64>,
    origem_externa: Option<&str>,
    agora: i64,
) -> Resultado<Insercao> {
    let canonica = format!("{PREFIXO_ARQUIVO}{}", arq.sha256);
    if let Some(id) = conn
        .query_row(
            "SELECT id FROM guardados WHERE url_canonica = ?1",
            [&canonica],
            |l| l.get::<_, i64>(0),
        )
        .optional()?
    {
        return Ok(Insercao { id, novo: false });
    }
    let nome: String = arq
        .nome
        .chars()
        .filter(|c| !c.is_control())
        .take(255)
        .collect();
    let ocr = ocr_texto.map(str::trim).filter(|t| !t.is_empty());
    conn.execute(
        "INSERT INTO guardados (url, url_canonica, plataforma, origem_externa, recebido_em, tipo,
                                titulo, arquivo_nome, arquivo_mime, arquivo_tamanho,
                                arquivo_sha256, ocr_texto, capturado_em)
         VALUES (?1, ?2, 'arquivo', ?3, ?4, 'arquivo', ?5, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            format!("{PREFIXO_ARQUIVO}{nome}"),
            canonica,
            origem_externa,
            agora,
            nome,
            arq.mime,
            i64::try_from(arq.tamanho).unwrap_or(i64::MAX),
            arq.sha256,
            ocr,
            capturado_em,
        ],
    )?;
    let id = conn.last_insert_rowid();
    reindexar_texto(conn, id)?;
    Ok(Insercao { id, novo: true })
}

/// O arquivo de um Guardado de arquivo, se ele é um.
///
/// # Errors
/// Falha do SQLite.
pub fn arquivo_de(conn: &Connection, id: i64) -> Resultado<Option<ArquivoGuardado>> {
    Ok(conn
        .query_row(
            "SELECT arquivo_nome, arquivo_mime, arquivo_tamanho, arquivo_sha256
             FROM guardados WHERE id = ?1 AND tipo = 'arquivo'",
            [id],
            |l| {
                Ok(ArquivoGuardado {
                    nome: l.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    mime: l.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    tamanho: u64::try_from(l.get::<_, Option<i64>>(2)?.unwrap_or(0)).unwrap_or(0),
                    sha256: l.get::<_, Option<String>>(3)?.unwrap_or_default(),
                })
            },
        )
        .optional()?)
}

/// Texto do tipo de mídia: o que decide a fila de cada Guardado de arquivo.
#[must_use]
pub fn mime_e_audio_ou_video(mime: &str) -> bool {
    mime.starts_with("video/") || mime.starts_with("audio/")
}

/// Registra que o arquivo do Guardado foi gravado e conferido. Vídeo e áudio entram na fila da
/// Transcrição; PDF, na da extração de texto; foto não tem etapa (o `ocr_texto` já foi
/// indexado). Idempotente: repetir não refaz uma Transcrição ou extração já pronta.
///
/// # Errors
/// Falha do SQLite.
pub fn registrar_arquivo_gravado(
    conn: &Connection,
    id: i64,
    nome_gravado: &str,
    agora: i64,
) -> Resultado<()> {
    let Some(arq) = arquivo_de(conn, id)? else {
        return Ok(());
    };
    let transcrever = mime_e_audio_ou_video(&arq.mime);
    let extrair = arq.mime == "application/pdf";
    conn.execute(
        "UPDATE guardados SET estado = 'com_midia', midia = ?2,
            tentativas = 0, proxima_tentativa = NULL, ultimo_erro = NULL, causa_erro = NULL,
            transcricao_estado = CASE
                WHEN NOT ?3 THEN transcricao_estado
                WHEN transcricao_estado = 'pronta' THEN 'pronta'
                ELSE 'pendente' END,
            transcricao_proxima = CASE WHEN ?3 AND transcricao_estado <> 'pronta' THEN ?5
                                       ELSE transcricao_proxima END,
            extracao_estado = CASE
                WHEN NOT ?4 THEN extracao_estado
                WHEN extracao_estado = 'pronta' THEN 'pronta'
                ELSE 'pendente' END
         WHERE id = ?1 AND estado <> 'removido'",
        params![id, nome_gravado, transcrever, extrair, agora],
    )?;
    reindexar_texto(conn, id)
}

// ------------------------------------------------------------------------- Autor e detalhes

fn texto_nao_vazio(t: Option<&str>) -> Option<&str> {
    t.map(str::trim).filter(|s| !s.is_empty())
}

fn upsert_autor(
    conn: &Connection,
    plataforma: &str,
    chave: &str,
    a: &AutorInfo,
    agora: i64,
) -> Resultado<i64> {
    conn.execute(
        "INSERT INTO guardados_autores (plataforma, chave, nome, usuario, canal, canal_url,
                                        atualizado_em)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT (plataforma, chave) DO UPDATE SET
            nome = COALESCE(excluded.nome, nome), usuario = COALESCE(excluded.usuario, usuario),
            canal = COALESCE(excluded.canal, canal),
            canal_url = COALESCE(excluded.canal_url, canal_url),
            atualizado_em = excluded.atualizado_em",
        params![
            plataforma,
            chave,
            texto_nao_vazio(a.nome.as_deref()),
            texto_nao_vazio(a.usuario.as_deref()),
            texto_nao_vazio(a.canal.as_deref()),
            texto_nao_vazio(a.canal_url.as_deref()),
            agora
        ],
    )?;
    Ok(conn.query_row(
        "SELECT id FROM guardados_autores WHERE plataforma = ?1 AND chave = ?2",
        params![plataforma, chave],
        |l| l.get(0),
    )?)
}

/// Grava os metadados completos do Guardado e reindexa. **Idempotente**: hashtags e legendas são
/// trocadas por inteiro, o Autor é reaproveitado pela `chave`, e os campos antigos (título,
/// duração, plataforma) só preenchem o que ainda estava vazio. Marca `info_lido_em`.
///
/// # Errors
/// Falha do SQLite.
pub fn gravar_info_plataforma(
    conn: &Connection,
    id: i64,
    info: &InfoPlataforma,
    agora: i64,
) -> Resultado<()> {
    let tx = conn.unchecked_transaction()?;
    let plataforma: String = tx.query_row(
        "SELECT COALESCE(?2, plataforma) FROM guardados WHERE id = ?1",
        params![id, info.meta.plataforma],
        |l| l.get(0),
    )?;
    let autor_id = match (&info.detalhes.autor, &info.autor_chave) {
        (Some(a), Some(chave)) => Some(upsert_autor(&tx, &plataforma, chave, a, agora)?),
        _ => None,
    };
    let d = &info.detalhes;
    tx.execute(
        "UPDATE guardados SET
            titulo = COALESCE(titulo, ?2), autor = COALESCE(autor, ?3),
            duracao_s = COALESCE(duracao_s, ?4), data_envio = COALESCE(?5, data_envio),
            plataforma = ?6, autor_id = COALESCE(?7, autor_id), descricao = ?8,
            id_plataforma = ?9, visualizacoes = ?10, curtidas = ?11, comentarios = ?12,
            info_lido_em = ?13
         WHERE id = ?1",
        params![
            id,
            info.meta.titulo,
            info.meta.autor,
            info.meta.duracao_s,
            info.meta.data_envio,
            plataforma,
            autor_id,
            texto_nao_vazio(d.descricao.as_deref()),
            texto_nao_vazio(d.id_plataforma.as_deref()),
            d.visualizacoes,
            d.curtidas,
            d.comentarios,
            agora
        ],
    )?;
    tx.execute("DELETE FROM guardado_hashtags WHERE guardado_id = ?1", [id])?;
    for h in &d.hashtags {
        tx.execute(
            "INSERT OR IGNORE INTO guardado_hashtags (guardado_id, hashtag) VALUES (?1, ?2)",
            params![id, h],
        )?;
    }
    tx.execute("DELETE FROM guardado_legendas WHERE guardado_id = ?1", [id])?;
    for l in &d.legendas {
        tx.execute(
            "INSERT OR IGNORE INTO guardado_legendas (guardado_id, idioma, automatica)
             VALUES (?1, ?2, ?3)",
            params![id, l.idioma, l.automatica],
        )?;
    }
    tx.commit()?;
    reindexar_texto(conn, id)
}

/// Marca o Guardado como já visto pela leitura do `midia.info.json` mesmo sem o arquivo (para a
/// tarefa de reprocessamento não voltar a ele; um download novo regrava tudo).
///
/// # Errors
/// Falha do SQLite.
pub fn marcar_info_lido(conn: &Connection, id: i64, agora: i64) -> Resultado<()> {
    conn.execute(
        "UPDATE guardados SET info_lido_em = ?2 WHERE id = ?1",
        params![id, agora],
    )?;
    Ok(())
}

/// Guardados de link já baixados cujo `midia.info.json` ainda não foi lido (ou todos, se
/// `todos`), do mais antigo ao mais novo.
///
/// # Errors
/// Falha do SQLite.
pub fn proximos_a_reprocessar(
    conn: &Connection,
    todos: bool,
    depois_de: i64,
    limite: u32,
) -> Resultado<Vec<i64>> {
    let mut st = conn.prepare(
        "SELECT id FROM guardados
         WHERE tipo = 'link' AND estado = 'com_midia' AND pasta IS NOT NULL AND id > ?3
           AND (?1 OR info_lido_em IS NULL)
         ORDER BY id LIMIT ?2",
    )?;
    Ok(st
        .query_map(params![todos, i64::from(limite), depois_de], |l| l.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Os metadados completos de um Guardado, se já foram lidos.
///
/// # Errors
/// Falha do SQLite.
pub fn detalhes_de(conn: &Connection, id: i64) -> Resultado<Option<DetalhesPlataforma>> {
    let base = conn
        .query_row(
            "SELECT g.info_lido_em, g.autor_id, g.descricao, g.id_plataforma, g.visualizacoes,
                    g.curtidas, g.comentarios
             FROM guardados g WHERE g.id = ?1",
            [id],
            |l| {
                Ok((
                    l.get::<_, Option<i64>>(0)?,
                    l.get::<_, Option<i64>>(1)?,
                    l.get::<_, Option<String>>(2)?,
                    l.get::<_, Option<String>>(3)?,
                    l.get::<_, Option<i64>>(4)?,
                    l.get::<_, Option<i64>>(5)?,
                    l.get::<_, Option<i64>>(6)?,
                ))
            },
        )
        .optional()?;
    let Some((lido, autor_id, descricao, id_plataforma, visualizacoes, curtidas, comentarios)) =
        base
    else {
        return Ok(None);
    };
    if lido.is_none() {
        return Ok(None);
    }
    let autor = autor_id
        .map(|a| {
            conn.query_row(
                "SELECT id, nome, usuario, canal, canal_url FROM guardados_autores WHERE id = ?1",
                [a],
                |l| {
                    Ok(AutorInfo {
                        id: l.get(0)?,
                        nome: l.get(1)?,
                        usuario: l.get(2)?,
                        canal: l.get(3)?,
                        canal_url: l.get(4)?,
                    })
                },
            )
            .optional()
        })
        .transpose()?
        .flatten();
    let hashtags = conn
        .prepare("SELECT hashtag FROM guardado_hashtags WHERE guardado_id = ?1 ORDER BY hashtag")?
        .query_map([id], |l| l.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let legendas = conn
        .prepare(
            "SELECT idioma, automatica FROM guardado_legendas WHERE guardado_id = ?1
             ORDER BY automatica, idioma",
        )?
        .query_map([id], |l| {
            Ok(LegendaInfo {
                idioma: l.get(0)?,
                automatica: l.get::<_, i64>(1)? != 0,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let d = DetalhesPlataforma {
        autor,
        descricao,
        hashtags,
        id_plataforma,
        visualizacoes,
        curtidas,
        comentarios,
        legendas,
    };
    // Info lido mas sem nada dentro (arquivo vazio ou ilegível): não há o que mostrar.
    Ok((d != DetalhesPlataforma::default()).then_some(d))
}

// ------------------------------------------------------------------------ extração de PDF

/// Estado da extração (para a leitura do Guardado).
#[must_use]
pub fn extracao_de_texto(t: &str) -> EstadoExtracao {
    EstadoExtracao::de_texto(t).unwrap_or(EstadoExtracao::NaoSeAplica)
}

/// Ids de PDFs com texto por extrair.
///
/// # Errors
/// Falha do SQLite.
pub fn proximas_extracoes(conn: &Connection, limite: u32) -> Resultado<Vec<i64>> {
    let mut st = conn.prepare(
        "SELECT id FROM guardados
         WHERE extracao_estado = 'pendente' AND estado = 'com_midia' ORDER BY id LIMIT ?1",
    )?;
    Ok(st
        .query_map([i64::from(limite)], |l| l.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Quantos PDFs esperam a extração.
///
/// # Errors
/// Falha do SQLite.
pub fn contar_extracoes_pendentes(conn: &Connection) -> Resultado<u32> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM guardados
         WHERE extracao_estado = 'pendente' AND estado = 'com_midia'",
        [],
        |l| l.get(0),
    )?;
    Ok(u32::try_from(n).unwrap_or(u32::MAX))
}

/// Grava o texto extraído do PDF (substitui o anterior) e o indexa.
///
/// # Errors
/// Falha do SQLite.
pub fn gravar_documento(conn: &Connection, id: i64, texto: &str) -> Resultado<()> {
    conn.execute(
        "INSERT INTO guardado_documento (guardado_id, texto) VALUES (?1, ?2)
         ON CONFLICT (guardado_id) DO UPDATE SET texto = excluded.texto",
        params![id, texto],
    )?;
    conn.execute(
        "UPDATE guardados SET extracao_estado = 'pronta', extracao_erro = NULL WHERE id = ?1",
        [id],
    )?;
    reindexar_texto(conn, id)
}

/// A extração falhou: o Guardado desiste (até `reagendar_extracao`).
///
/// # Errors
/// Falha do SQLite.
pub fn registrar_falha_extracao(conn: &Connection, id: i64, erro: &str) -> Resultado<()> {
    conn.execute(
        "UPDATE guardados SET extracao_estado = 'desistiu', extracao_erro = ?2 WHERE id = ?1",
        params![id, erro],
    )?;
    Ok(())
}

/// Reabre a extração que desistiu (`retentar`).
///
/// # Errors
/// Falha do SQLite.
pub fn reagendar_extracao(conn: &Connection, id: i64) -> Resultado<bool> {
    Ok(conn.execute(
        "UPDATE guardados SET extracao_estado = 'pendente', extracao_erro = NULL
         WHERE id = ?1 AND extracao_estado = 'desistiu'",
        [id],
    )? > 0)
}

// ---------------------------------------------------------------------------- indexação

/// Linhas extras do índice de busca de um Guardado: `(origem, texto)`. Usada por
/// `reindexar_texto`; os segmentos da Transcrição têm linhas próprias.
///
/// # Errors
/// Falha do SQLite.
pub(crate) fn linhas_extras_do_indice(
    conn: &Connection,
    id: i64,
) -> Resultado<Vec<(&'static str, String)>> {
    let mut v = Vec::new();
    let (autor_id, descricao, ocr): (Option<i64>, Option<String>, Option<String>) = conn
        .query_row(
            "SELECT autor_id, descricao, ocr_texto FROM guardados WHERE id = ?1",
            [id],
            |l| Ok((l.get(0)?, l.get(1)?, l.get(2)?)),
        )?;
    if let Some(a) = autor_id {
        let partes: Option<[Option<String>; 4]> = conn
            .query_row(
                "SELECT nome, usuario, canal, canal_url FROM guardados_autores WHERE id = ?1",
                [a],
                |l| Ok([l.get(0)?, l.get(1)?, l.get(2)?, l.get(3)?]),
            )
            .optional()?;
        if let Some(campos) = partes {
            let t = campos.into_iter().flatten().collect::<Vec<_>>().join(" ");
            v.push(("autor", t));
        }
    }
    if let Some(d) = descricao {
        v.push(("descricao", d));
    }
    let hashtags: Vec<String> = conn
        .prepare("SELECT hashtag FROM guardado_hashtags WHERE guardado_id = ?1 ORDER BY hashtag")?
        .query_map([id], |l| l.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if !hashtags.is_empty() {
        v.push(("hashtags", hashtags.join(" ")));
    }
    if let Some(o) = ocr {
        v.push(("ocr", o));
    }
    let doc: Option<String> = conn
        .query_row(
            "SELECT texto FROM guardado_documento WHERE guardado_id = ?1",
            [id],
            |l| l.get(0),
        )
        .optional()?;
    if let Some(d) = doc {
        // Uma linha do índice por página (o `pdftotext` separa páginas com `\f`): o trecho
        // devolvido pela busca fica curto e perto do que casou.
        for pagina in d.split('\u{c}') {
            if !pagina.trim().is_empty() {
                v.push(("documento", pagina.trim().to_string()));
            }
        }
    }
    Ok(v)
}
