//! O agente em segundo plano (spec §6, §7 modos 2–3, §11): único escritor do Catálogo, serve
//! um socket Unix protegido e, opcionalmente, monitora as raízes catalogadas.
//!
//! * Quatro **faixas** de trabalho (ADR 0009, incremento 4), cada uma com thread, fila e conexão
//!   própria ao Catálogo: **Varredura** (varreduras, hash, verificação, contêineres, Abertura,
//!   lixeira e o monitor), **Leitura de Livros** (curadoria), **Geral** (o que não é de nenhuma
//!   Chave: marcações, decisões, backup) e **Calibre** (cadastrar e homologar via `calibredb`,
//!   sem Chave, para não esperar a curadoria nem travar o Geral). Dentro de uma faixa a fila é serial e em ordem; faixas
//!   diferentes rodam ao mesmo tempo. O processo continua sendo o único escritor: a trava é uma
//!   só, e os pares da faixa gravam por conexões próprias (WAL, `busy_timeout`).
//!   O monitor roda quando a fila da Varredura está vazia e cede o lugar a qualquer pedido dela.
//! * O **caminho de controle** não passa pela fila: `Pausar`, `Retomar`, `Cancelar` agem na
//!   alça atômica do trabalho em curso (cada faixa tem a sua), e `Status`, `SaudeMonitor` e as
//!   demais leituras vão para uma conexão somente-leitura. Respondem na hora mesmo durante uma
//!   varredura.
//! * Cada conexão é aceita só se o uid do par (`SO_PEERCRED`) for o do dono do processo.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use dag_core::{
    Comando, DadosBiblioteca, EstadoJob, FaseInventario, ModoVarredura, OpcoesHash, OrigemJob,
    Pedido, Progresso, Resposta, TipoJob, VolumeDescoberto,
};
use dag_scanner::{ControleScan, EstadoControle};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::net::sockopt::socket_peercred;

use crate::abertura::{PoliticaAbertura, registrar_reinicio_planejado};
use crate::agente::{Agente, somente_leitura};
use crate::autopausa::Autopausa;
use crate::biblioteca::dados;
use crate::chaves::Chaves;
use crate::cofre::CofreLazy;
use crate::erro::ErroAgente;
use crate::exibir::progresso_stderr;
use crate::parametros::Parametros;
use crate::protocolo::{InfoServidor, Quadro, Requisicao, ler_quadro, linha};
use crate::registro::Registro;
use crate::termica::Termica;
use crate::versao::{
    Acao, Assinatura, DetectorTroca, ESTABILIDADE_EXE, INTERVALO_VIGIA_EXE, IdentidadeBinario,
    PoliticaAtualizacao, Troca, conferir_esquema, decidir, reexecutar_no_lugar, validar_executavel,
};

/// Prazo para escrever um quadro a um cliente que não lê; passado, ele deixa de receber.
const PRAZO_ESCRITA: Duration = Duration::from_secs(30);

/// Intervalo entre novas tentativas de iniciar o monitor com a fila vazia.
const REPETIR_MONITOR: Duration = Duration::from_secs(60);
/// Cadência mínima dos eventos de progresso repassados a cada cliente.
const INTERVALO_PROGRESSO: Duration = Duration::from_millis(100);
/// Cadência da leitura do monitor e do Ponto de Confiança para quem assina eventos.
const INTERVALO_VIGIA: Duration = Duration::from_secs(1);
/// Cadência da batida (sinal de vida) nas assinaturas.
const INTERVALO_BATIDA: Duration = Duration::from_secs(3);
/// Quanto o encerramento espera as conexões entregarem a última resposta.
const ESPERA_CONEXOES: Duration = Duration::from_secs(3);
/// Prazo para os fios de trabalho (escritor, socket, vigias) terminarem depois do pedido de parada.
/// O systemd mata o agente em 90 s; um `Processar` de horas não pode consumir esse tempo.
const PRAZO_TRABALHO: Duration = Duration::from_secs(8);
/// Prazo, depois do anterior, para o laço do Hub e o índice do Acesso Direto.
const PRAZO_LACOS: Duration = Duration::from_secs(4);

/// Parâmetros do agente em segundo plano.
#[derive(Debug, Clone)]
pub struct ConfigServidor {
    pub catalogo: PathBuf,
    pub socket: PathBuf,
    /// Monitora as raízes catalogadas (padrão: sim).
    pub monitor: bool,
    /// Volumes fixos em vez da descoberta do sistema (testes).
    pub volumes_fixos: Option<Vec<VolumeDescoberto>>,
    /// Uid aceito no socket; `None` = o uid do próprio processo. Existe para testar a recusa.
    pub uid_aceito: Option<u32>,
    /// O que fazer ao abrir: retomar execuções interrompidas e verificar as Raízes (ADR 0003).
    /// `monitor_ativo` é ajustado de `monitor` ao iniciar.
    pub abertura: PoliticaAbertura,
    /// Paralelismo do hash dado por flag (`dag agente --threads-por-disco/--max-discos`): vence
    /// o persistido e perde para o pedido.
    pub opcoes_hash: dag_core::OpcoesHash,
    /// O que fazer quando o executável do agente é trocado (`--ao-atualizar`).
    pub politica_atualizacao: PoliticaAtualizacao,
    /// Vigia do próprio executável: `(intervalo entre leituras, tempo de estabilidade)`. `None`
    /// desliga a vigia.
    pub vigia_exe: Option<(Duration, Duration)>,
    /// Publica a Tela de monitoração e os Alertas no Chico Hub, se `<catálogo>.hub.json` existir
    /// (padrão: sim; sem configuração a thread não faz nada).
    pub hub: bool,
    /// Cofre do `client_secret` do Hub no lugar do cofre do sistema (testes; `None` = o do DAG).
    pub cofre_hub: Option<CofreHub>,
    /// Tempos dos laços dos Guardados no Hub (Caixa de Entrada, Ações e agenda); só valem com
    /// `hub`.
    pub cadencia_guardados: crate::guardados_hub::CadenciaGuardados,
    /// Sobe o Acesso Direto (servidor HTTP só de leitura e índice da Busca do Acervo, ADR 0014),
    /// se a configuração (`dag acesso config`) o deixar ligado. Padrão: não (`dag agente` liga).
    pub acesso: bool,
    /// Porta do Acesso Direto no lugar da configurada (testes usam 0 = uma livre).
    pub acesso_porta: Option<u16>,
}

/// Cofre alternativo para o Hub (só para testes: o padrão é o Cofre do DAG).
#[derive(Clone)]
pub struct CofreHub(pub Arc<dyn dag_scanner::Cofre>);

impl std::fmt::Debug for CofreHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CofreHub")
    }
}

impl ConfigServidor {
    #[must_use]
    pub fn novo(catalogo: impl Into<PathBuf>, socket: impl Into<PathBuf>) -> Self {
        Self {
            catalogo: catalogo.into(),
            socket: socket.into(),
            monitor: true,
            volumes_fixos: None,
            uid_aceito: None,
            abertura: PoliticaAbertura::default(),
            opcoes_hash: dag_core::OpcoesHash::default(),
            politica_atualizacao: PoliticaAtualizacao::default(),
            vigia_exe: Some((INTERVALO_VIGIA_EXE, ESTABILIDADE_EXE)),
            hub: true,
            cofre_hub: None,
            cadencia_guardados: crate::guardados_hub::CadenciaGuardados::default(),
            acesso: false,
            acesso_porta: None,
        }
    }
}

/// Pedido de reexecução do agente no lugar (binário trocado ou pedido do usuário). Quem hospeda
/// o [`Servidor`] (`dag agente`) o consome com [`Servidor::reexecutar`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReinicioPedido {
    /// Versão que roda agora.
    pub de: String,
    /// Versão do executável novo.
    pub para: String,
    /// Executável a iniciar (o caminho do início do processo).
    pub caminho: PathBuf,
}

/// O uid do par é o permitido?
#[must_use]
pub fn uid_autorizado(uid_do_par: u32, uid_aceito: u32) -> bool {
    uid_do_par == uid_aceito
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ocupacao {
    Ocioso,
    /// Pedido de um cliente em execução.
    Trabalho,
    /// Monitor do próprio agente (cede a qualquer pedido).
    Monitor,
}

/// Faixa de trabalho (ADR 0009, incremento 4): uma fila serial, uma thread, uma conexão.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Faixa {
    /// Chave Varredura: Full e Fast Scan, hash, verificação, contêineres, Abertura, monitor e
    /// movimentos de lixeira (mexem na árvore que a varredura lê).
    Varredura,
    /// Chave Leitura de Livros: processar, extração e o restante da curadoria longa.
    Leitura,
    /// Sem Chave: marcações, decisões, backup, regras. Serial entre si.
    Geral,
    /// Sem Chave: cadastro e homologação no Calibre (`calibredb`, processo externo, segundos por
    /// livro). Fica fora da Leitura (a curadoria ocupa semanas) e fora do Geral (decisões e
    /// leituras rápidas). Serial entre si.
    Calibre,
}

impl Faixa {
    /// Em ordem de preferência para o controle sem id (a varredura primeiro).
    const TODAS: [Faixa; 4] = [
        Faixa::Varredura,
        Faixa::Leitura,
        Faixa::Geral,
        Faixa::Calibre,
    ];

    const fn i(self) -> usize {
        self as usize
    }

    const fn nome(self) -> &'static str {
        match self {
            Faixa::Varredura => "varredura",
            Faixa::Leitura => "leitura",
            Faixa::Geral => "geral",
            Faixa::Calibre => "calibre",
        }
    }
}

