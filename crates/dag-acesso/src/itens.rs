//! Itens do acervo vistos pelo app: detalhes (`/v1/itens/{id}`) e a resolução do conteúdo que
//! `/v1/conteudo/{id}` serve. Tudo só leitura, e **nenhum caminho vem do cliente**: o id opaco
//! aponta uma linha do Catálogo e é dela que sai o caminho. Raiz Privada responde como se o item
//! não existisse.
//!
//! Ids: `a` Arquivo, `l` livro, `g` Guardado, `f` formato de livro, `m` Membro de Contêiner, `c` arquivo da Captura da Página de um Guardado.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use dag_store::acervo::{
    formatos_abriveis, id_opaco, ler_id, mime_por_extensao, pasta_dos_guardados,
};
use dag_store::acesso::{ErroAcesso, caminho_privado};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};

/// Falha de uma rota, já com o status HTTP.
#[derive(Debug)]
pub struct ErroRota {
    pub status: u16,
    pub codigo: &'static str,
    pub mensagem: String,
}

impl ErroRota {
    #[must_use]
    pub fn nao_encontrado() -> Self {
        Self::novo(404, "NOT_FOUND", "item não encontrado")
    }

    #[must_use]
    pub fn novo(status: u16, codigo: &'static str, mensagem: impl Into<String>) -> Self {
        Self {
            status,
            codigo,
            mensagem: mensagem.into(),
        }
    }
}

impl From<rusqlite::Error> for ErroRota {
    fn from(e: rusqlite::Error) -> Self {
        Self::novo(500, "INTERNAL", format!("Catálogo: {e}"))
    }
}

impl From<ErroAcesso> for ErroRota {
    fn from(e: ErroAcesso) -> Self {
        Self::novo(500, "INTERNAL", e.to_string())
    }
}

pub type Rota<T> = Result<T, ErroRota>;

/// De onde vêm os bytes de um conteúdo.
#[derive(Debug, Clone)]
pub enum Fonte {
    Arquivo {
        caminho: PathBuf,
        mime: String,
    },
    /// Membro de um Contêiner, lido em fluxo e na memória (ADR 0006).
    Membro {
        conteiner: PathBuf,
        caminho: Vec<u8>,
        tamanho: u64,
        mime: String,
    },
}

fn caminho_de(bytes: &[u8]) -> PathBuf {
    PathBuf::from(OsStr::from_bytes(bytes))
}

fn mime_ou(nome: &str, mime: Option<String>) -> String {
    mime.filter(|m| !m.is_empty())
        .or_else(|| mime_por_extensao(nome).map(str::to_string))
        .unwrap_or_else(|| "application/octet-stream".into())
}

fn rotulo_formato(f: &str) -> String {
    f.to_ascii_uppercase()
}

struct Arq {
    path_raw: Vec<u8>,
    nome: String,
    caminho: String,
    bytes: i64,
    mime: Option<String>,
    mtime_ns: Option<i64>,
    volume: Option<String>,
}

fn arquivo(conn: &Connection, id: i64) -> Rota<Arq> {
    let a: Option<Arq> = conn
        .query_row(
            "SELECT f.path_raw, f.name_display, f.path_display, f.logical_bytes, ft.mime,
                    f.mtime_ns, v.rotulo
             FROM files f LEFT JOIN file_types ft ON ft.id = f.mime_id
                  LEFT JOIN volumes v ON v.id = f.volume_id
             WHERE f.id = ?1 AND f.kind = 'arquivo' AND f.na_lixeira = 0
               AND f.state IN ('ativo','indisponivel')",
            [id],
            |l| {
                Ok(Arq {
                    path_raw: l.get(0)?,
                    nome: l.get(1)?,
                    caminho: l.get(2)?,
                    bytes: l.get(3)?,
                    mime: l.get(4)?,
                    mtime_ns: l.get(5)?,
                    volume: l.get(6)?,
                })
            },
        )
        .optional()?;
    let a = a.ok_or_else(ErroRota::nao_encontrado)?;
    if caminho_privado(conn, &a.path_raw)? {
        return Err(ErroRota::nao_encontrado());
    }
    Ok(a)
}

