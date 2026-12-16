//! Faixas concorrentes (ADR 0009, incremento 4): `reconstruir_grupos` em lotes curtos, para que
//! outra conexão grave no meio, e a espera por lock que não derruba o trabalho.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use dag_core::Autor;
use dag_store::Catalogo;
use dag_store::duplicados::{Escopo, reconstruir_grupos};
use dag_store::espera::{com_retentativa, com_retentativa_ate, paciencia_ilimitada};
use rusqlite::Connection;

/// `pares` pares de arquivos idênticos (mesmo tamanho e hash): `pares` grupos de duplicados.
fn semear(c: &Catalogo, pares: i64) {
    let conn = c.armazem().conexao();
    conn.execute(
        "INSERT INTO scan_runs (mode, started_at) VALUES ('full', 1)",
        [],
    )
    .unwrap();
    let vol: i64 = conn
        .query_row(
            "INSERT INTO volumes (platform_id, rotulo, mounted, last_seen_at)
             VALUES ('v', 'v', 1, 5000) RETURNING id",
            [],
            |l| l.get(0),
        )
        .unwrap();
    let pasta: i64 = conn
        .query_row(
            "INSERT INTO folders (volume_id, path_raw, path_display, name_raw, name_display)
             VALUES (?1, CAST('/a' AS BLOB), '/a', CAST('a' AS BLOB), 'a') RETURNING id",
            [vol],
            |l| l.get(0),
        )
        .unwrap();
    conn.execute(
        "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i + 1 FROM n WHERE i < ?3)
         INSERT INTO files (volume_id, folder_id, path_raw, path_display, name_raw, name_display,
                            native_dev, native_file_id, nlink, logical_bytes, mtime_ns, ctime_ns,
                            seen_run_id)
         SELECT ?1, ?2, CAST('/a/' || i AS BLOB), '/a/' || i, CAST(i AS BLOB), '' || i,
                1, i, 1, 100 + i / 2, 1000, 1000, 1 FROM n",
        rusqlite::params![vol, pasta, pares * 2 - 1],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO hashes (file_id, hash, hashed_at, size_bytes, mtime_ns, ctime_ns, native_file_id)
         SELECT id, CAST(printf('%032d', native_file_id / 2) AS BLOB), 1, logical_bytes, mtime_ns,
                ctime_ns, native_file_id FROM files",
        [],
    )
    .unwrap();
}

