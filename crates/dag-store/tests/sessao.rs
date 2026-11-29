//! Sessão de Curadoria (migração 0016): abrir, continuar, contar por hora, pausar e fechar.
#![allow(clippy::unwrap_used)]

use dag_core::biblioteca::{ContadoresSessao, DesfechoSessao, MotivoPausaSessao};
use dag_store::Catalogo;
use dag_store::biblioteca::*;
use rusqlite::Connection;

fn cat() -> Catalogo {
    Catalogo::em_memoria().expect("catálogo em memória")
}

/// Enfileira `n` arquivos novos (cria o volume e a pasta se preciso).
fn enfileirar(c: &Connection, n: usize) {
    c.execute(
        "INSERT OR IGNORE INTO volumes (id, platform_id) VALUES (1, 'vol-s')",
        [],
    )
    .unwrap();
    c.execute(
        "INSERT OR IGNORE INTO folders (id, volume_id, parent_folder_id, path_raw, path_display, name_raw, name_display)
         VALUES (1, 1, NULL, x'2f73', '/s', x'73', 's')",
        [],
    )
    .unwrap();
    for i in 0..n {
        c.execute(
            "INSERT INTO files (volume_id, folder_id, path_raw, path_display, name_raw, name_display, logical_bytes)
             VALUES (1, 1, ?1, 'a', ?1, 'a', 10)",
            [format!("/s/{}-{i}", rand_sufixo(c)).into_bytes()],
        )
        .unwrap();
        let id = c.last_insert_rowid();
        enfileirar_job(c, id, MotivoJob::Novo, 1, None, 100).unwrap();
    }
}

fn rand_sufixo(c: &Connection) -> i64 {
    c.query_row("SELECT count(*) FROM files", [], |l| l.get(0))
        .unwrap()
}

fn feito(n: i64) -> ContadoresSessao {
    ContadoresSessao {
        concluidos: n,
        bytes_lidos: 10 * n,
        paginas: 3 * n,
        paginas_ocr: n,
        ..Default::default()
    }
}

#[test]
fn sem_fila_nao_abre_sessao() {
    let c = cat();
    assert_eq!(
        abrir_ou_continuar_sessao(c.armazem().conexao(), 1000).unwrap(),
        None
    );
    assert!(
        ler_sessao(c.armazem().conexao(), 1000, 24)
            .unwrap()
            .is_none()
    );
}

#[test]
fn abre_com_a_fila_e_continua_depois_de_um_reinicio_simulado() {
    let c = cat();
    let conn = c.armazem().conexao();
    enfileirar(conn, 5);
    let (id, nova) = abrir_ou_continuar_sessao(conn, 1000).unwrap().unwrap();
    assert!(nova);
    somar_sessao(conn, 1100, &feito(2)).unwrap();
    // Reinício do agente: o processar volta e encontra a sessão aberta.
    let (id2, nova2) = abrir_ou_continuar_sessao(conn, 5000).unwrap().unwrap();
    assert_eq!((id2, nova2), (id, false));
    somar_sessao(conn, 5100, &feito(1)).unwrap();
    let s = ler_sessao(conn, 5200, 24).unwrap().unwrap();
    assert_eq!(s.id, id);
    assert!(s.aberta());
    assert_eq!(s.aberta_em, 1000);
    assert_eq!(s.fila_inicial, 5);
    assert_eq!(s.contadores.concluidos, 3);
    assert_eq!(s.contadores.bytes_lidos, 30);
    assert_eq!(s.contadores.paginas_ocr, 3);
}

#[test]
fn pausa_nao_fecha_a_sessao_e_termina_quando_o_trabalho_volta() {
    let c = cat();
    let conn = c.armazem().conexao();
    enfileirar(conn, 3);
    abrir_ou_continuar_sessao(conn, 1000).unwrap();
    assert!(abrir_pausa_sessao(conn, 1200, MotivoPausaSessao::Manual, None).unwrap());
    // Mesmo motivo de novo: nada muda.
    assert!(!abrir_pausa_sessao(conn, 1210, MotivoPausaSessao::Manual, None).unwrap());
    // Outro motivo: a anterior termina e a nova começa.
    assert!(
        abrir_pausa_sessao(conn, 1300, MotivoPausaSessao::Autopausa, Some("IA lenta")).unwrap()
    );
    let s = ler_sessao(conn, 1400, 24).unwrap().unwrap();
    assert!(s.aberta());
    assert_eq!(s.pausas.len(), 2);
    assert_eq!(s.pausas[0].fim, Some(1300));
    assert_eq!(
        s.pausa_atual().unwrap().motivo,
        MotivoPausaSessao::Autopausa
    );
    assert_eq!(s.estado_texto(), "pausada: autopausa (IA lenta)");
    // O processar volta: continua a sessão e a pausa termina.
    abrir_ou_continuar_sessao(conn, 1500).unwrap();
    let s = ler_sessao(conn, 1500, 24).unwrap().unwrap();
    assert!(s.aberta() && s.pausa_atual().is_none());
    assert_eq!(s.pausas[1].fim, Some(1500));
    assert_eq!(s.estado_texto(), "rodando");
    // 500 s corridos menos 300 s parados (1200 a 1500).
    assert_eq!(s.tempo_ativo_seg(), 200);
}

