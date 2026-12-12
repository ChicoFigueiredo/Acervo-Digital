//! Etapa de Hash Completo (BLAKE3) e Verificação de Integridade, somente-leitura.
//!
//! # Pipeline
//!
//! ```text
//!  fila_hash (SQLite) ──reserva──▶ coordenador ──ItemFila──▶ leitores do disco A (O_RDONLY, BLAKE3)
//!        ▲                            │  ▲     ├──────────────▶ leitores do disco B
//!        └── hash gravado em tx curta ┘  │     └──────────────▶ ...
//!                                        └──── canal único ◀── (grupo, item, Saida)
//! ```
//!
//! * **Um grupo de leitores por Dispositivo Físico.** Os volumes pendentes são agrupados pelo
//!   dispositivo (`volumes.device_id`); volumes sem dispositivo conhecido formam um grupo cada.
//!   Cada grupo tem seu próprio canal e `threads_por_disco` leitores (padrão 1), então volumes do
//!   mesmo disco nunca competem entre si pela cabeça de leitura e discos diferentes leem ao
//!   mesmo tempo. No máximo `max_discos` grupos ativos de uma vez (os demais esperam a vez).
//!   A fila persistente (`fila_hash`) não mudou: o filtro por disco é só a consulta de reserva.
//! * Leitores só leem e calculam; o coordenador (a thread que chama `executar`) é o único
//!   escritor do Catálogo e grava em transações curtas.
//! * O hash só é gravado depois da leitura inteira **e** de uma segunda conferência (`fstat` e
//!   `stat` do caminho): se tamanho, mtime, ctime ou inode mudaram durante a leitura, nada é
//!   gravado e o caso vai para `scan_errors` ("alterado durante leitura"). Hash parcial nunca é
//!   persistido (CA-A18).
//! * Reuso (CA-A25): arquivo cuja evidência guardada com o hash (tamanho, mtime, ctime, inode)
//!   ainda bate com o inventário não é lido.
//! * Hard links: uma leitura por arquivo físico; o hash vale para todos os caminhos (CA-A19).
//! * Pausa/cancelamento via [`ControleScan`]. Cancelar interrompe as leituras em andamento
//!   (descartadas, itens voltam a `pendente`); retomar é chamar a etapa de novo: arquivos já
//!   concluídos têm hash válido e não são relidos.
//! * Abre com `O_RDONLY | O_NOATIME` (sem `NOATIME` se o kernel recusar com `EPERM`), nunca
//!   escreve, não segue symlinks (`O_NOFOLLOW`).

use std::collections::{HashMap, VecDeque};
use std::ffi::OsStr;
use std::fs::{File, Metadata, OpenOptions};
use std::io::{ErrorKind, Read};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dag_core::{ArquivoId, ExecucaoId, LeituraEmCurso};
use dag_store::Catalogo;
use dag_store::hashes::{self, FiltroVerificacao, ItemFila, TipoFila};
use dag_store::inventario::{self, EstadoScan, NovoProblema, Severidade};
use rustix::fs::{Advice, OFlags};

use crate::controle::{ControleScan, EstadoControle};
use crate::erro::ErroScan;
use crate::scan::DesfechoScan;

mod reteste;

/// Como a etapa terminou (mesmos desfechos do scan).
pub type Desfecho = DesfechoScan;

/// Parâmetros da etapa. Os padrões são conservadores: disco é o gargalo (A-21).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigHash {
    /// Leitores simultâneos **por Dispositivo Físico** (padrão 1: o gargalo é o disco, e mais de
    /// uma leitura simultânea no mesmo HDD só aumenta as buscas).
    pub threads_por_disco: usize,
    /// Máximo de discos lendo ao mesmo tempo (padrão 16); os excedentes esperam um disco acabar.
    pub max_discos: usize,
    /// Limite global de leitura em bytes por segundo (`None` = sem limite).
    pub limite_bytes_por_seg: Option<u64>,
    /// Tamanho do buffer de leitura de cada leitor (padrão 1 MiB).
    pub tamanho_buffer: usize,
    /// Intervalo mínimo entre chamadas do callback de progresso.
    pub intervalo_de_progresso: Duration,
    /// Itens reservados por disco ao mesmo tempo (0 = automático: 32 por thread, mínimo 64).
    /// Lotes grandes evitam consultar a fila a cada poucos arquivos; testes usam valores
    /// pequenos para observar pausa e cancelamento no meio do trabalho.
    pub reserva_por_disco: usize,
    /// A partir deste tamanho o arquivo é "grande": aparece em `lendo` no progresso e tem o
    /// andamento gravado na fila (batimento) enquanto é lido (padrão 256 MiB).
    pub limiar_arquivo_grande: u64,
    /// Intervalo mínimo entre batimentos gravados no Catálogo (padrão 3 s). Uma transação para
    /// todos os arquivos grandes em leitura; só grava o que avançou.
    pub intervalo_batimento: Duration,
    /// Limite vivo de discos simultâneos: quando presente vale no lugar de `max_discos` e é
    /// relido antes de ligar cada novo disco (os que já leem terminam).
    pub max_discos_vivo: Option<crate::config::LimiteVivo>,
}

impl Default for ConfigHash {
    fn default() -> Self {
        Self {
            threads_por_disco: 1,
            max_discos: 16,
            limite_bytes_por_seg: None,
            tamanho_buffer: 1 << 20,
            intervalo_de_progresso: Duration::from_millis(250),
            reserva_por_disco: 0,
            limiar_arquivo_grande: 256 << 20,
            intervalo_batimento: Duration::from_secs(3),
            max_discos_vivo: None,
        }
    }
}

/// Andamento de um Dispositivo Físico (ou de um volume sem dispositivo conhecido).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProgressoDisco {
    /// Nome para exibição (rótulo, modelo ou identificador do dispositivo).
    pub disco: String,
    /// Volumes do Catálogo que estão neste disco e têm trabalho.
    pub volumes: Vec<i64>,
    /// Leituras físicas resolvidas neste disco (hasheadas, com erro ou alteradas).
    pub arquivos_feitos: u64,
    pub arquivos_total: u64,
    pub bytes_lidos: u64,
    pub bytes_total: u64,
    /// Vazão média desde que o disco começou a ser lido.
    pub bytes_por_seg: f64,
    /// Já começou e ainda tem trabalho.
    pub ativo: bool,
    pub concluido: bool,
    /// Threads de leitura deste disco (configuração em vigor).
    pub threads: u32,
    /// Leituras em curso agora (no máximo `threads`).
    pub leitores_ativos: u32,
    /// Arquivos grandes em leitura agora, com os bytes já lidos de cada um.
    pub lendo: Vec<LeituraEmCurso>,
}