/// A faixa que governa o pedido.
fn faixa_do(comando: &Comando) -> Faixa {
    match comando {
        Comando::IniciarScan { .. }
        | Comando::Retomar { .. }
        | Comando::VerificarIntegridade { .. }
        | Comando::ReconstruirDuplicados
        | Comando::LerConteineres
        | Comando::ResolverPedido { .. }
        | Comando::TentarDeNovo { .. }
        | Comando::CofreAdicionar { .. }
        | Comando::Monitorar { .. }
        | Comando::MoverParaLixeira { .. }
        | Comando::RestaurarDaLixeira { .. } => Faixa::Varredura,
        // Cadastrar e Homologar chamam o `calibredb`: faixa própria, sem Chave.
        Comando::BibliotecaCadastrar { .. } | Comando::BibliotecaHomologar { .. } => Faixa::Calibre,
        // Só os trabalhos longos da curadoria: o resto (decidir, priorizar...) é Geral.
        c if crate::biblioteca::e_trabalho_longo_biblioteca(c) => Faixa::Leitura,
        _ => Faixa::Geral,
    }
}

#[derive(Debug)]
struct Estado {
    ocupacao: Ocupacao,
    /// Execução de varredura em curso, quando já conhecida.
    execucao: Option<i64>,
    /// Trabalho em curso no registro (ADR 0004), quando há um.
    job: Option<u64>,
}

enum Saida {
    Progresso(Progresso),
    Resposta(Box<Resposta>),
}

struct Trabalho {
    pedido: Pedido,
    saida: Sender<Saida>,
    /// Trabalho cadastrado no registro (só os longos: varreduras, retomadas, verificações).
    job: Option<u64>,
}

/// O que é de uma faixa: controle do trabalho em curso, estado e fila.
struct EstadoFaixa {
    /// Pausa, retomada e cancelamento do trabalho desta faixa (o `controle` do agente dela).
    controle: ControleScan,
    estado: Mutex<Estado>,
    fila: Mutex<Option<Sender<Trabalho>>>,
}

struct Compartilhado {
    catalogo: PathBuf,
    monitor: bool,
    abertura: PoliticaAbertura,
    uid: u32,
    parar: AtomicBool,
    /// O encerramento em curso é o reinício no lugar (`exec`): ao fim, registra o reinício
    /// planejado no Catálogo.
    reexecutando: AtomicBool,
    /// Indexado por [`Faixa::i`].
    faixas: [EstadoFaixa; 4],
    /// Threads de faixa ainda de pé.
    faixas_vivas: AtomicUsize,
    /// Chaves Varredura, Leitura de Livros e IA (ADR 0009): respostas imediatas, fora da fila.
    chaves: Arc<Chaves>,
    /// Regra de Autopausa da IA: limites editáveis, respondidos na hora.
    autopausa: Arc<Autopausa>,
    /// Autopausa Térmica: limites editáveis e temperaturas, respondidos na hora.
    termica: Arc<Termica>,
    /// Parâmetros vivos de paralelismo e lote (ADR 0009): também respostas imediatas, e os
    /// trabalhos os releem a cada item.
    parametros: Arc<Parametros>,
    /// Cofre de Senhas (a senha do servidor Calibre entra por `BibliotecaConfigDefinir`).
    cofre: Arc<CofreLazy>,
    leitor: Mutex<Option<Agente>>,
    conexoes: AtomicUsize,
    registro: Registro,
    /// Quem espera na fila de cada trabalho ainda não iniciado (para cancelá-lo na fila).
    pendentes: Mutex<HashMap<u64, (Faixa, Sender<Saida>)>>,
    /// Trabalhos cancelados na fila: o trabalhador os pula.
    cancelados: Mutex<HashSet<u64>>,
    /// O que o agente sabe do monitor agora (situação, motivo): a verdade viva que se sobrepõe ao
    /// que o Catálogo guardou do monitor (que não sabe de "aguardando abertura").
    monitor_vivo: Mutex<(&'static str, Option<String>)>,
    identidade: IdentidadeBinario,
    politica: PoliticaAtualizacao,
    iniciado_em: i64,
    /// Versão do binário novo já visto no disco e ainda não aplicado.
    atualizacao_pendente: Mutex<Option<String>>,
    /// Aviso do binário novo recusado por não ler o esquema do Catálogo.
    atualizacao_recusada: Mutex<Option<String>>,
    /// Reinício solicitado, à espera de quem hospeda o servidor.
    reinicio: Mutex<Option<ReinicioPedido>>,
}

fn travar<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Agente em execução. Descartar (ou [`encerrar`](Self::encerrar)) faz o encerramento limpo.
#[derive(Debug)]
pub struct Servidor {
    comp: Arc<Compartilhado>,
    socket: PathBuf,
    aceitador: Option<JoinHandle<()>>,
    trabalhadores: Vec<JoinHandle<()>>,
    vigia: Option<JoinHandle<()>>,
    vigia_exe: Option<JoinHandle<()>>,
    hub: Option<(JoinHandle<()>, Arc<dag_hub::Hub>)>,
    acesso: Option<crate::acesso::Acesso>,
}

impl std::fmt::Debug for Compartilhado {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Compartilhado")
            .field("catalogo", &self.catalogo)
            .finish_non_exhaustive()
    }
}

impl Servidor {
    /// Toma a trava de escritor, abre o socket e sobe as threads.
    ///
    /// # Errors
    /// [`ErroAgente::EscritorOcupado`] se outro processo já escreve; E/S do socket; se já há um
    /// agente respondendo no socket.
    pub fn iniciar(cfg: ConfigServidor) -> Result<Servidor, ErroAgente> {
        Self::iniciar_com(cfg, |a| a)
    }

