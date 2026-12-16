//! Busca do Acervo (ADR 0014): índice FTS5 do nome e da pasta dos Arquivos e dos livros da
//! Biblioteca, mais a consulta única que junta isso aos Guardados (`guardados_fts`, 0017).
//!
//! # Manutenção do índice
//!
//! * **Mudanças**: gatilhos (migração 0019) enfileiram em `acervo_pendentes` o que muda em
//!   `files` e `livros_homologados`; [`indexar_lote`] drena a fila em transações curtas.
//! * **Preenchimento inicial**: o mesmo [`indexar_lote`] anda por `files.id` e
//!   `livros_homologados.id` a partir de um cursor (`acervo_indice_estado`), em lotes, sem nunca
//!   segurar o escritor por mais que um lote. Com milhões de Arquivos leva muitos lotes; a busca
//!   funciona (com o que já está indexado) enquanto isso.
//! * **Raízes Privadas** não entram na construção do índice: são filtradas em cada consulta, para
//!   que marcar ou desmarcar seja instantâneo e nunca deixe resultado para trás.

use std::cmp::Ordering;

use dag_core::{AchadoAcervo, ProgressoIndice, TipoAchado};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};

use crate::acesso::{Resultado, caminho_privado, faixas_privadas};

const CURSOR_ARQUIVOS: &str = "arquivos_ate";
const CURSOR_LIVROS: &str = "livros_ate";

// ------------------------------------------------------------------------------------ ids

/// Id opaco e estável de um item: prefixo do tipo + id no Catálogo (`a981`, `l7`, `g12`). Os
/// prefixos `m` (Membro de Contêiner) e `f` (formato de livro) só aparecem em conteúdo e anexos.
#[must_use]
pub fn id_opaco(prefixo: char, n: i64) -> String {
    format!("{prefixo}{n}")
}

/// Separa um id opaco em prefixo e número.
#[must_use]
pub fn ler_id(id: &str) -> Option<(char, i64)> {
    let mut c = id.chars();
    let p = c.next()?;
    let n: i64 = c.as_str().parse().ok().filter(|n| *n > 0)?;
    matches!(p, 'a' | 'l' | 'g' | 'm' | 'f' | 'c').then_some((p, n))
}

// ------------------------------------------------------------------------------ indexação

fn cursor(conn: &Connection, chave: &str) -> rusqlite::Result<i64> {
    Ok(conn
        .query_row(
            "SELECT valor FROM acervo_indice_estado WHERE chave = ?1",
            [chave],
            |l| l.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

fn gravar_cursor(conn: &Connection, chave: &str, valor: i64) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO acervo_indice_estado (chave, valor) VALUES (?1, ?2)
         ON CONFLICT(chave) DO UPDATE SET valor = ?2",
        params![chave, valor],
    )?;
    Ok(())
}

/// Pasta do Arquivo: o caminho sem o nome (e sem a barra final).
fn pasta_de<'a>(caminho: &'a str, nome: &str) -> &'a str {
    caminho
        .strip_suffix(nome)
        .map_or(caminho, |p| p.trim_end_matches('/'))
}

fn reindexar_arquivo(conn: &Connection, id: i64) -> rusqlite::Result<()> {
    conn.prepare_cached("DELETE FROM acervo_arquivos_fts WHERE rowid = ?1")?
        .execute([id])?;
    let linha: Option<(String, String)> = conn
        .prepare_cached(
            "SELECT name_display, path_display FROM files
             WHERE id = ?1 AND kind = 'arquivo' AND na_lixeira = 0
               AND state IN ('ativo','indisponivel')",
        )?
        .query_row([id], |l| Ok((l.get(0)?, l.get(1)?)))
        .optional()?;
    if let Some((nome, caminho)) = linha {
        conn.prepare_cached(
            "INSERT INTO acervo_arquivos_fts (rowid, nome, caminho) VALUES (?1, ?2, ?3)",
        )?
        .execute(params![id, nome, pasta_de(&caminho, &nome)])?;
    }
    Ok(())
}

fn json_lista(texto: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(texto).unwrap_or_default()
}

