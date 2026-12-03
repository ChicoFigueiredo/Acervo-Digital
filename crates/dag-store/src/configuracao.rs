//! Configurações do usuário persistidas no Catálogo (tabela `configuracoes`, chave/valor).

use dag_core::{
    Chave, ConfigAutopausa, ConfigAutopausaTermica, EstadoChave, OpcoesHash, StatusChave,
};
use rusqlite::{Connection, OptionalExtension, params};

use crate::Resultado;

const CHAVE_THREADS: &str = "hash.threads_por_disco";
const CHAVE_DISCOS: &str = "hash.max_discos";
const CHAVE_CHAVES: &str = "controle.chaves";
const CHAVE_AUTOPAUSA: &str = "controle.autopausa";
const CHAVE_AUTOPAUSA_TERMICA: &str = "controle.autopausa_termica";
const CHAVE_SCAN_CONCORRENCIA: &str = "scan.concorrencia";

/// Valor de uma chave, se existir.
///
/// # Errors
/// Falha do SQLite.
pub fn ler(conn: &Connection, chave: &str) -> Resultado<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT valor FROM configuracoes WHERE chave = ?1",
            [chave],
            |l| l.get(0),
        )
        .optional()?)
}

/// Grava (ou troca) o valor de uma chave.
///
/// # Errors
/// Falha do SQLite.
pub fn gravar(conn: &Connection, chave: &str, valor: &str) -> Resultado<()> {
    conn.execute(
        "INSERT INTO configuracoes (chave, valor) VALUES (?1, ?2)
         ON CONFLICT(chave) DO UPDATE SET valor = ?2",
        params![chave, valor],
    )?;
    Ok(())
}

/// Apaga uma chave. Devolve se ela existia.
///
/// # Errors
/// Falha do SQLite.
pub fn apagar(conn: &Connection, chave: &str) -> Resultado<bool> {
    Ok(conn.execute("DELETE FROM configuracoes WHERE chave = ?1", [chave])? > 0)
}

fn ler_u32(conn: &Connection, chave: &str) -> Resultado<Option<u32>> {
    Ok(ler(conn, chave)?.and_then(|v| v.trim().parse().ok()))
}

/// Paralelismo do Hash Completo persistido (campos ausentes ou ilegíveis = `None`).
///
/// # Errors
/// Falha do SQLite.
pub fn ler_hash(conn: &Connection) -> Resultado<OpcoesHash> {
    Ok(OpcoesHash {
        threads_por_disco: ler_u32(conn, CHAVE_THREADS)?,
        max_discos: ler_u32(conn, CHAVE_DISCOS)?,
    })
}

/// Grava os campos definidos de `o` (os `None` ficam como estavam). O chamador valida antes.
///
/// # Errors
/// Falha do SQLite.
pub fn gravar_hash(conn: &Connection, o: &OpcoesHash) -> Resultado<()> {
    if let Some(t) = o.threads_por_disco {
        gravar(conn, CHAVE_THREADS, &t.to_string())?;
    }
    if let Some(d) = o.max_discos {
        gravar(conn, CHAVE_DISCOS, &d.to_string())?;
    }
    Ok(())
}

/// Threads de leitura de diretórios da varredura (`scan.concorrencia`); `None` = padrão.
///
/// # Errors
/// Falha do SQLite.
pub fn ler_scan_concorrencia(conn: &Connection) -> Resultado<Option<u32>> {
    ler_u32(conn, CHAVE_SCAN_CONCORRENCIA)
}

/// Grava `scan.concorrencia`. O chamador valida antes.
///
/// # Errors
/// Falha do SQLite.
pub fn gravar_scan_concorrencia(conn: &Connection, n: u32) -> Resultado<()> {
    gravar(conn, CHAVE_SCAN_CONCORRENCIA, &n.to_string())
}

/// Estado das três Chaves (ADR 0009). Chave ausente ou ilegível = `Rodando`; a lista volta
/// sempre completa e na ordem de [`Chave::TODAS`].
///
/// # Errors
/// Falha do SQLite.
pub fn ler_chaves(conn: &Connection) -> Resultado<Vec<StatusChave>> {
    let gravadas: Vec<StatusChave> = ler(conn, CHAVE_CHAVES)?
        .and_then(|j| serde_json::from_str(&j).ok())
        .unwrap_or_default();
    Ok(Chave::TODAS
        .into_iter()
        .map(|chave| {
            let estado = gravadas
                .iter()
                .find(|s| s.chave == chave)
                .map_or(EstadoChave::Rodando, |s| s.estado.clone());
            StatusChave { chave, estado }
        })
        .collect())
}

/// Grava o estado das Chaves (JSON em `controle.chaves`).
///
/// # Errors
/// Falha do SQLite.
pub fn gravar_chaves(conn: &Connection, chaves: &[StatusChave]) -> Resultado<()> {
    let json = serde_json::to_string(chaves).unwrap_or_else(|_| "[]".into());
    gravar(conn, CHAVE_CHAVES, &json)
}