    /// Como [`iniciar`](Self::iniciar), deixando `ajustar` configurar o agente escritor (extrator
    /// de livros, IA, executor do Calibre...) antes de as faixas derivarem os pares dele.
    ///
    /// # Errors
    /// As de [`iniciar`](Self::iniciar).
    pub fn iniciar_com(
        cfg: ConfigServidor,
        ajustar: impl FnOnce(Agente) -> Agente,
    ) -> Result<Servidor, ErroAgente> {
        let mut agente = Agente::abrir(&cfg.catalogo)?
            .silencioso()
            .com_opcoes_hash(cfg.opcoes_hash)?;
        if let Some(v) = &cfg.volumes_fixos {
            agente = agente.com_volumes_fixos(v.clone());
        }
        let agente = ajustar(agente).com_espera_paciente("varredura")?;
        // Jobs `em_andamento` de um agente que morreu voltam à fila já na partida, antes de
        // qualquer faixa existir (depois, só o `processar` da faixa Leitura os pega).
        match agente.reclamar_orfaos() {
            Ok(0) => {}
            Ok(n) => eprintln!("agente: {n} job(s) bibliográfico(s) órfão(s) voltaram à fila"),
            Err(e) => eprintln!("agente: não consegui devolver os jobs órfãos à fila: {e}"),
        }
        // Um agente por faixa: o escritor atende a Varredura; os pares (conexão e controle
        // próprios) atendem a Leitura de Livros e o Geral. Todas esperam o lock do Catálogo sem
        // desistir enquanto o trabalho não for cancelado.
        let par_leitura = agente
            .abrir_par()?
            .silencioso()
            .com_espera_paciente("leitura")?;
        let par_geral = agente
            .abrir_par()?
            .silencioso()
            .com_espera_paciente("geral")?;
        // Conexão e controle próprios para o Calibre: gravar cadastros espera o lock do
        // Catálogo como as demais faixas (BEGIN IMMEDIATE com espera paciente), sem deadlock.
        let par_calibre = agente
            .abrir_par()?
            .silencioso()
            .com_espera_paciente("calibre")?;
        // Sessão de Curadoria aberta e nenhum `processar` rodando (o agente acabou de subir):
        // fica em pausa por reinício até o processamento voltar.
        par_geral.sessao_marcar_reinicio();
        let listener = preparar_socket(&cfg.socket)?;
        let catalogo = fs::canonicalize(&cfg.catalogo).unwrap_or_else(|_| cfg.catalogo.clone());
        let uid_proprio = rustix::process::getuid().as_raw();
        let (tx_v, rx_v) = mpsc::channel();
        let (tx_l, rx_l) = mpsc::channel();
        let (tx_g, rx_g) = mpsc::channel();
        let (tx_c, rx_c) = mpsc::channel();
        let faixa = |controle: ControleScan, tx| EstadoFaixa {
            controle,
            estado: Mutex::new(Estado {
                ocupacao: Ocupacao::Ocioso,
                execucao: None,
                job: None,
            }),
            fila: Mutex::new(Some(tx)),
        };
        let comp = Arc::new(Compartilhado {
            catalogo,
            monitor: cfg.monitor,
            abertura: PoliticaAbertura {
                monitor_ativo: cfg.monitor,
                ..cfg.abertura.clone()
            },
            uid: cfg.uid_aceito.unwrap_or(uid_proprio),
            parar: AtomicBool::new(false),
            reexecutando: AtomicBool::new(false),
            faixas_vivas: AtomicUsize::new(Faixa::TODAS.len()),
            faixas: [
                faixa(agente.controle(), tx_v),
                faixa(par_leitura.controle(), tx_l),
                faixa(par_geral.controle(), tx_g),
                faixa(par_calibre.controle(), tx_c),
            ],
            chaves: agente.chaves(),
            autopausa: agente.autopausa(),
            termica: agente.termica(),
            parametros: agente.parametros(),
            cofre: agente.cofre(),
            leitor: Mutex::new(
                Agente::abrir_leitura(&cfg.catalogo)
                    .ok()
                    .map(Agente::silencioso),
            ),
            conexoes: AtomicUsize::new(0),
            registro: Registro::default(),
            pendentes: Mutex::new(HashMap::new()),
            cancelados: Mutex::new(HashSet::new()),
            monitor_vivo: Mutex::new(if cfg.monitor {
                ("aguardando_abertura", None)
            } else {
                (
                    "desligado",
                    Some("agente subiu com --sem-monitor".to_string()),
                )
            }),
            identidade: IdentidadeBinario::propria(),
            politica: cfg.politica_atualizacao,
            iniciado_em: crate::agente::agora(),
            atualizacao_pendente: Mutex::new(None),
            atualizacao_recusada: Mutex::new(None),
            reinicio: Mutex::new(None),
        });
        // Com a IA em Autopausa, confere a VRAM a cada `verificar_retomada_min`, mesmo ocioso.
        comp.autopausa.iniciar_vigia();
        // Calor da CPU/GPU pausa as Chaves e só religa depois de esfriar (ADR 0013).
        comp.termica.iniciar_vigia();
        // Mudança de Chave (usuário, Autopausa) vira evento para quem assina.
        {
            let fraca = Arc::downgrade(&comp);
            comp.chaves.ao_mudar(move |s| {
                if let Some(c) = fraca.upgrade() {
                    c.registro.chave_alterada(s);
                }
            });
        }
        // A rotina de abertura é o primeiro trabalho do agente; já consta no instantâneo de quem
        // assina antes mesmo de a thread de trabalho começar.
        let job_abertura = comp.registro.novo_job(
            TipoJob::Abertura,
            OrigemJob::Abertura,
            Vec::new(),
            None,
            EstadoJob::Executando,
        );
        let mut trabalhadores = Vec::new();
        for (faixa, agente, rx, abertura) in [
            (Faixa::Varredura, agente, rx_v, Some(job_abertura)),
            (Faixa::Leitura, par_leitura, rx_l, None),
            (Faixa::Geral, par_geral, rx_g, None),
            (Faixa::Calibre, par_calibre, rx_c, None),
        ] {
            let comp = Arc::clone(&comp);
            trabalhadores.push(
                std::thread::Builder::new()
                    .name(format!("dag-agente-{}", faixa.nome()))
                    .spawn(move || trabalhar(agente, &rx, &comp, faixa, abertura))
                    .map_err(|e| ErroAgente::es("iniciar thread de trabalho", e))?,
            );
        }
        let vigia = {
            let comp = Arc::clone(&comp);
            std::thread::Builder::new()
                .name("dag-agente-vigia".into())
                .spawn(move || vigiar(&comp))
                .map_err(|e| ErroAgente::es("iniciar thread de vigia", e))?
        };
        let vigia_exe = match cfg.vigia_exe {
            Some((intervalo, estabilidade)) => {
                let comp = Arc::clone(&comp);
                Some(
                    std::thread::Builder::new()
                        .name("dag-agente-binario".into())
                        .spawn(move || vigiar_binario(&comp, intervalo, estabilidade))
                        .map_err(|e| ErroAgente::es("iniciar thread de vigia do binário", e))?,
                )
            }
            None => None,
        };
        let hub = if cfg.hub {
            let cofre: Arc<dyn dag_scanner::Cofre> = match &cfg.cofre_hub {
                Some(c) => Arc::clone(&c.0),
                None => Arc::new(crate::cofre::cofre_do_catalogo(&cfg.catalogo)),
            };
            let hub = Arc::new(dag_hub::Hub::abrir(&cfg.catalogo, cofre));
            dag_hub::registrar(Arc::clone(&hub));
            let fonte_hub: Arc<dyn crate::hub::FonteHub> = comp.clone();
            let fonte = Arc::clone(&fonte_hub);
            let h = Arc::clone(&hub);
            let fio = std::thread::Builder::new()
                .name("dag-agente-hub".into())
                .spawn(move || crate::hub::rodar(&fonte, &h))
                .map_err(|e| ErroAgente::es("iniciar thread do Hub", e))?;
            // Os laços dos Guardados no Hub (Caixa de Entrada, Ações, agenda) ficam soltos: acabam
            // sozinhos quando o agente encerra, no máximo uma espera longa depois.
            crate::guardados_hub::iniciar(&fonte_hub, &hub, cfg.cadencia_guardados)
                .map_err(|e| ErroAgente::es("iniciar os laços dos Guardados no Hub", e))?;
            Some((fio, hub))
        } else {
            None
        };
        let acesso = cfg.acesso.then(|| {
            let fonte: Arc<dyn crate::hub::FonteHub> = comp.clone();
            crate::acesso::iniciar(&fonte, &cfg.catalogo, &comp.cofre, cfg.acesso_porta)
        });
        let aceitador = {
            let comp = Arc::clone(&comp);
            std::thread::Builder::new()
                .name("dag-agente-socket".into())
                .spawn(move || aceitar(&listener, &comp))
                .map_err(|e| ErroAgente::es("iniciar thread do socket", e))?
        };
        eprintln!(
            "agente: servindo {} em {} (monitor: {})",
            comp.catalogo.display(),
            cfg.socket.display(),
            if cfg.monitor { "sim" } else { "não" }
        );
        Ok(Servidor {
            comp,
            socket: cfg.socket,
            aceitador: Some(aceitador),
            trabalhadores,
            vigia: Some(vigia),
            vigia_exe,
            hub,
            acesso,
        })
    }

    #[must_use]
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// As threads principais ainda estão de pé?
    #[must_use]
    pub fn ativo(&self) -> bool {
        self.trabalhadores.iter().all(|t| !t.is_finished())
            && self.aceitador.as_ref().is_some_and(|t| !t.is_finished())
    }

    /// Reinício pedido (binário trocado, ou botão "Reiniciar agente"), se houver.
    #[must_use]
    pub fn reinicio_pedido(&self) -> Option<ReinicioPedido> {
        travar(&self.comp.reinicio).clone()
    }

    /// Reexecuta o agente no lugar: encerramento limpo (o trabalho em curso fica `interrompida` e
    /// o agente novo o retoma ao abrir; trava, socket e Catálogo são soltos) e `exec` do
    /// executável em `pedido.caminho` com os mesmos argumentos, no mesmo PID. Só retorna se o
    /// `exec` falhar (o agente já está encerrado; quem chama deve sair com erro para o
    /// supervisor subir outro).
    #[must_use]
    pub fn reexecutar(self, pedido: &ReinicioPedido) -> ErroAgente {
        // Dá tempo de o aviso `AgenteReiniciando` chegar a quem assina antes de a conexão cair.
        std::thread::sleep(Duration::from_millis(300));
        self.comp.reexecutando.store(true, Ordering::SeqCst);
        self.encerrar();
        let e = reexecutar_no_lugar(&pedido.caminho, std::env::args_os().skip(1));
        ErroAgente::es(format!("reexecutar {}", pedido.caminho.display()), e)
    }

    /// Encerramento limpo: cancela o trabalho em curso (a fila de retomada é gravada), recusa os
    /// pedidos pendentes, consolida o WAL, solta a trava e remove o socket.
    pub fn encerrar(mut self) {
        self.parar_tudo();
    }

    fn parar_tudo(&mut self) {
        if self.comp.parar.swap(true, Ordering::SeqCst) {
            return;
        }
        // Fecha a fila e cancela com o mesmo critério do enfileiramento (sob a trava).
        for f in &self.comp.faixas {
            let _e = travar(&f.estado);
            travar(&f.fila).take();
            // Encerramento, não decisão do usuário: o que estava rodando fica `interrompida` e
            // continua sozinho na próxima abertura.
            f.controle.encerrar();
        }
        // O Acesso Direto para de receber pedidos já: nada novo chega ao escritor enquanto ele
        // encerra (só o fio que aceita; as conexões em curso acabam sozinhas e nunca são juntadas).
        if let Some(a) = self.acesso.as_mut() {
            a.parar_servidor();
        }
        // Todo o encerramento tem prazo: um fio preso em E/S longa (download de horas, Transcrição,
        // Captura, rede do Hub) não pode segurar o `systemctl stop` até o SIGKILL. O que ficar
        // para trás é largado (o processo sai logo depois) e o trabalho interrompido é retomado
        // na próxima abertura; o encerramento deixa de ser "limpo" e nada o registra como planejado.
        let fim_trabalho = Instant::now() + PRAZO_TRABALHO;
        let mut limpo = true;
        // Fio de trabalho que só estourou o prazo (sem pânico): ver o registro do reinício abaixo.
        let mut trabalho_atrasou = false;
        // Thread que terminou em pânico ou ficou para trás: o encerramento não é mais limpo.
        if let Some(t) = self.aceitador.take() {
            limpo &= juntar_ate(t, fim_trabalho, "socket");
        }
        for t in self.trabalhadores.drain(..) {
            match juntar_detalhe(t, fim_trabalho, "trabalho") {
                Juncao::Terminou => {}
                Juncao::Prazo => trabalho_atrasou = true,
                Juncao::Panico => limpo = false,
            }
        }
        if let Some(t) = self.vigia.take() {
            limpo &= juntar_ate(t, fim_trabalho, "vigia");
        }
        if let Some(t) = self.vigia_exe.take() {
            limpo &= juntar_ate(t, fim_trabalho, "vigia do binário");
        }
        // Todo o trabalho parou (fila de retomada e escritas gravadas): se é um reinício no lugar,
        // o agente novo precisa saber que foi de propósito. Quem morre antes daqui (SIGKILL,
        // queda de energia, pânico) não deixa o registro e a abertura o trata como queda.
        //
        // Um fio de trabalho que só passou do prazo (E/S longa, sem pânico) também permite o
        // registro: o `exec` mata o fio, e uma transação SQLite aberta nele nunca é confirmada
        // (o SQLite a desfaz ao recuperar o WAL), então o Catálogo fica consistente. A execução
        // que ele tocava continua `em_andamento` no Catálogo; a abertura nova a marca
        // `interrompida`, retoma e tira do Ponto de Confiança só as Raízes dela. Se o fio segurar
        // o bloqueio de escrita, a gravação da chave falha por ocupado e vale a inferência de
        // queda, como antes.
        if limpo && trabalho_atrasou {
            eprintln!(
                "agente: reinício com o fio de trabalho atrasado; a abertura nova retoma o que ele deixou"
            );
        }
        if limpo && self.comp.reexecutando.load(Ordering::SeqCst) {
            match registrar_reinicio_planejado(&self.comp.catalogo) {
                Ok(()) => {}
                Err(e) => eprintln!("agente: não consegui registrar o reinício planejado: {e}"),
            }
        }
        let fim_lacos = Instant::now() + PRAZO_LACOS;
        if let Some((t, hub)) = self.hub.take() {
            // Sem isto o ciclo em curso ainda publicaria Alertas, um pedido de cada vez.
            hub.cancelar();
            juntar_ate(t, fim_lacos, "Hub");
            dag_hub::desregistrar_se(&hub);
        }
        if let Some(mut a) = self.acesso.take() {
            a.encerrar(fim_lacos);
        }
        let fim = Instant::now() + ESPERA_CONEXOES;
        while self.comp.conexoes.load(Ordering::SeqCst) > 0 && Instant::now() < fim {
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = fs::remove_file(&self.socket);
        eprintln!("agente: encerrado");
    }
}

impl Drop for Servidor {
    fn drop(&mut self) {
        self.parar_tudo();
    }
}

/// Como terminou a espera por um fio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Juncao {
    Terminou,
    /// Passou do prazo; o fio foi largado.
    Prazo,
    /// O fio terminou em pânico.
    Panico,
}