fn reindexar_livro(conn: &Connection, id: i64) -> rusqlite::Result<()> {
    conn.prepare_cached("DELETE FROM acervo_livros_fts WHERE rowid = ?1")?
        .execute([id])?;
    type Linha = (
        String,
        String,
        Option<String>,
        Option<String>,
        String,
        Option<String>,
    );
    let linha: Option<Linha> = conn
        .prepare_cached(
            "SELECT titulo, autores_json, serie, editora, tags_json, isbn13
             FROM livros_homologados WHERE id = ?1",
        )?
        .query_row([id], |l| {
            Ok((
                l.get(0)?,
                l.get(1)?,
                l.get(2)?,
                l.get(3)?,
                l.get(4)?,
                l.get(5)?,
            ))
        })
        .optional()?;
    if let Some((titulo, autores, serie, editora, tags, isbn)) = linha {
        let mut detalhes: Vec<String> = Vec::new();
        detalhes.extend(serie);
        detalhes.extend(editora);
        detalhes.extend(isbn);
        detalhes.extend(json_lista(&tags));
        conn.prepare_cached(
            "INSERT INTO acervo_livros_fts (rowid, titulo, autores, detalhes)
             VALUES (?1, ?2, ?3, ?4)",
        )?
        .execute(params![
            id,
            titulo,
            json_lista(&autores).join(" "),
            detalhes.join(" ")
        ])?;
    }
    Ok(())
}

/// Trata até `limite` itens do índice numa transação: primeiro a fila de mudanças, depois o
/// preenchimento inicial. Chamar de novo enquanto `processados > 0`.
///
/// # Errors
/// Falha do SQLite.
pub fn indexar_lote(conn: &Connection, limite: u32) -> Resultado<ProgressoIndice> {
    let limite = i64::from(limite.max(1));
    let tx = conn.unchecked_transaction()?;
    let mut feitos: i64 = 0;

    let fila: Vec<(String, i64)> = {
        let mut st = tx.prepare("SELECT tipo, ref FROM acervo_pendentes LIMIT ?1")?;
        st.query_map([limite], |l| Ok((l.get(0)?, l.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?
    };
    for (tipo, id) in &fila {
        if tipo == "arquivo" {
            reindexar_arquivo(&tx, *id)?;
        } else {
            reindexar_livro(&tx, *id)?;
        }
        tx.execute(
            "DELETE FROM acervo_pendentes WHERE tipo = ?1 AND ref = ?2",
            params![tipo, id],
        )?;
        feitos += 1;
    }

    for (chave, tabela, e_arquivo) in [
        (CURSOR_LIVROS, "livros_homologados", false),
        (CURSOR_ARQUIVOS, "files", true),
    ] {
        let sobra = limite - feitos;
        if sobra <= 0 {
            break;
        }
        let ate = cursor(&tx, chave)?;
        let ids: Vec<i64> = {
            let mut st = tx.prepare(&format!(
                "SELECT id FROM {tabela} WHERE id > ?1 ORDER BY id LIMIT ?2"
            ))?;
            st.query_map(params![ate, sobra], |l| l.get(0))?
                .collect::<rusqlite::Result<_>>()?
        };
        for id in &ids {
            if e_arquivo {
                reindexar_arquivo(&tx, *id)?;
            } else {
                reindexar_livro(&tx, *id)?;
            }
        }
        if let Some(ultimo) = ids.last() {
            gravar_cursor(&tx, chave, *ultimo)?;
            feitos += ids.len() as i64;
        }
    }

    let progresso = ProgressoIndice {
        processados: feitos as u64,
        restantes: restantes(&tx)?,
    };
    tx.commit()?;
    Ok(progresso)
}

/// Quanto falta (estimativa: fila limitada a 100 mil mais a distância do cursor ao maior id).
fn restantes(conn: &Connection) -> rusqlite::Result<u64> {
    let fila: i64 = conn.query_row(
        "SELECT COUNT(*) FROM (SELECT 1 FROM acervo_pendentes LIMIT 100000)",
        [],
        |l| l.get(0),
    )?;
    let mut total = fila;
    for (chave, tabela) in [
        (CURSOR_ARQUIVOS, "files"),
        (CURSOR_LIVROS, "livros_homologados"),
    ] {
        let maior: i64 = conn.query_row(
            &format!("SELECT COALESCE(MAX(id), 0) FROM {tabela}"),
            [],
            |l| l.get(0),
        )?;
        total += (maior - cursor(conn, chave)?).max(0);
    }
    Ok(total.max(0) as u64)
}

// ---------------------------------------------------------------------------------- busca

/// Expressão FTS5 segura: cada palavra vira um termo entre aspas (AND) e o **último** ganha `*`
/// (prefixo, para o "enquanto digita"). `None` se não sobrou nenhuma palavra.
#[must_use]
pub fn consulta_com_prefixo(termo: &str) -> Option<String> {
    let palavras: Vec<&str> = termo
        .split(|c: char| !c.is_alphanumeric())
        .filter(|p| !p.is_empty())
        .collect();
    let (ultima, antes) = palavras.split_last()?;
    let mut partes: Vec<String> = antes.iter().map(|p| format!("\"{p}\"")).collect();
    partes.push(format!("\"{ultima}\"*"));
    Some(partes.join(" "))
}

/// Uma página da Busca do Acervo.
#[derive(Debug, Clone, PartialEq)]
pub struct PaginaBusca {
    pub achados: Vec<AchadoAcervo>,
    /// Deslocamento da página seguinte, se há mais.
    pub proximo: Option<usize>,
}

struct Pontuado {
    rank: f64,
    achado: AchadoAcervo,
}

/// MIME pela extensão (o Catálogo nem sempre tem `file_types.mime`).
#[must_use]
pub fn mime_por_extensao(nome: &str) -> Option<&'static str> {
    let ext = nome.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "mp4" | "m4v" => "video/mp4",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "mov" => "video/quicktime",
        "avi" => "video/x-msvideo",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "flac" => "audio/flac",
        "wav" => "audio/wav",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "epub" => "application/epub+zip",
        "mobi" | "azw3" => "application/x-mobipocket-ebook",
        "txt" | "md" | "log" => "text/plain; charset=utf-8",
        "html" | "htm" => "text/html; charset=utf-8",
        "json" => "application/json",
        "zip" => "application/zip",
        _ => return None,
    })
}

