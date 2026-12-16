//! 429 do Gateway (ADR 0013 do Hub): o DAG para no primeiro 429 e não manda nada até passar o
//! `Retry-After`. Arquivo próprio porque a pausa vale para o processo inteiro.
#![allow(clippy::unwrap_used)]

mod comum;

use std::time::Duration;

use comum::{Falso, RelogioFalso};
use dag_hub::{Alerta, ClienteHub, ConfigHub, Credencial, ErroHub, Severidade};

fn cliente(falso: &Falso) -> ClienteHub {
    ClienteHub::com_relogio(
        &ConfigHub {
            url: falso.url.clone(),
            plugin_id: "br.chico.dag".into(),
            client_id: Falso::CLIENT_ID.into(),
        },
        Credencial::nova(Falso::SEGREDO),
        RelogioFalso::novo().relogio(),
        Duration::from_secs(5),
    )
    .unwrap()
}

#[test]
fn primeiro_429_pausa_todos_os_pedidos_pelo_retry_after() {
    let falso = Falso::iniciar();
    let c = cliente(&falso);
    let alerta = |k: &str| Alerta::novo(k, Severidade::Importante, "t", "m").unwrap();
    c.publicar_alerta(&alerta("a.1").evento()).unwrap();

    {
        let mut e = falso.est();
        e.retry_after = Some(1);
        e.falhar_proximas.push_back(429);
    }
    let antes = falso.contar("POST", "/v1/plugins/br.chico.dag/alerts");
    assert!(matches!(
        c.publicar_alerta(&alerta("a.2").evento()),
        Err(ErroHub::Limite { segundos: 1 })
    ));
    // Durante a pausa nada sai, nem para outro caminho.
    assert!(matches!(
        c.publicar_alerta(&alerta("a.3").evento()),
        Err(ErroHub::Limite { .. })
    ));
    assert!(matches!(
        c.publicar_tags(&["x".into()]),
        Err(ErroHub::Limite { .. })
    ));
    assert_eq!(
        falso.contar("POST", "/v1/plugins/br.chico.dag/alerts"),
        antes + 1
    );

    std::thread::sleep(Duration::from_millis(1100));
    c.publicar_alerta(&alerta("a.2").evento()).unwrap();
}
