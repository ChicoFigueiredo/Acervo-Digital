//! Contrato entre clientes (GUI, CLI, MCP) e o worker, único escritor do Catálogo.
//!
//! Todo cliente envia um [`Pedido`] (autor + [`Comando`]) e recebe uma [`Resposta`].
//! O transporte (socket local, etc.) não faz parte deste crate; só o formato.

use crate::ClasseVolume;
use crate::biblioteca::{
    AprovacaoHumana, CriterioPrioridade, DadosBiblioteca, EstadoCadastroInfo, EstadoFilaInfo,
    ItemDecisao, MotivoFila, PapelRegistro,
};
use crate::{
    ArquivoId, Autor, DadosRelatorio, DetalheGrupo, DispositivoId, EstadoExecucao, EtapaVarredura,
    EventoInfo, ExecucaoId, Finalidade, FormatoExportacao, GrupoDuplicados, GrupoId, MarcacaoId,
    MarcacaoInfo, ModoVarredura, NivelEspaco, OrdemDuplicados, ResultadoMarcacao, ResumoDuplicados,
    ResumoHash, ResumoMonitorInfo, ResumoReconciliacao, ResumoVerificacao, SaudeMonitorInfo, Senha,
    TipoDispositivo, TipoRelatorio, VolumeId,
};
use serde::{Deserialize, Serialize};

/// Embrulho de um [`Comando`] com quem o originou (gravado nas Marcações).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pedido {
    pub autor: Autor,
    pub comando: Comando,
}

/// Alvo de uma Marcação (ou de uma escolha de Cópia Principal).
///
/// * `Caminho` / `Arquivo`: um arquivo. Se o caminho for de um hard link, vale o arquivo físico.
/// * `Grupo`: Marcação de Backup = todas as cópias do grupo; Marcação para Deleção = todas as
///   cópias **menos a Cópia Principal**.
/// * `Volume` / `Pasta`: regra; vale para todos os arquivos sob o Volume ou a pasta.
///   `Volume` aceita id numérico, rótulo, ponto de montagem ou `platform_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "tipo", content = "valor", rename_all = "snake_case")]
pub enum Alvo {
    Caminho(String),
    Arquivo(ArquivoId),
    Grupo(GrupoId),
    Volume(String),
    Pasta(String),
}

/// Ação sobre o serviço em segundo plano (opt-in, A-14).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcaoServico {
    /// Só escreve a unidade e recarrega o systemd (não habilita nem inicia).
    Instalar,
    /// Instala (ou atualiza) a unidade, entrega o Catálogo ao serviço sem interromper abruptamente
    /// um agente já ativo (encerramento limpo: a execução fica `interrompida` e o serviço a
    /// retoma) e executa `enable --now`. `boot`: liga também o linger (sobe no boot).
    InstalarEAtivar {
        boot: bool,
    },
    Remover,
    Iniciar,
    Parar,
    /// Liga ou desliga a inicialização automática.
    Autostart {
        ativo: bool,
    },
    Reiniciar,
    /// Estado do serviço (instalado, autostart, ativo, PID, linger).
    Estado,
    /// Liga ou desliga o *linger* do usuário (`loginctl enable-linger`): o serviço de usuário
    /// passa a subir no boot e a sobreviver ao último logout. Ação explícita e separada.
    PersistirSemSessao {
        ativo: bool,
    },
}

