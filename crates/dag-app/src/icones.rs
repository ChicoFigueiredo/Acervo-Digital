//! Ícones próprios do DAG: SVGs em `assets/icones/svg` (grade 24×24, traço 1,5, mesmo estilo do
//! Piano Tutor) convertidos numa fonte monocromática por `scripts/gerar-icones.py`. A fonte entra
//! na `bancada-casca` como família de ícones, então a navegação lateral e os botões da casca
//! desenham os glifos na cor do tema. O mapa nome → código vem do `mapa.txt` gerado com a fonte.

use bancada_casca::FamiliaDeIcones;

/// A fonte gerada (glifos na área de uso privado, U+E000 em diante).
pub const FONTE: &[u8] = include_bytes!("../../../assets/icones/dag-icones.ttf");
/// `nome<TAB>código hexadecimal`, uma linha por ícone.
pub const MAPA: &str = include_str!("../../../assets/icones/mapa.txt");

/// Pares (nome, glifo) do mapa. Linhas malformadas são ignoradas.
pub fn pares() -> impl Iterator<Item = (&'static str, char)> {
    MAPA.lines().filter_map(|l| {
        let (nome, cod) = l.split_once('\t')?;
        let c = char::from_u32(u32::from_str_radix(cod.trim(), 16).ok()?)?;
        Some((nome.trim(), c))
    })
}

/// A família de ícones para a `ConfigCasca`, já com os nomes que a casca usa ("voltar",
/// "avancar", "expandir"...).
#[must_use]
pub fn familia() -> FamiliaDeIcones {
    pares().fold(FamiliaDeIcones::com_fonte(FONTE.to_vec()), |f, (n, c)| {
        f.glifo(n, c.to_string())
    })
}

#[cfg(test)]
mod testes {
    use super::*;
    use crate::paginas;

    #[test]
    fn toda_pagina_tem_glifo() {
        let familia = familia();
        for p in paginas::todas()
            .into_iter()
            .chain(paginas::biblioteca::todas())
        {
            assert!(
                familia.get(p.icone).is_some(),
                "falta o ícone {} da página {}",
                p.icone,
                p.id
            );
        }
    }

    #[test]
    fn toda_acao_tem_icone_na_familia() {
        let familia = familia();
        for p in paginas::todas()
            .into_iter()
            .chain(paginas::biblioteca::todas())
        {
            for a in p.acoes() {
                assert!(!a.icone.is_empty(), "a ação {} não tem ícone", a.id);
                assert!(
                    familia.get(a.icone).is_some(),
                    "falta o glifo {} da ação {}",
                    a.icone,
                    a.id
                );
            }
            for g in p.grupos {
                assert!(
                    familia.get(g.icone).is_some(),
                    "falta o glifo {} do grupo {}",
                    g.icone,
                    g.id
                );
            }
        }
    }

    #[test]
    fn nenhuma_acao_do_ribbon_fica_sem_icone_na_casca() {
        use bancada_casca::{Aba, Acao, Grupo};
        let familia = familia().com_base();
        let acoes: Vec<Acao> = paginas::todas()
            .into_iter()
            .chain(paginas::biblioteca::todas())
            .flat_map(|p| p.acoes())
            .map(|a| Acao::nova(a.id, a.rotulo).icone(a.icone))
            .collect();
        let aba = paginas::todas()
            .into_iter()
            .chain(paginas::biblioteca::todas())
            .flat_map(|p| p.grupos)
            .fold(Aba::nova("t", "T", "T"), |aba, g| {
                aba.grupo(Grupo::novo(
                    g.id,
                    g.rotulo,
                    &g.acoes.iter().map(|a| a.id).collect::<Vec<_>>(),
                ))
            });
        assert!(bancada_casca::teste::acoes_sem_icone(&acoes, &[aba], &familia).is_empty());
    }

    #[test]
    fn casca_tem_os_glifos_de_navegacao() {
        let familia = familia();
        for nome in [
            "voltar",
            "avancar",
            "expandir",
            "recolher",
            "ribbon-classico",
            "ribbon-simples",
            "fechar",
            "config",
        ] {
            assert!(familia.get(nome).is_some(), "falta o ícone {nome}");
        }
    }

    #[test]
    fn codigos_unicos_na_area_privada() {
        let codigos: std::collections::HashSet<char> = pares().map(|(_, c)| c).collect();
        assert_eq!(codigos.len(), pares().count());
        assert!(pares().all(|(_, c)| ('\u{E000}'..='\u{F8FF}').contains(&c)));
    }

    #[test]
    fn fonte_e_um_truetype() {
        assert_eq!(&FONTE[..4], &[0, 1, 0, 0]);
    }
}
