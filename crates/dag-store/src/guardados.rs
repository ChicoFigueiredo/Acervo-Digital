//! Guardados no Catálogo (ADR 0010, migração 0017): cadastro, fila persistente, Tags, Tags
//! Sugeridas, Transcrição, busca FTS5, cookies cifrados e alertas. Funções recebem `&Connection`;
//! o instante `agora` (segundos Unix) vem do chamador. Só o agente escreve (ADR 0004).
//!
//! O texto que a busca indexa fica em `guardados_fts`, mantida aqui: cada escrita que muda título,
//! texto, Tags ou segmentos reindexa na mesma transação.

use dag_core::{
    AchadoBusca, AlertaGuardados, ArquivoGuardado, CausaFalha, EstadoGuardado, EstadoTranscricao,
    FilaGuardados, GuardadoInfo, GuardadoResumo, OrigemAchado,
};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::Resultado;
use crate::guardados_arquivo::{detalhes_de, extracao_de_texto, linhas_extras_do_indice};

/// Um segmento da Transcrição, em segundos desde o início da mídia.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SegmentoTranscricao {
    pub inicio_s: f64,
    pub fim_s: f64,
    pub texto: String,
}

/// Metadados que o download traz.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MetadadosMidia {
    pub titulo: Option<String>,
    pub autor: Option<String>,
    pub duracao_s: Option<f64>,
    pub data_envio: Option<i64>,
    /// `youtube`, `instagram`, `facebook`...; `None` mantém a plataforma deduzida do link.
    pub plataforma: Option<String>,
}

/// Resultado de [`inserir`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Insercao {
    pub id: i64,
    /// `false` quando o link já existia.
    pub novo: bool,
}

/// Nome de Tag normalizado: minúsculas, espaços internos únicos, sem `#`. `None` se vazio.
#[must_use]
pub fn normalizar_tag(t: &str) -> Option<String> {
    let t = t.trim().trim_start_matches('#');
    let juntas: Vec<&str> = t.split_whitespace().collect();
    let n = juntas.join(" ").to_lowercase();
    if n.is_empty() || n.chars().count() > 60 {
        None
    } else {
        Some(n)
    }
}

/// Cria o Guardado, ou devolve o que já existe para o mesmo link canônico.
///
/// # Errors
/// Falha do SQLite.
pub fn inserir(
    conn: &Connection,
    url: &str,
    url_canonica: &str,
    plataforma: &str,
    origem_externa: Option<&str>,
    agora: i64,
) -> Resultado<Insercao> {
    if let Some(id) = conn
        .query_row(
            "SELECT id FROM guardados WHERE url_canonica = ?1",
            [url_canonica],
            |l| l.get::<_, i64>(0),
        )
        .optional()?
    {
        return Ok(Insercao { id, novo: false });
    }
    conn.execute(
        "INSERT INTO guardados (url, url_canonica, plataforma, origem_externa, recebido_em,
                                proxima_tentativa)
         VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
        params![url, url_canonica, plataforma, origem_externa, agora],
    )?;
    Ok(Insercao {
        id: conn.last_insert_rowid(),
        novo: true,
    })
}

/// Junta `texto` ao do Guardado (separado por linha em branco) se ainda não estiver nele.
///
/// # Errors
/// Falha do SQLite.
pub fn acrescentar_texto(conn: &Connection, id: i64, texto: &str) -> Resultado<()> {
    let texto = texto.trim();
    if texto.is_empty() {
        return Ok(());
    }
    let atual: String = conn.query_row("SELECT texto FROM guardados WHERE id = ?1", [id], |l| {
        l.get(0)
    })?;
    if atual.contains(texto) {
        return Ok(());
    }
    let novo = if atual.is_empty() {
        texto.to_string()
    } else {
        format!("{atual}\n\n{texto}")
    };
    conn.execute(
        "UPDATE guardados SET texto = ?2 WHERE id = ?1",
        params![id, novo],
    )?;
    reindexar_texto(conn, id)
}

/// Qualidade de cada selo de origem do texto (maior = melhor).
fn qualidade_origem(o: &str) -> u8 {
    match o {
        "typed" => 3,
        "voice_service" => 2,
        _ => 1,
    }
}

/// Registra como o texto do usuário foi escrito. Com vários envios do mesmo link vale o **pior**
/// selo (`voice_device` < `voice_service` < `typed`): o texto do Guardado mistura todos eles.
/// Origem desconhecida é ignorada.
///
/// # Errors
/// Falha do SQLite.
pub fn definir_origem_texto(conn: &Connection, id: i64, origem: &str) -> Resultado<()> {
    if !matches!(origem, "typed" | "voice_service" | "voice_device") {
        return Ok(());
    }
    let atual: Option<String> = conn.query_row(
        "SELECT origem_texto FROM guardados WHERE id = ?1",
        [id],
        |l| l.get(0),
    )?;
    if atual
        .as_deref()
        .is_none_or(|a| qualidade_origem(origem) < qualidade_origem(a))
    {
        conn.execute(
            "UPDATE guardados SET origem_texto = ?2 WHERE id = ?1",
            params![id, origem],
        )?;
    }
    Ok(())
}

/// Grava o instante em que o usuário enviou o link (o primeiro envio vale).
///
/// # Errors
/// Falha do SQLite.
pub fn definir_compartilhado_em(conn: &Connection, id: i64, instante: i64) -> Resultado<()> {
    conn.execute(
        "UPDATE guardados SET compartilhado_em = ?2 WHERE id = ?1 AND compartilhado_em IS NULL",
        params![id, instante],
    )?;
    Ok(())
}