/// Toda operação que o worker aceita.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "comando", rename_all = "snake_case")]
pub enum Comando {
    /// Lista Volumes conhecidos (conectados ou não).
    ListarVolumes,
    /// Inicia Full Scan ou Fast Scan sobre as Raízes (caminhos) dadas. No Fast Scan, sem
    /// Raízes, vale todas as Raízes já catalogadas cujo Volume está conectado.
    ///
    /// Ambos seguem com a etapa de Hash Completo (o Fast Scan só relê o que mudou), a
    /// reconstrução dos Grupos de Duplicados e a reavaliação das Marcações (que ficam
    /// Pendentes se o conteúdo mudou); `sem_hash` pula essas três etapas (inventário rápido).
    IniciarScan {
        modo: ModoVarredura,
        raizes: Vec<String>,
        #[serde(default)]
        sem_hash: bool,
        /// Lê pastas que negam acesso por um helper privilegiado (Polkit; opt-in, `--elevar`).
        #[serde(default)]
        elevar: bool,
        /// Só no Full Scan com hash, e só quando pedido: lê o conteúdo de **todos** os arquivos
        /// de novo, em vez de reaproveitar o hash dos que não mudaram (`--reler-tudo`).
        #[serde(default)]
        releitura_total: bool,
        /// Leitores simultâneos por disco no Hash Completo (1..=8); vence a flag do agente e o
        /// valor persistido.
        #[serde(default)]
        threads_por_disco: Option<u32>,
        /// Discos lendo ao mesmo tempo no Hash Completo (1..=16).
        #[serde(default)]
        max_discos: Option<u32>,
    },
    /// Pausa a execução indicada (ou a única em andamento).
    Pausar {
        execucao: Option<ExecucaoId>,
    },
    /// Retoma uma execução pausada.
    ///
    /// `threads_por_disco`/`max_discos` valem só para a retomada de execução gravada no
    /// Catálogo (a pausada em memória continua com os valores com que começou).
    Retomar {
        execucao: Option<ExecucaoId>,
        #[serde(default)]
        threads_por_disco: Option<u32>,
        #[serde(default)]
        max_discos: Option<u32>,
    },
    /// Cancela uma execução.
    Cancelar {
        execucao: Option<ExecucaoId>,
    },
    /// Lista os trabalhos do agente (em andamento e na fila), seja quem for que os iniciou.
    ListarJobs,
    /// Pausa o trabalho `job` (id do agente, como em `ListarJobs`).
    PausarJob {
        job: u64,
    },
    /// Retoma o trabalho pausado `job`.
    RetomarJob {
        job: u64,
    },
    /// Cancela o trabalho `job`, em andamento ou ainda na fila.
    CancelarJob {
        job: u64,
    },
    /// Pede ao agente em segundo plano que se reexecute no lugar (mesmo processo, binário atual
    /// do disco), com checkpoint do que estiver rodando. Só existe com agente.
    ReiniciarAgente,
    /// Consulta progresso das execuções.
    Status {
        execucao: Option<ExecucaoId>,
    },
    /// Lista Grupos de Duplicados, paginado por cursor (keyset). `volume` filtra grupos com
    /// ao menos uma cópia no Volume (id, rótulo, ponto de montagem); `tamanho_minimo` em bytes;
    /// `ordem` padrão = maior espaço recuperável primeiro.
    ListarDuplicados {
        volume: Option<String>,
        tamanho_minimo: Option<u64>,
        ordem: Option<OrdemDuplicados>,
        limite: Option<u32>,
        cursor: Option<String>,
    },
    /// Reconstrói os Grupos de Duplicados a partir dos hashes atuais e reavalia as Marcações
    /// (trabalho longo em Catálogos grandes; acompanha-se pelo progresso "Agrupando duplicados").
    ReconstruirDuplicados,
    /// Um Grupo de Duplicados com todas as cópias, Marcações e Cobertura.
    DetalharGrupo {
        grupo: GrupoId,
    },
    /// Troca manual da Cópia Principal do grupo; `arquivo: None` volta à escolha automática
    /// pela Prioridade de Volume. A escolha manual persiste entre reconstruções.
    DefinirCopiaPrincipal {
        grupo: GrupoId,
        arquivo: Option<Alvo>,
    },
    /// Cria Marcação de Backup (somente no Catálogo).
    MarcarBackup {
        alvo: Alvo,
    },
    /// Cria Marcação para Deleção (não apaga nem move nada).
    MarcarDelecao {
        alvo: Alvo,
    },
    /// Remove a Marcação do alvo (Marcação de arquivo, de grupo ou regra de Volume/pasta).
    Desmarcar {
        alvo: Alvo,
    },
    /// Confirma de novo uma Marcação Pendente, adotando o Hash Completo atual do arquivo.
    ConfirmarMarcacao {
        marcacao: MarcacaoId,
    },
    /// Define a Prioridade de Volume: Volumes ou pastas do mais ao menos prioritário. Cada item
    /// é id/rótulo/ponto de montagem de um Volume ou o caminho de uma pasta catalogada.
    DefinirPrioridadeVolume {
        ordem: Vec<String>,
    },
    /// Relatório de Cobertura, arquivos sem Cobertura, espaço recuperável ou Marcações.
    /// Com `saida` (`.csv` ou `.json`), grava o relatório inteiro nesse caminho (sem
    /// sobrescrever arquivo existente); sem `saida`, devolve uma página (`limite`/`cursor`).
    /// `nivel` só vale para `Espaco`.
    Relatorio {
        tipo: TipoRelatorio,
        nivel: Option<NivelEspaco>,
        limite: Option<u32>,
        cursor: Option<String>,
        saida: Option<String>,
    },
    /// Monitora as Raízes (todas as catalogadas, se vazio) com inotify, em primeiro plano, até o
    /// cancelamento (Ctrl-C). `reconciliar_a_cada_s`: Fast Scan periódico (padrão 1800 s;
    /// 0 desliga). Os eventos são dicas: cada lote dispara reconciliação pelo escritor único.
    Monitorar {
        raizes: Vec<String>,
        #[serde(default)]
        reconciliar_a_cada_s: Option<u64>,
        /// Não faz Hash Completo das mudanças (só o inventário).
        #[serde(default)]
        sem_hash: bool,
    },
    /// Últimos eventos persistidos (criado, alterado, removido, renomeado, lacunas...).
    Eventos {
        limite: Option<u32>,
    },
    /// Saúde do monitor e pendências de reconciliação.
    SaudeMonitor,
    /// Verificação de Integridade sobre as Raízes (todas, se vazio).
    VerificarIntegridade {
        raizes: Vec<String>,
        #[serde(default)]
        threads_por_disco: Option<u32>,
        #[serde(default)]
        max_discos: Option<u32>,
    },
    /// Paralelismo padrão do Hash Completo, persistido no Catálogo. Sem campos só consulta;
    /// com campos grava (1..=8 threads por disco, 1..=16 discos) para a próxima execução.
    ConfigHash {
        #[serde(default)]
        threads_por_disco: Option<u32>,
        #[serde(default)]
        max_discos: Option<u32>,
    },
    /// Parâmetros vivos de paralelismo e lote com seus valores. Resposta imediata (ADR 0009).
    ParametrosObter,
    /// Muda um parâmetro vivo (`nome` como em `ParametrosObter`). Resposta imediata; o trabalho em
    /// curso passa a obedecer a partir do próximo item (ou do próximo trabalho, conforme a
    /// vigência do parâmetro).
    ParametroDefinir {
        nome: String,
        valor: u32,
    },
    /// Estado das três Chaves (Varredura, Leitura de Livros, IA). Resposta imediata, nunca
    /// espera na fila de trabalhos (ADR 0009).
    ChavesObter,
    /// Liga (`ligada`) ou pausa pelo usuário a Chave. Resposta imediata; o estado persiste no
    /// Catálogo e vale a partir do próximo ponto seguro do trabalho em curso.
    ChaveDefinir {
        chave: crate::Chave,
        ligada: bool,
    },
    /// Regra de Autopausa da Chave IA (ADR 0009): sem campos só consulta; com campos grava os
    /// limites no Catálogo e vale na hora. Resposta imediata.
    AutopausaConfig {
        #[serde(default)]
        ativa: Option<bool>,
        #[serde(default)]
        min_tokens_por_seg: Option<u32>,
        #[serde(default)]
        janela_min: Option<u32>,
        #[serde(default)]
        verificar_retomada_min: Option<u32>,
        #[serde(default)]
        vram_modelo_mib: Option<u64>,
    },
    /// Autopausa Térmica e descanso entre lotes (ADR 0013): sem campos só consulta (e devolve as
    /// temperaturas); com campos grava os limites no Catálogo e vale na hora.
    AutopausaTermicaConfig {
        #[serde(default)]
        ativa: Option<bool>,
        #[serde(default)]
        limite_cpu_c: Option<u32>,
        #[serde(default)]
        limite_gpu_c: Option<u32>,
        #[serde(default)]
        janela_media_s: Option<u32>,
        #[serde(default)]
        retomar_abaixo_c: Option<u32>,
        #[serde(default)]
        estabilidade_s: Option<u32>,
        #[serde(default)]
        incluir_varredura: Option<bool>,
        #[serde(default)]
        descanso_entre_lotes_ms: Option<u32>,
    },
    /// Gerencia o serviço em segundo plano.
    Servico {
        acao: AcaoServico,
    },
    /// Backup consistente do Catálogo (SQLite) para `destino`.
    BackupCatalogo {
        destino: String,
    },
    /// Move para a Lixeira do Volume (`<ponto de montagem>/DAG-Lixeira`) as cópias com Marcação
    /// para Deleção dos `alvos` (arquivo, caminho, pasta ou grupo), por `rename(2)` no mesmo
    /// Volume (ADR 0005). Nunca apaga nem sobrescreve.
    ///
    /// * Única Cópia só vai com `confirmacao_unica_copia`.
    /// * Pasta só vai se **todo** arquivo catalogado dentro dela tem Marcação para Deleção;
    ///   `marcar_tudo` é o passo explícito "marcar tudo e mover".
    /// * `simular`: só planeja (contagens, bytes, destino), sem tocar no disco nem no Catálogo.
    MoverParaLixeira {
        alvos: Vec<Alvo>,
        #[serde(default)]
        confirmacao_unica_copia: bool,
        #[serde(default)]
        marcar_tudo: bool,
        #[serde(default)]
        simular: bool,
    },
    /// Devolve Na Lixeira para o caminho de origem (nome novo com sufixo se estiver ocupado).
    RestaurarDaLixeira {
        alvos: Vec<Alvo>,
    },
    /// Lista o que está Na Lixeira (e quantos registros Descartados existem).
    ListarLixeira {
        limite: Option<u32>,
        cursor: Option<String>,
    },