/// Espera o fio terminar até `fim`; passado o prazo, larga o fio (não o junta mais) e avisa.
pub(crate) fn juntar_detalhe<T>(t: std::thread::JoinHandle<T>, fim: Instant, nome: &str) -> Juncao {
    while !t.is_finished() {
        if Instant::now() >= fim {
            eprintln!("agente: o fio «{nome}» não terminou no prazo; o encerramento segue sem ele");
            return Juncao::Prazo;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    if t.join().is_ok() {
        Juncao::Terminou
    } else {
        Juncao::Panico
    }
}

/// Como [`juntar_detalhe`]: `true` se o fio terminou sem pânico e dentro do prazo.
pub(crate) fn juntar_ate<T>(t: std::thread::JoinHandle<T>, fim: Instant, nome: &str) -> bool {
    juntar_detalhe(t, fim, nome) == Juncao::Terminou
}

// ---------------------------------------------------------------------- socket

/// Cria o diretório (0700) e o socket (0600). Um socket antigo só é removido se ninguém atende.
fn preparar_socket(socket: &Path) -> Result<UnixListener, ErroAgente> {
    let nome = |e: std::io::Error| ErroAgente::es(format!("socket {}", socket.display()), e);
    if let Some(pai) = socket.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(pai)
            .map_err(nome)?;
        // O diretório do DAG é só nosso: aperta se foi criado com permissões frouxas.
        if pai.file_name().is_some_and(|n| n == "dag")
            && let Ok(m) = fs::metadata(pai)
            && m.uid() == rustix::process::getuid().as_raw()
            && m.mode() & 0o077 != 0
        {
            fs::set_permissions(pai, fs::Permissions::from_mode(0o700)).map_err(nome)?;
        }
    }
    if let Ok(m) = fs::symlink_metadata(socket) {
        if !m.file_type().is_socket() {
            return Err(ErroAgente::Invalido(format!(
                "{} existe e não é um socket; remova-o ou escolha outro caminho",
                socket.display()
            )));
        }
        match UnixStream::connect(socket) {
            Ok(_) => {
                return Err(ErroAgente::Invalido(format!(
                    "já há um agente respondendo em {}",
                    socket.display()
                )));
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::NotFound
                ) =>
            {
                fs::remove_file(socket).map_err(nome)?;
            }
            Err(e) => return Err(nome(e)),
        }
    }
    let listener = UnixListener::bind(socket).map_err(nome)?;
    fs::set_permissions(socket, fs::Permissions::from_mode(0o600)).map_err(nome)?;
    listener.set_nonblocking(true).map_err(nome)?;
    Ok(listener)
}

fn aceitar(listener: &UnixListener, comp: &Arc<Compartilhado>) {
    let espera = Timespec {
        tv_sec: 0,
        tv_nsec: 200_000_000,
    };
    while !comp.parar.load(Ordering::SeqCst) {
        let mut fds = [PollFd::new(listener, PollFlags::IN)];
        match poll(&mut fds, Some(&espera)) {
            Ok(0) => continue,
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(_) => break,
        }
        loop {
            match listener.accept() {
                Ok((stream, _)) => admitir(stream, comp),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) => {
                    eprintln!("agente: accept falhou: {e}");
                    break;
                }
            }
        }
    }
}

/// Confere o uid do par e entrega a conexão a uma thread.
fn admitir(stream: UnixStream, comp: &Arc<Compartilhado>) {
    let _ = stream.set_nonblocking(false);
    let par = socket_peercred(&stream).map(|c| c.uid.as_raw());
    if !par.as_ref().is_ok_and(|u| uid_autorizado(*u, comp.uid)) {
        eprintln!("agente: conexão recusada (uid do par: {par:?})");
        recusar(stream);
        return;
    }
    comp.conexoes.fetch_add(1, Ordering::SeqCst);
    let comp = Arc::clone(comp);
    let r = std::thread::Builder::new()
        .name("dag-agente-conexao".into())
        .spawn({
            let comp = Arc::clone(&comp);
            move || {
                atender(stream, &comp);
                comp.conexoes.fetch_sub(1, Ordering::SeqCst);
            }
        });
    if r.is_err() {
        comp.conexoes.fetch_sub(1, Ordering::SeqCst);
    }
}

fn recusar(mut stream: UnixStream) {
    let q = Quadro::de_resposta(
        0,
        Resposta::Erro {
            codigo: "nao_autorizado".into(),
            mensagem: "conexão recusada: o usuário do processo não é o dono do agente".into(),
        },
    );
    if let Ok(b) = linha(&q) {
        let _ = stream.write_all(&b);
    }
}

// ---------------------------------------------------------------------- conexão

fn atender(stream: UnixStream, comp: &Arc<Compartilhado>) {
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    // Cliente vivo que não lê (janela fechada, terminal parado): sem prazo de escrita, o
    // trabalho continuaria enfileirando o progresso dele na memória sem limite.
    let _ = stream.set_write_timeout(Some(PRAZO_ESCRITA));
    let Ok(clone) = stream.try_clone() else {
        return;
    };
    let mut leitor = BufReader::new(clone);
    let mut saida = stream;
    let mut buf = Vec::new();
    while !comp.parar.load(Ordering::SeqCst) {
        let bytes = match ler_quadro(&mut leitor, &mut buf) {
            Ok(Some(b)) => b,
            Ok(None) => return,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock
                        | std::io::ErrorKind::TimedOut
                        | std::io::ErrorKind::Interrupted
                ) =>
            {
                continue;
            }
            Err(_) => return,
        };
        let req: Requisicao = match serde_json::from_slice(&bytes) {
            Ok(r) => r,
            Err(e) => {
                let q = Quadro::de_resposta(
                    0,
                    Resposta::Erro {
                        codigo: "quadro_invalido".into(),
                        mensagem: format!("quadro inválido: {e}"),
                    },
                );
                if escrever(&mut saida, &q).is_err() {
                    return;
                }
                continue;
            }
        };
        let id = req.id;
        if req.assinar {
            // A conexão passa a ser só do fluxo de eventos até um dos lados fechar.
            servir_assinatura(comp, id, &mut saida);
            return;
        }
        let ok = match req.pedido {
            None => escrever(&mut saida, &Quadro::de_servidor(id, comp.info())).is_ok(),
            Some(p) => servir(comp, id, p, &mut saida),
        };
        if !ok {
            return;
        }
    }
}

fn escrever(s: &mut UnixStream, q: &Quadro) -> std::io::Result<()> {
    let b = linha(q)?;
    s.write_all(&b)?;
    s.flush()
}

