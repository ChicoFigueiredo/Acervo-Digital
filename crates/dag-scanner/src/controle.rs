//! Controle atômico de pausa/cancelamento, compartilhável entre threads.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

const EXECUTANDO: u8 = 0;
const PAUSADO: u8 = 1;
const CANCELADO: u8 = 2;
/// Cancelado porque o programa vai encerrar (não foi decisão do usuário): o trabalho fica
/// `interrompida` e a retomada automática o continua na próxima abertura.
const ENCERRANDO: u8 = 3;

/// Estado pedido ao scan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EstadoControle {
    Executando,
    Pausado,
    Cancelado,
}

/// Alça de controle. Clone e passe para outra thread; `executar`/`retomar` nunca a reiniciam
/// (um cancelamento pedido antes do início vale). Para retomar depois de cancelar, use um
/// controle novo (ou [`reiniciar`](Self::reiniciar)).
#[derive(Debug, Clone, Default)]
pub struct ControleScan(Arc<AtomicU8>, Option<Arc<AtomicBool>>);

impl ControleScan {
    /// Alça que compartilha o mesmo estado, mas que também vale como `Pausado` enquanto a
    /// `porteira` estiver ligada (Chave Varredura pausada, ADR 0009). Não cancela nada: ao
    /// desligar a porteira o trabalho segue de onde parou.
    #[must_use]
    pub fn com_porteira(&self, porteira: Arc<AtomicBool>) -> Self {
        Self(Arc::clone(&self.0), Some(porteira))
    }

    #[must_use]
    pub fn novo() -> Self {
        Self::default()
    }

    /// Pausa: o scan termina os diretórios em andamento, grava o lote e espera.
    pub fn pausar(&self) {
        let _ = self
            .0
            .compare_exchange(EXECUTANDO, PAUSADO, Ordering::SeqCst, Ordering::SeqCst);
    }

    /// Continua depois de pausar (não desfaz cancelamento).
    pub fn continuar(&self) {
        let _ = self
            .0
            .compare_exchange(PAUSADO, EXECUTANDO, Ordering::SeqCst, Ordering::SeqCst);
    }

    /// Cancela: o scan para depois de gravar o que já leu; a fila persiste e pode ser retomada.
    pub fn cancelar(&self) {
        // Nunca rebaixa um encerramento para cancelamento do usuário.
        self.0.fetch_max(CANCELADO, Ordering::SeqCst);
    }

    /// Cancela porque o programa vai encerrar: igual a [`cancelar`](Self::cancelar), mas a
    /// execução fica `interrompida` (retomável sozinha), não `cancelada`.
    pub fn encerrar(&self) {
        self.0.store(ENCERRANDO, Ordering::SeqCst);
    }

    /// O cancelamento pedido é o de encerramento do programa?
    #[must_use]
    pub fn encerrando(&self) -> bool {
        self.0.load(Ordering::SeqCst) == ENCERRANDO
    }

    /// Volta para `Executando`, inclusive depois de cancelar.
    pub fn reiniciar(&self) {
        self.0.store(EXECUTANDO, Ordering::SeqCst);
    }

    #[must_use]
    pub fn estado(&self) -> EstadoControle {
        match self.0.load(Ordering::SeqCst) {
            EXECUTANDO if self.1.as_ref().is_some_and(|p| p.load(Ordering::SeqCst)) => {
                EstadoControle::Pausado
            }
            EXECUTANDO => EstadoControle::Executando,
            PAUSADO => EstadoControle::Pausado,
            _ => EstadoControle::Cancelado,
        }
    }

    #[must_use]
    pub fn cancelado(&self) -> bool {
        self.estado() == EstadoControle::Cancelado
    }
}