    // ------------------------------------------------------------------------------------
    // Curadoria Bibliográfica (Fase B). Só o agente escreve; a Biblioteca Homologada é somente
    // leitura e nenhum comando daqui move ou apaga arquivos (ADR 0005, ADR 0008).
    // ------------------------------------------------------------------------------------
    /// Registra uma biblioteca Calibre. `homologada`: só lê. `a_classificar`: se o caminho não
    /// for uma biblioteca, o agente a cria (via `calibredb`, com as colunas da Homologada e
    /// `#dag_hash`/`#dag_confianca`); `caminho` vazio usa o destino da configuração.
    BibliotecaRegistrar {
        caminho: String,
        papel: PapelRegistro,
        #[serde(default)]
        nome: Option<String>,
    },
    /// Bibliotecas registradas, com contagens.
    BibliotecaListar,
    /// Perfil da biblioteca (id ou caminho): campos, vocabulário, estantes candidatas.
    BibliotecaPerfil {
        biblioteca: String,
    },
    /// Lê a Homologada em `mode=ro`, grava perfil, espelho e campos, liga formatos ao Catálogo
    /// por caminho, importa os hashes BLAKE3 existentes e prova (instantâneo antes/depois) que
    /// nada mudou. Trabalho longo.
    BibliotecaSincronizar {
        biblioteca: String,
    },
    /// Arquivos do Catálogo fora da Homologada com mesmo hash+tamanho de um Formato homologado
    /// (WOW-01/02), por livro e por bytes, com a decisão de descarte (só exibida).
    BibliotecaDuplicatas {
        #[serde(default)]
        raiz: Option<String>,
        #[serde(default)]
        limite: Option<u32>,
        #[serde(default)]
        cursor: Option<String>,
    },
    /// Duplicatas exatas já gravadas no Catálogo (candidatos abertos), do maior grupo em bytes
    /// para o menor, com cursor `bytes:id`. Só leitura: não recalcula nem emite alertas; abre na
    /// hora, sem esperar o trabalho longo de `BibliotecaDuplicatas`.
    BibliotecaDuplicatasGravadas {
        #[serde(default)]
        raiz: Option<String>,
        #[serde(default)]
        limite: Option<u32>,
        #[serde(default)]
        cursor: Option<String>,
    },
    /// Enfileira os livros sob as Raízes (extensões bibliográficas) com prioridade por tamanho,
    /// suspeita de duplicidade e novidade.
    BibliotecaEnfileirar {
        raizes: Vec<String>,
        #[serde(default)]
        motivo: Option<MotivoFila>,
    },
    /// Fila persistente.
    BibliotecaFila {
        #[serde(default)]
        estado: Option<EstadoFilaInfo>,
        #[serde(default)]
        limite: Option<u32>,
        #[serde(default)]
        cursor: Option<String>,
    },
    /// Recalcula a prioridade de todos os jobs pendentes pelo `criterio` (os em andamento e os
    /// concluídos não mudam).
    BibliotecaPriorizar {
        criterio: CriterioPrioridade,
    },
    /// Devolve à fila só os jobs em `estado` (`excecao` ou `falhou`) cujo erro contém
    /// `erro_contem`; `simular` só conta. Só mexe no estado dos jobs, nunca nos arquivos.
    BibliotecaReenfileirar {
        estado: EstadoFilaInfo,
        #[serde(default)]
        erro_contem: Option<String>,
        #[serde(default)]
        simular: bool,
    },
    /// Processa a fila (job longo, pausável, cancelável, retomável). `ia`: consulta a IA local
    /// quando configurada.
    BibliotecaProcessar {
        #[serde(default)]
        limite: Option<u32>,
        #[serde(default)]
        ia: bool,
    },
    /// Itens pendentes de revisão, lado a lado.
    BibliotecaRevisao {
        #[serde(default)]
        limite: Option<u32>,
        #[serde(default)]
        cursor: Option<String>,
    },
    /// Aceita, corrige ou rejeita sugestões em lote (B-12). Nunca escreve na Homologada.
    BibliotecaDecidir {
        itens: Vec<ItemDecisao>,
        #[serde(default)]
        lote: Option<String>,
    },
    /// Desfaz um lote de decisões.
    BibliotecaDesfazer {
        lote: String,
    },
    /// Cadastra na A Classificar (via `calibredb`) os arquivos aprovados; idempotente por
    /// `dag:<hash>`. Com o Calibre/servidor no ar devolve `calibre_ocupado`.
    BibliotecaCadastrar {
        itens: Vec<i64>,
    },
    /// Livros da A Classificar (cadastros) e os prontos para cadastrar. Somente leitura.
    BibliotecaCadastros {
        #[serde(default)]
        estado: Option<EstadoCadastroInfo>,
        #[serde(default)]
        limite: Option<u32>,
        #[serde(default)]
        cursor: Option<String>,
    },
    /// Leva um cadastro aprovado da A Classificar à Homologada (B-24). Exige `aprovacao` de
    /// pessoa (GUI/CLI); o MCP só pode propor (sem `aprovacao`).
    BibliotecaHomologar {
        item: i64,
        #[serde(default)]
        aprovacao: Option<AprovacaoHumana>,
    },
    /// Alertas bibliográficos (padrão: só os não vistos).
    BibliotecaAlertas {
        #[serde(default)]
        nao_vistos: bool,
        #[serde(default)]
        limite: Option<u32>,
        #[serde(default)]
        cursor: Option<String>,
    },
    /// Marca alertas como vistos.
    BibliotecaMarcarVisto {
        ids: Vec<i64>,
    },
    /// Novidades da biblioteca desde um instante (segundos Unix; padrão: 24 h) (WOW-10).
    BibliotecaResumo {
        #[serde(default)]
        desde: Option<i64>,
    },
    /// A Sessão de Curadoria aberta (ou a última fechada) com as últimas `horas` de ritmo
    /// (padrão: 24). Responde na hora, sem esperar a curadoria.
    BibliotecaSessao {
        #[serde(default)]
        horas: Option<u32>,
    },
    /// Espaço recuperável das duplicatas de livros, por Volume (B-15).
    BibliotecaRelatorioEspaco {
        #[serde(default)]
        volume: Option<String>,
    },
    /// Verifica a Cobertura da Biblioteca Homologada e faz a restauração amostral por releitura
    /// e BLAKE3 (B-26/CA-B24). Só lê o acervo; grava o resultado no Catálogo.
    BibliotecaVerificarCobertura {
        biblioteca: String,
        /// Quantas cópias de backup reler por inteiro (padrão: 10).
        #[serde(default)]
        amostra: Option<u32>,
    },
    BibliotecaConfigObter,
    /// Altera a configuração (JSON mesclado sobre a atual: só os campos enviados mudam).
    BibliotecaConfigDefinir {
        alteracoes: serde_json::Value,
    },
    /// Guardados (ADR 0010): vídeos e posts compartilhados, com Tags e Transcrição.
    Guardados {
        acao: crate::guardados::AcaoGuardados,
    },
    /// Acesso Direto (ADR 0014): Aparelhos Pareados, Raízes Privadas, índice e Busca do Acervo.
    Acesso {
        acao: crate::acesso::AcaoAcesso,
    },
    /// Lê o conteúdo dos Contêineres pendentes (etapa "Conteúdo de contêineres"; trabalho longo).
    LerConteineres,
    /// Andamento da etapa de Contêineres e da Fila de Serviço.
    StatusConteineres,
    /// Itens da Fila de Serviço (por padrão só os abertos).
    ListarPedidos {
        #[serde(default)]
        incluir_encerrados: bool,
    },
    /// Resolve um Pedido de Senha: guarda a senha (cifrada, ligada ao Hash do Contêiner) e
    /// reenfileira o Contêiner. A senha nunca volta numa resposta.
    ResolverPedido {
        id: i64,
        senha: Senha,
    },
    /// Dispensa um item da Fila de Serviço (o Contêiner fica sem conteúdo catalogado).
    DispensarPedido {
        id: i64,
    },
    /// Reenfileira um Contêiner com Falha de Leitura ("tentar de novo").
    TentarDeNovo {
        id: i64,
    },
    /// Guarda uma senha no Cofre de Senhas para tentar em Contêineres cifrados.
    CofreAdicionar {
        rotulo: String,
        senha: Senha,
    },
    /// Rótulos do Cofre de Senhas (nunca os valores) e a situação do keyring.
    CofreListar,
    CofreRemover {
        id: i64,
    },
    /// Filhos diretos de uma pasta virtual dentro de um Contêiner catalogado.
    ExplorarConteiner {
        /// Caminho do arquivo Contêiner.
        conteiner: String,
        /// `ordem` do Membro aninhado em que entrar (`None` = raiz do Contêiner).
        #[serde(default)]
        pai_ordem: Option<i64>,
        /// Pasta virtual dentro do Contêiner, sem barra inicial (vazio = raiz).
        #[serde(default)]
        pasta: String,
        limite: Option<u32>,
        /// Último nome da página anterior.
        cursor: Option<String>,
    },
    /// Erros da varredura (padrão: a última execução terminada): totais por desfecho
    /// (esperado, aceito, aviso, erro), grupos por código e por pasta, e amostras.
    /// `codigo` e `pasta` (prefixo) filtram o que entra no resumo.
    ErrosDaVarredura {
        #[serde(default)]
        execucao: Option<ExecucaoId>,
        #[serde(default)]
        agrupar: Option<crate::erros::AgruparErros>,
        #[serde(default)]
        codigo: Option<String>,
        #[serde(default)]
        pasta: Option<String>,
        #[serde(default)]
        amostras: Option<u32>,
    },
    /// Regras embutidas, regras "Erros aceitos" do usuário e exclusões.
    ErrosRegras,
    /// Cria uma regra "Erros aceitos": `padrao` é um glob de caminho (ou pasta), `codigo` um
    /// código de erro (`*` ou ausente = qualquer). Vale também para execuções já terminadas
    /// (na exibição); não altera o estado gravado delas.
    ErrosAceitar {
        padrao: String,
        #[serde(default)]
        codigo: Option<String>,
        #[serde(default)]
        motivo: Option<String>,
    },
    /// Remove uma regra "Erros aceitos".
    ErrosRemover {
        id: i64,
    },
    /// Cria uma exclusão: o que casa o glob não é varrido (só vale nas próximas varreduras).
    Excluir {
        padrao: String,
        #[serde(default)]
        motivo: Option<String>,
    },
    /// Remove uma exclusão.
    ExclusaoRemover {
        id: i64,
    },
    /// Filhos diretos de `pasta` (ou as Raízes catalogadas, se `None`), do maior para o menor.
    /// `cursor` é o `proximo_cursor` opaco da página anterior.
    Explorar {
        pasta: Option<String>,
        limite: Option<u32>,
        cursor: Option<String>,
    },
}

