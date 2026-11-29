//! Recuperação ao abrir (ADR 0003): Execução Interrompida, retomada automática, passadas de
//! verificação e Ponto de Confiança.
//!
//! Roda uma vez, na thread do escritor, quando o agente em segundo plano ou a GUI (com a trava de
//! escritor) abre o Catálogo. Ter a trava prova que nenhum outro processo está escrevendo: o que
//! o Catálogo ainda mostra como "em andamento" foi deixado por um processo morto.
//!
//! Ordem, sempre em série (nunca duas varreduras da mesma Raiz ao mesmo tempo):
//! 1. detecta as Execuções Interrompidas e, se houve queda, tira todas as Raízes do Ponto de
//!    Confiança;
//! 2. retoma, uma a uma, de onde pararam (checkpoint do inventário ou fila de hash);
//! 3. passadas de Fast Scan (o "Full Scan sem hash": revisita tudo, compara metadados e só
//!    hasheia o que é novo ou mudou) nas Raízes retomadas e nas que a política manda verificar,
//!    até uma passada sem mudança alguma (teto de passadas);
//! 4. com o monitor ligado, Raiz que convergiu entra no Ponto de Confiança.

use std::collections::HashSet;
use std::fmt;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::path::PathBuf;
use std::str::FromStr;

use dag_core::{ExecucaoId, OpcoesHash, PassoAbertura, Resposta, TipoPasso};
use dag_store::inventario::{self, ExecucaoInterrompida};
use dag_store::{Catalogo, confianca, configuracao, reconciliacao};

use crate::agente::{Agente, agora};
use crate::erro::ErroAgente;

/// Chave (em `configuracoes`) que o agente grava, depois de parar todo o trabalho, quando vai se
/// reexecutar no lugar (troca de binário ou "Reiniciar agente"). Valor: segundos Unix. Quem abre
/// consome a chave logo no início; sem ela (queda, SIGKILL, falta de energia, pânico) vale a
/// inferência de sempre sobre o estado deixado no Catálogo.
const CHAVE_REINICIO: &str = "agente.reinicio_planejado";
/// Chave com a Abertura em curso (passada, teto e Raízes), gravada a cada passada e apagada quando
/// a rotina termina por qualquer motivo que não seja o encerramento do programa.
const CHAVE_PASSADAS: &str = "abertura.passadas";
/// Idade máxima do registro de reinício planejado: o `exec` e a abertura levam segundos; um
/// registro velho não vale (nunca deve esconder uma queda posterior).
const VALIDADE_REINICIO_S: i64 = 600;

/// Registra no Catálogo que o agente parou de forma limpa para se reexecutar no lugar. Chamado
/// depois que todo o trabalho parou (`controle.encerrar()`, fila de retomada e escritas
/// gravadas) e antes do `exec`.
///
/// # Errors
/// Falha ao abrir ou gravar o Catálogo.
pub fn registrar_reinicio_planejado(catalogo: &Path) -> Result<(), ErroAgente> {
    let cat = Catalogo::abrir(catalogo)?;
    let c = cat.armazem().conexao();
    configuracao::gravar(c, CHAVE_REINICIO, &agora().to_string())?;
    // Consolida o WAL: o agente novo abre um arquivo principal já em dia.
    let _ = c.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)");
    Ok(())
}

/// A Abertura que um reinício planejado interrompeu: o agente novo a continua nesta passada.
#[derive(Debug, Clone, PartialEq, Eq)]
struct AberturaGravada {
    passada: u32,
    raizes: Vec<String>,
}

impl AberturaGravada {
    fn ler(conn: &rusqlite::Connection) -> Option<Self> {
        let v: serde_json::Value =
            serde_json::from_str(&configuracao::ler(conn, CHAVE_PASSADAS).ok()??).ok()?;
        Some(Self {
            passada: u32::try_from(v.get("passada")?.as_u64()?).ok()?.max(1),
            raizes: v
                .get("raizes")?
                .as_array()?
                .iter()
                .filter_map(|r| r.as_str().map(str::to_string))
                .collect(),
        })
    }

