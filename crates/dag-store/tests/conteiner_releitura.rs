//! Releitura de Contêiner vivo: a lista de Membros é casada por caminho; só o que mudou mexe
//! nos gatilhos (`hashes_mudancas`, `grupos_sujos`) e os ids dos Membros iguais se mantêm.
#![allow(clippy::unwrap_used)]

use dag_store::Catalogo;
use dag_store::conteineres::{NovoMembro, concluir, inserir_membros, preparar_releitura};

fn membro(ordem: i64, caminho: &str, tam: i64, h: u8) -> NovoMembro {
    NovoMembro {
        ordem,
        pai_ordem: None,
        caminho: caminho.as_bytes().to_vec(),
        tipo: "arquivo",
        tamanho: Some(tam),
        mtime_ns: Some(1),
        cifrado: false,
        hash: Some([h; 32]),
        estado: "lido",
        motivo: None,
        formato_interno: None,
    }
}

fn n(c: &Catalogo, sql: &str) -> i64 {
    c.armazem()
        .conexao()
        .query_row(sql, [], |l| l.get(0))
        .unwrap()
}

fn lista(c: &Catalogo) -> Vec<(i64, String)> {
    let mut st = c
        .armazem()
        .conexao()
        .prepare("SELECT id, caminho_display FROM membros ORDER BY ordem")
        .unwrap();
    st.query_map([], |l| Ok((l.get(0)?, l.get(1)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn releitura(c: &Catalogo, novos: &[NovoMembro]) {
    let conn = c.armazem().conexao();
    preparar_releitura(conn, 1).unwrap();
    inserir_membros(conn, 1, novos).unwrap();
    concluir(conn, 1, &[7; 32], "raw", novos.len() as i64, 0, false, 2).unwrap();
}

fn preparado() -> Catalogo {
    let c = Catalogo::em_memoria().unwrap();
    let conn = c.armazem().conexao();
    conn.execute_batch("PRAGMA foreign_keys = OFF").unwrap();
    conn.execute(
        "INSERT INTO conteineres (file_id, volume_id, estado, enfileirado_em, atualizado_em)
         VALUES (1, 1, 'lendo', 1, 1)",
        [],
    )
    .unwrap();
    inserir_membros(
        conn,
        1,
        &[
            membro(0, "a", 10, 1),
            membro(1, "b", 20, 2),
            membro(2, "c", 30, 3),
        ],
    )
    .unwrap();
    conn.execute(
        "UPDATE contadores SET valor = 1 WHERE chave = 'grupos_rastreio'",
        [],
    )
    .unwrap();
    conn.execute("DELETE FROM grupos_sujos", []).unwrap();
    c
}

#[test]
fn reler_igual_nao_mexe_em_contadores_sujos_nem_ids() {
    let c = preparado();
    let antes = lista(&c);
    let cont = n(
        &c,
        "SELECT valor FROM contadores WHERE chave = 'hashes_mudancas'",
    );
    releitura(
        &c,
        &[
            membro(0, "a", 10, 1),
            membro(1, "b", 20, 2),
            membro(2, "c", 30, 3),
        ],
    );
    assert_eq!(lista(&c), antes);
    assert_eq!(
        n(
            &c,
            "SELECT valor FROM contadores WHERE chave = 'hashes_mudancas'"
        ),
        cont
    );
    assert_eq!(n(&c, "SELECT COUNT(*) FROM grupos_sujos"), 0);
}

#[test]
fn mudar_um_membro_suja_so_as_chaves_dele() {
    let c = preparado();
    let antes = lista(&c);
    // b muda de hash, d é novo, c some.
    releitura(
        &c,
        &[
            membro(0, "a", 10, 1),
            membro(1, "b", 20, 9),
            membro(2, "d", 5, 4),
        ],
    );
    let depois = lista(&c);
    assert_eq!(depois.len(), 3);
    assert_eq!(depois[0], antes[0], "a mantém o id");
    assert!(depois.iter().all(|(_, p)| p != "c"));
    // Sujas: b antigo (20,2), b novo (20,9), c (30,3) apagado, d (5,4) novo.
    assert_eq!(n(&c, "SELECT COUNT(*) FROM grupos_sujos"), 4);
    assert_eq!(
        n(
            &c,
            "SELECT COUNT(*) FROM grupos_sujos WHERE logical_bytes = 10"
        ),
        0
    );
    assert_eq!(n(&c, "SELECT COUNT(*) FROM membros WHERE ordem < 0"), 0);
}

#[test]
fn deslocamento_de_ordem_mantem_ids() {
    let c = preparado();
    let antes = lista(&c);
    releitura(
        &c,
        &[
            membro(0, "z", 1, 8),
            membro(1, "a", 10, 1),
            membro(2, "b", 20, 2),
            membro(3, "c", 30, 3),
        ],
    );
    let depois = lista(&c);
    assert_eq!(depois.len(), 4);
    for (id, p) in &antes {
        assert!(depois.contains(&(*id, p.clone())));
    }
    assert_eq!(n(&c, "SELECT COUNT(*) FROM grupos_sujos"), 1);
}