/// Busca do Acervo: Guardados, livros e Arquivos, fora de Raízes Privadas, melhores primeiro
/// (o `rank` do FTS5 de cada índice; as pontuações de índices diferentes só são comparáveis
/// aproximadamente). `tipos` vazio = todos.
///
/// # Errors
/// Falha do SQLite.
pub fn buscar(
    conn: &Connection,
    termo: &str,
    tipos: &[TipoAchado],
    limite: usize,
    deslocamento: usize,
) -> Resultado<PaginaBusca> {
    let vazia = PaginaBusca {
        achados: Vec::new(),
        proximo: None,
    };
    let Some(q) = consulta_com_prefixo(termo) else {
        return Ok(vazia);
    };
    let quer = |t| tipos.is_empty() || tipos.contains(&t);
    let limite = limite.clamp(1, 200);
    let precisa = deslocamento + limite + 1;
    let mut todos: Vec<Pontuado> = Vec::new();
    if quer(TipoAchado::Guardado) {
        todos.extend(buscar_guardados(conn, &q, precisa)?);
    }
    if quer(TipoAchado::Livro) {
        todos.extend(buscar_livros(conn, &q, precisa)?);
    }
    if quer(TipoAchado::Arquivo) {
        todos.extend(buscar_arquivos(conn, &q, precisa)?);
    }
    todos.sort_by(|a, b| a.rank.partial_cmp(&b.rank).unwrap_or(Ordering::Equal));
    let mut it = todos.into_iter().skip(deslocamento);
    let achados: Vec<AchadoAcervo> = it.by_ref().take(limite).map(|p| p.achado).collect();
    let proximo = it.next().is_some().then_some(deslocamento + limite);
    Ok(PaginaBusca { achados, proximo })
}

