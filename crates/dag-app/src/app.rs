//! O `AppCasca` do DAG: estado da sessão (worker, leitor do Catálogo, estado de cada página),
//! ações do Ribbon, barra de status e despacho dos eventos do worker.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use bancada_casca::egui;
use bancada_casca::ids;
use bancada_casca::{
    Aba, Acao, AppCasca, Casca, ConfigCasca, Elo, Grupo, GrupoNavegacao, ItemNavegacao, Local,
    Notificacao, Rota, SegmentoStatus, Tom,
};
use dag_agent::{ErroAgente, caminho_catalogo_do_ambiente, caminho_do_lock};
use dag_core::painel::{ContagemInventario, TotaisCatalogoPainel};
use dag_core::{
    Comando, EntradaPainel, JobInfo, ModoVarredura, Onde, OrigemJob, PainelJob, Resposta,
    StatusChave, TipoJob, VolumeDescoberto,
};
use dag_scanner::EstadoControle;
use dag_store::consulta_gui::{self, TotaisCatalogo};

use crate::confirmacao::{AcaoMarcacao, AlvoAcao, planejar};
use crate::formato::{bytes_humanos, inteiro_pt_br};
use crate::leitor::{Acordador, Carga, Leitor, erro};
use crate::paginas::{
    self, DefPagina, analise, configuracoes, discos, duplicados, explorador, fila, varredura,
};
use crate::progresso::{AndamentoHash, FaseScan, ProgressoScan, restante_estimado, taxa_do_hash};
use crate::selecao::Classificacao;
use crate::worker::{ConfigWorker, Evento, ModoWorker, Worker};

const TOKENS: &str = include_str!("../dados/tokens.json");
const TEMAS: &str = include_str!("../dados/temas.json");
/// Tema da primeira execução; depois vale o gravado nas Preferências da casca.
const TEMA_PADRAO: &str = "salvia";

/// Motivo mostrado nas dicas das ações que ainda não existem.
pub const MOTIVO_FUTURO: &str = "Chega em um incremento posterior";
const MOTIVO_SEM_ESCRITA: &str = "Este processo não é o escritor do Catálogo";
const MOTIVO_SCAN_ATIVO: &str = "Há uma varredura em andamento";
const MOTIVO_RECONECTANDO: &str = "O agente está desconectado; a GUI está reconectando";

/// De quanto em quanto tempo os totais do Catálogo são relidos enquanto há um trabalho.
const INTERVALO_TOTAIS: Duration = Duration::from_secs(30);

/// Parâmetros do app.
#[derive(Debug, Clone)]
pub struct ConfigApp {
    pub caminho: PathBuf,
    /// Volumes fixos em vez da descoberta do sistema (testes; só no modo em processo).
    pub volumes_fixos: Option<Vec<VolumeDescoberto>>,
    /// Não usa o agente em segundo plano: a GUI abre o Catálogo em processo (`--sem-agente`,
    /// `DAG_SEM_AGENTE=1`, testes). O padrão é a GUI ser só cliente do agente (ADR 0004).
    pub sem_agente: bool,
    /// Socket do agente; `None` = o padrão (`$DAG_SOCKET`, `$XDG_RUNTIME_DIR`).
    pub socket: Option<PathBuf>,
    /// Arquivo de Preferências da casca (Tema, Densidade, Escala, Ribbon…); `None` não lê nem
    /// grava nada (testes). `do_ambiente` usa `~/.config/dag-app/casca.json`.
    pub preferencias: Option<PathBuf>,
}

impl ConfigApp {
    /// Catálogo padrão (`DAG_CATALOGO`, depois `$XDG_DATA_HOME/dag/catalogo.sqlite`); `--sem-agente`
    /// nos argumentos do processo (ou `DAG_SEM_AGENTE`) liga o modo em processo.
    ///
    /// # Errors
    /// Se não há como achar o diretório de dados.
    pub fn do_ambiente() -> Result<Self, ErroAgente> {
        let mut c = Self::com_caminho(caminho_catalogo_do_ambiente(None)?);
        c.sem_agente = std::env::args().any(|a| a == "--sem-agente");
        c.preferencias =
            bancada_casca::persistencia::caminho_padrao(dag_platform_linux::atalho::ID_APP);
        Ok(c)
    }

    /// Modo em processo (sem agente): a GUI abre o Catálogo ela mesma.
    #[must_use]
    pub fn em_processo(mut self) -> Self {
        self.sem_agente = true;
        self
    }

    #[must_use]
    pub fn com_caminho(caminho: PathBuf) -> Self {
        Self {
            caminho,
            volumes_fixos: None,
            sem_agente: dag_agent::sem_agente_do_ambiente(),
            socket: None,
            preferencias: None,
        }
    }
}

/// Para que serve um pedido em voo, para tratar a resposta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Proposito {
    Volumes,
    Scan {
        sem_hash: bool,
    },
    Marcacao(AcaoMarcacao),
    Exportar,
    /// Salvar o paralelismo do hash em Configurações.
    ConfigHash,
    /// Regras de erros aceitos e exclusões (página Varredura).
    Erros,
    /// Simulação do primeiro diálogo de mover para a Lixeira.
    LixeiraPrevia,
    /// Mover de verdade (depois dos dois diálogos).
    LixeiraMover,
    /// Restaurar da Lixeira.
    LixeiraRestaurar,
    /// Aceitar ou recusar Tag Sugerida de um Guardado.
    Guardados,
    /// Pedido da seção Biblioteca (consulta, escrita ou trabalho).
    Biblioteca(paginas::biblioteca::PropBib),
}

/// Varredura em andamento, vista pela GUI.
#[derive(Debug)]
pub struct ScanAtivo {
    pub pedido: u64,
    pub sem_hash: bool,
    pub inicio: Instant,
    pub progresso: Option<ProgressoScan>,
    /// Último progresso do hash (arquivos e bytes), vindo do agente.
    pub bytes_hash: Option<dag_core::ProgressoHash>,
    pub amostras_hash: Vec<(AndamentoHash, Duration)>,
    /// Etapa da recuperação ao abrir (retomada de execução interrompida, verificação); `Some`
    /// só no pseudo-pedido [`PEDIDO_ABERTURA`].
    pub abertura: Option<String>,
    /// O trabalho do agente que esta varredura é (quem o iniciou, estado, execução). `None` no
    /// modo em processo ou enquanto o pedido ainda não chegou ao agente.
    pub job: Option<JobInfo>,
    /// Passo estruturado da abertura (retomada, passada de verificação), quando há um.
    pub passo: Option<dag_core::PassoAbertura>,
}

/// Id do pseudo-pedido que representa a recuperação ao abrir (os pedidos reais começam em 1).
pub const PEDIDO_ABERTURA: u64 = 0;

impl ScanAtivo {
    #[must_use]
    pub fn novo(pedido: u64, sem_hash: bool) -> Self {
        Self {
            pedido,
            sem_hash,
            inicio: Instant::now(),
            progresso: None,
            bytes_hash: None,
            amostras_hash: Vec::new(),
            abertura: None,
            job: None,
            passo: None,
        }
    }

    /// Painel do que roda agora, em palavras simples (modo, etapa, onde, totais, discos).
    #[must_use]
    pub fn painel(
        &self,
        onde: Onde,
        pausado: bool,
        catalogo: Option<TotaisCatalogoPainel>,
    ) -> PainelJob {
        let tipo = match &self.job {
            Some(j) => Some(j.tipo),
            None if self.abertura.is_some() => Some(TipoJob::Abertura),
            None => Some(TipoJob::FullScan),
        };
        let mut e = EntradaPainel::vazia(onde);
        e.tipo = tipo;
        e.origem = self.job.as_ref().map(|j| j.origem);
        e.estado = self.job.as_ref().map(|j| j.estado);
        e.pausado = pausado;
        e.execucao = self
            .job
            .as_ref()
            .and_then(|j| j.execucao)
            .or_else(|| self.progresso.as_ref().map(|p| p.execucao));
        e.passo = self
            .passo
            .as_ref()
            .or(self.job.as_ref().and_then(|j| j.passo.as_ref()));
        e.etapa_texto = self.abertura.as_deref();
        e.sem_hash = self.sem_hash;
        e.hash = self.bytes_hash.as_ref();
        e.verificacao = tipo == Some(TipoJob::VerificacaoIntegridade);
        e.reconciliacao = tipo == Some(TipoJob::FastScan)
            || e.passo
                .is_some_and(|p| p.tipo == dag_core::TipoPasso::Verificacao);
        e.inventario = self.progresso.as_ref().map(|p| ContagemInventario {
            pastas: p.pastas,
            arquivos: p.arquivos,
            bytes: p.bytes_logicos,
            pendentes: p.pendentes,
            itens_por_s: p.itens_por_s,
            erros: p.erros,
            decorrido_ms: u64::try_from(p.decorrido.as_millis()).unwrap_or(u64::MAX),
        });
        e.decorrido_s = Some(match &self.job {
            Some(j) => u64::try_from(agora_s() - j.criado_em).unwrap_or(0),
            None => self.inicio.elapsed().as_secs(),
        });
        e.catalogo = catalogo;
        PainelJob::montar(&e)
    }

    /// Varredura de um trabalho que a GUI não pediu (CLI, MCP, abertura do agente...).
    fn do_job(job: JobInfo) -> Self {
        let mut s = Self::novo(PEDIDO_ABERTURA, false);
        s.job = Some(job);
        s
    }

    /// O progresso em foco é desta varredura? Uma varredura da GUI que ainda espera na fila do
    /// agente não deve mostrar o progresso do trabalho que está na frente dela.
    fn do_foco(&self, foco: Option<u64>) -> bool {
        match (&self.job, foco) {
            (Some(j), Some(f)) => j.id == f,
            _ => true,
        }
    }

    /// Quem iniciou, quando o agente informou e não foi a própria GUI.
    #[must_use]
    pub fn origem_externa(&self) -> Option<OrigemJob> {
        self.job
            .as_ref()
            .map(|j| j.origem)
            .filter(|o| *o != OrigemJob::Gui)
    }

    /// Fase atual do scanner, se já reportou alguma.
    #[must_use]
    pub fn fase(&self) -> Option<FaseScan> {
        self.progresso.as_ref().map(|p| p.fase)
    }

    /// Última contagem da fila de hash.
    #[must_use]
    pub fn andamento_hash(&self) -> Option<AndamentoHash> {
        self.amostras_hash.last().map(|a| a.0)
    }

    /// Arquivos por segundo do hash entre as duas últimas amostras.
    #[must_use]
    pub fn taxa_hash(&self) -> Option<f64> {
        let n = self.amostras_hash.len();
        (n >= 2)
            .then(|| taxa_do_hash(self.amostras_hash[n - 2], self.amostras_hash[n - 1]))
            .flatten()
    }

    #[must_use]
    pub fn restante_hash(&self) -> Option<Duration> {
        restante_estimado(&self.andamento_hash()?, self.taxa_hash())
    }
}

fn agora_s() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
}

/// Resumo da última varredura terminada nesta sessão.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumoScan {
    pub execucao: i64,
    pub desfecho: String,
    pub pastas: u64,
    pub arquivos: u64,
    pub bytes_logicos: u64,
    pub erros: u64,
    pub ignorados: u64,
    pub duracao_ms: u64,
    pub grupos_duplicados: Option<u64>,
    pub hasheados: Option<u64>,
}

