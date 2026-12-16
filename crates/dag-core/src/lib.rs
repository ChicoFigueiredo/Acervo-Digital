//! Domínio do DAG, independente de plataforma e sem I/O.
//!
//! Termos seguem o glossário em `CONTEXT.md`. O módulo [`comando`] é o contrato
//! compartilhado entre GUI, CLI e MCP (clientes) e o worker (único escritor).

#![cfg_attr(test, allow(clippy::unwrap_used))]

pub mod acesso;
pub mod biblioteca;
pub mod chaves;
pub mod classificacao;
pub mod comando;
pub mod config_hash;
pub mod conteineres;
pub mod descoberta;
pub mod duplicados;
pub mod erros;
pub mod formato;
pub mod guardados;
pub mod hash;
pub mod ids;
pub mod jobs;
pub mod lixeira;
pub mod painel;
pub mod parametros;
pub mod plataforma;
pub mod progresso;
pub mod reconciliacao;
pub mod regras;
pub mod tipos;

pub use acesso::{
    AcaoAcesso, AchadoAcervo, AparelhoInfo, ConfigAcessoInfo, DadosAcesso, PORTA_PADRAO,
    ProgressoIndice, RaizPrivadaInfo, TipoAchado,
};
pub use biblioteca::{
    AcaoRevisao, AlertaInfo, AlvoRevisao, AprovacaoHumana, BibliotecaInfo, CampoInfo,
    CampoLadoALado, ConfigBiblioteca, ConfigHomologacao, ConfigIaBiblioteca, ConfigIaHub,
    ConfigOcrBiblioteca, ContadoresSessao, ContagemFila, CopiaDuplicata, CriterioPrioridade,
    DadosBiblioteca, DecisaoDescarteInfo, DesfechoSessao, EspacoVolumeInfo, EstadoFilaInfo,
    FormatoHomologadoRef, FormatoSemCoberturaInfo, GrupoDuplicata, GrupoEspacoInfo,
    HomologacaoInfo, HoraSessao, ItemDecisao, ItemFilaInfo, ItemRevisaoInfo, LivroRef,
    ModoHomologacao, MotivoFila, MotivoPausaSessao, PapelCopiaInfo, PapelRegistro,
    ParecidoHomologado, PausaSessao, PerfilResumo, PoliticaTravaCalibre, ProgressoBiblioteca,
    RelatorioEspacoInfo, ResultadoCadastro, ResumoBiblioteca, ResumoCobertura,
    ResumoEnfileiramento, ResumoProcessamento, ResumoSincronizacao, SessaoCuradoria,
};
pub use chaves::{
    Chave, ConfigAutopausa, ConfigAutopausaTermica, EstadoChave, PREFIXO_AUTOPAUSA_TERMICA,
    StatusChave,
};
pub use classificacao::{
    BYTES_RECOMENDADOS, CategoriaFormato, ClassificacaoFinalidade, ConsolidacaoPasta, Divergencia,
    EvidenciaFormato, IdentificacaoFormato, ProporcaoFinalidade, TipoFormato,
    classificar_finalidade_caminho, consolidar_finalidade_pasta, identificar_formato,
    identificar_por_assinatura, identificar_por_extensao, verificar_divergencia,
};
pub use comando::{
    AcaoServico, Alvo, Comando, EntradaExploracao, Pedido, Resposta, ResumoCatalogo,
    StatusConfianca, StatusDiscoHash, StatusExecucao, StatusHash, TipoEntradaExploracao,
    VolumeInfo,
};
pub use config_hash::{
    MAX_DISCOS_MAX, MAX_DISCOS_PADRAO, OpcoesHash, ParamsHash, THREADS_POR_DISCO_MAX,
    THREADS_POR_DISCO_PADRAO, resolver_precedencia,
};
pub use conteineres::{
    EntradaMembroInfo, FALHA_LEITURA, ItemCofre, PEDIDO_SENHA, PedidoInfo, Senha, SituacaoCofre,
    StatusConteineres,
};
pub use descoberta::{ClasseVolume, DispositivoDescoberto, TipoDispositivo, VolumeDescoberto};
pub use duplicados::{
    AlertaUnicaCopia, ArquivoSemCobertura, ClasseRecuperavel, CoberturaArquivo, CoberturaPasta,
    CoberturaVolume, CopiaEmConteiner, CopiaGrupo, DadosRelatorio, DetalheGrupo, EscopoMarcacao,
    EspacoItem, FormatoExportacao, GrupoDuplicados, LIMITACOES_ESPACO, LinhaMarcacao,
    MarcacaoDaCopia, MarcacaoInfo, ModoPrincipal, NivelEspaco, OrdemDuplicados, ResultadoMarcacao,
    ResumoDuplicados, ResumoHash, ResumoVerificacao, TipoRelatorio,
};
pub use guardados::{
    AcaoGuardados, AchadoBusca, AlertaGuardados, ArquivoGuardado, AutorInfo, CapturaInfo,
    CausaFalha, ConfigGuardadosInfo, DadosGuardados, DetalhesPlataforma, EnvioDeArquivo,
    EstadoExtracao, EstadoGuardado, EstadoTranscricao, FalanteInfo, FalanteSugeridoPendente,
    FilaGuardados, GuardadoInfo, GuardadoResumo, LegendaInfo, OrigemAchado,
    ResumoProcessamentoGuardados, SugestaoDeFalante,
};
pub use hash::{HashCompleto, HashInvalido};
pub use ids::{ArquivoId, DispositivoId, ExecucaoId, GrupoId, MarcacaoId, PastaId, VolumeId};
pub use jobs::{EstadoJob, EventoAgente, JobInfo, OrigemJob, TipoJob, VisaoJobs, job_em_foco};
pub use lixeira::{
    AcaoLixeira, FRASE_ENTENDIMENTO, ItemDescartado, ItemLixeira, ItemMovido, ItemRecusado,
    NOME_LIXEIRA, ResultadoLixeira,
};
pub use painel::{EntradaPainel, Onde, PainelJob};
pub use parametros::{
    DefParametro, PARAMETROS, ParametroVivo, Vigencia, def_parametro, validar_parametro,
};
pub use plataforma::{ErroPlataforma, Mecanismos, Plataforma, SistemaOperacional};
pub use progresso::{
    FaseInventario, LeituraEmCurso, PassoAbertura, Progresso, ProgressoConteineres,
    ProgressoDiscoHash, ProgressoHash, ProgressoInventario, TipoPasso,
};
pub use reconciliacao::{EventoInfo, ResumoMonitorInfo, ResumoReconciliacao, SaudeMonitorInfo};
pub use tipos::{
    Autor, EstadoExecucao, EstadoMarcacao, EtapaVarredura, Finalidade, ModoVarredura,
    OrigemMarcacao, TipoMarcacao,
};
