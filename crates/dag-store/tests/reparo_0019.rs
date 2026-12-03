//! Reparo da colisão das duas migrações 0019 (a 0022).
#![allow(clippy::unwrap_used)]

use bancada_armazem::{Armazem, Escada, Pragmas};
use dag_store::{Catalogo, MIGRACOES, acervo};
use rusqlite::Connection;

const INDICE: &str = "idx_scan_queue_directory";
const OBJETOS_0019_ACESSO: [(&str, &str); 15] = [
    ("table", "aparelhos_pareados"),
    ("table", "codigos_pareamento"),
    ("index", "idx_codigos_pareamento_expira"),
    ("table", "raizes_privadas"),
    ("table", "acervo_arquivos_fts"),
    ("table", "acervo_livros_fts"),
    ("table", "acervo_pendentes"),
    ("table", "acervo_indice_estado"),
    ("trigger", "trg_acervo_files_ins"),
    ("trigger", "trg_acervo_files_upd"),
    ("trigger", "trg_acervo_files_del"),
    ("trigger", "trg_acervo_livros_ins"),
    ("trigger", "trg_acervo_livros_upd"),
    ("trigger", "trg_acervo_livros_del"),
    ("index", "idx_guardados_com_midia"),
];

fn existe(c: &Connection, tipo: &str, nome: &str) -> bool {
    c.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = ?1 AND name = ?2",
        [tipo, nome],
        |l| l.get::<_, i64>(0),
    )
    .unwrap()
        == 1
}

fn confere_objetos(c: &Connection) {
    assert!(existe(c, "index", INDICE));
    for (tipo, nome) in OBJETOS_0019_ACESSO {
        assert!(existe(c, tipo, nome), "falta {tipo} {nome}");
    }
}

#[test]
fn catalogo_novo_migra_para_22_com_todos_os_objetos() {
    let cat = Catalogo::em_memoria().unwrap();
    assert_eq!(cat.versao().unwrap(), 22);
    confere_objetos(cat.armazem().conexao());
}

#[test]
fn catalogo_de_producao_na_versao_21_e_reparado_pela_0022() {
    // 1–18, a antiga 0019 só com o índice, e então 0020 e 0021 do outro ramo.
    let mut a = Armazem::em_memoria(&Pragmas::default()).unwrap();
    a.migrar_ate(&Escada::nova(MIGRACOES), 18).unwrap();
    let c = a.conexao();
    c.execute_batch(
        "CREATE INDEX IF NOT EXISTS idx_scan_queue_directory ON scan_queue(directory_id);",
    )
    .unwrap();
    c.execute_batch(include_str!(
        "../migrations/0020_guardados_arquivo_e_metadados.sql"
    ))
    .unwrap();
    c.execute_batch(include_str!("../migrations/0021_falantes_e_captura.sql"))
        .unwrap();
    c.execute_batch("PRAGMA user_version = 21;").unwrap();
    assert!(existe(c, "index", INDICE));
    assert!(!existe(c, "table", "acervo_pendentes"));
    assert!(!existe(c, "table", "aparelhos_pareados"));
    c.execute("INSERT INTO volumes (platform_id) VALUES ('v')", [])
        .unwrap();
    c.execute(
        "INSERT INTO folders (volume_id, path_raw, path_display, name_raw, name_display)
         VALUES (1, x'2f61', '/a', x'61', 'a')",
        [],
    )
    .unwrap();
    c.execute(
        "INSERT INTO files (volume_id, folder_id, path_raw, path_display, name_raw, name_display, logical_bytes)
         VALUES (1, 1, x'2f612f72656c61746f72696f2e706466', '/a/relatorio.pdf', x'72656c61746f72696f2e706466', 'relatorio.pdf', 1)",
        [],
    )
    .unwrap();

    a.migrar(&Escada::nova(MIGRACOES)).unwrap();
    assert_eq!(a.versao().unwrap(), 22);
    let c = a.conexao();
    confere_objetos(c);

    // O índice faz o preenchimento inicial a partir do cursor ausente.
    let p = acervo::indexar_lote(c, 100).unwrap();
    assert!(p.processados >= 1);
    let n: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM acervo_arquivos_fts WHERE acervo_arquivos_fts MATCH 'relatorio'",
            [],
            |l| l.get(0),
        )
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn a_0022_e_idempotente_onde_a_0019_acesso_ja_rodou() {
    let cat = Catalogo::em_memoria().unwrap();
    let c = cat.armazem().conexao();
    c.execute_batch(include_str!("../migrations/0022_reparo_colisao_0019.sql"))
        .unwrap();
    confere_objetos(c);
}