/// O estado do app: tudo o que as páginas e a casca compartilham.
#[derive(Debug)]
pub struct AppDag {
    pub caminho: PathBuf,
    pub worker: Worker,
    pub leitor: Leitor,
    pub acordador: Acordador,
    /// Sobe a cada mudança no Catálogo; as páginas recarregam quando ela muda.
    pub geracao: u64,
    /// Notificações emitidas sem `egui::Context` à mão; a casca as recebe no quadro seguinte.
    pub notificacoes_pendentes: Vec<(Notificacao, Option<String>)>,
    /// Texto completo (técnico) das Notificações emitidas com Botão "Detalhes", por id da casca.
    detalhes_das_notificacoes: HashMap<u64, (String, String)>,
    /// Diálogo "Detalhes" aberto: assunto e texto completo.
    pub detalhes_abertos: Option<(String, String)>,
    pub pedidos: HashMap<u64, Proposito>,
    pub scan: Option<ScanAtivo>,
    /// Trabalho do agente em foco (o que o progresso recebido descreve).
    foco: Option<u64>,
    /// A conexão com o agente caiu e a GUI está reconectando.
    reconectando: bool,
    /// Página aberta no centro (a aba contextual do Ribbon segue ela).
    pagina_atual: Option<String>,
    /// Id do Tema em uso (lido do contexto a cada quadro), para marcar o seletor da aba Exibir.
    tema_ativo: String,
    /// Aviso de versão do agente ("agente desatualizado ..."), com o botão Reiniciar agente.
    aviso_versao: Option<String>,
    /// Nota neutra (dica da barra de status) com as versões da Bancada e do agente.
    versao_agente_dica: Option<String>,
    /// Versão para a qual o agente anunciou que vai reiniciar (até reconectar).
    reiniciando_para: Option<String>,
    pub ultimo_scan: Option<ResumoScan>,
    pub totais: Carga<TotaisCatalogo>,
    totais_geracao: u64,
    /// Quando os totais foram pedidos pela última vez (durante um trabalho, de tempos em tempos,
    /// para a contagem de arquivos com hash acompanhar).
    totais_pedidos_em: Option<Instant>,
    pub discos: discos::Estado,
    /// Classe dos volumes (física, imagem...), vinda de `ListarVolumes`.
    pub classificacao: Classificacao,
    classificacao_pedida: bool,
    /// Descoberta direta de volumes (thread própria, sem Catálogo nem worker).
    descoberta: Option<std::sync::mpsc::Receiver<Vec<dag_core::VolumeDescoberto>>>,
    pub varredura: varredura::Estado,
    pub explorador: explorador::Estado,
    pub analise: analise::Estado,
    pub duplicados: duplicados::Estado,
    pub lixeira: crate::lixeira::Estado,
    pub guardados: crate::guardados::Estado,
    pub fila: fila::Estado,
    pub configuracoes: configuracoes::Estado,
    /// Seção Biblioteca (Curadoria Bibliográfica).
    pub biblioteca: paginas::biblioteca::Estado,
    /// Últimas Chaves vistas (para avisar só quando uma entra em Autopausa ou erro).
    pub chaves_vistas: Vec<dag_core::StatusChave>,
    /// Cliques em `ChaveDefinir` ainda sem confirmação (a Chave mostra "Mudando").
    pub chaves_pendentes: Vec<crate::chaves::Pendente>,
}

impl AppDag {
    /// Sobe o worker e o leitor sobre o Catálogo de `cfg`.
    #[must_use]
    pub fn novo(cfg: ConfigApp) -> Self {
        let acordador = Acordador::default();
        // A classificação dos volumes não espera o worker (que pode estar horas numa retomada):
        // vem da descoberta do sistema, somente leitura.
        let mut classificacao = Classificacao::default();
        let descoberta = match &cfg.volumes_fixos {
            Some(v) => {
                classificacao.aprender_descobertos(v);
                None
            }
            None => {
                let (tx, rx) = std::sync::mpsc::channel();
                let ac = acordador.clone();
                let _ = std::thread::Builder::new()
                    .name("dag-descoberta".into())
                    .spawn(move || {
                        if let Ok(v) = dag_platform_linux::descobrir_volumes() {
                            let _ = tx.send(v);
                            ac.acordar();
                        }
                    });
                Some(rx)
            }
        };
        let has_fixos = cfg.volumes_fixos.is_some();
        let worker = Worker::iniciar(
            ConfigWorker {
                caminho: cfg.caminho.clone(),
                volumes_fixos: cfg.volumes_fixos,
                socket: cfg.socket,
                abertura: dag_agent::PoliticaAbertura::default(),
                // Volumes fixos só existem no modo em processo.
                sem_agente: cfg.sem_agente || has_fixos,
                lancamento: None,
            },
            acordador.clone(),
        );
        let leitor = Leitor::novo(cfg.caminho.clone(), acordador.clone());
        Self {
            caminho: cfg.caminho,
            worker,
            leitor,
            acordador,
            geracao: 1,
            notificacoes_pendentes: Vec::new(),
            detalhes_das_notificacoes: HashMap::new(),
            detalhes_abertos: None,
            pedidos: HashMap::new(),
            scan: None,
            foco: None,
            reconectando: false,
            pagina_atual: None,
            tema_ativo: TEMA_PADRAO.to_owned(),
            aviso_versao: None,
            versao_agente_dica: None,
            reiniciando_para: None,
            ultimo_scan: None,
            totais: Carga::default(),
            totais_geracao: 0,
            totais_pedidos_em: None,
            discos: discos::Estado::default(),
            classificacao,
            classificacao_pedida: false,
            descoberta,
            varredura: varredura::Estado::default(),
            explorador: explorador::Estado::default(),
            lixeira: crate::lixeira::Estado::default(),
            guardados: crate::guardados::Estado::default(),
            analise: analise::Estado::default(),
            duplicados: duplicados::Estado::default(),
            fila: fila::Estado::default(),
            configuracoes: configuracoes::Estado::default(),
            biblioteca: paginas::biblioteca::Estado::default(),
            chaves_vistas: Vec::new(),
            chaves_pendentes: Vec::new(),
        }
    }

    // ------------------------------------------------------------------ consultas de estado

    #[must_use]
    pub fn pode_escrever(&self) -> bool {
        self.worker.modo().pode_escrever()
    }

    #[must_use]
    pub fn scan_ativo(&self) -> bool {
        self.scan.is_some()
    }