    fn gravar(conn: &rusqlite::Connection, passada: u32, teto: u32, raizes: &[String]) {
        let v = serde_json::json!({ "passada": passada, "teto": teto, "raizes": raizes });
        let _ = configuracao::gravar(conn, CHAVE_PASSADAS, &v.to_string());
    }
}

/// Quando verificar as Raízes na abertura.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum VerificarAoAbrir {
    /// Toda Raiz disponível, sempre (padrão): fechar o programa não garante que nada mudou.
    #[default]
    Sempre,
    /// Só as Raízes fora do Ponto de Confiança.
    NaoConfiaveis,
    /// Nenhuma (as Raízes retomadas ainda recebem as passadas de alcance).
    Nunca,
}

impl FromStr for VerificarAoAbrir {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "sempre" => Ok(Self::Sempre),
            "nao-confiaveis" | "nao_confiaveis" | "não-confiáveis" => Ok(Self::NaoConfiaveis),
            "nunca" => Ok(Self::Nunca),
            outro => Err(format!(
                "valor inválido `{outro}`; use `sempre`, `nao-confiaveis` ou `nunca`"
            )),
        }
    }
}

impl fmt::Display for VerificarAoAbrir {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Sempre => "sempre",
            Self::NaoConfiaveis => "nao-confiaveis",
            Self::Nunca => "nunca",
        })
    }
}

/// Política de abertura.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoliticaAbertura {
    /// Retoma sozinha as Execuções Interrompidas (padrão: sim).
    pub retomar_automaticamente: bool,
    /// Quando verificar as Raízes (padrão: sempre).
    pub verificar: VerificarAoAbrir,
    /// Teto de passadas de verificação por abertura (padrão 3).
    pub max_passadas: u32,
    /// Há um monitor que vai manter as Raízes em dia depois desta rotina? Só então uma passada
    /// sem mudanças marca o Ponto de Confiança.
    pub monitor_ativo: bool,
}

impl PoliticaAbertura {
    /// Nada ao abrir (testes e quem não quer a recuperação).
    #[must_use]
    pub fn desligada() -> Self {
        Self {
            retomar_automaticamente: false,
            verificar: VerificarAoAbrir::Nunca,
            max_passadas: 1,
            monitor_ativo: false,
        }
    }
}

impl Default for PoliticaAbertura {
    fn default() -> Self {
        Self {
            retomar_automaticamente: true,
            verificar: VerificarAoAbrir::Sempre,
            max_passadas: 3,
            monitor_ativo: false,
        }
    }
}

/// Uma passada de verificação.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassadaAbertura {
    pub execucao: i64,
    /// Entradas novas, alteradas, renomeadas ou ausentes encontradas.
    pub mudancas: u64,
    /// Arquivos que tiveram o conteúdo lido nesta passada (só os novos ou alterados).
    pub hasheados: u64,
}

/// O que a rotina de abertura fez.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelatorioAbertura {
    /// O processo anterior morreu sem encerrar (execução em andamento ou monitor sem `parado`).
    pub encerramento_nao_limpo: bool,
    /// O processo anterior parou de propósito para se reexecutar no lugar (troca de binário ou
    /// "Reiniciar agente"): conta como encerramento limpo e não dispara verificação nova.
    pub reinicio_planejado: bool,
    /// A Abertura que o reinício interrompeu continua desta passada (1 = não havia nenhuma).
    pub passada_retomada: u32,
    /// Execuções detectadas como interrompidas.
    pub interrompidas: Vec<i64>,
    /// As que foram retomadas até o fim.
    pub retomadas: Vec<i64>,
    /// Interrompidas que ficaram para o usuário (retomada automática desligada).
    pub nao_retomadas: Vec<i64>,
    pub raizes_verificadas: Vec<String>,
    pub passadas: Vec<PassadaAbertura>,
    /// Raízes que entraram no Ponto de Confiança.
    pub raizes_confiaveis: Vec<String>,
    /// Raízes verificadas que não chegaram a uma passada sem mudanças (teto) ou com erro.
    pub raizes_sem_confianca: Vec<String>,
    /// A rotina foi interrompida (cancelamento ou encerramento); o que sobrou continua retomável.
    pub cancelada: bool,
    pub avisos: Vec<String>,
    /// Os Grupos de Duplicados estavam desatualizados e foram reconstruídos pela abertura.
    pub duplicados_reconstruidos: bool,
}

