//! Processamento da fila: duplicata exata antes de qualquer extração, extração reaproveitável
//! (CA-B11), uma sugestão reconciliada por campo, Obra > Edição > Formato idempotentes e
//! candidatos de duplicidade bibliográfica. Retomável: um job órfão volta à fila na abertura e a
//! extração já gravada é reaproveitada (CA-B13).
//!
//! Extração em paralelo: até `extracoes_por_dispositivo` arquivos por Dispositivo Físico (e até
//! `max_discos_extracao × extracoes_por_dispositivo` no total) em threads, cada uma com o OCR de
//! várias páginas ao mesmo tempo; tudo o que escreve no Catálogo, classifica e fala com
//! a IA acontece na thread do agente (escritor único, ADR 0004). Pausa e cancelamento valem entre
//! itens: nada novo sai da fila depois do pedido e o que já está lendo termina.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use dag_biblio::{
    Campo, EstadoLeitura, FormatoLivro, OrigemEvidencia, ResultadoExtracao, TipoDuplicidade,
    ValorSugerido,
};
use dag_biblio_ia::ResultadoClassificacao;
use dag_core::biblioteca::ContadoresSessao;
use dag_core::{Chave, DadosBiblioteca, ProgressoBiblioteca, Resposta, ResumoProcessamento};
use dag_store::biblioteca as store;
use rusqlite::Connection;

use super::extracao::{ClassificadorIa, IaIndisponivel, IaLocal, SaidaMembro};
use super::fila::formato_para_fila;
use super::item::{EntradaItem, ItemPreparado};
use super::sessao::FimDoProcessamento;
use super::vocab::CacheVocab;
use super::{ConfigBiblioteca, blake3_arquivo, dados, hex};
use crate::agente::Agente;
use crate::autopausa::IaMedida;
use crate::erro::ErroAgente;

/// Como um job terminou.
enum Desfecho {
    DuplicataExata {
        bytes: u64,
    },
    Revisao {
        reaproveitado: bool,
        ocr: u64,
        paginas: u64,
        ia: bool,
        membros: u64,
    },
    Excecao,
    /// Lido, mas a Chave IA está pausada: a extração fica gravada e o job espera a IA voltar.
    AguardandoIa,
}

/// Um livro extraído (do arquivo ou de um Membro de compactado).
struct ItemExtraido {
    membro: String,
    formato: FormatoLivro,
    tamanho: u64,
    resultado: ResultadoExtracao,
    capa: Option<Vec<u8>>,
    ocr: u64,
}

/// O que falta fazer com um job depois dos passos baratos.
enum Preparo {
    Feito(Desfecho),
    Reusar {
        info: store::InfoArquivo,
        hash: [u8; 32],
        itens: Vec<ItemExtraido>,
    },
    Extrair {
        info: store::InfoArquivo,
        hash: [u8; 32],
        caminho: PathBuf,
        formato: FormatoLivro,
    },
}

/// Job com os itens já preparados (passos 1–4) à espera do lote de IA.
struct JobPendente {
    job: store::Job,
    info: store::InfoArquivo,
    hash: [u8; 32],
    reaproveitado: bool,
    t0: Instant,
    ocr: u64,
    paginas: u64,
    motivos: Vec<String>,
    prontos: Vec<(ItemExtraido, ItemPreparado)>,
}

/// Contexto fixo do processamento (evita listas enormes de argumentos).
struct CtxLote<'a> {
    cfg: &'a ConfigBiblioteca,
    ia: Option<&'a Arc<dyn ClassificadorIa>>,
    vocab: Option<&'a Arc<CacheVocab>>,
}

/// Extração pronta, vinda de uma thread.
struct Pronto {
    job: store::Job,
    dispositivo: i64,
    info: store::InfoArquivo,
    hash: [u8; 32],
    saidas: Result<Vec<SaidaMembro>, String>,
    ms: u64,
}

/// Quais itens de um compactado ficam sem IA: com mais de `teto` Membros legíveis, passam os de
/// formato de livro primeiro e, dentro de cada grupo, os maiores. Um arquivo solto nunca é pulado.
fn membros_sem_ia(itens: &[ItemExtraido], teto: usize) -> Vec<bool> {
    let mut pular = vec![false; itens.len()];
    let legiveis: Vec<usize> = (0..itens.len())
        .filter(|&i| {
            !itens[i].membro.is_empty() && matches!(itens[i].resultado.estado, EstadoLeitura::Lido)
        })
        .collect();
    if teto == 0 || legiveis.len() <= teto {
        return pular;
    }
    let de_livro = |f: FormatoLivro| {
        !matches!(
            f,
            FormatoLivro::Txt
                | FormatoLivro::Rtf
                | FormatoLivro::Html
                | FormatoLivro::Docx
                | FormatoLivro::Outro
        )
    };
    let mut ordem = legiveis;
    ordem.sort_by_key(|&i| {
        (
            std::cmp::Reverse(de_livro(itens[i].formato)),
            std::cmp::Reverse(itens[i].tamanho),
            i,
        )
    });
    for &i in &ordem[teto..] {
        pular[i] = true;
    }
    pular
}

/// Anotação de revisão de um Membro que ficou sem IA.
fn motivo_sem_ia(teto: usize) -> String {
    format!(
        "IA não consultada: o compactado tem mais de {teto} livros; só os {teto} primeiros (formato de livro e maiores) passam pela IA"
    )
}

fn motivo_excecao(e: &EstadoLeitura) -> String {
    match e {
        EstadoLeitura::Drm => "drm".to_owned(),
        EstadoLeitura::Senha => "senha".to_owned(),
        EstadoLeitura::Corrompido { motivo } => format!("corrompido: {motivo}"),
        EstadoLeitura::NaoSuportado { motivo } => format!("não suportado: {motivo}"),
        EstadoLeitura::LimiteExcedido { limite } => format!("limite excedido: {limite}"),
        EstadoLeitura::Lido => String::new(),
    }
}

/// Algum livro lido (que iria à IA)?
fn algum_lido(itens: &[ItemExtraido]) -> bool {
    itens
        .iter()
        .any(|i| matches!(i.resultado.estado, EstadoLeitura::Lido))
}

impl Agente {
    /// A IA vai ser usada neste processamento, mas a Chave IA está pausada: o que iria à IA espera
    /// (`aguardando_ia`), com a extração gravada.
    fn ia_pausada(&self, ia: Option<&Arc<dyn ClassificadorIa>>) -> bool {
        ia.is_some() && self.chaves.pausada(Chave::Ia)
    }

