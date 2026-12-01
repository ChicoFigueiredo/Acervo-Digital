//! O manifesto de `docs/hub/` obedece ao schema do Hub e aponta para a Tela que o agente publica.
#![allow(clippy::unwrap_used)]

mod comum;

use serde_json::Value;

const MANIFESTO: &str = include_str!("../../../docs/hub/manifesto-dag.json");
const SCHEMA: &str = include_str!("fixtures/plugin-manifest.schema.json");

#[test]
fn manifesto_e_valido_declarativo_e_aponta_para_a_tela_publicada() {
    let m: Value = serde_json::from_str(MANIFESTO).unwrap();
    let v = comum::validador(SCHEMA);
    let erros = comum::erros_do_schema(&v, &m);
    assert!(erros.is_empty(), "{erros:#?}");
    assert_eq!(m["type"], "declarative");
    assert_eq!(m["id"], dag_hub::PLUGIN_ID_PADRAO);
    assert_eq!(m["homeScreen"], dag_hub::TELA_VISAO_GERAL);
}
