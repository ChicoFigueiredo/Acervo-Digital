//! Leituras da tela Biblioteca > Revisão que o agente não devolve: o resumo de cópias de cada
//! item da lista (quantas e quanto espaço), as correções humanas ativas e o cadastro de um
//! arquivo na A Classificar. Só leitura: roda na conexão `query_only` da GUI, nunca na fila do
//! agente, e usa só índices existentes (`idx_hashes_dup`, `idx_membros_hash`,
//! `idx_decisoes_alvo`, `idx_cadastros_arquivo`).

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, params};

use crate::Resultado;

/// Teto da contagem de cópias de cada tipo (arquivos e Membros): um grupo gigante (por exemplo,
/// todos os arquivos vazios têm o mesmo hash) não pode varrer milhões de entradas do índice.
pub const TETO_DE_COPIAS: i64 = 10_000;

/// Conta os arquivos com o mesmo (tamanho, hash): busca por igualdade em `idx_hashes_dup`.
pub(crate) const SQL_CONTA_ARQUIVOS: &str = "
    SELECT count(*) FROM (
        SELECT 1 FROM hashes WHERE size_bytes = ?1 AND hash = ?2 LIMIT ?3)";

/// Conta os Membros (arquivos dentro de Contêineres) com o mesmo (tamanho, hash): busca por
/// igualdade em `idx_membros_hash`.
pub(crate) const SQL_CONTA_MEMBROS: &str = "
    SELECT count(*) FROM (
        SELECT 1 FROM membros WHERE tamanho = ?1 AND hash = ?2 AND tipo = 'arquivo' LIMIT ?3)";

/// Quantas cópias catalogadas tem um item da Revisão e quanto espaço elas ocupam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumoDeCopias {
    /// Arquivo do item (para um Membro, o Contêiner que o guarda).
    pub file_id: i64,
    /// Caminho interno do Membro, se o item é um Membro.
    pub membro: Option<String>,
    /// Cópias catalogadas (as mesmas que a aba "Cópias" lista), contando o próprio item.
    pub copias: u64,
    /// Bytes de todas as cópias (tamanho do conteúdo vezes o número de cópias).
    pub bytes: u64,
    /// A contagem bateu no teto: o valor real é maior.
    pub truncado: bool,
}

fn n(v: i64) -> u64 {
    u64::try_from(v).unwrap_or(0)
}

/// (hash, tamanho) do arquivo, ou do Membro `membro` do Contêiner `file_id`.
fn chave(
    conn: &Connection,
    file_id: i64,
    membro: Option<&str>,
) -> Resultado<Option<(Vec<u8>, i64)>> {
    let r = match membro {
        None => conn
            .prepare_cached("SELECT hash, size_bytes FROM hashes WHERE file_id = ?1")?
            .query_row([file_id], |l| {
                Ok((l.get::<_, Vec<u8>>(0)?, l.get::<_, i64>(1)?))
            }),
        Some(m) => conn
            .prepare_cached(
                "SELECT hash, tamanho FROM membros
                  WHERE conteiner_file_id = ?1 AND caminho_display = ?2
                    AND hash IS NOT NULL AND tamanho IS NOT NULL
                  ORDER BY ordem LIMIT 1",
            )?
            .query_row(params![file_id, m], |l| {
                Ok((l.get::<_, Vec<u8>>(0)?, l.get::<_, i64>(1)?))
            }),
    };
    Ok(r.optional()?)
}

/// Tamanho de um item ainda sem hash (só ele mesmo é cópia dele).
fn tamanho_sem_hash(conn: &Connection, file_id: i64, membro: Option<&str>) -> Resultado<u64> {
    let r = match membro {
        None => conn
            .prepare_cached("SELECT logical_bytes FROM files WHERE id = ?1")?
            .query_row([file_id], |l| l.get::<_, i64>(0))
            .optional()?,
        Some(m) => conn
            .prepare_cached(
                "SELECT tamanho FROM membros
                  WHERE conteiner_file_id = ?1 AND caminho_display = ?2 ORDER BY ordem LIMIT 1",
            )?
            .query_row(params![file_id, m], |l| l.get::<_, Option<i64>>(0))
            .optional()?
            .flatten(),
    };
    Ok(r.map_or(0, n))
}

