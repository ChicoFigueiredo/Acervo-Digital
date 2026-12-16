//! Guardados no agente (ADR 0010): despacha `Comando::Guardados`, liga o serviço ao Cofre (cookies
//! cifrados) e à Lixeira do Volume (remover = mover, nunca apagar).
//!
//! O agente é o escritor único: o serviço roda sobre a conexão do próprio agente e só ele cria
//! arquivos, e só dentro da Pasta dos Guardados (`dag-guardados/src/pasta.rs`). A Chave
//! `guardados` pausada congela `Processar`; a fila persiste no Catálogo.

use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use dag_core::{AcaoGuardados, Comando, DadosGuardados, Resposta};
use dag_guardados::servico::{CHAVE_GUARDADOS, CHAVE_IA};
use dag_guardados::{
    Cifrador, Config, Dependencias, Estagios, Lixeira, Servico, SugestorDeTags, SugestorIa,
};
use dag_scanner::Cofre;
use dag_store::guardados as db;
use dag_store::guardados_falantes as vozes;
use dag_store::lixeira::{Candidato, SituacaoMarca};

use crate::agente::{Agente, agora};
use crate::cofre::CofreLazy;
use crate::erro::ErroAgente;
use crate::lixeira::{Dispositivos, fs as porta};

/// O comando é dos Guardados?
#[must_use]
pub(crate) fn e_guardados(c: &Comando) -> bool {
    matches!(c, Comando::Guardados { .. })
}

/// Ações que só leem o Catálogo (valem sem a trava de escritor).
#[must_use]
pub(crate) fn somente_leitura_guardados(c: &Comando) -> bool {
    matches!(
        c,
        Comando::Guardados {
            acao: AcaoGuardados::Listar { .. }
                | AcaoGuardados::Buscar { .. }
                | AcaoGuardados::Detalhar { .. }
                | AcaoGuardados::ConfigObter
                | AcaoGuardados::CookiesListar
                | AcaoGuardados::Alertas
                | AcaoGuardados::Fila
                | AcaoGuardados::TagsConhecidas
                | AcaoGuardados::FalantesListar { .. }
                | AcaoGuardados::FalantesSugeridos { .. }
                | AcaoGuardados::Captura { .. }
        }
    )
}

/// `Processar` pode levar horas (downloads e Transcrição): é trabalho de fila.
#[must_use]
pub(crate) fn e_trabalho_longo_guardados(c: &Comando) -> bool {
    matches!(
        c,
        Comando::Guardados {
            acao: AcaoGuardados::Processar { .. }
        }
    )
}

fn dados(d: DadosGuardados) -> Result<Resposta, ErroAgente> {
    Ok(Resposta::Guardados { dados: d })
}

fn ok(m: impl Into<String>) -> Result<Resposta, ErroAgente> {
    dados(DadosGuardados::Ok { mensagem: m.into() })
}

/// O Cofre de Senhas do agente cifra os cookies (mesma chave, no keyring do sistema).
impl Cifrador for CofreLazy {
    fn disponivel(&self) -> bool {
        Cofre::disponivel(self)
    }
    fn cifrar(&self, texto: &str) -> Option<Vec<u8>> {
        Cofre::cifrar(self, texto)
    }
    fn decifrar(&self, blob: &[u8]) -> Option<String> {
        Cofre::decifrar(self, blob)
    }
}

/// Move arquivos da Pasta dos Guardados para a `DAG-Lixeira` do Volume deles, pela mesma porta
/// de `rename` sem sobrescrever dos arquivos catalogados (ADR 0005).
pub(crate) struct LixeiraDoVolume {
    /// Pontos de montagem conhecidos (o de caminho mais longo que contém o arquivo é o Volume).
    montagens: Vec<Vec<u8>>,
    disp: Arc<dyn Dispositivos>,
}

impl LixeiraDoVolume {
    pub(crate) fn nova(montagens: Vec<Vec<u8>>, disp: Arc<dyn Dispositivos>) -> Self {
        Self { montagens, disp }
    }

    /// Ponto de montagem do arquivo: o mais específico dos conhecidos; sem nenhum, sobe pelas
    /// pastas até o `st_dev` mudar.
    fn montagem_de(&self, arquivo: &Path) -> Result<Vec<u8>, String> {
        let bytes = arquivo.as_os_str().as_bytes();
        let conhecido = self
            .montagens
            .iter()
            .filter(|m| {
                bytes.starts_with(m)
                    && (m.as_slice() == b"/" || bytes.get(m.len()).is_none_or(|b| *b == b'/'))
            })
            .max_by_key(|m| m.len());
        if let Some(m) = conhecido {
            return Ok(m.clone());
        }
        let mut atual: PathBuf = arquivo
            .parent()
            .ok_or_else(|| "arquivo sem pasta".to_string())?
            .to_path_buf();
        let dev = std::fs::metadata(&atual).map_err(|e| e.to_string())?.dev();
        while let Some(pai) = atual.parent() {
            match std::fs::metadata(pai) {
                Ok(m) if m.dev() == dev => atual = pai.to_path_buf(),
                _ => break,
            }
        }
        Ok(atual.as_os_str().as_bytes().to_vec())
    }
}