#[test]
fn reconstruir_grupos_grava_em_lotes_e_outro_escritor_entra_no_meio() {
    let dir = tempfile::tempdir().unwrap();
    let caminho = dir.path().join("cat.db");
    let mut cat = Catalogo::abrir(&caminho).unwrap();
    semear(&cat, 6_000);
    cat.armazem()
        .conexao()
        .execute_batch("CREATE TABLE ruido (n INTEGER PRIMARY KEY, t INTEGER)")
        .unwrap();

    // Outro escritor (a faixa Leitura): grava sem parar e mede quanto cada gravação esperou.
    let acabou = Arc::new(AtomicBool::new(false));
    let durante = Arc::new(AtomicU64::new(0));
    let pior_ms = Arc::new(AtomicU64::new(0));
    let escritor = {
        let (acabou, durante, pior_ms) = (acabou.clone(), durante.clone(), pior_ms.clone());
        let caminho = caminho.clone();
        std::thread::spawn(move || {
            let conn = Connection::open(&caminho).unwrap();
            conn.busy_timeout(Duration::from_secs(60)).unwrap();
            while !acabou.load(Ordering::SeqCst) {
                let t = Instant::now();
                conn.execute("INSERT INTO ruido (t) VALUES (1)", [])
                    .unwrap();
                let ms = u64::try_from(t.elapsed().as_millis()).unwrap();
                pior_ms.fetch_max(ms, Ordering::SeqCst);
                if !acabou.load(Ordering::SeqCst) {
                    durante.fetch_add(1, Ordering::SeqCst);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        })
    };

    let r = reconstruir_grupos(&mut cat, Escopo::Tudo, Autor::Cli, 1_000).unwrap();
    acabou.store(true, Ordering::SeqCst);
    escritor.join().unwrap();

    assert_eq!(r.grupos_criados, 6_000);
    assert_eq!(r.membros_adicionados, 12_000);
    assert!(r.lotes >= 6, "esperava vários lotes, houve {}", r.lotes);
    let n = durante.load(Ordering::SeqCst);
    assert!(
        n >= 3,
        "o outro escritor só gravou {n} vez(es) durante a reconstrução"
    );
    // Nenhuma gravação ficou presa pela reconstrução inteira: no máximo ~um lote.
    let pior = pior_ms.load(Ordering::SeqCst);
    assert!(pior < 2_000, "uma gravação esperou {pior} ms");

    // Resultado igual ao de uma transação só: grupos corretos, marcador em dia, idempotente.
    let conn = cat.armazem().conexao();
    let (grupos, membros, sem_principal): (i64, i64, i64) = conn
        .query_row(
            "SELECT (SELECT COUNT(*) FROM grupos_duplicados), (SELECT COUNT(*) FROM grupo_membros),
                    (SELECT COUNT(*) FROM grupos_duplicados WHERE copia_principal_file_id IS NULL)",
            [],
            |l| Ok((l.get(0)?, l.get(1)?, l.get(2)?)),
        )
        .unwrap();
    assert_eq!((grupos, membros, sem_principal), (6_000, 12_000, 0));
    assert!(!dag_store::hashes::grupos_desatualizados(conn).unwrap());
    let r2 = reconstruir_grupos(&mut cat, Escopo::Tudo, Autor::Cli, 2_000).unwrap();
    assert_eq!(
        (
            r2.grupos_criados,
            r2.grupos_removidos,
            r2.membros_adicionados,
            r2.membros_removidos,
            r2.principais_alteradas
        ),
        (0, 0, 0, 0, 0)
    );
}

#[test]
fn reconstrucao_interrompida_continua_marcada_como_desatualizada() {
    let dir = tempfile::tempdir().unwrap();
    let caminho = dir.path().join("cat.db");
    let mut cat = Catalogo::abrir(&caminho).unwrap();
    semear(&cat, 50);
    // Um trigger que recusa o 20º grupo simula a falha no meio dos lotes.
    cat.armazem()
        .conexao()
        .execute_batch(
            "CREATE TRIGGER falha BEFORE INSERT ON grupos_duplicados
             WHEN (SELECT COUNT(*) FROM grupos_duplicados) >= 20
             BEGIN SELECT RAISE(ABORT, 'falha simulada'); END;",
        )
        .unwrap();
    assert!(reconstruir_grupos(&mut cat, Escopo::Tudo, Autor::Cli, 1).is_err());
    let conn = cat.armazem().conexao();
    assert!(dag_store::hashes::grupos_desatualizados(conn).unwrap());
    conn.execute_batch("DROP TRIGGER falha").unwrap();
    reconstruir_grupos(&mut cat, Escopo::Tudo, Autor::Cli, 2).unwrap();
    let conn = cat.armazem().conexao();
    assert!(!dag_store::hashes::grupos_desatualizados(conn).unwrap());
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM grupos_duplicados", [], |l| l.get(0))
        .unwrap();
    assert_eq!(n, 50);
}

/// Segura `BEGIN IMMEDIATE` por `ms` em outra conexão e só então libera.
fn segurar_lock(caminho: &std::path::Path, ms: u64) -> std::thread::JoinHandle<()> {
    let (tx, rx) = std::sync::mpsc::channel();
    let caminho = caminho.to_path_buf();
    let h = std::thread::spawn(move || {
        let conn = Connection::open(&caminho).unwrap();
        conn.execute_batch("BEGIN IMMEDIATE").unwrap();
        tx.send(()).unwrap();
        std::thread::sleep(Duration::from_millis(ms));
        conn.execute_batch("COMMIT").unwrap();
    });
    rx.recv().unwrap();
    h
}

fn catalogo_com_tabela() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let caminho = dir.path().join("cat.db");
    let cat = Catalogo::abrir(&caminho).unwrap();
    cat.armazem()
        .conexao()
        .execute_batch("CREATE TABLE ruido (n INTEGER PRIMARY KEY, t INTEGER)")
        .unwrap();
    (dir, caminho)
}

#[test]
fn com_retentativa_atravessa_lock_mais_longo_que_o_busy_timeout() {
    let (_dir, caminho) = catalogo_com_tabela();
    let conn = Connection::open(&caminho).unwrap();
    conn.busy_timeout(Duration::from_millis(50)).unwrap();
    let dono = segurar_lock(&caminho, 700);
    // Sem o auxiliar a gravação falha, pois o lock dura mais que a espera da conexão.
    assert!(
        conn.execute("INSERT INTO ruido (t) VALUES (1)", [])
            .is_err()
    );
    let dono2 = segurar_lock(&caminho, 700);
    let t = Instant::now();
    com_retentativa_ate("teste", Duration::from_secs(30), || {
        conn.execute("INSERT INTO ruido (t) VALUES (2)", [])
    })
    .unwrap();
    assert!(t.elapsed() >= Duration::from_millis(300));
    dono.join().unwrap();
    dono2.join().unwrap();
}

#[test]
fn com_retentativa_para_quando_cancelado() {
    let (_dir, caminho) = catalogo_com_tabela();
    let conn = Connection::open(&caminho).unwrap();
    conn.busy_timeout(Duration::from_millis(10)).unwrap();
    let dono = segurar_lock(&caminho, 1_500);
    let t = Instant::now();
    let r = com_retentativa("teste", Duration::from_millis(100), &|| true, || {
        conn.execute("INSERT INTO ruido (t) VALUES (3)", [])
    });
    assert!(r.is_err());
    assert!(t.elapsed() < Duration::from_millis(1_200));
    dono.join().unwrap();
}

#[test]
fn paciencia_ilimitada_espera_o_lock_sem_falhar_e_respeita_cancelamento() {
    let (_dir, caminho) = catalogo_com_tabela();
    let mut conn = Connection::open(&caminho).unwrap();
    let cancelar = Arc::new(AtomicBool::new(false));
    let c2 = cancelar.clone();
    paciencia_ilimitada(&mut conn, "teste", Duration::from_millis(200), move || {
        c2.load(Ordering::SeqCst)
    })
    .unwrap();
    // Espera o lock longo (bem acima de qualquer busy_timeout de teste) e grava.
    let dono = segurar_lock(&caminho, 800);
    conn.execute("INSERT INTO ruido (t) VALUES (4)", [])
        .unwrap();
    dono.join().unwrap();
    // Cancelado: desiste com BUSY em vez de esperar para sempre.
    let dono = segurar_lock(&caminho, 1_500);
    cancelar.store(true, Ordering::SeqCst);
    assert!(
        conn.execute("INSERT INTO ruido (t) VALUES (5)", [])
            .is_err()
    );
    dono.join().unwrap();
}