/// Resumo de um Volume.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VolumeInfo {
    pub id: VolumeId,
    /// `None` quando o sistema não informa o Dispositivo Físico (ex.: overlay, tmpfs).
    pub dispositivo: Option<DispositivoId>,
    pub tipo_dispositivo: Option<TipoDispositivo>,
    pub fs_type: Option<String>,
    pub rotulo: Option<String>,
    pub ponto_montagem: Option<String>,
    pub conectado: bool,
    pub capacidade_bytes: Option<u64>,
    pub livre_bytes: Option<u64>,
    /// Natureza do volume; volumes antigos (sem o campo) contam como físicos.
    #[serde(default)]
    pub classe: ClasseVolume,
    /// Partição de sistema (`/boot/efi`...) de um disco real.
    #[serde(default)]
    pub sistema: bool,
}

/// Progresso de uma execução de varredura.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusExecucao {
    pub id: ExecucaoId,
    pub modo: ModoVarredura,
    pub estado: EstadoExecucao,
    pub etapa: Option<EtapaVarredura>,
    pub itens_processados: u64,
    pub erros: u64,
    /// Estado exato gravado no Catálogo (`concluida_com_erros`, `interrompida`...).
    pub estado_detalhe: String,
    pub raizes: Vec<String>,
    /// Segundos Unix.
    pub iniciada_em: i64,
    pub encerrada_em: Option<i64>,
    pub pastas: u64,
    pub arquivos: u64,
    pub especiais: u64,
    pub bytes_logicos: u64,
    pub ignorados: u64,
    /// Andamento do Hash Completo, quando a execução está (ou parou) nessa etapa.
    #[serde(default)]
    pub hash: Option<StatusHash>,
    /// Flag "continuar de onde parou": execução interrompida (queda, falta de energia ou
    /// encerramento do agente) que a retomada automática vai continuar ou já está continuando.
    #[serde(default)]
    pub retomando: bool,
}

