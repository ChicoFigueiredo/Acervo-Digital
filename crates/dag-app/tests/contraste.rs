//! Todo Tema do `temas.json` do DAG passa na verificação de contraste da casca.

use bancada_casca::tema::{CatalogoDeTemas, verificar_catalogo, verificar_tons_do_catalogo};

const TOKENS: &str = include_str!("../dados/tokens.json");
const TEMAS: &str = include_str!("../dados/temas.json");

#[test]
fn todos_os_temas_do_dag_passam_no_contraste() {
    let catalogo = CatalogoDeTemas::ler(TOKENS, TEMAS).expect("tokens e temas válidos");
    assert!(!catalogo.temas().is_empty());
    // No nível que cada Tema declara (AA, ou AAA no Alto contraste): pares da Paleta e Tons.
    let falhas: Vec<String> = verificar_catalogo(&catalogo)
        .into_iter()
        .chain(verificar_tons_do_catalogo(&catalogo))
        .map(|(tema, f)| format!("{tema}: {f}"))
        .collect();
    assert!(
        falhas.is_empty(),
        "falhas de contraste:\n{}",
        falhas.join("\n")
    );
}