    /// Por que uma escrita não pode ser feita agora; `None` se pode.
    #[must_use]
    pub fn motivo_sem_escrita(&self) -> Option<&'static str> {
        if self.reconectando {
            Some(MOTIVO_RECONECTANDO)
        } else if !self.pode_escrever() {
            Some(MOTIVO_SEM_ESCRITA)
        } else if self.scan_ativo() {
            Some(MOTIVO_SCAN_ATIVO)
        } else {
            None
        }
    }

    /// Salvar configurações só exige ser o escritor (durante uma varredura o worker grava ao
    /// terminar; o valor vale da próxima execução em diante).
    #[must_use]
    pub fn motivo_sem_escrita_config(&self) -> Option<&'static str> {
        if self.reconectando {
            Some(MOTIVO_RECONECTANDO)
        } else {
            (!self.pode_escrever()).then_some(MOTIVO_SEM_ESCRITA)
        }
    }

    /// Grava o paralelismo do hash (1..=8 threads por disco, 1..=16 discos).
    pub fn salvar_config_hash(&mut self, threads_por_disco: u32, max_discos: u32) {
        if let Some(m) = self.motivo_sem_escrita_config() {
            self.notificar("Configurações", Tom::Aviso, m);
            return;
        }
        self.enviar(
            Comando::ConfigHash {
                threads_por_disco: Some(threads_por_disco),
                max_discos: Some(max_discos),
            },
            Proposito::ConfigHash,
        );
    }

    #[must_use]
    pub fn estado_do_scan(&self) -> Option<EstadoControle> {
        self.scan.as_ref().and(self.worker.estado_controle())
    }

    // ------------------------------------------------------------------ ações sobre o worker

    /// Enfileira uma Notificação da casca (despachada no próximo quadro, onde há `egui::Context`).
    /// O texto visível fica com até 80 caracteres; o que passar disso, ou que for técnico, vai
    /// para o Botão "Detalhes".
    pub fn notificar(&mut self, assunto: &str, tom: Tom, texto: impl Into<String>) {
        self.notificar_erro(assunto, tom, "", texto);
    }

    /// Como [`Self::notificar`], com o código estável do erro do agente (traduz erros conhecidos).
    pub fn notificar_erro(
        &mut self,
        assunto: &str,
        tom: Tom,
        codigo: &str,
        texto: impl Into<String>,
    ) {
        let r = crate::mensagens::resumir(codigo, &texto.into());
        self.notificacoes_pendentes
            .push((Notificacao::nova(assunto, tom, r.curto), r.detalhes));
    }

    /// Notificação com a frase curta visível e o texto completo em "Detalhes".
    pub fn notificar_com_detalhes(
        &mut self,
        assunto: &str,
        tom: Tom,
        curto: impl Into<String>,
        detalhes: impl Into<String>,
    ) {
        let curto = curto.into();
        let detalhes = detalhes.into();
        let detalhes = (detalhes != curto).then_some(detalhes);
        self.notificacoes_pendentes
            .push((Notificacao::nova(assunto, tom, curto), detalhes));
    }

    /// Entrega à casca as Notificações enfileiradas.
    pub fn despachar_notificacoes(&mut self, ctx: &egui::Context) {
        for (mut n, detalhes) in self.notificacoes_pendentes.drain(..) {
            let assunto = n.assunto.clone();
            if detalhes.is_some() {
                n = n.botao(crate::mensagens::BOTAO_DETALHES, "Detalhes");
            }
            let id = bancada_casca::notificar(ctx, n);
            if let Some(d) = detalhes {
                self.detalhes_das_notificacoes.insert(id, (assunto, d));
            }
        }
    }

    /// Resposta a uma Notificação do app: o Botão "Detalhes" abre o texto completo.
    pub fn responder_notificacao(&mut self, resposta: &bancada_casca::notificacoes::Resposta) {
        use bancada_casca::notificacoes::TipoResposta;
        match &resposta.tipo {
            TipoResposta::Botao(b) if b == crate::mensagens::BOTAO_DETALHES => {
                self.detalhes_abertos = self
                    .detalhes_das_notificacoes
                    .get(&resposta.notificacao)
                    .cloned();
            }
            TipoResposta::Dispensada | TipoResposta::Expirou => {
                self.detalhes_das_notificacoes.remove(&resposta.notificacao);
            }
            TipoResposta::Botao(_) => {}
        }
    }

    /// Envia um comando ao worker e lembra para que serve.
    pub fn enviar(&mut self, comando: Comando, proposito: Proposito) -> u64 {
        let id = self.worker.enviar(comando);
        self.pedidos.insert(id, proposito);
        id
    }

    /// Dispara o Full Scan sobre as raízes escolhidas.
    pub fn iniciar_full_scan(&mut self, sem_hash: bool) {
        self.iniciar_scan(ModoVarredura::FullScan, sem_hash);
    }

    /// Dispara o Fast Scan sobre as raízes escolhidas.
    pub fn iniciar_fast_scan(&mut self) {
        self.iniciar_scan(ModoVarredura::FastScan, true);
    }

    /// Define as raízes como `raizes` e dispara a varredura (a partir da página Discos).
    pub fn varrer_raizes(&mut self, raizes: Vec<String>, modo: ModoVarredura) {
        for r in raizes {
            self.varredura.adicionar_raiz(r);
        }
        self.iniciar_scan(modo, modo == ModoVarredura::FastScan);
    }

    fn iniciar_scan(&mut self, modo: ModoVarredura, sem_hash: bool) {
        if let Some(m) = self.motivo_sem_escrita() {
            self.notificar("Varredura", Tom::Aviso, m);
            return;
        }
        let raizes = self.varredura.raizes.clone();
        if raizes.is_empty() {
            self.notificar(
                "Varredura",
                Tom::Aviso,
                "Escolha ao menos uma raiz para varrer.",
            );
            return;
        }
        let id = self.enviar(
            Comando::IniciarScan {
                modo,
                raizes,
                sem_hash,
                elevar: false,
                releitura_total: false,
                // Sem valor no pedido: vale o padrão persistido em Configurações.
                threads_por_disco: None,
                max_discos: None,
            },
            Proposito::Scan { sem_hash },
        );
        self.scan = Some(ScanAtivo::novo(id, sem_hash));
    }

    /// Retoma uma execução interrompida, pausada ou cancelada.
    pub fn retomar_execucao(&mut self, execucao: i64) {
        if let Some(m) = self.motivo_sem_escrita() {
            self.notificar("Varredura", Tom::Aviso, m);
            return;
        }
        let id = self.enviar(
            Comando::Retomar {
                execucao: Some(dag_core::ExecucaoId(execucao)),
                threads_por_disco: None,
                max_discos: None,
            },
            Proposito::Scan { sem_hash: false },
        );
        self.scan = Some(ScanAtivo::novo(id, false));
    }

    /// Linhas classificadas da página Discos (e quantas estão ocultas).
    #[must_use]
    pub fn linhas_de_discos(&self) -> (Vec<crate::selecao::LinhaDisco>, usize) {
        match self.discos.volumes.dado.as_deref() {
            Some(v) => {
                crate::selecao::montar_linhas(v, &self.classificacao, self.discos.mostrar_todos)
            }
            None => (Vec::new(), 0),
        }
    }

    /// Pede a classificação dos volumes uma vez por sessão (se puder escrever): sem ela a página
    /// Discos usa a classe presumida pelo filesystem.
    pub fn garantir_classificacao(&mut self) {
        if !self.classificacao_pedida && self.motivo_sem_escrita().is_none() {
            self.classificacao_pedida = true;
            self.enviar(Comando::ListarVolumes, Proposito::Volumes);
        }
    }

    pub fn atualizar_volumes(&mut self) {
        if let Some(m) = self.motivo_sem_escrita() {
            self.notificar("Discos", Tom::Aviso, m);
            return;
        }
        self.enviar(Comando::ListarVolumes, Proposito::Volumes);
    }

    /// Recarrega tudo o que vem do Catálogo.
    pub fn invalidar(&mut self) {
        self.geracao += 1;
    }

    /// Pausa ou retoma a varredura em andamento pela alça compartilhada.
    pub fn alternar_pausa(&mut self) {
        match self.worker.estado_controle() {
            Some(EstadoControle::Executando) => self.worker.pausar(),
            Some(EstadoControle::Pausado) => self.worker.continuar(),
            _ => {}
        }
    }

    // ------------------------------------------------------------------ eventos

    /// Processa o que chegou do worker e inicia leituras pendentes. Chamado todo quadro.
    pub fn processar_eventos(&mut self) {
        if let Some(rx) = &self.descoberta
            && let Ok(v) = rx.try_recv()
        {
            self.classificacao.aprender_descobertos(&v);
            self.descoberta = None;
        }
        for e in self.worker.drenar() {
            match e {
                Evento::Modo(m) => {
                    match &m {
                        ModoWorker::SomenteLeitura { motivo } => self.notificar_com_detalhes(
                            "Catálogo",
                            Tom::Aviso,
                            "Catálogo só para leitura: varreduras e marcações desabilitadas.",
                            format!(
                                "Somente leitura: {motivo}. Varreduras e marcações ficam desabilitadas."
                            ),
                        ),
                        ModoWorker::Falhou { motivo } => {
                            let curto = crate::mensagens::frase_do_erro("", motivo)
                                .unwrap_or("Não consegui abrir o catálogo.");
                            self.notificar_com_detalhes(
                                "Catálogo",
                                Tom::Perigo,
                                curto,
                                format!("O worker não abriu o Catálogo: {motivo}"),
                            );
                        }
                        ModoWorker::Reconectando { .. } => {
                            self.reconectando = true;
                            self.notificar(
                                "Agente",
                                Tom::Aviso,
                                "Desconectado, reconectando…",
                            );
                        }
                        ModoWorker::Servico if self.reconectando => {
                            self.reconectando = false;
                            self.notificar("Agente", Tom::Sucesso, "Reconectado.");
                        }
                        _ => {}
                    }
                    if matches!(m, ModoWorker::Servico | ModoWorker::Escritor) {
                        self.biblioteca.tudo_obsoleto();
                    }
                    self.invalidar();
                }
                Evento::Iniciado { .. } => {}
                Evento::Jobs(jobs) => self.aplicar_jobs(&jobs),
                Evento::JobFinalizado { job, resposta, .. } => {
                    // O que a GUI pediu chega pela resposta do pedido; o resto (CLI, MCP...) só por
                    // aqui.
                    let biblioteca = job.tipo == TipoJob::Biblioteca;
                    if biblioteca {
                        self.biblioteca.job_terminou();
                    }
                    let propria = job.origem == OrigemJob::Gui
                        && (biblioteca
                            || self
                                .scan
                                .as_ref()
                                .is_some_and(|s| s.pedido != PEDIDO_ABERTURA));
                    if !propria {
                        self.tratar_resposta(PEDIDO_ABERTURA, *resposta);
                    }
                    self.invalidar();
                }
                Evento::Monitor(_) | Evento::Confianca(_) | Evento::Parametros(_) => {}
                Evento::Chaves(novas) => self.chaves_atualizadas(&novas),
                Evento::Biblioteca(texto) => {
                    if let Some((tom, t)) = self.biblioteca.mensagem(&texto) {
                        self.notificar("Biblioteca", tom, t);
                    }
                }
                Evento::Versao(info) => {
                    let propria = dag_agent::IdentidadeBinario::propria();
                    // O agente reexecuta o `dag` instalado, não a Bancada: compara-se com o
                    // executável do agente no disco, nunca com o build da GUI.
                    let no_disco = info
                        .binario
                        .as_ref()
                        .and_then(|b| dag_agent::versao::Assinatura::ler(Path::new(&b.caminho)));
                    let situacao = dag_agent::comparar_instalado(&info, &propria, no_disco);
                    self.aviso_versao = situacao.aviso();
                    self.versao_agente_dica = info
                        .binario
                        .as_ref()
                        .map(|b| format!("Bancada {} · agente {}", propria.rotulo(), b.rotulo()));
                    if let Some(para) = self.reiniciando_para.take() {
                        self.notificar("Agente", Tom::Sucesso, format!("Atualizado para {para}."));
                    }
                    self.invalidar();
                }
                Evento::AgenteReiniciando { de, para } => {
                    self.notificar_com_detalhes(
                        "Agente",
                        Tom::Info,
                        "Reiniciando o agente; o trabalho em curso continua sozinho.",
                        format!(
                            "Reiniciando ({de} → {para}); o trabalho em curso continua sozinho."
                        ),
                    );
                    self.aviso_versao = None;
                    self.reiniciando_para = Some(para);
                    self.invalidar();
                }
                Evento::Abertura { texto, fim } => {
                    // A recuperação ao abrir é uma execução em andamento para a GUI: aparece em
                    // Varredura e na barra de status, e Pausar/Cancelar valem para ela.
                    if fim {
                        if self
                            .scan
                            .as_ref()
                            .is_some_and(|s| s.pedido == PEDIDO_ABERTURA)
                        {
                            self.scan = None;
                        }
                    } else {
                        let s = self
                            .scan
                            .get_or_insert_with(|| ScanAtivo::novo(PEDIDO_ABERTURA, false));
                        if s.pedido == PEDIDO_ABERTURA {
                            s.abertura = Some(texto.clone());
                        }
                    }
                    // Só o relatório final vira Notificação; o andamento aparece em Varredura e na
                    // barra de status (um Aviso por passo ficaria até ser dispensado).
                    if fim && !texto.is_empty() {
                        self.notificar("Abertura", Tom::Info, texto);
                    }
                    self.invalidar();
                }
                Evento::Progresso(p) => {
                    let foco = self.foco;
                    if let Some(s) = self.scan.as_mut().filter(|s| s.do_foco(foco)) {
                        s.progresso = Some(p);
                    }
                }
                Evento::Passo(p) => {
                    // Passo novo da abertura: o andamento do anterior (hash, inventário) não vale
                    // mais e nunca deve aparecer no passo seguinte.
                    let foco = self.foco;
                    let s = self
                        .scan
                        .get_or_insert_with(|| ScanAtivo::novo(PEDIDO_ABERTURA, false));
                    if s.do_foco(foco) {
                        s.progresso = None;
                        s.bytes_hash = None;
                        s.amostras_hash.clear();
                        s.passo = Some(p);
                    }
                }
                Evento::Hash(h) => {
                    let foco = self.foco;
                    if let Some(s) = self.scan.as_mut().filter(|s| s.do_foco(foco)) {
                        s.amostras_hash.push((
                            AndamentoHash {
                                total: h.arquivos_total,
                                concluidos: h.arquivos_feitos,
                            },
                            s.inicio.elapsed(),
                        ));
                        if s.amostras_hash.len() > 8 {
                            s.amostras_hash.remove(0);
                        }
                        s.bytes_hash = Some(h);
                    }
                }
                Evento::Resposta { id, resposta } => self.tratar_resposta(id, *resposta),
            }
        }
        let renovar = self.scan.is_some()
            && self
                .totais_pedidos_em
                .is_none_or(|t| t.elapsed() >= INTERVALO_TOTAIS);
        if self.totais_geracao != self.geracao || renovar {
            self.totais_geracao = self.geracao;
            self.totais_pedidos_em = Some(Instant::now());
            self.totais.pedir(
                self.leitor
                    .consultar(|c| consulta_gui::totais_do_catalogo(c).map_err(erro)),
            );
        }
        self.totais.atualizar();
    }

    /// Reflete os trabalhos do agente na varredura mostrada: a GUI vê o que qualquer cliente
    /// iniciou (e a abertura do próprio agente) e atribui à sua varredura o trabalho que ela pediu.
    fn aplicar_jobs(&mut self, jobs: &[JobInfo]) {
        let foco = dag_core::job_em_foco(jobs);
        self.foco = foco.map(|j| j.id);
        let visivel = |j: &&JobInfo| j.eh_varredura() || j.tipo == TipoJob::Abertura;
        let mut limpar = false;
        if let Some(s) = self.scan.as_mut() {
            if s.pedido == PEDIDO_ABERTURA {
                // Varredura de outro cliente: acompanha o trabalho em foco (ou some com ele).
                match foco.filter(visivel) {
                    Some(j) if s.job.as_ref().is_none_or(|a| a.id == j.id) => {
                        s.job = Some(j.clone());
                    }
                    Some(j) => *s = ScanAtivo::do_job(j.clone()),
                    None => limpar = true,
                }
            } else {
                // Varredura pedida por esta GUI: guarda o trabalho dela, na fila ou rodando.
                let meu = match &s.job {
                    Some(a) => jobs.iter().find(|j| j.id == a.id),
                    None => jobs
                        .iter()
                        .find(|j| j.origem == OrigemJob::Gui && j.eh_varredura()),
                };
                if let Some(j) = meu {
                    s.job = Some(j.clone());
                }
            }
        } else if let Some(j) = foco.filter(visivel) {
            let mut s = ScanAtivo::do_job(j.clone());
            if j.tipo == TipoJob::Abertura {
                s.abertura = Some(
                    j.etapa
                        .as_deref()
                        .and_then(|e| e.strip_prefix("abertura: "))
                        .unwrap_or("conferindo o Catálogo")
                        .to_string(),
                );
            }
            self.scan = Some(s);
        }
        if limpar {
            self.scan = None;
        }
        self.invalidar();
    }

    fn tratar_resposta(&mut self, id: u64, resposta: Resposta) {
        let proposito = self.pedidos.remove(&id);
        let era_scan = self.scan.as_ref().is_some_and(|s| s.pedido == id);
        if era_scan {
            self.scan = None;
        }
        match resposta {
            Resposta::Erro { codigo, mensagem } => {
                self.notificar_erro("Agente", Tom::Perigo, &codigo, mensagem.clone());
                if let Some(Proposito::Biblioteca(p)) = proposito {
                    for (tom, t) in self.biblioteca.falhou(p, &codigo, &mensagem) {
                        self.notificar("Biblioteca", tom, t);
                    }
                    self.invalidar();
                }
            }
            Resposta::Biblioteca { dados } => {
                let prop = match proposito {
                    Some(Proposito::Biblioteca(p)) => Some(p),
                    _ => None,
                };
                for (tom, t) in self.biblioteca.receber(dados, prop) {
                    self.notificar("Biblioteca", tom, t);
                }
                if let Some(cursor) = self.biblioteca.tomar_proxima_busca() {
                    self.enviar(
                        paginas::biblioteca::comandos::procurar_duplicatas(Some(cursor)),
                        Proposito::Biblioteca(paginas::biblioteca::PropBib::Acao(
                            paginas::biblioteca::AcaoBib::ProcurarDuplicatas,
                        )),
                    );
                }
                self.invalidar();
            }
            Resposta::Volumes { volumes, ocultos } => {
                let on = volumes.iter().filter(|v| v.conectado).count();
                self.notificar_com_detalhes(
                    "Discos",
                    Tom::Sucesso,
                    format!("{} volume(s) real(is), {on} conectado(s).", volumes.len()),
                    format!(
                        "{} volume(s) real(is), {on} conectado(s); {} de imagem/virtuais ocultos.",
                        volumes.len(),
                        ocultos.len()
                    ),
                );
                self.classificacao = Classificacao::de_resposta(&volumes, &ocultos);
                self.invalidar();
            }
            Resposta::ScanConcluido {
                execucao,
                desfecho,
                pastas,
                arquivos,
                bytes_logicos,
                ignorados,
                erros,
                duracao_ms,
                hash,
                duplicados,
                ..
            } => {
                let tom = match desfecho.as_str() {
                    "concluida" | "concluida_com_avisos" => Tom::Sucesso,
                    _ => Tom::Aviso,
                };
                let texto = match desfecho.as_str() {
                    "cancelada" => format!(
                        "Varredura #{} cancelada; pode ser retomada na tabela de execuções.",
                        execucao.0
                    ),
                    "concluida_com_erros" => {
                        format!(
                            "Varredura #{} concluída com erros reais (veja \"Erros da varredura\").",
                            execucao.0
                        )
                    }
                    "concluida_com_avisos" => format!(
                        "Varredura #{} concluída com avisos; nenhum erro real.",
                        execucao.0
                    ),
                    _ => format!("Varredura #{} concluída.", execucao.0),
                };
                self.notificar("Varredura", tom, texto);
                self.ultimo_scan = Some(ResumoScan {
                    execucao: execucao.0,
                    desfecho,
                    pastas,
                    arquivos,
                    bytes_logicos,
                    erros,
                    ignorados,
                    duracao_ms,
                    grupos_duplicados: duplicados.as_ref().map(|d| d.grupos),
                    hasheados: hash.as_ref().map(|h| h.hasheados),
                });
                self.invalidar();
            }
            Resposta::Marcacao { resultado } => {
                let mut t = format!(
                    "{} marcação(ões) registrada(s), {} já existiam.",
                    resultado.marcacoes.len(),
                    resultado.ja_marcadas
                );
                let curto = if resultado.unicas_copias_total > 0 {
                    format!(
                        "{} marcação(ões); atenção: {} arquivo(s) sem outra cópia.",
                        resultado.marcacoes.len(),
                        resultado.unicas_copias_total
                    )
                } else {
                    t.clone()
                };
                if resultado.unicas_copias_total > 0 {
                    t.push_str(&format!(
                        " ⚠ Única Cópia: {} arquivo(s) sem outra cópia no Catálogo (ex.: {}).",
                        resultado.unicas_copias_total,
                        resultado
                            .unicas_copias
                            .first()
                            .map_or("—", |a| a.caminho.as_str())
                    ));
                }
                for a in &resultado.avisos {
                    t.push(' ');
                    t.push_str(a);
                }
                let tom = if resultado.unicas_copias_total > 0 {
                    Tom::Aviso
                } else {
                    Tom::Sucesso
                };
                self.notificar_com_detalhes("Duplicados", tom, curto, t);
                self.biblioteca
                    .atualizar(&[paginas::biblioteca::Consulta::Duplicatas]);
                self.invalidar();
            }
            Resposta::Desmarcado { removidas } => {
                self.notificar(
                    "Duplicados",
                    Tom::Sucesso,
                    format!("{} marcação(ões) removida(s).", removidas.len()),
                );
                self.invalidar();
            }
            Resposta::Grupo { .. } => {
                if matches!(proposito, Some(Proposito::Marcacao(_))) {
                    self.notificar("Duplicados", Tom::Sucesso, "Cópia Principal definida.");
                }
                self.invalidar();
            }
            Resposta::ErrosRegras {
                aceitas, exclusoes, ..
            } => {
                self.notificar_com_detalhes(
                    "Varredura",
                    Tom::Sucesso,
                    format!(
                        "Regras atualizadas: {} erro(s) aceito(s), {} exclusão(ões).",
                        aceitas.len(),
                        exclusoes.len()
                    ),
                    format!(
                        "Regras atualizadas: {} erro(s) aceito(s), {} exclusão(ões) (as exclusões valem nas próximas varreduras).",
                        aceitas.len(),
                        exclusoes.len()
                    ),
                );
                self.invalidar();
            }
            Resposta::ConfigHash {
                threads_por_disco,
                max_discos,
            } => {
                self.notificar_com_detalhes(
                    "Configurações",
                    Tom::Sucesso,
                    format!(
                        "Hash: {threads_por_disco} thread(s) por disco, {max_discos} disco(s) em paralelo."
                    ),
                    format!(
                        "Hash: {threads_por_disco} thread(s) por disco, {max_discos} disco(s) em paralelo. Discos em paralelo valem na hora; threads por disco, a partir do próximo trabalho."
                    ),
                );
                self.invalidar();
            }
            Resposta::RelatorioExportado {
                caminho, linhas, ..
            } => {
                self.notificar_com_detalhes(
                    "Relatório",
                    Tom::Sucesso,
                    format!("Relatório gravado ({} linha(s)).", inteiro_pt_br(linhas)),
                    format!(
                        "Relatório gravado em {caminho} ({} linha(s)).",
                        inteiro_pt_br(linhas)
                    ),
                );
            }
            Resposta::Lixeira { resultado } => {
                if matches!(proposito, Some(Proposito::LixeiraPrevia)) {
                    if let Some(d) = self.lixeira.dialogo.as_mut() {
                        d.receber_previa(resultado);
                    }
                } else {
                    let tom = if resultado.recusados.is_empty() {
                        Tom::Sucesso
                    } else {
                        Tom::Aviso
                    };
                    self.notificar(
                        "Lixeira",
                        tom,
                        crate::lixeira::resumo_do_resultado(&resultado),
                    );
                    self.biblioteca.atualizar(&[
                        paginas::biblioteca::Consulta::Duplicatas,
                        paginas::biblioteca::Consulta::Espaco,
                    ]);
                    self.invalidar();
                }
            }
            Resposta::Guardados { dados } => {
                if let dag_core::DadosGuardados::Ok { mensagem } = dados {
                    self.notificar("Guardados", Tom::Sucesso, mensagem);
                }
                self.invalidar();
            }
            Resposta::Ok { mensagem } => {
                if let Some(m) = mensagem {
                    self.notificar("Agente", Tom::Sucesso, m);
                }
                self.invalidar();
            }
            _ => {}
        }
    }

    /// Trata o item escolhido num menu de contexto (mover, restaurar, abrir, copiar).
    pub fn tratar_escolha(&mut self, ctx: &egui::Context, escolha: crate::lixeira::Escolha) {
        use crate::lixeira::{
            ConfirmaMarca, Dialogo, ItemMenu, caminho_para_abrir, comando_marca, comando_restaurar,
        };
        let (item, alvo) = escolha;
        match item {
            ItemMenu::MoverParaLixeira | ItemMenu::RestaurarDaLixeira => {
                if let Some(m) = self.motivo_sem_escrita() {
                    self.notificar("Lixeira", Tom::Aviso, m);
                    return;
                }
                if item == ItemMenu::MoverParaLixeira {
                    let d = Dialogo::novo(alvo);
                    let cmd = d.comando_previa();
                    self.lixeira.dialogo = Some(d);
                    self.enviar(cmd, Proposito::LixeiraPrevia);
                } else {
                    self.enviar(
                        comando_restaurar(vec![alvo.alvo]),
                        Proposito::LixeiraRestaurar,
                    );
                }
            }
            ItemMenu::AbrirArquivo | ItemMenu::AbrirPasta | ItemMenu::AbrirNoGerenciador => {
                if let Some(p) = caminho_para_abrir(&alvo, item)
                    && let Err(e) = self.lixeira.abridor.abrir(&p)
                {
                    self.notificar("Arquivos", Tom::Aviso, e);
                }
            }
            ItemMenu::MarcarDelecao | ItemMenu::DesmarcarDelecao => {
                if let Some(m) = self.motivo_sem_escrita() {
                    self.notificar("Duplicados", Tom::Aviso, m);
                    return;
                }
                let marcar = item == ItemMenu::MarcarDelecao;
                if alvo.pasta {
                    // Pasta vale para todos os arquivos dentro: pede confirmação com a contagem.
                    self.lixeira.confirma_marca = Some(ConfirmaMarca { alvo, marcar });
                } else {
                    self.enviar(
                        comando_marca(&alvo, marcar),
                        Proposito::Marcacao(if marcar {
                            AcaoMarcacao::MarcarDelecao
                        } else {
                            AcaoMarcacao::Desmarcar
                        }),
                    );
                }
            }
            ItemMenu::CopiarCaminho => {
                if let Some(c) = alvo.caminho {
                    ctx.copy_text(c);
                }
            }
        }
    }

    // ------------------------------------------------------------------ ações do Ribbon

    /// Motivo de a ação estar desabilitada agora; `None` = habilitada.
    #[must_use]
    pub fn motivo_desabilitada(&self, id: &str) -> Option<String> {
        let futuro = || Some(MOTIVO_FUTURO.to_string());
        let m = |s: Option<&'static str>| s.map(str::to_string);
        match id {
            "inicio.abrir_catalogo"
            | "varredura.exclusoes"
            | "explorador.filtrar"
            | "explorador.exportar"
            | "analise.filtros" => futuro(),
            id if id.starts_with("biblioteca.") => {
                paginas::biblioteca::motivo_desabilitada(self, id)
            }
            id if id.starts_with("monitoramento.") => {
                Some("O monitoramento chega no incremento 5".into())
            }
            id if id.starts_with("configuracoes.") => futuro(),
            "varredura.fast_scan" => Some("Fast Scan chega no incremento 5".into()),
            "discos.detectar" => m(self.motivo_sem_escrita()),
            "lixeira.restaurar" => m(self.motivo_sem_escrita()).or_else(|| {
                self.lixeira
                    .marcados
                    .is_empty()
                    .then(|| "Marque ao menos um item na lista".to_string())
            }),
            "discos.usar_na_varredura" => self
                .discos
                .marcados
                .is_empty()
                .then(|| "Marque ao menos um volume na coluna Varrer".to_string()),
            "discos.incluir" => self
                .discos
                .montagem_selecionada()
                .is_none()
                .then(|| "Selecione um volume com ponto de montagem".to_string()),
            "varredura.full_scan" | "varredura.full_scan_sem_hash" => m(self.motivo_sem_escrita())
                .or_else(|| {
                    self.varredura
                        .raizes
                        .is_empty()
                        .then_some("Escolha ao menos uma raiz")
                        .map(str::to_string)
                }),
            "varredura.pausar" => (self.estado_do_scan() != Some(EstadoControle::Executando))
                .then(|| "Nenhuma varredura em execução".to_string()),
            "varredura.retomar" => (self.estado_do_scan() != Some(EstadoControle::Pausado))
                .then(|| "Nenhuma varredura pausada".to_string()),
            "varredura.cancelar" => {
                (!self.scan_ativo()).then(|| "Nenhuma varredura em andamento".to_string())
            }
            id if crate::chaves::chave_da_acao(id).is_some() => {
                crate::chaves::chave_da_acao(id).and_then(|c| self.motivo_chave_desabilitada(c))
            }
            "explorador.expandir" | "explorador.propriedades" => self
                .explorador
                .selecionada
                .is_none()
                .then(|| "Selecione uma pasta".to_string()),
            "guardados.abrir_link" => self
                .guardados
                .selecionado
                .is_none()
                .then(|| "Escolha um Guardado na lista".to_string()),
            "guardados.abrir_video" => self.guardados.motivo_sem_video(),
            "duplicados.reconstruir" => m(self.motivo_sem_escrita()),
            "duplicados.copia_principal"
            | "duplicados.marcar_backup"
            | "duplicados.marcar_delecao"
            | "duplicados.desmarcar" => m(self.motivo_sem_escrita()).or_else(|| {
                self.duplicados
                    .selecionado
                    .is_none()
                    .then(|| "Selecione um grupo".to_string())
            }),
            _ => None,
        }
    }

    /// Executa uma ação do Ribbon.
    pub fn executar_acao(&mut self, ctx: &egui::Context, id: &str) {
        if let Some(motivo) = self.motivo_desabilitada(id) {
            self.notificar("Ações", Tom::Aviso, motivo);
            return;
        }
        if paginas::biblioteca::executar_acao(self, ctx, id) {
            return;
        }
        let abrir = |rota: &str| bancada_casca::abrir(ctx, rota);
        match id {
            "inicio.nova_varredura" | "varredura.selecionar_raizes" => abrir("varredura"),
            id if ABRIR_PAGINA.iter().any(|(a, ..)| *a == id) => {
                if let Some((_, _, _, pagina)) = ABRIR_PAGINA.iter().find(|(a, ..)| *a == id) {
                    abrir(pagina);
                }
            }
            "inicio.atualizar" | "duplicados.grupos" => self.invalidar(),
            "discos.detectar" => self.atualizar_volumes(),
            "discos.propriedades" => self.discos.detalhes = !self.discos.detalhes,
            "discos.usar_na_varredura" => {
                let (linhas, _) = self.linhas_de_discos();
                let raizes =
                    crate::selecao::raizes_dos_selecionados(&linhas, &self.discos.marcados);
                for r in raizes {
                    self.varredura.adicionar_raiz(r);
                }
                abrir("varredura");
            }
            "discos.incluir" => {
                if let Some(m) = self.discos.montagem_selecionada() {
                    self.varredura.adicionar_raiz(m);
                    abrir("varredura");
                }
            }
            "varredura.full_scan" => self.iniciar_full_scan(false),
            "varredura.full_scan_sem_hash" => self.iniciar_full_scan(true),
            id if crate::chaves::chave_da_acao(id).is_some() => {
                if let Some(c) = crate::chaves::chave_da_acao(id) {
                    self.alternar_chave(c);
                }
            }
            "varredura.pausar" | "varredura.retomar" => self.alternar_pausa(),
            "varredura.cancelar" => self.worker.cancelar(),
            "explorador.expandir" => self.explorador.expandir_selecionada(&self.leitor),
            "explorador.recolher" => self.explorador.recolher_tudo(),
            "explorador.propriedades" => {
                self.explorador.propriedades = !self.explorador.propriedades;
            }
            "analise.tree_view" => self.analise.vista = analise::Vista::Tree,
            "analise.treemap" => self.analise.vista = analise::Vista::Treemap,
            "analise.por_volume" => self.analise.usar_modo(analise::ModoAnalise::Volume),
            "analise.por_computador" => self.analise.usar_modo(analise::ModoAnalise::Computador),
            "duplicados.copia_principal" => self.pedir_confirmacao(AcaoMarcacao::DefinirPrincipal),
            "duplicados.marcar_backup" => self.pedir_confirmacao(AcaoMarcacao::MarcarBackup),
            "duplicados.marcar_delecao" => self.pedir_confirmacao(AcaoMarcacao::MarcarDelecao),
            "duplicados.desmarcar" => self.pedir_confirmacao(AcaoMarcacao::Desmarcar),
            "lixeira.restaurar" => {
                let alvos = self.lixeira.alvos_marcados();
                self.lixeira.marcados.clear();
                self.enviar(
                    crate::lixeira::comando_restaurar(alvos),
                    Proposito::LixeiraRestaurar,
                );
            }
            "lixeira.atualizar" | "guardados.atualizar" => self.invalidar(),
            "guardados.abrir_link" => {
                if let Some(url) = self.guardados.url_selecionada() {
                    paginas::guardados::abrir_link(self, &url);
                }
            }
            "guardados.abrir_video" => paginas::guardados::abrir_video(self, 0.0),
            "lixeira.sobre" => self.notificar_com_detalhes(
                "Lixeira",
                Tom::Info,
                "O DAG nunca apaga: esvazie a DAG-Lixeira pelo gerenciador de arquivos.",
                "O DAG nunca apaga arquivos: para liberar espaço, esvazie a pasta DAG-Lixeira de \
                 cada Volume pelo gerenciador de arquivos.",
            ),
            "duplicados.reconstruir" => {
                self.enviar(Comando::ReconstruirDuplicados, Proposito::Exportar);
                self.notificar(
                    "Duplicados",
                    Tom::Info,
                    "Agrupando duplicados… (o agente avisa ao terminar)",
                );
            }
            "fila.atualizar" => self.invalidar(),
            "fila.ler_conteineres" => {
                self.enviar(Comando::LerConteineres, Proposito::Exportar);
                self.notificar(
                    "Contêineres",
                    Tom::Info,
                    "Lendo o conteúdo dos contêineres… (o agente avisa ao terminar)",
                );
            }
            "duplicados.relatorio" => {
                self.duplicados.painel_relatorio = true;
                abrir("duplicados");
            }
            _ => {}
        }
    }

    /// Monta o plano da ação sobre a seleção atual e abre o diálogo de confirmação.
    pub fn pedir_confirmacao(&mut self, acao: AcaoMarcacao) {
        let Some(detalhe) = self.duplicados.detalhe.dado.as_ref() else {
            self.notificar(
                "Duplicados",
                Tom::Aviso,
                "Selecione um grupo (e espere o detalhe carregar).",
            );
            return;
        };
        let alvo = match (acao, self.duplicados.copia, self.duplicados.grupo_inteiro) {
            (AcaoMarcacao::DefinirPrincipal, Some(c), _) | (_, Some(c), false) => {
                AlvoAcao::Copia(c)
            }
            (AcaoMarcacao::DefinirPrincipal, None, _) | (_, None, false) => {
                self.notificar(
                    "Duplicados",
                    Tom::Aviso,
                    "Selecione uma cópia na tabela de cópias.",
                );
                return;
            }
            (_, _, true) => AlvoAcao::Grupo,
        };
        match planejar(detalhe, acao, alvo) {
            Ok(p) => self.duplicados.confirmacao = Some(p),
            Err(e) => self.notificar("Duplicados", Tom::Aviso, e),
        }
    }

    /// Faixa "agente desatualizado" com o botão que reinicia o agente no lugar.
    fn faixa_de_versao(&mut self, ui: &mut egui::Ui) {
        let Some(texto) = self.aviso_versao.clone() else {
            return;
        };
        ui.horizontal_wrapped(|ui| {
            if ui
                .button("Reiniciar agente")
                .on_hover_text(
                    "O agente se reexecuta com o binário instalado; varreduras em curso são \
                     interrompidas num ponto seguro e retomadas sozinhas",
                )
                .clicked()
            {
                self.worker.reiniciar_agente();
            }
            ui.colored_label(ui.visuals().warn_fg_color, texto);
        });
    }

    // ------------------------------------------------------------------ barra de status

    #[must_use]
    pub fn segmentos_de_status(&self) -> Vec<SegmentoStatus> {
        let modo = self.worker.modo();
        let tom = match modo {
            ModoWorker::Escritor | ModoWorker::Servico => Tom::Sucesso,
            ModoWorker::Iniciando | ModoWorker::Encerrado => Tom::Neutro,
            ModoWorker::SomenteLeitura { .. } | ModoWorker::Reconectando { .. } => Tom::Aviso,
            ModoWorker::Falhou { .. } => Tom::Perigo,
        };
        let dica_worker = match modo {
            ModoWorker::SomenteLeitura { motivo }
            | ModoWorker::Falhou { motivo }
            | ModoWorker::Reconectando { motivo } => {
                format!("{motivo}\n{}", self.caminho.display())
            }
            _ => format!("Catálogo: {}", self.caminho.display()),
        };
        let dica_worker = match &self.versao_agente_dica {
            Some(v) => format!("{dica_worker}\n{v}"),
            None => dica_worker,
        };
        let mut v = vec![
            SegmentoStatus::novo("worker", modo.texto_status())
                .tom(tom)
                .dica(dica_worker),
        ];
        v.push(self.segmento_da_fase());
        v.extend(self.segmentos_das_chaves());
        v.extend(self.bib_segmento_de_status());
        let totais = self.totais.dado.map_or_else(
            || "Catálogo: —".to_string(),
            |t| {
                format!(
                    "Catálogo: {} volume(s) · {} arquivo(s) · {} com hash · {}",
                    inteiro_pt_br(t.volumes),
                    inteiro_pt_br(t.arquivos),
                    inteiro_pt_br(t.arquivos_com_hash),
                    bytes_humanos(t.bytes_logicos)
                )
            },
        );
        v.push(
            SegmentoStatus::novo("totais", totais)
                .a_direita()
                .dica("Soma dos volumes da última varredura de cada um"),
        );
        v
    }

    /// Onde o trabalho em andamento roda: no agente em segundo plano (pid, se o trabalho já o
    /// informou) ou nesta janela (modo sem agente).
    #[must_use]
    pub fn onde_roda(&self) -> Onde {
        match self.worker.modo() {
            ModoWorker::Escritor => Onde::Janela,
            _ => Onde::Agente {
                pid: self
                    .scan
                    .as_ref()
                    .and_then(|s| s.job.as_ref())
                    .and_then(|j| j.agente_pid)
                    .or_else(|| self.worker.jobs().iter().find_map(|j| j.agente_pid)),
            },
        }
    }

    /// Totais do Catálogo para o painel.
    #[must_use]
    pub fn totais_do_painel(&self) -> Option<TotaisCatalogoPainel> {
        self.totais.dado.map(|t| TotaisCatalogoPainel {
            arquivos: t.arquivos,
            com_hash: Some(t.arquivos_com_hash),
        })
    }

    /// O painel do trabalho em andamento, se há um.
    #[must_use]
    pub fn painel_do_scan(&self) -> Option<PainelJob> {
        let s = self.scan.as_ref()?;
        let pausado = self.estado_do_scan() == Some(EstadoControle::Pausado);
        Some(s.painel(self.onde_roda(), pausado, self.totais_do_painel()))
    }

    fn segmento_da_fase(&self) -> SegmentoStatus {
        let Some(p) = self.painel_do_scan() else {
            return SegmentoStatus::novo("fase", "Varredura: ociosa");
        };
        let onde = match self.onde_roda() {
            Onde::Agente { .. } => " · no agente (pode fechar)",
            Onde::Janela => " · nesta janela",
        };
        let origem = self
            .scan
            .as_ref()
            .and_then(ScanAtivo::origem_externa)
            .map_or_else(String::new, |o| format!(" [iniciada por {}]", o.rotulo()));
        SegmentoStatus::novo(
            "fase",
            format!("Varredura: {}{onde}{origem}", p.linha_status()),
        )
        .tom(if p.pausado { Tom::Aviso } else { Tom::Info })
        .dica(p.linhas().join("\n"))
    }

    /// Ações da lista única, com o estado deste quadro.
    #[must_use]
    pub fn lista_de_acoes(&self) -> Vec<Acao> {
        paginas::todas()
            .into_iter()
            .chain(paginas::biblioteca::todas())
            .flat_map(DefPagina::acoes)
            .map(|a| {
                let mut acao = Acao::nova(a.id, a.rotulo).dica(a.dica).icone(a.icone);
                match a.id {
                    "analise.tree_view" => {
                        acao = acao.alternancia(self.analise.vista == analise::Vista::Tree);
                    }
                    "analise.treemap" => {
                        acao = acao.alternancia(self.analise.vista == analise::Vista::Treemap);
                    }
                    "analise.por_volume" => {
                        acao = acao.alternancia(self.analise.modo == analise::ModoAnalise::Volume);
                    }
                    "analise.por_computador" => {
                        acao =
                            acao.alternancia(self.analise.modo == analise::ModoAnalise::Computador);
                    }
                    "varredura.full_scan" => {
                        acao =
                            acao.dividida(&["varredura.full_scan_sem_hash", "varredura.fast_scan"]);
                    }
                    id => {
                        if let Some(chave) = crate::chaves::chave_da_acao(id) {
                            acao = acao.chave(self.estado_da_chave_na_casca(chave));
                            if let Some(e) = self.estado_da_chave(chave) {
                                let s = StatusChave {
                                    chave,
                                    estado: e.clone(),
                                };
                                acao = acao.dica(crate::chaves::dica_da_chave(&s));
                            }
                        }
                    }
                }
                match self.motivo_desabilitada(a.id) {
                    Some(m) => acao.desabilitada(m),
                    None => acao,
                }
            })
            .chain(ABRIR_PAGINA.iter().map(|(id, rotulo, dica, pagina)| {
                let icone = paginas::por_id(pagina).map_or("sobre", |p| p.icone);
                Acao::nova(*id, *rotulo).dica(*dica).icone(icone)
            }))
            .chain(crate::temas::acoes(
                &crate::temas::familias_embutidas(),
                &self.tema_ativo,
            ))
            .collect()
    }

    /// As quatro abas fixas, por tarefa (Início, Catálogo, Biblioteca, Exibir), e uma aba
    /// contextual por página que não é de nenhuma delas. `atual` é a página aberta: só a
    /// contextual dela fica visível.
    #[must_use]
    pub fn lista_de_abas(atual: Option<&str>) -> Vec<Aba> {
        let mut abas = vec![aba_inicio(), aba_catalogo()];
        // A seção Biblioteca tem uma única aba com os grupos de todas as páginas dela.
        abas.push(paginas::biblioteca::grupos_do_ribbon().into_iter().fold(
            Aba::nova(
                paginas::biblioteca::ABA_RIBBON,
                paginas::biblioteca::ROTULO_ABA,
                paginas::biblioteca::KEYTIP_ABA,
            ),
            |aba, g| aba.grupo(g.grupo_do_ribbon()),
        ));
        abas.push(aba_exibir());
        abas.extend(
            paginas::todas()
                .into_iter()
                .filter(|p| p.id != "inicio")
                .map(|p| {
                    p.grupos
                        .iter()
                        .fold(Aba::nova(p.id, p.rotulo, p.keytip), |aba, g| {
                            aba.grupo(g.grupo_do_ribbon())
                        })
                        .contextual(atual == Some(p.id))
                }),
        );
        abas
    }

    /// Guarda a página aberta e ativa a aba dela: a contextual da página ou, nas páginas sem
    /// contextual, a aba fixa (Início, Biblioteca).
    fn seguir_pagina(&mut self, ctx: &egui::Context, pagina: &str) {
        self.pagina_atual = Some(pagina.to_string());
        let aba = if paginas::todas()
            .iter()
            .any(|p| p.id == pagina && p.id != "inicio")
        {
            pagina
        } else if paginas::biblioteca::todas().iter().any(|p| p.id == pagina) {
            paginas::biblioteca::ABA_RIBBON
        } else {
            "inicio"
        };
        bancada_casca::pedir(ctx, bancada_casca::Pedido::AbrirAba(aba.to_string()));
    }
}