/// Situação do Ponto de Confiança de uma Raiz.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusConfianca {
    pub raiz: String,
    pub volume: VolumeId,
    /// Segundos Unix; `Some` = só o monitoramento a mantém em dia.
    pub confiavel_em: Option<i64>,
    pub perdida_em: Option<i64>,
    pub motivo_perda: Option<String>,
}

/// Andamento da etapa de Hash Completo lido da fila persistente: contagens de leituras físicas
/// (um hard link com vários caminhos conta uma vez) e bytes, por disco e no total.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusHash {
    /// Há leitura de bytes recente (batimento de arquivo grande) ou arquivo concluído recente na
    /// fila; com o agente respondendo, vale o trabalho em memória. Falso: pausada, cancelada ou
    /// processo morto; `dag scan --retomar <id>` continua de onde parou.
    pub em_andamento: bool,
    pub arquivos_hasheados: u64,
    pub arquivos_pendentes: u64,
    pub arquivos_com_erro: u64,
    pub bytes_hasheados: u64,
    pub bytes_pendentes: u64,
    /// Vazão recente (média do último minuto), em bytes por segundo.
    pub bytes_por_seg: Option<u64>,
    pub discos: Vec<StatusDiscoHash>,
}

/// Andamento do hash em um Dispositivo Físico (volumes sem dispositivo conhecido aparecem um por
/// linha).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusDiscoHash {
    pub disco: String,
    pub volumes: Vec<i64>,
    pub arquivos_hasheados: u64,
    pub arquivos_pendentes: u64,
    pub arquivos_com_erro: u64,
    pub bytes_hasheados: u64,
    pub bytes_pendentes: u64,
    /// Arquivos grandes em leitura agora (batimento gravado na fila ou, com o agente respondendo,
    /// o progresso em memória).
    #[serde(default)]
    pub lendo: Vec<crate::LeituraEmCurso>,
}

