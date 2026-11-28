//! Chaves: interruptores persistentes que liberam ou pausam um subsistema inteiro do agente
//! (ADR 0009). Independem de trabalho e sobrevivem à reinicialização.

use serde::{Deserialize, Serialize};

/// Subsistema controlado por uma Chave.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Chave {
    /// Full Scan, Fast Scan, hash, contêineres e as varreduras da Abertura.
    Varredura,
    /// Extração e OCR da curadoria de livros.
    LeituraDeLivros,
    /// Análise dos livros pelo modelo local.
    Ia,
}

impl Chave {
    /// As três Chaves, na ordem de exibição.
    pub const TODAS: [Chave; 3] = [Chave::Varredura, Chave::LeituraDeLivros, Chave::Ia];

    /// Nome para pessoas.
    #[must_use]
    pub fn rotulo(self) -> &'static str {
        match self {
            Self::Varredura => "Varredura",
            Self::LeituraDeLivros => "Leitura de Livros",
            Self::Ia => "IA",
        }
    }

    /// Nome curto, estável, usado na CLI (`varredura`, `leitura`, `ia`).
    #[must_use]
    pub fn nome(self) -> &'static str {
        match self {
            Self::Varredura => "varredura",
            Self::LeituraDeLivros => "leitura",
            Self::Ia => "ia",
        }
    }

    /// Lê o nome curto (ou o nome serializado) de uma Chave.
    #[must_use]
    pub fn de_nome(s: &str) -> Option<Self> {
        match s.trim().to_lowercase().as_str() {
            "varredura" | "scan" => Some(Self::Varredura),
            "leitura" | "leitura_de_livros" | "leitura-de-livros" | "livros" => {
                Some(Self::LeituraDeLivros)
            }
            "ia" => Some(Self::Ia),
            _ => None,
        }
    }
}

/// Situação de uma Chave.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "estado", rename_all = "snake_case")]
pub enum EstadoChave {
    Rodando,
    /// Alguém desligou à mão (GUI, CLI ou MCP). Só volta quando alguém religa.
    PausadaPeloUsuario,
    /// Uma Regra de Autopausa a desligou por lentidão; volta sozinha.
    Autopausa {
        motivo: String,
    },
    Erro {
        motivo: String,
    },
}

impl EstadoChave {
    /// O subsistema pode trabalhar?
    #[must_use]
    pub fn rodando(&self) -> bool {
        matches!(self, Self::Rodando)
    }

    #[must_use]
    pub fn rotulo(&self) -> &'static str {
        match self {
            Self::Rodando => "rodando",
            Self::PausadaPeloUsuario => "pausada pelo usuário",
            Self::Autopausa { .. } => "autopausa",
            Self::Erro { .. } => "erro",
        }
    }

    /// Motivo da Autopausa ou do erro.
    #[must_use]
    pub fn motivo(&self) -> Option<&str> {
        match self {
            Self::Autopausa { motivo } | Self::Erro { motivo } => Some(motivo),
            _ => None,
        }
    }
}

/// Uma Chave com o seu estado.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusChave {
    pub chave: Chave,
    pub estado: EstadoChave,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializa_e_volta() {
        for e in [
            EstadoChave::Rodando,
            EstadoChave::PausadaPeloUsuario,
            EstadoChave::Autopausa {
                motivo: "lenta".into(),
            },
            EstadoChave::Erro { motivo: "x".into() },
        ] {
            let j = serde_json::to_string(&e).unwrap();
            assert_eq!(serde_json::from_str::<EstadoChave>(&j).unwrap(), e);
        }
        let j = serde_json::to_value(StatusChave {
            chave: Chave::LeituraDeLivros,
            estado: EstadoChave::PausadaPeloUsuario,
        })
        .unwrap();
        assert_eq!(j["chave"], "leitura_de_livros");
        assert_eq!(j["estado"]["estado"], "pausada_pelo_usuario");
    }

    #[test]
    fn nomes_curtos() {
        for c in Chave::TODAS {
            assert_eq!(Chave::de_nome(c.nome()), Some(c));
        }
        assert_eq!(Chave::de_nome("nada"), None);
    }
}
