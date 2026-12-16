//! Espera por lock do Catálogo (ADR 0009, incremento 4: faixas concorrentes).
//!
//! Com várias conexões gravando no mesmo arquivo (WAL, um escritor por vez), `SQLITE_BUSY` é
//! **transitório**: outra faixa está gravando. Duas ferramentas:
//!
//! * [`paciencia_ilimitada`]: troca o `busy_timeout` da conexão por um *busy handler* que espera
//!   com recuo enquanto o trabalho não for cancelado. Cobre toda instrução e todo
//!   `BEGIN IMMEDIATE` da conexão, inclusive os pontos que não conhecemos, e avisa uma vez por
//!   espera longa.
//! * [`com_retentativa`]: repete uma unidade de trabalho **idempotente** (uma transação inteira,
//!   que o `ROLLBACK` já desfez) quando ela falha com BUSY/LOCKED. É o que cobre
//!   `SQLITE_BUSY_SNAPSHOT` (leitura que virou escrita depois que outra conexão confirmou), para a
//!   qual o busy handler nunca é chamado.

use std::time::{Duration, Instant};

use rusqlite::{Connection, ErrorCode};

/// Erros que passam sozinhos: outra conexão segurava o lock.
pub trait Transitorio {
    /// O erro é `SQLITE_BUSY`/`SQLITE_LOCKED` (inclusive `BUSY_SNAPSHOT`)?
    fn transitorio(&self) -> bool;
}

impl Transitorio for rusqlite::Error {
    fn transitorio(&self) -> bool {
        matches!(
            self,
            Self::SqliteFailure(e, _)
                if matches!(e.code, ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
        )
    }
}

impl Transitorio for crate::Erro {
    fn transitorio(&self) -> bool {
        matches!(self, Self::Sqlite(e) if e.transitorio())
    }
}

/// Recuo da `n`-ésima espera (0, 1, 2...): 1 ms dobrando até o teto de 100 ms. O teto baixo
/// mantém uma conexão que espera pronta para pegar o lock entre dois lotes de quem grava.
#[must_use]
pub fn recuo(n: u32) -> Duration {
    Duration::from_millis((1_u64 << n.min(7)).min(100))
}

/// Tentativa a partir da qual a espera já passou de ~10 s (1+2+...+64 ms, depois 100 ms cada).
const TENTATIVA_DO_AVISO: i32 = 108;

/// Depois de cancelado, o trabalho ainda espera o lock por até este tempo: o cancelamento grava
/// o que já foi lido (varredura) ou devolve o job à fila (curadoria), e essas escritas finais
/// precisam do lock como as demais.
pub const GRACA_APOS_CANCELAR: Duration = Duration::from_secs(30);

/// Troca a espera por lock de `conn` por uma que **não desiste** enquanto `cancelado()` for
/// falso (e, cancelado, por mais `graca`). `rotulo` identifica a faixa no aviso (uma linha por
/// espera longa, em `stderr`).
///
/// # Errors
/// Falha do SQLite ao instalar o handler.
pub fn paciencia_ilimitada(
    conn: &mut Connection,
    rotulo: &'static str,
    graca: Duration,
    cancelado: impl Fn() -> bool + Send + 'static,
) -> rusqlite::Result<()> {
    let mut inicio = Instant::now();
    conn.busy_handler(Some(move |tentativa: i32| {
        if tentativa == 0 {
            inicio = Instant::now();
        }
        if cancelado() && inicio.elapsed() >= graca {
            return false;
        }
        if tentativa == TENTATIVA_DO_AVISO {
            eprintln!(
                "catálogo: faixa {rotulo} aguarda há mais de 10 s outra conexão gravando; seguirá quando liberar"
            );
        }
        std::thread::sleep(recuo(u32::try_from(tentativa).unwrap_or(0)));
        true
    }))
}

/// Roda `op` e a repete, com recuo, enquanto falhar com erro [`Transitorio`] e o trabalho não
/// tiver sido cancelado há `graca` ou mais. Avisa uma vez (por chamada) quando a espera passa de
/// ~10 s. Qualquer outro erro, ou o cancelamento vencido, devolve o erro da última tentativa.
///
/// `op` precisa ser idempotente: típico é uma transação inteira (`BEGIN IMMEDIATE`...`COMMIT`),
/// que o `ROLLBACK` desfaz por completo antes da repetição.
///
/// # Errors
/// O erro de `op` quando não é transitório ou quando `cancelado()` venceu a `graca`.
pub fn com_retentativa<T, E: Transitorio>(
    rotulo: &str,
    graca: Duration,
    cancelado: &dyn Fn() -> bool,
    mut op: impl FnMut() -> Result<T, E>,
) -> Result<T, E> {
    let inicio = Instant::now();
    let mut n = 0_u32;
    let mut avisou = false;
    loop {
        match op() {
            Err(e) if e.transitorio() && !(cancelado() && inicio.elapsed() >= graca) => {
                if !avisou && inicio.elapsed() >= Duration::from_secs(10) {
                    avisou = true;
                    eprintln!(
                        "catálogo: {rotulo} aguarda há mais de 10 s outra conexão gravando; tentando de novo"
                    );
                }
                std::thread::sleep(recuo(n));
                n = n.saturating_add(1);
            }
            r => return r,
        }
    }
}

/// [`com_retentativa`] sem cancelamento externo: desiste depois de `limite`.
///
/// # Errors
/// O erro de `op` quando não é transitório ou quando o `limite` passou.
pub fn com_retentativa_ate<T, E: Transitorio>(
    rotulo: &str,
    limite: Duration,
    op: impl FnMut() -> Result<T, E>,
) -> Result<T, E> {
    let prazo = Instant::now() + limite;
    com_retentativa(rotulo, Duration::ZERO, &|| Instant::now() >= prazo, op)
}

/// Abre uma transação `BEGIN IMMEDIATE` sobre `conn` (sem exigir `&mut`), repetindo o `BEGIN`
/// enquanto outra conexão segurar o lock. Pegar o lock de escrita já no início, em vez de na
/// primeira escrita, evita `SQLITE_BUSY_SNAPSHOT`: uma transação adiada que leu e depois escreve
/// falha na hora, sem passar pelo busy handler, se outra conexão confirmou entre as duas.
///
/// # Errors
/// Falha do SQLite que não seja BUSY/LOCKED, ou o cancelamento enquanto esperava.
pub fn iniciar_imediata<'c>(
    conn: &'c Connection,
    cancelado: &dyn Fn() -> bool,
) -> rusqlite::Result<rusqlite::Transaction<'c>> {
    com_retentativa(
        "transação do Catálogo",
        GRACA_APOS_CANCELAR,
        cancelado,
        || rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate),
    )
}