/// Instantâneo de progresso da etapa.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProgressoHash {
    /// Linhas de arquivo resolvidas (hasheadas, reaproveitadas ou com erro).
    pub arquivos_feitos: u64,
    pub arquivos_total: u64,
    /// Bytes efetivamente lidos do disco até agora.
    pub bytes_lidos: u64,
    /// Bytes a ler (soma dos arquivos físicos enfileirados).
    pub bytes_total: u64,
    pub bytes_por_seg: f64,
    pub reaproveitados: u64,
    /// Um item por disco, na ordem em que foram agendados.
    pub discos: Vec<ProgressoDisco>,
    /// Execução cuja fila está sendo processada.
    pub execucao: i64,
    pub threads_por_disco: u32,
    pub max_discos: u32,
    /// Arquivos com erro até agora.
    pub erros: u64,
    /// Arquivos resolvidos por segundo na janela móvel de `bytes_por_seg`.
    pub arquivos_por_seg: f64,
    /// Largura da janela móvel (ms).
    pub janela_ms: u64,
    /// Tempo desde o início da etapa (inclui a montagem da fila).
    pub decorrido_ms: u64,
    /// A fila ainda está sendo montada (totais provisórios).
    pub preparando: bool,
    /// Último quadro da etapa: totais finais (nada pendente se não foi cancelada).
    pub finalizado: bool,
}

/// Resultado da etapa de hash.
#[derive(Debug, Clone, PartialEq)]
pub struct ResultadoHash {
    pub desfecho: Desfecho,
    /// Linhas de arquivo que receberam hash nesta etapa (um hard link com vários caminhos conta
    /// cada caminho; a leitura física foi uma só, veja `bytes_lidos`).
    pub hasheados: u64,
    /// Linhas de arquivo que já tinham hash válido e não foram lidas.
    pub reaproveitados: u64,
    /// Bytes lidos do disco (inclui leituras descartadas por alteração/cancelamento).
    pub bytes_lidos: u64,
    /// Arquivos que não puderam ser hasheados (acesso, sumiu, mudou durante a leitura).
    pub erros: u64,
    pub duracao: Duration,
}

/// Resultado da Verificação de Integridade.
#[derive(Debug, Clone, PartialEq)]
pub struct ResultadoVerificacao {
    pub desfecho: Desfecho,
    /// Execução (`scan_runs`, modo `verificacao`) que registra a verificação.
    pub execucao_id: i64,
    /// Linhas de arquivo conferidas (ok + divergentes).
    pub verificados: u64,
    /// Arquivos cujo conteúdo não bate com o hash guardado (o hash guardado não é alterado).
    pub divergentes: Vec<ArquivoId>,
    /// Arquivos que mudaram legitimamente (tamanho, mtime ou inode) e por isso foram pulados.
    pub alterados: u64,
    pub erros: u64,
    pub bytes_lidos: u64,
    pub duracao: Duration,
}

type CallbackProgresso = Box<dyn FnMut(&ProgressoHash) + Send>;
type Gancho = Arc<dyn Fn(&Path) + Send + Sync>;
/// Chamado depois de cada pedaço lido, com o caminho e os bytes lidos do arquivo até ali.
type GanchoPedaco = Arc<dyn Fn(&Path, u64) + Send + Sync>;

fn agora() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

// ------------------------------------------------------------------ API pública

/// Etapa de Hash Completo das execuções do Full Scan.
pub struct EtapaHash {
    execucao: ExecucaoId,
    config: ConfigHash,
    controle: ControleScan,
    progresso: Option<CallbackProgresso>,
    gancho: Option<Gancho>,
    gancho_pedaco: Option<GanchoPedaco>,
}

impl std::fmt::Debug for EtapaHash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EtapaHash")
            .field("execucao", &self.execucao)
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl EtapaHash {
    /// Hasheia os arquivos vistos na execução `execucao`.
    #[must_use]
    pub fn nova(execucao: ExecucaoId) -> Self {
        Self {
            execucao,
            config: ConfigHash::default(),
            controle: ControleScan::novo(),
            progresso: None,
            gancho: None,
            gancho_pedaco: None,
        }
    }

    #[must_use]
    pub fn com_config(mut self, cfg: ConfigHash) -> Self {
        self.config = cfg;
        self
    }

    #[must_use]
    pub fn com_controle(mut self, c: ControleScan) -> Self {
        self.controle = c;
        self
    }

    /// Ponto de teste: chamado na thread leitora depois de cada pedaço lido (permite deixar a
    /// leitura lenta e observar o andamento no meio do arquivo). Não faz parte da API estável.
    #[doc(hidden)]
    #[must_use]
    pub fn com_gancho_durante_leitura(
        mut self,
        f: impl Fn(&Path, u64) + Send + Sync + 'static,
    ) -> Self {
        self.gancho_pedaco = Some(Arc::new(f));
        self
    }

    /// Callback de progresso, chamado na thread que executa a etapa.
    #[must_use]
    pub fn com_progresso(mut self, f: impl FnMut(&ProgressoHash) + Send + 'static) -> Self {
        self.progresso = Some(Box::new(f));
        self
    }

    /// Ponto de teste: chamado com o caminho depois que o arquivo foi lido por inteiro e antes
    /// da conferência final. Não faz parte da API estável.
    #[doc(hidden)]
    #[must_use]
    pub fn com_gancho_apos_leitura(mut self, f: impl Fn(&Path) + Send + Sync + 'static) -> Self {
        self.gancho = Some(Arc::new(f));
        self
    }

    /// Executa a etapa.
    ///
    /// # Errors
    /// Falha do Catálogo ou execução inexistente. Problemas com arquivos individuais não são
    /// erros: ficam em `scan_errors` e na contagem `erros`.
    pub fn executar(mut self, cat: &mut Catalogo) -> Result<ResultadoHash, ErroScan> {
        let inicio = Instant::now();
        let run_id = self.execucao.0;
        let t = agora();
        // Montar a fila de um Catálogo grande leva minutos: avisa já, para a interface mostrar
        // "montando a fila" em vez de nada.
        if let Some(cb) = self.progresso.as_mut() {
            cb(&ProgressoHash {
                execucao: run_id,
                threads_por_disco: u32::try_from(self.config.threads_por_disco.max(1))
                    .unwrap_or(u32::MAX),
                max_discos: u32::try_from(self.config.max_discos.max(1)).unwrap_or(u32::MAX),
                preparando: true,
                ..ProgressoHash::default()
            });
        }
        let (fase_anterior, resumo) = cat.armazem_mut().transacao_imediata(
            |tx| -> Result<(String, hashes::ResumoFila), ErroScan> {
                let fase = hashes::fase_da_execucao(tx, run_id)?
                    .ok_or(ErroScan::ExecucaoInexistente(run_id))?;
                hashes::definir_fase(tx, run_id, "hash")?;
                // A execução volta a `em_andamento` enquanto o hash roda (um status terminal
                // do inventário, como `concluida_com_erros`, enganaria quem lê o Catálogo); uma
                // queda agora deixa `em_andamento`, que a abertura detecta como interrompida.
                inventario::definir_estado(tx, run_id, EstadoScan::EmAndamento, None, t)?;
                hashes::definir_parada_deliberada(tx, run_id, false)?;
                hashes::liberar_reservas(tx, TipoFila::Hash, t)?;
                let resumo = hashes::preparar_fila_hash(tx, run_id, t)?;
                Ok((fase, resumo))
            },
        )?;
        let sem_hash_linhas = resumo.candidatos - resumo.reaproveitados;
        let controle = self.controle.clone();
        let (gancho_reteste, pedaco_reteste) = (self.gancho.clone(), self.gancho_pedaco.clone());
        let motor = Motor {
            tipo: TipoFila::Hash,
            fase: "hash",
            run_id,
            config: self.config,
            controle: self.controle,
            progresso: self.progresso,
            gancho: self.gancho,
            gancho_pedaco: self.gancho_pedaco,
            arquivos_total: resumo.candidatos,
            bytes_total: resumo.bytes_total,
            reaproveitados: resumo.reaproveitados,
            erros: 0,
            amostras: VecDeque::new(),
            finalizado: false,
        };
        let mut r = match motor.rodar(cat, inicio) {
            Ok(r) => r,
            Err(e) => {
                // Falha do Catálogo no meio: não deixa `em_andamento` num processo que segue
                // vivo (a abertura retoma uma execução interrompida).
                let _ = cat
                    .armazem_mut()
                    .transacao_imediata(|tx| -> Result<(), ErroScan> {
                        inventario::definir_estado(
                            tx,
                            run_id,
                            EstadoScan::Interrompida,
                            None,
                            agora(),
                        )?;
                        Ok(())
                    });
                return Err(e);
            }
        };
        // Reteste único dos arquivos vivos (mudaram ou sumiram durante o hash): estável = hasheado
        // e sem erro nenhum; ainda mudando ou sumido = problema esperado.
        if !r.cancelado {
            let recuperados = reteste::executar(
                cat,
                run_id,
                &controle,
                gancho_reteste.as_ref(),
                pedaco_reteste.as_ref(),
            )?;
            r.erros = r.erros.saturating_sub(recuperados);
            r.feitos_ok += recuperados;
        }
        let json = serde_json::json!({
            "candidatos": resumo.candidatos, "reaproveitados": resumo.reaproveitados,
            "sem_hash_no_inicio": sem_hash_linhas, "hasheados": r.feitos_ok,
            "bytes_lidos": r.bytes_lidos, "erros": r.erros, "cancelado": r.cancelado,
        })
        .to_string();
        let fase_final = if fase_anterior == "hash" || fase_anterior == "verificacao" {
            "concluida".to_owned()
        } else {
            fase_anterior
        };
        let mut estado_final = EstadoScan::Concluida;
        cat.armazem_mut()
            .transacao_imediata(|tx| -> Result<(), ErroScan> {
                hashes::salvar_contadores_etapa(tx, run_id, "hash", &json)?;
                // Estado final: `concluida_com_erros` só com erro real; avisos, esperados e
                // aceitos dão `concluida_com_avisos`; sem nada, `concluida`. A fase diz se ainda
                // falta hash.
                let final_ = inventario::estado_final(tx, run_id)?;
                estado_final = final_;
                if r.cancelado {
                    // Encerramento do programa continua sozinho na próxima abertura; cancelamento
                    // do usuário não.
                    hashes::definir_parada_deliberada(tx, run_id, !controle.encerrando())?;
                    if controle.encerrando() {
                        inventario::definir_estado(
                            tx,
                            run_id,
                            EstadoScan::Interrompida,
                            None,
                            agora(),
                        )?;
                        tx.execute(
                            "UPDATE scan_runs SET retomada_automatica = 1 WHERE id = ?1",
                            [run_id],
                        )?;
                    } else {
                        inventario::definir_estado(tx, run_id, final_, None, agora())?;
                        inventario::limpar_retomada_automatica(tx, run_id)?;
                    }
                } else {
                    hashes::definir_fase(tx, run_id, &fase_final)?;
                    inventario::definir_estado(tx, run_id, final_, None, agora())?;
                    inventario::limpar_retomada_automatica(tx, run_id)?;
                }
                Ok(())
            })?;
        let desfecho = if r.cancelado {
            Desfecho::Cancelada
        } else {
            Desfecho::de_estado(estado_final)
        };
        Ok(ResultadoHash {
            desfecho,
            hasheados: r.feitos_ok,
            reaproveitados: resumo.reaproveitados,
            bytes_lidos: r.bytes_lidos,
            erros: r.erros,
            duracao: inicio.elapsed(),
        })
    }
}

