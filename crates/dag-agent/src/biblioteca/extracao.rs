//! Pontos de encaixe da extração de livros e da IA: dois traits pequenos, com a implementação
//! real (PDF/DjVu via `dag-biblio-pdf`; EPUB/MOBI/FB2/CBZ/compactados via `dag-biblio-ebook`; IA
//! via `dag-biblio-ia`) e uma implementação "indisponível" que falha de forma explícita.
//!
//! Trocar o comportamento (testes, outro motor) é trocar uma linha em
//! `Agente::com_extrator_livro` / `Agente::com_classificador_ia`.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dag_biblio::{EstadoLeitura, FormatoLivro, ResultadoExtracao};
use dag_biblio_ebook::{Extraido, OpcoesExtracao};
use dag_biblio_ia::{
    Backend, Classificador, ConfigCliente, ConfigIa, EntradaClassificacao, ModoSaida,
    ModoTransporteHub, PapelModelo, PerfilHub, PerfilModelo, RegistroJobsHub,
    ResultadoClassificacao,
};
use dag_biblio_pdf::{ConfigExtracaoPdf, Extrator, Fonte};
use dag_core::{ConfigBiblioteca, ModoHub, ProvedorIa};

/// Resultado de extrair um arquivo.
#[derive(Debug, Clone)]
pub struct SaidaExtracao {
    pub resultado: ResultadoExtracao,
    /// Páginas que precisaram de OCR (já em `resultado.paginas_ocr`, aqui só a contagem).
    pub paginas_ocr: u32,
    /// Capa (bytes da imagem) para a passada de visão da IA, quando houver.
    pub capa: Option<Vec<u8>>,
    pub avisos: Vec<String>,
}

/// Um livro extraído de um arquivo: o próprio arquivo (`caminho_interno` vazio) ou um Membro de
/// compactado (`a.zip!/x/livro.epub`). Um compactado com vários livros devolve um por livro.
#[derive(Debug, Clone)]
pub struct SaidaMembro {
    /// Vazio = o próprio arquivo.
    pub caminho_interno: String,
    pub formato: FormatoLivro,
    /// Tamanho do Membro (0 = o do arquivo).
    pub tamanho: u64,
    pub saida: SaidaExtracao,
}

/// Extrai metadados, texto, capa e índice de um livro, em leitura apenas (ADR 0006: nada é
/// extraído, montado ou gravado em disco; contêineres são lidos em memória).
pub trait ExtratorLivro: Send + Sync {
    /// Nome (para o histórico e os logs).
    fn nome(&self) -> String;

    /// Extrai o livro em `caminho`. `Err` = falha da própria ferramenta (ausente, travou): o job
    /// tenta de novo; formato ilegível, DRM e senha voltam em `resultado.estado`.
    fn extrair(
        &self,
        caminho: &Path,
        formato: FormatoLivro,
        cfg: &ConfigBiblioteca,
    ) -> Result<SaidaExtracao, String>;

    /// Extrai todos os livros do arquivo: um para arquivo comum; um por livro de compactado.
    /// A implementação padrão devolve o resultado de [`ExtratorLivro::extrair`].
    ///
    /// # Errors
    /// Falha da própria ferramenta (ausente, travou).
    fn extrair_membros(
        &self,
        caminho: &Path,
        formato: FormatoLivro,
        cfg: &ConfigBiblioteca,
    ) -> Result<Vec<SaidaMembro>, String> {
        self.extrair(caminho, formato, cfg).map(|saida| {
            vec![SaidaMembro {
                caminho_interno: String::new(),
                formato,
                tamanho: 0,
                saida,
            }]
        })
    }
}

/// Extrator "indisponível": todo formato vira `NaoSuportado` com o motivo.
#[derive(Debug, Clone)]
pub struct ExtratorIndisponivel {
    pub motivo: String,
}

impl ExtratorLivro for ExtratorIndisponivel {
    fn nome(&self) -> String {
        "indisponivel".into()
    }