struct Membro {
    conteiner: Vec<u8>,
    caminho_raw: Vec<u8>,
    nome: String,
    caminho: String,
    tamanho: i64,
    cifrado: bool,
}

fn membro(conn: &Connection, id: i64) -> Rota<Membro> {
    let m: Option<Membro> = conn
        .query_row(
            "SELECT f.path_raw, m.caminho_raw, m.caminho_display, f.path_display, m.tamanho, m.cifrado
             FROM membros m JOIN files f ON f.id = m.conteiner_file_id
             WHERE m.id = ?1 AND m.tipo = 'arquivo' AND m.pai_ordem IS NULL
               AND m.estado IN ('lido','cifrado') AND m.tamanho IS NOT NULL
               AND f.na_lixeira = 0 AND f.state IN ('ativo','indisponivel')",
            [id],
            |l| {
                let interno: String = l.get(2)?;
                let externo: String = l.get(3)?;
                Ok(Membro {
                    conteiner: l.get(0)?,
                    caminho_raw: l.get(1)?,
                    nome: interno.rsplit('/').next().unwrap_or(&interno).to_string(),
                    caminho: format!("{externo}/{interno}"),
                    tamanho: l.get(4)?,
                    cifrado: l.get::<_, i64>(5)? != 0,
                })
            },
        )
        .optional()?;
    let m = m.ok_or_else(ErroRota::nao_encontrado)?;
    if caminho_privado(conn, &m.conteiner)? {
        return Err(ErroRota::nao_encontrado());
    }
    Ok(m)
}

/// Caminho da mídia de um Guardado (`<Pasta dos Guardados>/<subpasta>/<mídia>`), sem sair da
/// pasta: nomes com `/` ou `..` são recusados.
fn midia_do_guardado(conn: &Connection, pasta: Option<&str>, midia: Option<&str>) -> Rota<PathBuf> {
    let (Some(sub), Some(midia)) = (pasta, midia) else {
        return Err(ErroRota::nao_encontrado());
    };
    let simples =
        |n: &str| !n.is_empty() && n != "." && n != ".." && !n.contains(['/', '\\', '\0']);
    if !simples(sub) || !simples(midia) {
        return Err(ErroRota::nao_encontrado());
    }
    let raiz = pasta_dos_guardados(conn)?.ok_or_else(ErroRota::nao_encontrado)?;
    let caminho = PathBuf::from(raiz).join(sub).join(midia);
    if caminho_privado(conn, caminho.as_os_str().as_bytes())? {
        return Err(ErroRota::nao_encontrado());
    }
    Ok(caminho)
}

/// O id de conteúdo concreto que `abrir` entrega ao token: livro vira o melhor formato.
///
/// # Errors
/// 404 se não existe, é privado ou não tem o que abrir.
pub fn conteudo_de_item(conn: &Connection, id: &str) -> Rota<String> {
    let (p, n) = ler_id(id).ok_or_else(ErroRota::nao_encontrado)?;
    match p {
        'l' => formatos_abriveis(conn, n)?
            .first()
            .map(|f| id_opaco('f', f.0))
            .ok_or_else(ErroRota::nao_encontrado),
        _ => {
            // Valida que existe e abre (mesmas regras do conteúdo).
            resolver(conn, id)?;
            Ok(id.to_string())
        }
    }
}