/// O Guardado a que este envio (`shareId`) já deu origem, se houver.
///
/// # Errors
/// Falha do SQLite.
pub fn envio_recebido(conn: &Connection, envio_id: &str) -> Resultado<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT guardado_id FROM guardados_envios WHERE envio_id = ?1",
            [envio_id],
            |l| l.get(0),
        )
        .optional()?)
}

/// Anota que este envio foi gravado no Guardado `id`.
///
/// # Errors
/// Falha do SQLite.
pub fn registrar_envio(conn: &Connection, envio_id: &str, id: i64, agora: i64) -> Resultado<()> {
    conn.execute(
        "INSERT OR IGNORE INTO guardados_envios (envio_id, guardado_id, recebido_em)
         VALUES (?1, ?2, ?3)",
        params![envio_id, id, agora],
    )?;
    Ok(())
}

/// Tags do usuário em uso por Guardados não removidos, as mais usadas primeiro (empate: ordem
/// alfabética).
///
/// # Errors
/// Falha do SQLite.
pub fn tags_conhecidas(conn: &Connection, limite: u32) -> Resultado<Vec<String>> {
    let mut st = conn.prepare(
        "SELECT t.tag FROM guardado_tags t JOIN guardados g ON g.id = t.guardado_id
         WHERE g.estado <> 'removido'
         GROUP BY t.tag ORDER BY COUNT(*) DESC, t.tag LIMIT ?1",
    )?;
    Ok(st
        .query_map([i64::from(limite)], |l| l.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Contagens por estado (sem os removidos). `transcrever` e `sugerir` dizem se o serviço da
/// etapa existe (sem ele a etapa não conta como pronta); `separar_vozes` e `capturar` valem o
/// mesmo para os Falantes e a Captura da Página (ADR 0015). Devolve a fila com `ligado` e `pausada`
/// em falso: quem chama os preenche.
///
/// # Errors
/// Falha do SQLite.
pub fn contar_fila(
    conn: &Connection,
    agora: i64,
    transcrever: bool,
    sugerir: bool,
    separar_vozes: bool,
    capturar: bool,
) -> Resultado<FilaGuardados> {
    let n = |sql: &str, p: &[&dyn rusqlite::ToSql]| -> Resultado<u32> {
        Ok(conn
            .query_row(sql, p, |l| l.get::<_, i64>(0))?
            .try_into()
            .unwrap_or(u32::MAX))
    };
    let por_estado = |e: &str| {
        n(
            "SELECT COUNT(*) FROM guardados WHERE estado = ?1",
            &[&e as &dyn rusqlite::ToSql],
        )
    };
    let downloads = n(
        "SELECT COUNT(*) FROM guardados
         WHERE estado IN ('pendente','sem_midia') AND proxima_tentativa IS NOT NULL
           AND proxima_tentativa <= ?1",
        &[&agora],
    )?;
    let transcricoes = n(
        "SELECT COUNT(*) FROM guardados
         WHERE transcricao_estado = 'pendente' AND estado = 'com_midia'
           AND COALESCE(transcricao_proxima, 0) <= ?1",
        &[&agora],
    )?;
    let sugestoes = n(
        "SELECT COUNT(*) FROM guardados
         WHERE sugestao_pendente = 1 AND transcricao_estado = 'pronta' AND estado = 'com_midia'",
        &[],
    )?;
    let extracoes = n(
        "SELECT COUNT(*) FROM guardados
         WHERE extracao_estado = 'pendente' AND estado = 'com_midia'",
        &[],
    )?;
    let metadados = n(
        "SELECT COUNT(*) FROM guardados
         WHERE tipo = 'link' AND estado = 'com_midia' AND pasta IS NOT NULL
           AND info_lido_em IS NULL",
        &[],
    )?;
    let falantes = n(
        "SELECT COUNT(*) FROM guardados
         WHERE falantes_estado = 'pendente' AND transcricao_estado = 'pronta'
           AND estado = 'com_midia' AND COALESCE(falantes_proxima, 0) <= ?1",
        &[&agora],
    )?;
    let sugestoes_de_voz = n(
        "SELECT COUNT(*) FROM guardados
         WHERE falantes_sugestao_pendente = 1 AND falantes_estado = 'pronta'
           AND estado <> 'removido'",
        &[],
    )?;
    let capturas = n(
        "SELECT COUNT(*) FROM guardados
         WHERE captura_estado = 'pendente' AND estado <> 'removido'
           AND COALESCE(captura_proxima, 0) <= ?1",
        &[&agora],
    )?;
    let proxima_em: Option<i64> = conn.query_row(
        "SELECT MIN(t) FROM (
             SELECT proxima_tentativa AS t FROM guardados
              WHERE estado IN ('pendente','sem_midia') AND proxima_tentativa > ?1
             UNION ALL
             SELECT transcricao_proxima FROM guardados
              WHERE transcricao_estado = 'pendente' AND estado = 'com_midia'
                AND transcricao_proxima > ?1
             UNION ALL
             SELECT falantes_proxima FROM guardados
              WHERE falantes_estado = 'pendente' AND estado = 'com_midia'
                AND falantes_proxima > ?1
             UNION ALL
             SELECT captura_proxima FROM guardados
              WHERE captura_estado = 'pendente' AND estado <> 'removido'
                AND captura_proxima > ?1)",
        [agora],
        |l| l.get(0),
    )?;
    Ok(FilaGuardados {
        ligado: false,
        pausada: false,
        total: n(
            "SELECT COUNT(*) FROM guardados WHERE estado <> 'removido'",
            &[],
        )?,
        pendentes: por_estado("pendente")?,
        baixando: por_estado("baixando")?,
        com_midia: por_estado("com_midia")?,
        sem_midia: por_estado("sem_midia")?,
        transcricao_pendente: n(
            "SELECT COUNT(*) FROM guardados
             WHERE transcricao_estado = 'pendente' AND estado = 'com_midia'",
            &[],
        )?,
        com_tags_sugeridas: n(
            "SELECT COUNT(DISTINCT s.guardado_id) FROM guardado_tags_sugeridas s
             JOIN guardados g ON g.id = s.guardado_id
             WHERE s.estado = 'sugerida' AND g.estado <> 'removido'",
            &[],
        )?,
        extracao_pendente: extracoes,
        metadados_pendentes: metadados,
        falantes_pendentes: n(
            "SELECT COUNT(*) FROM guardados
             WHERE falantes_estado = 'pendente' AND transcricao_estado = 'pronta'
               AND estado = 'com_midia'",
            &[],
        )?,
        com_falantes_sugeridos: n(
            "SELECT COUNT(DISTINCT s.guardado_id) FROM guardado_falantes_sugeridos s
             JOIN guardados g ON g.id = s.guardado_id
             WHERE s.estado = 'sugerido' AND g.estado <> 'removido'",
            &[],
        )?,
        captura_pendente: n(
            "SELECT COUNT(*) FROM guardados
             WHERE captura_estado = 'pendente' AND estado <> 'removido'",
            &[],
        )?,
        prontos_agora: downloads
            + extracoes
            + metadados
            + if transcrever { transcricoes } else { 0 }
            + if sugerir { sugestoes } else { 0 }
            + if separar_vozes { falantes } else { 0 }
            + sugestoes_de_voz
            + if capturar { capturas } else { 0 },
        proxima_em,
    })
}

/// Grava o nome da subpasta do Guardado.
///
/// # Errors
/// Falha do SQLite.
pub fn definir_pasta(conn: &Connection, id: i64, pasta: &str) -> Resultado<()> {
    conn.execute(
        "UPDATE guardados SET pasta = ?2 WHERE id = ?1",
        params![id, pasta],
    )?;
    Ok(())
}

fn estado_de(t: &str) -> EstadoGuardado {
    EstadoGuardado::de_texto(t).unwrap_or(EstadoGuardado::Pendente)
}

fn transcricao_de(t: &str) -> EstadoTranscricao {
    EstadoTranscricao::de_texto(t).unwrap_or(EstadoTranscricao::SemMidia)
}

fn tags_de(conn: &Connection, id: i64) -> Resultado<Vec<String>> {
    let mut st =
        conn.prepare("SELECT tag FROM guardado_tags WHERE guardado_id = ?1 ORDER BY tag")?;
    Ok(st
        .query_map([id], |l| l.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

fn sugeridas_de(conn: &Connection, id: i64) -> Resultado<Vec<String>> {
    let mut st = conn.prepare(
        "SELECT tag FROM guardado_tags_sugeridas
         WHERE guardado_id = ?1 AND estado = 'sugerida' ORDER BY tag",
    )?;
    Ok(st
        .query_map([id], |l| l.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

fn linha_info(l: &Row<'_>) -> rusqlite::Result<GuardadoInfo> {
    let estado: String = l.get("estado")?;
    let transc: String = l.get("transcricao_estado")?;
    let causa: Option<String> = l.get("causa_erro")?;
    Ok(GuardadoInfo {
        id: l.get("id")?,
        url: l.get("url")?,
        plataforma: l.get("plataforma")?,
        texto: l.get("texto")?,
        titulo: l.get("titulo")?,
        autor: l.get("autor")?,
        duracao_s: l.get("duracao_s")?,
        data_envio: l.get("data_envio")?,
        recebido_em: l.get("recebido_em")?,
        estado: estado_de(&estado),
        transcricao: transcricao_de(&transc),
        pasta: l.get("pasta")?,
        midia: l.get("midia")?,
        tags: Vec::new(),
        tags_sugeridas: Vec::new(),
        segmentos: l.get::<_, i64>("segmentos")?.try_into().unwrap_or(0),
        tentativas: l.get::<_, i64>("tentativas")?.try_into().unwrap_or(0),
        proxima_tentativa: l.get("proxima_tentativa")?,
        ultimo_erro: l.get("ultimo_erro")?,
        causa_erro: causa.as_deref().and_then(CausaFalha::de_texto),
        origem_texto: l.get("origem_texto")?,
        compartilhado_em: l.get("compartilhado_em")?,
        detalhes: None,
        arquivo: if l.get::<_, String>("tipo")? == "arquivo" {
            Some(ArquivoGuardado {
                nome: l
                    .get::<_, Option<String>>("arquivo_nome")?
                    .unwrap_or_default(),
                mime: l
                    .get::<_, Option<String>>("arquivo_mime")?
                    .unwrap_or_default(),
                tamanho: u64::try_from(l.get::<_, Option<i64>>("arquivo_tamanho")?.unwrap_or(0))
                    .unwrap_or(0),
                sha256: l
                    .get::<_, Option<String>>("arquivo_sha256")?
                    .unwrap_or_default(),
            })
        } else {
            None
        },
        ocr_texto: l.get("ocr_texto")?,
        capturado_em: l.get("capturado_em")?,
        extracao: extracao_de_texto(&l.get::<_, String>("extracao_estado")?),
    })
}

const SELECT_INFO: &str = "SELECT g.*, (SELECT COUNT(*) FROM guardado_segmentos s
                                         WHERE s.guardado_id = g.id) AS segmentos
                           FROM guardados g";

/// Um Guardado por inteiro.
///
/// # Errors
/// Falha do SQLite.
pub fn obter(conn: &Connection, id: i64) -> Resultado<Option<GuardadoInfo>> {
    let info = conn
        .query_row(&format!("{SELECT_INFO} WHERE g.id = ?1"), [id], linha_info)
        .optional()?;
    info.map(|mut i| {
        i.tags = tags_de(conn, id)?;
        i.tags_sugeridas = sugeridas_de(conn, id)?;
        i.detalhes = detalhes_de(conn, id)?;
        Ok(i)
    })
    .transpose()
}

/// Lista (mais recentes primeiro), sem os removidos, com filtros opcionais.
///
/// # Errors
/// Falha do SQLite.
pub fn listar(
    conn: &Connection,
    estado: Option<EstadoGuardado>,
    tag: Option<&str>,
    limite: u32,
) -> Resultado<Vec<GuardadoResumo>> {
    let tag = tag.and_then(normalizar_tag);
    let mut st = conn.prepare(
        "SELECT g.id, g.url, g.plataforma, g.titulo, g.estado, g.transcricao_estado, g.recebido_em
         FROM guardados g
         WHERE (?1 IS NULL AND g.estado <> 'removido' OR g.estado = ?1)
           AND (?2 IS NULL OR EXISTS (SELECT 1 FROM guardado_tags t
                                      WHERE t.guardado_id = g.id AND t.tag = ?2))
         ORDER BY g.recebido_em DESC, g.id DESC LIMIT ?3",
    )?;
    let linhas = st
        .query_map(
            params![
                estado.map(EstadoGuardado::como_texto),
                tag,
                i64::from(limite)
            ],
            |l| {
                let e: String = l.get(4)?;
                let t: String = l.get(5)?;
                Ok(GuardadoResumo {
                    id: l.get(0)?,
                    url: l.get(1)?,
                    plataforma: l.get(2)?,
                    titulo: l.get(3)?,
                    estado: estado_de(&e),
                    transcricao: transcricao_de(&t),
                    tags: Vec::new(),
                    tags_sugeridas: Vec::new(),
                    recebido_em: l.get(6)?,
                })
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    linhas
        .into_iter()
        .map(|mut r| {
            r.tags = tags_de(conn, r.id)?;
            r.tags_sugeridas = sugeridas_de(conn, r.id)?;
            Ok(r)
        })
        .collect()
}

// ------------------------------------------------------------------------------------- Tags

/// Acrescenta Tags do usuário e reindexa. Devolve quantas eram novas.
///
/// # Errors
/// Falha do SQLite.
pub fn adicionar_tags(conn: &Connection, id: i64, tags: &[String]) -> Resultado<usize> {
    let mut novas = 0;
    for t in tags.iter().filter_map(|t| normalizar_tag(t)) {
        novas += conn.execute(
            "INSERT OR IGNORE INTO guardado_tags (guardado_id, tag) VALUES (?1, ?2)",
            params![id, t],
        )?;
        // Uma Tag escolhida à mão encerra a sugestão igual, se havia.
        conn.execute(
            "UPDATE guardado_tags_sugeridas SET estado = 'aceita', decidida_em = strftime('%s','now')
             WHERE guardado_id = ?1 AND tag = ?2 AND estado = 'sugerida'",
            params![id, t],
        )?;
    }
    reindexar_texto(conn, id)?;
    Ok(novas)
}

/// Propõe Tags Sugeridas. Ignora as que já são Tag e as que o usuário já recusou. Devolve as
/// que ficaram como sugeridas agora.
///
/// # Errors
/// Falha do SQLite.
pub fn propor_tags_sugeridas(
    conn: &Connection,
    id: i64,
    tags: &[String],
    agora: i64,
) -> Resultado<Vec<String>> {
    let mut novas = Vec::new();
    for t in tags.iter().filter_map(|t| normalizar_tag(t)) {
        let ja_tag: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM guardado_tags WHERE guardado_id = ?1 AND tag = ?2)",
            params![id, t],
            |l| l.get(0),
        )?;
        if ja_tag {
            continue;
        }
        let n = conn.execute(
            "INSERT OR IGNORE INTO guardado_tags_sugeridas (guardado_id, tag, sugerida_em)
             VALUES (?1, ?2, ?3)",
            params![id, t, agora],
        )?;
        if n > 0 {
            novas.push(t);
        }
    }
    Ok(novas)
}

fn alvo_sugestoes(conn: &Connection, id: i64, tags: &[String]) -> Resultado<Vec<String>> {
    if tags.is_empty() {
        return sugeridas_de(conn, id);
    }
    let pedidas: Vec<String> = tags.iter().filter_map(|t| normalizar_tag(t)).collect();
    Ok(sugeridas_de(conn, id)?
        .into_iter()
        .filter(|t| pedidas.contains(t))
        .collect())
}

/// Aceita Tags Sugeridas (vazio = todas): viram Tags. Devolve as aceitas.
///
/// # Errors
/// Falha do SQLite.
pub fn aceitar_sugeridas(
    conn: &Connection,
    id: i64,
    tags: &[String],
    agora: i64,
) -> Resultado<Vec<String>> {
    let alvo = alvo_sugestoes(conn, id, tags)?;
    for t in &alvo {
        conn.execute(
            "INSERT OR IGNORE INTO guardado_tags (guardado_id, tag) VALUES (?1, ?2)",
            params![id, t],
        )?;
        conn.execute(
            "UPDATE guardado_tags_sugeridas SET estado = 'aceita', decidida_em = ?3
             WHERE guardado_id = ?1 AND tag = ?2",
            params![id, t, agora],
        )?;
    }
    reindexar_texto(conn, id)?;
    Ok(alvo)
}

/// Recusa Tags Sugeridas (vazio = todas). Ficam registradas e nunca voltam a ser propostas.
///
/// # Errors
/// Falha do SQLite.
pub fn recusar_sugeridas(
    conn: &Connection,
    id: i64,
    tags: &[String],
    agora: i64,
) -> Resultado<Vec<String>> {
    let alvo = alvo_sugestoes(conn, id, tags)?;
    for t in &alvo {
        conn.execute(
            "UPDATE guardado_tags_sugeridas SET estado = 'recusada', decidida_em = ?3
             WHERE guardado_id = ?1 AND tag = ?2",
            params![id, t, agora],
        )?;
    }
    Ok(alvo)
}

/// Tags recusadas, para o prompt da IA não repetir.
///
/// # Errors
/// Falha do SQLite.
pub fn tags_recusadas(conn: &Connection, id: i64) -> Resultado<Vec<String>> {
    let mut st = conn.prepare(
        "SELECT tag FROM guardado_tags_sugeridas WHERE guardado_id = ?1 AND estado = 'recusada'",
    )?;
    Ok(st
        .query_map([id], |l| l.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

// ------------------------------------------------------------------------------ fila: download

/// Ids a baixar agora: `pendente` ou `sem_midia` com `proxima_tentativa` vencida.
///
/// # Errors
/// Falha do SQLite.
pub fn proximos_downloads(conn: &Connection, agora: i64, limite: u32) -> Resultado<Vec<i64>> {
    let mut st = conn.prepare(
        "SELECT id FROM guardados
         WHERE estado IN ('pendente','sem_midia') AND proxima_tentativa IS NOT NULL
           AND proxima_tentativa <= ?1
         ORDER BY proxima_tentativa, id LIMIT ?2",
    )?;
    Ok(st
        .query_map(params![agora, i64::from(limite)], |l| l.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Marca `baixando` (para a retomada achar o que ficou no meio).
///
/// # Errors
/// Falha do SQLite.
pub fn marcar_baixando(conn: &Connection, id: i64) -> Resultado<()> {
    conn.execute(
        "UPDATE guardados SET estado = 'baixando' WHERE id = ?1",
        [id],
    )?;
    Ok(())
}

/// Depois de uma queda: o que estava `baixando` volta a `pendente`, para agora. Devolve quantos.
///
/// # Errors
/// Falha do SQLite.
pub fn recuperar_interrompidos(conn: &Connection, agora: i64) -> Resultado<usize> {
    Ok(conn.execute(
        "UPDATE guardados SET estado = 'pendente', proxima_tentativa = ?1
         WHERE estado = 'baixando'",
        [agora],
    )?)
}

/// Registra o download concluído: mídia, metadados, Transcrição pendente e tentativas zeradas.
///
/// # Errors
/// Falha do SQLite.
pub fn registrar_download(
    conn: &Connection,
    id: i64,
    midia: &str,
    meta: &MetadadosMidia,
    agora: i64,
) -> Resultado<()> {
    conn.execute(
        "UPDATE guardados SET estado = 'com_midia', midia = ?2,
            titulo = COALESCE(?3, titulo), autor = COALESCE(?4, autor),
            duracao_s = COALESCE(?5, duracao_s), data_envio = COALESCE(?6, data_envio),
            plataforma = COALESCE(?7, plataforma),
            tentativas = 0, proxima_tentativa = NULL, ultimo_erro = NULL, causa_erro = NULL,
            transcricao_estado = CASE WHEN transcricao_estado = 'pronta' THEN 'pronta'
                                      ELSE 'pendente' END,
            transcricao_tentativas = 0, transcricao_proxima = ?8
         WHERE id = ?1",
        params![
            id,
            midia,
            meta.titulo,
            meta.autor,
            meta.duracao_s,
            meta.data_envio,
            meta.plataforma,
            agora
        ],
    )?;
    reindexar_texto(conn, id)
}

/// Registra a falha do download: Guardado `sem_midia` com o motivo e a próxima tentativa
/// (`None` = desistiu até alguém pedir `retentar`).
///
/// # Errors
/// Falha do SQLite.
pub fn registrar_falha_download(
    conn: &Connection,
    id: i64,
    causa: CausaFalha,
    erro: &str,
    proxima: Option<i64>,
) -> Resultado<()> {
    conn.execute(
        "UPDATE guardados SET estado = 'sem_midia', tentativas = tentativas + 1,
            proxima_tentativa = ?2, ultimo_erro = ?3, causa_erro = ?4
         WHERE id = ?1",
        params![id, proxima, erro, causa.como_texto()],
    )?;
    Ok(())
}

/// Agenda um download imediato do zero (`retentar`, ou cookie novo).
///
/// # Errors
/// Falha do SQLite.
pub fn reagendar_download(conn: &Connection, id: i64, agora: i64) -> Resultado<bool> {
    Ok(conn.execute(
        "UPDATE guardados SET tentativas = 0, proxima_tentativa = ?2
         WHERE id = ?1 AND estado IN ('pendente','sem_midia')",
        params![id, agora],
    )? > 0)
}

/// Reagenda os `sem_midia` de uma plataforma que falharam por login (cookie renovado).
///
/// # Errors
/// Falha do SQLite.
pub fn reagendar_por_login(conn: &Connection, plataforma: &str, agora: i64) -> Resultado<usize> {
    Ok(conn.execute(
        "UPDATE guardados SET tentativas = 0, proxima_tentativa = ?2
         WHERE estado = 'sem_midia' AND causa_erro = 'login' AND plataforma = ?1",
        params![plataforma, agora],
    )?)
}

// -------------------------------------------------------------------------- fila: Transcrição

/// Ids a transcrever agora.
///
/// # Errors
/// Falha do SQLite.
pub fn proximas_transcricoes(conn: &Connection, agora: i64, limite: u32) -> Resultado<Vec<i64>> {
    let mut st = conn.prepare(
        "SELECT id FROM guardados
         WHERE transcricao_estado = 'pendente' AND estado = 'com_midia'
           AND COALESCE(transcricao_proxima, 0) <= ?1
         ORDER BY transcricao_proxima, id LIMIT ?2",
    )?;
    Ok(st
        .query_map(params![agora, i64::from(limite)], |l| l.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Grava a Transcrição (substitui a anterior) e indexa cada segmento com o instante.
///
/// # Errors
/// Falha do SQLite.
pub fn gravar_transcricao(
    conn: &Connection,
    id: i64,
    idioma: Option<&str>,
    segmentos: &[SegmentoTranscricao],
) -> Resultado<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        "DELETE FROM guardado_segmentos WHERE guardado_id = ?1",
        [id],
    )?;
    tx.execute(
        "DELETE FROM guardados_fts WHERE guardado_id = ?1 AND origem = 'transcricao'",
        [id],
    )?;
    {
        let mut seg = tx.prepare(
            "INSERT INTO guardado_segmentos (guardado_id, ordem, inicio_s, fim_s, texto)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        let mut fts = tx.prepare(
            "INSERT INTO guardados_fts (texto, guardado_id, origem, inicio_s)
             VALUES (?1, ?2, 'transcricao', ?3)",
        )?;
        for (i, s) in segmentos.iter().enumerate() {
            let texto = s.texto.trim();
            if texto.is_empty() {
                continue;
            }
            seg.execute(params![id, i as i64, s.inicio_s, s.fim_s, texto])?;
            fts.execute(params![texto, id, s.inicio_s])?;
        }
    }
    tx.execute(
        "UPDATE guardados SET transcricao_estado = 'pronta', transcricao_idioma = ?2,
            transcricao_erro = NULL, transcricao_proxima = NULL, sugestao_pendente = 1
         WHERE id = ?1",
        params![id, idioma],
    )?;
    // Transcrição nova: as vozes se separam de novo (ADR 0015); os Falantes antigos não valem.
    tx.execute("DELETE FROM guardado_falantes WHERE guardado_id = ?1", [id])?;
    tx.execute(
        "DELETE FROM guardado_falantes_sugeridos WHERE guardado_id = ?1",
        [id],
    )?;
    tx.execute(
        "UPDATE guardados SET falantes_estado = 'pendente', falantes_tentativas = 0,
            falantes_proxima = NULL, falantes_erro = NULL, falantes_sugestao_pendente = 0
         WHERE id = ?1",
        [id],
    )?;
    tx.commit()?;
    Ok(())
}

/// Segmentos da Transcrição, em ordem.
///
/// # Errors
/// Falha do SQLite.
pub fn segmentos(conn: &Connection, id: i64) -> Resultado<Vec<SegmentoTranscricao>> {
    let mut st = conn.prepare(
        "SELECT inicio_s, fim_s, texto FROM guardado_segmentos
         WHERE guardado_id = ?1 ORDER BY ordem",
    )?;
    Ok(st
        .query_map([id], |l| {
            Ok(SegmentoTranscricao {
                inicio_s: l.get(0)?,
                fim_s: l.get(1)?,
                texto: l.get(2)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

/// Registra a falha da Transcrição (`proxima = None` = desistiu).
///
/// # Errors
/// Falha do SQLite.
pub fn registrar_falha_transcricao(
    conn: &Connection,
    id: i64,
    erro: &str,
    proxima: Option<i64>,
) -> Resultado<()> {
    match proxima {
        Some(p) => conn.execute(
            "UPDATE guardados SET transcricao_tentativas = transcricao_tentativas + 1,
                transcricao_proxima = ?2, transcricao_erro = ?3 WHERE id = ?1",
            params![id, p, erro],
        )?,
        None => conn.execute(
            "UPDATE guardados SET transcricao_tentativas = transcricao_tentativas + 1,
                transcricao_estado = 'desistiu', transcricao_proxima = NULL,
                transcricao_erro = ?2 WHERE id = ?1",
            params![id, erro],
        )?,
    };
    Ok(())
}

/// Quantas tentativas de Transcrição já houve.
///
/// # Errors
/// Falha do SQLite.
pub fn tentativas_transcricao(conn: &Connection, id: i64) -> Resultado<u32> {
    Ok(conn
        .query_row(
            "SELECT transcricao_tentativas FROM guardados WHERE id = ?1",
            [id],
            |l| l.get::<_, i64>(0),
        )?
        .try_into()
        .unwrap_or(0))
}

/// Reabre a Transcrição de um Guardado que desistiu (ou refaz).
///
/// # Errors
/// Falha do SQLite.
pub fn reagendar_transcricao(conn: &Connection, id: i64, agora: i64) -> Resultado<bool> {
    Ok(conn.execute(
        "UPDATE guardados SET transcricao_estado = 'pendente', transcricao_tentativas = 0,
            transcricao_proxima = ?2
         WHERE id = ?1 AND estado = 'com_midia' AND transcricao_estado IN ('desistiu','pendente')",
        params![id, agora],
    )? > 0)
}

// ------------------------------------------------------------------------ fila: Tags Sugeridas

/// Ids com Transcrição pronta que ainda não receberam sugestões.
///
/// # Errors
/// Falha do SQLite.
pub fn proximos_a_sugerir(conn: &Connection, limite: u32) -> Resultado<Vec<i64>> {
    let mut st = conn.prepare(
        "SELECT id FROM guardados
         WHERE sugestao_pendente = 1 AND transcricao_estado = 'pronta' AND estado = 'com_midia'
         ORDER BY id LIMIT ?1",
    )?;
    Ok(st
        .query_map([i64::from(limite)], |l| l.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Encerra a etapa de sugestões deste Guardado.
///
/// # Errors
/// Falha do SQLite.
pub fn sugestao_feita(conn: &Connection, id: i64) -> Resultado<()> {
    conn.execute(
        "UPDATE guardados SET sugestao_pendente = 0 WHERE id = ?1",
        [id],
    )?;
    Ok(())
}

// ----------------------------------------------------------------------------------- remoção

/// Marca como removido (a mídia já foi para a Lixeira) e tira da busca.
///
/// # Errors
/// Falha do SQLite.
pub fn marcar_removido(conn: &Connection, id: i64) -> Resultado<()> {
    let tx = conn.unchecked_transaction()?;
    tx.execute("DELETE FROM guardados_fts WHERE guardado_id = ?1", [id])?;
    tx.execute(
        "UPDATE guardados SET estado = 'removido', proxima_tentativa = NULL,
            transcricao_proxima = NULL, sugestao_pendente = 0, falantes_proxima = NULL,
            falantes_sugestao_pendente = 0, captura_proxima = NULL WHERE id = ?1",
        [id],
    )?;
    tx.commit()?;
    Ok(())
}

// ------------------------------------------------------------------------------------- busca

/// Reindexa título, texto do usuário e Tags (os segmentos têm linhas próprias).
///
/// # Errors
/// Falha do SQLite.
pub fn reindexar_texto(conn: &Connection, id: i64) -> Resultado<()> {
    // SAVEPOINT (e não transação): pode ser chamada de dentro de outra transação.
    conn.execute_batch("SAVEPOINT txt")?;
    match reindexar_texto_interno(conn, id) {
        Ok(()) => conn.execute_batch("RELEASE txt")?,
        Err(e) => {
            let _ = conn.execute_batch("ROLLBACK TO txt; RELEASE txt");
            return Err(e);
        }
    }
    Ok(())
}

fn reindexar_texto_interno(conn: &Connection, id: i64) -> Resultado<()> {
    let tx = conn;
    tx.execute(
        "DELETE FROM guardados_fts WHERE guardado_id = ?1 AND origem <> 'transcricao'",
        [id],
    )?;
    let (titulo, texto, estado): (Option<String>, String, String) = tx.query_row(
        "SELECT titulo, texto, estado FROM guardados WHERE id = ?1",
        [id],
        |l| Ok((l.get(0)?, l.get(1)?, l.get(2)?)),
    )?;
    if estado != "removido" {
        let tags = tags_de(tx, id)?.join(" ");
        let pagina = crate::guardados_falantes::texto_para_indice(tx, id)?;
        let mut linhas = vec![
            ("titulo", titulo.unwrap_or_default()),
            ("texto", texto),
            ("tags", tags),
            ("pagina", pagina),
        ];
        linhas.extend(linhas_extras_do_indice(tx, id)?);
        for (origem, conteudo) in linhas {
            if !conteudo.trim().is_empty() {
                tx.execute(
                    "INSERT INTO guardados_fts (texto, guardado_id, origem, inicio_s)
                     VALUES (?1, ?2, ?3, NULL)",
                    params![conteudo, id, origem],
                )?;
            }
        }
    }
    Ok(())
}

/// Expressão FTS5 segura: cada palavra vira um termo entre aspas (AND). `None` se não sobrou
/// nenhuma palavra.
#[must_use]
pub fn consulta_fts(termo: &str) -> Option<String> {
    let palavras: Vec<String> = termo
        .split(|c: char| !c.is_alphanumeric())
        .filter(|p| !p.is_empty())
        .map(|p| format!("\"{p}\""))
        .collect();
    if palavras.is_empty() {
        None
    } else {
        Some(palavras.join(" "))
    }
}

/// Busca em Transcrição, título, texto do usuário e Tags. Cada achado traz o Guardado, o trecho
/// e, para a Transcrição, o instante (s) do segmento que casou. Melhor casamento primeiro.
///
/// # Errors
/// Falha do SQLite.
pub fn buscar(conn: &Connection, termo: &str, limite: u32) -> Resultado<Vec<AchadoBusca>> {
    let Some(q) = consulta_fts(termo) else {
        return Ok(Vec::new());
    };
    let mut st = conn.prepare(
        "SELECT f.guardado_id, f.origem, f.inicio_s,
                snippet(guardados_fts, 0, '[', ']', '…', 16), g.titulo, g.url
         FROM guardados_fts f JOIN guardados g ON g.id = f.guardado_id
         WHERE guardados_fts MATCH ?1 AND g.estado <> 'removido'
         ORDER BY rank, f.guardado_id, f.inicio_s LIMIT ?2",
    )?;
    let linhas = st
        .query_map(params![q, i64::from(limite)], |l| {
            let origem: String = l.get(1)?;
            Ok(AchadoBusca {
                guardado_id: l.get(0)?,
                origem: OrigemAchado::de_texto(&origem).unwrap_or(OrigemAchado::Texto),
                instante_s: l.get(2)?,
                trecho: l.get(3)?,
                titulo: l.get(4)?,
                url: l.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(linhas)
}

// ------------------------------------------------------------------------------------ cookies

/// Guarda (ou troca) os cookies cifrados de uma plataforma.
///
/// # Errors
/// Falha do SQLite.
pub fn gravar_cookies(
    conn: &Connection,
    plataforma: &str,
    cifrado: &[u8],
    agora: i64,
) -> Resultado<()> {
    conn.execute(
        "INSERT INTO guardados_cookies (plataforma, cifrado, atualizado_em) VALUES (?1, ?2, ?3)
         ON CONFLICT(plataforma) DO UPDATE SET cifrado = ?2, atualizado_em = ?3",
        params![plataforma, cifrado, agora],
    )?;
    Ok(())
}

/// Cookies cifrados da plataforma (só o agente decifra, para entregar ao yt-dlp).
///
/// # Errors
/// Falha do SQLite.
pub fn ler_cookies_cifrados(conn: &Connection, plataforma: &str) -> Resultado<Option<Vec<u8>>> {
    Ok(conn
        .query_row(
            "SELECT cifrado FROM guardados_cookies WHERE plataforma = ?1",
            [plataforma],
            |l| l.get(0),
        )
        .optional()?)
}

/// Remove os cookies da plataforma. Devolve se havia.
///
/// # Errors
/// Falha do SQLite.
pub fn remover_cookies(conn: &Connection, plataforma: &str) -> Resultado<bool> {
    Ok(conn.execute(
        "DELETE FROM guardados_cookies WHERE plataforma = ?1",
        [plataforma],
    )? > 0)
}

/// Plataformas com cookie guardado (nunca o conteúdo).
///
/// # Errors
/// Falha do SQLite.
pub fn plataformas_com_cookies(conn: &Connection) -> Resultado<Vec<String>> {
    let mut st = conn.prepare("SELECT plataforma FROM guardados_cookies ORDER BY plataforma")?;
    Ok(st
        .query_map([], |l| l.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

// ------------------------------------------------------------------------------------ alertas

/// Abre um alerta (um por plataforma e causa; repetir só atualiza a mensagem). Devolve o id.
///
/// # Errors
/// Falha do SQLite.
pub fn abrir_alerta(
    conn: &Connection,
    plataforma: &str,
    causa: CausaFalha,
    mensagem: &str,
    guardado_id: Option<i64>,
    agora: i64,
) -> Resultado<i64> {
    conn.execute(
        "INSERT INTO guardados_alertas (plataforma, causa, mensagem, guardado_id, criado_em)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(plataforma, causa) WHERE resolvido_em IS NULL
         DO UPDATE SET mensagem = ?3, guardado_id = ?4",
        params![plataforma, causa.como_texto(), mensagem, guardado_id, agora],
    )?;
    Ok(conn.query_row(
        "SELECT id FROM guardados_alertas
         WHERE plataforma = ?1 AND causa = ?2 AND resolvido_em IS NULL",
        params![plataforma, causa.como_texto()],
        |l| l.get(0),
    )?)
}

/// Encerra os alertas abertos da plataforma (cookie renovado, ou um download deu certo).
///
/// # Errors
/// Falha do SQLite.
pub fn resolver_alertas(
    conn: &Connection,
    plataforma: &str,
    causa: CausaFalha,
    agora: i64,
) -> Resultado<usize> {
    Ok(conn.execute(
        "UPDATE guardados_alertas SET resolvido_em = ?3
         WHERE plataforma = ?1 AND causa = ?2 AND resolvido_em IS NULL",
        params![plataforma, causa.como_texto(), agora],
    )?)
}

/// Alertas abertos (é isto que o Hub consulta para alertar o usuário).
///
/// # Errors
/// Falha do SQLite.
pub fn alertas_abertos(conn: &Connection) -> Resultado<Vec<AlertaGuardados>> {
    let mut st = conn.prepare(
        "SELECT id, plataforma, causa, mensagem, guardado_id, criado_em
         FROM guardados_alertas WHERE resolvido_em IS NULL ORDER BY criado_em, id",
    )?;
    Ok(st
        .query_map([], |l| {
            let causa: String = l.get(2)?;
            Ok(AlertaGuardados {
                id: l.get(0)?,
                plataforma: l.get(1)?,
                causa: CausaFalha::de_texto(&causa).unwrap_or(CausaFalha::Outra),
                mensagem: l.get(3)?,
                guardado_id: l.get(4)?,
                criado_em: l.get(5)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?)
}

// -------------------------------------------------------------------------------- Chave

/// A Chave `guardados` (ou `ia`) está liberada? O estado fica em `configuracoes`, chave
/// `chave.<nome>`; ausente = rodando. (O modelo completo de Chaves da ADR 0009 ainda não existe
/// no agente: este é o mesmo contrato, persistente no Catálogo, para quando existir.)
///
/// # Errors
/// Falha do SQLite.
pub fn chave_liberada(conn: &Connection, nome: &str) -> Resultado<bool> {
    Ok(crate::configuracao::ler(conn, &format!("chave.{nome}"))?
        .is_none_or(|v| v.trim() != "pausada"))
}

/// Pausa ou religa a Chave.
///
/// # Errors
/// Falha do SQLite.
pub fn definir_chave(conn: &Connection, nome: &str, pausada: bool) -> Resultado<()> {
    crate::configuracao::gravar(
        conn,
        &format!("chave.{nome}"),
        if pausada { "pausada" } else { "rodando" },
    )
}
