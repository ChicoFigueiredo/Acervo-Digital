//! Parâmetros vivos de paralelismo e lote (ADR 0009): valores numéricos que o usuário muda
//! sem recompilar nem reiniciar. Cada um vale a partir do próximo item (ou, quando o trabalho
//! precisa decidir antes de começar, a partir do próximo trabalho).

use serde::{Deserialize, Serialize};

use crate::{MAX_DISCOS_MAX, MAX_DISCOS_PADRAO, THREADS_POR_DISCO_MAX, THREADS_POR_DISCO_PADRAO};

/// Quando a mudança de um parâmetro passa a valer para o trabalho em curso.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Vigencia {
    /// Na hora: o próximo item despachado já obedece. O que está em voo termina.
    ProximoItem,
    /// Só no próximo trabalho (o trabalho em curso mantém o valor com que começou).
    ProximoTrabalho,
}

impl Vigencia {
    #[must_use]
    pub fn rotulo(self) -> &'static str {
        match self {
            Self::ProximoItem => "no próximo item",
            Self::ProximoTrabalho => "no próximo trabalho",
        }
    }
}

/// Definição estática de um parâmetro vivo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DefParametro {
    pub nome: &'static str,
    pub minimo: u32,
    pub maximo: u32,
    pub padrao: u32,
    pub vigencia: Vigencia,
    pub descricao: &'static str,
}

/// Os parâmetros vivos, na ordem de exibição.
pub const PARAMETROS: [DefParametro; 7] = [
    DefParametro {
        nome: "scan.concorrencia",
        minimo: 1,
        maximo: 32,
        padrao: 4,
        vigencia: Vigencia::ProximoItem,
        descricao: "threads que leem diretórios na varredura",
    },
    DefParametro {
        nome: "hash.max_discos",
        minimo: 1,
        maximo: MAX_DISCOS_MAX,
        padrao: MAX_DISCOS_PADRAO,
        vigencia: Vigencia::ProximoItem,
        descricao: "discos lendo ao mesmo tempo no Hash Completo",
    },
    DefParametro {
        nome: "hash.threads_por_disco",
        minimo: 1,
        maximo: THREADS_POR_DISCO_MAX,
        padrao: THREADS_POR_DISCO_PADRAO,
        vigencia: Vigencia::ProximoTrabalho,
        descricao: "leitores simultâneos por disco no Hash Completo",
    },
    DefParametro {
        nome: "max_discos_extracao",
        minimo: 1,
        maximo: 16,
        padrao: 2,
        vigencia: Vigencia::ProximoItem,
        descricao: "Dispositivos Físicos extraindo livros ao mesmo tempo",
    },
    DefParametro {
        nome: "extracoes_por_dispositivo",
        minimo: 1,
        maximo: 16,
        padrao: 2,
        vigencia: Vigencia::ProximoItem,
        descricao: "extrações simultâneas por Dispositivo Físico",
    },
    DefParametro {
        nome: "ocr.paralelo",
        minimo: 0,
        maximo: 32,
        padrao: 0,
        vigencia: Vigencia::ProximoItem,
        descricao: "páginas em OCR ao mesmo tempo por arquivo (0 = automático)",
    },
    DefParametro {
        nome: "ia.lote",
        minimo: 1,
        maximo: 64,
        padrao: 1,
        vigencia: Vigencia::ProximoItem,
        descricao: "livros por lote enviado à IA (1 = um por vez)",
    },
];

/// Definição de um parâmetro pelo nome.
#[must_use]
pub fn def_parametro(nome: &str) -> Option<&'static DefParametro> {
    PARAMETROS.iter().find(|p| p.nome == nome)
}

/// Valida `valor` contra a faixa do parâmetro.
///
/// # Errors
/// Parâmetro desconhecido ou valor fora da faixa.
pub fn validar_parametro(nome: &str, valor: u32) -> Result<&'static DefParametro, String> {
    let def = def_parametro(nome).ok_or_else(|| {
        let nomes: Vec<&str> = PARAMETROS.iter().map(|p| p.nome).collect();
        format!(
            "parâmetro desconhecido: {nome} (use um de: {})",
            nomes.join(", ")
        )
    })?;
    if (def.minimo..=def.maximo).contains(&valor) {
        Ok(def)
    } else {
        Err(format!(
            "{nome} deve estar entre {} e {} (recebido: {valor})",
            def.minimo, def.maximo
        ))
    }
}

/// Valor atual de um parâmetro vivo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParametroVivo {
    pub nome: String,
    pub valor: u32,
    pub minimo: u32,
    pub maximo: u32,
    pub padrao: u32,
    pub vigencia: Vigencia,
    pub descricao: String,
}

impl ParametroVivo {
    #[must_use]
    pub fn de(def: &DefParametro, valor: u32) -> Self {
        Self {
            nome: def.nome.into(),
            valor,
            minimo: def.minimo,
            maximo: def.maximo,
            padrao: def.padrao,
            vigencia: def.vigencia,
            descricao: def.descricao.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validacao_por_faixa() {
        assert!(validar_parametro("ia.lote", 8).is_ok());
        assert!(validar_parametro("ia.lote", 0).is_err());
        assert!(validar_parametro("ocr.paralelo", 0).is_ok());
        assert!(validar_parametro("scan.concorrencia", 33).is_err());
        assert!(
            validar_parametro("nada", 1)
                .unwrap_err()
                .contains("scan.concorrencia")
        );
    }
}