/// Entrega o instantâneo e depois cada evento ao assinante, até ele sair ou o agente encerrar.
fn servir_assinatura(comp: &Arc<Compartilhado>, id: u64, saida: &mut UnixStream) {
    let (monitor, confianca) = comp.ler_monitor();
    let (instantaneo, rx) = comp
        .registro
        .assinar(monitor, confianca, comp.chaves.todas());
    if escrever(saida, &Quadro::de_evento(id, instantaneo)).is_err() {
        return;
    }
    while !comp.parar.load(Ordering::SeqCst) {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(e) => {
                if escrever(saida, &Quadro::de_evento(id, e)).is_err() {
                    return;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            // O registro desligou este assinante (lento demais): fecha para ele reassinar.
            Err(RecvTimeoutError::Disconnected) => return,
        }
    }
}

/// Atende um pedido; `false` se a conexão quebrou.
fn servir(comp: &Arc<Compartilhado>, id: u64, pedido: Pedido, saida: &mut UnixStream) -> bool {
    if let Some(r) = comp.imediato(&pedido) {
        return escrever(saida, &Quadro::de_resposta(id, r)).is_ok();
    }
    let (tx, rx) = mpsc::channel();
    if let Err(r) = comp.enfileirar(pedido, tx) {
        return escrever(saida, &Quadro::de_resposta(id, *r)).is_ok();
    }
    let mut vivo = true;
    while let Ok(s) = rx.recv() {
        let (q, fim) = match s {
            Saida::Progresso(p) => (Quadro::de_progresso(id, p), false),
            Saida::Resposta(r) => (Quadro::de_resposta(id, *r), true),
        };
        // Cliente que sumiu não interrompe o trabalho; só deixa de receber.
        if vivo && escrever(saida, &q).is_err() {
            vivo = false;
        }
        if fim {
            return vivo;
        }
    }
    false
}

#[derive(Clone, Copy)]
enum Controle {
    Pausar,
    Continuar,
    Cancelar,
}

/// Que trabalho registrado um pedido vira (só os longos), com as raízes e a execução, se já
/// conhecidas.
fn tipo_do_job(pedido: &Pedido) -> Option<(TipoJob, Vec<String>, Option<i64>)> {
    match &pedido.comando {
        Comando::IniciarScan { modo, raizes, .. } => Some((
            match modo {
                ModoVarredura::FullScan => TipoJob::FullScan,
                ModoVarredura::FastScan => TipoJob::FastScan,
            },
            raizes.clone(),
            None,
        )),
        Comando::Retomar {
            execucao: Some(id), ..
        } => Some((TipoJob::Retomada, Vec::new(), Some(id.0))),
        Comando::VerificarIntegridade { raizes, .. } => {
            Some((TipoJob::VerificacaoIntegridade, raizes.clone(), None))
        }
        Comando::ReconstruirDuplicados => Some((TipoJob::Duplicados, Vec::new(), None)),
        // Leitura do conteúdo de Contêineres: a etapa é longa e retomável. Fornecer a senha ou
        // "tentar de novo" também leem o Contêiner, então também são trabalho de fila.
        Comando::LerConteineres
        | Comando::ResolverPedido { .. }
        | Comando::TentarDeNovo { .. }
        | Comando::CofreAdicionar { .. } => Some((TipoJob::Conteineres, Vec::new(), None)),
        c if crate::biblioteca::e_trabalho_longo_biblioteca(c) => {
            Some((TipoJob::Biblioteca, Vec::new(), None))
        }
        c if crate::guardados::e_trabalho_longo_guardados(c) => {
            Some((TipoJob::Guardados, Vec::new(), None))
        }
        _ => None,
    }
}

impl Compartilhado {
    /// Resposta imediata (caminho de controle e leituras), ou `None` se o pedido vai à fila.
    fn imediato(&self, pedido: &Pedido) -> Option<Resposta> {
        match &pedido.comando {
            Comando::Pausar { execucao } => Some(self.controlar(Controle::Pausar, *execucao, None)),
            Comando::Cancelar { execucao } => {
                Some(self.controlar(Controle::Cancelar, *execucao, None))
            }
            Comando::Retomar { execucao: None, .. } => {
                Some(self.controlar(Controle::Continuar, None, None))
            }
            // Com id: retoma o trabalho pausado em memória; senão é retomada de execução
            // gravada no Catálogo, que vai à fila como qualquer varredura.
            Comando::Retomar {
                execucao: Some(id), ..
            } => {
                // Execuções são da Varredura.
                let f = &self.faixas[Faixa::Varredura.i()];
                let e = travar(&f.estado);
                let pausado = e.ocupacao == Ocupacao::Trabalho
                    && f.controle.estado() == EstadoControle::Pausado
                    && e.execucao.is_none_or(|a| a == id.0);
                drop(e);
                pausado.then(|| self.controlar(Controle::Continuar, Some(*id), None))
            }
            Comando::PausarJob { job } => Some(self.controlar_job(Controle::Pausar, *job)),
            Comando::RetomarJob { job } => Some(self.controlar_job(Controle::Continuar, *job)),
            Comando::CancelarJob { job } => Some(self.controlar_job(Controle::Cancelar, *job)),
            Comando::ReiniciarAgente => Some(self.pedir_reinicio()),
            Comando::ChavesObter => Some(Resposta::Chaves {
                chaves: self.chaves.todas(),
            }),
            Comando::ChaveDefinir { chave, ligada } => Some(
                self.chaves
                    .definir(*chave, *ligada)
                    .map_or_else(|e| e.para_resposta(), |chaves| Resposta::Chaves { chaves }),
            ),
            Comando::AutopausaConfig {
                ativa,
                min_tokens_por_seg,
                janela_min,
                verificar_retomada_min,
                vram_modelo_mib,
            } => Some(
                self.autopausa
                    .alterar(|c| {
                        c.ativa = ativa.unwrap_or(c.ativa);
                        c.min_tokens_por_seg = min_tokens_por_seg.unwrap_or(c.min_tokens_por_seg);
                        c.janela_min = janela_min.unwrap_or(c.janela_min);
                        c.verificar_retomada_min =
                            verificar_retomada_min.unwrap_or(c.verificar_retomada_min);
                        c.vram_modelo_mib = vram_modelo_mib.unwrap_or(c.vram_modelo_mib);
                    })
                    .map_or_else(
                        |e| e.para_resposta(),
                        |config| Resposta::Autopausa { config },
                    ),
            ),
            Comando::AutopausaTermicaConfig {
                ativa,
                limite_cpu_c,
                limite_gpu_c,
                janela_media_s,
                retomar_abaixo_c,
                estabilidade_s,
                incluir_varredura,
                descanso_entre_lotes_ms,
            } => Some(
                self.termica
                    .alterar(|c| {
                        c.ativa = ativa.unwrap_or(c.ativa);
                        c.limite_cpu_c = limite_cpu_c.unwrap_or(c.limite_cpu_c);
                        c.limite_gpu_c = limite_gpu_c.unwrap_or(c.limite_gpu_c);
                        c.janela_media_s = janela_media_s.unwrap_or(c.janela_media_s);
                        c.retomar_abaixo_c = retomar_abaixo_c.unwrap_or(c.retomar_abaixo_c);
                        c.estabilidade_s = estabilidade_s.unwrap_or(c.estabilidade_s);
                        c.incluir_varredura = incluir_varredura.unwrap_or(c.incluir_varredura);
                        c.descanso_entre_lotes_ms =
                            descanso_entre_lotes_ms.unwrap_or(c.descanso_entre_lotes_ms);
                    })
                    .map_or_else(
                        |e| e.para_resposta(),
                        |config| {
                            let (cpu_c, gpu_c) = self.termica.temperaturas();
                            let (media_cpu_c, media_gpu_c) = self.termica.medias();
                            Resposta::AutopausaTermica {
                                config,
                                cpu_c,
                                gpu_c,
                                media_cpu_c,
                                media_gpu_c,
                                pausando: self.termica.pausando(),
                            }
                        },
                    ),
            ),
            // Parâmetros vivos (ADR 0009): respondem na hora, fora da fila, mesmo com a
            // curadoria rodando há horas. Quem trabalha relê o registro a cada item.
            Comando::BibliotecaConfigObter => Some(dados(DadosBiblioteca::Config {
                config: self.parametros.config_publica(),
            })),
            Comando::BibliotecaConfigDefinir { alteracoes } => Some(
                self.parametros
                    .definir_config(alteracoes, self.cofre.as_ref())
                    .map_or_else(
                        |e| e.para_resposta(),
                        |config| dados(DadosBiblioteca::Config { config }),
                    ),
            ),
            Comando::ConfigHash {
                threads_por_disco,
                max_discos,
            } => Some(
                self.parametros
                    .definir_hash(OpcoesHash {
                        threads_por_disco: *threads_por_disco,
                        max_discos: *max_discos,
                    })
                    .map_or_else(
                        |e| e.para_resposta(),
                        |p| Resposta::ConfigHash {
                            threads_por_disco: p.threads_por_disco,
                            max_discos: p.max_discos,
                        },
                    ),
            ),
            Comando::ParametrosObter => Some(Resposta::Parametros {
                parametros: self.parametros.listar(),
            }),
            Comando::ParametroDefinir { nome, valor } => {
                Some(self.parametros.definir(nome, *valor).map_or_else(
                    |e| e.para_resposta(),
                    |parametros| Resposta::Parametros { parametros },
                ))
            }
            Comando::ListarJobs => Some(Resposta::Jobs {
                jobs: self.registro.jobs(),
            }),
            Comando::Monitorar { .. } => Some(if self.monitor {
                Resposta::Ok {
                    mensagem: Some(
                        "o agente já monitora as raízes catalogadas (veja `dag status`)".into(),
                    ),
                }
            } else {
                ErroAgente::Invalido(
                    "o agente foi iniciado com --sem-monitor; reinicie-o sem a opção".into(),
                )
                .para_resposta()
            }),
            // O estado em memória do agente (progresso vivo do hash) vale mais que a heurística
            // do Catálogo: sobrepõe antes de responder.
            Comando::Status { .. } => {
                let mut r = self.ler(pedido.clone());
                crate::agente::sobrepor_status_ao_vivo(&mut r, &self.registro.jobs());
                if let Resposta::Status {
                    monitor: Some(m), ..
                } = &mut r
                {
                    self.sobrepor_monitor(m);
                }
                Some(r)
            }
            Comando::SaudeMonitor => {
                let mut r = self.ler(pedido.clone());
                if let Resposta::SaudeMonitor { saude } = &mut r {
                    self.sobrepor_monitor(saude);
                }
                Some(r)
            }
            c if somente_leitura(c) => Some(self.ler(pedido.clone())),
            _ => None,
        }
    }

    fn info(&self) -> InfoServidor {
        InfoServidor {
            catalogo: self.catalogo.display().to_string(),
            pid: std::process::id(),
            versao: env!("CARGO_PKG_VERSION").into(),
            monitor: self.monitor,
            binario: Some(self.identidade.clone()),
            atualizacao_pendente: travar(&self.atualizacao_pendente).clone(),
            atualizacao_recusada: travar(&self.atualizacao_recusada).clone(),
            politica_atualizacao: Some(self.politica.to_string()),
            iniciado_em: self.iniciado_em,
        }
    }

    /// Há trabalho (varredura, hash, retomada, abertura) rodando ou na fila; o monitor não conta.
    fn ocupado(&self) -> bool {
        self.registro
            .jobs()
            .iter()
            .any(|j| j.tipo != TipoJob::Monitor)
    }

    /// Registra o pedido de reinício e avisa os assinantes. Idempotente.
    fn solicitar_reinicio(&self, para: String) {
        let mut g = travar(&self.reinicio);
        if g.is_some() {
            return;
        }
        let de = self.identidade.rotulo();
        eprintln!("agente: reiniciando no lugar ({de} -> {para})");
        self.registro.reiniciando(de.clone(), para.clone());
        *g = Some(ReinicioPedido {
            de,
            para,
            caminho: PathBuf::from(&self.identidade.caminho),
        });
    }

    /// `ReiniciarAgente`: vale para qualquer política, mas só com um executável válido no disco.
    fn pedir_reinicio(&self) -> Resposta {
        let caminho = PathBuf::from(&self.identidade.caminho);
        if !Assinatura::ler(&caminho).is_some_and(|a| a.valida()) {
            return ErroAgente::Invalido(format!(
                "o executável {} não está disponível; reinício cancelado",
                caminho.display()
            ))
            .para_resposta();
        }
        let Some(versao) = validar_executavel(&caminho) else {
            return ErroAgente::Invalido(format!(
                "o executável {} não respondeu a --version; reinício cancelado",
                caminho.display()
            ))
            .para_resposta();
        };
        if let Err(aviso) = conferir_esquema(&caminho, &self.catalogo) {
            eprintln!("agente: {aviso}");
            *travar(&self.atualizacao_recusada) = Some(aviso.clone());
            return ErroAgente::Invalido(format!("reinício cancelado: {aviso}")).para_resposta();
        }
        self.solicitar_reinicio(versao);
        Resposta::Ok {
            mensagem: Some("agente reiniciando; a conexão volta em instantes".into()),
        }
    }

    /// Pausa, retoma ou cancela o trabalho em curso (`execucao` e `job` só conferem que é o
    /// esperado). Com mais de um trabalho rodando (uma faixa cada), `execucao` aponta a
    /// Varredura (só ela tem execuções); sem ela, vale o primeiro em curso, a varredura antes
    /// da curadoria. Para escolher um trabalho com precisão, use o id (`PausarJob` etc.).
    fn controlar(
        &self,
        acao: Controle,
        execucao: Option<dag_core::ExecucaoId>,
        job: Option<u64>,
    ) -> Resposta {
        let faixa = if execucao.is_some() {
            Faixa::Varredura
        } else {
            Faixa::TODAS
                .into_iter()
                .find(|f| travar(&self.faixas[f.i()].estado).ocupacao == Ocupacao::Trabalho)
                .unwrap_or(Faixa::Varredura)
        };
        let e = travar(&self.faixas[faixa.i()].estado);
        self.controlar_em_curso(faixa, &e, acao, execucao, job)
    }

    fn controlar_em_curso(
        &self,
        faixa: Faixa,
        e: &Estado,
        acao: Controle,
        execucao: Option<dag_core::ExecucaoId>,
        job: Option<u64>,
    ) -> Resposta {
        if e.ocupacao != Ocupacao::Trabalho {
            return ErroAgente::NadaEmExecucao.para_resposta();
        }
        if let (Some(pedida), Some(atual)) = (execucao, e.execucao)
            && pedida.0 != atual
        {
            return ErroAgente::NaoEncontrado(format!(
                "a execução {} não está em andamento (a atual é a {atual})",
                pedida.0
            ))
            .para_resposta();
        }
        if let (Some(pedido), Some(atual)) = (job, e.job)
            && pedido != atual
        {
            return ErroAgente::NaoEncontrado(format!(
                "o trabalho {pedido} não está em andamento (o atual é o {atual})"
            ))
            .para_resposta();
        }
        let controle = &self.faixas[faixa.i()].controle;
        let (mensagem, estado) = match acao {
            Controle::Pausar => {
                controle.pausar();
                (
                    "varredura pausando (checkpoint no próximo ponto seguro)",
                    EstadoJob::Pausado,
                )
            }
            Controle::Continuar => {
                controle.continuar();
                ("varredura retomada", EstadoJob::Executando)
            }
            Controle::Cancelar => {
                controle.cancelar();
                (
                    "varredura cancelando (o que já foi lido é gravado; dá para retomar)",
                    EstadoJob::Cancelando,
                )
            }
        };
        if let Some(j) = e.job {
            self.registro.definir_estado(j, estado);
        }
        Resposta::Ok {
            mensagem: Some(mensagem.into()),
        }
    }

    /// Controle por id de trabalho (qualquer cliente age em qualquer trabalho, em qualquer
    /// faixa).
    fn controlar_job(&self, acao: Controle, job: u64) -> Resposta {
        if self.registro.job(job).is_none() {
            return ErroAgente::NaoEncontrado(format!(
                "o trabalho {job} não existe ou já terminou (veja `dag jobs`)"
            ))
            .para_resposta();
        }
        // Cada faixa é conferida sob a trava do estado dela: o trabalhador tira o trabalho da
        // fila (e passa a `e.job`) na mesma seção crítica.
        for faixa in Faixa::TODAS {
            let e = travar(&self.faixas[faixa.i()].estado);
            if e.job == Some(job) {
                return self.controlar_em_curso(faixa, &e, acao, None, Some(job));
            }
            if !travar(&self.pendentes)
                .get(&job)
                .is_some_and(|(f, _)| *f == faixa)
            {
                continue;
            }
            if !matches!(acao, Controle::Cancelar) {
                return ErroAgente::Invalido(format!(
                    "o trabalho {job} ainda está na fila; só dá para cancelá-lo"
                ))
                .para_resposta();
            }
            travar(&self.cancelados).insert(job);
            let resposta = Resposta::Erro {
                codigo: "cancelado".into(),
                mensagem: format!("o trabalho {job} foi cancelado antes de começar"),
            };
            if let Some((_, tx)) = travar(&self.pendentes).remove(&job) {
                let _ = tx.send(Saida::Resposta(Box::new(resposta.clone())));
            }
            self.registro.finalizar(job, &resposta);
            return Resposta::Ok {
                mensagem: Some(format!("trabalho {job} cancelado na fila")),
            };
        }
        ErroAgente::NaoEncontrado(format!("o trabalho {job} não está em andamento")).para_resposta()
    }

    fn ler(&self, pedido: Pedido) -> Resposta {
        let mut g = travar(&self.leitor);
        if g.is_none() {
            match Agente::abrir_leitura(&self.catalogo) {
                Ok(a) => *g = Some(a.silencioso()),
                Err(e) => return e.para_resposta(),
            }
        }
        match g.as_mut() {
            Some(a) => a.executar_pedido(pedido),
            None => ErroAgente::Invalido("leitor indisponível".into()).para_resposta(),
        }
    }

    fn definir_monitor(&self, situacao: &'static str, motivo: Option<String>) {
        *travar(&self.monitor_vivo) = (situacao, motivo);
    }

    /// Aplica a situação viva do monitor sobre a saúde lida do Catálogo. `ativo` só vale com o
    /// batimento do próprio monitor; os demais estados vêm do agente.
    fn sobrepor_monitor(&self, m: &mut dag_core::SaudeMonitorInfo) {
        let (vivo, motivo) = travar(&self.monitor_vivo).clone();
        match vivo {
            "iniciando" | "ativo" => {
                if m.em_execucao {
                    m.situacao = "ativo".into();
                    m.situacao_motivo = None;
                } else {
                    m.situacao = "iniciando".into();
                    m.situacao_motivo = None;
                }
            }
            outro => {
                m.situacao = outro.into();
                m.situacao_motivo = motivo;
                m.em_execucao = false;
            }
        }
    }

    /// Saúde do monitor e Ponto de Confiança, lidos agora (para o fluxo de eventos).
    fn ler_monitor(
        &self,
    ) -> (
        Option<dag_core::SaudeMonitorInfo>,
        Vec<dag_core::StatusConfianca>,
    ) {
        let mut g = travar(&self.leitor);
        if g.is_none() {
            *g = Agente::abrir_leitura(&self.catalogo)
                .ok()
                .map(Agente::silencioso);
        }
        match g.as_ref().map(Agente::monitor_e_confianca) {
            Some(Ok((mut s, c))) => {
                self.sobrepor_monitor(&mut s);
                (Some(s), c)
            }
            _ => (None, Vec::new()),
        }
    }

    /// Põe o pedido na fila da faixa que o governa (e no registro, se for um trabalho longo);
    /// o monitor interno cede o lugar a quem chega na fila da Varredura.
    fn enfileirar(&self, pedido: Pedido, saida: Sender<Saida>) -> Result<(), Box<Resposta>> {
        let faixa = faixa_do(&pedido.comando);
        let f = &self.faixas[faixa.i()];
        let e = travar(&f.estado);
        let fila = travar(&f.fila);
        let Some(tx) = fila.as_ref() else {
            return Err(Box::new(encerrando()));
        };
        let job = tipo_do_job(&pedido).map(|(tipo, raizes, execucao)| {
            self.registro.novo_job(
                tipo,
                OrigemJob::from(pedido.autor),
                raizes,
                execucao,
                EstadoJob::Enfileirado,
            )
        });
        if let Some(j) = job {
            travar(&self.pendentes).insert(j, (faixa, saida.clone()));
        }
        if tx.send(Trabalho { pedido, saida, job }).is_err() {
            if let Some(j) = job {
                travar(&self.pendentes).remove(&j);
                self.registro.finalizar(j, &encerrando());
            }
            return Err(Box::new(encerrando()));
        }
        if e.ocupacao == Ocupacao::Monitor {
            f.controle.cancelar();
        }
        Ok(())
    }
}

impl crate::hub::FonteHub for Compartilhado {
    fn consultar(&self, comando: Comando) -> Option<Resposta> {
        self.imediato(&Pedido {
            autor: dag_core::Autor::Cli,
            comando,
        })
    }

    fn executar(&self, comando: Comando) -> Resposta {
        let pedido = Pedido {
            autor: dag_core::Autor::Cli,
            comando,
        };
        if let Some(r) = self.imediato(&pedido) {
            return r;
        }
        let (tx, rx) = mpsc::channel();
        if let Err(r) = self.enfileirar(pedido, tx) {
            return *r;
        }
        while let Ok(s) = rx.recv() {
            if let Saida::Resposta(r) = s {
                return *r;
            }
        }
        encerrando()
    }

    fn jobs(&self) -> Vec<dag_core::JobInfo> {
        self.registro.jobs()
    }

    fn chaves(&self) -> Vec<dag_hub::EstadoChave> {
        // Chave Varredura desligada (ADR 0009) ou o trabalho da faixa Varredura pausado.
        let faixa = &self.faixas[Faixa::Varredura.i()];
        vec![crate::hub::chave_varredura(
            self.chaves.pausada(dag_core::Chave::Varredura)
                || faixa.controle.estado() == EstadoControle::Pausado,
        )]
    }

    fn encerrando(&self) -> bool {
        self.parar.load(Ordering::SeqCst)
    }
}

fn encerrando() -> Resposta {
    Resposta::Erro {
        codigo: "agente_encerrando".into(),
        mensagem: "o agente está encerrando".into(),
    }
}

// ---------------------------------------------------------------------- vigia

/// Lê o monitor e o Ponto de Confiança de tempos em tempos e os publica a quem assina (só há
/// leitura quando alguém assinou), mais a batida de sinal de vida.
fn vigiar(comp: &Arc<Compartilhado>) {
    let mut ultima_leitura = Instant::now()
        .checked_sub(INTERVALO_VIGIA)
        .unwrap_or_else(Instant::now);
    let mut ultima_batida = Instant::now();
    while !comp.parar.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(100));
        if !comp.registro.tem_assinantes() {
            continue;
        }
        if ultima_leitura.elapsed() >= INTERVALO_VIGIA {
            ultima_leitura = Instant::now();
            if let (Some(saude), confianca) = comp.ler_monitor() {
                comp.registro.observar_monitor(saude, confianca);
            }
        }
        if ultima_batida.elapsed() >= INTERVALO_BATIDA {
            ultima_batida = Instant::now();
            comp.registro.batida();
        }
    }
}

