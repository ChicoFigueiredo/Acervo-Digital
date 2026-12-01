//! Alertas dos Guardados: falha de login de uma plataforma (cookie ausente, inválido ou vencido).
//!
//! Os Guardados registram a falha no Catálogo (`guardados_alertas`, um aberto por plataforma e
//! causa; fecha quando o cookie é renovado ou um download dessa plataforma dá certo). Este módulo
//! só traduz: cada registro vira um [`Alerta`] com `eventId` estável, e quem chama publica com
//! [`publicar_alerta`](crate::publicar_alerta) e resolve com [`resolver_alerta`](crate::resolver_alerta).

use std::collections::BTreeSet;

use dag_core::{AlertaGuardados, CausaFalha};

use crate::alertas::{Alerta, Severidade};
use crate::erro::Resultado;

/// Prefixo dos `eventId` dos Alertas de cookie.
pub const PREFIXO_COOKIE: &str = "dag.guardados.cookie.";

/// `eventId` da ocorrência: `dag.guardados.cookie.<plataforma>.<id do registro>`. O id é o do
/// registro no Catálogo: estável enquanto o alerta está aberto e **novo** a cada recorrência
/// (o Gateway não reabre um `eventId` já resolvido).
#[must_use]
pub fn chave_cookie(a: &AlertaGuardados) -> String {
    let plataforma: String = a
        .plataforma
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    format!("{PREFIXO_COOKIE}{plataforma}.{}", a.id)
}

/// O Alerta do Hub para um registro aberto de login (outras causas não alertam: rede e vídeo
/// indisponível se resolvem sozinhos ou não pedem ação).
///
/// # Errors
/// Chave inválida para o Gateway (não acontece com plataformas de texto normal).
pub fn alerta_de_cookie(a: &AlertaGuardados) -> Resultado<Option<Alerta>> {
    if a.causa != CausaFalha::Login {
        return Ok(None);
    }
    let titulo = format!("Cookie de {} vencido", a.plataforma);
    Alerta::novo(
        chave_cookie(a),
        Severidade::Importante,
        &titulo,
        &a.mensagem,
    )
    .map(Some)
}

/// Chaves que devem estar abertas no Hub, dado o que os Guardados têm aberto.
#[must_use]
pub fn chaves_abertas(abertos: &[AlertaGuardados]) -> BTreeSet<String> {
    abertos
        .iter()
        .filter(|a| a.causa == CausaFalha::Login)
        .map(chave_cookie)
        .collect()
}

#[cfg(test)]
mod testes {
    use super::*;

    fn alerta(id: i64, plataforma: &str, causa: CausaFalha) -> AlertaGuardados {
        AlertaGuardados {
            id,
            plataforma: plataforma.into(),
            causa,
            mensagem: "Cookies de instagram ausentes".into(),
            guardado_id: Some(1),
            criado_em: 1,
        }
    }

    #[test]
    fn chave_e_estavel_por_plataforma_e_ocorrencia() {
        let a = alerta(7, "instagram", CausaFalha::Login);
        assert_eq!(chave_cookie(&a), "dag.guardados.cookie.instagram.7");
        assert_eq!(chave_cookie(&a), chave_cookie(&a.clone()));
        assert_ne!(
            chave_cookie(&a),
            chave_cookie(&alerta(9, "instagram", CausaFalha::Login)),
            "outra ocorrência, outro eventId"
        );
        assert!(
            chave_cookie(&alerta(1, "Face book/é", CausaFalha::Login)).starts_with(PREFIXO_COOKIE)
        );
    }

    #[test]
    fn so_login_alerta() {
        assert!(
            alerta_de_cookie(&alerta(1, "instagram", CausaFalha::Rede))
                .unwrap()
                .is_none()
        );
        let al = alerta_de_cookie(&alerta(1, "instagram", CausaFalha::Login))
            .unwrap()
            .unwrap();
        assert_eq!(al.titulo, "Cookie de instagram vencido");
    }
}