impl RelatorioAbertura {
    /// Algo aconteceu que o usuário deve ver?
    #[must_use]
    pub fn relevante(&self) -> bool {
        self.encerramento_nao_limpo
            || !self.interrompidas.is_empty()
            || !self.passadas.is_empty()
            || self.duplicados_reconstruidos
            || !self.avisos.is_empty()
    }
}

impl fmt::Display for RelatorioAbertura {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "abertura: {} interrompida(s), {} retomada(s), {} passada(s) de verificação, {} raiz(es) no Ponto de Confiança",
            self.interrompidas.len(),
            self.retomadas.len(),
            self.passadas.len(),
            self.raizes_confiaveis.len()
        )?;
        if !self.raizes_sem_confianca.is_empty() {
            write!(f, ", {} sem confiança", self.raizes_sem_confianca.len())?;
        }
        if self.cancelada {
            f.write_str(" (interrompida)")?;
        }
        Ok(())
    }
}

impl Agente {
    /// Recuperação ao abrir (ver o módulo). Só o escritor.
    ///
    /// Falhas de uma varredura individual viram avisos no relatório; só falhas do próprio
    /// Catálogo são erro.
    ///
    /// # Errors
    /// [`ErroAgente::Invalido`] se esta instância não é a escritora; falhas do Catálogo.
    pub fn recuperar_ao_abrir(
        &mut self,
        politica: &PoliticaAbertura,
    ) -> Result<RelatorioAbertura, ErroAgente> {
        let mut rel = self.recuperar_etapas(politica)?;
        // Jobs bibliográficos órfãos voltam à fila em `Agente::abrir` (e ao fim de cada
        // processamento), nunca aqui: a Abertura roda ao lado da faixa Leitura, e devolver à
        // fila o que ela está processando agora duplicaria o trabalho.
        // Hashes existem mas os Grupos de Duplicados nunca foram construídos (ou são mais antigos
        // que a última mudança de hash): reconstrói agora, no escritor.
        if !rel.cancelada
            && !self.controle.cancelado()
            && dag_store::hashes::grupos_desatualizados(self.catalogo.armazem().conexao())?
        {
            self.mensagem("abertura: Grupos de Duplicados desatualizados; reconstruindo...");
            match self.atualizar_duplicados(false) {
                Ok(_) => rel.duplicados_reconstruidos = true,
                Err(e) => rel
                    .avisos
                    .push(format!("Grupos de Duplicados não foram reconstruídos: {e}")),
            }
        }
        Ok(rel)
    }

    /// As etapas da Abertura; ao terminar, esquece a passada gravada, exceto se o programa está
    /// encerrando (o agente seguinte continua dela, se o encerramento foi um reinício planejado).
    fn recuperar_etapas(
        &mut self,
        politica: &PoliticaAbertura,
    ) -> Result<RelatorioAbertura, ErroAgente> {
        let r = self.recuperar_etapas_dentro(politica);
        let interrompida_pelo_encerramento =
            self.controle.encerrando() && r.as_ref().map_or(true, |rel| rel.cancelada);
        if !interrompida_pelo_encerramento {
            let _ = configuracao::apagar(self.catalogo.armazem().conexao(), CHAVE_PASSADAS);
        }
        r
    }

