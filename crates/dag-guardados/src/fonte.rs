//! Caixa de entrada dos envios (a do Gateway do Chico Hub está sendo desenhada; aqui só o
//! contrato e uma fonte em memória para teste e CLI).

use crate::erro::Resultado;

/// Um link compartilhado, como chegou.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Envio {
    /// Identificador na caixa de entrada (para confirmar o recebimento).
    pub id: String,
    pub url: String,
    pub texto: String,
    pub tags: Vec<String>,
}

/// De onde vêm os envios. `proximos` não consome: só `confirmar` tira o envio da caixa, e só
/// depois que o Guardado foi gravado no Catálogo (nada se perde se o agente cair no meio).
pub trait FonteDeEnvios {
    /// Até `max` envios ainda não confirmados.
    ///
    /// # Errors
    /// Falha ao falar com a caixa de entrada.
    fn proximos(&mut self, max: usize) -> Resultado<Vec<Envio>>;

    /// Confirma o recebimento dos envios com estes ids.
    ///
    /// # Errors
    /// Falha ao falar com a caixa de entrada.
    fn confirmar(&mut self, ids: &[String]) -> Resultado<()>;
}

/// Fonte de teste: uma fila em memória.
#[derive(Debug, Default)]
pub struct FonteEmMemoria {
    pendentes: Vec<Envio>,
    confirmados: Vec<String>,
}

impl FonteEmMemoria {
    #[must_use]
    pub fn novo(envios: Vec<Envio>) -> Self {
        Self {
            pendentes: envios,
            confirmados: Vec::new(),
        }
    }

    #[must_use]
    pub fn confirmados(&self) -> &[String] {
        &self.confirmados
    }

    #[must_use]
    pub fn restantes(&self) -> usize {
        self.pendentes.len()
    }
}

impl FonteDeEnvios for FonteEmMemoria {
    fn proximos(&mut self, max: usize) -> Resultado<Vec<Envio>> {
        Ok(self.pendentes.iter().take(max).cloned().collect())
    }

    fn confirmar(&mut self, ids: &[String]) -> Resultado<()> {
        self.pendentes.retain(|e| !ids.contains(&e.id));
        self.confirmados.extend(ids.iter().cloned());
        Ok(())
    }
}