/// Verificação de Integridade (A-33): relê arquivos que já têm hash e compara com o guardado.
/// Nunca modifica os arquivos nem sobrescreve o hash guardado; só grava `verified_at` e
/// `verification_state` (`ok` ou `divergente`).
pub struct VerificacaoIntegridade {
    volumes: Vec<i64>,
    raizes: Vec<PathBuf>,
    config: ConfigHash,
    controle: ControleScan,
    progresso: Option<CallbackProgresso>,
}

impl std::fmt::Debug for VerificacaoIntegridade {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VerificacaoIntegridade")
            .field("volumes", &self.volumes)
            .field("raizes", &self.raizes)
            .finish_non_exhaustive()
    }
}

impl VerificacaoIntegridade {
    /// Verifica todo o Catálogo (use [`volumes`](Self::volumes) ou [`raizes`](Self::raizes)
    /// para restringir).
    #[must_use]
    pub fn nova() -> Self {
        Self {
            volumes: Vec::new(),
            raizes: Vec::new(),
            config: ConfigHash::default(),
            controle: ControleScan::novo(),
            progresso: None,
        }
    }

    /// Restringe a estes volumes (ids do Catálogo).
    #[must_use]
    pub fn volumes(mut self, ids: impl IntoIterator<Item = dag_core::VolumeId>) -> Self {
        self.volumes.extend(ids.into_iter().map(|v| v.0));
        self
    }

    /// Restringe a estas pastas/arquivos (caminhos absolutos).
    #[must_use]
    pub fn raizes(mut self, caminhos: impl IntoIterator<Item = PathBuf>) -> Self {
        self.raizes.extend(caminhos);
        self
    }

    #[must_use]
    pub fn com_config(mut self, cfg: ConfigHash) -> Self {
        self.config = cfg;
        self
    }

    #[must_use]
    pub fn com_controle(mut self, c: ControleScan) -> Self {
        self.controle = c;
        self
    }

    #[must_use]
    pub fn com_progresso(mut self, f: impl FnMut(&ProgressoHash) + Send + 'static) -> Self {
        self.progresso = Some(Box::new(f));
        self
    }

