//! O que o agente sabe do DAG num instante: a entrada da Tela e dos Alertas.
//!
//! São os mesmos tipos que as consultas do Catálogo devolvem à GUI (`Comando::Status`,
//! `BibliotecaListar`, `BibliotecaResumo`, `ListarPedidos`, `ListarJobs`); o agente só os junta.

use dag_core::{
    BibliotecaInfo, EstadoExecucao, EstadoJob, FalanteSugeridoPendente, FilaGuardados,
    GuardadoResumo, JobInfo, PedidoInfo, ResumoBiblioteca, ResumoCatalogo, StatusExecucao, TipoJob,
};

/// Situação de uma Chave (ADR 0009).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SituacaoChave {
    Rodando,
    PausadaPeloUsuario,
    /// Uma Regra de Autopausa a desligou; volta sozinha.
    Autopausa,
    Erro,
}

impl SituacaoChave {
    #[must_use]
    pub fn rotulo(self) -> &'static str {
        match self {
            Self::Rodando => "rodando",
            Self::PausadaPeloUsuario => "pausada pelo usuário",
            Self::Autopausa => "autopausa",
            Self::Erro => "com erro",
        }
    }
}

/// Estado de uma Chave: **Varredura**, **Leitura de Livros** ou **IA**.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EstadoChave {
    pub nome: String,
    pub situacao: SituacaoChave,
    pub motivo: Option<String>,
    /// Segundos Unix em que entrou nesta situação (distingue uma Autopausa da seguinte).
    pub desde: Option<i64>,
}

/// Retrato do DAG usado para montar a Tela e decidir os Alertas.
#[derive(Debug, Clone, Default)]
pub struct Instantaneo {
    /// `BibliotecaListar`.
    pub bibliotecas: Option<Vec<BibliotecaInfo>>,
    /// `BibliotecaResumo`.
    pub resumo_biblioteca: Option<ResumoBiblioteca>,
    /// Livros lidos que esperam a Chave IA; `None` = o agente ainda não sabe contar.
    pub aguardando_ia: Option<u64>,
    /// `Status.catalogo`.
    pub catalogo: Option<ResumoCatalogo>,
    /// `Status.execucoes` (mais recentes primeiro ou não: a ordem não importa).
    pub execucoes: Vec<StatusExecucao>,
    /// `ListarJobs`.
    pub jobs: Vec<JobInfo>,
    /// `ListarPedidos` (só os abertos).
    pub pedidos: Vec<PedidoInfo>,
    pub chaves: Vec<EstadoChave>,
    /// Os Guardados (fila e os mais recentes); `None` = recurso desligado ou ainda não lido: a
    /// Tela `guardados` não é publicada.
    pub guardados: Option<GuardadosVistos>,
}

/// O que a Tela `guardados` e a seção da `visao-geral` mostram.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GuardadosVistos {
    pub fila: FilaGuardados,
    /// Do mais recente ao mais antigo (a Tela mostra os primeiros).
    pub recentes: Vec<GuardadoResumo>,
    /// Falantes Sugeridos (por semelhança de voz) esperando o usuário aceitar ou recusar.
    pub falantes_sugeridos: Vec<FalanteSugeridoPendente>,
}

impl Instantaneo {
    /// Há trabalho rodando? Vale o que gasta disco ou CPU: um trabalho que não é o monitor e não
    /// está pausado, ou uma varredura em andamento. Define a cadência de publicação.
    #[must_use]
    pub fn trabalhando(&self) -> bool {
        jobs_trabalhando(&self.jobs)
            || self
                .execucoes
                .iter()
                .any(|e| e.estado == EstadoExecucao::EmAndamento)
    }

    /// A execução mais recente (maior id).
    #[must_use]
    pub fn ultima_execucao(&self) -> Option<&StatusExecucao> {
        self.execucoes.iter().max_by_key(|e| e.id.0)
    }
}

/// Estado de um job que conta como "trabalhando".
#[must_use]
pub fn trabalho_ativo(e: EstadoJob) -> bool {
    matches!(
        e,
        EstadoJob::Executando | EstadoJob::Enfileirado | EstadoJob::Cancelando
    )
}

/// Algum trabalho que gasta disco ou CPU (o monitor, sempre ligado, não conta)?
#[must_use]
pub fn jobs_trabalhando(jobs: &[JobInfo]) -> bool {
    jobs.iter()
        .any(|j| j.tipo != TipoJob::Monitor && trabalho_ativo(j.estado))
}