    /// Com a Chave IA de volta, os jobs `aguardando_ia` voltam à fila; a extração vigente é
    /// reaproveitada (nunca relida) e eles seguem para a IA.
    fn liberar_aguardando_ia(
        &self,
        ia: Option<&Arc<dyn ClassificadorIa>>,
    ) -> Result<(), ErroAgente> {
        if ia.is_some()
            && !self.chaves.pausada(Chave::Ia)
            && store::contagem_jobs(self.conexao())?.aguardando_ia > 0
        {
            store::liberar_aguardando_ia(self.conexao(), self.agora_biblio())?;
        }
        Ok(())
    }

    fn ia_ativa(
        &mut self,
        cfg: &ConfigBiblioteca,
        pedida: bool,
    ) -> Option<Arc<dyn ClassificadorIa>> {
        if !(pedida || cfg.ia.ativa) {
            return None;
        }
        // Recria quando a configuração de IA muda (direto ↔ Hub, modelo, endpoint): o retorno ao
        // modo direto vale no próximo lote, sem reiniciar o agente. IA injetada (testes) fica.
        let assinatura = serde_json::to_string(&cfg.ia).unwrap_or_default();
        let injetada = self.biblio.ia.is_some() && self.biblio.ia_assinatura.is_none();
        let base = match &self.biblio.ia {
            Some(i) if injetada || self.biblio.ia_assinatura.as_deref() == Some(&assinatura) => {
                Arc::clone(i)
            }
            _ => {
                let chave =
                    cfg.ia.hub.as_ref().and_then(|_| {
                        super::segredo::chave_hub(self.conexao(), self.cofre.as_ref())
                    });
                let diario = cfg.ia.hub.as_ref().map(|_| {
                    let mut p = self.caminho_catalogo().as_os_str().to_owned();
                    p.push(".ia-hub-jobs.json");
                    std::path::PathBuf::from(p)
                });
                let nova: Arc<dyn ClassificadorIa> = match IaLocal::da_config(cfg, chave, diario) {
                    Ok(i) => Arc::new(i),
                    Err(e) => Arc::new(IaIndisponivel { motivo: e }),
                };
                self.biblio.ia = Some(Arc::clone(&nova));
                self.biblio.ia_assinatura = Some(assinatura);
                nova
            }
        };
        // Cada chamada da IA mede tokens/s para a Regra de Autopausa (ADR 0009).
        Some(Arc::new(IaMedida {
            interna: base,
            contador: Arc::clone(&self.biblio.ia_contador),
            regra: Arc::clone(&self.autopausa),
        }))
    }

    /// Processa a fila. Se terminar com erro (Catálogo fora do ar, disco cheio...), os jobs que
    /// já tinha pegado ficam `em_andamento` sem ninguém para concluí-los; eles voltam à fila
    /// aqui mesmo (e, se nem isso for possível, no início do próximo processamento). Só a faixa
    /// Leitura processa, uma fila por vez, então nenhum `em_andamento` é de outro trabalho.
    pub(super) fn processar_biblioteca(
        &mut self,
        limite: Option<u32>,
        ia: bool,
    ) -> Result<Resposta, ErroAgente> {
        let r = self.processar_biblioteca_corpo(limite, ia);
        if r.is_err() {
            let _ = self.reclamar_orfaos();
        }
        // A Sessão de Curadoria só fecha com a fila vazia ou com cancelamento explícito; pausa,
        // interrupção e troca de binário a deixam aberta.
        let fim = match &r {
            Err(_) => FimDoProcessamento::Erro,
            Ok(Resposta::Biblioteca {
                dados: DadosBiblioteca::Processada { resumo },
            }) if resumo.interrompido => FimDoProcessamento::Interrompido,
            Ok(_) => FimDoProcessamento::Normal,
        };
        self.sessao_encerrar(fim);
        r
    }