/// Limites da Regra de Autopausa da IA (JSON em `controle.autopausa`). Ausente, ilegível ou
/// inválido: os padrões.
///
/// # Errors
/// Falha do SQLite.
pub fn ler_autopausa(conn: &Connection) -> Resultado<ConfigAutopausa> {
    Ok(ler(conn, CHAVE_AUTOPAUSA)?
        .and_then(|j| serde_json::from_str::<ConfigAutopausa>(&j).ok())
        .filter(|c| c.validar().is_ok())
        .unwrap_or_default())
}

/// Grava os limites da Regra de Autopausa.
///
/// # Errors
/// Falha do SQLite.
pub fn gravar_autopausa(conn: &Connection, cfg: &ConfigAutopausa) -> Resultado<()> {
    let json = serde_json::to_string(cfg).unwrap_or_else(|_| "{}".into());
    gravar(conn, CHAVE_AUTOPAUSA, &json)
}

/// Limites da Autopausa Térmica (JSON em `controle.autopausa_termica`). Ausente, ilegível ou
/// inválido: os padrões.
///
/// # Errors
/// Falha do SQLite.
pub fn ler_autopausa_termica(conn: &Connection) -> Resultado<ConfigAutopausaTermica> {
    Ok(ler(conn, CHAVE_AUTOPAUSA_TERMICA)?
        .and_then(|j| serde_json::from_str::<ConfigAutopausaTermica>(&j).ok())
        .filter(|c| c.validar().is_ok())
        .unwrap_or_default())
}

/// Grava os limites da Autopausa Térmica.
///
/// # Errors
/// Falha do SQLite.
pub fn gravar_autopausa_termica(conn: &Connection, cfg: &ConfigAutopausaTermica) -> Resultado<()> {
    let json = serde_json::to_string(cfg).unwrap_or_else(|_| "{}".into());
    gravar(conn, CHAVE_AUTOPAUSA_TERMICA, &json)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn conn() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE configuracoes (chave TEXT PRIMARY KEY, valor TEXT NOT NULL)")
            .unwrap();
        c
    }

    #[test]
    fn chaves_padrao_e_ida_e_volta() {
        let c = conn();
        let l = ler_chaves(&c).unwrap();
        assert_eq!(l.len(), 3);
        assert!(l.iter().all(|s| s.estado.rodando()));
        let novo = vec![
            StatusChave {
                chave: Chave::Ia,
                estado: EstadoChave::Autopausa {
                    motivo: "lenta".into(),
                },
            },
            StatusChave {
                chave: Chave::Varredura,
                estado: EstadoChave::PausadaPeloUsuario,
            },
        ];
        gravar_chaves(&c, &novo).unwrap();
        let l = ler_chaves(&c).unwrap();
        assert_eq!(l[0].estado, EstadoChave::PausadaPeloUsuario);
        assert!(l[1].estado.rodando());
        assert_eq!(l[2].estado.motivo(), Some("lenta"));
    }

    #[test]
    fn autopausa_termica_padrao_e_ida_e_volta() {
        let c = conn();
        assert_eq!(
            ler_autopausa_termica(&c).unwrap(),
            ConfigAutopausaTermica::default()
        );
        let nova = ConfigAutopausaTermica {
            limite_cpu_c: 88,
            janela_media_s: 300,
            descanso_entre_lotes_ms: 0,
            ..ConfigAutopausaTermica::default()
        };
        gravar_autopausa_termica(&c, &nova).unwrap();
        assert_eq!(ler_autopausa_termica(&c).unwrap(), nova);
        // JSON gravado antes da janela da média: carrega com a janela padrão e mantém os limites.
        gravar(
            &c,
            CHAVE_AUTOPAUSA_TERMICA,
            r#"{"ativa":true,"limite_cpu_c":80,"limite_gpu_c":80,"retomar_abaixo_c":70,"estabilidade_s":120,"incluir_varredura":true,"descanso_entre_lotes_ms":2000}"#,
        )
        .unwrap();
        let antiga = ler_autopausa_termica(&c).unwrap();
        assert_eq!(
            (
                antiga.limite_cpu_c,
                antiga.limite_gpu_c,
                antiga.janela_media_s
            ),
            (80, 80, 120)
        );
        gravar(&c, CHAVE_AUTOPAUSA_TERMICA, "lixo").unwrap();
        assert_eq!(
            ler_autopausa_termica(&c).unwrap(),
            ConfigAutopausaTermica::default()
        );
    }

    #[test]
    fn autopausa_padrao_e_ida_e_volta() {
        let c = conn();
        assert_eq!(ler_autopausa(&c).unwrap(), ConfigAutopausa::default());
        let nova = ConfigAutopausa {
            janela_min: 3,
            ativa: false,
            ..ConfigAutopausa::default()
        };
        gravar_autopausa(&c, &nova).unwrap();
        assert_eq!(ler_autopausa(&c).unwrap(), nova);
        gravar(&c, CHAVE_AUTOPAUSA, "lixo").unwrap();
        assert_eq!(ler_autopausa(&c).unwrap(), ConfigAutopausa::default());
    }
}