    /// Executa a verificação.
    ///
    /// # Errors
    /// Falha do Catálogo.
    pub fn executar(self, cat: &mut Catalogo) -> Result<ResultadoVerificacao, ErroScan> {
        let inicio = Instant::now();
        let t = agora();
        let raizes_json = serde_json::to_string(
            &self
                .raizes
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
        )
        .map_err(|e| ErroScan::Interno(e.to_string()))?;
        let (run_id, total) =
            cat.armazem_mut()
                .transacao_imediata(|tx| -> Result<(i64, (u64, u64)), ErroScan> {
                    let run_id =
                        inventario::criar_execucao(tx, "verificacao", &raizes_json, None, t)?;
                    hashes::definir_fase(tx, run_id, "verificacao")?;
                    hashes::limpar_fila(tx, TipoFila::Verificacao)?;
                    if self.volumes.is_empty() && self.raizes.is_empty() {
                        hashes::enfileirar_verificacao(tx, FiltroVerificacao::Tudo, t)?;
                    }
                    for v in &self.volumes {
                        hashes::enfileirar_verificacao(tx, FiltroVerificacao::Volume(*v), t)?;
                    }
                    for r in &self.raizes {
                        hashes::enfileirar_verificacao(
                            tx,
                            FiltroVerificacao::Prefixo(r.as_os_str().as_bytes()),
                            t,
                        )?;
                    }
                    Ok((run_id, hashes::totais_pendentes(tx, TipoFila::Verificacao)?))
                })?;
        let motor = Motor {
            tipo: TipoFila::Verificacao,
            fase: "verificacao",
            run_id,
            config: self.config,
            controle: self.controle,
            progresso: self.progresso,
            gancho: None,
            gancho_pedaco: None,
            arquivos_total: total.0,
            bytes_total: total.1,
            reaproveitados: 0,
            erros: 0,
            amostras: VecDeque::new(),
            finalizado: false,
        };
        let r = motor.rodar(cat, inicio)?;
        let json = serde_json::json!({
            "verificados": r.feitos_ok, "divergentes": r.divergentes.len(),
            "alterados": r.alterados, "bytes_lidos": r.bytes_lidos, "erros": r.erros,
        })
        .to_string();
        let mut estado = EstadoScan::Cancelada;
        cat.armazem_mut()
            .transacao_imediata(|tx| -> Result<(), ErroScan> {
                if !r.cancelado {
                    estado = inventario::estado_final(tx, run_id)?;
                }
                inventario::salvar_contadores(tx, run_id, &json)?;
                inventario::definir_estado(tx, run_id, estado, None, agora())?;
                if !r.cancelado {
                    hashes::definir_fase(tx, run_id, "concluida")?;
                }
                Ok(())
            })?;
        let desfecho = Desfecho::de_estado(estado);
        Ok(ResultadoVerificacao {
            desfecho,
            execucao_id: run_id,
            verificados: r.feitos_ok,
            divergentes: r.divergentes.into_iter().map(ArquivoId).collect(),
            alterados: r.alterados,
            erros: r.erros,
            bytes_lidos: r.bytes_lidos,
            duracao: inicio.elapsed(),
        })
    }
}

// ------------------------------------------------------------------ leitor

/// O que um leitor devolve ao coordenador.
enum Saida {
    Lido {
        hash: [u8; 32],
        bytes: u64,
    },
    /// O arquivo mudou (desde o inventário ou durante a leitura): nada a gravar.
    Alterado {
        codigo: &'static str,
        motivo: String,
    },
    Falha {
        codigo: &'static str,
        motivo: String,
    },
    Abortado,
}

/// Limite global de bytes por segundo, compartilhado entre os leitores.
struct Limitador {
    bps: u64,
    estado: Mutex<(Instant, u64)>,
}

impl Limitador {
    fn consumir(&self, n: u64, abortar: &dyn Fn() -> bool) {
        let espera = {
            let mut g = self.estado.lock().unwrap_or_else(PoisonError::into_inner);
            g.1 += n;
            let alvo = Duration::from_secs_f64(g.1 as f64 / self.bps as f64);
            let decorrido = g.0.elapsed();
            if decorrido > alvo + Duration::from_secs(1) {
                // Ficou ocioso (pausa): não acumula crédito para uma rajada.
                *g = (Instant::now(), n);
                Duration::ZERO
            } else {
                alvo.saturating_sub(decorrido)
            }
        };
        let fim = Instant::now() + espera;
        while !abortar() {
            let falta = fim.saturating_duration_since(Instant::now());
            if falta.is_zero() {
                break;
            }
            std::thread::sleep(falta.min(Duration::from_millis(50)));
        }
    }
}

pub(crate) fn abrir_somente_leitura(caminho: &Path) -> std::io::Result<File> {
    if crate::protegidos::protegido(caminho) {
        // Abrir e fechar o Catálogo aberto soltaria as travas POSIX do SQLite (ver `protegidos`).
        return Err(std::io::Error::other(
            "arquivo do próprio Catálogo: o DAG não o lê enquanto o usa",
        ));
    }
    let base = (OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32;
    let tentativa = |extra: i32| {
        OpenOptions::new()
            .read(true)
            .custom_flags(base | extra)
            .open(caminho)
    };
    match tentativa(OFlags::NOATIME.bits() as i32) {
        Err(e) if e.kind() == ErrorKind::PermissionDenied => tentativa(0),
        outro => outro,
    }
}

fn ns(s: i64, n: i64) -> i64 {
    s * 1_000_000_000 + n
}

fn mtime_ns(m: &Metadata) -> i64 {
    ns(m.mtime(), m.mtime_nsec())
}

fn ctime_ns(m: &Metadata) -> i64 {
    ns(m.ctime(), m.ctime_nsec())
}

/// A metadata de disco bate com a evidência esperada (tamanho, mtime e inode)? O ctime **não**
/// conta: ele muda sem que o conteúdo mude, por exemplo quando um novo hard link (snapshot de
/// backup) eleva o `nlink` do arquivo. O Fast Scan trata tamanho + mtime iguais como "inalterado"
/// e não atualiza o ctime do Catálogo, então exigir ctime aqui rejeitaria para sempre esses
/// arquivos. Não há risco de gravar hash velho: a leitura é dos bytes reais e `estavel` compara a
/// metadata (ctime incluso) antes e depois dela. Na verificação, o ctime também é ignorado: um
/// byte corrompido com mtime restaurado é justamente o que se quer detectar.
fn bate(m: &Metadata, item: &ItemFila) -> bool {
    i64::try_from(m.len()).is_ok_and(|t| t == item.tamanho)
        && item.mtime_ns.is_none_or(|v| v == mtime_ns(m))
        && item
            .native_file_id
            .is_none_or(|v| i64::try_from(m.ino()).is_ok_and(|i| i == v))
}

fn estavel(a: &Metadata, b: &Metadata) -> bool {
    a.len() == b.len()
        && mtime_ns(a) == mtime_ns(b)
        && ctime_ns(a) == ctime_ns(b)
        && a.ino() == b.ino()
        && a.dev() == b.dev()
}

fn falha_io(e: &std::io::Error) -> Saida {
    let codigo = match e.kind() {
        ErrorKind::NotFound => "hash_ausente",
        ErrorKind::PermissionDenied => "hash_permissao",
        _ => "hash_io",
    };
    Saida::Falha {
        codigo,
        motivo: e.to_string(),
    }
}

/// O que um leitor está lendo agora (para o progresso e o batimento).
struct EmLeitura {
    fila_id: i64,
    caminho: String,
    total: u64,
}

/// Estado de uma thread leitora, lido pelo coordenador: bytes do arquivo atual sobem a cada
/// pedaço lido, sem esperar o arquivo terminar.
#[derive(Default)]
struct Vaga {
    atual: Mutex<Option<EmLeitura>>,
    lidos: AtomicU64,
}

impl Vaga {
    fn iniciar(&self, item: &ItemFila, caminho: &Path) {
        self.lidos.store(0, Ordering::Relaxed);
        *self.atual.lock().unwrap_or_else(PoisonError::into_inner) = Some(EmLeitura {
            fila_id: item.fila_id,
            caminho: caminho.to_string_lossy().into_owned(),
            total: u64::try_from(item.tamanho).unwrap_or(0),
        });
    }

    fn limpar(&self) {
        *self.atual.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// `(fila_id, leitura)` se há arquivo de pelo menos `minimo` bytes em leitura.
    fn ver(&self, minimo: u64) -> Option<(i64, LeituraEmCurso)> {
        let g = self.atual.lock().unwrap_or_else(PoisonError::into_inner);
        let e = g.as_ref().filter(|e| e.total >= minimo)?;
        Some((
            e.fila_id,
            LeituraEmCurso {
                caminho: e.caminho.clone(),
                bytes_lidos: self.lidos.load(Ordering::Relaxed).min(e.total),
                bytes_total: e.total,
            },
        ))
    }
}

struct Leitor<'a> {
    abortar: &'a (dyn Fn() -> bool + Sync),
    limitador: Option<&'a Limitador>,
    gancho: Option<&'a Gancho>,
    gancho_pedaco: Option<&'a GanchoPedaco>,
    bytes_lidos: &'a AtomicU64,
    bytes_disco: &'a AtomicU64,
    vaga: &'a Vaga,
}

impl Leitor<'_> {
    fn ler(&self, item: &ItemFila, buf: &mut [u8]) -> Saida {
        let saida = self.ler_arquivo(item, buf);
        self.vaga.limpar();
        saida
    }

    fn ler_arquivo(&self, item: &ItemFila, buf: &mut [u8]) -> Saida {
        if (self.abortar)() {
            return Saida::Abortado;
        }
        let caminho = Path::new(OsStr::from_bytes(&item.path_raw));
        let mut f = match abrir_somente_leitura(caminho) {
            Ok(f) => f,
            Err(e) => return falha_io(&e),
        };
        let antes = match f.metadata() {
            Ok(m) => m,
            Err(e) => return falha_io(&e),
        };
        if !antes.is_file() {
            return Saida::Falha {
                codigo: "hash_nao_regular",
                motivo: "deixou de ser arquivo regular".into(),
            };
        }
        if !bate(&antes, item) {
            return Saida::Alterado {
                codigo: "hash_alterado_desde_inventario",
                motivo: "tamanho, data ou inode diferem do inventário; refaça a varredura".into(),
            };
        }
        let _ = rustix::fs::fadvise(&f, 0, None, Advice::Sequential);
        self.vaga.iniciar(item, caminho);
        let mut hasher = blake3::Hasher::new();
        let mut lidos: u64 = 0;
        loop {
            if (self.abortar)() {
                return Saida::Abortado;
            }
            let n = match f.read(buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return falha_io(&e),
            };
            hasher.update(&buf[..n]);
            lidos += n as u64;
            self.bytes_lidos.fetch_add(n as u64, Ordering::Relaxed);
            self.bytes_disco.fetch_add(n as u64, Ordering::Relaxed);
            self.vaga.lidos.store(lidos, Ordering::Relaxed);
            if let Some(g) = self.gancho_pedaco {
                g(caminho, lidos);
            }
            if let Some(l) = self.limitador {
                l.consumir(n as u64, self.abortar);
            }
        }
        if let Some(g) = self.gancho {
            g(caminho);
        }
        let depois_fd = match f.metadata() {
            Ok(m) => m,
            Err(e) => return falha_io(&e),
        };
        let depois_caminho = std::fs::symlink_metadata(caminho);
        let mudou = !estavel(&antes, &depois_fd)
            || lidos != antes.len()
            || depois_caminho.is_err()
            || depois_caminho.is_ok_and(|m| !estavel(&antes, &m));
        if mudou {
            return Saida::Alterado {
                codigo: "hash_alterado_durante_leitura",
                motivo: "alterado durante leitura; hash não gravado".into(),
            };
        }
        Saida::Lido {
            hash: *hasher.finalize().as_bytes(),
            bytes: lidos,
        }
    }
}