/// Resolve um id de conteúdo (`a`, `g`, `f`, `m`) na fonte dos bytes, com o tamanho.
///
/// # Errors
/// 404 (inclusive Raiz Privada), 403 para conteúdo cifrado.
pub fn resolver(conn: &Connection, id: &str) -> Rota<(Fonte, Option<u64>)> {
    let (p, n) = ler_id(id).ok_or_else(ErroRota::nao_encontrado)?;
    match p {
        'a' => {
            let a = arquivo(conn, n)?;
            let mime = mime_ou(&a.nome, a.mime);
            Ok((
                Fonte::Arquivo {
                    caminho: caminho_de(&a.path_raw),
                    mime,
                },
                None,
            ))
        }
        'c' => {
            let (caminho, mime) = arquivo_da_captura(conn, n)?;
            Ok((Fonte::Arquivo { caminho, mime }, None))
        }
        'g' => {
            let g = dag_store::guardados::obter(conn, n)?.ok_or_else(ErroRota::nao_encontrado)?;
            if g.estado != dag_core::EstadoGuardado::ComMidia {
                return Err(ErroRota::nao_encontrado());
            }
            let caminho = midia_do_guardado(conn, g.pasta.as_deref(), g.midia.as_deref())?;
            let mime = mime_ou(g.midia.as_deref().unwrap_or(""), None);
            Ok((Fonte::Arquivo { caminho, mime }, None))
        }
        'f' => {
            let f: Option<(String, String)> = conn
                .query_row(
                    "SELECT formato, caminho FROM formatos_homologados WHERE id = ?1 AND caminho <> ''",
                    [n],
                    |l| Ok((l.get(0)?, l.get(1)?)),
                )
                .optional()?;
            let (formato, caminho) = f.ok_or_else(ErroRota::nao_encontrado)?;
            if caminho_privado(conn, caminho.as_bytes())? {
                return Err(ErroRota::nao_encontrado());
            }
            let mime = mime_ou(&format!("x.{formato}"), None);
            Ok((
                Fonte::Arquivo {
                    caminho: PathBuf::from(caminho),
                    mime,
                },
                None,
            ))
        }
        'm' => {
            let m = membro(conn, n)?;
            if m.cifrado {
                return Err(ErroRota::novo(
                    403,
                    "ENCRYPTED",
                    "o conteúdo é cifrado (o Acesso Direto não usa senhas)",
                ));
            }
            let com_senha: Option<i64> = conn
                .query_row(
                    "SELECT c.com_senha FROM conteineres c JOIN files f ON f.id = c.file_id
                     WHERE f.path_raw = ?1",
                    [&m.conteiner],
                    |l| l.get(0),
                )
                .optional()?;
            if com_senha.unwrap_or(0) != 0 {
                return Err(ErroRota::novo(403, "ENCRYPTED", "o Contêiner tem senha"));
            }
            let tamanho = u64::try_from(m.tamanho).unwrap_or(0);
            let mime = mime_ou(&m.nome, None);
            Ok((
                Fonte::Membro {
                    conteiner: caminho_de(&m.conteiner),
                    caminho: m.caminho_raw,
                    tamanho,
                    mime,
                },
                Some(tamanho),
            ))
        }
        _ => Err(ErroRota::nao_encontrado()),
    }
}

fn iso(ns: Option<i64>) -> Value {
    ns.map_or(Value::Null, |n| {
        Value::String(dag_hub::iso_utc(n / 1_000_000_000))
    })
}