impl Lixeira for LixeiraDoVolume {
    fn mover(&self, arquivo: &Path) -> Result<PathBuf, String> {
        let md = std::fs::symlink_metadata(arquivo).map_err(|e| e.to_string())?;
        let ns = |s: i64, n: i64| s.saturating_mul(1_000_000_000).saturating_add(n);
        let c = Candidato {
            id: 0,
            volume_id: 0,
            volume_nome: "Guardados".into(),
            path_raw: arquivo.as_os_str().as_bytes().to_vec(),
            montagem_raw: self.montagem_de(arquivo)?,
            dev: Some(md.dev()),
            ino: Some(md.ino()),
            bytes: md.size(),
            mtime_ns: Some(ns(md.mtime(), md.mtime_nsec())),
            ctime_ns: Some(ns(md.ctime(), md.ctime_nsec())),
            hard_link: false,
            na_lixeira: false,
            origem_raw: None,
            marca: SituacaoMarca::Nenhuma,
            unica_copia: false,
            hash: None,
        };
        let m = porta::mover_para_lixeira(&c, self.disp.as_ref()).map_err(|e| e.mensagem())?;
        Ok(PathBuf::from(std::ffi::OsStr::from_bytes(&m.destino)))
    }
}

/// Sugestor que não pode rodar: cada pedido devolve o motivo.
struct SugestorIndisponivel(String);

impl SugestorDeTags for SugestorIndisponivel {
    fn sugerir(
        &self,
        _: &dag_guardados::EntradaSugestao,
    ) -> Result<Vec<String>, dag_guardados::ErroSugestao> {
        Err(dag_guardados::ErroSugestao(self.0.clone()))
    }
}

fn lista_de_falantes(v: &[(String, String)]) -> String {
    v.iter()
        .map(|(r, n)| format!("{r} = {n}"))
        .collect::<Vec<_>>()
        .join(", ")
}

impl Agente {
    /// Dependências reais dos Guardados, a partir da configuração.
    fn dependencias_guardados(&self, cfg: &Config) -> Result<Dependencias, ErroAgente> {
        let montagens = self
            .volumes_do_sistema()?
            .into_iter()
            .flat_map(|v| v.pontos_de_montagem)
            .collect();
        let lixeira = LixeiraDoVolume::nova(montagens, Arc::clone(&self.dispositivos));
        let mut deps = Dependencias::da_config(
            cfg,
            Some(Arc::clone(&self.cofre) as Arc<dyn Cifrador>),
            Some(Arc::new(lixeira)),
        );
        if cfg.ia_hub {
            deps.sugestor = self.sugestor_pelo_hub(cfg);
        }
        Ok(deps)
    }

    /// Tags Sugeridas pelo IA Hub (`ia_hub`), com a URL e a chave que a Biblioteca já usa
    /// (`ia.hub` e o Cofre). Sem chave ou com URL inválida, o sugestor devolve o motivo como
    /// erro: a etapa fica pendente e o motivo aparece, como quando a IA está fora do ar.
    fn sugestor_pelo_hub(&self, cfg: &Config) -> Option<Arc<dyn SugestorDeTags>> {
        let capacidade = cfg.ia_modelo.as_deref()?;
        let conn = self.catalogo.armazem().conexao();
        let url = crate::biblioteca::ler_config(conn)
            .ia
            .hub
            .map_or_else(|| dag_core::ConfigIaHub::default().url, |h| h.url);
        let pronto = crate::biblioteca::chave_hub(conn, self.cofre.as_ref())
            .ok_or_else(|| "sem a chave do IA Hub no Cofre: guarde-a com `ia.hub.chave`".to_owned())
            .and_then(|chave| SugestorIa::do_hub(&url, capacidade, chave).map_err(|e| e.0));
        Some(match pronto {
            Ok(s) => Arc::new(s),
            Err(motivo) => Arc::new(SugestorIndisponivel(motivo)),
        })
    }

