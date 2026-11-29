//! Seletor de Tema da aba Exibir: a parte pura (sem egui). Os Temas vêm do `CatalogoDeTemas` da
//! casca, lido de `tokens.json` + `temas.json` embutidos; um Tema novo no JSON aparece sozinho.
//!
//! Cada família do catálogo (Padrão, Claros, Escuros) vira um botão com menu no grupo Tema; cada
//! Tema é uma Ação de alternância (a do Tema ativo vem marcada). Escolher um Tema pede
//! `Pedido::Tema(id)` à casca, que aplica e grava a escolha nas Preferências.

use bancada_casca::tema::{CatalogoDeTemas, NivelDeContraste};
use bancada_casca::{Acao, Pedido};
use std::sync::OnceLock;

const TOKENS: &str = include_str!("../dados/tokens.json");
const TEMAS: &str = include_str!("../dados/temas.json");

/// Prefixo do id das Ações de Tema (`exibir.tema.<id do Tema>`).
const PREFIXO_TEMA: &str = "exibir.tema.";
/// Prefixo do id dos botões de família (`exibir.tema-familia.<posição>`).
const PREFIXO_FAMILIA: &str = "exibir.tema-familia.";
/// Ícone das Ações do seletor.
pub const ICONE: &str = "tema";

/// Um Tema do catálogo, no que o seletor precisa.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemaListado {
    pub id: String,
    pub nome: String,
    pub inspiracao: String,
    /// O Tema promete contraste AAA (família Alto contraste).
    pub aaa: bool,
}

impl TemaListado {
    /// Rótulo da Ação: o nome, com a marca "AAA" nos Temas de alto contraste.
    #[must_use]
    pub fn rotulo(&self) -> String {
        if self.aaa {
            format!("{} · AAA", self.nome)
        } else {
            self.nome.clone()
        }
    }
}

/// Uma família de Temas, na ordem em que aparece no catálogo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Familia {
    pub nome: String,
    pub temas: Vec<TemaListado>,
}

impl Familia {
    /// Id da Ação (botão com menu) da família na posição `i`.
    #[must_use]
    pub fn id_da_acao(i: usize) -> String {
        format!("{PREFIXO_FAMILIA}{i}")
    }
}

/// Id da Ação que escolhe o Tema `id`.
#[must_use]
pub fn id_da_acao_do_tema(id: &str) -> String {
    format!("{PREFIXO_TEMA}{id}")
}

/// O Tema que uma Ação escolhe, se for uma Ação de Tema.
#[must_use]
pub fn tema_da_acao(id_acao: &str) -> Option<&str> {
    id_acao.strip_prefix(PREFIXO_TEMA).filter(|t| !t.is_empty())
}

/// O pedido à casca que uma Ação de Tema gera; `None` para qualquer outra Ação.
#[must_use]
pub fn pedido_da_acao(id_acao: &str) -> Option<Pedido> {
    tema_da_acao(id_acao).map(|t| Pedido::Tema(t.to_owned()))
}

/// Agrupa os Temas do catálogo por família, mantendo a ordem de primeira aparição.
#[must_use]
pub fn familias(catalogo: &CatalogoDeTemas) -> Vec<Familia> {
    let mut saida: Vec<Familia> = Vec::new();
    for d in catalogo.descricoes() {
        let tema = TemaListado {
            id: d.id.clone(),
            nome: d.nome.clone(),
            inspiracao: d.inspiracao.clone(),
            aaa: d.nivel_de_contraste() == NivelDeContraste::Aaa,
        };
        match saida.iter_mut().find(|f| f.nome == d.familia) {
            Some(f) => f.temas.push(tema),
            None => saida.push(Familia {
                nome: d.familia.clone(),
                temas: vec![tema],
            }),
        }
    }
    saida
}

/// O catálogo embutido (lido uma vez). `app::montar` valida os arquivos; se algo estivesse
/// inválido aqui o seletor ficaria vazio.
#[must_use]
pub fn catalogo() -> Option<&'static CatalogoDeTemas> {
    static CATALOGO: OnceLock<Option<CatalogoDeTemas>> = OnceLock::new();
    CATALOGO
        .get_or_init(|| CatalogoDeTemas::ler(TOKENS, TEMAS).ok())
        .as_ref()
}

/// Famílias do catálogo embutido.
#[must_use]
pub fn familias_embutidas() -> Vec<Familia> {
    catalogo().map(familias).unwrap_or_default()
}

/// As Ações do seletor: um botão com menu por família e uma alternância por Tema. `ativo` é o id
/// do Tema em uso.
#[must_use]
pub fn acoes(familias: &[Familia], ativo: &str) -> Vec<Acao> {
    let mut acoes = Vec::new();
    for (i, f) in familias.iter().enumerate() {
        let ids: Vec<String> = f.temas.iter().map(|t| id_da_acao_do_tema(&t.id)).collect();
        let refs: Vec<&str> = ids.iter().map(String::as_str).collect();
        acoes.push(
            Acao::nova(Familia::id_da_acao(i), f.nome.clone())
                .icone(ICONE)
                .dica(format!("Temas da família {}", f.nome))
                .menu(&refs),
        );
        for t in &f.temas {
            acoes.push(
                Acao::nova(id_da_acao_do_tema(&t.id), t.rotulo())
                    .icone(ICONE)
                    .dica(if t.aaa {
                        format!("{} Contraste AAA (texto 7:1).", t.inspiracao)
                    } else {
                        t.inspiracao.clone()
                    })
                    .alternancia(t.id == ativo),
            );
        }
    }
    acoes
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn agrupa_por_familia_na_ordem_do_catalogo() {
        let fams = familias_embutidas();
        let nomes: Vec<_> = fams.iter().map(|f| f.nome.as_str()).collect();
        assert_eq!(nomes, ["Padrão", "Claros", "Escuros", "Alto contraste"]);
        let total: usize = fams.iter().map(|f| f.temas.len()).sum();
        assert_eq!(total, catalogo().unwrap().descricoes().len());
        assert!(total >= 20);
        let altos: Vec<_> = fams[3].temas.iter().map(|t| t.aaa).collect();
        assert_eq!(altos, [true, true, true]);
        assert!(fams[..3].iter().flat_map(|f| &f.temas).all(|t| !t.aaa));
    }

    #[test]
    fn so_o_tema_ativo_vem_marcado() {
        let fams = familias_embutidas();
        let marcadas: Vec<_> = acoes(&fams, "noite")
            .into_iter()
            .filter(|a| a.marcada)
            .map(|a| a.id)
            .collect();
        assert_eq!(marcadas, [id_da_acao_do_tema("noite")]);
    }

    #[test]
    fn acao_de_tema_gera_o_pedido_da_casca() {
        assert_eq!(
            pedido_da_acao("exibir.tema.azul"),
            Some(Pedido::Tema("azul".into()))
        );
        assert_eq!(pedido_da_acao("exibir.tema-familia.0"), None);
        assert_eq!(pedido_da_acao("exibir.tema."), None);
        assert_eq!(pedido_da_acao("varredura.fast_scan"), None);
    }
}