/// Detalhes do item, no formato do contrato.
///
/// # Errors
/// 404 se não existe ou é de Raiz Privada.
pub fn detalhes(conn: &Connection, id: &str) -> Rota<Value> {
    let (p, n) = ler_id(id).ok_or_else(ErroRota::nao_encontrado)?;
    match p {
        'a' => {
            let a = arquivo(conn, n)?;
            let mime = mime_ou(&a.nome, a.mime);
            Ok(json!({
                "tipo": "arquivo", "id": id, "titulo": a.nome, "mime": mime,
                "tamanho": a.bytes, "linkOriginal": null,
                "metadados": {
                    "caminho": a.caminho,
                    "volume": a.volume,
                    "modificadoEm": iso(a.mtime_ns),
                },
                "tags": [], "autor": null, "segmentos": [], "anexos": [],
            }))
        }
        'm' => {
            let m = membro(conn, n)?;
            Ok(json!({
                "tipo": "arquivo", "id": id, "titulo": m.nome, "mime": mime_ou(&m.nome, None),
                "tamanho": m.tamanho, "linkOriginal": null,
                "metadados": {"caminho": m.caminho, "dentroDeConteiner": true},
                "tags": [], "autor": null, "segmentos": [], "anexos": [],
            }))
        }
        'l' => detalhes_livro(conn, id, n),
        'f' => {
            let f: Option<(i64, String, String, i64)> = conn
                .query_row(
                    "SELECT livro_id, formato, caminho, tamanho FROM formatos_homologados
                     WHERE id = ?1 AND caminho <> ''",
                    [n],
                    |l| Ok((l.get(0)?, l.get(1)?, l.get(2)?, l.get(3)?)),
                )
                .optional()?;
            let (livro, formato, caminho, tamanho) = f.ok_or_else(ErroRota::nao_encontrado)?;
            if caminho_privado(conn, caminho.as_bytes())? {
                return Err(ErroRota::nao_encontrado());
            }
            let titulo: String = conn.query_row(
                "SELECT titulo FROM livros_homologados WHERE id = ?1",
                [livro],
                |l| l.get(0),
            )?;
            Ok(json!({
                "tipo": "livro", "id": id,
                "titulo": format!("{titulo} ({})", rotulo_formato(&formato)),
                "mime": mime_ou(&format!("x.{formato}"), None), "tamanho": tamanho,
                "linkOriginal": null,
                "metadados": {"livro": id_opaco('l', livro), "formato": formato},
                "tags": [], "autor": null, "segmentos": [], "anexos": [],
            }))
        }
        'g' => detalhes_guardado(conn, id, n),
        'c' => {
            let (caminho, mime) = arquivo_da_captura(conn, n)?;
            let nome = caminho
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            let tamanho = std::fs::metadata(&caminho).map(|m| m.len()).ok();
            Ok(json!({
                "tipo": "arquivo", "id": id, "titulo": nome, "mime": mime,
                "tamanho": tamanho, "linkOriginal": null,
                "metadados": {"guardado": id_opaco('g', n / 1000), "captura": true},
                "tags": [], "autor": null, "segmentos": [], "anexos": [],
            }))
        }
        _ => Err(ErroRota::nao_encontrado()),
    }
}

fn detalhes_livro(conn: &Connection, id: &str, n: i64) -> Rota<Value> {
    type Linha = (
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
        Option<String>,
    );
    let l: Option<Linha> = conn
        .query_row(
            "SELECT titulo, autores_json, serie, editora, isbn13, idioma, tags_json, estante
             FROM livros_homologados WHERE id = ?1",
            [n],
            |l| {
                Ok((
                    l.get(0)?,
                    l.get(1)?,
                    l.get(2)?,
                    l.get(3)?,
                    l.get(4)?,
                    l.get(5)?,
                    l.get(6)?,
                    l.get(7)?,
                ))
            },
        )
        .optional()?;
    let (titulo, autores, serie, editora, isbn, idioma, tags, estante) =
        l.ok_or_else(ErroRota::nao_encontrado)?;
    let total: i64 = conn.query_row(
        "SELECT COUNT(*) FROM formatos_homologados WHERE livro_id = ?1 AND caminho <> ''",
        [n],
        |l| l.get(0),
    )?;
    let formatos = formatos_abriveis(conn, n)?;
    if total > 0 && formatos.is_empty() {
        return Err(ErroRota::nao_encontrado());
    }
    let autores: Vec<String> = serde_json::from_str(&autores).unwrap_or_default();
    let tags: Vec<String> = serde_json::from_str(&tags).unwrap_or_default();
    let anexos: Vec<Value> = formatos
        .iter()
        .map(|f| {
            json!({
                "id": id_opaco('f', f.0), "rotulo": rotulo_formato(&f.1),
                "mime": mime_ou(&format!("x.{}", f.1), None),
            })
        })
        .collect();
    Ok(json!({
        "tipo": "livro", "id": id, "titulo": titulo,
        "mime": formatos.first().map(|f| mime_ou(&format!("x.{}", f.1), None)),
        "tamanho": formatos.first().map(|f| f.3),
        "linkOriginal": null,
        "metadados": {
            "autores": autores.join(", "), "serie": serie, "editora": editora,
            "isbn13": isbn, "idioma": idioma, "estante": estante,
        },
        "tags": tags,
        "autor": autores.first().map(|a| json!({"nome": a})),
        "segmentos": [],
        "anexos": anexos,
    }))
}