#[test]
fn cancelar_fecha_e_a_proxima_abertura_e_outra_sessao() {
    let c = cat();
    let conn = c.armazem().conexao();
    enfileirar(conn, 2);
    let (id, _) = abrir_ou_continuar_sessao(conn, 1000).unwrap().unwrap();
    abrir_pausa_sessao(conn, 1100, MotivoPausaSessao::Manual, None).unwrap();
    assert!(fechar_sessao(conn, 1200, DesfechoSessao::Cancelada).unwrap());
    assert_eq!(sessao_aberta(conn).unwrap(), None);
    let s = ler_sessao(conn, 1300, 24).unwrap().unwrap();
    assert_eq!(s.id, id);
    assert_eq!(s.desfecho, Some(DesfechoSessao::Cancelada));
    assert_eq!(s.fechada_em, Some(1200));
    assert_eq!(s.pausas[0].fim, Some(1200), "a pausa termina com a sessão");
    // Contadores não somam em sessão fechada.
    somar_sessao(conn, 1300, &feito(1)).unwrap();
    assert_eq!(
        ler_sessao(conn, 1300, 24)
            .unwrap()
            .unwrap()
            .contadores
            .concluidos,
        0
    );
    let (id2, nova) = abrir_ou_continuar_sessao(conn, 2000).unwrap().unwrap();
    assert!(nova && id2 != id);
}

#[test]
fn fila_vazia_fecha_com_o_desfecho_certo() {
    let c = cat();
    let conn = c.armazem().conexao();
    enfileirar(conn, 1);
    abrir_ou_continuar_sessao(conn, 1000).unwrap();
    assert!(fechar_sessao(conn, 2000, DesfechoSessao::FilaVazia).unwrap());
    let s = ler_sessao(conn, 2000, 24).unwrap().unwrap();
    assert_eq!(s.desfecho, Some(DesfechoSessao::FilaVazia));
    assert!(!fechar_sessao(conn, 2100, DesfechoSessao::Cancelada).unwrap());
}

#[test]
fn horas_acumulam_por_hora_cheia_e_a_leitura_limita_as_ultimas() {
    let c = cat();
    let conn = c.armazem().conexao();
    enfileirar(conn, 1);
    let base = 36_000; // hora cheia
    abrir_ou_continuar_sessao(conn, base).unwrap();
    somar_sessao(conn, base + 10, &feito(2)).unwrap();
    somar_sessao(conn, base + 3599, &feito(3)).unwrap();
    somar_sessao(conn, base + 3600, &feito(4)).unwrap();
    somar_sessao(conn, base + 7300, &feito(1)).unwrap();
    let s = ler_sessao(conn, base + 7400, 24).unwrap().unwrap();
    let por_hora: Vec<(i64, i64)> = s
        .horas
        .iter()
        .map(|h| (h.hora, h.contadores.concluidos))
        .collect();
    assert_eq!(
        por_hora,
        vec![(base, 5), (base + 3600, 4), (base + 7200, 1)]
    );
    assert_eq!(s.contadores.concluidos, 10);
    // Só as 2 últimas horas, em ordem cronológica.
    let s = ler_sessao(conn, base + 7400, 2).unwrap().unwrap();
    assert_eq!(
        s.horas.iter().map(|h| h.hora).collect::<Vec<_>>(),
        vec![base + 3600, base + 7200]
    );
    assert_eq!(hora_cheia(base + 3599), base);
}

#[test]
fn migracao_16_deixa_o_esquema_na_versao_esperada() {
    let c = cat();
    assert!(c.versao().unwrap() >= 16);
}