/// Ações que abrem uma página do Catálogo: o lançador do grupo da aba Catálogo.
/// `(ação, rótulo, dica, página)`.
pub const ABRIR_PAGINA: [(&str, &str, &str, &str); 4] = [
    (
        "catalogo.abrir_varredura",
        "Abrir Varredura",
        "Abre a página Varredura, com raízes, exclusões e o andamento",
        "varredura",
    ),
    (
        "catalogo.abrir_discos",
        "Abrir Discos",
        "Abre a página Discos, com todos os volumes e as opções de inclusão",
        "discos",
    ),
    (
        "catalogo.abrir_fila",
        "Abrir Fila de Serviço",
        "Abre a página Fila de Serviço, com os itens pendentes",
        "fila",
    ),
    (
        "catalogo.abrir_monitoramento",
        "Abrir Monitoramento",
        "Abre a página Monitoramento, com taxa de eventos, logs e falhas",
        "monitoramento",
    ),
];

/// Ação de uma página pelo id, com o tamanho declarado pela página.
fn acao_da_pagina(id: &str) -> Option<&'static paginas::DefAcao> {
    paginas::todas()
        .into_iter()
        .flat_map(DefPagina::acoes)
        .find(|a| a.id == id)
}

/// Grupo da aba Catálogo: reúne Ações de uma página (com o tamanho que ela declara) e põe o
/// lançador que abre a página.
fn grupo_do_catalogo(
    id: &str,
    rotulo: &str,
    icone: &str,
    prioridade: i32,
    acoes: &[&str],
    lancador: &str,
) -> Grupo {
    acoes
        .iter()
        .fold(Grupo::novo(id, rotulo, &[]), |g, a| {
            match acao_da_pagina(a).map_or(bancada_casca::TamanhoAcao::Medio, |d| d.tamanho) {
                bancada_casca::TamanhoAcao::Grande => g.grande(*a),
                bancada_casca::TamanhoAcao::Medio => g.media(*a),
                bancada_casca::TamanhoAcao::Pequeno => g.pequena(*a),
            }
        })
        .icone(icone)
        .prioridade(prioridade)
        .lancador(lancador)
}

