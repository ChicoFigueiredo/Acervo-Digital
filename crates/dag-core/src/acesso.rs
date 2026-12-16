//! Contrato do Acesso Direto (ADR 0014) entre clientes (CLI, MCP, o servidor HTTP e o Hub) e o
//! agente, o escritor único (ADR 0004).
//!
//! Os pedidos vivem em [`Comando::Acesso`](crate::Comando) com uma [`AcaoAcesso`]; a resposta é
//! sempre `Resposta::Acesso { dados }` com um [`DadosAcesso`]. **Nenhuma resposta devolve a chave
//! de um Aparelho Pareado**: ela só existe no aparelho e, no DAG, como SHA-256.

use serde::{Deserialize, Serialize};

/// Tipo de um resultado da Busca do Acervo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TipoAchado {
    Guardado,
    Livro,
    Arquivo,
}

impl TipoAchado {
    #[must_use]
    pub fn como_texto(self) -> &'static str {
        match self {
            Self::Guardado => "guardado",
            Self::Livro => "livro",
            Self::Arquivo => "arquivo",
        }
    }

    #[must_use]
    pub fn de_texto(t: &str) -> Option<Self> {
        match t {
            "guardado" => Some(Self::Guardado),
            "livro" => Some(Self::Livro),
            "arquivo" => Some(Self::Arquivo),
            _ => None,
        }
    }

    /// Prefixo do id opaco do item (`g12`, `l7`, `a981`).
    #[must_use]
    pub fn prefixo(self) -> char {
        match self {
            Self::Guardado => 'g',
            Self::Livro => 'l',
            Self::Arquivo => 'a',
        }
    }
}

/// Um resultado da Busca do Acervo.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AchadoAcervo {
    pub tipo: TipoAchado,
    /// Id opaco e estável: prefixo do tipo + id no Catálogo.
    pub id: String,
    pub titulo: String,
    pub subtitulo: String,
    /// Trecho com o termo entre `[` e `]` (como o `snippet()` do FTS5); quem apresenta separa em
    /// texto e faixas UTF-16.
    pub trecho: String,
    /// Só da Transcrição de um Guardado.
    pub instante_s: Option<f64>,
    pub mime: Option<String>,
    pub tamanho: Option<u64>,
    /// URL do original (só Guardados), ainda sem a validação de `https`.
    pub url_original: Option<String>,
    /// Há conteúdo para abrir pelo app.
    pub abrivel: bool,
}

/// Um Aparelho Pareado (sem a chave).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AparelhoInfo {
    pub id: String,
    pub nome: String,
    pub criado_em: i64,
    pub revogado_em: Option<i64>,
}

/// Uma Raiz Privada.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RaizPrivadaInfo {
    pub volume_id: i64,
    pub caminho: String,
    pub marcada_em: i64,
}

/// Configuração do servidor do Acesso Direto.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigAcessoInfo {
    pub ligado: bool,
    pub porta: u16,
    /// `baseUrl` mostrada no pareamento (a URL da Tailscale), se o usuário a informou.
    pub base_url: Option<String>,
}

/// Porta padrão do servidor (loopback; a Tailscale publica por `tailscale serve`).
pub const PORTA_PADRAO: u16 = 8796;

/// Progresso da indexação da Busca do Acervo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProgressoIndice {
    /// Itens tratados neste lote.
    pub processados: u64,
    /// Itens ainda por tratar (fila de mudanças mais o que falta do preenchimento inicial).
    pub restantes: u64,
}

/// Pedidos do Acesso Direto.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "acao", rename_all = "snake_case")]
pub enum AcaoAcesso {
    /// Gera um código de pareamento (8 caracteres, 10 min, uso único).
    Parear,
    /// Usada pelo servidor HTTP: consome o código (SHA-256 em hexadecimal) e cria o aparelho.
    /// Falha com `pareamento_invalido` se o código não existe, venceu ou já foi usado.
    Consumir {
        codigo_hash: String,
        aparelho_id: String,
        nome: String,
        chave_hash: String,
    },
    Aparelhos,
    Revogar {
        aparelho_id: String,
    },
    /// Sem campos: só mostra. `base_url` vazia limpa.
    Config {
        ligado: Option<bool>,
        porta: Option<u16>,
        base_url: Option<String>,
    },
    RaizesPrivadas,
    MarcarRaizPrivada {
        caminho: String,
    },
    DesmarcarRaizPrivada {
        caminho: String,
    },
    /// Um lote da indexação da Busca do Acervo (transação curta, para não segurar o escritor).
    IndexarLote {
        limite: u32,
    },
    /// Cria, se faltar, o segredo do HMAC dos tokens de conteúdo (cifrado pelo Cofre do agente;
    /// sem Cofre o servidor usa um segredo só da execução).
    GarantirSegredo,
    /// Busca do Acervo (fallback pelo Gateway e CLI); o servidor HTTP lê o Catálogo direto.
    Buscar {
        termo: String,
        limite: Option<u32>,
    },
}

/// Respostas do Acesso Direto.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "tipo", rename_all = "snake_case")]
pub enum DadosAcesso {
    Ok {
        mensagem: String,
    },
    Codigo {
        codigo: String,
        /// Segundos Unix.
        expira_em: i64,
        config: ConfigAcessoInfo,
    },
    Pareado {
        aparelho_id: String,
    },
    Aparelhos {
        itens: Vec<AparelhoInfo>,
    },
    Config {
        config: ConfigAcessoInfo,
    },
    Raizes {
        itens: Vec<RaizPrivadaInfo>,
    },
    Indice {
        progresso: ProgressoIndice,
    },
    Busca {
        achados: Vec<AchadoAcervo>,
    },
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn acoes_ida_e_volta() {
        for a in [
            AcaoAcesso::Parear,
            AcaoAcesso::Revogar {
                aparelho_id: "ap_x".into(),
            },
            AcaoAcesso::IndexarLote { limite: 500 },
            AcaoAcesso::Config {
                ligado: Some(true),
                porta: None,
                base_url: None,
            },
        ] {
            let j = serde_json::to_string(&a).unwrap();
            assert_eq!(serde_json::from_str::<AcaoAcesso>(&j).unwrap(), a);
        }
    }

    #[test]
    fn tipo_de_texto() {
        for t in [TipoAchado::Guardado, TipoAchado::Livro, TipoAchado::Arquivo] {
            assert_eq!(TipoAchado::de_texto(t.como_texto()), Some(t));
        }
        assert_eq!(TipoAchado::de_texto("x"), None);
    }
}
