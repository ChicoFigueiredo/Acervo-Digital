//! Toda FK para `files`/`folders` precisa de índice na coluna filha (a 0023): sem ele, cada
//! `DELETE`/`UPDATE` no pai varre a tabela filha inteira.
#![allow(clippy::unwrap_used)]

use dag_store::Catalogo;
use rusqlite::Connection;

/// Colunas filhas (tabela, coluna) de FKs de coluna única para `files` e `folders`.
fn fks(c: &Connection, pais: &[&str]) -> Vec<(String, String)> {
    let tabelas: Vec<String> = c
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")
        .unwrap()
        .query_map([], |l| l.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let mut saida = Vec::new();
    for t in tabelas {
        let mut st = c
            .prepare(&format!(
                "SELECT \"table\", \"from\" FROM pragma_foreign_key_list('{t}')"
            ))
            .unwrap();
        let linhas: Vec<(String, String)> = st
            .query_map([], |l| Ok((l.get(0)?, l.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        for (pai, col) in linhas {
            if pais.contains(&pai.as_str()) {
                saida.push((t.clone(), col));
            }
        }
    }
    saida
}

/// A coluna é a primeira de algum índice (inclusive o implícito da PK/UNIQUE) da tabela?
fn indexada(c: &Connection, tabela: &str, coluna: &str) -> bool {
    let nomes: Vec<String> = c
        .prepare(&format!("SELECT name FROM pragma_index_list('{tabela}')"))
        .unwrap()
        .query_map([], |l| l.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    let pk_rowid: Option<String> = c
        .query_row(
            &format!("SELECT name FROM pragma_table_info('{tabela}') WHERE pk = 1 AND type = 'INTEGER' AND (SELECT COUNT(*) FROM pragma_table_info('{tabela}') WHERE pk > 0) = 1"),
            [],
            |l| l.get(0),
        )
        .ok();
    if pk_rowid.as_deref() == Some(coluna) {
        return true;
    }
    nomes.iter().any(|i| {
        c.query_row(
            &format!("SELECT name FROM pragma_index_info('{i}') WHERE seqno = 0"),
            [],
            |l| l.get::<_, String>(0),
        )
        .is_ok_and(|n| n == coluna)
    })
}

#[test]
fn toda_fk_para_files_e_folders_tem_indice_na_coluna_filha() {
    let cat = Catalogo::em_memoria().unwrap();
    let c = cat.armazem().conexao();
    let sem: Vec<String> = fks(c, &["files", "folders"])
        .into_iter()
        .filter(|(t, col)| !indexada(c, t, col))
        .map(|(t, col)| format!("{t}.{col}"))
        .collect();
    assert!(sem.is_empty(), "FKs sem índice: {sem:?}");
}

#[test]
fn indices_da_0023_existem() {
    let cat = Catalogo::em_memoria().unwrap();
    let c = cat.armazem().conexao();
    for (t, col) in [
        ("grupos_duplicados", "copia_principal_file_id"),
        ("scan_events", "file_id"),
        ("alertas_biblio", "file_id"),
        ("pedidos_servico", "file_id"),
    ] {
        assert!(indexada(c, t, col), "falta índice em {t}.{col}");
    }
}