/// Rótulo do falante de um segmento: o nome que o usuário deu, senão "Falante N" da diarização,
/// senão "Falante 1" (Transcrição ainda sem as vozes separadas).
fn falante_do_segmento(s: Option<&dag_store::guardados_falantes::SegmentoComFalante>) -> String {
    s.and_then(|s| {
        s.nome
            .clone()
            .filter(|n| !n.trim().is_empty())
            .or_else(|| s.rotulo.clone())
    })
    .unwrap_or_else(|| "Falante 1".into())
}

/// Arquivos da Captura da Página que um id `c` nomeia: `(k, nome)`. `k` 1 a 4 são os arquivos
/// fixos e `100 + NN` é `imagem-NN.<ext>`. O nome nunca vem do cliente: o número aponta esta
/// tabela, e as fotos são achadas listando a subpasta (só leitura).
const ARQUIVOS_FIXOS_DA_CAPTURA: [(i64, &str, &str); 4] = [
    (1, "captura.png", "Captura da página (imagem)"),
    (2, "captura.html", "Captura da página (HTML)"),
    (3, "captura.txt", "Texto da página"),
    (4, "comentarios.txt", "Comentários"),
];

fn id_de_captura(guardado: i64, k: i64) -> String {
    id_opaco('c', guardado * 1000 + k)
}

/// Subpasta do Guardado dentro da Pasta dos Guardados, só se for um nome simples e não privada.
fn subpasta_do_guardado(conn: &Connection, g: i64) -> Option<PathBuf> {
    let info = dag_store::guardados::obter(conn, g).ok()??;
    if info.estado == dag_core::EstadoGuardado::Removido {
        return None;
    }
    let sub = info.pasta?;
    if sub.is_empty() || sub == "." || sub == ".." || sub.contains(['/', '\\', '\0']) {
        return None;
    }
    let raiz = pasta_dos_guardados(conn).ok()??;
    let dir = PathBuf::from(raiz).join(sub);
    (!caminho_privado(conn, dir.as_os_str().as_bytes()).ok()?).then_some(dir)
}

const EXTENSOES_DE_FOTO: [&str; 5] = ["jpg", "jpeg", "png", "webp", "gif"];

/// `imagem-NN.<ext>` (mesma regra da pasta dos Guardados; aqui só para ler).
fn nome_de_imagem(indice: u32, extensao: &str) -> Option<String> {
    ((1..=99).contains(&indice) && EXTENSOES_DE_FOTO.contains(&extensao))
        .then(|| format!("imagem-{indice:02}.{extensao}"))
}

fn nome_da_foto(nn: i64) -> Option<(String, String)> {
    let nn = u32::try_from(nn).ok()?;
    ["jpg", "jpeg", "png", "webp", "gif"]
        .iter()
        .find_map(|e| nome_de_imagem(nn, e).map(|n| (n, (*e).to_string())))
}

/// Anexos de um Guardado: os arquivos da Captura da Página que existem na subpasta (ids `c`,
/// válidos em `/v1/itens/{id}` e `/abrir`). Só leitura, sempre pela Pasta dos Guardados.
fn anexos_do_guardado(conn: &Connection, guardado: i64) -> Vec<Value> {
    let Some(dir) = subpasta_do_guardado(conn, guardado) else {
        return Vec::new();
    };
    let mut v = Vec::new();
    for (k, nome, rotulo) in ARQUIVOS_FIXOS_DA_CAPTURA {
        if dir.join(nome).is_file() {
            v.push(json!({
                "id": id_de_captura(guardado, k), "rotulo": rotulo,
                "mime": mime_ou(nome, None),
            }));
        }
    }
    for nn in 1..=99 {
        for e in ["jpg", "jpeg", "png", "webp", "gif"] {
            if let Some(nome) = nome_de_imagem(nn, e)
                && dir.join(&nome).is_file()
            {
                v.push(json!({
                    "id": id_de_captura(guardado, 100 + i64::from(nn)),
                    "rotulo": format!("Imagem {nn:02}"),
                    "mime": mime_ou(&nome, None),
                }));
                break;
            }
        }
    }
    v
}

