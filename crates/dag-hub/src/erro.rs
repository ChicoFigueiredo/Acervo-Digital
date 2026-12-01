//! Erros do cliente do Hub. Nenhuma variante carrega segredo nem token: as mensagens vêm só de
//! códigos públicos do Gateway e do transporte.

/// Falha ao falar com o Gateway ou ao ler a configuração.
#[derive(Debug, thiserror::Error)]
pub enum ErroHub {
    /// Sem configuração do Hub: nada é publicado e nada quebra.
    #[error("o Hub não está configurado (use `dag hub configurar`)")]
    NaoConfigurado,
    #[error("configuração do Hub inválida: {0}")]
    Config(String),
    /// O cofre não cifrou ou não decifrou o segredo (sem keyring, por exemplo).
    #[error("cofre indisponível: {0}")]
    Cofre(String),
    #[error("falha de rede com o Gateway: {0}")]
    Rede(String),
    /// O Gateway recusou o `client_id`/`client_secret`.
    #[error("o Gateway recusou as credenciais do cliente")]
    Credenciais,
    /// Resposta de erro do Gateway (só o código público e a mensagem curta dele).
    #[error("o Gateway respondeu {status} ({codigo}): {mensagem}")]
    Gateway {
        status: u16,
        codigo: String,
        mensagem: String,
    },
    /// A Tela não é maior que a versão já publicada: `anterior` é a versão que o Gateway já tem.
    #[error("versão da Tela antiga: o Gateway exige uma maior que {anterior}")]
    VersaoAntiga { anterior: u64 },
    /// O Gateway já tem esse alerta resolvido (a recorrência pede outro `eventId`).
    #[error("o alerta já foi resolvido no Gateway")]
    JaResolvido,
    /// O Gateway pediu para esperar (429 com `Retry-After`): nenhum pedido sai até lá.
    #[error("o Gateway pediu para esperar {segundos} s (limite de pedidos)")]
    Limite { segundos: u64 },
    #[error("alerta não encontrado no Gateway")]
    NaoEncontrado,
    #[error("conteúdo inválido: {0}")]
    Invalido(String),
    #[error("E/S: {0}")]
    Es(String),
}

impl ErroHub {
    /// Falhas de transporte ou do servidor que valem nova tentativa no próximo ciclo.
    #[must_use]
    pub fn transitorio(&self) -> bool {
        match self {
            Self::Rede(_) | Self::Limite { .. } => true,
            Self::Gateway { status, .. } => *status == 429 || *status >= 500,
            _ => false,
        }
    }
}

pub type Resultado<T> = Result<T, ErroHub>;
