//! Ponto de entrada para outros módulos do agente publicarem Alertas sem conhecer o Hub:
//! `dag_hub::publicar_alerta(...)`. O agente registra o [`Hub`] ao subir.

use std::sync::{Arc, Mutex, PoisonError};

use crate::alertas::Alerta;
use crate::erro::Resultado;
use crate::hub::{Efeito, Hub};

static ATUAL: Mutex<Option<Arc<Hub>>> = Mutex::new(None);

/// Registra o Hub do processo (o agente chama ao subir).
pub fn registrar(hub: Arc<Hub>) {
    *ATUAL.lock().unwrap_or_else(PoisonError::into_inner) = Some(hub);
}

/// Remove o registro (ao encerrar o agente).
pub fn desregistrar() {
    *ATUAL.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// Remove o registro só se ainda for este Hub (outro pode tê-lo substituído).
pub fn desregistrar_se(hub: &Arc<Hub>) {
    let mut g = ATUAL.lock().unwrap_or_else(PoisonError::into_inner);
    if g.as_ref().is_some_and(|a| Arc::ptr_eq(a, hub)) {
        *g = None;
    }
}

fn atual() -> Option<Arc<Hub>> {
    ATUAL.lock().unwrap_or_else(PoisonError::into_inner).clone()
}

/// Mantém `alerta` aberto no Hub (idempotente por `alerta.chave`). Sem Hub registrado ou sem
/// configuração, não faz nada: [`Efeito::SemConfiguracao`].
///
/// Exemplo: os Guardados chamam com `chave = "dag.guardados.cookie.<site>.<dia>"` quando um
/// cookie vence e [`resolver_alerta`] quando o usuário o renova.
///
/// # Errors
/// Configuração ilegível ou cofre indisponível.
pub fn publicar_alerta(alerta: Alerta) -> Resultado<Efeito> {
    match atual() {
        Some(h) => h.publicar_alerta(alerta),
        None => Ok(Efeito::SemConfiguracao),
    }
}

/// Resolve o alerta de `chave` (a causa sumiu).
///
/// # Errors
/// Configuração ilegível ou cofre indisponível.
pub fn resolver_alerta(chave: &str) -> Resultado<Efeito> {
    match atual() {
        Some(h) => h.resolver_alerta(chave),
        None => Ok(Efeito::SemConfiguracao),
    }
}