// ------------------------------------------------------------------ coordenador

struct Motor {
    tipo: TipoFila,
    fase: &'static str,
    run_id: i64,
    config: ConfigHash,
    controle: ControleScan,
    progresso: Option<CallbackProgresso>,
    gancho: Option<Gancho>,
    gancho_pedaco: Option<GanchoPedaco>,
    arquivos_total: u64,
    bytes_total: u64,
    reaproveitados: u64,
    /// Erros até agora (para o progresso).
    erros: u64,
    /// Amostras recentes para as vazões de janela móvel.
    amostras: VecDeque<Amostra>,
    /// O quadro que `emitir` monta é o último da etapa.
    finalizado: bool,
}

/// Controle do batimento: quando foi o último e o que ele gravou (por item da fila).
struct Batimento {
    ultimo: Instant,
    gravados: HashMap<i64, u64>,
}

impl Batimento {
    fn novo() -> Self {
        Self {
            ultimo: Instant::now(),
            gravados: HashMap::new(),
        }
    }
}

/// Largura da janela móvel das vazões.
const JANELA_VAZAO: Duration = Duration::from_secs(30);

/// Um instante da contagem acumulada, para medir a vazão recente.
struct Amostra {
    t: Instant,
    bytes: u64,
    feitos: u64,
    por_disco: Vec<u64>,
}

/// Vazões da janela móvel.
struct Vazao {
    bytes_por_seg: f64,
    arquivos_por_seg: f64,
    por_disco: Vec<f64>,
    janela_ms: u64,
}

impl Motor {
    /// Registra a amostra de agora e calcula as vazões desde a mais antiga ainda na janela.
    fn medir(&mut self, bytes: u64, feitos: u64, por_disco: Vec<u64>) -> Vazao {
        let t = Instant::now();
        while self
            .amostras
            .front()
            .is_some_and(|a| t.duration_since(a.t) > JANELA_VAZAO)
        {
            self.amostras.pop_front();
        }
        let v = match self.amostras.front() {
            Some(a) => {
                let seg = t.duration_since(a.t).as_secs_f64();
                if seg > 0.0 {
                    Vazao {
                        bytes_por_seg: bytes.saturating_sub(a.bytes) as f64 / seg,
                        arquivos_por_seg: feitos.saturating_sub(a.feitos) as f64 / seg,
                        por_disco: por_disco
                            .iter()
                            .zip(&a.por_disco)
                            .map(|(n, antes)| n.saturating_sub(*antes) as f64 / seg)
                            .collect(),
                        janela_ms: u64::try_from(t.duration_since(a.t).as_millis())
                            .unwrap_or(u64::MAX),
                    }
                } else {
                    Vazao::zero(por_disco.len())
                }
            }
            None => Vazao::zero(por_disco.len()),
        };
        self.amostras.push_back(Amostra {
            t,
            bytes,
            feitos,
            por_disco,
        });
        v
    }
}

impl Vazao {
    fn zero(discos: usize) -> Self {
        Self {
            bytes_por_seg: 0.0,
            arquivos_por_seg: 0.0,
            por_disco: vec![0.0; discos],
            janela_ms: 0,
        }
    }
}

#[derive(Default)]
struct Contagem {
    feitos_ok: u64,
    erros: u64,
    alterados: u64,
    bytes_lidos: u64,
    cancelado: bool,
    divergentes: Vec<i64>,
}

/// Um Dispositivo Físico com trabalho: seus volumes, canal e contadores.
struct Disco {
    nome: String,
    volumes: Vec<i64>,
    arquivos_total: u64,
    bytes_total: u64,
    feitos: u64,
    em_voo: usize,
    esgotado: bool,
    iniciado: Option<Instant>,
    encerrado: bool,
}