/// Nome do arquivo da Captura que o id `c` aponta, se existir.
fn arquivo_da_captura(conn: &Connection, n: i64) -> Rota<(PathBuf, String)> {
    let (g, k) = (n / 1000, n % 1000);
    let dir = subpasta_do_guardado(conn, g).ok_or_else(ErroRota::nao_encontrado)?;
    let nome = if let Some((_, nome, _)) = ARQUIVOS_FIXOS_DA_CAPTURA.iter().find(|x| x.0 == k) {
        (*nome).to_string()
    } else if (101..=199).contains(&k) {
        let (nome, _) = nome_da_foto(k - 100).ok_or_else(ErroRota::nao_encontrado)?;
        // A extensão real da foto: procura a que existe.
        ["jpg", "jpeg", "png", "webp", "gif"]
            .iter()
            .filter_map(|e| nome_de_imagem(u32::try_from(k - 100).ok()?, e))
            .find(|n| dir.join(n).is_file())
            .unwrap_or(nome)
    } else {
        return Err(ErroRota::nao_encontrado());
    };
    let caminho = dir.join(&nome);
    if !caminho.is_file() {
        return Err(ErroRota::nao_encontrado());
    }
    let mime = mime_ou(&nome, None);
    Ok((caminho, mime))
}

fn detalhes_guardado(conn: &Connection, id: &str, n: i64) -> Rota<Value> {
    let g = dag_store::guardados::obter(conn, n)?.ok_or_else(ErroRota::nao_encontrado)?;
    if g.estado == dag_core::EstadoGuardado::Removido {
        return Err(ErroRota::nao_encontrado());
    }
    if let Some(p) = pasta_dos_guardados(conn)?
        && caminho_privado(conn, p.as_bytes())?
    {
        return Err(ErroRota::nao_encontrado());
    }
    let segs = dag_store::guardados::segmentos(conn, n)?;
    let vozes = dag_store::guardados_falantes::segmentos_com_falantes(conn, n)
        .map_err(|e| ErroRota::novo(500, "INTERNAL", format!("Catálogo: {e}")))?;
    let segmentos: Vec<Value> = segs
        .iter()
        .enumerate()
        .map(|(i, s)| {
            json!({
                "inicioS": s.inicio_s, "fimS": s.fim_s, "texto": s.texto,
                "falante": falante_do_segmento(vozes.get(i)),
            })
        })
        .collect();
    let mime = g.midia.as_deref().and_then(mime_por_extensao);
    Ok(json!({
        "tipo": "guardado", "id": id,
        "titulo": g.titulo.clone().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| g.url.clone()),
        "mime": if g.estado == dag_core::EstadoGuardado::ComMidia { mime } else { None },
        "tamanho": null,
        "linkOriginal": dag_hub::tela_guardados::link_do_original(&g.url, None),
        "metadados": {
            "plataforma": g.plataforma, "url": g.url, "nota": g.texto,
            "duracaoS": g.duracao_s, "enviadoEm": g.data_envio.map(dag_hub::iso_utc),
            "recebidoEm": dag_hub::iso_utc(g.recebido_em),
            "estado": g.estado.como_texto(),
        },
        "tags": g.tags,
        "autor": g.autor.as_ref().map(|a| json!({"nome": a})),
        "segmentos": segmentos,
        "anexos": anexos_do_guardado(conn, n),
    }))
}

impl From<dag_store::Erro> for ErroRota {
    fn from(e: dag_store::Erro) -> Self {
        Self::novo(500, "INTERNAL", format!("Catálogo: {e}"))
    }
}