    /// Despacha `Comando::Guardados`.
    pub(crate) fn executar_guardados(&mut self, comando: Comando) -> Result<Resposta, ErroAgente> {
        let Comando::Guardados { acao } = comando else {
            return Err(ErroAgente::NaoImplementado(0));
        };
        let conn = self.catalogo.armazem().conexao();
        let agora = agora();
        match acao {
            AcaoGuardados::Listar {
                estado,
                tag,
                limite,
            } => dados(DadosGuardados::Lista {
                itens: db::listar(
                    conn,
                    estado,
                    tag.as_deref(),
                    limite.unwrap_or(50).clamp(1, 1000),
                )?,
            }),
            AcaoGuardados::Buscar { termo, limite } => dados(DadosGuardados::Busca {
                achados: db::buscar(conn, &termo, limite.unwrap_or(20).clamp(1, 200))?,
            }),
            AcaoGuardados::Detalhar { id } => {
                let g = db::obter(conn, id)?.ok_or_else(|| {
                    ErroAgente::NaoEncontrado(format!("Guardado {id} não existe"))
                })?;
                dados(DadosGuardados::Guardado {
                    guardado: Box::new(g),
                })
            }
            AcaoGuardados::ConfigObter => {
                let cfg = Config::ler(conn)?;
                dados(DadosGuardados::Config {
                    config: cfg.info(!db::chave_liberada(conn, CHAVE_GUARDADOS)?),
                })
            }
            AcaoGuardados::ConfigDefinir { alteracoes } => {
                let mut cfg = Config::ler(conn)?;
                cfg.aplicar(&alteracoes)?;
                cfg.gravar(conn)?;
                dados(DadosGuardados::Config {
                    config: cfg.info(!db::chave_liberada(conn, CHAVE_GUARDADOS)?),
                })
            }
            AcaoGuardados::CookiesListar => dados(DadosGuardados::Cookies {
                plataformas: db::plataformas_com_cookies(conn)?,
            }),
            AcaoGuardados::Fila => {
                let cfg = Config::ler(conn)?;
                let pausada = !db::chave_liberada(conn, CHAVE_GUARDADOS)?;
                let ia_livre = cfg.ia_modelo.is_some() && db::chave_liberada(conn, CHAVE_IA)?;
                let mut fila = db::contar_fila(
                    conn,
                    agora,
                    cfg.transcricao_url.is_some(),
                    ia_livre,
                    cfg.diarizacao_url.is_some(),
                    Estagios::captura_possivel(&cfg),
                )?;
                fila.ligado = cfg.ligado();
                fila.pausada = pausada;
                if !fila.ligado || pausada {
                    fila.prontos_agora = 0;
                }
                dados(DadosGuardados::Fila { fila })
            }
            AcaoGuardados::TagsConhecidas => dados(DadosGuardados::Tags {
                tags: db::tags_conhecidas(conn, 500)?,
            }),
            AcaoGuardados::Alertas => dados(DadosGuardados::Alertas {
                alertas: db::alertas_abertos(conn)?,
            }),
            AcaoGuardados::FalantesListar { id } => {
                let estado = vozes::estado_falantes(conn, id)?.ok_or_else(|| {
                    ErroAgente::NaoEncontrado(format!("Guardado {id} não existe"))
                })?;
                dados(DadosGuardados::Falantes {
                    guardado_id: id,
                    estado,
                    falantes: vozes::listar_falantes(conn, id)?,
                })
            }
            AcaoGuardados::FalantesSugeridos { limite } => {
                dados(DadosGuardados::FalantesSugeridos {
                    itens: vozes::sugestoes_pendentes(conn, limite.unwrap_or(50).clamp(1, 500))?,
                })
            }
            AcaoGuardados::Captura { id } => {
                let captura = vozes::captura_info(conn, id)?.ok_or_else(|| {
                    ErroAgente::NaoEncontrado(format!("Guardado {id} não existe"))
                })?;
                dados(DadosGuardados::Captura { captura })
            }
            AcaoGuardados::Chave { pausada } => {
                db::definir_chave(conn, CHAVE_GUARDADOS, pausada)?;
                ok(if pausada {
                    "Chave dos Guardados pausada: a fila fica guardada"
                } else {
                    "Chave dos Guardados religada"
                })
            }
            AcaoGuardados::CookiesRemover { plataforma } => {
                let havia = db::remover_cookies(conn, plataforma.trim().to_lowercase().as_str())?;
                ok(if havia {
                    format!("Cookies de {plataforma} removidos")
                } else {
                    format!("Não havia cookies de {plataforma}")
                })
            }
            outra => {
                let cfg = Config::ler(conn)?;
                if !cfg.ligado() {
                    return Err(dag_guardados::ErroGuardados::Desligado.into());
                }
                let deps = self.dependencias_guardados(&cfg)?;
                let estagios = Estagios::da_config(&cfg);
                let s = Servico::novo(self.catalogo.armazem().conexao(), cfg, deps)?
                    .com_estagios(estagios);
                Self::guardados_com_servico(&s, outra, agora)
            }
        }
    }