/// Agrupa os volumes pendentes por Dispositivo Físico. Volumes sem dispositivo conhecido ficam
/// cada um no seu grupo. Os grupos com mais bytes começam primeiro.
fn agrupar_por_disco(volumes: Vec<hashes::VolumePendente>) -> Vec<Disco> {
    let mut grupos: Vec<(Option<i64>, Disco)> = Vec::new();
    for v in volumes {
        let pos = v
            .dispositivo_id
            .and_then(|d| grupos.iter().position(|(g, _)| *g == Some(d)));
        match pos {
            Some(i) => {
                let g = &mut grupos[i].1;
                g.volumes.push(v.volume_id);
                g.arquivos_total += v.arquivos;
                g.bytes_total += v.bytes;
            }
            None => grupos.push((
                v.dispositivo_id,
                Disco {
                    nome: v.nome_disco,
                    volumes: vec![v.volume_id],
                    arquivos_total: v.arquivos,
                    bytes_total: v.bytes,
                    feitos: 0,
                    em_voo: 0,
                    esgotado: false,
                    iniciado: None,
                    encerrado: false,
                },
            )),
        }
    }
    let mut discos: Vec<Disco> = grupos.into_iter().map(|(_, d)| d).collect();
    discos.sort_by_key(|d| std::cmp::Reverse(d.bytes_total));
    discos
}

/// Quanto o coordenador espera para juntar resultados antes de gravar.
const JANELA_LOTE: Duration = Duration::from_millis(40);
/// Máximo de resultados por transação de gravação.
const LOTE_MAX: usize = 512;

type SaidaItem = (usize, ItemFila, Saida);