    fn recuperar_etapas_dentro(
        &mut self,
        politica: &PoliticaAbertura,
    ) -> Result<RelatorioAbertura, ErroAgente> {
        if !self.eh_escritor() {
            return Err(ErroAgente::Invalido(
                "só o escritor recupera o Catálogo ao abrir".into(),
            ));
        }
        let mut rel = RelatorioAbertura {
            passada_retomada: 1,
            ..RelatorioAbertura::default()
        };
        let interrompidas = self.detectar_queda(politica, &mut rel)?;
        rel.interrompidas = interrompidas.iter().map(|e| e.id).collect();
        if rel.encerramento_nao_limpo {
            self.mensagem(
                "abertura: o processo anterior não encerrou; Raízes saem do Ponto de Confiança",
            );
        } else if rel.reinicio_planejado {
            self.mensagem(
                "abertura: o agente se reexecutou de propósito; Pontos de Confiança mantidos",
            );
        }
        // Reinício planejado no meio da Abertura: continua dela (passada e Raízes), sem zerar o
        // teto de passadas. Sem reinício planejado (queda), a passada gravada não vale.
        let gravada = if rel.reinicio_planejado {
            AberturaGravada::ler(self.catalogo.armazem().conexao())
        } else {
            None
        };

        // 2. Retomada, uma execução por vez, a mais antiga primeiro.
        let mut alcance: Vec<PathBuf> = Vec::new();
        for e in &interrompidas {
            if !politica.retomar_automaticamente {
                rel.nao_retomadas.push(e.id);
                self.mensagem(format!(
                    "abertura: execução {} interrompida (retomada automática desligada; use `dag scan --retomar {}`)",
                    e.id, e.id
                ));
                continue;
            }
            self.passo(PassoAbertura {
                tipo: TipoPasso::Retomada,
                execucao: Some(e.id),
                modo: if e.modo == "fast" {
                    "Fast Scan".into()
                } else {
                    "Full Scan".into()
                },
                no_inventario: e.no_inventario,
                passada: 0,
                de: 0,
            });
            self.mensagem(format!(
                "abertura: etapa 1 de 2: retomando a execução #{} ({})",
                e.id,
                if e.no_inventario {
                    "inventário"
                } else {
                    "hash"
                }
            ));
            match self.retomar_scan(ExecucaoId(e.id), OpcoesHash::default()) {
                Ok(Resposta::ScanConcluido { desfecho, .. }) if desfecho == "cancelada" => {
                    rel.cancelada = true;
                    return Ok(rel);
                }
                Ok(Resposta::ScanConcluido { .. }) => {
                    rel.retomadas.push(e.id);
                    inventario::limpar_retomada_automatica(
                        self.catalogo.armazem().conexao(),
                        e.id,
                    )?;
                    alcance.extend(e.raizes.iter().map(PathBuf::from));
                }
                Ok(Resposta::Erro { mensagem, .. }) => {
                    rel.avisos
                        .push(format!("execução {} não foi retomada: {mensagem}", e.id));
                }
                Ok(_) => {}
                Err(err) => rel
                    .avisos
                    .push(format!("execução {} não foi retomada: {err}", e.id)),
            }
            if self.controle.cancelado() {
                rel.cancelada = true;
                return Ok(rel);
            }
        }

        // 3. Passadas de verificação.
        let disponiveis = self.raizes_disponiveis()?;
        let mut alvo: Vec<PathBuf> = Vec::new();
        let mut vistos: HashSet<Vec<u8>> = HashSet::new();
        let mut incluir = |c: PathBuf, alvo: &mut Vec<PathBuf>| {
            if vistos.insert(c.as_os_str().as_bytes().to_vec()) {
                alvo.push(c);
            }
        };
        for c in alcance.iter().filter(|c| c.is_dir()) {
            incluir(c.clone(), &mut alvo);
        }
        if let Some(g) = &gravada {
            for c in g.raizes.iter().map(PathBuf::from).filter(|c| c.is_dir()) {
                incluir(c, &mut alvo);
            }
        }
        let com_alcance = !alvo.is_empty();
        for r in &disponiveis {
            let verificar = match politica.verificar {
                // Reinício planejado: o disco ficou sem vigia por segundos, não por horas. Não há
                // verificação nova; só o que o processo anterior deixou pela metade continua.
                _ if rel.reinicio_planejado => false,
                VerificarAoAbrir::Sempre => true,
                VerificarAoAbrir::NaoConfiaveis => !confianca::eh_confiavel(
                    self.catalogo.armazem().conexao(),
                    r.volume_id,
                    &r.path_raw,
                )?,
                VerificarAoAbrir::Nunca => false,
            };
            if verificar {
                incluir(r.caminho.clone(), &mut alvo);
            }
        }
        if alvo.is_empty() {
            return Ok(rel);
        }
        rel.raizes_verificadas = alvo.iter().map(|c| c.display().to_string()).collect();
        let strs: Vec<String> = alvo
            .iter()
            .map(|c| c.to_string_lossy().into_owned())
            .collect();
        // Sem monitor depois, uma passada basta (não há Ponto de Confiança a provar); depois de
        // uma retomada, o alcance sempre repete até estabilizar.
        let teto = if politica.monitor_ativo || com_alcance {
            politica.max_passadas.max(1)
        } else {
            1
        };
        let mut convergiu = false;
        let inicio = gravada.as_ref().map_or(1, |g| g.passada.min(teto));
        rel.passada_retomada = inicio;
        if inicio > 1 {
            self.mensagem(format!(
                "abertura: continuando da passada {inicio}/{teto} (reinício planejado)"
            ));
        }
        for n in inicio..=teto {
            AberturaGravada::gravar(self.catalogo.armazem().conexao(), n, teto, &strs);
            self.passo(PassoAbertura {
                tipo: TipoPasso::Verificacao,
                execucao: None,
                modo: "Fast Scan".into(),
                no_inventario: false,
                passada: n,
                de: teto,
            });
            self.mensagem(format!(
                "abertura: etapa 2 de 2: passada {n}/{teto} de verificação (Fast Scan, hash só do que é novo ou mudou)"
            ));
            let r = self.fast_scan(&strs, false, false, OpcoesHash::default());
            match r {
                Ok(Resposta::ScanConcluido {
                    execucao,
                    desfecho,
                    hash,
                    reconciliacao,
                    ..
                }) => {
                    if desfecho == "cancelada" {
                        rel.cancelada = true;
                        return Ok(rel);
                    }
                    let mudancas = reconciliacao.as_ref().map_or(0, |x| x.mudancas());
                    rel.passadas.push(PassadaAbertura {
                        execucao: execucao.0,
                        mudancas,
                        hasheados: hash.as_ref().map_or(0, |h| h.hasheados),
                    });
                    // Avisos, esperados e aceitos não impedem a convergência; só erro real.
                    let limpa = matches!(desfecho.as_str(), "concluida" | "concluida_com_avisos")
                        && reconciliacao.as_ref().is_some_and(|x| x.sem_mudancas());
                    if limpa {
                        convergiu = true;
                        break;
                    }
                    // Sem mudanças a perseguir (erros de leitura, por exemplo): repetir não
                    // ajuda.
                    if mudancas == 0 {
                        break;
                    }
                }
                Ok(Resposta::Erro { mensagem, .. }) => {
                    rel.avisos.push(format!("verificação falhou: {mensagem}"));
                    break;
                }
                Ok(_) => break,
                Err(e) => {
                    rel.avisos.push(format!("verificação falhou: {e}"));
                    break;
                }
            }
            if self.controle.cancelado() {
                rel.cancelada = true;
                return Ok(rel);
            }
        }

        // 4. Ponto de Confiança.
        if politica.monitor_ativo {
            let t = agora();
            for r in &disponiveis {
                if !alvo.iter().any(|c| c == &r.caminho) {
                    continue;
                }
                let nome = r.caminho.display().to_string();
                if convergiu {
                    confianca::marcar_confiavel(
                        self.catalogo.armazem().conexao(),
                        r.volume_id,
                        &r.path_raw,
                        t,
                    )?;
                    rel.raizes_confiaveis.push(nome);
                } else {
                    confianca::perder(
                        self.catalogo.armazem().conexao(),
                        r.volume_id,
                        &r.path_raw,
                        "a verificação não chegou a uma passada sem mudanças",
                        t,
                    )?;
                    rel.raizes_sem_confianca.push(nome);
                }
            }
        }
        if !convergiu {
            rel.avisos.push(format!(
                "as Raízes não estabilizaram em {teto} passada(s); sem Ponto de Confiança por ora"
            ));
        }
        Ok(rel)
    }

