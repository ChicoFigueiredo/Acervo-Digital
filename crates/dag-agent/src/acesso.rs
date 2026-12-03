//! Acesso Direto no agente (ADR 0014): despacha `Comando::Acesso` (as escritas passam pelo
//! escritor único, ADR 0004), mantém o índice da Busca do Acervo em lotes e sobe o servidor HTTP
//! só de leitura de `dag-acesso` ao lado dos outros laços.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use dag_acesso::token::{aleatorios, hex, sha256};
use dag_acesso::{Contexto, Escritor, ServidorHttp};
use dag_core::{AcaoAcesso, Comando, ConfigAcessoInfo, DadosAcesso, PORTA_PADRAO, Resposta};
use dag_scanner::Cofre;
use dag_store::{acervo, acesso as db, configuracao};
use rusqlite::Connection;

use crate::agente::{Agente, agora};
use crate::cofre::CofreLazy;
use crate::erro::ErroAgente;
use crate::hub::FonteHub;

const CHAVE_CONFIG: &str = "acesso.config";
const CHAVE_SEGREDO: &str = "acesso.segredo";
/// Itens por lote do índice: transação curta, para não segurar o escritor.
const LOTE_INDICE: u32 = 1000;
/// Alfabeto dos códigos de pareamento: maiúsculas e dígitos sem ambíguos (sem 0, 1, I, L, O).
const ALFABETO_CODIGO: &[u8; 31] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

#[must_use]
pub(crate) fn e_acesso(c: &Comando) -> bool {
    matches!(c, Comando::Acesso { .. })
}

/// Ações que só leem o Catálogo.
#[must_use]
pub(crate) fn somente_leitura_acesso(c: &Comando) -> bool {
    matches!(
        c,
        Comando::Acesso {
            acao: AcaoAcesso::Aparelhos | AcaoAcesso::RaizesPrivadas | AcaoAcesso::Buscar { .. }
        }
    )
}

fn dados(d: DadosAcesso) -> Result<Resposta, ErroAgente> {
    Ok(Resposta::Acesso { dados: d })
}

