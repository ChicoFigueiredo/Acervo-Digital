//! Caixa de entrada dos envios: o contrato e uma fonte em memória para teste e CLI. A do Gateway do
//! Chico Hub vive em `dag-hub` (`FonteGateway`).

use crate::erro::Resultado;

/// Um link compartilhado, como chegou.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Envio {
    /// Identificador na caixa de entrada (para confirmar o recebimento).
    pub id: String,
    pub url: String,
    pub texto: String,
    pub tags: Vec<String>,
    /// Como o texto foi escrito (`typed`, `voice_service`, `voice_device`), se a caixa diz.
    pub origem_texto: Option<String>,
    /// Instante (segundos Unix) em que o usuário enviou o link, se a caixa diz.
    pub compartilhado_em: Option<i64>,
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

    /// Recusa o envio para sempre (link inválido): `motivo` aparece para o usuário. Por padrão
    /// confirma, para fontes que não distinguem.
    ///
    /// # Errors
    /// Falha ao falar com a caixa de entrada.
    fn rejeitar(&mut self, id: &str, _motivo: &str) -> Resultado<()> {
        self.confirmar(&[id.to_string()])
    }
}

/// Fonte de teste: uma fila em memória.
#[derive(Debug, Default)]
pub struct FonteEmMemoria {
    pendentes: Vec<Envio>,
    confirmados: Vec<String>,
    rejeitados: Vec<(String, String)>,
}

impl FonteEmMemoria {
    #[must_use]
    pub fn novo(envios: Vec<Envio>) -> Self {
        Self {
            pendentes: envios,
            confirmados: Vec::new(),
            rejeitados: Vec::new(),
        }
    }

    #[must_use]
    pub fn confirmados(&self) -> &[String] {
        &self.confirmados
    }

    /// Envios recusados, com o motivo.
    #[must_use]
    pub fn rejeitados(&self) -> &[(String, String)] {
        &self.rejeitados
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

    fn rejeitar(&mut self, id: &str, motivo: &str) -> Resultado<()> {
        self.pendentes.retain(|e| e.id != id);
        self.rejeitados.push((id.to_string(), motivo.to_string()));
        Ok(())
    }
}