/// Vigia o executável do agente: ao ser trocado por um arquivo válido e estável, aplica a
/// política (reinicia, espera não haver trabalho ou só avisa).
fn vigiar_binario(comp: &Arc<Compartilhado>, intervalo: Duration, estabilidade: Duration) {
    let caminho = PathBuf::from(&comp.identidade.caminho);
    let mut detector = DetectorTroca::novo(comp.identidade.assinatura(), estabilidade);
    let mut pendente: Option<(Assinatura, String)> = None;
    let mut proxima = Instant::now() + intervalo;
    while !comp.parar.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(50));
        if Instant::now() < proxima || travar(&comp.reinicio).is_some() {
            continue;
        }
        let troca = detector.observar(Instant::now(), Assinatura::ler(&caminho));
        proxima = Instant::now()
            + match troca {
                Troca::Aguardando => estabilidade.max(Duration::from_millis(50)),
                _ => intervalo,
            };
        if let Troca::Estavel(a) = troca
            && pendente.as_ref().is_none_or(|(p, _)| *p != a)
        {
            if let Some(v) = validar_executavel(&caminho) {
                if let Err(aviso) = conferir_esquema(&caminho, &comp.catalogo) {
                    // Não reexecuta: o processo atual segue com o inode antigo mapeado. Se o
                    // arquivo mudar de novo, a conferência se repete.
                    eprintln!("agente: {aviso}");
                    *travar(&comp.atualizacao_recusada) = Some(aviso);
                    *travar(&comp.atualizacao_pendente) = None;
                    pendente = None;
                    detector.aceitar(a);
                    continue;
                }
                *travar(&comp.atualizacao_recusada) = None;
                *travar(&comp.atualizacao_pendente) = Some(v.clone());
                pendente = Some((a, v));
            } else {
                eprintln!(
                    "agente: o executável novo em {} não respondeu a --version; ignorado",
                    caminho.display()
                );
                detector.aceitar(a);
            }
        }
        if let Some((_, v)) = &pendente {
            match decidir(comp.politica, comp.ocupado(), false) {
                Acao::Reiniciar => comp.solicitar_reinicio(v.clone()),
                Acao::Aguardar | Acao::SoAvisar => {}
            }
        }
    }
}