/// Início: abrir a coleção, os controles e o resumo (os grupos da página Início).
fn aba_inicio() -> Aba {
    paginas::inicio::PAGINA.grupos.iter().fold(
        Aba::nova(
            paginas::inicio::PAGINA.id,
            paginas::inicio::PAGINA.rotulo,
            paginas::inicio::PAGINA.keytip,
        ),
        |aba, g| aba.grupo(g.grupo_do_ribbon()),
    )
}

/// Catálogo: a operação do dia a dia da coleção. Cada grupo tem um lançador que abre a página.
fn aba_catalogo() -> Aba {
    Aba::nova("catalogo", "Catálogo", "C")
        .grupo(grupo_do_catalogo(
            "catalogo.varredura",
            "Varredura",
            "varredura",
            10,
            &[
                "varredura.full_scan",
                "varredura.pausar",
                "varredura.retomar",
                "varredura.cancelar",
            ],
            "catalogo.abrir_varredura",
        ))
        .grupo(grupo_do_catalogo(
            "catalogo.discos",
            "Discos",
            "discos",
            8,
            &["discos.detectar"],
            "catalogo.abrir_discos",
        ))
        .grupo(grupo_do_catalogo(
            "catalogo.fila",
            "Fila",
            "fila",
            6,
            &["fila.ler_conteineres"],
            "catalogo.abrir_fila",
        ))
        .grupo(grupo_do_catalogo(
            "catalogo.monitoramento",
            "Monitoramento",
            "monitoramento",
            7,
            &["monitoramento.iniciar", "monitoramento.parar"],
            "catalogo.abrir_monitoramento",
        ))
}

