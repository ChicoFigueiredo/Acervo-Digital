//! Acesso Direto (ADR 0014) no Catálogo: Aparelhos Pareados, códigos de pareamento e Raízes
//! Privadas. Só guarda SHA-256 (de chaves e de códigos); quem faz o hash é o chamador.
//!
//! As escritas daqui passam pelo agente (ADR 0004); o servidor HTTP só chama as leituras
//! (`aparelho_por_chave`, `aparelho_ativo`, `prefixos_privados`...) numa conexão somente leitura.

use rusqlite::{Connection, OptionalExtension, params};

use crate::reconciliacao::raizes_catalogadas;

/// Falha do Acesso Direto.
#[derive(Debug, thiserror::Error)]
pub enum ErroAcesso {
    #[error("{0}")]
    Invalido(String),
    #[error(transparent)]
    Banco(#[from] rusqlite::Error),
    #[error(transparent)]
    Catalogo(#[from] crate::Erro),
}

pub type Resultado<T> = Result<T, ErroAcesso>;

/// Tentativas de pareamento: validade do código (10 min).
pub const VALIDADE_CODIGO_S: i64 = 600;

/// Um Aparelho Pareado.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Aparelho {
    pub id: String,
    pub nome: String,
    pub criado_em: i64,
    pub revogado_em: Option<i64>,
}

// ------------------------------------------------------------------------------ pareamento

/// Grava um código de pareamento novo (só o hash) e apaga os vencidos há mais de uma hora.
///
/// # Errors
/// Falha do SQLite.
pub fn criar_codigo(conn: &Connection, hash: &[u8], agora: i64) -> Resultado<i64> {
    conn.execute(
        "DELETE FROM codigos_pareamento WHERE expira_em < ?1",
        [agora - 3600],
    )?;
    let expira = agora + VALIDADE_CODIGO_S;
    conn.execute(
        "INSERT OR REPLACE INTO codigos_pareamento (codigo_hash, criado_em, expira_em, usado_em)
         VALUES (?1, ?2, ?3, NULL)",
        params![hash, agora, expira],
    )?;
    Ok(expira)
}

/// Consome o código (uso único) e cria o aparelho, na mesma transação. `false` se o código não
/// existe, venceu ou já foi usado (nada é criado).
///
/// # Errors
/// Falha do SQLite.
pub fn parear(
    conn: &Connection,
    codigo_hash: &[u8],
    aparelho_id: &str,
    nome: &str,
    chave_hash: &[u8],
    agora: i64,
) -> Resultado<bool> {
    let tx = conn.unchecked_transaction()?;
    let n = tx.execute(
        "UPDATE codigos_pareamento SET usado_em = ?2
         WHERE codigo_hash = ?1 AND usado_em IS NULL AND expira_em > ?2",
        params![codigo_hash, agora],
    )?;
    if n == 0 {
        return Ok(false);
    }
    tx.execute(
        "INSERT INTO aparelhos_pareados (id, nome, chave_hash, criado_em) VALUES (?1, ?2, ?3, ?4)",
        params![aparelho_id, nome, chave_hash, agora],
    )?;
    tx.commit()?;
    Ok(true)
}

/// Os aparelhos, os mais novos primeiro (revogados incluídos).
///
/// # Errors
/// Falha do SQLite.
pub fn listar_aparelhos(conn: &Connection) -> Resultado<Vec<Aparelho>> {
    let mut st = conn.prepare(
        "SELECT id, nome, criado_em, revogado_em FROM aparelhos_pareados
         ORDER BY criado_em DESC, id",
    )?;
    let linhas = st
        .query_map([], |l| {
            Ok(Aparelho {
                id: l.get(0)?,
                nome: l.get(1)?,
                criado_em: l.get(2)?,
                revogado_em: l.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(linhas)
}

/// Revoga na hora. `false` se não existe ou já estava revogado.
///
/// # Errors
/// Falha do SQLite.
pub fn revogar_aparelho(conn: &Connection, id: &str, agora: i64) -> Resultado<bool> {
    Ok(conn.execute(
        "UPDATE aparelhos_pareados SET revogado_em = ?2 WHERE id = ?1 AND revogado_em IS NULL",
        params![id, agora],
    )? > 0)
}

/// O aparelho dono da chave (pelo SHA-256), se não foi revogado.
///
/// # Errors
/// Falha do SQLite.
pub fn aparelho_por_chave(conn: &Connection, chave_hash: &[u8]) -> Resultado<Option<Aparelho>> {
    Ok(conn
        .query_row(
            "SELECT id, nome, criado_em, revogado_em FROM aparelhos_pareados
             WHERE chave_hash = ?1 AND revogado_em IS NULL",
            [chave_hash],
            |l| {
                Ok(Aparelho {
                    id: l.get(0)?,
                    nome: l.get(1)?,
                    criado_em: l.get(2)?,
                    revogado_em: l.get(3)?,
                })
            },
        )
        .optional()?)
}

/// O aparelho existe e não foi revogado? (O token de conteúdo morre com a revogação.)
///
/// # Errors
/// Falha do SQLite.
pub fn aparelho_ativo(conn: &Connection, id: &str) -> Resultado<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT nome FROM aparelhos_pareados WHERE id = ?1 AND revogado_em IS NULL",
            [id],
            |l| l.get(0),
        )
        .optional()?)
}

// -------------------------------------------------------------------------- Raízes Privadas

/// Uma Raiz Privada.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RaizPrivada {
    pub volume_id: i64,
    pub path_raw: Vec<u8>,
    pub path_display: String,
    pub marcada_em: i64,
}

fn sem_barra_final(caminho: &[u8]) -> &[u8] {
    let mut c = caminho;
    while c.len() > 1 && c.ends_with(b"/") {
        c = &c[..c.len() - 1];
    }
    c
}

/// Marca uma Raiz catalogada como privada. Idempotente.
///
/// # Errors
/// [`ErroAcesso::Invalido`] se o caminho não é uma Raiz catalogada; falha do SQLite.
pub fn marcar_raiz_privada(
    conn: &Connection,
    caminho: &[u8],
    agora: i64,
) -> Resultado<RaizPrivada> {
    let alvo = sem_barra_final(caminho);
    let raiz = raizes_catalogadas(conn)?
        .into_iter()
        .find(|r| sem_barra_final(&r.path_raw) == alvo)
        .ok_or_else(|| {
            ErroAcesso::Invalido(format!(
                "{} não é uma Raiz catalogada (veja `dag raizes` ou varra a pasta antes)",
                crate::inventario::exibir(alvo)
            ))
        })?;
    let display = crate::inventario::exibir(&raiz.path_raw);
    conn.execute(
        "INSERT INTO raizes_privadas (volume_id, path_raw, path_display, marcada_em)
         VALUES (?1, ?2, ?3, ?4) ON CONFLICT(volume_id, path_raw) DO NOTHING",
        params![raiz.volume_id, raiz.path_raw, display, agora],
    )?;
    Ok(RaizPrivada {
        volume_id: raiz.volume_id,
        path_raw: raiz.path_raw,
        path_display: display,
        marcada_em: agora,
    })
}

/// Tira a marca. `false` se a Raiz não estava marcada.
///
/// # Errors
/// Falha do SQLite.
pub fn desmarcar_raiz_privada(conn: &Connection, caminho: &[u8]) -> Resultado<bool> {
    let alvo = sem_barra_final(caminho);
    let mut n = 0;
    for r in raizes_privadas(conn)? {
        if sem_barra_final(&r.path_raw) == alvo {
            n += conn.execute(
                "DELETE FROM raizes_privadas WHERE volume_id = ?1 AND path_raw = ?2",
                params![r.volume_id, r.path_raw],
            )?;
        }
    }
    Ok(n > 0)
}

/// As Raízes Privadas.
///
/// # Errors
/// Falha do SQLite.
pub fn raizes_privadas(conn: &Connection) -> Resultado<Vec<RaizPrivada>> {
    let mut st = conn.prepare(
        "SELECT volume_id, path_raw, path_display, marcada_em FROM raizes_privadas
         ORDER BY path_raw",
    )?;
    let linhas = st
        .query_map([], |l| {
            Ok(RaizPrivada {
                volume_id: l.get(0)?,
                path_raw: l.get(1)?,
                path_display: l.get(2)?,
                marcada_em: l.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(linhas)
}

/// O caminho está numa Raiz Privada (ela mesma ou qualquer coisa abaixo)? Vale por prefixo de
/// caminho, sem olhar o volume: um caminho absoluto é de um só ponto de montagem.
///
/// # Errors
/// Falha do SQLite.
pub fn caminho_privado(conn: &Connection, caminho: &[u8]) -> Resultado<bool> {
    Ok(raizes_privadas(conn)?
        .iter()
        .any(|r| dentro_da_raiz(&r.path_raw, caminho)))
}

/// `caminho` é a Raiz ou está abaixo dela.
#[must_use]
pub fn dentro_da_raiz(raiz: &[u8], caminho: &[u8]) -> bool {
    let raiz = sem_barra_final(raiz);
    if raiz == b"/" {
        return caminho.starts_with(b"/");
    }
    caminho == raiz || (caminho.starts_with(raiz) && caminho.get(raiz.len()) == Some(&b'/'))
}

/// `(exato, início, fim)` de uma Raiz Privada (veja [`faixas_privadas`]).
pub type FaixaPrivada = (Vec<u8>, Vec<u8>, Vec<u8>);

/// Faixas de `path_raw` das Raízes Privadas para filtrar em SQL: `(exato, inicio, fim)`, onde
/// um caminho está na Raiz se `= exato` ou `>= inicio AND < fim` (`raiz + "/"` até `raiz + "0"`,
/// os caracteres que vêm logo depois de `/`).
///
/// # Errors
/// Falha do SQLite.
pub fn faixas_privadas(conn: &Connection) -> Resultado<Vec<FaixaPrivada>> {
    Ok(raizes_privadas(conn)?
        .into_iter()
        .map(|r| {
            let raiz = sem_barra_final(&r.path_raw).to_vec();
            let base = if raiz == b"/" {
                Vec::new()
            } else {
                raiz.clone()
            };
            let mut ini = base.clone();
            ini.push(b'/');
            let mut fim = base;
            fim.push(b'0');
            (raiz, ini, fim)
        })
        .collect())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod testes {
    use super::*;

    #[test]
    fn prefixo_de_raiz() {
        assert!(dentro_da_raiz(b"/mnt/a", b"/mnt/a"));
        assert!(dentro_da_raiz(b"/mnt/a/", b"/mnt/a/x/y"));
        assert!(!dentro_da_raiz(b"/mnt/a", b"/mnt/ab/x"));
        assert!(!dentro_da_raiz(b"/mnt/a", b"/mnt"));
        assert!(dentro_da_raiz(b"/", b"/qualquer"));
    }

    #[test]
    fn codigo_uso_unico_e_validade() {
        let c = crate::Catalogo::em_memoria().unwrap();
        let conn = c.armazem().conexao();
        let h = [7u8; 32];
        let exp = criar_codigo(conn, &h, 1000).unwrap();
        assert_eq!(exp, 1000 + VALIDADE_CODIGO_S);
        assert!(!parear(conn, &[8u8; 32], "ap_1", "x", &[1u8; 32], 1001).unwrap());
        assert!(parear(conn, &h, "ap_1", "Tablet", &[1u8; 32], 1001).unwrap());
        // Segundo uso do mesmo código falha.
        assert!(!parear(conn, &h, "ap_2", "Outro", &[2u8; 32], 1002).unwrap());
        // Vencido não vale.
        criar_codigo(conn, &[9u8; 32], 2000).unwrap();
        assert!(
            !parear(
                conn,
                &[9u8; 32],
                "ap_3",
                "x",
                &[3u8; 32],
                2000 + VALIDADE_CODIGO_S
            )
            .unwrap()
        );
        let ap = aparelho_por_chave(conn, &[1u8; 32]).unwrap().unwrap();
        assert_eq!((ap.id.as_str(), ap.nome.as_str()), ("ap_1", "Tablet"));
        assert!(revogar_aparelho(conn, "ap_1", 3000).unwrap());
        assert!(!revogar_aparelho(conn, "ap_1", 3001).unwrap());
        assert!(aparelho_por_chave(conn, &[1u8; 32]).unwrap().is_none());
        assert!(aparelho_ativo(conn, "ap_1").unwrap().is_none());
        assert_eq!(listar_aparelhos(conn).unwrap().len(), 1);
    }
}