/// Resumo de cópias de uma lista de itens `(arquivo, Membro)`, numa só leitura: devolve uma
/// entrada por item, na mesma ordem. Itens que repartem o mesmo (tamanho, hash) contam uma vez.
/// Item sem hash conta só ele mesmo.
///
/// # Errors
/// Falha do SQLite.
pub fn resumo_de_copias(
    conn: &Connection,
    itens: &[(i64, Option<String>)],
) -> Resultado<Vec<ResumoDeCopias>> {
    let mut por_chave: HashMap<(Vec<u8>, i64), (u64, bool)> = HashMap::new();
    let mut saida = Vec::with_capacity(itens.len());
    for (file_id, membro) in itens {
        let r = match chave(conn, *file_id, membro.as_deref())? {
            None => ResumoDeCopias {
                file_id: *file_id,
                membro: membro.clone(),
                copias: 1,
                bytes: tamanho_sem_hash(conn, *file_id, membro.as_deref())?,
                truncado: false,
            },
            Some((hash, tamanho)) => {
                let (copias, truncado) = if let Some(v) = por_chave.get(&(hash.clone(), tamanho)) {
                    *v
                } else {
                    let a: i64 = conn
                        .prepare_cached(SQL_CONTA_ARQUIVOS)?
                        .query_row(params![tamanho, hash, TETO_DE_COPIAS], |l| l.get(0))?;
                    let m: i64 = conn
                        .prepare_cached(SQL_CONTA_MEMBROS)?
                        .query_row(params![tamanho, hash, TETO_DE_COPIAS], |l| l.get(0))?;
                    let v = (n(a) + n(m), a >= TETO_DE_COPIAS || m >= TETO_DE_COPIAS);
                    por_chave.insert((hash, tamanho), v);
                    v
                };
                // O próprio item sempre conta.
                let copias = copias.max(1);
                ResumoDeCopias {
                    file_id: *file_id,
                    membro: membro.clone(),
                    copias,
                    bytes: copias.saturating_mul(n(tamanho)),
                    truncado,
                }
            }
        };
        saida.push(r);
    }
    Ok(saida)
}

/// A que a decisão humana se refere (o mesmo alvo que a Revisão envia ao decidir).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AlvoCorrecao {
    Arquivo(i64),
    /// Um Membro de Contêiner se decide pela Edição dele.
    Edicao(i64),
}

impl AlvoCorrecao {
    fn partes(self) -> (&'static str, i64) {
        match self {
            Self::Arquivo(i) => ("arquivo", i),
            Self::Edicao(i) => ("edicao", i),
        }
    }
}

/// Correção humana ativa de um campo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CorrecaoAtiva {
    pub alvo: AlvoCorrecao,
    /// Nome do campo (`titulo`, `autores`...), como a Revisão o mostra.
    pub campo: String,
    /// Valor digitado; listas vão separadas por `|`.
    pub valor: String,
}

/// Correções ativas dos alvos dados: por campo vale a decisão `corrigir` mais recente que não foi
/// desfeita (a correção humana vence a sugestão). Uma entrada por (alvo, campo).
///
/// # Errors
/// Falha do SQLite.
pub fn correcoes_ativas(
    conn: &Connection,
    alvos: &[AlvoCorrecao],
) -> Resultado<Vec<CorrecaoAtiva>> {
    let mut st = conn.prepare_cached(
        "SELECT campo, valor_novo FROM decisoes_humanas
          WHERE alvo_tipo = ?1 AND alvo_id = ?2 AND acao = 'corrigir'
            AND desfeita_em IS NULL AND valor_novo IS NOT NULL
          ORDER BY id DESC",
    )?;
    let mut saida = Vec::new();
    let mut vistos: HashSet<AlvoCorrecao> = HashSet::new();
    for &alvo in alvos {
        if !vistos.insert(alvo) {
            continue;
        }
        let (tipo, id) = alvo.partes();
        let linhas = st.query_map(params![tipo, id], |l| {
            Ok((l.get::<_, String>(0)?, l.get::<_, String>(1)?))
        })?;
        let mut campos: HashSet<String> = HashSet::new();
        for l in linhas {
            let (campo, valor) = l?;
            // Do mais novo para o mais antigo: a primeira de cada campo é a que vale.
            if campos.insert(campo.clone()) {
                saida.push(CorrecaoAtiva { alvo, campo, valor });
            }
        }
    }
    Ok(saida)
}