    fn extrair(
        &self,
        _caminho: &Path,
        formato: FormatoLivro,
        _cfg: &ConfigBiblioteca,
    ) -> Result<SaidaExtracao, String> {
        Ok(SaidaExtracao {
            resultado: resultado_vazio(
                formato,
                EstadoLeitura::NaoSuportado {
                    motivo: self.motivo.clone(),
                },
            ),
            paginas_ocr: 0,
            capa: None,
            avisos: Vec::new(),
        })
    }
}

fn resultado_vazio(formato: FormatoLivro, estado: EstadoLeitura) -> ResultadoExtracao {
    ResultadoExtracao {
        formato,
        estado,
        metadados: Vec::new(),
        isbns: Vec::new(),
        sumario: Vec::new(),
        paginas: Vec::new(),
        total_paginas: None,
        ficha_catalografica: None,
        capa: None,
        capa_mime: None,
        paginas_ocr: Vec::new(),
        avisos: Vec::new(),
    }
}

/// Extrator real: PDF e DjVu pelo `dag-biblio-pdf` (com OCR seletivo), o resto pelo
/// `dag-biblio-ebook`. PDF/DjVu dentro de compactado vão da memória ao `dag-biblio-pdf`.
#[derive(Default)]
pub struct ExtratorPadrao {
    pdf: Mutex<Option<Arc<Extrator>>>,
}

impl std::fmt::Debug for ExtratorPadrao {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExtratorPadrao").finish_non_exhaustive()
    }
}

fn config_pdf(cfg: &ConfigBiblioteca) -> ConfigExtracaoPdf {
    let mut c = ConfigExtracaoPdf {
        paginas_iniciais: cfg.ocr.paginas_iniciais.max(1),
        dpi_ocr: cfg.ocr.dpi.max(72),
        idiomas_ocr: cfg.ocr.idiomas.clone(),
        max_paginas_ocr: if cfg.ocr.ativo {
            cfg.ocr.max_paginas
        } else {
            0
        },
        ..ConfigExtracaoPdf::default()
    };
    c.limites.max_bytes_arquivo = cfg.max_bytes_arquivo;
    c.paralelo_ocr = if cfg.ocr.paralelo > 0 {
        cfg.ocr.paralelo
    } else {
        // Automático: metade dos núcleos repartida entre as extrações simultâneas.
        let em_voo = cfg.max_discos_extracao.max(1) * cfg.extracoes_por_dispositivo.max(1);
        let n = std::thread::available_parallelism().map_or(2, std::num::NonZeroUsize::get);
        (u32::try_from(n / 2).unwrap_or(1) / em_voo).clamp(1, 6)
    };
    c
}

impl ExtratorPadrao {
    #[must_use]
    pub fn novo() -> Self {
        Self::default()
    }

    fn extrator_pdf(&self, cfg: &ConfigBiblioteca) -> Result<Arc<Extrator>, String> {
        let mut g = self.pdf.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = g.as_ref() {
            return Ok(Arc::clone(e));
        }
        let e = Arc::new(Extrator::detectar(config_pdf(cfg)).map_err(|e| e.to_string())?);
        *g = Some(Arc::clone(&e));
        Ok(e)
    }

    fn por_pdf(
        &self,
        fonte: Fonte<'_>,
        formato: FormatoLivro,
        cfg: &ConfigBiblioteca,
    ) -> Result<SaidaExtracao, String> {
        let ex = self.extrator_pdf(cfg)?;
        let rel = ex.extrair(fonte, formato);
        let mut r = rel.resultado;
        let capa = r.capa.take();
        let ocr = u32::try_from(r.paginas_ocr.len()).unwrap_or(u32::MAX);
        let avisos = r.avisos.clone();
        Ok(SaidaExtracao {
            resultado: r,
            paginas_ocr: ocr,
            capa,
            avisos,
        })
    }
}

impl ExtratorLivro for ExtratorPadrao {
    fn nome(&self) -> String {
        "dag-biblio-pdf+dag-biblio-ebook".into()
    }

    fn extrair(
        &self,
        caminho: &Path,
        formato: FormatoLivro,
        cfg: &ConfigBiblioteca,
    ) -> Result<SaidaExtracao, String> {
        let mut v = self.extrair_membros(caminho, formato, cfg)?;
        if v.is_empty() {
            return Err("nada extraído".into());
        }
        Ok(v.remove(0).saida)
    }