/// Totais do Catálogo (soma dos agregados por Volume da última varredura de cada um).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumoCatalogo {
    pub volumes: u64,
    pub pastas: u64,
    pub arquivos: u64,
    pub bytes_logicos: u64,
    /// Arquivos do Catálogo que já têm hash (contagem de `hashes`).
    #[serde(default)]
    pub arquivos_com_hash: u64,
}

/// Pasta ou arquivo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TipoEntradaExploracao {
    Pasta,
    Arquivo,
}

/// Filho direto de uma pasta, para exploração.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntradaExploracao {
    pub tipo: TipoEntradaExploracao,
    pub nome: String,
    /// Pasta: soma recursiva; arquivo: tamanho lógico.
    pub bytes_logicos: u64,
    /// `None` = indisponível (ou pasta sem agregado).
    pub bytes_alocados: Option<u64>,
    /// Pasta: arquivos regulares na subárvore.
    pub arquivos: Option<u64>,
    /// Pasta: pastas na subárvore.
    pub pastas: Option<u64>,
    /// Arquivo: `arquivo`, `symlink`, `fifo`...
    pub kind: Option<String>,
    /// Arquivo: tipo MIME identificado (só por extensão neste incremento).
    pub mime: Option<String>,
    /// Arquivo: categoria do formato (`documento`, `imagem`...).
    pub categoria: Option<String>,
    pub finalidade: Option<Finalidade>,
    /// Pasta: `pendente`/`parcial`/`completo`/`desatualizado`.
    pub estado_agregado: Option<String>,
    /// Nanossegundos Unix.
    pub mtime_ns: Option<i64>,
}