/// Exibir: as Ações de exibição da casca (modo do Ribbon, estilo do menu, Notificações).
fn aba_exibir() -> Aba {
    Aba::nova("exibir", "Exibir", "X")
        .grupo(
            Grupo::novo("exibir.ribbon", "Ribbon", &[])
                .media(ids::RIBBON_CLASSICO)
                .media(ids::RIBBON_SIMPLES)
                .media(ids::RIBBON_RECOLHER)
                .icone("ribbon-classico")
                .prioridade(3),
        )
        .grupo(
            Grupo::novo("exibir.menu", "Menu", &[])
                .media(ids::MENU_PLANO)
                .media(ids::MENU_ACORDEAO)
                .media(ids::MENU_SUBMENUS)
                .icone("expandir")
                .prioridade(2),
        )
        .grupo(
            Grupo::novo("exibir.notificacoes", "Notificações", &[])
                .media(ids::NOTIFICACOES_JANELA)
                .media(ids::NOTIFICACOES_MONITOR)
                .media(ids::NOTIFICACOES_EXPIRACAO)
                .icone("notificacao")
                .prioridade(1),
        )
        .grupo(
            Grupo::novo("exibir.densidade", "Densidade", &[])
                .media(ids::DENSIDADE_COMPACTA)
                .icone("densidade")
                .prioridade(5),
        )
        .grupo(grupo_tema())
}

/// Grupo Tema: um botão com menu por família do catálogo, lido do `CatalogoDeTemas` da casca.
fn grupo_tema() -> Grupo {
    let familias = crate::temas::familias_embutidas();
    let mut g = Grupo::novo("exibir.tema", "Tema", &[]);
    for i in 0..familias.len() {
        g = g.media(crate::temas::Familia::id_da_acao(i));
    }
    g.icone(crate::temas::ICONE).prioridade(4)
}

impl AppCasca for AppDag {
    fn acoes(&self) -> Vec<Acao> {
        self.lista_de_acoes()
    }

    fn abas(&self) -> Vec<Aba> {
        Self::lista_de_abas(self.pagina_atual.as_deref())
    }

    fn navegacao(&self) -> Vec<GrupoNavegacao> {
        vec![
            GrupoNavegacao::novo(
                "Acervo",
                paginas::todas()
                    .into_iter()
                    .map(|p| ItemNavegacao::novo(p.id, p.rotulo, p.icone))
                    .collect(),
            ),
            GrupoNavegacao::novo(
                paginas::biblioteca::GRUPO_NAVEGACAO,
                paginas::biblioteca::todas()
                    .into_iter()
                    .map(|p| {
                        let item = ItemNavegacao::novo(p.id, p.rotulo, p.icone);
                        match (p.id, self.biblioteca.nao_vistos()) {
                            ("biblioteca-alertas", Some(n)) if n > 0 => {
                                item.contagem(u64::try_from(n).unwrap_or(0))
                            }
                            _ => item,
                        }
                    })
                    .collect(),
            ),
        ]
    }

    fn rota_inicial(&self) -> Rota {
        Rota::nova(paginas::todas()[0].id)
    }

    fn trilha(&self, rota: &Rota) -> Vec<Elo> {
        let rotulo = paginas::por_id(rota.como_texto()).map_or("DAG", |p| p.rotulo);
        if paginas::biblioteca::todas()
            .iter()
            .any(|p| p.id == rota.como_texto())
        {
            return vec![
                Elo::texto(paginas::biblioteca::GRUPO_NAVEGACAO),
                Elo::texto(rotulo),
            ];
        }
        vec![Elo::texto(rotulo)]
    }