// ---------------------------------------------------------------------- trabalho

enum Passo {
    Sair,
    Trabalho(Trabalho),
    /// Cancelado na fila antes de começar: já foi respondido.
    Pular,
    Monitor,
    Esperar,
}

/// Laço de uma faixa. Só a Varredura roda a Abertura (`job_abertura`) e o monitor.
fn trabalhar(
    mut agente: Agente,
    rx: &Receiver<Trabalho>,
    comp: &Arc<Compartilhado>,
    faixa: Faixa,
    job_abertura: Option<u64>,
) {
    let f = &comp.faixas[faixa.i()];
    let com_monitor = comp.monitor && faixa == Faixa::Varredura;
    let mut tentar_monitor = com_monitor;
    let mut pendente: Option<Trabalho> = None;
    let mut ultimo_erro_monitor: Option<String> = None;
    if let Some(job) = job_abertura {
        recuperar_ao_abrir(&mut agente, comp, job);
    }
    if com_monitor {
        comp.definir_monitor("iniciando", None);
    }
    loop {
        let passo = {
            let mut e = travar(&f.estado);
            if comp.parar.load(Ordering::SeqCst) {
                Passo::Sair
            } else {
                let proximo = pendente.take().map_or_else(|| rx.try_recv(), Ok);
                match proximo {
                    Ok(t) => {
                        if let Some(j) = t.job {
                            travar(&comp.pendentes).remove(&j);
                        }
                        if t.job.is_some_and(|j| travar(&comp.cancelados).remove(&j)) {
                            Passo::Pular
                        } else {
                            e.ocupacao = Ocupacao::Trabalho;
                            e.execucao = None;
                            e.job = t.job;
                            f.controle.reiniciar();
                            if let Some(j) = t.job {
                                comp.registro.iniciar(j);
                            }
                            Passo::Trabalho(t)
                        }
                    }
                    Err(mpsc::TryRecvError::Disconnected) => Passo::Sair,
                    Err(mpsc::TryRecvError::Empty) if tentar_monitor => {
                        tentar_monitor = false;
                        e.ocupacao = Ocupacao::Monitor;
                        e.execucao = None;
                        e.job = None;
                        f.controle.reiniciar();
                        Passo::Monitor
                    }
                    Err(mpsc::TryRecvError::Empty) => Passo::Esperar,
                }
            }
        };
        match passo {
            Passo::Sair => break,
            Passo::Pular => {}
            Passo::Trabalho(t) => {
                if com_monitor {
                    comp.definir_monitor(
                        "pausado_por_trabalho",
                        Some("o escritor está ocupado com um trabalho do agente".into()),
                    );
                }
                rodar(&mut agente, comp, faixa, t);
                tentar_monitor = com_monitor;
                if com_monitor {
                    comp.definir_monitor("iniciando", None);
                }
            }
            Passo::Monitor => {
                rodar_monitor(&mut agente, comp, &mut ultimo_erro_monitor);
                let mut e = travar(&f.estado);
                e.ocupacao = Ocupacao::Ocioso;
                e.job = None;
            }
            Passo::Esperar => match rx.recv_timeout(REPETIR_MONITOR) {
                Ok(t) => pendente = Some(t),
                Err(RecvTimeoutError::Timeout) => tentar_monitor = com_monitor,
                Err(RecvTimeoutError::Disconnected) => break,
            },
        }
    }
    // Pedidos que ficaram na fila não rodam: o cliente é avisado.
    let mut sobras: Vec<Trabalho> = pendente.into_iter().collect();
    while let Ok(t) = rx.try_recv() {
        sobras.push(t);
    }
    for t in sobras {
        if let Some(j) = t.job {
            travar(&comp.pendentes).remove(&j);
            if !travar(&comp.cancelados).remove(&j) {
                comp.registro.finalizar(j, &encerrando());
            }
        }
        let _ = t.saida.send(Saida::Resposta(Box::new(encerrando())));
    }
    // A última faixa a sair consolida o WAL (com outra ainda gravando, o checkpoint só atrasaria).
    if comp.faixas_vivas.fetch_sub(1, Ordering::SeqCst) == 1 {
        agente.checkpoint();
    }
}

