//! Token, renovação, 401 e publicação de Tela e Alertas contra o Gateway falso.
#![allow(clippy::unwrap_used)]

mod comum;

use std::time::Duration;

use comum::{CofreDeTeste, Falso, RelogioFalso};
use dag_hub::{Alerta, ClienteHub, ConfigHub, Credencial, ErroHub, Instantaneo, Severidade};
use serde_json::json;

fn config(url: &str) -> ConfigHub {
    ConfigHub {
        url: url.into(),
        plugin_id: "br.chico.dag".into(),
        client_id: Falso::CLIENT_ID.into(),
    }
}

fn cliente(falso: &Falso, rel: &RelogioFalso) -> ClienteHub {
    ClienteHub::com_relogio(
        &config(&falso.url),
        Credencial::nova(Falso::SEGREDO),
        rel.relogio(),
        Duration::from_secs(5),
    )
    .unwrap()
}

fn tela(versao: u64) -> serde_json::Value {
    dag_hub::tela::finalizar(
        dag_hub::montar_tela(&Instantaneo::default()),
        versao,
        1_796_000_000,
    )
}

fn alerta(chave: &str) -> Alerta {
    Alerta::novo(chave, Severidade::Importante, "Título", "Mensagem").unwrap()
}

#[test]
fn token_usa_basic_com_segredo_codificado_e_fica_em_cache() {
    let falso = Falso::iniciar();
    let rel = RelogioFalso::novo();
    let c = cliente(&falso, &rel);
    for v in 1..=3 {
        c.publicar_tela(&tela(v)).unwrap();
    }
    // Um único token para três publicações.
    assert_eq!(falso.contar("POST", "/v1/oauth/token"), 1);
    assert_eq!(falso.telas_publicadas(), 3);
    let e = falso.est();
    let req_token = &e.reqs[0];
    assert!(req_token.cab["authorization"].starts_with("Basic "));
    assert_eq!(
        req_token.cab["content-type"],
        "application/x-www-form-urlencoded"
    );
    assert!(req_token.corpo.contains("grant_type=client_credentials"));
    assert!(
        req_token
            .corpo
            .contains("scope=alerts.publish%20alerts.resolve%20screens.publish")
    );
    // O segredo nunca vai no corpo nem na URL; só no Basic.
    assert!(!req_token.corpo.contains("s3gr3do"));
    assert!(e.reqs[1].cab["authorization"].starts_with("Bearer tok-1"));
}

#[test]
fn token_renova_30s_antes_de_vencer() {
    let falso = Falso::iniciar();
    let rel = RelogioFalso::novo();
    let c = cliente(&falso, &rel);
    c.publicar_tela(&tela(1)).unwrap();
    // expires_in = 300: aos 269 s ainda vale; aos 271 s faltam menos de 30 s.
    rel.avancar(269);
    c.publicar_tela(&tela(2)).unwrap();
    assert_eq!(falso.contar("POST", "/v1/oauth/token"), 1);
    rel.avancar(2);
    c.publicar_tela(&tela(3)).unwrap();
    assert_eq!(falso.contar("POST", "/v1/oauth/token"), 2);
    assert_eq!(
        falso.est().reqs.last().unwrap().cab["authorization"],
        "Bearer tok-2"
    );
}

#[test]
fn em_401_invalida_o_token_e_repete_uma_vez() {
    let falso = Falso::iniciar();
    let rel = RelogioFalso::novo();
    let c = cliente(&falso, &rel);
    c.publicar_tela(&tela(1)).unwrap();
    // O Gateway esquece os tokens (segredo rotacionado, reinício).
    falso.est().tokens.clear();
    c.publicar_tela(&tela(2)).unwrap();
    assert_eq!(falso.contar("POST", "/v1/oauth/token"), 2);
    // 1 PUT bom + 1 PUT recusado (401) + 1 PUT repetido.
    assert_eq!(falso.telas_publicadas(), 3);
}

#[test]
fn erro_401_que_persiste_nao_entra_em_laco() {
    let falso = Falso::iniciar();
    let rel = RelogioFalso::novo();
    let c = cliente(&falso, &rel);
    c.publicar_tela(&tela(1)).unwrap();
    // O servidor passa a recusar qualquer token novo: esvazia a lista a cada chamada de token.
    falso.est().segredo = "outro".into();
    falso.est().tokens.clear();
    let e = c.publicar_tela(&tela(2)).unwrap_err();
    assert!(matches!(e, ErroHub::Credenciais), "{e}");
    // 1 PUT (401) + token recusado: nada além disso.
    assert_eq!(falso.telas_publicadas(), 2);
}