    fn desenhar_pagina(&mut self, ui: &mut egui::Ui, rota: &Rota, _local: Local) {
        self.acordador.definir(ui.ctx());
        if let Some(t) = bancada_casca::TemaAtivo::do_contexto(ui.ctx())
            && t.tema.id != self.tema_ativo
        {
            self.tema_ativo.clone_from(&t.tema.id);
        }
        self.processar_eventos();
        self.despachar_notificacoes(ui.ctx());
        if self.scan_ativo() {
            // Cadência baixa enquanto roda; os eventos do worker acordam a UI quando chegam.
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
        self.faixa_de_versao(ui);
        match paginas::por_id(rota.como_texto()) {
            Some(p) => {
                paginas::com_rolagem(ui, p.id, |ui| (p.desenhar)(ui, self));
            }
            None => {
                ui.label("Página desconhecida.");
            }
        }
        duplicados::dialogo_de_confirmacao(ui.ctx(), self);
        crate::mensagens::dialogo_de_detalhes(ui.ctx(), self);
        paginas::lixeira::dialogos(ui.ctx(), self);
        paginas::lixeira::dialogo_marca(ui.ctx(), self);
        // Avisos emitidos durante o desenho (cliques) seguem no mesmo quadro.
        self.despachar_notificacoes(ui.ctx());
    }

    fn status(&self) -> Vec<SegmentoStatus> {
        self.segmentos_de_status()
    }

    fn ao_executar(&mut self, ctx: &egui::Context, id: &str) {
        if let Some(pedido) = crate::temas::pedido_da_acao(id) {
            bancada_casca::pedir(ctx, pedido);
            return;
        }
        self.acordador.definir(ctx);
        self.executar_acao(ctx, id);
        self.despachar_notificacoes(ctx);
    }

    fn ao_abrir_rota(&mut self, ctx: &egui::Context, rota: &Rota, _local: Local) {
        self.seguir_pagina(ctx, rota.como_texto());
    }

    fn ao_responder_notificacao(
        &mut self,
        ctx: &egui::Context,
        resposta: bancada_casca::notificacoes::Resposta,
    ) {
        self.responder_notificacao(&resposta);
        ctx.request_repaint();
    }
}

/// Configuração da casca: título, tokens e temas embutidos; nada é lido do disco.
#[must_use]
pub fn config() -> ConfigCasca {
    let mut c = ConfigCasca::nova(crate::TITULO, TOKENS, TEMAS);
    c.tema_inicial = TEMA_PADRAO.into();
    c.icones = crate::icones::familia();
    c.id_app = Some(dag_platform_linux::atalho::ID_APP.to_string());
    c.icone_janela = crate::janela::icone_embutido();
    c
}

/// Monta a casca (valida tokens/temas) e sobe o worker.
///
/// # Errors
/// Tokens ou temas embutidos inválidos.
pub fn montar(cfg: ConfigApp) -> Result<Casca<AppDag>, Box<dyn std::error::Error>> {
    let mut c = config();
    if let Some(arquivo) = cfg.preferencias.clone() {
        c = c.arquivo_de_preferencias(arquivo);
    }
    Ok(Casca::nova(AppDag::novo(cfg), c)?)
}

/// Caminho do arquivo de trava do Catálogo (para mostrar nas páginas de Configurações).
#[must_use]
pub fn caminho_da_trava(caminho: &std::path::Path) -> PathBuf {
    caminho_do_lock(caminho)
}

#[cfg(test)]
mod testes {
    use super::*;
    use bancada_casca::ribbon::validar_abas;
    use bancada_casca::{Disponibilidade, ListaDeAcoes};
    use std::collections::HashSet;

    /// Abas fixas, na ordem; depois vêm as contextuais (uma por página que não é Início).
    const ABAS_FIXAS: [&str; 4] = ["Início", "Catálogo", "Biblioteca", "Exibir"];
    const ABAS_CONTEXTUAIS: [&str; 10] = [
        "Discos",
        "Varredura",
        "Explorador",
        "Análise",
        "Duplicados",
        "Lixeira",
        "Guardados",
        "Fila de Serviço",
        "Monitoramento",
        "Configurações",
    ];

    /// Ações da casca que as abas do DAG usam (aba Exibir).
    const ACOES_DA_CASCA: [&str; 10] = [
        ids::DENSIDADE_COMPACTA,
        ids::RIBBON_CLASSICO,
        ids::RIBBON_SIMPLES,
        ids::RIBBON_RECOLHER,
        ids::MENU_PLANO,
        ids::MENU_ACORDEAO,
        ids::MENU_SUBMENUS,
        ids::NOTIFICACOES_JANELA,
        ids::NOTIFICACOES_MONITOR,
        ids::NOTIFICACOES_EXPIRACAO,
    ];

    fn app() -> (tempfile::TempDir, AppDag) {
        let tmp = tempfile::tempdir().unwrap();
        let app =
            AppDag::novo(ConfigApp::com_caminho(tmp.path().join("dados/c.sqlite")).em_processo());
        (tmp, app)
    }