/// Resposta do worker a um [`Comando`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "resposta", rename_all = "snake_case")]
pub enum Resposta {
    /// Comando executado, sem dados a devolver.
    Ok {
        mensagem: Option<String>,
    },
    /// `volumes`: reais (físicos, removíveis, rede), registrados no Catálogo.
    /// `ocultos`: imagem/virtuais (snap, loop, zram...), fora da visão padrão e do Catálogo
    /// (a menos que tenham sido varridos explicitamente); `id` 0 = não registrado.
    Volumes {
        volumes: Vec<VolumeInfo>,
        #[serde(default)]
        ocultos: Vec<VolumeInfo>,
    },
    ExecucaoIniciada {
        execucao: ExecucaoId,
    },
    Status {
        execucoes: Vec<StatusExecucao>,
        catalogo: ResumoCatalogo,
        /// Saúde do monitor e reconciliação pendente.
        #[serde(default)]
        monitor: Option<SaudeMonitorInfo>,
        /// Ponto de Confiança por Raiz.
        #[serde(default)]
        confianca: Vec<StatusConfianca>,
    },
    /// Últimos eventos persistidos.
    Eventos {
        eventos: Vec<EventoInfo>,
    },
    SaudeMonitor {
        saude: SaudeMonitorInfo,
    },
    /// Monitoramento encerrado (Ctrl-C).
    MonitorEncerrado {
        resumo: ResumoMonitorInfo,
    },
    /// Varredura síncrona terminada (ou cancelada: retomável).
    ScanConcluido {
        execucao: ExecucaoId,
        /// `concluida`, `concluida_com_avisos`, `concluida_com_erros` ou `cancelada`.
        desfecho: String,
        pastas: u64,
        arquivos: u64,
        especiais: u64,
        bytes_logicos: u64,
        ignorados: u64,
        erros: u64,
        duracao_ms: u64,
        /// Etapa de Hash Completo (ausente com `sem_hash`).
        #[serde(default)]
        hash: Option<ResumoHash>,
        /// Reconstrução de duplicados e reavaliação de Marcações (ausente com `sem_hash`).
        #[serde(default)]
        duplicados: Option<ResumoDuplicados>,
        /// Só no Fast Scan: novos, alterados, reaproveitados, renomeados e removidos.
        #[serde(default)]
        reconciliacao: Option<ResumoReconciliacao>,
    },
    Explorar {
        /// Caminho explorado; `None` = Raízes.
        pasta: Option<String>,
        entradas: Vec<EntradaExploracao>,
        proximo_cursor: Option<String>,
    },
    Duplicados {
        grupos: Vec<GrupoDuplicados>,
        /// Grupos que casam com o filtro (todas as páginas).
        total: u64,
        proximo_cursor: Option<String>,
    },
    Grupo {
        detalhe: DetalheGrupo,
    },
    /// Andamento da etapa de Contêineres.
    Conteineres {
        status: crate::StatusConteineres,
    },
    /// Itens da Fila de Serviço.
    Pedidos {
        pedidos: Vec<crate::PedidoInfo>,
    },
    /// Rótulos do Cofre de Senhas (nunca os valores).
    Cofre {
        situacao: crate::SituacaoCofre,
        itens: Vec<crate::ItemCofre>,
    },
    /// Conteúdo de uma pasta virtual de um Contêiner.
    Membros {
        conteiner: String,
        entradas: Vec<crate::EntradaMembroInfo>,
        proximo_cursor: Option<String>,
    },
    /// Marcação criada ou confirmada.
    Marcacao {
        resultado: ResultadoMarcacao,
    },
    /// Marcações removidas por `Desmarcar`.
    Desmarcado {
        removidas: Vec<MarcacaoInfo>,
    },
    /// Uma página de relatório.
    Relatorio {
        dados: DadosRelatorio,
        proximo_cursor: Option<String>,
    },
    /// Relatório gravado em `caminho`.
    RelatorioExportado {
        tipo: TipoRelatorio,
        caminho: String,
        formato: FormatoExportacao,
        linhas: u64,
    },
    Verificacao {
        resumo: ResumoVerificacao,
    },
    /// Trabalhos do agente (em andamento e na fila).
    Jobs {
        jobs: Vec<crate::JobInfo>,
    },
    /// Paralelismo do Hash Completo persistido (já com os padrões aplicados).
    ConfigHash {
        threads_por_disco: u32,
        max_discos: u32,
    },
    /// Parâmetros vivos (resposta de `ParametrosObter` e `ParametroDefinir`).
    Parametros {
        parametros: Vec<crate::ParametroVivo>,
    },
    /// Estado de todas as Chaves (resposta de `ChavesObter` e `ChaveDefinir`).
    Chaves {
        chaves: Vec<crate::StatusChave>,
    },
    /// Limites da Regra de Autopausa da IA (resposta de `AutopausaConfig`).
    Autopausa {
        config: crate::ConfigAutopausa,
    },
    /// Autopausa Térmica (resposta de `AutopausaTermicaConfig`): limites, últimas temperaturas
    /// lidas (`None`: sem sensor) e se alguma Chave está pausada pelo calor agora.
    AutopausaTermica {
        config: crate::ConfigAutopausaTermica,
        cpu_c: Option<u32>,
        gpu_c: Option<u32>,
        /// Média da CPU na janela (`None`: sem leituras).
        #[serde(default)]
        media_cpu_c: Option<u32>,
        /// Média da GPU na janela (`None`: sem leituras).
        #[serde(default)]
        media_gpu_c: Option<u32>,
        pausando: bool,
    },
    /// Resultado de mover ou restaurar (ou da simulação).
    Lixeira {
        resultado: crate::ResultadoLixeira,
    },
    /// O que está Na Lixeira.
    ListaLixeira {
        itens: Vec<crate::ItemLixeira>,
        /// Itens Na Lixeira (todas as páginas) e a soma dos bytes.
        total: u64,
        bytes: u64,
        /// Registros Descartados no histórico.
        descartados: u64,
        /// Últimos Descartados (amostra).
        #[serde(default)]
        ultimos_descartados: Vec<crate::ItemDescartado>,
        proximo_cursor: Option<String>,
    },
    /// Erros de uma varredura (ver `Comando::ErrosDaVarredura`).
    ErrosDaVarredura {
        resumo: crate::erros::ResumoErros,
    },
    /// Regras de classificação e exclusões.
    ErrosRegras {
        embutidas: Vec<crate::erros::RegraEmbutidaInfo>,
        aceitas: Vec<crate::erros::RegraAceita>,
        exclusoes: Vec<crate::erros::ExclusaoUsuario>,
    },
    /// Resposta da Curadoria Bibliográfica (ver [`DadosBiblioteca`]).
    Biblioteca {
        dados: DadosBiblioteca,
    },
    /// Resposta dos Guardados (ver [`DadosGuardados`](crate::guardados::DadosGuardados)).
    Guardados {
        dados: crate::guardados::DadosGuardados,
    },
    /// Resposta do Acesso Direto (ver [`DadosAcesso`](crate::acesso::DadosAcesso)).
    Acesso {
        dados: crate::acesso::DadosAcesso,
    },
    /// Falha; `codigo` é estável para máquinas, `mensagem` é para humanos.
    Erro {
        codigo: String,
        mensagem: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ida_e_volta(c: &Comando) {
        let j = serde_json::to_string(c).unwrap();
        assert_eq!(&serde_json::from_str::<Comando>(&j).unwrap(), c);
    }

    #[test]
    fn comandos_serializam_e_voltam() {
        for c in [
            Comando::ListarVolumes,
            Comando::MoverParaLixeira {
                alvos: vec![Alvo::Pasta("/x".into()), Alvo::Arquivo(ArquivoId(3))],
                confirmacao_unica_copia: true,
                marcar_tudo: false,
                simular: true,
            },
            Comando::RestaurarDaLixeira {
                alvos: vec![Alvo::Arquivo(ArquivoId(3))],
            },
            Comando::ListarLixeira {
                limite: Some(5),
                cursor: None,
            },
            Comando::IniciarScan {
                modo: ModoVarredura::FastScan,
                raizes: vec!["/tmp".into()],
                sem_hash: true,
                elevar: false,
                releitura_total: false,
                threads_por_disco: Some(2),
                max_discos: None,
            },
            Comando::ConfigHash {
                threads_por_disco: Some(3),
                max_discos: Some(4),
            },
            Comando::Retomar {
                execucao: None,
                threads_por_disco: None,
                max_discos: Some(1),
            },
            Comando::ListarDuplicados {
                volume: Some("SSD".into()),
                tamanho_minimo: Some(10),
                ordem: Some(OrdemDuplicados::Tamanho),
                limite: Some(5),
                cursor: None,
            },
            Comando::DefinirCopiaPrincipal {
                grupo: GrupoId(2),
                arquivo: Some(Alvo::Arquivo(ArquivoId(4))),
            },
            Comando::MarcarDelecao {
                alvo: Alvo::Grupo(GrupoId(1)),
            },
            Comando::MarcarBackup {
                alvo: Alvo::Volume("HD-Externo".into()),
            },
            Comando::Desmarcar {
                alvo: Alvo::Pasta("/a/b".into()),
            },
            Comando::ConfirmarMarcacao {
                marcacao: MarcacaoId(7),
            },
            Comando::Relatorio {
                tipo: TipoRelatorio::Espaco,
                nivel: Some(NivelEspaco::Pasta),
                limite: None,
                cursor: None,
                saida: Some("/tmp/r.csv".into()),
            },
            Comando::Pausar { execucao: None },
            Comando::ParametrosObter,
            Comando::ParametroDefinir {
                nome: "ia.lote".into(),
                valor: 4,
            },
            Comando::ChavesObter,
            Comando::ChaveDefinir {
                chave: crate::Chave::Ia,
                ligada: false,
            },
            Comando::AutopausaConfig {
                ativa: Some(true),
                min_tokens_por_seg: Some(15),
                janela_min: None,
                verificar_retomada_min: Some(5),
                vram_modelo_mib: None,
            },
            Comando::AutopausaTermicaConfig {
                ativa: None,
                limite_cpu_c: Some(82),
                limite_gpu_c: None,
                janela_media_s: Some(90),
                retomar_abaixo_c: None,
                estabilidade_s: Some(60),
                incluir_varredura: Some(false),
                descanso_entre_lotes_ms: Some(0),
            },
            Comando::ErrosDaVarredura {
                execucao: Some(ExecucaoId(7)),
                agrupar: Some(crate::erros::AgruparErros::Pasta),
                codigo: None,
                pasta: Some("/a".into()),
                amostras: Some(3),
            },
            Comando::ErrosAceitar {
                padrao: "~/.cache".into(),
                codigo: Some("hash_ausente".into()),
                motivo: None,
            },
            Comando::MarcarBackup {
                alvo: Alvo::Caminho("/a".into()),
            },
            Comando::Desmarcar {
                alvo: Alvo::Arquivo(ArquivoId(3)),
            },
            Comando::Servico {
                acao: AcaoServico::Autostart { ativo: true },
            },
            Comando::Servico {
                acao: AcaoServico::PersistirSemSessao { ativo: false },
            },
            Comando::Servico {
                acao: AcaoServico::Estado,
            },
            Comando::Servico {
                acao: AcaoServico::InstalarEAtivar { boot: true },
            },
            Comando::Servico {
                acao: AcaoServico::Reiniciar,
            },
            Comando::BackupCatalogo {
                destino: "/b".into(),
            },
            Comando::Explorar {
                pasta: Some("/a".into()),
                limite: Some(10),
                cursor: None,
            },
            Comando::BibliotecaRegistrar {
                caminho: "/l".into(),
                papel: PapelRegistro::AClassificar,
                nome: None,
            },
            Comando::BibliotecaProcessar {
                limite: Some(3),
                ia: true,
            },
            Comando::BibliotecaHomologar {
                item: 4,
                aprovacao: Some(AprovacaoHumana {
                    quem: "Chico".into(),
                    quando: None,
                    motivo: None,
                }),
            },
            Comando::BibliotecaConfigDefinir {
                alteracoes: serde_json::json!({"usar_unshare": true}),
            },
            Comando::BibliotecaSessao { horas: Some(12) },
            Comando::BibliotecaPriorizar {
                criterio: CriterioPrioridade::Tamanho,
            },
            Comando::BibliotecaReenfileirar {
                estado: EstadoFilaInfo::Excecao,
                erro_contem: Some("djvulibre".into()),
                simular: true,
            },
        ] {
            ida_e_volta(&c);
        }
    }

    #[test]
    fn formato_estavel() {
        let c = Comando::IniciarScan {
            modo: ModoVarredura::FullScan,
            raizes: vec!["/x".into()],
            sem_hash: false,
            elevar: false,
            releitura_total: false,
            threads_por_disco: None,
            max_discos: None,
        };
        let v: serde_json::Value = serde_json::to_value(&c).unwrap();
        assert_eq!(v["comando"], "iniciar_scan");
        assert_eq!(v["modo"], "full_scan");
        // `sem_hash` é opcional no JSON (compatível com clientes antigos).
        let antigo: Comando = serde_json::from_str(
            r#"{"comando":"iniciar_scan","modo":"full_scan","raizes":["/x"]}"#,
        )
        .unwrap();
        assert_eq!(antigo, c);
        let m = Comando::MarcarBackup {
            alvo: Alvo::Volume("SSD".into()),
        };
        let v: serde_json::Value = serde_json::to_value(&m).unwrap();
        assert_eq!(v["comando"], "marcar_backup");
        assert_eq!(v["alvo"]["tipo"], "volume");
    }

    #[test]
    fn resposta_e_pedido_serializam() {
        let r = Resposta::Erro {
            codigo: "x".into(),
            mensagem: "y".into(),
        };
        let j = serde_json::to_string(&r).unwrap();
        assert_eq!(serde_json::from_str::<Resposta>(&j).unwrap(), r);
        let p = Pedido {
            autor: Autor::Mcp,
            comando: Comando::Relatorio {
                tipo: TipoRelatorio::Marcacoes,
                nivel: None,
                limite: None,
                cursor: None,
                saida: None,
            },
        };
        let j = serde_json::to_string(&p).unwrap();
        assert_eq!(serde_json::from_str::<Pedido>(&j).unwrap(), p);
    }
}
