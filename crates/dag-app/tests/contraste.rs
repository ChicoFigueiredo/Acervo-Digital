//! Todo Tema do `temas.json` do DAG passa na verificação de contraste da casca.

use bancada_casca::tema::{CatalogoDeTemas, Paleta, verificar_contraste};

const TOKENS: &str = include_str!("../dados/tokens.json");
const TEMAS: &str = include_str!("../dados/temas.json");

#[test]
fn todos_os_temas_do_dag_passam_no_contraste() {
    let catalogo = CatalogoDeTemas::ler(TOKENS, TEMAS).expect("tokens e temas válidos");
    assert!(!catalogo.temas().is_empty());
    let mut falhas = Vec::new();
    for tema in catalogo.temas() {
        let paleta = Paleta::de(tema).expect("paleta resolvida");
        for f in verificar_contraste(&paleta) {
            falhas.push(format!("{}: {f}", tema.id));
        }
    }
    assert!(
        falhas.is_empty(),
        "falhas de contraste:\n{}",
        falhas.join("\n")
    );
}