    /// Processa eventos até o worker abrir o Catálogo.
    fn esperar_worker(app: &mut AppDag) {
        let fim = Instant::now() + Duration::from_secs(30);
        let abrindo = |a: &AppDag| {
            *a.worker.modo() == ModoWorker::Iniciando
                || a.scan.as_ref().is_some_and(|s| s.pedido == PEDIDO_ABERTURA)
        };
        while abrindo(app) && Instant::now() < fim {
            app.processar_eventos();
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn aba_exibir_lista_todo_tema_do_catalogo_e_escolher_pede_o_tema() {
        let (_tmp, app) = app();
        let acoes = ListaDeAcoes::nova(acoes_com_as_da_casca(&app)).unwrap();
        let exibir = AppDag::lista_de_abas(None)
            .into_iter()
            .find(|a| a.id == "exibir")
            .unwrap();
        let grupo = exibir
            .grupos
            .iter()
            .find(|g| g.id == "exibir.tema")
            .expect("grupo Tema na aba Exibir");
        // Os Temas alcançáveis pelos botões de família do grupo.
        let alcancaveis: Vec<&str> = grupo
            .acoes
            .iter()
            .filter_map(|id| acoes.get(id))
            .flat_map(|f| f.itens_do_menu().iter().map(String::as_str))
            .collect();
        let catalogo = crate::temas::catalogo().unwrap();
        assert!(catalogo.descricoes().len() >= 20);
        for d in catalogo.descricoes() {
            let id = crate::temas::id_da_acao_do_tema(&d.id);
            assert!(
                alcancaveis.contains(&id.as_str()),
                "Tema {} fora da aba",
                d.id
            );
            let acao = acoes.get(&id).expect("Ação do Tema na lista única");
            assert!(acao.rotulo.starts_with(&d.nome));
            assert_eq!(
                acao.rotulo.ends_with("AAA"),
                d.nivel_de_contraste() == bancada_casca::tema::NivelDeContraste::Aaa
            );
            assert_eq!(
                crate::temas::pedido_da_acao(&acao.id),
                Some(bancada_casca::Pedido::Tema(d.id.clone()))
            );
        }
        assert_eq!(alcancaveis.len(), catalogo.descricoes().len());
        assert!(validar_abas(&AppDag::lista_de_abas(None), &acoes).is_ok());
    }

    #[test]
    fn tema_padrao_e_salvia_e_preferencias_so_com_arquivo() {
        assert_eq!(config().tema_inicial, "salvia");
        let (_tmp, app) = app();
        assert_eq!(app.tema_ativo, "salvia");
        assert!(
            ConfigApp::com_caminho(PathBuf::from("x"))
                .preferencias
                .is_none()
        );
    }

    #[test]
    fn toda_acao_da_lista_unica_leva_icone() {
        let (_tmp, app) = app();
        for a in app.lista_de_acoes() {
            assert!(!a.icone.is_empty(), "a Ação {} chega sem ícone", a.id);
        }
    }

    /// Ações da casca que o Ribbon do DAG usa (as da Notificações), para validar as abas.
    fn acoes_com_as_da_casca(app: &AppDag) -> Vec<Acao> {
        let mut todas = app.lista_de_acoes();
        for id in ACOES_DA_CASCA {
            todas.push(Acao::nova(id, id).icone("notificacao"));
        }
        todas
    }

    #[test]
    fn toda_acao_do_ribbon_resolve_icone_na_casca() {
        let (_tmp, app) = app();
        let familia = crate::icones::familia().com_base();
        let sem = bancada_casca::teste::acoes_sem_icone(
            &acoes_com_as_da_casca(&app),
            &AppDag::lista_de_abas(None),
            &familia,
        );
        assert!(sem.is_empty(), "Ações do Ribbon sem ícone: {sem:?}");
    }

    #[test]
    fn todo_grupo_declara_tamanho_de_cada_acao_icone_e_prioridade() {
        let (_tmp, app) = app();
        let familia = crate::icones::familia().com_base();
        let _ = &app;
        for aba in AppDag::lista_de_abas(None) {
            for g in &aba.grupos {
                assert!(!g.acoes.is_empty(), "grupo {} vazio", g.id);
                assert_eq!(
                    g.tamanhos.len(),
                    g.acoes.len(),
                    "grupo {} sem tamanho para cada Ação",
                    g.id
                );
                let icone = g.icone.as_deref().unwrap_or_default();
                assert!(
                    familia.glifo_e_familia(icone).is_some(),
                    "grupo {} sem ícone resolvível ({icone:?})",
                    g.id
                );
                assert!(g.prioridade > 0, "grupo {} sem prioridade", g.id);
            }
        }
        // Cada DefAcao declara o tamanho que o grupo do Ribbon usa. Ações só do menu dividido
        // não ocupam lugar no grupo, então não entram na conta.
        for p in paginas::todas()
            .into_iter()
            .chain(paginas::biblioteca::todas())
        {
            for dg in p.grupos {
                let g = dg.grupo_do_ribbon();
                let esperado: Vec<_> = dg.acoes_do_ribbon().map(|a| a.tamanho).collect();
                assert_eq!(g.tamanhos, esperado, "grupo {}", dg.id);
                assert_eq!(g.prioridade, dg.prioridade);
            }
        }
    }

    #[test]
    fn chaves_do_inicio_sao_grandes_e_o_scan_e_dividido() {
        let (_tmp, app) = app();
        let abas = AppDag::lista_de_abas(None);
        let controles = abas
            .iter()
            .flat_map(|a| &a.grupos)
            .find(|g| g.id == "inicio.controles")
            .unwrap();
        assert_eq!(controles.acoes.len(), 3);
        assert!(
            controles
                .tamanhos
                .iter()
                .all(|t| *t == bancada_casca::TamanhoAcao::Grande)
        );
        let acoes = app.lista_de_acoes();
        for id in ["controle.varredura", "controle.leitura", "controle.ia"] {
            let a = acoes.iter().find(|a| a.id == id).unwrap();
            assert_eq!(a.tipo, bancada_casca::TipoAcao::Chave, "{id}");
        }
        let scan = acoes
            .iter()
            .find(|a| a.id == "varredura.full_scan")
            .unwrap();
        assert!(scan.e_dividida());
        assert_eq!(
            scan.itens_do_menu(),
            ["varredura.full_scan_sem_hash", "varredura.fast_scan"]
        );
    }

    #[test]
    fn acoes_do_menu_dividido_nao_ocupam_grupo_do_ribbon() {
        let (_tmp, app) = app();
        let acoes = app.lista_de_acoes();
        let scan = acoes
            .iter()
            .find(|a| a.id == "varredura.full_scan")
            .unwrap();
        for id in ["varredura.full_scan_sem_hash", "varredura.fast_scan"] {
            // Fora de todo grupo do Ribbon...
            for aba in AppDag::lista_de_abas(None) {
                for g in &aba.grupos {
                    assert!(!g.acoes.iter().any(|a| a == id), "{id} no grupo {}", g.id);
                }
            }
            // ...mas alcançável pelo menu do botão dividido.
            assert!(
                scan.itens_do_menu().iter().any(|m| m == id),
                "{id} fora do menu"
            );
            assert!(acoes.iter().any(|a| a.id == id), "{id} fora da lista");
        }
    }

    fn habilitada(app: &AppDag, id: &str) -> bool {
        app.lista_de_acoes()
            .into_iter()
            .find(|a| a.id == id)
            .unwrap_or_else(|| panic!("ação {id} não existe"))
            .esta_habilitada()
    }

    #[test]
    fn abas_fixas_por_tarefa_e_uma_contextual_por_pagina() {
        let abas = AppDag::lista_de_abas(None);
        let fixas: Vec<&str> = abas
            .iter()
            .filter(|a| !a.contextual)
            .map(|a| a.rotulo.as_str())
            .collect();
        assert_eq!(fixas, ABAS_FIXAS);
        let contextuais: Vec<&str> = abas
            .iter()
            .filter(|a| a.contextual)
            .map(|a| a.rotulo.as_str())
            .collect();
        assert_eq!(contextuais, ABAS_CONTEXTUAIS);
        // Sem página aberta nenhuma contextual aparece; Início e Biblioteca nunca têm uma.
        assert!(abas.iter().filter(|a| a.contextual).all(|a| !a.visivel));
        assert!(
            abas.iter()
                .all(|a| !(a.contextual && (a.id == "inicio" || a.id == "biblioteca")))
        );
    }

    #[test]
    fn cada_pagina_menos_inicio_e_biblioteca_tem_aba_contextual_com_o_nome_dela() {
        for p in paginas::todas().into_iter().filter(|p| p.id != "inicio") {
            let abas = AppDag::lista_de_abas(Some(p.id));
            let visiveis: Vec<_> = abas.iter().filter(|a| a.contextual && a.visivel).collect();
            assert_eq!(visiveis.len(), 1, "{}", p.id);
            assert_eq!(visiveis[0].rotulo, p.rotulo, "{}", p.id);
            assert_eq!(visiveis[0].id, p.id);
            assert_eq!(visiveis[0].grupos.len(), p.grupos.len(), "{}", p.id);
        }
        for id in std::iter::once("inicio").chain(paginas::biblioteca::todas().iter().map(|p| p.id))
        {
            let abas = AppDag::lista_de_abas(Some(id));
            assert!(abas.iter().all(|a| !(a.contextual && a.visivel)), "{id}");
        }
    }

    #[test]
    fn abrir_pagina_ativa_a_aba_contextual() {
        let (_t, mut app) = app();
        let ctx = egui::Context::default();
        app.seguir_pagina(&ctx, "duplicados");
        let abas = AppDag::abas(&app);
        let ativa: Vec<_> = abas.iter().filter(|a| a.contextual && a.visivel).collect();
        assert_eq!(ativa.len(), 1);
        assert_eq!(ativa[0].rotulo, "Duplicados");
    }

    #[test]
    fn toda_acao_do_dag_e_alcancavel_por_alguma_aba() {
        let (_t, app) = app();
        let abas = AppDag::lista_de_abas(None);
        let nas_abas: HashSet<&str> = abas.iter().flat_map(|a| a.acoes()).collect();
        let do_menu_dividido: HashSet<String> = app
            .lista_de_acoes()
            .iter()
            .flat_map(|a| a.itens_do_menu().to_vec())
            .collect();
        for a in app.lista_de_acoes() {
            assert!(
                nas_abas.contains(a.id.as_str()) || do_menu_dividido.contains(&a.id),
                "a Ação {} não está em nenhuma aba",
                a.id
            );
        }
    }

    #[test]
    fn grupo_do_catalogo_tem_lancador_que_abre_a_pagina() {
        let abas = AppDag::lista_de_abas(None);
        let catalogo = abas.iter().find(|a| a.id == "catalogo").unwrap();
        let grupos: Vec<(&str, Option<&str>)> = catalogo
            .grupos
            .iter()
            .map(|g| (g.rotulo.as_str(), g.lancador.as_deref()))
            .collect();
        assert_eq!(
            grupos,
            [
                ("Varredura", Some("catalogo.abrir_varredura")),
                ("Discos", Some("catalogo.abrir_discos")),
                ("Fila", Some("catalogo.abrir_fila")),
                ("Monitoramento", Some("catalogo.abrir_monitoramento")),
            ]
        );
        let exibir = abas.iter().find(|a| a.id == "exibir").unwrap();
        assert!(exibir.acoes().any(|a| a == ids::RIBBON_SIMPLES));
        assert!(exibir.acoes().any(|a| a == ids::MENU_PLANO));
        assert!(exibir.acoes().any(|a| a == ids::NOTIFICACOES_JANELA));
        assert!(exibir.acoes().any(|a| a == ids::DENSIDADE_COMPACTA));
    }

    #[test]
    fn ids_de_abas_acoes_e_keytips_sao_unicos() {
        let (_t, app) = app();
        let abas = AppDag::lista_de_abas(None);
        let ids: HashSet<_> = abas.iter().map(|a| a.id.clone()).collect();
        assert_eq!(ids.len(), abas.len());
        let keytips: HashSet<_> = abas.iter().map(|a| a.keytip.clone()).collect();
        assert_eq!(keytips.len(), abas.len());
        let acoes = app.lista_de_acoes();
        let ids: HashSet<_> = acoes.iter().map(|a| a.id.clone()).collect();
        assert_eq!(ids.len(), acoes.len());
    }

    #[test]
    fn toda_acao_tem_rotulo_e_motivo_quando_desabilitada() {
        let (_t, app) = app();
        for a in app.lista_de_acoes() {
            assert!(!a.rotulo.trim().is_empty(), "{} sem rótulo", a.id);
            if let Disponibilidade::Desabilitada { motivo } = &a.disponibilidade {
                assert!(!motivo.trim().is_empty(), "{} sem motivo", a.id);
            }
        }
    }

    #[test]
    fn abas_e_acoes_sao_validas_para_a_casca() {
        let (_t, app) = app();
        // A casca acrescenta as Ações dela à lista única; aqui entram só as que o Ribbon do DAG usa.
        let mut todas = app.lista_de_acoes();
        for id in ACOES_DA_CASCA {
            todas.push(Acao::nova(id, id));
        }
        let lista = ListaDeAcoes::nova(todas).expect("lista válida");
        validar_abas(&AppDag::lista_de_abas(None), &lista).expect("abas válidas");
        assert!(paginas::todas().iter().all(|p| p.acoes().next().is_some()));
    }

    #[test]
    fn varredura_e_duplicados_tem_as_acoes_planejadas() {
        let rotulos = |id: &str| -> Vec<&'static str> {
            paginas::por_id(id)
                .map(|p| p.acoes().map(|a| a.rotulo).collect())
                .unwrap_or_default()
        };
        for esperado in [
            "Full Scan",
            "Full Scan sem hash",
            "Fast Scan",
            "Pausar",
            "Retomar",
            "Cancelar",
            "Selecionar raízes",
            "Exclusões",
        ] {
            assert!(rotulos("varredura").contains(&esperado), "{esperado}");
        }
        for esperado in [
            "Grupos",
            "Cópia Principal",
            "Marcar backup",
            "Marcar para deleção",
            "Desmarcar",
            "Relatório",
        ] {
            assert!(rotulos("duplicados").contains(&esperado), "{esperado}");
        }
        assert!(rotulos("discos").contains(&"Atualizar volumes"));
    }

    #[test]
    fn acoes_seguem_o_estado_da_sessao() {
        let (_t, mut app) = app();
        esperar_worker(&mut app);
        assert_eq!(*app.worker.modo(), ModoWorker::Escritor);
        // Sem raízes: não dá para varrer; com raiz, dá.
        assert!(!habilitada(&app, "varredura.full_scan"));
        app.varredura.adicionar_raiz("/tmp/");
        app.varredura.adicionar_raiz("/tmp");
        assert_eq!(
            app.varredura.raizes,
            ["/tmp"],
            "sem repetir, sem barra final"
        );
        assert!(habilitada(&app, "varredura.full_scan"));
        assert!(habilitada(&app, "varredura.full_scan_sem_hash"));
        assert!(habilitada(&app, "discos.detectar"));
        // Pausar/Retomar/Cancelar só com varredura rodando.
        for id in [
            "varredura.pausar",
            "varredura.retomar",
            "varredura.cancelar",
        ] {
            assert!(!habilitada(&app, id), "{id}");
        }
        // Fast Scan, monitor e configurações seguem adiados.
        for id in [
            "varredura.fast_scan",
            "monitoramento.iniciar",
            "configuracoes.limites",
            "varredura.exclusoes",
        ] {
            assert!(!habilitada(&app, id), "{id}");
        }
        // Páginas desta entrega estão ativas.
        for id in [
            "analise.treemap",
            "analise.por_volume",
            "explorador.recolher",
            "duplicados.relatorio",
        ] {
            assert!(habilitada(&app, id), "{id}");
        }
        // Duplicados: ações de marcação exigem grupo selecionado.
        assert!(!habilitada(&app, "duplicados.marcar_backup"));
        // Alternâncias refletem o estado.
        app.analise.vista = analise::Vista::Tree;
        let tree = app
            .lista_de_acoes()
            .into_iter()
            .find(|a| a.id == "analise.tree_view")
            .unwrap();
        assert!(tree.marcada);
    }

    #[test]
    fn status_mostra_worker_fase_e_totais() {
        let (_t, mut app) = app();
        let s = app.segmentos_de_status();
        assert!(
            s.iter()
                .any(|s| s.id == "worker" && s.texto == "Agente: iniciando…")
        );
        esperar_worker(&mut app);
        let s = app.segmentos_de_status();
        let worker = s.iter().find(|s| s.id == "worker").unwrap();
        assert_eq!(worker.texto, "Worker: escritor (sem agente)");
        assert!(
            s.iter()
                .any(|s| s.id == "fase" && s.texto == "Varredura: ociosa")
        );
        assert!(
            s.iter()
                .any(|s| s.id == "totais" && s.texto.starts_with("Catálogo:"))
        );
    }

    #[test]
    fn outro_escritor_aparece_na_barra_de_status() {
        let tmp = tempfile::tempdir().unwrap();
        let caminho = tmp.path().join("c.sqlite");
        let dono = dag_agent::Agente::abrir(&caminho).unwrap().silencioso();
        let mut app = AppDag::novo(ConfigApp::com_caminho(caminho).em_processo());
        esperar_worker(&mut app);
        let s = app.segmentos_de_status();
        let worker = s.iter().find(|s| s.id == "worker").unwrap();
        assert_eq!(worker.texto, "Worker: outro processo é o escritor");
        assert_eq!(worker.tom, Tom::Aviso);
        // Sem escrita: varrer e detectar volumes ficam desabilitados, com motivo.
        app.varredura.adicionar_raiz("/tmp");
        assert!(!habilitada(&app, "varredura.full_scan"));
        assert!(!habilitada(&app, "discos.detectar"));
        assert_eq!(app.motivo_sem_escrita(), Some(MOTIVO_SEM_ESCRITA));
        drop(dono);
    }

    #[test]
    fn ajuda_da_lixeira_e_lancador_do_grupo_itens() {
        let (_tmp, app) = app();
        let abas = AppDag::lista_de_abas(None);
        let grupos: Vec<_> = abas.iter().flat_map(|a| &a.grupos).collect();
        assert!(grupos.iter().all(|g| g.id != "lixeira.ajuda"));
        let itens = grupos.iter().find(|g| g.id == "lixeira.itens").unwrap();
        assert_eq!(itens.lancador.as_deref(), Some("lixeira.sobre"));
        assert_eq!(itens.acoes, ["lixeira.restaurar", "lixeira.atualizar"]);
        assert_eq!(itens.tamanhos.len(), 2);
        // A Ação segue na lista única e roda a mesma coisa.
        assert!(app.lista_de_acoes().iter().any(|a| a.id == "lixeira.sobre"));
        let obs = grupos
            .iter()
            .find(|g| g.id == "monitoramento.observador")
            .unwrap();
        assert_eq!(obs.lancador.as_deref(), Some("monitoramento.logs"));
    }

    #[test]
    fn texto_longo_vira_frase_curta_com_botao_detalhes() {
        use bancada_casca::notificacoes::{Resposta, TipoResposta};
        let (_tmp, mut app) = app();
        let bruto = "erro: catálogo: erro do SQLite: database is locked em /home/u/dados/c.sqlite";
        app.notificar("Agente", Tom::Perigo, bruto);
        app.notificar("Agente", Tom::Info, "Reconectado.");
        let (n, detalhes) = &app.notificacoes_pendentes[0];
        assert!(n.texto.chars().count() <= crate::mensagens::LIMITE);
        assert!(!n.texto.contains("SQLite"));
        assert!(detalhes.as_deref().unwrap().contains(bruto));
        assert_eq!(app.notificacoes_pendentes[1].1, None);
        // O clique em "Detalhes" abre o diálogo com o texto completo.
        let ctx = egui::Context::default();
        app.despachar_notificacoes(&ctx);
        let id = *app.detalhes_das_notificacoes.keys().next().unwrap();
        app.responder_notificacao(&Resposta {
            notificacao: id,
            tipo: TipoResposta::Botao(crate::mensagens::BOTAO_DETALHES.into()),
        });
        assert!(app.detalhes_abertos.as_ref().unwrap().1.contains(bruto));
    }

    #[test]
    fn titulo_da_janela() {
        assert_eq!(config().titulo, "DAG — Acervo Digital");
    }
}