#[test]
fn credenciais_recusadas_nao_vazam_o_segredo() {
    let falso = Falso::iniciar();
    let rel = RelogioFalso::novo();
    let c = ClienteHub::com_relogio(
        &config(&falso.url),
        Credencial::nova("segredo-errado-xyz"),
        rel.relogio(),
        Duration::from_secs(5),
    )
    .unwrap();
    let e = c.publicar_tela(&tela(1)).unwrap_err();
    assert!(matches!(e, ErroHub::Credenciais));
    for texto in [format!("{e}"), format!("{e:?}"), format!("{c:?}")] {
        assert!(!texto.contains("segredo-errado-xyz"), "{texto}");
    }
}

#[test]
fn tela_so_vai_inteira_e_versao_antiga_e_reportada() {
    let falso = Falso::iniciar();
    let rel = RelogioFalso::novo();
    let c = cliente(&falso, &rel);
    c.publicar_tela(&tela(10)).unwrap();
    // Mesma versão, mesmo conteúdo: idempotente.
    c.publicar_tela(&tela(10)).unwrap();
    match c.publicar_tela(&tela(9)).unwrap_err() {
        ErroHub::VersaoAntiga { anterior } => assert_eq!(anterior, 10),
        e => panic!("{e}"),
    }
}

#[test]
fn tela_acima_de_256_kib_nao_sai() {
    let falso = Falso::iniciar();
    let rel = RelogioFalso::novo();
    let c = cliente(&falso, &rel);
    let mut t = tela(1);
    t["components"] = json!([{"type": "text", "text": "x".repeat(300 * 1024)}]);
    assert!(matches!(c.publicar_tela(&t), Err(ErroHub::Invalido(_))));
    assert_eq!(falso.telas_publicadas(), 0);
}

#[test]
fn alerta_e_idempotente_por_event_id() {
    let falso = Falso::iniciar();
    let rel = RelogioFalso::novo();
    let c = cliente(&falso, &rel);
    let a = alerta("dag.pedido.7");
    let p1 = c.publicar_alerta(&a.evento()).unwrap();
    assert!(!p1.deduplicado);
    let p2 = c.publicar_alerta(&a.evento()).unwrap();
    assert!(p2.deduplicado);
    assert_eq!(p1.alert_id, p2.alert_id);
    assert_eq!(falso.est().alertas.len(), 1);
    // A chave de idempotência é o eventId.
    assert_eq!(
        falso.est().reqs.last().unwrap().cab["idempotency-key"],
        "dag.pedido.7"
    );
}

#[test]
fn resolver_alerta_e_depois_recorrencia_pede_outro_event_id() {
    let falso = Falso::iniciar();
    let rel = RelogioFalso::novo();
    let c = cliente(&falso, &rel);
    let p = c.publicar_alerta(&alerta("dag.pedido.7").evento()).unwrap();
    c.resolver_alerta(&p.alert_id).unwrap();
    assert!(falso.est().alertas[0].resolvido);
    // Resolver de novo é inofensivo.
    c.resolver_alerta(&p.alert_id).unwrap();
    assert!(matches!(
        c.publicar_alerta(&alerta("dag.pedido.7").evento()),
        Err(ErroHub::JaResolvido)
    ));
    assert!(
        c.publicar_alerta(&alerta("dag.pedido.7.2").evento())
            .is_ok()
    );
    assert!(matches!(
        c.resolver_alerta("al_999"),
        Err(ErroHub::NaoEncontrado)
    ));
    assert!(matches!(
        c.resolver_alerta("../x"),
        Err(ErroHub::Invalido(_))
    ));
}

#[test]
fn rede_caida_e_erro_transitorio_sem_panico() {
    let falso = Falso::iniciar();
    let rel = RelogioFalso::novo();
    let c = cliente(&falso, &rel);
    falso.est().derrubar = true;
    let e = c.publicar_tela(&tela(1)).unwrap_err();
    assert!(e.transitorio(), "{e}");
    falso.est().derrubar = false;
    falso.est().falhar_proximas.push_back(503);
    let e = c.publicar_tela(&tela(1)).unwrap_err();
    assert!(e.transitorio(), "{e}");
    c.publicar_tela(&tela(1)).unwrap();
}

#[test]
fn alerta_novo_valida_a_chave() {
    assert!(Alerta::novo("com espaço", Severidade::Info, "t", "m").is_err());
    assert!(Alerta::novo("", Severidade::Info, "t", "m").is_err());
    assert!(Alerta::novo("a".repeat(161), Severidade::Info, "t", "m").is_err());
    assert!(Alerta::novo("dag.guardados.cookie:x-1_y", Severidade::Info, "t", "m").is_ok());
    assert!(Alerta::novo("ok", Severidade::Info, " ", "m").is_err());
    let _ = CofreDeTeste(true);
}