impl Motor {
    fn rodar(mut self, cat: &mut Catalogo, inicio: Instant) -> Result<Contagem, ErroScan> {
        let por_disco = self.config.threads_por_disco.max(1);
        // Itens em voo por disco: o bastante para o leitor nunca esperar o coordenador, e lotes de
        // reserva grandes para que a consulta ao Catálogo não seja feita a cada poucos arquivos.
        let alvo = if self.config.reserva_por_disco > 0 {
            self.config.reserva_por_disco
        } else {
            (por_disco * 32).max(64)
        };
        let buffer = self.config.tamanho_buffer.max(4096);
        let parar = AtomicBool::new(false);
        let bytes_lidos = AtomicU64::new(0);
        let limitador = self
            .config
            .limite_bytes_por_seg
            .filter(|b| *b > 0)
            .map(|bps| Limitador {
                bps,
                estado: Mutex::new((Instant::now(), 0)),
            });
        let controle = self.controle.clone();
        let parar_ref = &parar;
        let abortar = move || controle.cancelado() || parar_ref.load(Ordering::Relaxed);
        let mut discos = agrupar_por_disco(hashes::volumes_pendentes(
            cat.armazem().conexao(),
            self.tipo,
        )?);
        let mut txs: Vec<Option<mpsc::SyncSender<ItemFila>>> = Vec::new();
        let mut rxs: Vec<Mutex<mpsc::Receiver<ItemFila>>> = Vec::new();
        for _ in &discos {
            let (tx, rx) = mpsc::sync_channel::<ItemFila>(alvo);
            txs.push(Some(tx));
            rxs.push(Mutex::new(rx));
        }
        let bytes_disco: Vec<AtomicU64> = discos.iter().map(|_| AtomicU64::new(0)).collect();
        let vagas: Vec<Vec<Vaga>> = discos
            .iter()
            .map(|_| (0..por_disco).map(|_| Vaga::default()).collect())
            .collect();
        let mut batimento = Batimento::novo();
        let (tx_saida, rx_saida) = mpsc::channel::<SaidaItem>();
        let gancho = self.gancho.take();
        let gancho_pedaco = self.gancho_pedaco.take();
        let mut conta = Contagem::default();
        let mut feitos_linhas: u64 = self.reaproveitados;
        let mut ultimo = Instant::now()
            .checked_sub(self.config.intervalo_de_progresso)
            .unwrap_or_else(Instant::now);
        // Totais definitivos já (antes de o primeiro arquivo terminar).
        self.emitir(
            &discos,
            &bytes_disco,
            &vagas,
            feitos_linhas,
            &bytes_lidos,
            inicio,
            &mut ultimo,
            true,
        );

        let resultado: Result<(), ErroScan> = std::thread::scope(|s| {
            let mut ativos: usize = 0;
            let mut encerrados: usize = 0;
            let total_discos = discos.len();
            let mut em_voo_total: usize = 0;
            let r: Result<(), ErroScan> = 'principal: loop {
                let cancelado = self.controle.cancelado();
                let pausado = self.controle.estado() == EstadoControle::Pausado;
                if !cancelado && !pausado {
                    // Liga os próximos discos (até o limite de discos simultâneos, relido a cada
                    // volta: mudar o limite vale para o próximo disco a ligar).
                    let max_ativos = self
                        .config
                        .max_discos_vivo
                        .as_ref()
                        .map_or(self.config.max_discos, crate::config::LimiteVivo::ler)
                        .max(1);
                    for g in 0..total_discos {
                        if ativos >= max_ativos {
                            break;
                        }
                        if discos[g].iniciado.is_some() || discos[g].encerrado {
                            continue;
                        }
                        discos[g].iniciado = Some(Instant::now());
                        ativos += 1;
                        for vaga in &vagas[g] {
                            let tx = tx_saida.clone();
                            let rx = &rxs[g];
                            let leitor = Leitor {
                                abortar: &abortar,
                                limitador: limitador.as_ref(),
                                gancho: gancho.as_ref(),
                                gancho_pedaco: gancho_pedaco.as_ref(),
                                bytes_lidos: &bytes_lidos,
                                bytes_disco: &bytes_disco[g],
                                vaga,
                            };
                            s.spawn(move || {
                                let mut buf = vec![0u8; buffer];
                                loop {
                                    let item =
                                        rx.lock().unwrap_or_else(PoisonError::into_inner).recv();
                                    let Ok(item) = item else { break };
                                    let saida = leitor.ler(&item, &mut buf);
                                    if tx.send((g, item, saida)).is_err() {
                                        break;
                                    }
                                }
                            });
                        }
                    }
                    // Abastece cada disco ativo com reservas só dos seus volumes.
                    for g in 0..total_discos {
                        let d = &mut discos[g];
                        if d.iniciado.is_none() || d.encerrado || d.esgotado || d.em_voo >= alvo / 2
                        {
                            continue;
                        }
                        let t = agora();
                        let falta = alvo - d.em_voo;
                        let vols = d.volumes.clone();
                        let lote = cat.armazem_mut().transacao_imediata(
                            |tx| -> Result<Vec<ItemFila>, ErroScan> {
                                Ok(hashes::reservar_volumes(tx, self.tipo, &vols, falta, t)?)
                            },
                        );
                        match lote {
                            Ok(lote) => {
                                if lote.len() < falta {
                                    d.esgotado = true;
                                }
                                for item in lote {
                                    d.em_voo += 1;
                                    em_voo_total += 1;
                                    let Some(tx) = txs[g].as_ref() else { break };
                                    if tx.send(item).is_err() {
                                        break;
                                    }
                                }
                            }
                            Err(e) => break 'principal Err(e),
                        }
                    }
                }
                // Disco sem trabalho e sem nada em voo: encerra os leitores dele.
                for g in 0..total_discos {
                    let d = &mut discos[g];
                    if d.iniciado.is_some() && !d.encerrado && d.esgotado && d.em_voo == 0 {
                        d.encerrado = true;
                        txs[g] = None;
                        ativos -= 1;
                        encerrados += 1;
                    }
                }
                if em_voo_total == 0 {
                    if cancelado || encerrados == total_discos {
                        break Ok(());
                    }
                    if pausado {
                        self.emitir(
                            &discos,
                            &bytes_disco,
                            &vagas,
                            feitos_linhas,
                            &bytes_lidos,
                            inicio,
                            &mut ultimo,
                            true,
                        );
                        std::thread::sleep(Duration::from_millis(25));
                        continue;
                    }
                }
                match rx_saida.recv_timeout(Duration::from_millis(100)) {
                    Ok(primeiro) => {
                        let mut lote = vec![primeiro];
                        // Junta resultados por até JANELA_LOTE (ou LOTE_MAX itens) para gravar
                        // numa só transação, em vez de uma por arquivo.
                        let limite = Instant::now() + JANELA_LOTE;
                        while lote.len() < LOTE_MAX && lote.len() < em_voo_total {
                            let restante = limite.saturating_duration_since(Instant::now());
                            let m = if restante.is_zero() {
                                rx_saida.try_recv().ok()
                            } else {
                                rx_saida.recv_timeout(restante).ok()
                            };
                            let Some(m) = m else { break };
                            lote.push(m);
                        }
                        em_voo_total -= lote.len();
                        match self.gravar_lote(cat, &mut discos, lote) {
                            Ok(d) => {
                                feitos_linhas += d.linhas;
                                conta.feitos_ok += d.ok;
                                conta.erros += d.erros;
                                self.erros = conta.erros;
                                conta.alterados += d.alterados;
                                conta.divergentes.extend(d.divergentes);
                            }
                            Err(e) => break Err(e),
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break Ok(()),
                }
                self.bater(cat, &vagas, &mut batimento);
                self.emitir(
                    &discos,
                    &bytes_disco,
                    &vagas,
                    feitos_linhas,
                    &bytes_lidos,
                    inicio,
                    &mut ultimo,
                    false,
                );
            };
            if r.is_err() {
                parar.store(true, Ordering::Relaxed);
            }
            drop(tx_saida);
            txs.clear();
            // Recolhe o que ainda estava em voo: abortados voltam à fila; concluídos a tempo
            // (leitura inteira já feita) são gravados.
            let mut resto = Vec::new();
            while em_voo_total > 0 {
                match rx_saida.recv() {
                    Ok(m) => {
                        resto.push(m);
                        em_voo_total -= 1;
                    }
                    Err(_) => break,
                }
            }
            if !resto.is_empty()
                && let Ok(d) = self.gravar_lote(cat, &mut discos, resto)
            {
                feitos_linhas += d.linhas;
                conta.feitos_ok += d.ok;
                conta.erros += d.erros;
                conta.alterados += d.alterados;
                conta.divergentes.extend(d.divergentes);
            }
            r
        });
        resultado?;
        conta.bytes_lidos = bytes_lidos.load(Ordering::Relaxed);
        let t = agora();
        let restantes =
            cat.armazem_mut()
                .transacao_imediata(|tx| -> Result<(u64, u64), ErroScan> {
                    hashes::liberar_reservas(tx, self.tipo, t)?;
                    Ok(hashes::totais_pendentes(tx, self.tipo)?)
                })?;
        conta.cancelado = self.controle.cancelado() && restantes.0 > 0;
        // Quadro final: a etapa acabou, então nada fica "pendente" (um hard link com vários
        // caminhos, por exemplo, é uma leitura só e não conta cada caminho como feito) e o
        // disco que encerrou aparece concluído. Marcado `finalizado` para o limitador de
        // cadência do agente nunca descartá-lo (o painel ficaria com o último quadro parcial).
        self.finalizado = true;
        if !conta.cancelado {
            feitos_linhas = feitos_linhas.max(self.arquivos_total);
            for d in &mut discos {
                if d.encerrado {
                    d.feitos = d.feitos.max(d.arquivos_total);
                }
            }
        }
        self.emitir(
            &discos,
            &bytes_disco,
            &vagas,
            feitos_linhas,
            &bytes_lidos,
            inicio,
            &mut ultimo,
            true,
        );
        Ok(conta)
    }

    /// Batimento: grava no Catálogo os bytes já lidos dos arquivos grandes em leitura, para quem
    /// observa de outro processo. No máximo a cada `intervalo_batimento`, uma só transação para
    /// todos, e só o que avançou desde o último batimento; erro de gravação não derruba a etapa
    /// (o batimento é informativo).
    fn bater(&self, cat: &mut Catalogo, vagas: &[Vec<Vaga>], b: &mut Batimento) {
        if b.ultimo.elapsed() < self.config.intervalo_batimento {
            return;
        }
        b.ultimo = Instant::now();
        let mut avancou: Vec<(i64, u64)> = Vec::new();
        let mut ativos: HashMap<i64, u64> = HashMap::new();
        for v in vagas.iter().flatten() {
            if let Some((id, l)) = v.ver(self.config.limiar_arquivo_grande) {
                ativos.insert(id, l.bytes_lidos);
                if l.bytes_lidos > 0 && b.gravados.get(&id) != Some(&l.bytes_lidos) {
                    avancou.push((id, l.bytes_lidos));
                }
            }
        }
        b.gravados = ativos;
        if avancou.is_empty() {
            return;
        }
        let t = agora();
        if cat
            .armazem_mut()
            .transacao_imediata(|tx| -> Result<(), ErroScan> {
                hashes::registrar_batimento(tx, &avancou, t)?;
                Ok(())
            })
            .is_err()
        {
            // Tenta de novo no próximo intervalo.
            b.gravados.clear();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emitir(
        &mut self,
        discos: &[Disco],
        bytes_disco: &[AtomicU64],
        vagas: &[Vec<Vaga>],
        feitos: u64,
        bytes: &AtomicU64,
        inicio: Instant,
        ultimo: &mut Instant,
        forcar: bool,
    ) {
        if self.progresso.is_none() {
            return;
        }
        if !forcar && ultimo.elapsed() < self.config.intervalo_de_progresso {
            return;
        }
        *ultimo = Instant::now();
        let lidos = bytes.load(Ordering::Relaxed);
        let por_disco_bytes: Vec<u64> = bytes_disco
            .iter()
            .map(|b| b.load(Ordering::Relaxed))
            .collect();
        let v = self.medir(lidos, feitos, por_disco_bytes.clone());
        let por_disco = discos
            .iter()
            .zip(por_disco_bytes)
            .zip(&v.por_disco)
            .enumerate()
            .map(|(i, ((d, lidos_d), bps))| ProgressoDisco {
                disco: d.nome.clone(),
                volumes: d.volumes.clone(),
                arquivos_feitos: d.feitos,
                arquivos_total: d.arquivos_total,
                bytes_lidos: lidos_d,
                bytes_total: d.bytes_total,
                bytes_por_seg: *bps,
                ativo: d.iniciado.is_some() && !d.encerrado,
                concluido: d.encerrado,
                threads: u32::try_from(self.config.threads_por_disco.max(1)).unwrap_or(u32::MAX),
                lendo: vagas[i]
                    .iter()
                    .filter_map(|v| v.ver(self.config.limiar_arquivo_grande).map(|(_, l)| l))
                    .collect(),
                leitores_ativos: if d.iniciado.is_some() && !d.encerrado {
                    u32::try_from(d.em_voo.min(self.config.threads_por_disco.max(1)))
                        .unwrap_or(u32::MAX)
                } else {
                    0
                },
            })
            .collect();
        let Some(cb) = self.progresso.as_mut() else {
            return;
        };
        cb(&ProgressoHash {
            arquivos_feitos: feitos,
            arquivos_total: self.arquivos_total,
            bytes_lidos: lidos,
            bytes_total: self.bytes_total,
            bytes_por_seg: v.bytes_por_seg,
            reaproveitados: self.reaproveitados,
            discos: por_disco,
            execucao: self.run_id,
            threads_por_disco: u32::try_from(self.config.threads_por_disco.max(1))
                .unwrap_or(u32::MAX),
            max_discos: u32::try_from(self.config.max_discos.max(1)).unwrap_or(u32::MAX),
            erros: self.erros,
            arquivos_por_seg: v.arquivos_por_seg,
            janela_ms: v.janela_ms,
            decorrido_ms: u64::try_from(inicio.elapsed().as_millis()).unwrap_or(u64::MAX),
            preparando: false,
            finalizado: self.finalizado,
        });
    }

    /// Grava um lote de resultados numa transação curta.
    fn gravar_lote(
        &self,
        cat: &mut Catalogo,
        discos: &mut [Disco],
        lote: Vec<SaidaItem>,
    ) -> Result<Delta, ErroScan> {
        let t = agora();
        let run_id = self.run_id;
        let tipo = self.tipo;
        let fase = self.fase;
        cat.armazem_mut()
            .transacao_imediata(|tx| -> Result<Delta, ErroScan> {
                let mut d = Delta::default();
                for (_, item, saida) in &lote {
                    match saida {
                        Saida::Lido { hash, bytes } if tipo == TipoFila::Hash => {
                            let n = hashes::gravar_hash(tx, item, hash, *bytes, t)?;
                            d.ok += n;
                            d.linhas += n;
                        }
                        Saida::Lido { hash, bytes } => {
                            let guardado = item.hash_guardado.as_deref().unwrap_or_default();
                            let divergente = guardado != hash.as_slice();
                            let marcados =
                                hashes::registrar_verificacao(tx, item, divergente, *bytes, t)?;
                            d.ok += marcados.len() as u64;
                            d.linhas += marcados.len() as u64;
                            if divergente {
                                d.divergentes.extend(&marcados);
                                registrar(
                                    tx,
                                    run_id,
                                    item,
                                    fase,
                                    "verificacao_divergente",
                                    "conteúdo difere do hash guardado",
                                    Severidade::Erro,
                                    t,
                                )?;
                            }
                        }
                        Saida::Alterado { codigo, motivo } => {
                            hashes::marcar_erro(tx, item.fila_id, motivo, t)?;
                            if tipo == TipoFila::Hash {
                                registrar(
                                    tx,
                                    run_id,
                                    item,
                                    fase,
                                    codigo,
                                    motivo,
                                    Severidade::Aviso,
                                    t,
                                )?;
                                d.erros += 1;
                            } else {
                                registrar(
                                    tx,
                                    run_id,
                                    item,
                                    fase,
                                    codigo,
                                    motivo,
                                    Severidade::Info,
                                    t,
                                )?;
                                d.alterados += 1;
                            }
                            d.linhas += 1;
                        }
                        Saida::Falha { codigo, motivo } => {
                            hashes::marcar_erro(tx, item.fila_id, motivo, t)?;
                            registrar(
                                tx,
                                run_id,
                                item,
                                fase,
                                codigo,
                                motivo,
                                Severidade::Aviso,
                                t,
                            )?;
                            d.erros += 1;
                            d.linhas += 1;
                        }
                        Saida::Abortado => hashes::devolver_item(tx, item.fila_id, t)?,
                    }
                }
                Ok(d)
            })
            .inspect(|_| {
                for (g, _, saida) in &lote {
                    discos[*g].em_voo -= 1;
                    if !matches!(saida, Saida::Abortado) {
                        discos[*g].feitos += 1;
                    }
                }
            })
    }
}

#[derive(Default)]
struct Delta {
    linhas: u64,
    ok: u64,
    erros: u64,
    alterados: u64,
    divergentes: Vec<i64>,
}

#[allow(clippy::too_many_arguments)]
fn registrar(
    conn: &rusqlite::Connection,
    run_id: i64,
    item: &ItemFila,
    fase: &str,
    codigo: &str,
    motivo: &str,
    severidade: Severidade,
    t: i64,
) -> Result<(), ErroScan> {
    inventario::registrar_problema(
        conn,
        &NovoProblema {
            run_id,
            pasta_id: item.pasta_id,
            path_raw: Some(&item.path_raw),
            fase,
            codigo,
            motivo: Some(motivo),
            severidade,
            observado_em: t,
        },
    )?;
    Ok(())
}

#[cfg(test)]
mod testes {
    use super::*;

    fn item_de(m: &Metadata) -> ItemFila {
        ItemFila {
            fila_id: 1,
            file_id: 1,
            pasta_id: None,
            volume_id: 1,
            path_raw: Vec::new(),
            tamanho: i64::try_from(m.len()).unwrap(),
            mtime_ns: Some(mtime_ns(m)),
            ctime_ns: Some(ctime_ns(m)),
            native_file_id: Some(i64::try_from(m.ino()).unwrap()),
            hash_guardado: None,
        }
    }

    fn metadata_de_arquivo() -> Metadata {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a");
        std::fs::write(&p, b"conteudo").unwrap();
        std::fs::metadata(&p).unwrap()
    }

    #[test]
    fn so_o_ctime_diferente_e_aceito() {
        let m = metadata_de_arquivo();
        let mut item = item_de(&m);
        assert!(bate(&m, &item));
        // Hard link novo (snapshot de backup) muda o ctime sem mexer em tamanho, mtime e inode.
        item.ctime_ns = Some(ctime_ns(&m) - 5_000_000_000);
        assert!(bate(&m, &item));
    }

    #[test]
    fn mtime_tamanho_ou_inode_diferentes_continuam_rejeitados() {
        let m = metadata_de_arquivo();
        let ok = item_de(&m);
        let mut item = ok.clone();
        item.mtime_ns = Some(mtime_ns(&m) + 1);
        assert!(!bate(&m, &item));
        let mut item = ok.clone();
        item.tamanho += 1;
        assert!(!bate(&m, &item));
        let mut item = ok;
        item.native_file_id = item.native_file_id.map(|i| i + 1);
        assert!(!bate(&m, &item));
    }
}