fn invalido<T>(e: db::ErroAcesso) -> Result<T, ErroAgente> {
    match e {
        db::ErroAcesso::Invalido(m) => Err(ErroAgente::Invalido(m)),
        outro => Err(ErroAgente::Invalido(outro.to_string())),
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct ConfigSalva {
    ligado: bool,
    porta: u16,
    base_url: Option<String>,
}

impl Default for ConfigSalva {
    fn default() -> Self {
        Self {
            ligado: true,
            porta: PORTA_PADRAO,
            base_url: None,
        }
    }
}

/// Lê a configuração do Acesso Direto (ausente = ligado na porta padrão).
///
/// # Errors
/// Falha do SQLite.
pub(crate) fn ler_config(conn: &Connection) -> Result<ConfigAcessoInfo, ErroAgente> {
    let c: ConfigSalva = configuracao::ler(conn, CHAVE_CONFIG)?
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    Ok(ConfigAcessoInfo {
        ligado: c.ligado,
        porta: c.porta,
        base_url: c.base_url,
    })
}

/// 8 caracteres, sorteados sem viés (rejeita os bytes que sobram da divisão por 31).
fn codigo_novo() -> String {
    let mut c = String::with_capacity(8);
    while c.len() < 8 {
        for b in aleatorios::<16>() {
            if b < 248 && c.len() < 8 {
                c.push(ALFABETO_CODIGO[usize::from(b) % 31] as char);
            }
        }
    }
    c
}

impl Agente {
    /// Despacha `Comando::Acesso`.
    pub(crate) fn executar_acesso(&mut self, comando: Comando) -> Result<Resposta, ErroAgente> {
        let Comando::Acesso { acao } = comando else {
            return Err(ErroAgente::NaoImplementado(0));
        };
        let conn = self.catalogo.armazem().conexao();
        let agora = agora();
        match acao {
            AcaoAcesso::Parear => {
                let codigo = codigo_novo();
                let expira_em =
                    db::criar_codigo(conn, &sha256(codigo.as_bytes()), agora).or_else(invalido)?;
                dados(DadosAcesso::Codigo {
                    codigo,
                    expira_em,
                    config: ler_config(conn)?,
                })
            }
            AcaoAcesso::Consumir {
                codigo_hash,
                aparelho_id,
                nome,
                chave_hash,
            } => {
                let (Some(ch), Some(kh)) = (de_hex32(&codigo_hash), de_hex32(&chave_hash)) else {
                    return Err(ErroAgente::Invalido("hash inválido".into()));
                };
                if db::parear(conn, &ch, &aparelho_id, &nome, &kh, agora).or_else(invalido)? {
                    dados(DadosAcesso::Pareado { aparelho_id })
                } else {
                    Ok(Resposta::Erro {
                        codigo: "pareamento_invalido".into(),
                        mensagem: "código errado, vencido ou já usado".into(),
                    })
                }
            }
            AcaoAcesso::Aparelhos => dados(DadosAcesso::Aparelhos {
                itens: db::listar_aparelhos(conn)
                    .or_else(invalido)?
                    .into_iter()
                    .map(|a| dag_core::AparelhoInfo {
                        id: a.id,
                        nome: a.nome,
                        criado_em: a.criado_em,
                        revogado_em: a.revogado_em,
                    })
                    .collect(),
            }),
            AcaoAcesso::Revogar { aparelho_id } => {
                if db::revogar_aparelho(conn, &aparelho_id, agora).or_else(invalido)? {
                    dados(DadosAcesso::Ok {
                        mensagem: format!("{aparelho_id} revogado"),
                    })
                } else {
                    Err(ErroAgente::NaoEncontrado(format!(
                        "aparelho {aparelho_id} não existe ou já foi revogado"
                    )))
                }
            }
            AcaoAcesso::Config {
                ligado,
                porta,
                base_url,
            } => {
                let mut c: ConfigSalva = configuracao::ler(conn, CHAVE_CONFIG)?
                    .and_then(|t| serde_json::from_str(&t).ok())
                    .unwrap_or_default();
                let mudou = ligado.is_some() || porta.is_some() || base_url.is_some();
                if let Some(l) = ligado {
                    c.ligado = l;
                }
                if let Some(p) = porta {
                    if p == 0 {
                        return Err(ErroAgente::Invalido("porta 0 não vale".into()));
                    }
                    c.porta = p;
                }
                if let Some(u) = base_url {
                    let u = u.trim().trim_end_matches('/').to_string();
                    if !u.is_empty() && !u.starts_with("https://") {
                        return Err(ErroAgente::Invalido("a baseUrl deve ser https".into()));
                    }
                    c.base_url = (!u.is_empty()).then_some(u);
                }
                if mudou {
                    configuracao::gravar(
                        conn,
                        CHAVE_CONFIG,
                        &serde_json::to_string(&c).unwrap_or_default(),
                    )?;
                }
                dados(DadosAcesso::Config {
                    config: ler_config(conn)?,
                })
            }
            AcaoAcesso::RaizesPrivadas => dados(raizes(conn)?),
            AcaoAcesso::MarcarRaizPrivada { caminho } => {
                db::marcar_raiz_privada(conn, caminho.as_bytes(), agora).or_else(invalido)?;
                dados(raizes(conn)?)
            }
            AcaoAcesso::DesmarcarRaizPrivada { caminho } => {
                if !db::desmarcar_raiz_privada(conn, caminho.as_bytes()).or_else(invalido)? {
                    return Err(ErroAgente::NaoEncontrado(format!(
                        "{caminho} não é uma Raiz Privada"
                    )));
                }
                dados(raizes(conn)?)
            }
            AcaoAcesso::IndexarLote { limite } => dados(DadosAcesso::Indice {
                progresso: acervo::indexar_lote(conn, limite.clamp(1, 20_000)).or_else(invalido)?,
            }),
            AcaoAcesso::GarantirSegredo => {
                let msg = if configuracao::ler(conn, CHAVE_SEGREDO)?.is_some() {
                    "segredo já existe"
                } else if let Some(blob) =
                    Cofre::cifrar(self.cofre.as_ref(), &hex(&aleatorios::<32>()))
                {
                    configuracao::gravar(conn, CHAVE_SEGREDO, &hex(&blob))?;
                    "segredo criado"
                } else {
                    "Cofre indisponível: segredo só da execução"
                };
                dados(DadosAcesso::Ok {
                    mensagem: msg.into(),
                })
            }
            AcaoAcesso::Buscar { termo, limite } => {
                let p = acervo::buscar(conn, &termo, &[], limite.unwrap_or(20) as usize, 0)
                    .or_else(invalido)?;
                dados(DadosAcesso::Busca { achados: p.achados })
            }
        }
    }
}

fn raizes(conn: &Connection) -> Result<DadosAcesso, ErroAgente> {
    Ok(DadosAcesso::Raizes {
        itens: db::raizes_privadas(conn)
            .or_else(invalido)?
            .into_iter()
            .map(|r| dag_core::RaizPrivadaInfo {
                volume_id: r.volume_id,
                caminho: r.path_display,
                marcada_em: r.marcada_em,
            })
            .collect(),
    })
}

fn de_hex32(h: &str) -> Option<[u8; 32]> {
    if h.len() != 64 || !h.is_ascii() {
        return None;
    }
    let mut o = [0u8; 32];
    for (i, b) in o.iter_mut().enumerate() {
        *b = u8::from_str_radix(&h[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(o)
}

// ------------------------------------------------------------------------- servidor e índice

struct EscritorDoAgente(Arc<dyn FonteHub>);

impl Escritor for EscritorDoAgente {
    fn executar(&self, acao: AcaoAcesso) -> Result<DadosAcesso, (String, String)> {
        match self.0.executar(Comando::Acesso { acao }) {
            Resposta::Acesso { dados } => Ok(dados),
            Resposta::Erro { codigo, mensagem } => Err((codigo, mensagem)),
            _ => Err(("inesperado".into(), "resposta inesperada do agente".into())),
        }
    }
}

/// O servidor HTTP e o laço do índice, vivos enquanto este valor existir.
#[derive(Debug)]
pub(crate) struct Acesso {
    servidor: Option<ServidorHttp>,
    indexador: Option<std::thread::JoinHandle<()>>,
}

impl Acesso {
    /// Para de aceitar conexões (só o fio que aceita é juntado).
    pub(crate) fn parar_servidor(&mut self) {
        if let Some(mut s) = self.servidor.take() {
            s.parar();
        }
    }

    /// O laço do índice olha `encerrando` a cada 250 ms, mas pode estar num lote ou numa escrita
    /// do escritor: espera só até `fim`.
    pub(crate) fn encerrar(&mut self, fim: std::time::Instant) {
        self.parar_servidor();
        if let Some(t) = self.indexador.take() {
            crate::servidor::juntar_ate(t, fim, "índice do Acesso Direto");
        }
    }
}

/// Segredo do HMAC: o guardado (cifrado) ou, sem Cofre, um só desta execução.
fn segredo(catalogo: &Path, cofre: &CofreLazy) -> [u8; 32] {
    let guardado =
        Connection::open_with_flags(catalogo, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .ok()
            .and_then(|c| configuracao::ler(&c, CHAVE_SEGREDO).ok().flatten())
            .and_then(|h| {
                let blob: Vec<u8> = (0..h.len() / 2)
                    .map(|i| u8::from_str_radix(h.get(2 * i..2 * i + 2)?, 16).ok())
                    .collect::<Option<_>>()?;
                Cofre::decifrar(cofre, &blob)
            })
            .and_then(|claro| de_hex32(&claro));
    guardado.unwrap_or_else(aleatorios::<32>)
}

/// Sobe o Acesso Direto. `porta` substitui a configurada (testes usam 0). Sem servidor (desligado
/// ou porta ocupada) o índice continua sendo mantido: a Busca do Acervo pelo Gateway usa o mesmo.
pub(crate) fn iniciar(
    fonte: &Arc<dyn FonteHub>,
    catalogo: &Path,
    cofre: &Arc<CofreLazy>,
    porta: Option<u16>,
) -> Acesso {
    let escritor: Arc<dyn Escritor> = Arc::new(EscritorDoAgente(Arc::clone(fonte)));
    let config = match fonte.consultar(Comando::Acesso {
        acao: AcaoAcesso::Config {
            ligado: None,
            porta: None,
            base_url: None,
        },
    }) {
        Some(Resposta::Acesso {
            dados: DadosAcesso::Config { config },
        }) => config,
        _ => ConfigAcessoInfo {
            ligado: true,
            porta: PORTA_PADRAO,
            base_url: None,
        },
    };
    let servidor = if config.ligado {
        let _ = escritor.executar(AcaoAcesso::GarantirSegredo);
        let ctx = Arc::new(Contexto::novo(
            PathBuf::from(catalogo),
            Arc::clone(&escritor),
            segredo(catalogo, cofre),
            env!("CARGO_PKG_VERSION"),
        ));
        let ende = SocketAddr::new(
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            porta.unwrap_or(config.porta),
        );
        match dag_acesso::iniciar(ctx, ende) {
            Ok(s) => {
                eprintln!("agente: Acesso Direto em http://{}", s.endereco());
                Some(s)
            }
            Err(e) => {
                eprintln!("agente: Acesso Direto não subiu em {ende}: {e}");
                None
            }
        }
    } else {
        None
    };
    let f = Arc::clone(fonte);
    let indexador = std::thread::Builder::new()
        .name("dag-agente-acesso-indice".into())
        .spawn(move || laco_indice(f.as_ref()))
        .ok();
    Acesso {
        servidor,
        indexador,
    }
}

/// Drena a fila e faz o preenchimento inicial em lotes; ocioso, confere a cada 30 s.
fn laco_indice(f: &dyn FonteHub) {
    let dormir = |s: u64| {
        for _ in 0..s * 4 {
            if f.encerrando() {
                return;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
    };
    dormir(5);
    while !f.encerrando() {
        let r = f.executar(Comando::Acesso {
            acao: AcaoAcesso::IndexarLote {
                limite: LOTE_INDICE,
            },
        });
        match r {
            Resposta::Acesso {
                dados: DadosAcesso::Indice { progresso },
            } if progresso.processados > 0 => {
                // Respira entre lotes: outras escritas furam a fila do escritor.
                std::thread::sleep(Duration::from_millis(100));
            }
            Resposta::Erro { codigo, mensagem } => {
                eprintln!("agente: índice da Busca do Acervo: {codigo}: {mensagem}");
                dormir(60);
            }
            _ => dormir(30),
        }
    }
}