    fn extrair_membros(
        &self,
        caminho: &Path,
        formato: FormatoLivro,
        cfg: &ConfigBiblioteca,
    ) -> Result<Vec<SaidaMembro>, String> {
        let um = |saida: SaidaExtracao| {
            vec![SaidaMembro {
                caminho_interno: String::new(),
                formato,
                tamanho: 0,
                saida,
            }]
        };
        if matches!(formato, FormatoLivro::Pdf | FormatoLivro::Djvu) {
            return self.por_pdf(Fonte::Caminho(caminho), formato, cfg).map(um);
        }
        let opc = OpcoesExtracao {
            reter_dados_nao_tratados: true,
            ..OpcoesExtracao::default()
        };
        // `Outro` (compactado) não é dica: a assinatura decide.
        let dica = (formato != FormatoLivro::Outro).then_some(formato);
        let extraido =
            dag_biblio_ebook::extrair_arquivo(caminho, dica, &opc).map_err(|e| e.to_string())?;
        match extraido {
            Extraido::Livro(mut r) => {
                let capa = r.capa.take();
                let avisos = r.avisos.clone();
                Ok(um(SaidaExtracao {
                    resultado: r,
                    paginas_ocr: 0,
                    capa,
                    avisos,
                }))
            }
            Extraido::Compactado(c) => {
                let mut avisos = c.avisos.clone();
                avisos.push(format!(
                    "compactado ({}): {} livro(s) dentro",
                    c.conteiner,
                    c.membros.len()
                ));
                for (nome, motivo) in &c.rejeitados {
                    avisos.push(format!("membro rejeitado {nome}: {motivo}"));
                }
                // Todos os livros do compactado, cada um com o seu caminho interno. PDF/DjVu
                // vão da memória (memfd) ao `dag-biblio-pdf`; nada toca o disco (ADR 0006).
                let mut saidas = Vec::new();
                for m in &c.membros {
                    let saida = if let Some(dados) = &m.dados
                        && matches!(m.formato, FormatoLivro::Pdf | FormatoLivro::Djvu)
                    {
                        match self.por_pdf(Fonte::Bytes(dados), m.formato, cfg) {
                            Ok(s) => s,
                            // A falha de um Membro não derruba os outros livros do compactado.
                            Err(e) => SaidaExtracao {
                                resultado: resultado_vazio(
                                    m.formato,
                                    EstadoLeitura::NaoSuportado { motivo: e },
                                ),
                                paginas_ocr: 0,
                                capa: None,
                                avisos: Vec::new(),
                            },
                        }
                    } else {
                        let mut r = m.resultado.clone();
                        let capa = r.capa.take();
                        let av = r.avisos.clone();
                        SaidaExtracao {
                            resultado: r,
                            paginas_ocr: 0,
                            capa,
                            avisos: av,
                        }
                    };
                    let mut saida = saida;
                    saida.avisos.extend(avisos.clone());
                    saida.resultado.avisos.extend(avisos.clone());
                    saida
                        .resultado
                        .avisos
                        .push(format!("membro: {}", m.caminho_interno));
                    saidas.push(SaidaMembro {
                        caminho_interno: m.caminho_interno.clone(),
                        formato: m.formato,
                        tamanho: m.tamanho,
                        saida,
                    });
                }
                if saidas.is_empty() {
                    let estado = if matches!(c.estado, EstadoLeitura::Lido) {
                        EstadoLeitura::NaoSuportado {
                            motivo: "compactado sem livro legível".into(),
                        }
                    } else {
                        c.estado.clone()
                    };
                    let mut r = resultado_vazio(formato, estado);
                    r.avisos = avisos.clone();
                    saidas.push(SaidaMembro {
                        caminho_interno: String::new(),
                        formato,
                        tamanho: 0,
                        saida: SaidaExtracao {
                            resultado: r,
                            paginas_ocr: 0,
                            capa: None,
                            avisos,
                        },
                    });
                }
                Ok(saidas)
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// IA
// ---------------------------------------------------------------------------------------------

/// Classifica livros com IA local; nunca decide nada sozinha (só sugere, com evidência).
pub trait ClassificadorIa: Send + Sync {
    fn nome(&self) -> String;

    /// `Err` = IA indisponível (serviço fora do ar, modelo ausente): o pipeline segue sem ela.
    /// Falhas do modelo viram revisão humana dentro do resultado.
    fn classificar(&self, entrada: &EntradaClassificacao)
    -> Result<ResultadoClassificacao, String>;

    /// Classifica vários livros de uma vez, na ordem das entradas. A implementação padrão chama
    /// `classificar` item a item; `IaLocal` agrupa as chamadas por modelo (menos trocas na GPU).
    fn classificar_lote(
        &self,
        entradas: &[EntradaClassificacao],
    ) -> Vec<Result<ResultadoClassificacao, String>> {
        entradas.iter().map(|e| self.classificar(e)).collect()
    }

    /// Depois de montar a IA (início do processamento, p. ex. após um reinício): reconcilia o que
    /// ficou em voo no Hub. Devolve uma linha de resumo para o log, ou `None` se não se aplica.
    fn reconciliar(&self) -> Option<String> {
        None
    }

    /// A fila do DAG foi cancelada: pede ao Hub o cancelamento dos jobs que ficaram pendentes.
    /// Devolve quantos pedidos foram aceitos.
    fn cancelar_pendentes(&self) -> usize {
        0
    }
}

/// IA indisponível.
#[derive(Debug, Clone)]
pub struct IaIndisponivel {
    pub motivo: String,
}

impl ClassificadorIa for IaIndisponivel {
    fn nome(&self) -> String {
        "indisponivel".into()
    }

    fn classificar(&self, _: &EntradaClassificacao) -> Result<ResultadoClassificacao, String> {
        Err(self.motivo.clone())
    }
}

/// IA real: `dag_biblio_ia::Classificador` (Ollama ou llama-server em loopback; ou o IA Hub).
pub struct IaLocal {
    inner: Classificador,
    nome: String,
    /// Provedor Hub (a reconciliação e o cancelamento de jobs só fazem sentido nele).
    hub: bool,
}

impl std::fmt::Debug for IaLocal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IaLocal")
            .field("nome", &self.nome)
            .field("hub", &self.hub)
            .finish()
    }
}

/// Perfil de modelo de um papel no modo Hub: protocolo OpenAI no LiteLLM; o nome é o id da
/// Capacidade; as chaves vêm das variáveis de ambiente nomeadas na configuração.
fn perfil_hub(cfg: &ConfigBiblioteca, capacidade: &str, papel: PapelModelo) -> PerfilModelo {
    let h = &cfg.ia.hub;
    let multimodal = h.multimodal && cfg.ia.usar_visao && papel == PapelModelo::Primario;
    let mut p = PerfilModelo::ollama(capacidade, multimodal, papel);
    p.endpoint.clone_from(&h.url_sincrono);
    p.backend = Backend::OpenAi;
    p.modo_saida = ModoSaida::JsonSchema;
    p.contexto = h.contexto;
    p.max_tokens_saida = h.max_tokens_saida;
    p.hub = Some(Box::new(PerfilHub {
        modo: match h.modo {
            ModoHub::Sincrono => ModoTransporteHub::Sincrono,
            ModoHub::Jobs => ModoTransporteHub::Jobs,
        },
        dominio_tailnet: Some(h.dominio_tailnet.clone()),
        url_jobs: Some(h.url_jobs.clone()),
        chave_env: Some(h.chave_env.clone()),
        chave_jobs_env: Some(h.chave_jobs_env.clone()),
        espera_jobs_s: Some(h.espera_jobs_s),
    }));
    p
}

impl IaLocal {
    /// Monta a partir da configuração (primário e, se houver, segundo parecer), lendo as chaves do
    /// modo Hub do ambiente do processo e sem registro persistente de jobs.
    ///
    /// # Errors
    /// Configuração inválida (endpoint fora do loopback e da Tailscale, chave do Hub ausente).
    pub fn da_config(cfg: &ConfigBiblioteca) -> Result<Self, String> {
        Self::da_config_com(cfg, &|n| std::env::var(n).ok(), None)
    }

    /// Como [`Self::da_config`], com a leitura das variáveis de ambiente e o registro de jobs
    /// injetáveis (o agente passa o registro do Catálogo; os testes, um falso).
    ///
    /// # Errors
    /// Configuração inválida (endpoint fora do loopback e da Tailscale, chave do Hub ausente). A
    /// mensagem cita o **nome** da variável, nunca o valor da chave.
    pub fn da_config_com(
        cfg: &ConfigBiblioteca,
        env: &dyn Fn(&str) -> Option<String>,
        registro: Option<Arc<dyn RegistroJobsHub>>,
    ) -> Result<Self, String> {
        let (modelos, nome) = if cfg.ia.provedor == ProvedorIa::Hub {
            let h = &cfg.ia.hub;
            let mut v = vec![perfil_hub(cfg, &h.modelo_primario, PapelModelo::Primario)];
            if let Some(s) = &h.modelo_secundario {
                v.push(perfil_hub(cfg, s, PapelModelo::Secundario));
            }
            (v, h.modelo_primario.clone())
        } else {
            (perfis_diretos(cfg), cfg.ia.modelo_primario.clone())
        };
        let ia_cfg = ConfigIa {
            modelos,
            ..ConfigIa::default()
        };
        let cliente = ConfigCliente {
            timeout: Duration::from_secs(cfg.ia.timeout_s.max(5)),
            ..ConfigCliente::default()
        };
        let mut inner = Classificador::da_config_com(&ia_cfg, &cliente, env, registro)
            .map_err(|e| e.to_string())?;
        if cfg.ia.provedor == ProvedorIa::Hub {
            inner.usar_visao = cfg.ia.usar_visao;
        }
        Ok(Self {
            inner,
            nome,
            hub: cfg.ia.provedor == ProvedorIa::Hub,
        })
    }
}

/// Perfis do modo direto (Ollama no loopback), como sempre foi.
fn perfis_diretos(cfg: &ConfigBiblioteca) -> Vec<PerfilModelo> {
    let mut primario = PerfilModelo::ollama(
        &cfg.ia.modelo_primario,
        cfg.ia.usar_visao,
        PapelModelo::Primario,
    );
    primario.endpoint.clone_from(&cfg.ia.endpoint);
    primario.backend = Backend::Ollama;
    let mut modelos = vec![primario];
    if let Some(s) = &cfg.ia.modelo_secundario {
        let mut p = PerfilModelo::ollama(s, false, PapelModelo::Secundario);
        p.endpoint.clone_from(&cfg.ia.endpoint);
        // Segundo parecer com contexto menor: cabe na VRAM junto dos outros programas. Se for
        // o mesmo modelo do primário, usa o mesmo contexto: o Ollama recarrega o modelo a cada
        // troca de `num_ctx` (medido no cerebro em 25/11: duas recargas por livro).
        p.contexto = if s == &cfg.ia.modelo_primario {
            modelos[0].contexto
        } else {
            4096
        };
        modelos.push(p);
    }
    // Qwen3 (e outros com "thinking") respondem direto no JSON Schema só com `think: false`.
    for m in &mut modelos {
        if m.nome.to_lowercase().starts_with("qwen3") {
            m.extras
                .insert("think".into(), serde_json::Value::Bool(false));
        }
    }
    modelos
}

impl ClassificadorIa for IaLocal {
    fn nome(&self) -> String {
        self.nome.clone()
    }

    fn classificar(
        &self,
        entrada: &EntradaClassificacao,
    ) -> Result<ResultadoClassificacao, String> {
        // `classificar` nunca entra em pânico nem devolve erro: falhas viram revisão humana.
        Ok(self.inner.classificar(entrada))
    }

    fn classificar_lote(
        &self,
        entradas: &[EntradaClassificacao],
    ) -> Vec<Result<ResultadoClassificacao, String>> {
        self.inner
            .classificar_lote(entradas)
            .into_iter()
            .map(Ok)
            .collect()
    }

    fn reconciliar(&self) -> Option<String> {
        self.hub
            .then(|| self.inner.primario.reconciliar_hub())
            .flatten()
            .map(|r| r.resumo())
    }

    fn cancelar_pendentes(&self) -> usize {
        if self.hub {
            self.inner.primario.cancelar_pendentes_hub()
        } else {
            0
        }
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    fn cfg_hub(modo: ModoHub) -> ConfigBiblioteca {
        let mut c = ConfigBiblioteca::default();
        c.ia.ativa = true;
        c.ia.provedor = ProvedorIa::Hub;
        c.ia.hub.modo = modo;
        c.ia.hub.modelo_secundario = Some("llm-forte".into());
        c
    }

    fn com_chaves(n: &str) -> Option<String> {
        match n {
            "IA_HUB_CHAVE" => Some("sk-so-no-ambiente".into()),
            "IA_HUB_CHAVE_JOBS" => Some("ihk_so-no-ambiente".into()),
            _ => None,
        }
    }

    #[test]
    fn hub_sem_chave_e_indisponivel_e_a_mensagem_so_cita_o_nome_da_variavel() {
        for modo in [ModoHub::Sincrono, ModoHub::Jobs] {
            let e = IaLocal::da_config_com(&cfg_hub(modo), &|_| None, None).unwrap_err();
            let var = if modo == ModoHub::Sincrono {
                "IA_HUB_CHAVE"
            } else {
                "IA_HUB_CHAVE_JOBS"
            };
            assert!(e.contains(var), "{e}");
        }
        let e = IaLocal::da_config_com(&cfg_hub(ModoHub::Sincrono), &|_| Some("  ".into()), None)
            .unwrap_err();
        assert!(
            e.contains("IA_HUB_CHAVE"),
            "chave só com espaços vale como ausente: {e}"
        );
    }

    #[test]
    fn hub_com_chave_monta_os_dois_papeis_sem_visao() {
        for modo in [ModoHub::Sincrono, ModoHub::Jobs] {
            let ia = IaLocal::da_config_com(&cfg_hub(modo), &com_chaves, None).unwrap();
            assert_eq!(ia.nome(), "llm-rapido");
            assert!(ia.inner.primario.perfil().hub.is_some());
            assert!(
                !ia.inner.primario.perfil().multimodal,
                "sem Capacidade de visão"
            );
            assert_eq!(
                ia.inner.secundario.as_ref().unwrap().perfil().nome,
                "llm-forte"
            );
            assert_eq!(ia.inner.primario.usa_jobs(), modo == ModoHub::Jobs);
            assert!(!format!("{ia:?}{:?}", ia.inner.primario.config()).contains("so-no-ambiente"));
        }
    }

    #[test]
    fn hub_com_endereco_publico_e_recusado() {
        let mut c = cfg_hub(ModoHub::Sincrono);
        c.ia.hub.url_sincrono = "http://8.8.8.8:4000/v1".into();
        assert!(IaLocal::da_config_com(&c, &com_chaves, None).is_err());
        let mut c = cfg_hub(ModoHub::Jobs);
        c.ia.hub.url_jobs = "http://exemplo.com:8010".into();
        assert!(IaLocal::da_config_com(&c, &com_chaves, None).is_err());
    }

    #[test]
    fn modo_direto_continua_igual_e_ignora_o_bloco_hub() {
        let mut c = ConfigBiblioteca::default();
        c.ia.modelo_secundario = Some("qwen3:14b".into());
        // Sem chave alguma no ambiente: o direto nem olha para o Hub.
        let ia = IaLocal::da_config_com(&c, &|_| None, None).unwrap();
        assert_eq!(ia.nome(), "gemma3:12b");
        assert!(ia.inner.primario.perfil().hub.is_none());
        assert_eq!(ia.inner.primario.perfil().backend, Backend::Ollama);
        assert_eq!(
            ia.inner.primario.perfil().endpoint,
            "http://127.0.0.1:11434"
        );
        assert_eq!(
            ia.inner.secundario.as_ref().unwrap().perfil().contexto,
            4096
        );
        assert!(ia.reconciliar().is_none());
        assert_eq!(ia.cancelar_pendentes(), 0);
    }
}