fn buscar_arquivos(conn: &Connection, q: &str, n: usize) -> Resultado<Vec<Pontuado>> {
    let faixas = faixas_privadas(conn)?;
    let mut sql = String::from(
        "SELECT f.id, f.name_display, f.path_display, f.logical_bytes, ft.mime,
                snippet(acervo_arquivos_fts, -1, '[', ']', '…', 12), rank
         FROM acervo_arquivos_fts
         JOIN files f ON f.id = acervo_arquivos_fts.rowid
         LEFT JOIN file_types ft ON ft.id = f.mime_id
         WHERE acervo_arquivos_fts MATCH ?1 AND f.kind = 'arquivo' AND f.na_lixeira = 0
           AND f.state IN ('ativo','indisponivel')",
    );
    let mut valores: Vec<Value> = vec![Value::Text(q.to_string())];
    for (exato, ini, fim) in faixas {
        let b = valores.len() + 1;
        sql.push_str(&format!(
            " AND NOT (f.path_raw = ?{b} OR (f.path_raw >= ?{} AND f.path_raw < ?{}))",
            b + 1,
            b + 2
        ));
        valores.extend([Value::Blob(exato), Value::Blob(ini), Value::Blob(fim)]);
    }
    sql.push_str(&format!(" ORDER BY rank LIMIT ?{}", valores.len() + 1));
    valores.push(Value::Integer(n as i64));
    let mut st = conn.prepare(&sql)?;
    let linhas = st
        .query_map(params_from_iter(valores), |l| {
            let id: i64 = l.get(0)?;
            let nome: String = l.get(1)?;
            let caminho: String = l.get(2)?;
            let tamanho: i64 = l.get(3)?;
            let mime: Option<String> = l.get(4)?;
            Ok(Pontuado {
                rank: l.get(6)?,
                achado: AchadoAcervo {
                    tipo: TipoAchado::Arquivo,
                    id: id_opaco('a', id),
                    subtitulo: pasta_de(&caminho, &nome).to_string(),
                    mime: mime.or_else(|| mime_por_extensao(&nome).map(str::to_string)),
                    titulo: nome,
                    trecho: l.get(5)?,
                    instante_s: None,
                    tamanho: u64::try_from(tamanho).ok(),
                    url_original: None,
                    abrivel: true,
                },
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(linhas)
}

/// Formatos de um livro que o app consegue abrir, na ordem de preferência de leitura, fora de
/// Raízes Privadas: `(formato_id, formato, caminho, tamanho)`.
///
/// # Errors
/// Falha do SQLite.
pub fn formatos_abriveis(
    conn: &Connection,
    livro_id: i64,
) -> Resultado<Vec<(i64, String, String, u64)>> {
    let mut st = conn.prepare(
        "SELECT fh.id, fh.formato, fh.caminho, fh.tamanho FROM formatos_homologados fh
         WHERE fh.livro_id = ?1 AND fh.caminho <> ''",
    )?;
    let mut v: Vec<(i64, String, String, u64)> = st
        .query_map([livro_id], |l| {
            Ok((
                l.get(0)?,
                l.get(1)?,
                l.get(2)?,
                u64::try_from(l.get::<_, i64>(3)?).unwrap_or(0),
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut livres = Vec::new();
    for f in v.drain(..) {
        if !caminho_privado(conn, f.2.as_bytes())? {
            livres.push(f);
        }
    }
    let ordem = |f: &str| match f.to_ascii_lowercase().as_str() {
        "pdf" => 0,
        "epub" => 1,
        "azw3" | "mobi" => 2,
        _ => 3,
    };
    livres.sort_by_key(|f| (ordem(&f.1), f.0));
    Ok(livres)
}

type LinhaLivro = (
    i64,
    String,
    String,
    Option<String>,
    Option<String>,
    String,
    f64,
);

fn buscar_livros(conn: &Connection, q: &str, n: usize) -> Resultado<Vec<Pontuado>> {
    let mut saida: Vec<Pontuado> = Vec::new();
    let passo = 200_i64;
    let mut desloc = 0_i64;
    let mut st = conn.prepare(
        "SELECT l.id, l.titulo, l.autores_json, l.serie, l.editora,
                snippet(acervo_livros_fts, -1, '[', ']', '…', 12), rank
         FROM acervo_livros_fts JOIN livros_homologados l ON l.id = acervo_livros_fts.rowid
         WHERE acervo_livros_fts MATCH ?1 ORDER BY rank LIMIT ?2 OFFSET ?3",
    )?;
    loop {
        let lote: Vec<LinhaLivro> = st
            .query_map(params![q, passo, desloc], |l| {
                Ok((
                    l.get(0)?,
                    l.get(1)?,
                    l.get(2)?,
                    l.get(3)?,
                    l.get(4)?,
                    l.get(5)?,
                    l.get(6)?,
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let fim = (lote.len() as i64) < passo;
        desloc += lote.len() as i64;
        for (id, titulo, autores, serie, editora, trecho, rank) in lote {
            let formatos = formatos_abriveis(conn, id)?;
            // Livro com formatos mas todos em Raiz Privada some; sem nenhum formato catalogado
            // continua achável (só não abre).
            let total: i64 = conn.query_row(
                "SELECT COUNT(*) FROM formatos_homologados WHERE livro_id = ?1 AND caminho <> ''",
                [id],
                |l| l.get(0),
            )?;
            if total > 0 && formatos.is_empty() {
                continue;
            }
            let mut sub = json_lista(&autores).join(", ");
            for extra in [serie, editora].into_iter().flatten() {
                if !extra.is_empty() {
                    if !sub.is_empty() {
                        sub.push_str(" · ");
                    }
                    sub.push_str(&extra);
                }
            }
            let primeiro = formatos.first();
            saida.push(Pontuado {
                rank,
                achado: AchadoAcervo {
                    tipo: TipoAchado::Livro,
                    id: id_opaco('l', id),
                    titulo,
                    subtitulo: sub,
                    trecho,
                    instante_s: None,
                    mime: primeiro
                        .and_then(|f| mime_por_extensao(&format!("x.{}", f.1)))
                        .map(str::to_string),
                    tamanho: primeiro.map(|f| f.3),
                    url_original: None,
                    abrivel: primeiro.is_some(),
                },
            });
            if saida.len() >= n {
                return Ok(saida);
            }
        }
        if fim {
            return Ok(saida);
        }
    }
}

/// A Pasta dos Guardados (`guardados.config`, campo `pasta`), se configurada.
///
/// # Errors
/// Falha do SQLite.
pub fn pasta_dos_guardados(conn: &Connection) -> Resultado<Option<String>> {
    Ok(crate::configuracao::ler(conn, "guardados.config")?
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| v.get("pasta").and_then(|p| p.as_str().map(str::to_string))))
}

fn buscar_guardados(conn: &Connection, q: &str, n: usize) -> Resultado<Vec<Pontuado>> {
    // Pasta dos Guardados dentro de Raiz Privada: nada dela aparece.
    if let Some(p) = pasta_dos_guardados(conn)?
        && caminho_privado(conn, p.as_bytes())?
    {
        return Ok(Vec::new());
    }
    let mut st = conn.prepare(
        "SELECT f.guardado_id, f.origem, f.inicio_s, snippet(guardados_fts, 0, '[', ']', '…', 16),
                g.titulo, g.url, g.estado, g.midia, g.plataforma, g.autor, rank
         FROM guardados_fts f JOIN guardados g ON g.id = f.guardado_id
         WHERE guardados_fts MATCH ?1 AND g.estado <> 'removido'
         ORDER BY rank, f.guardado_id, f.inicio_s LIMIT ?2",
    )?;
    let linhas = st
        .query_map(params![q, n as i64], |l| {
            let origem: String = l.get(1)?;
            let instante: Option<f64> = l.get(2)?;
            let titulo: Option<String> = l.get(4)?;
            let url: String = l.get(5)?;
            let estado: String = l.get(6)?;
            let midia: Option<String> = l.get(7)?;
            let plataforma: String = l.get(8)?;
            let autor: Option<String> = l.get(9)?;
            let rotulo = match origem.as_str() {
                "transcricao" => "Transcrição",
                "titulo" => "Título",
                "tags" => "Tags",
                _ => "Sua nota",
            };
            let mut sub = rotulo.to_string();
            if let Some(a) = autor.filter(|a| !a.trim().is_empty()) {
                sub = format!("{sub} · {a}");
            } else if !plataforma.is_empty() {
                sub = format!("{sub} · {plataforma}");
            }
            let abrivel = estado == "com_midia" && midia.is_some();
            Ok(Pontuado {
                rank: l.get(10)?,
                achado: AchadoAcervo {
                    tipo: TipoAchado::Guardado,
                    id: id_opaco('g', l.get(0)?),
                    titulo: titulo
                        .filter(|t| !t.trim().is_empty())
                        .unwrap_or(url.clone()),
                    subtitulo: sub,
                    trecho: l.get(3)?,
                    instante_s: instante.filter(|_| origem == "transcricao"),
                    mime: midia
                        .as_deref()
                        .and_then(mime_por_extensao)
                        .map(str::to_string),
                    tamanho: None,
                    url_original: Some(url),
                    abrivel,
                },
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(linhas)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod testes {
    use super::*;

    #[test]
    fn consulta_poe_prefixo_so_no_ultimo_termo() {
        assert_eq!(consulta_com_prefixo("vila"), Some("\"vila\"*".into()));
        assert_eq!(
            consulta_com_prefixo("  Villeneuve  dun"),
            Some("\"Villeneuve\" \"dun\"*".into())
        );
        assert_eq!(consulta_com_prefixo("\"*-"), None);
        // Aspas e operadores do FTS viram separadores, nunca sintaxe.
        assert_eq!(
            consulta_com_prefixo("a\" OR b"),
            Some("\"a\" \"OR\" \"b\"*".into())
        );
    }

    #[test]
    fn ids_opacos() {
        assert_eq!(id_opaco('a', 981), "a981");
        assert_eq!(ler_id("g12"), Some(('g', 12)));
        assert_eq!(ler_id("x12"), None);
        assert_eq!(ler_id("a0"), None);
        assert_eq!(ler_id("a-3"), None);
        assert_eq!(ler_id(""), None);
    }

    #[test]
    fn pasta_sem_o_nome() {
        assert_eq!(pasta_de("/mnt/a/b/foto.jpg", "foto.jpg"), "/mnt/a/b");
        assert_eq!(pasta_de("/x", "y"), "/x");
    }
}