    fn guardados_com_servico(
        s: &Servico<'_>,
        acao: AcaoGuardados,
        agora: i64,
    ) -> Result<Resposta, ErroAgente> {
        match acao {
            AcaoGuardados::Adicionar { url, texto, tags } => {
                let r = s.adicionar(&url, &texto, &tags, None, agora)?;
                dados(DadosGuardados::Guardado {
                    guardado: Box::new(s.detalhar(r.id)?),
                })
            }
            AcaoGuardados::Receber {
                envio_id,
                url,
                texto,
                tags,
                origem_texto,
                compartilhado_em,
                arquivo,
            } => {
                let (arquivo, ocr_texto, capturado_em) = match arquivo {
                    Some(e) => (Some(e.arquivo), e.ocr_texto, e.capturado_em),
                    None => (None, None, None),
                };
                let r = s.receber(
                    &dag_guardados::Envio {
                        id: envio_id,
                        url,
                        texto,
                        tags,
                        origem_texto,
                        compartilhado_em,
                        arquivo,
                        ocr_texto,
                        capturado_em,
                    },
                    agora,
                )?;
                dados(DadosGuardados::Recebido {
                    id: r.id,
                    novo: r.novo,
                    ja_recebido: r.ja_recebido,
                    subpasta: r.subpasta,
                    arquivo_pendente: r.arquivo_pendente,
                    pasta_raiz: Some(s.pasta().raiz().to_string_lossy().into_owned()),
                })
            }
            AcaoGuardados::ArquivoRecebido { id, nome_gravado } => {
                s.arquivo_recebido(id, &nome_gravado, agora)?;
                ok(format!("Arquivo do Guardado {id} registrado"))
            }
            AcaoGuardados::ReprocessarMetadados { limite, todos } => {
                let lidos = s.reprocessar_metadados(
                    limite.unwrap_or(1000).clamp(1, 100_000),
                    todos,
                    agora,
                )?;
                dados(DadosGuardados::Reprocessado { lidos })
            }
            AcaoGuardados::TagsAdicionar { id, tags } => {
                let n = s.adicionar_tags(id, &tags)?;
                ok(format!("{n} Tag(s) nova(s)"))
            }
            AcaoGuardados::TagsAceitar { id, tags } => {
                let v = s.aceitar_tags(id, &tags, agora)?;
                ok(format!("Aceitas: {}", v.join(", ")))
            }
            AcaoGuardados::TagsRecusar { id, tags } => {
                let v = s.recusar_tags(id, &tags, agora)?;
                ok(format!("Recusadas: {}", v.join(", ")))
            }
            AcaoGuardados::FalantesNomear { id, rotulo, nome } => {
                s.nomear_falante(id, &rotulo, &nome, agora)?;
                ok(if nome.trim().is_empty() {
                    format!("{rotulo} do Guardado {id} ficou sem nome")
                } else {
                    format!("{rotulo} do Guardado {id} agora é {}", nome.trim())
                })
            }
            AcaoGuardados::FalantesAceitar { id, rotulos, nome } => {
                let v = s.aceitar_falantes(id, &rotulos, nome.as_deref(), agora)?;
                ok(format!("Aceitos: {}", lista_de_falantes(&v)))
            }
            AcaoGuardados::FalantesRecusar { id, rotulos, nome } => {
                let v = s.recusar_falantes(id, &rotulos, nome.as_deref(), agora)?;
                ok(format!("Recusados: {}", lista_de_falantes(&v)))
            }
            AcaoGuardados::Processar { limite } => dados(DadosGuardados::Processado {
                resumo: s.processar(agora, limite.unwrap_or(20).clamp(1, 1000))?,
            }),
            AcaoGuardados::Retentar { id } => {
                s.retentar(id, agora)?;
                ok(format!("Guardado {id} agendado para tentar de novo agora"))
            }
            AcaoGuardados::Remover { id } => {
                let n = s.remover(id)?;
                ok(format!(
                    "{n} arquivo(s) movido(s) para a Lixeira do Volume; nada foi apagado"
                ))
            }
            AcaoGuardados::CookiesDefinir {
                plataforma,
                conteudo,
            } => {
                let n = s.definir_cookies(&plataforma, &conteudo, agora)?;
                ok(format!(
                    "Cookies de {plataforma} guardados (cifrados); {n} Guardado(s) reagendado(s)"
                ))
            }
            _ => Err(ErroAgente::NaoImplementado(0)),
        }
    }
}