/// Callback de progresso de um trabalho: guarda no registro (que avisa quem assina) e, se
/// `saida` existir, repassa a quem pediu, ambos na mesma cadência limitada.
fn progresso_do_job(
    comp: &Arc<Compartilhado>,
    faixa: Faixa,
    job: Option<u64>,
    saida: Option<Sender<Saida>>,
    base: Option<crate::agente::CallbackProgresso>,
) -> crate::agente::CallbackProgresso {
    let limitador = Mutex::new(Limitador::default());
    let c = Arc::clone(comp);
    Arc::new(move |p: &Progresso| {
        if let Progresso::Inventario(i) | Progresso::Reconciliacao(i) = p {
            travar(&c.faixas[faixa.i()].estado).execucao = Some(i.execucao.0);
            if let Some(j) = job {
                c.registro.definir_execucao(j, i.execucao.0);
            }
        }
        if let Some(b) = &base {
            b(p);
        }
        if travar(&limitador).permitir(p) {
            if let Some(j) = job {
                c.registro.progresso(j, p);
            }
            if let Some(tx) = &saida {
                let _ = tx.send(Saida::Progresso(p.clone()));
            }
        }
    })
}

/// Execuções interrompidas, retomada e verificação das Raízes antes de atender pedidos e
/// monitorar. Pedidos que chegam esperam na fila; `Cancelar` e o encerramento a interrompem.
fn recuperar_ao_abrir(agente: &mut Agente, comp: &Arc<Compartilhado>, job: u64) {
    if comp.parar.load(Ordering::SeqCst) {
        comp.registro.finalizar(job, &encerrando());
        return;
    }
    {
        let f = &comp.faixas[Faixa::Varredura.i()];
        let mut e = travar(&f.estado);
        e.ocupacao = Ocupacao::Trabalho;
        e.execucao = None;
        e.job = Some(job);
        f.controle.reiniciar();
    }
    agente.definir_progresso(Some(progresso_do_job(
        comp,
        Faixa::Varredura,
        Some(job),
        None,
        Some(progresso_stderr()),
    )));
    let resposta = match agente.recuperar_ao_abrir(&comp.abertura) {
        Ok(r) if r.relevante() => {
            eprintln!("agente: {r}");
            for a in &r.avisos {
                eprintln!("agente: aviso: {a}");
            }
            Resposta::Ok {
                mensagem: Some(r.to_string()),
            }
        }
        Ok(_) => Resposta::Ok { mensagem: None },
        Err(e) => {
            eprintln!("agente: recuperação ao abrir falhou: {e}");
            e.para_resposta()
        }
    };
    agente.definir_progresso(None);
    {
        let mut e = travar(&comp.faixas[Faixa::Varredura.i()].estado);
        e.ocupacao = Ocupacao::Ocioso;
        e.execucao = None;
        e.job = None;
    }
    comp.registro.finalizar(job, &resposta);
}

fn rodar(agente: &mut Agente, comp: &Arc<Compartilhado>, faixa: Faixa, t: Trabalho) {
    let Trabalho { pedido, saida, job } = t;
    agente.definir_progresso(Some(progresso_do_job(
        comp,
        faixa,
        job,
        Some(saida.clone()),
        None,
    )));
    let r = agente.executar_pedido(pedido);
    agente.definir_progresso(None);
    {
        let mut e = travar(&comp.faixas[faixa.i()].estado);
        e.ocupacao = Ocupacao::Ocioso;
        e.execucao = None;
        e.job = None;
    }
    if let Some(j) = job {
        comp.registro.finalizar(j, &r);
    }
    let _ = saida.send(Saida::Resposta(Box::new(r)));
}

fn rodar_monitor(agente: &mut Agente, comp: &Arc<Compartilhado>, ultimo_erro: &mut Option<String>) {
    // Só aparece como trabalho se a tentativa anterior não falhou do mesmo jeito (sem monitor
    // possível, a repetição a cada minuto não vira ruído no fluxo de eventos).
    let job = ultimo_erro.is_none().then(|| {
        let j = comp.registro.novo_job(
            TipoJob::Monitor,
            OrigemJob::Monitor,
            Vec::new(),
            None,
            EstadoJob::Executando,
        );
        travar(&comp.faixas[Faixa::Varredura.i()].estado).job = Some(j);
        j
    });
    comp.definir_monitor("iniciando", None);
    agente.definir_progresso(Some(progresso_stderr()));
    let r = agente.executar(Comando::Monitorar {
        raizes: Vec::new(),
        reconciliar_a_cada_s: None,
        sem_hash: false,
    });
    agente.definir_progresso(None);
    if let Some(j) = job {
        comp.registro.finalizar(j, &r);
    }
    match r {
        Resposta::Erro { mensagem, .. } => {
            comp.definir_monitor("parado", Some(mensagem.clone()));
            if ultimo_erro.as_ref() != Some(&mensagem) {
                eprintln!("agente: monitor não iniciado: {mensagem}");
                *ultimo_erro = Some(mensagem);
            }
        }
        _ => {
            *ultimo_erro = None;
            comp.definir_monitor(
                "pausado_por_trabalho",
                Some("cedeu o escritor a um pedido".into()),
            );
            if !comp.parar.load(Ordering::SeqCst) {
                eprintln!("agente: monitor pausado para atender um pedido");
            }
        }
    }
}

/// Limita a cadência do progresso (por tipo), sem perder trocas de fase nem o fim.
#[derive(Default)]
struct Limitador {
    ultimo: [Option<Instant>; 5],
    fase: [Option<FaseInventario>; 2],
}

impl Limitador {
    fn permitir(&mut self, p: &Progresso) -> bool {
        let (slot, importante) = match p {
            Progresso::Mensagem { .. } | Progresso::Passo(_) => return true,
            Progresso::Inventario(i) => {
                let novo = self.fase[0] != Some(i.fase);
                self.fase[0] = Some(i.fase);
                (0, novo)
            }
            Progresso::Reconciliacao(i) => {
                let novo = self.fase[1] != Some(i.fase);
                self.fase[1] = Some(i.fase);
                (1, novo)
            }
            // A montagem da fila e o primeiro quadro com os totais definitivos passam sempre.
            Progresso::Hash(h) => (
                2,
                h.preparando
                    || h.finalizado
                    || h.janela_ms == 0
                    || (h.arquivos_total > 0 && h.arquivos_feitos >= h.arquivos_total),
            ),
            Progresso::Conteineres(c) => (
                4,
                c.andamento.preparando
                    || c.andamento.finalizado
                    || c.andamento.janela_ms == 0
                    || (c.andamento.arquivos_total > 0
                        && c.andamento.arquivos_feitos >= c.andamento.arquivos_total),
            ),
            Progresso::Verificacao(h) => (
                3,
                h.preparando
                    || h.finalizado
                    || h.janela_ms == 0
                    || (h.arquivos_total > 0 && h.arquivos_feitos >= h.arquivos_total),
            ),
        };
        let agora = Instant::now();
        let vencido =
            self.ultimo[slot].is_none_or(|t| agora.duration_since(t) >= INTERVALO_PROGRESSO);
        if importante || vencido {
            self.ultimo[slot] = Some(agora);
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn juncao_distingue_prazo_e_panico() {
        let fim = Instant::now() + Duration::from_millis(300);
        assert_eq!(
            juntar_detalhe(std::thread::spawn(|| ()), fim, "ok"),
            Juncao::Terminou
        );
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let preso = std::thread::spawn(move || {
            let _ = rx.recv();
        });
        let curto = Instant::now() + Duration::from_millis(50);
        assert_eq!(juntar_detalhe(preso, curto, "preso"), Juncao::Prazo);
        drop(tx);
        let p = std::thread::spawn(|| std::panic::panic_any("falha de teste"));
        assert_eq!(
            juntar_detalhe(p, Instant::now() + Duration::from_secs(10), "pânico"),
            Juncao::Panico
        );
    }

    #[test]
    fn cadastrar_e_homologar_vao_para_a_faixa_calibre() {
        let cad = Comando::BibliotecaCadastrar { itens: vec![1] };
        let hom = Comando::BibliotecaHomologar {
            item: 1,
            aprovacao: None,
        };
        assert_eq!(faixa_do(&cad), Faixa::Calibre);
        assert_eq!(faixa_do(&hom), Faixa::Calibre);
        assert_eq!(
            faixa_do(&Comando::BibliotecaProcessar {
                limite: None,
                ia: false
            }),
            Faixa::Leitura
        );
        // Ambos continuam registrados como trabalho longo (job `Biblioteca`).
        let pedido = Pedido {
            autor: dag_core::Autor::Gui,
            comando: cad,
        };
        assert!(tipo_do_job(&pedido).is_some());
    }

    #[test]
    fn limitador_nunca_descarta_o_quadro_final_do_hash() {
        use dag_core::ProgressoHash;
        let hash = |feitos, finalizado| {
            Progresso::Hash(ProgressoHash {
                arquivos_total: 100,
                arquivos_feitos: feitos,
                janela_ms: 5_000,
                finalizado,
                ..ProgressoHash::default()
            })
        };
        let mut l = Limitador::default();
        assert!(l.permitir(&hash(10, false)), "o primeiro passa");
        assert!(!l.permitir(&hash(20, false)), "dentro do intervalo, cai");
        // Fim da etapa com erros: feitos < total (o total do hash conta linhas, os erros de
        // hard link contam uma); sem a marca de final o quadro era descartado e o painel ficava
        // com o parcial.
        assert!(l.permitir(&hash(99, true)), "o quadro final sempre passa");
    }

    #[test]
    fn so_o_proprio_uid_e_aceito() {
        assert!(uid_autorizado(1000, 1000));
        assert!(!uid_autorizado(1001, 1000));
        assert!(!uid_autorizado(0, 1000));
    }
}