    fn processar_biblioteca_corpo(
        &mut self,
        limite: Option<u32>,
        ia: bool,
    ) -> Result<Resposta, ErroAgente> {
        let cfg = self.config_biblioteca();
        let agora = self.agora_biblio();
        let orfaos = store::retomar_orfaos(self.conexao(), agora)?;
        let ia_cls = self.ia_ativa(&cfg, ia);
        self.liberar_aguardando_ia(ia_cls.as_ref())?;
        self.sessao_iniciar()?;
        let vocab = self.vocabulario(&cfg)?;
        let maximo = limite.map_or(u64::MAX, u64::from);
        let conta = store::contagem_jobs(self.conexao())?;
        let mut r = ResumoProcessamento {
            orfaos_retomados: orfaos,
            ..ResumoProcessamento::default()
        };
        let mut prog = ProgressoBiblioteca {
            itens_total: u64::try_from(conta.pendentes).unwrap_or(0).min(maximo),
            ..ProgressoBiblioteca::default()
        };
        // Lote de IA: o primário roda para o lote todo e só depois o segundo parecer, para trocar
        // o modelo na GPU uma vez por lote. Sem IA ou com `lote <= 1`: um livro por vez.
        // Os limites abaixo são vivos (ADR 0009): `reler!` busca a configuração no registro
        // compartilhado (sem reabrir o Catálogo) antes de cada despacho, então mudar
        // paralelismo ou lote vale a partir do próximo item. Abaixar não interrompe o que já
        // está em voo: só o despacho novo obedece.
        let tem_ia = ia_cls.is_some();
        let mut cfg = cfg;
        #[allow(unused_assignments)] // o primeiro valor é reposto por `reler!` antes do 1º uso
        let (mut tam_lote, mut usa_lote, mut por_disp, mut max_em_voo) =
            limites_vivos(&cfg, tem_ia);
        macro_rules! reler {
            () => {
                cfg = self.config_biblioteca();
                (tam_lote, usa_lote, por_disp, max_em_voo) = limites_vivos(&cfg, tem_ia);
            };
        }
        let mut pend: Vec<JobPendente> = Vec::new();
        let mut n_pend = 0_usize;
        let (tx, rx): (Sender<Pronto>, Receiver<Pronto>) = channel();
        let mut ocupados: Vec<i64> = Vec::new();
        let mut em_voo = 0_usize;
        let mut pegos = 0_u64;
        // Cópias idênticas ficam lado a lado na fila (ordem por tamanho): a segunda espera a
        // primeira terminar e sai como Duplicata Exata dela, sem extrair de novo. `voando`: jobs
        // em extração ou no lote, com o hash; `adiados`: cópias à espera do original.
        let mut voando: Vec<(i64, [u8; 32])> = Vec::new();
        let mut adiados: Vec<(store::Job, i64, [u8; 32])> = Vec::new();
        loop {
            // A IA voltou durante o processamento: os que esperavam voltam à fila.
            self.liberar_aguardando_ia(ia_cls.as_ref())?;
            // Despacha enquanto couber.
            let mut despachou = false;
            // Chave Leitura de Livros pausada: nada novo sai da fila; o que está em extração
            // termina e o processamento espera a Chave voltar.
            let mut leitura_pausada = false;
            while {
                reler!();
                (pegos < maximo || !adiados.is_empty()) && em_voo < max_em_voo
            } {
                if self.chaves.pausada(Chave::LeituraDeLivros) {
                    leitura_pausada = true;
                    break;
                }
                if !pend.is_empty()
                    && !matches!(
                        self.controle.estado(),
                        dag_scanner::EstadoControle::Executando
                    )
                {
                    // Pausa/cancelamento: conclui o lote pendente antes de esperar ou sair.
                    self.descarregar_lote(
                        &mut pend,
                        &mut n_pend,
                        &cfg,
                        ia_cls.as_ref(),
                        vocab.as_ref(),
                        &mut r,
                        &mut prog,
                    )?;
                }
                if !self.seguir_biblioteca() {
                    r.interrompido = true;
                    break;
                }
                let agora = self.agora_biblio();
                let cheios: Vec<i64> = {
                    let mut v: Vec<i64> = ocupados
                        .iter()
                        .copied()
                        .filter(|d| ocupados.iter().filter(|x| *x == d).count() >= por_disp)
                        .collect();
                    v.sort_unstable();
                    v.dedup();
                    v
                };
                podar_voando(self.conexao(), &mut voando)?;
                let pronto_adiado = adiados.iter().position(|(_, d, h)| {
                    !cheios.contains(d) && !voando.iter().any(|(_, v)| v == h)
                });
                let (job, disp, retomado) = if let Some(i) = pronto_adiado {
                    let (j, d, _) = adiados.swap_remove(i);
                    (j, d, true)
                } else {
                    if pegos >= maximo {
                        break;
                    }
                    let Some((j, d)) =
                        store::pegar_proximo_job_fora(self.conexao(), agora, &cheios)?
                    else {
                        break;
                    };
                    pegos += 1;
                    (j, d, false)
                };
                despachou = true;
                prog.item_atual =
                    store::info_arquivo(self.conexao(), job.file_id)?.map(|i| i.caminho);
                let t0 = Instant::now();
                let preparo = catch_unwind(AssertUnwindSafe(|| self.preparar(&job, &cfg)))
                    .unwrap_or_else(|_| {
                        Err(ErroAgente::biblio(
                            "pane",
                            "o preparo da extração falhou de forma inesperada",
                        ))
                    });
                match preparo {
                    Ok(Preparo::Extrair { hash, .. })
                        if !retomado && voando.iter().any(|(_, v)| *v == hash) =>
                    {
                        adiados.push((job, disp, hash));
                    }
                    Ok(Preparo::Extrair {
                        info,
                        hash,
                        caminho,
                        formato,
                    }) => {
                        voando.push((job.id, hash));
                        ocupados.push(disp);
                        em_voo += 1;
                        let extrator = Arc::clone(&self.biblio.extrator);
                        let cfg2 = cfg.clone();
                        let tx2 = tx.clone();
                        std::thread::spawn(move || {
                            let t = Instant::now();
                            let saidas = catch_unwind(AssertUnwindSafe(|| {
                                extrator.extrair_membros(&caminho, formato, &cfg2)
                            }))
                            .unwrap_or_else(|_| {
                                Err("a extração falhou de forma inesperada".into())
                            });
                            let ms = u64::try_from(t.elapsed().as_millis()).unwrap_or(u64::MAX);
                            let _ = tx2.send(Pronto {
                                job,
                                dispositivo: disp,
                                info,
                                hash,
                                saidas,
                                ms,
                            });
                        });
                    }
                    Ok(Preparo::Feito(d)) => {
                        self.finalizar(
                            &job,
                            Ok(d),
                            &info_ou_none(self, job.file_id),
                            &cfg,
                            &mut r,
                            &mut prog,
                            t0,
                        )?;
                    }
                    Ok(Preparo::Reusar {
                        info,
                        hash: _,
                        itens,
                    }) if self.ia_pausada(ia_cls.as_ref()) && algum_lido(&itens) => {
                        self.finalizar(
                            &job,
                            Ok(Desfecho::AguardandoIa),
                            &Some(info),
                            &cfg,
                            &mut r,
                            &mut prog,
                            t0,
                        )?;
                    }
                    Ok(Preparo::Reusar { info, hash, itens }) => {
                        if usa_lote {
                            let ctx = CtxLote {
                                cfg: &cfg,
                                ia: ia_cls.as_ref(),
                                vocab: vocab.as_ref(),
                            };
                            match self.agrupar_extracao(&ctx, &job, &info, hash, itens, true, t0) {
                                Ok(jp) => {
                                    n_pend += jp.prontos.len();
                                    pend.push(jp);
                                }
                                Err(e) => {
                                    self.finalizar(
                                        &job,
                                        Err(e),
                                        &Some(info),
                                        &cfg,
                                        &mut r,
                                        &mut prog,
                                        t0,
                                    )?;
                                }
                            }
                            if n_pend >= tam_lote {
                                self.descarregar_lote(
                                    &mut pend,
                                    &mut n_pend,
                                    &cfg,
                                    ia_cls.as_ref(),
                                    vocab.as_ref(),
                                    &mut r,
                                    &mut prog,
                                )?;
                            }
                        } else {
                            let res = self.concluir_extracao(
                                &job,
                                &info,
                                hash,
                                itens,
                                true,
                                &cfg,
                                ia_cls.as_ref(),
                                vocab.as_ref(),
                            );
                            self.finalizar(&job, res, &Some(info), &cfg, &mut r, &mut prog, t0)?;
                        }
                    }
                    Err(e) => {
                        self.finalizar(
                            &job,
                            Err(e),
                            &info_ou_none(self, job.file_id),
                            &cfg,
                            &mut r,
                            &mut prog,
                            t0,
                        )?;
                    }
                }
            }
            if em_voo == 0 {
                self.descarregar_lote(
                    &mut pend,
                    &mut n_pend,
                    &cfg,
                    ia_cls.as_ref(),
                    vocab.as_ref(),
                    &mut r,
                    &mut prog,
                )?;
                if despachou {
                    continue; // o que saiu da fila já foi concluído sem extração
                }
                if leitura_pausada {
                    self.mensagem("biblioteca: Chave Leitura de Livros pausada; aguardando");
                    let (motivo, detalhe) = self.motivo_da_chave(Chave::LeituraDeLivros);
                    self.sessao_pausada(motivo, detalhe.as_deref());
                    let cancelar = || self.controle.cancelado();
                    self.chaves
                        .esperar_rodando(Chave::LeituraDeLivros, &cancelar, None);
                    self.sessao_retomada();
                    if !self.seguir_biblioteca() {
                        r.interrompido = true;
                        break;
                    }
                    continue;
                }
                // Com a IA de volta, os que esperavam por ela ainda cabem neste processamento.
                if ia_cls.is_some()
                    && !self.chaves.pausada(Chave::Ia)
                    && store::contagem_jobs(self.conexao())?.aguardando_ia > 0
                {
                    continue;
                }
                if !adiados.is_empty() && !r.interrompido {
                    voando.clear(); // nada em extração nem no lote: os originais terminaram
                    continue;
                }
                break;
            }
            // Espera uma extração (acordando para ver pausa/cancelamento).
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(p) => {
                    em_voo -= 1;
                    if let Some(i) = ocupados.iter().position(|d| *d == p.dispositivo) {
                        ocupados.swap_remove(i);
                    }
                    let t0 = Instant::now();
                    let Pronto {
                        job,
                        info,
                        hash,
                        saidas,
                        ms,
                        ..
                    } = p;
                    let res = match saidas {
                        Ok(s)
                            if self.ia_pausada(ia_cls.as_ref())
                                && s.iter().any(|m| {
                                    matches!(m.saida.resultado.estado, EstadoLeitura::Lido)
                                }) =>
                        {
                            // A extração fica gravada; a IA espera a Chave voltar.
                            Some(
                                self.gravar_extracao(&job, &info, hash, s, ms, &cfg)
                                    .map(|_| Desfecho::AguardandoIa),
                            )
                        }
                        Ok(s) if usa_lote => {
                            let ctx = CtxLote {
                                cfg: &cfg,
                                ia: ia_cls.as_ref(),
                                vocab: vocab.as_ref(),
                            };
                            match self
                                .gravar_extracao(&job, &info, hash, s, ms, &cfg)
                                .and_then(|itens| {
                                    self.agrupar_extracao(&ctx, &job, &info, hash, itens, false, t0)
                                }) {
                                Ok(jp) => {
                                    n_pend += jp.prontos.len();
                                    pend.push(jp);
                                    None
                                }
                                Err(e) => Some(Err(e)),
                            }
                        }
                        Ok(s) => Some(self.gravar_e_concluir(
                            &job,
                            &info,
                            hash,
                            s,
                            ms,
                            &cfg,
                            ia_cls.as_ref(),
                            vocab.as_ref(),
                        )),
                        Err(e) => Some(Err(ErroAgente::biblio("extracao", e))),
                    };
                    if let Some(res) = res {
                        self.finalizar(&job, res, &Some(info), &cfg, &mut r, &mut prog, t0)?;
                    }
                    if n_pend >= tam_lote {
                        self.descarregar_lote(
                            &mut pend,
                            &mut n_pend,
                            &cfg,
                            ia_cls.as_ref(),
                            vocab.as_ref(),
                            &mut r,
                            &mut prog,
                        )?;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        // Cópias que esperavam o original voltam à fila (interrupção): retomáveis.
        for (job, _, _) in adiados {
            store::devolver_job(self.conexao(), job.id, self.agora_biblio())?;
        }
        // Nada fica para trás: o lote pendente é concluído antes de sair.
        self.descarregar_lote(
            &mut pend,
            &mut n_pend,
            &cfg,
            ia_cls.as_ref(),
            vocab.as_ref(),
            &mut r,
            &mut prog,
        )?;
        // Itens da Homologada (`!Catalogar` ou sem tag): só propostas, nada é escrito nela.
        if !r.interrompido && r.processados < maximo {
            let restante = maximo - r.processados;
            self.propostas_homologada(&cfg, vocab.as_ref(), restante, &mut r)?;
        }
        r.pendentes_restantes = store::contagem_jobs(self.conexao())?.pendentes;
        self.progresso_biblioteca(&prog, true);
        Ok(dados(DadosBiblioteca::Processada { resumo: r }))
    }

    /// Passos baratos de um job: arquivo e hash, duplicata exata (antes de qualquer extração) e
    /// extração já gravada. O que sobra é extrair.
    fn preparar(
        &mut self,
        job: &store::Job,
        cfg: &ConfigBiblioteca,
    ) -> Result<Preparo, ErroAgente> {
        let agora = self.agora_biblio();
        let conn = self.conexao();
        let info = store::info_arquivo(conn, job.file_id)?
            .ok_or_else(|| ErroAgente::biblio("arquivo_inexistente", "arquivo fora do Catálogo"))?;
        let caminho = info.caminho_no_disco();
        let formato = formato_para_fila(&info.nome)
            .ok_or_else(|| ErroAgente::biblio("formato_nao_bibliografico", info.nome.clone()))?;
        if !caminho.is_file() {
            return Err(ErroAgente::biblio(
                "arquivo_ausente",
                format!("{} não existe mais", caminho.display()),
            ));
        }
        // Hash: o do Catálogo se a evidência vale; senão lê o arquivo (só leitura).
        let hash = match info.hash {
            Some(h) => h,
            None => blake3_arquivo(&caminho).map_err(|e| {
                ErroAgente::biblio("leitura", format!("{}: {e}", caminho.display()))
            })?,
        };
        // Já mudou desde a última extração? Sugestões do conteúdo antigo saem (CA-B12).
        if let Some(antigo) = store::hash_da_extracao(conn, job.file_id)?
            && antigo != hash
        {
            store::desassociar_conteudo(conn, job.file_id)?;
        }
        // 1. Duplicata exata ANTES de qualquer extração/OCR (CA-B04).
        if info.tamanho >= cfg.tamanho_minimo_duplicata {
            let achados = store::buscar_por_hash(conn, &hash, Some(info.tamanho))?;
            if let Some(a) = achados.first() {
                store::registrar_candidato(
                    conn,
                    &store::NovoCandidato {
                        file_id: info.file_id,
                        alvo: store::AlvoDuplicidade::FormatoHomologado(a.formato.id),
                        tipo: TipoDuplicidade::Exata,
                        evidencias_json:
                            serde_json::json!({"hash": hex(&hash), "tamanho": info.tamanho})
                                .to_string(),
                        risco: store::RiscoDuplicidade::Baixo,
                        bytes: info.tamanho,
                    },
                    agora,
                )?;
                let (_, criado) = store::emitir_alerta(
                    conn,
                    &store::NovoAlerta {
                        chave: Some(format!("ja_tem:{}:{}", info.file_id, a.formato.id)),
                        tipo: store::TipoAlerta::JaTemEsteLivro,
                        file_id: Some(info.file_id),
                        dados_json: serde_json::json!({
                            "livro": a.livro.titulo, "livro_id": a.livro.id,
                            "formato_id": a.formato.id, "caminho": info.caminho,
                        })
                        .to_string(),
                    },
                    agora,
                )?;
                let titulo = a.livro.titulo.clone();
                store::gravar_checkpoint(conn, job.id, "duplicata_exata", None, agora)?;
                let bytes = info.tamanho;
                if criado {
                    self.mensagem(format!("alerta: você já tem este livro — {titulo}"));
                }
                return Ok(Preparo::Feito(Desfecho::DuplicataExata { bytes }));
            }
        }
        // 1b. Cópia de um arquivo que já passou pela curadoria (mesmo conteúdo em outra pasta):
        // Duplicata Exata dele, sem nova extração nem IA.
        // Só para quem nunca foi extraído e não está sendo reprocessado de propósito.
        if info.tamanho >= cfg.tamanho_minimo_duplicata
            && !matches!(job.motivo, store::MotivoJob::Reprocessar)
            && store::hash_da_extracao(conn, info.file_id)?.is_none()
            && let Some(original) = store::arquivo_curado_com_mesmo_hash(conn, &hash, info.file_id)?
        {
            let caminho_original = store::info_arquivo(conn, original)?.map(|i| i.caminho);
            store::registrar_candidato(
                conn,
                &store::NovoCandidato {
                    file_id: info.file_id,
                    alvo: store::AlvoDuplicidade::Arquivo(original),
                    tipo: TipoDuplicidade::Exata,
                    evidencias_json:
                        serde_json::json!({"hash": hex(&hash), "tamanho": info.tamanho}).to_string(),
                    risco: store::RiscoDuplicidade::Baixo,
                    bytes: info.tamanho,
                },
                agora,
            )?;
            store::emitir_alerta(
                conn,
                &store::NovoAlerta {
                    chave: Some(format!("dup_arquivo:{}:{original}", info.file_id)),
                    tipo: store::TipoAlerta::DuplicataExata,
                    file_id: Some(info.file_id),
                    dados_json: serde_json::json!({
                        "arquivo_igual": original, "caminho_igual": caminho_original,
                        "caminho": info.caminho, "bytes": info.tamanho,
                    })
                    .to_string(),
                },
                agora,
            )?;
            store::gravar_checkpoint(conn, job.id, "duplicata_exata", None, agora)?;
            return Ok(Preparo::Feito(Desfecho::DuplicataExata {
                bytes: info.tamanho,
            }));
        }
        // 2. Extração: reaproveita a vigente (mesmo hash e regras) ou extrai.
        let vigentes =
            store::extracoes_vigentes_do_arquivo(conn, job.file_id, &cfg.versao_regras, &hash)?;
        if !vigentes.is_empty() {
            let mut itens = Vec::with_capacity(vigentes.len());
            let mut completo = true;
            for (membro, ex) in &vigentes {
                match ex.resultado_tipado().ok().flatten() {
                    // Ferramenta ausente na época: o arquivo precisa ser relido.
                    Some(r) if r.estado.ferramenta_ausente() => completo = false,
                    Some(r) => itens.push(ItemExtraido {
                        membro: membro.clone(),
                        formato: r.formato,
                        tamanho: if membro.is_empty() { info.tamanho } else { 0 },
                        resultado: r,
                        capa: None,
                        ocr: 0,
                    }),
                    None => completo = false,
                }
            }
            if completo {
                return Ok(Preparo::Reusar { info, hash, itens });
            }
        }
        store::gravar_checkpoint(conn, job.id, "extraindo", None, agora)?;
        Ok(Preparo::Extrair {
            info,
            hash,
            caminho,
            formato,
        })
    }

    /// Grava a extração de cada livro e conclui o job.
    #[allow(clippy::too_many_arguments)]
    fn gravar_e_concluir(
        &mut self,
        job: &store::Job,
        info: &store::InfoArquivo,
        hash: [u8; 32],
        saidas: Vec<SaidaMembro>,
        ms: u64,
        cfg: &ConfigBiblioteca,
        ia: Option<&Arc<dyn ClassificadorIa>>,
        vocab: Option<&Arc<CacheVocab>>,
    ) -> Result<Desfecho, ErroAgente> {
        let itens = self.gravar_extracao(job, info, hash, saidas, ms, cfg)?;
        self.concluir_extracao(job, info, hash, itens, false, cfg, ia, vocab)
    }

    /// Grava a extração de cada livro e o checkpoint "extraido" (reaproveitado numa retomada).
    fn gravar_extracao(
        &mut self,
        job: &store::Job,
        info: &store::InfoArquivo,
        hash: [u8; 32],
        saidas: Vec<SaidaMembro>,
        ms: u64,
        cfg: &ConfigBiblioteca,
    ) -> Result<Vec<ItemExtraido>, ErroAgente> {
        let agora = self.agora_biblio();
        let mut itens = Vec::with_capacity(saidas.len());
        for s in saidas {
            let versao = store::versao_do_item(&cfg.versao_regras, &s.caminho_interno);
            store::gravar_resultado_extracao(
                self.conexao(),
                Some(job.id),
                job.file_id,
                &s.saida.resultado,
                Some(hash),
                &versao,
                ms,
                agora,
            )?;
            itens.push(ItemExtraido {
                membro: s.caminho_interno,
                formato: s.formato,
                tamanho: if s.tamanho == 0 {
                    info.tamanho
                } else {
                    s.tamanho
                },
                resultado: s.saida.resultado,
                capa: s.saida.capa,
                ocr: u64::from(s.saida.paginas_ocr),
            });
        }
        store::gravar_checkpoint(self.conexao(), job.id, "extraido", None, agora)?;
        Ok(itens)
    }

    /// Como `concluir_extracao`, mas só até a metade: exceções são tratadas na hora e cada livro
    /// lido passa pelos passos 1–4; a IA e a gravação ficam para o lote.
    #[allow(clippy::too_many_arguments)]
    fn agrupar_extracao(
        &mut self,
        ctx: &CtxLote<'_>,
        job: &store::Job,
        info: &store::InfoArquivo,
        hash: [u8; 32],
        itens: Vec<ItemExtraido>,
        reaproveitado: bool,
        t0: Instant,
    ) -> Result<JobPendente, ErroAgente> {
        let agora = self.agora_biblio();
        let mut jp = JobPendente {
            job: job.clone(),
            info: info.clone(),
            hash,
            reaproveitado,
            t0,
            ocr: 0,
            paginas: 0,
            motivos: Vec::new(),
            prontos: Vec::new(),
        };
        let teto = ctx.cfg.ia.max_membros_conteiner;
        let pular = membros_sem_ia(&itens, teto);
        for (it, pular) in itens.into_iter().zip(pular) {
            jp.paginas += it.resultado.paginas.len() as u64;
            jp.ocr += it.ocr;
            if !matches!(it.resultado.estado, EstadoLeitura::Lido) {
                let motivo = self.registrar_excecao(job, &it, agora);
                jp.motivos.push(motivo);
                continue;
            }
            let entrada = EntradaItem {
                job_id: job.id,
                info,
                membro: &it.membro,
                formato: it.formato,
                tamanho: it.tamanho,
                hash_arquivo: hash,
                resultado: &it.resultado,
                capa: it.capa.clone(),
            };
            let mut prep = self.preparar_item(&entrada, ctx.cfg, ctx.ia, ctx.vocab)?;
            if pular {
                prep.pular_ia(motivo_sem_ia(teto));
            }
            jp.prontos.push((it, prep));
        }
        Ok(jp)
    }

    /// Roda a IA para o lote inteiro (primários, depois segundos pareceres), conclui cada item e
    /// finaliza cada job. Erro de um item/job não derruba os demais.
    #[allow(clippy::too_many_arguments)]
    fn descarregar_lote(
        &mut self,
        pend: &mut Vec<JobPendente>,
        n_pend: &mut usize,
        cfg: &ConfigBiblioteca,
        ia: Option<&Arc<dyn ClassificadorIa>>,
        vocab: Option<&Arc<CacheVocab>>,
        r: &mut ResumoProcessamento,
        prog: &mut ProgressoBiblioteca,
    ) -> Result<(), ErroAgente> {
        *n_pend = 0;
        if pend.is_empty() {
            return Ok(());
        }
        let mut jobs = std::mem::take(pend);
        let mut entradas = Vec::new();
        // Quantas entradas de IA cada job tem (para saber quais jobs a IA cobriu inteiros).
        let mut por_job = Vec::with_capacity(jobs.len());
        for j in &mut jobs {
            let antes = entradas.len();
            for (_, p) in &mut j.prontos {
                if let Some(e) = p.entrada_ia.take() {
                    entradas.push(e);
                }
            }
            por_job.push(entradas.len() - antes);
        }
        let falha =
            || Err::<ResultadoClassificacao, String>("a IA falhou de forma inesperada".into());
        // A IA roda em blocos de `lote`; o cancelamento vale entre blocos (um compactado grande
        // não prende o job). O que não foi coberto volta para a fila, com a extração já gravada.
        let bloco = cfg.ia.lote.max(1);
        let mut resultados: Vec<Result<ResultadoClassificacao, String>> =
            Vec::with_capacity(entradas.len());
        let mut cancelado = false;
        // A Chave IA foi pausada: o que a IA ainda não cobriu espera (`aguardando_ia`).
        let mut ia_parou = false;
        if let Some(c) = ia {
            for pedaco in entradas.chunks(bloco) {
                if matches!(
                    self.controle.estado(),
                    dag_scanner::EstadoControle::Cancelado
                ) {
                    cancelado = true;
                    break;
                }
                if self.chaves.pausada(Chave::Ia) {
                    ia_parou = true;
                    break;
                }
                let mut res = catch_unwind(AssertUnwindSafe(|| c.classificar_lote(pedaco)))
                    .unwrap_or_default();
                res.resize_with(pedaco.len(), falha);
                resultados.extend(res);
                // Descanso para a GPU/CPU esfriarem entre pedidos ao Ollama (ADR 0013).
                self.termica.descansar(&|| {
                    matches!(
                        self.controle.estado(),
                        dag_scanner::EstadoControle::Cancelado
                    ) || self.chaves.pausada(Chave::Ia)
                });
            }
        }
        let cobertos = resultados.len();
        if !cancelado && !ia_parou {
            resultados.resize_with(entradas.len(), falha);
        }
        let mut resultados = resultados.into_iter();
        let mut consumidos = 0_usize;
        for (jp, n) in jobs.into_iter().zip(por_job) {
            let (job, info, t0) = (jp.job.clone(), jp.info.clone(), jp.t0);
            if (cancelado || ia_parou) && consumidos + n > cobertos {
                // Sem todos os resultados: o job volta inteiro para a fila (retomável) ou, com a
                // IA pausada, espera por ela com a extração gravada.
                for _ in consumidos..cobertos.min(consumidos + n) {
                    resultados.next();
                }
                consumidos += n;
                if cancelado {
                    store::devolver_job(self.conexao(), job.id, self.agora_biblio())?;
                    r.interrompido = true;
                } else {
                    self.finalizar(
                        &job,
                        Ok(Desfecho::AguardandoIa),
                        &Some(info),
                        cfg,
                        r,
                        prog,
                        t0,
                    )?;
                }
                continue;
            }
            consumidos += n;
            let res = self.concluir_job_pendente(jp, &mut resultados, ia, vocab);
            self.finalizar(&job, res, &Some(info), cfg, r, prog, t0)?;
        }
        Ok(())
    }

    /// Passos 6 em diante de cada livro do job, com o resultado da IA que lhe coube no lote.
    fn concluir_job_pendente(
        &mut self,
        jp: JobPendente,
        resultados: &mut impl Iterator<Item = Result<ResultadoClassificacao, String>>,
        ia: Option<&Arc<dyn ClassificadorIa>>,
        vocab: Option<&Arc<CacheVocab>>,
    ) -> Result<Desfecho, ErroAgente> {
        let agora = self.agora_biblio();
        let JobPendente {
            job,
            info,
            hash,
            reaproveitado,
            ocr,
            paginas,
            motivos,
            prontos,
            ..
        } = jp;
        let (mut revisao, mut usou_ia, mut membros) = (0_u64, false, 0_u64);
        let mut erro: Option<ErroAgente> = None;
        for (it, prep) in prontos {
            // Sempre consome o resultado do item, para manter o alinhamento do lote.
            let res_ia = if prep.ia_pulada {
                None
            } else {
                resultados.next()
            };
            if erro.is_some() {
                continue;
            }
            let entrada = EntradaItem {
                job_id: job.id,
                info: &info,
                membro: &it.membro,
                formato: it.formato,
                tamanho: it.tamanho,
                hash_arquivo: hash,
                resultado: &it.resultado,
                capa: None,
            };
            match self.concluir_item(&entrada, prep, res_ia, ia, vocab) {
                Ok(s) => {
                    usou_ia |= s.usou_ia;
                    revisao += 1;
                    membros += u64::from(!it.membro.is_empty());
                }
                Err(e) => erro = Some(e),
            }
        }
        if let Some(e) = erro {
            return Err(e);
        }
        let conn = self.conexao();
        if revisao == 0 {
            store::marcar_excecao(conn, job.id, &motivos.join("; "), agora)?;
            return Ok(Desfecho::Excecao);
        }
        store::gravar_checkpoint(conn, job.id, "revisao_pendente", None, agora)?;
        Ok(Desfecho::Revisao {
            reaproveitado,
            ocr,
            paginas,
            ia: usou_ia,
            membros,
        })
    }

    /// Alerta de exceção (DRM, senha, ilegível, limite): nunca contorna; vai para revisão humana.
    fn registrar_excecao(&mut self, job: &store::Job, it: &ItemExtraido, agora: i64) -> String {
        let motivo = motivo_excecao(&it.resultado.estado);
        let _ = store::emitir_alerta(
            self.conexao(),
            &store::NovoAlerta {
                chave: Some(format!("excecao:{}:{}", job.file_id, it.membro)),
                tipo: store::TipoAlerta::ExtracaoFalhou,
                file_id: Some(job.file_id),
                dados_json: serde_json::json!({
                    "motivo": motivo,
                    "membro": (!it.membro.is_empty()).then_some(&it.membro),
                })
                .to_string(),
            },
            agora,
        );
        if it.membro.is_empty() {
            motivo
        } else {
            format!("{}: {motivo}", it.membro)
        }
    }

    /// Cada livro extraído vira um item de revisão (um por Membro de compactado).
    #[allow(clippy::too_many_arguments)]
    fn concluir_extracao(
        &mut self,
        job: &store::Job,
        info: &store::InfoArquivo,
        hash: [u8; 32],
        itens: Vec<ItemExtraido>,
        reaproveitado: bool,
        cfg: &ConfigBiblioteca,
        ia: Option<&Arc<dyn ClassificadorIa>>,
        vocab: Option<&Arc<CacheVocab>>,
    ) -> Result<Desfecho, ErroAgente> {
        let agora = self.agora_biblio();
        let (mut ocr, mut paginas, mut membros) = (0_u64, 0_u64, 0_u64);
        let (mut revisao, mut usou_ia) = (0_u64, false);
        let mut motivos: Vec<String> = Vec::new();
        let teto = cfg.ia.max_membros_conteiner;
        let pular = membros_sem_ia(&itens, teto);
        for (it, pular) in itens.into_iter().zip(pular) {
            paginas += it.resultado.paginas.len() as u64;
            ocr += it.ocr;
            // Exceções: DRM, senha, ilegível, limite. Nunca contorna; vai para revisão humana.
            if !matches!(it.resultado.estado, EstadoLeitura::Lido) {
                let motivo = self.registrar_excecao(job, &it, agora);
                motivos.push(motivo);
                continue;
            }
            let entrada = EntradaItem {
                job_id: job.id,
                info,
                membro: &it.membro,
                formato: it.formato,
                tamanho: it.tamanho,
                hash_arquivo: hash,
                resultado: &it.resultado,
                capa: it.capa.clone(),
            };
            let s =
                self.processar_item(&entrada, cfg, ia, vocab, pular.then(|| motivo_sem_ia(teto)))?;
            usou_ia |= s.usou_ia;
            revisao += 1;
            membros += u64::from(!it.membro.is_empty());
        }
        let conn = self.conexao();
        if revisao == 0 {
            store::marcar_excecao(conn, job.id, &motivos.join("; "), agora)?;
            return Ok(Desfecho::Excecao);
        }
        store::gravar_checkpoint(conn, job.id, "revisao_pendente", None, agora)?;
        Ok(Desfecho::Revisao {
            reaproveitado,
            ocr,
            paginas,
            ia: usou_ia,
            membros,
        })
    }

    /// Contabiliza e persiste o desfecho de um job (concluído, exceção ou falha).
    #[allow(clippy::too_many_arguments)]
    fn finalizar(
        &mut self,
        job: &store::Job,
        res: Result<Desfecho, ErroAgente>,
        info: &Option<store::InfoArquivo>,
        cfg: &ConfigBiblioteca,
        r: &mut ResumoProcessamento,
        prog: &mut ProgressoBiblioteca,
        t0: Instant,
    ) -> Result<(), ErroAgente> {
        let agora = self.agora_biblio();
        // O estado do job e os contadores da Sessão de Curadoria entram juntos.
        let tx = self.tx_imediata()?;
        let conn: &Connection = &tx;
        let mut delta = ContadoresSessao::default();
        let mut leu = true;
        match res {
            Ok(Desfecho::DuplicataExata { bytes }) => {
                store::concluir_job(conn, job.id, Some(&cfg.versao_regras), agora)?;
                delta.concluidos = 1;
                delta.duplicatas_exatas = 1;
                r.duplicatas_exatas += 1;
                r.espaco_potencial_bytes += bytes;
                prog.duplicatas_exatas += 1;
                prog.espaco_potencial_bytes += bytes;
            }
            Ok(Desfecho::Revisao {
                reaproveitado,
                ocr,
                paginas,
                ia: usou,
                membros,
            }) => {
                store::concluir_job(conn, job.id, Some(&cfg.versao_regras), agora)?;
                r.revisao_pendente += 1;
                if reaproveitado {
                    r.reaproveitados += 1;
                } else {
                    r.extraidos += 1;
                }
                r.paginas += paginas;
                r.paginas_ocr += ocr;
                r.consultas_ia += u64::from(usou);
                r.membros_de_conteiner += membros;
                prog.paginas += paginas;
                prog.paginas_ocr += ocr;
                delta.concluidos = 1;
                delta.paginas = i64::try_from(paginas).unwrap_or(i64::MAX);
                delta.paginas_ocr = i64::try_from(ocr).unwrap_or(i64::MAX);
            }
            Ok(Desfecho::Excecao) => {
                delta.excecoes = 1;
                r.excecoes += 1;
                prog.excecoes += 1;
            }
            Ok(Desfecho::AguardandoIa) => {
                store::aguardar_ia(conn, job.id, agora)?;
                r.aguardando_ia += 1;
                leu = false;
            }
            Err(e) => {
                let estado =
                    store::falhar_job(conn, job.id, &e.to_string(), cfg.tentativas_max, agora)?;
                leu = estado == store::EstadoJob::Falhou;
                if estado == store::EstadoJob::Falhou {
                    delta.falhas = 1;
                    r.falhas += 1;
                    prog.falhas += 1;
                    let _ = store::emitir_alerta(
                        conn,
                        &store::NovoAlerta {
                            chave: Some(format!("extracao_falhou:{}", job.file_id)),
                            tipo: store::TipoAlerta::ExtracaoFalhou,
                            file_id: Some(job.file_id),
                            dados_json: serde_json::json!({"erro": e.to_string()}).to_string(),
                        },
                        agora,
                    );
                }
            }
        }
        if leu && let Some(i) = info {
            delta.bytes_lidos = i64::try_from(i.tamanho).unwrap_or(i64::MAX);
        }
        self.sessao_somar(conn, agora, delta)?;
        tx.commit()?;
        r.processados += 1;
        if let Some(i) = info {
            r.bytes += i.tamanho;
            prog.bytes += i.tamanho;
        }
        prog.itens_feitos = r.processados;
        let forcar = t0.elapsed().as_secs() >= 1;
        self.progresso_biblioteca(prog, forcar);
        Ok(())
    }

    /// Livros da Homologada com `!Catalogar` ou sem nenhuma tag: propostas de tags e estante
    /// (WOW-03/WOW-06), gravadas como sugestões do arquivo ligado ao livro. NADA é escrito na
    /// Homologada: aplicar exige uma homologação aprovada por pessoa.
    fn propostas_homologada(
        &mut self,
        cfg: &ConfigBiblioteca,
        vocab: Option<&Arc<CacheVocab>>,
        restante: u64,
        r: &mut ResumoProcessamento,
    ) -> Result<(), ErroAgente> {
        let Some(vocab) = vocab else { return Ok(()) };
        let Some(h) = super::homologada_ativa(self.conexao())? else {
            return Ok(());
        };
        let agora = self.agora_biblio();
        let versao = format!("{}|h", cfg.versao_regras);
        let mut apos = 0_i64;
        let mut feitas = 0_u64;
        'tudo: loop {
            let lote = store::livros_a_catalogar(self.conexao(), h.id, apos, 200)?;
            if lote.is_empty() {
                break;
            }
            for l in lote {
                apos = l.id;
                if feitas >= restante || !self.seguir_biblioteca() {
                    break 'tudo;
                }
                let conn = self.conexao();
                let Some(file_id) = store::arquivo_do_livro(conn, l.id)? else {
                    continue; // sem arquivo no Catálogo não há onde ligar a proposta
                };
                if store::tem_sugestao_da_versao(conn, file_id, &versao)? {
                    continue;
                }
                let treino = dag_biblio::vocabulario::LivroTreino {
                    id: l.id,
                    titulo: l.titulo.clone(),
                    autores: l.autores.clone(),
                    editora: l.editora.clone(),
                    serie: l.serie.clone(),
                    ..Default::default()
                };
                let s = vocab.sugerir(&treino);
                let nota =
                    "proposta para a Homologada: nada é escrito nela sem homologação aprovada";
                let mut manter = Vec::new();
                let mut gravou = false;
                if !s.tags.is_empty() {
                    let lista: Vec<String> = s.tags.iter().map(|t| t.tag.clone()).collect();
                    let media =
                        s.tags.iter().map(|t| t.confianca).sum::<f32>() / s.tags.len() as f32;
                    let mut evidencias: Vec<dag_biblio::Evidencia> = s
                        .tags
                        .iter()
                        .map(|t| dag_biblio::Evidencia {
                            origem: OrigemEvidencia::Homologada,
                            pagina: None,
                            trecho: Some(t.tag.clone()),
                            detalhe: Some(vocab.explicar(conn, &t.exemplos).join("; ")),
                            confianca: t.confianca,
                        })
                        .collect();
                    evidencias.push(dag_biblio::Evidencia {
                        origem: OrigemEvidencia::MetadadoInterno,
                        pagina: None,
                        trecho: None,
                        detalhe: Some(format!("{}{nota}", super::item::PREFIXO_REVISAO)),
                        confianca: 0.0,
                    });
                    let v = ValorSugerido {
                        campo: Campo::Tags,
                        valor: Some(lista.join("|")),
                        lista,
                        confianca: media,
                        evidencias,
                    };
                    let nova = store::NovaSugestao::de_valor(
                        file_id,
                        &v,
                        OrigemEvidencia::Conteudo,
                        "",
                        &versao,
                    );
                    manter.push(store::gravar_sugestao(conn, &nova, agora)?);
                    gravou = true;
                }
                if l.estante.is_none()
                    && let Some(est) = &s.estante
                {
                    let v = ValorSugerido {
                        campo: Campo::Estante,
                        valor: Some(est.estante.clone()),
                        lista: Vec::new(),
                        confianca: est.confianca,
                        evidencias: vec![
                            dag_biblio::Evidencia {
                                origem: OrigemEvidencia::Homologada,
                                pagina: None,
                                trecho: Some(est.estante.clone()),
                                detalhe: Some(vocab.explicar(conn, &est.exemplos).join("; ")),
                                confianca: est.confianca,
                            },
                            dag_biblio::Evidencia {
                                origem: OrigemEvidencia::MetadadoInterno,
                                pagina: None,
                                trecho: None,
                                detalhe: Some(format!("{}{nota}", super::item::PREFIXO_REVISAO)),
                                confianca: 0.0,
                            },
                        ],
                    };
                    let nova = store::NovaSugestao::de_valor(
                        file_id,
                        &v,
                        OrigemEvidencia::Conteudo,
                        "",
                        &versao,
                    );
                    manter.push(store::gravar_sugestao(conn, &nova, agora)?);
                    gravou = true;
                }
                if gravou {
                    store::limpar_pendentes_exceto(conn, file_id, &versao, &manter)?;
                    r.propostas_homologada += 1;
                    feitas += 1;
                }
            }
        }
        Ok(())
    }
}

fn info_ou_none(a: &Agente, file_id: i64) -> Option<store::InfoArquivo> {
    store::info_arquivo(a.conexao(), file_id).ok().flatten()
}

/// Limites do despacho na configuração em vigor: `(tam_lote, usa_lote, por_disp, max_em_voo)`.
///
/// Lote de IA: o primário roda para o lote todo e só depois o segundo parecer, para trocar o
/// modelo na GPU uma vez por lote; sem IA ou com `lote <= 1`, um livro por vez. Até
/// `extracoes_por_dispositivo` arquivos por Dispositivo Físico e até
/// `max_discos_extracao × extracoes_por_dispositivo` no total: a extração (OCR) é CPU; a IA fica
/// na thread do agente, numa fila única (a placa de vídeo comporta um modelo por vez).
fn limites_vivos(cfg: &ConfigBiblioteca, tem_ia: bool) -> (usize, bool, usize, usize) {
    let tam_lote = cfg.ia.lote.max(1);
    let por_disp = cfg.extracoes_por_dispositivo.max(1) as usize;
    let max_em_voo = cfg.max_discos_extracao.max(1) as usize * por_disp;
    (tam_lote, tem_ia && tam_lote > 1, por_disp, max_em_voo)
}

/// Tira de `voando` os jobs que já saíram de `em_andamento` (concluídos, exceção, falha ou
/// devolvidos à fila).
fn podar_voando(conn: &Connection, voando: &mut Vec<(i64, [u8; 32])>) -> Result<(), ErroAgente> {
    let mut i = 0;
    while i < voando.len() {
        let ativo = store::obter_job(conn, voando[i].0)?
            .is_some_and(|j| j.estado == store::EstadoJob::EmAndamento);
        if ativo {
            i += 1;
        } else {
            voando.swap_remove(i);
        }
    }
    Ok(())
}
