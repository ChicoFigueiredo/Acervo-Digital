//! Erros do crate.

/// Falhas dos Guardados.
#[derive(Debug, thiserror::Error)]
pub enum ErroGuardados {
    /// Sem Pasta dos Guardados configurada: o recurso está desligado (ADR 0010).
    #[error(
        "os Guardados estão desligados: configure a Pasta dos Guardados (`dag guardados config --pasta <caminho>`)"
    )]
    Desligado,
    #[error("{0}")]
    Invalido(String),
    #[error("Guardado {0} não existe")]
    NaoEncontrado(i64),
    #[error("Pasta dos Guardados: {0}")]
    Pasta(String),
    #[error("o Cofre não está disponível para guardar os cookies (keyring trancado ou ausente)")]
    SemCofre,
    #[error("sem Lixeira do Volume disponível para remover o Guardado")]
    SemLixeira,
    #[error("não consegui mover para a Lixeira: {0}")]
    Lixeira(String),
    /// A caixa de entrada (Gateway do Chico Hub) não respondeu como devia.
    #[error("caixa de entrada: {0}")]
    Fonte(String),
    #[error("Catálogo: {0}")]
    Catalogo(#[from] dag_store::Erro),
    #[error("SQLite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("E/S: {0}")]
    Es(#[from] std::io::Error),
    #[error("JSON: {0}")]
    Json(#[from] serde_json::Error),
}

impl ErroGuardados {
    /// Código estável para máquinas.
    #[must_use]
    pub fn codigo(&self) -> &'static str {
        match self {
            Self::Desligado => "guardados_desligado",
            Self::Invalido(_) => "invalido",
            Self::NaoEncontrado(_) => "nao_encontrado",
            Self::Pasta(_) => "pasta_dos_guardados",
            Self::SemCofre => "sem_cofre",
            Self::SemLixeira | Self::Lixeira(_) => "lixeira",
            Self::Catalogo(_) | Self::Sqlite(_) => "catalogo",
            Self::Fonte(_) => "caixa_de_entrada",
            Self::Es(_) => "es",
            Self::Json(_) => "json",
        }
    }
}

/// Resultado padrão do crate.
pub type Resultado<T> = Result<T, ErroGuardados>;
