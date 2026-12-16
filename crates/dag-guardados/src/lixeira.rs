//! Porta para a Lixeira do Volume (ADR 0005). Quem implementa é o agente, com o mesmo `rename`
//! sem sobrescrever dos arquivos catalogados (`dag-agent/src/lixeira/fs.rs`); este crate nunca
//! move nem apaga arquivo por conta própria.

use std::path::{Path, PathBuf};

/// Move um arquivo para a `DAG-Lixeira` do Volume dele. Nunca apaga.
pub trait Lixeira: Send + Sync {
    /// Devolve o caminho final dentro da Lixeira.
    ///
    /// # Errors
    /// Texto do motivo; nada foi alterado quando falha antes do `rename`.
    fn mover(&self, arquivo: &Path) -> Result<PathBuf, String>;
}
