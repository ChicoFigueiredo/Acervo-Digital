//! Estado das Chaves persistido no Catálogo (ADR 0009).
#![allow(clippy::unwrap_used)]

use dag_core::{Chave, EstadoChave, StatusChave};
use dag_store::Catalogo;
use dag_store::configuracao;

#[test]
fn chaves_sobrevivem_a_reabertura() {
    let dir = tempfile::tempdir().unwrap();
    let caminho = dir.path().join("catalogo.db");
    {
        let c = Catalogo::abrir(&caminho).unwrap();
        let con = c.armazem().conexao();
        assert!(
            configuracao::ler_chaves(con)
                .unwrap()
                .iter()
                .all(|s| s.estado.rodando())
        );
        configuracao::gravar_chaves(
            con,
            &[
                StatusChave {
                    chave: Chave::Varredura,
                    estado: EstadoChave::Rodando,
                },
                StatusChave {
                    chave: Chave::LeituraDeLivros,
                    estado: EstadoChave::PausadaPeloUsuario,
                },
                StatusChave {
                    chave: Chave::Ia,
                    estado: EstadoChave::Autopausa {
                        motivo: "abaixo de 20 tokens/s".into(),
                    },
                },
            ],
        )
        .unwrap();
    }
    let c = Catalogo::abrir(&caminho).unwrap();
    let l = configuracao::ler_chaves(c.armazem().conexao()).unwrap();
    assert_eq!(l.len(), 3);
    assert_eq!(l[0].estado, EstadoChave::Rodando);
    assert_eq!(l[1].estado, EstadoChave::PausadaPeloUsuario);
    assert_eq!(l[2].estado.motivo(), Some("abaixo de 20 tokens/s"));
}