    /// Passo 1: marca as Execuções Interrompidas e, se o processo anterior caiu, limpa o Ponto de
    /// Confiança e a saúde do monitor.
    fn detectar_queda(
        &mut self,
        politica: &PoliticaAbertura,
        rel: &mut RelatorioAbertura,
    ) -> Result<Vec<ExecucaoInterrompida>, ErroAgente> {
        let t = agora();
        let auto = politica.retomar_automaticamente;
        let (interrompidas, marcadas) = self.catalogo.armazem_mut().transacao_imediata(
            |tx| -> Result<(Vec<ExecucaoInterrompida>, usize), ErroAgente> {
                let antes: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM scan_runs WHERE status IN ('em_andamento','pausada')",
                    [],
                    |l| l.get(0),
                )?;
                let lista = inventario::detectar_interrompidas(tx, auto, t)?;
                Ok((lista, usize::try_from(antes).unwrap_or(0)))
            },
        )?;
        let saude = reconciliacao::ler_saude(self.catalogo.armazem().conexao())?;
        let monitor_morto = saude.estado != "parado";
        // O registro de reinício planejado é de uso único: consumido já aqui, para que uma queda
        // do processo novo nunca seja lida como reinício.
        rel.reinicio_planejado = consumir_reinicio_planejado(self.catalogo.armazem().conexao(), t);
        // Reinício planejado: o processo anterior parou todo o trabalho antes do `exec`, então o
        // que ele deixou `interrompida` é retomada, não queda.
        rel.encerramento_nao_limpo =
            !rel.reinicio_planejado && (marcadas > 0 || !interrompidas.is_empty() || monitor_morto);
        if rel.reinicio_planejado && !interrompidas.is_empty() {
            // As Raízes do que ficou pela metade só voltam ao Ponto de Confiança numa passada
            // limpa; as demais ficam como estavam.
            self.perder_confianca_das_raizes(
                &interrompidas,
                "reinício planejado no meio de uma varredura",
                t,
            )?;
        }
        if rel.encerramento_nao_limpo {
            let motivo = "encerramento não limpo do processo anterior";
            confianca::perder_todas(self.catalogo.armazem().conexao(), motivo, t)?;
            if monitor_morto {
                let mut s = saude;
                s.estado = "parado".into();
                s.erro = Some(motivo.into());
                reconciliacao::gravar_saude(self.catalogo.armazem().conexao(), &s)?;
            }
        }
        Ok(interrompidas)
    }

    /// Tira do Ponto de Confiança as Raízes que contêm (ou estão dentro de) as Raízes de
    /// execuções que ficaram pela metade.
    fn perder_confianca_das_raizes(
        &self,
        execucoes: &[ExecucaoInterrompida],
        motivo: &str,
        t: i64,
    ) -> Result<(), ErroAgente> {
        let conn = self.catalogo.armazem().conexao();
        for r in confianca::listar(conn)?
            .into_iter()
            .filter(|r| r.confiavel())
        {
            let raiz = Path::new(&r.path_display);
            let afetada = execucoes.iter().flat_map(|e| &e.raizes).any(|e| {
                let e = Path::new(e);
                raiz.starts_with(e) || e.starts_with(raiz)
            });
            if afetada {
                confianca::perder(conn, r.volume_id, &r.path_raw, motivo, t)?;
            }
        }
        Ok(())
    }
}

/// Lê e apaga o registro de reinício planejado. Só vale se recente.
fn consumir_reinicio_planejado(conn: &rusqlite::Connection, agora: i64) -> bool {
    let v = configuracao::ler(conn, CHAVE_REINICIO).ok().flatten();
    if v.is_some() {
        let _ = configuracao::apagar(conn, CHAVE_REINICIO);
    }
    v.and_then(|v| v.trim().parse::<i64>().ok())
        .is_some_and(|t| (0..=VALIDADE_REINICIO_S).contains(&agora.saturating_sub(t)))
}
