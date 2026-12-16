//! Cifra dos cookies. O agente liga isto ao Cofre de Senhas (`dag-agent/src/cofre.rs`, chave no
//! keyring do sistema, XChaCha20-Poly1305); este crate não conhece a chave.

/// Cifra e decifra textos curtos. Implementado pelo Cofre do agente.
pub trait Cifrador: Send + Sync {
    /// O Cofre está utilizável (keyring destrancado)?
    fn disponivel(&self) -> bool;
    fn cifrar(&self, texto: &str) -> Option<Vec<u8>>;
    fn decifrar(&self, blob: &[u8]) -> Option<String>;
}