/// O cadastro mais novo de um arquivo na A Classificar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CadastroDoArquivo {
    pub cadastro_id: i64,
    pub file_id: i64,
    /// `pendente`, `cadastrando`, `cadastrado`, `falhou` ou `removido`.
    pub estado: String,
    pub calibre_id: Option<i64>,
    pub erro: Option<String>,
    pub atualizado_em: i64,
}

/// Cadastro mais novo do arquivo `file_id` na A Classificar (`None` se nunca foi cadastrado).
///
/// # Errors
/// Falha do SQLite.
pub fn cadastro_do_arquivo(
    conn: &Connection,
    file_id: i64,
) -> Resultado<Option<CadastroDoArquivo>> {
    Ok(conn
        .prepare_cached(
            "SELECT id, estado, calibre_id, erro, atualizado_em FROM cadastros_a_classificar
              WHERE file_id = ?1 ORDER BY id DESC LIMIT 1",
        )?
        .query_row([file_id], |l| {
            Ok(CadastroDoArquivo {
                cadastro_id: l.get(0)?,
                file_id,
                estado: l.get(1)?,
                calibre_id: l.get(2)?,
                erro: l.get(3)?,
                atualizado_em: l.get(4)?,
            })
        })
        .optional()?)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod testes {
    use super::*;
    use crate::Catalogo;
    use crate::inventario::{self, NovaPasta};

    struct Cenario {
        c: Catalogo,
        _tmp: tempfile::TempDir,
        a: i64,
        b: i64,
        zip: i64,
        sem_hash: i64,
    }

    fn cenario() -> Cenario {
        let tmp = tempfile::tempdir().unwrap();
        let c = Catalogo::abrir(tmp.path().join("c.sqlite")).unwrap();
        let con = c.armazem().conexao();
        let volume = dag_core::VolumeDescoberto {
            platform_id: "u".into(),
            st_dev: 1,
            rotulo: Some("v".into()),
            fs_type: "ext4".into(),
            capacidade_bytes: Some(10),
            livre_bytes: Some(5),
            pontos_de_montagem: vec![b"/".to_vec()],
            pseudo: false,
            classe: dag_core::ClasseVolume::Fisico,
            sistema: false,
            dispositivo: None,
        };
        let v = inventario::registrar_volume(con, &volume, 1).unwrap();
        let run = inventario::criar_execucao(con, "full", "[]", None, 1).unwrap();
        let pasta = inventario::upsert_pasta(
            con,
            &NovaPasta {
                volume_id: v,
                pai: None,
                path_raw: b"/",
                name_raw: b"/",
                dev: 1,
                inode: 1,
                attrs: "{}",
                mtime_ns: Some(1),
                run_id: run,
            },
        )
        .unwrap();
        let h = [7_u8; 32];
        let arq = |nome: &str, tam: i64, hash: Option<&[u8; 32]>| {
            con.execute(
                "INSERT INTO files (volume_id, folder_id, path_raw, path_display, name_raw,
                                    name_display, logical_bytes, state, na_lixeira)
                 VALUES (?1, ?2, CAST(?3 AS BLOB), ?3, CAST(?3 AS BLOB), ?3, ?4, 'ativo', 0)",
                params![v, pasta, nome, tam],
            )
            .unwrap();
            let id = con.last_insert_rowid();
            if let Some(h) = hash {
                con.execute(
                    "INSERT INTO hashes (file_id, hash, hashed_at, size_bytes)
                     VALUES (?1, ?2, 1, ?3)",
                    params![id, h.to_vec(), tam],
                )
                .unwrap();
            }
            id
        };
        let a = arq("/x/a.pdf", 1000, Some(&h));
        let b = arq("/y/b.pdf", 1000, Some(&h));
        let _outro = arq("/y/c.pdf", 1000, Some(&[9_u8; 32]));
        let zip = arq("/z/p.zip", 5, Some(&[3_u8; 32]));
        let sem_hash = arq("/z/novo.pdf", 321, None);
        con.execute(
            "INSERT INTO membros (conteiner_file_id, ordem, caminho_raw, caminho_display, tipo,
                                  tamanho, hash, estado)
             VALUES (?1, 0, CAST('in/l.pdf' AS BLOB), 'in/l.pdf', 'arquivo', 1000, ?2, 'lido')",
            params![zip, h.to_vec()],
        )
        .unwrap();
        Cenario {
            c,
            _tmp: tmp,
            a,
            b,
            zip,
            sem_hash,
        }
    }

    #[test]
    fn resumo_conta_arquivos_e_membros_e_multiplica_pelo_tamanho() {
        let k = cenario();
        let con = k.c.armazem().conexao();
        let r = resumo_de_copias(
            con,
            &[
                (k.a, None),
                (k.b, None),
                (k.zip, Some("in/l.pdf".into())),
                (k.sem_hash, None),
                (999_999, None),
            ],
        )
        .unwrap();
        assert_eq!(r.len(), 5);
        // a, b e o Membro do zip têm o mesmo conteúdo: 3 cópias de 1000 bytes.
        for x in &r[..3] {
            assert_eq!((x.copias, x.bytes, x.truncado), (3, 3000, false));
        }
        assert_eq!(r[2].membro.as_deref(), Some("in/l.pdf"));
        // Sem hash: só ele mesmo, com o tamanho do arquivo.
        assert_eq!((r[3].copias, r[3].bytes), (1, 321));
        // Arquivo que não existe: uma cópia, zero byte (sem dado).
        assert_eq!((r[4].copias, r[4].bytes), (1, 0));
    }

    fn plano(con: &Connection, sql: &str, p: impl rusqlite::Params) -> String {
        let mut st = con.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let v: Vec<String> = st
            .query_map(p, |l| l.get::<_, String>(3))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        v.join(" | ")
    }

    /// Varredura de tabela (`SCAN hashes`...); varrer o resultado já limitado de uma subconsulta
    /// (`SCAN (subquery-1)`) é de graça.
    fn varre_tabela(plano: &str) -> bool {
        plano
            .split(" | ")
            .any(|p| p.starts_with("SCAN ") && !p.starts_with("SCAN (subquery"))
    }

    #[test]
    fn leituras_usam_so_indices_e_nunca_varrem_a_tabela() {
        let k = cenario();
        let con = k.c.armazem().conexao();
        for (sql, indice) in [
            (SQL_CONTA_ARQUIVOS, "idx_hashes_dup"),
            (SQL_CONTA_MEMBROS, "idx_membros_hash"),
        ] {
            let t = plano(con, sql, params![1000_i64, vec![7_u8; 32], 10_i64]);
            assert!(t.contains(indice), "sem {indice}: {t}");
            assert!(t.contains("SEARCH"), "esperava SEARCH: {t}");
            assert!(!varre_tabela(&t), "varre a tabela: {t}");
        }
        for sql in [
            "SELECT hash, size_bytes FROM hashes WHERE file_id = 1",
            "SELECT hash, tamanho FROM membros WHERE conteiner_file_id = 1 \
             AND caminho_display = 'x' AND hash IS NOT NULL AND tamanho IS NOT NULL \
             ORDER BY ordem LIMIT 1",
            "SELECT id, estado FROM cadastros_a_classificar WHERE file_id = 1 \
             ORDER BY id DESC LIMIT 1",
            "SELECT campo, valor_novo FROM decisoes_humanas WHERE alvo_tipo = 'arquivo' \
             AND alvo_id = 1 AND acao = 'corrigir' AND desfeita_em IS NULL ORDER BY id DESC",
        ] {
            let t = plano(con, sql, []);
            assert!(!varre_tabela(&t), "varre a tabela: {sql}\n{t}");
        }
    }

    #[test]
    fn contagem_respeita_o_teto() {
        let k = cenario();
        let con = k.c.armazem().conexao();
        let teto = |t: i64| -> i64 {
            con.query_row(
                SQL_CONTA_ARQUIVOS,
                params![1000_i64, vec![7_u8; 32], t],
                |l| l.get(0),
            )
            .unwrap()
        };
        assert_eq!(teto(1), 1);
        assert_eq!(teto(100), 2);
    }

    fn decisao(
        con: &Connection,
        (tipo, id): (&str, i64),
        campo: &str,
        acao: &str,
        valor: Option<&str>,
        desfeita: Option<i64>,
    ) {
        con.execute(
            "INSERT INTO decisoes_humanas (alvo_tipo, alvo_id, campo, acao, valor_novo, autor,
                                           quando, desfeita_em)
             VALUES (?1, ?2, ?3, ?4, ?5, 'gui', 1, ?6)",
            params![tipo, id, campo, acao, valor, desfeita],
        )
        .unwrap();
    }

    #[test]
    fn correcao_mais_nova_nao_desfeita_vence_e_o_alvo_importa() {
        let k = cenario();
        let con = k.c.armazem().conexao();
        let arq1 = ("arquivo", 1);
        decisao(con, arq1, "titulo", "corrigir", Some("Primeiro"), None);
        decisao(con, arq1, "titulo", "corrigir", Some("Segundo"), None);
        // A mais nova foi desfeita: continua valendo a anterior.
        decisao(con, arq1, "titulo", "corrigir", Some("Terceiro"), Some(5));
        decisao(con, arq1, "autores", "corrigir", Some("A|B"), None);
        decisao(con, arq1, "editora", "aceitar", None, None);
        decisao(con, arq1, "idioma", "rejeitar", None, None);
        // Membro (Edição) e outro arquivo: não se misturam.
        decisao(
            con,
            ("edicao", 1),
            "titulo",
            "corrigir",
            Some("Da edição"),
            None,
        );
        decisao(
            con,
            ("arquivo", 2),
            "titulo",
            "corrigir",
            Some("Outro"),
            None,
        );
        let r = correcoes_ativas(
            con,
            &[
                AlvoCorrecao::Arquivo(1),
                AlvoCorrecao::Edicao(1),
                AlvoCorrecao::Arquivo(1),
            ],
        )
        .unwrap();
        let v = |alvo, campo: &str| {
            r.iter()
                .find(|c| c.alvo == alvo && c.campo == campo)
                .map(|c| c.valor.as_str())
        };
        assert_eq!(v(AlvoCorrecao::Arquivo(1), "titulo"), Some("Segundo"));
        assert_eq!(v(AlvoCorrecao::Arquivo(1), "autores"), Some("A|B"));
        assert_eq!(v(AlvoCorrecao::Arquivo(1), "editora"), None);
        assert_eq!(v(AlvoCorrecao::Arquivo(1), "idioma"), None);
        assert_eq!(v(AlvoCorrecao::Edicao(1), "titulo"), Some("Da edição"));
        assert_eq!(r.len(), 3, "uma entrada por (alvo, campo): {r:?}");
        assert!(
            correcoes_ativas(con, &[AlvoCorrecao::Arquivo(77)])
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn cadastro_do_arquivo_devolve_o_mais_novo() {
        let k = cenario();
        let con = k.c.armazem().conexao();
        assert_eq!(cadastro_do_arquivo(con, k.a).unwrap(), None);
        con.execute(
            "INSERT INTO bibliotecas_calibre (caminho, papel, criado_em, atualizado_em)
             VALUES ('/ac', 'a_classificar', 1, 1)",
            [],
        )
        .unwrap();
        let bib = con.last_insert_rowid();
        for (chave, estado, calibre, erro) in [
            ("dag:1", "falhou", None, Some("calibredb falhou")),
            ("dag:2", "cadastrado", Some(42_i64), None),
        ] {
            con.execute(
                "INSERT INTO cadastros_a_classificar
                   (file_id, biblioteca_id, calibre_id, chave_idempotencia, estado, erro,
                    criado_em, atualizado_em)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, 9)",
                params![k.a, bib, calibre, chave, estado, erro],
            )
            .unwrap();
        }
        let c = cadastro_do_arquivo(con, k.a).unwrap().unwrap();
        assert_eq!((c.estado.as_str(), c.calibre_id), ("cadastrado", Some(42)));
        assert_eq!(c.erro, None);
        assert_eq!(cadastro_do_arquivo(con, k.b).unwrap(), None);
    }
}
