//! Rotas do Acesso Direto.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use dag_conteineres::{Controle, ErroConteiner, Registro};
use dag_core::{AcaoAcesso, DadosAcesso, TipoAchado};
use dag_hub::tela_guardados::{link_do_original, trecho_com_destaques};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};

use crate::http::{Corpo, Manipulador, Requisicao, Resposta, ServidorHttp, decodificar_percentual};
use crate::itens::{ErroRota, Fonte, Rota, conteudo_de_item, detalhes, resolver};
use crate::token::{aleatorios, base64url, de_base64url, emitir, hex, sha256, verificar};

/// Falhas de pareamento que bloqueiam, e a janela/bloqueio em segundos.
const MAX_FALHAS: usize = 5;
const JANELA_FALHAS_S: i64 = 600;
const BLOQUEIO_S: i64 = 600;

/// Escritas que o servidor precisa pedir ao escritor único. Erro = `(código, mensagem)`.
pub trait Escritor: Send + Sync {
    /// # Errors
    /// `(código, mensagem)` do agente.
    fn executar(&self, acao: AcaoAcesso) -> Result<DadosAcesso, (String, String)>;
}

#[derive(Debug, Default)]
struct Falhas {
    instantes: Vec<i64>,
    bloqueado_ate: i64,
}

/// O que o servidor precisa para atender.
pub struct Contexto {
    pub catalogo: PathBuf,
    pub escritor: Arc<dyn Escritor>,
    /// Segredo do HMAC dos tokens de conteúdo.
    pub segredo: [u8; 32],
    pub versao: String,
    pub relogio: Box<dyn Fn() -> i64 + Send + Sync>,
    falhas: Mutex<Falhas>,
}

impl std::fmt::Debug for Contexto {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Contexto")
            .field("catalogo", &self.catalogo)
            .finish_non_exhaustive()
    }
}

impl Contexto {
    #[must_use]
    pub fn novo(
        catalogo: PathBuf,
        escritor: Arc<dyn Escritor>,
        segredo: [u8; 32],
        versao: impl Into<String>,
    ) -> Self {
        Self {
            catalogo,
            escritor,
            segredo,
            versao: versao.into(),
            relogio: Box::new(|| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
            }),
            falhas: Mutex::new(Falhas::default()),
        }
    }

    fn agora(&self) -> i64 {
        (self.relogio)()
    }

    fn leitura(&self) -> Rota<Connection> {
        let c = Connection::open_with_flags(
            &self.catalogo,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        c.busy_timeout(std::time::Duration::from_secs(10))?;
        Ok(c)
    }
}

/// Sobe o servidor em `endereco`.
///
/// # Errors
/// Porta ocupada ou sem permissão.
pub fn iniciar(ctx: Arc<Contexto>, endereco: SocketAddr) -> io::Result<ServidorHttp> {
    ServidorHttp::iniciar(endereco, ctx)
}

impl From<ErroRota> for Resposta {
    fn from(e: ErroRota) -> Self {
        Resposta::erro(e.status, e.codigo, &e.mensagem)
    }
}

impl Manipulador for Contexto {
    fn atender(&self, req: &Requisicao) -> Resposta {
        match self.rotear(req) {
            Ok(r) => r,
            Err(e) => e.into(),
        }
    }
}

fn nao_permitido() -> ErroRota {
    ErroRota::novo(405, "METHOD_NOT_ALLOWED", "método não permitido nesta rota")
}

impl Contexto {
    fn rotear(&self, req: &Requisicao) -> Rota<Resposta> {
        let partes: Vec<String> = req
            .caminho
            .trim_matches('/')
            .split('/')
            .map(|p| decodificar_percentual(p, false))
            .collect();
        let p: Vec<&str> = partes.iter().map(String::as_str).collect();
        let get = req.metodo == "GET" || req.metodo == "HEAD";
        match p.as_slice() {
            ["v1", "pareamento"] if req.metodo == "POST" => self.parear(req),
            ["v1", "pareamento"] => Err(nao_permitido()),
            // O player não manda cabeçalho: só o token vale.
            ["v1", "conteudo", id] if get => self.conteudo(req, id),
            ["v1", "conteudo", _] => Err(nao_permitido()),
            ["v1", resto @ ..] => {
                let aparelho = self.autenticar(req)?;
                match resto {
                    ["saude"] if get => Ok(Resposta::json(
                        200,
                        &json!({"versao": self.versao, "aparelho": aparelho.1}),
                    )),
                    ["busca"] if get => self.busca(req),
                    ["itens", id] if get => {
                        let c = self.leitura()?;
                        Ok(Resposta::json(200, &detalhes(&c, id)?))
                    }
                    ["itens", id, "abrir"] if req.metodo == "POST" => self.abrir(id, &aparelho.0),
                    ["saude" | "busca" | "itens", ..] => Err(nao_permitido()),
                    _ => Err(ErroRota::nao_encontrado()),
                }
            }
            _ => Err(ErroRota::nao_encontrado()),
        }
    }

    /// `(aparelhoId, nome)` do dono da chave do `Authorization: Bearer`.
    fn autenticar(&self, req: &Requisicao) -> Rota<(String, String)> {
        let nao = || ErroRota::novo(401, "UNAUTHORIZED", "chave ausente, inválida ou revogada");
        let chave = req
            .cabecalho("authorization")
            .and_then(|v| {
                v.strip_prefix("Bearer ")
                    .or_else(|| v.strip_prefix("bearer "))
            })
            .map(str::trim)
            .filter(|c| !c.is_empty() && c.len() <= 256)
            .ok_or_else(nao)?;
        let c = self.leitura()?;
        let ap = dag_store::acesso::aparelho_por_chave(&c, &sha256(chave.as_bytes()))?
            .ok_or_else(nao)?;
        Ok((ap.id, ap.nome))
    }

    fn parear(&self, req: &Requisicao) -> Rota<Resposta> {
        let agora = self.agora();
        {
            let f = self
                .falhas
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if f.bloqueado_ate > agora {
                return Ok(Resposta::erro(
                    429,
                    "RATE_LIMITED",
                    "tentativas demais; tente de novo em alguns minutos",
                )
                .com("Retry-After", (f.bloqueado_ate - agora).to_string()));
            }
        }
        let corpo: Value = serde_json::from_slice(&req.corpo)
            .map_err(|_| ErroRota::novo(400, "BAD_REQUEST", "corpo JSON inválido"))?;
        let codigo = corpo
            .get("codigo")
            .and_then(Value::as_str)
            .map(|c| c.trim().to_ascii_uppercase())
            .filter(|c| !c.is_empty() && c.len() <= 32)
            .ok_or_else(|| ErroRota::novo(400, "BAD_REQUEST", "falta o campo codigo"))?;
        let nome: String = corpo
            .get("nomeAparelho")
            .and_then(Value::as_str)
            .map(|n| {
                n.trim()
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(80)
                    .collect()
            })
            .filter(|n: &String| !n.is_empty())
            .unwrap_or_else(|| "Aparelho".into());
        let chave = base64url(&aleatorios::<32>());
        let aparelho_id = format!("ap_{}", hex(&aleatorios::<8>()));
        let r = self.escritor.executar(AcaoAcesso::Consumir {
            codigo_hash: hex(&sha256(codigo.as_bytes())),
            aparelho_id: aparelho_id.clone(),
            nome,
            chave_hash: hex(&sha256(chave.as_bytes())),
        });
        match r {
            Ok(_) => {
                let mut f = self
                    .falhas
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                f.instantes.clear();
                Ok(Resposta::json(
                    201,
                    &json!({"aparelhoId": aparelho_id, "chave": chave}),
                ))
            }
            Err((c, _)) if c == "pareamento_invalido" => {
                let mut f = self
                    .falhas
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                f.instantes.retain(|t| *t > agora - JANELA_FALHAS_S);
                f.instantes.push(agora);
                if f.instantes.len() >= MAX_FALHAS {
                    f.bloqueado_ate = agora + BLOQUEIO_S;
                    f.instantes.clear();
                }
                Ok(Resposta::erro(
                    401,
                    "PAIRING_INVALID",
                    "código errado, vencido ou já usado",
                ))
            }
            Err((_, m)) => Err(ErroRota::novo(500, "INTERNAL", m)),
        }
    }

    fn busca(&self, req: &Requisicao) -> Rota<Resposta> {
        let q = req.parametro("q").unwrap_or("").trim();
        if q.is_empty() || q.len() > 300 {
            return Err(ErroRota::novo(
                400,
                "BAD_REQUEST",
                "q é obrigatório (até 300 bytes)",
            ));
        }
        let mut tipos = Vec::new();
        if let Some(t) = req.parametro("tipos") {
            for parte in t.split(',').filter(|p| !p.is_empty()) {
                tipos.push(TipoAchado::de_texto(parte.trim()).ok_or_else(|| {
                    ErroRota::novo(400, "BAD_REQUEST", format!("tipo desconhecido: {parte}"))
                })?);
            }
        }
        let limite = match req.parametro("limite") {
            None => 30,
            Some(l) => l
                .parse::<usize>()
                .ok()
                .filter(|l| (1..=100).contains(l))
                .ok_or_else(|| ErroRota::novo(400, "BAD_REQUEST", "limite deve ir de 1 a 100"))?,
        };
        let deslocamento = match req.parametro("cursor") {
            None | Some("") => 0,
            Some(c) => de_base64url(c)
                .and_then(|b| String::from_utf8(b).ok())
                .and_then(|t| t.strip_prefix('o').and_then(|n| n.parse::<usize>().ok()))
                .filter(|n| *n <= 100_000)
                .ok_or_else(|| ErroRota::novo(400, "BAD_REQUEST", "cursor inválido"))?,
        };
        let c = self.leitura()?;
        let pagina = dag_store::acervo::buscar(&c, q, &tipos, limite, deslocamento)?;
        let resultados: Vec<Value> = pagina
            .achados
            .iter()
            .map(|a| {
                let (texto, faixas) = trecho_com_destaques(&a.trecho);
                let destaques: Vec<Value> =
                    faixas.iter().map(|(i, l)| json!([i, i + l])).collect();
                json!({
                    "tipo": a.tipo.como_texto(), "id": a.id, "titulo": a.titulo,
                    "subtitulo": a.subtitulo, "trecho": texto, "destaques": destaques,
                    "instanteS": a.instante_s, "mime": a.mime, "tamanho": a.tamanho,
                    "linkOriginal": a.url_original.as_deref().and_then(|u| link_do_original(u, a.instante_s)),
                    "abrivel": a.abrivel,
                })
            })
            .collect();
        let proximo = pagina
            .proximo
            .map(|n| base64url(format!("o{n}").as_bytes()));
        Ok(Resposta::json(
            200,
            &json!({"resultados": resultados, "proximo": proximo}),
        ))
    }

    fn abrir(&self, id: &str, aparelho_id: &str) -> Rota<Resposta> {
        let c = self.leitura()?;
        let cid = conteudo_de_item(&c, id)?;
        let expira = self.agora() + crate::token::VALIDADE_TOKEN_S;
        let t = emitir(&self.segredo, &cid, aparelho_id, expira);
        Ok(Resposta::json(
            200,
            &json!({"url": format!("/v1/conteudo/{cid}?t={t}"), "expiraEm": dag_hub::iso_utc(expira)}),
        ))
    }

    fn conteudo(&self, req: &Requisicao, id: &str) -> Rota<Resposta> {
        let invalido = || ErroRota::novo(401, "UNAUTHORIZED", "token ausente, inválido ou vencido");
        let t = req.parametro("t").ok_or_else(invalido)?;
        let (cid, aparelho) = verificar(&self.segredo, t, self.agora()).ok_or_else(invalido)?;
        if cid != id {
            return Err(invalido());
        }
        let c = self.leitura()?;
        // Revogar o aparelho derruba também os tokens que ele já tinha.
        if dag_store::acesso::aparelho_ativo(&c, &aparelho)?.is_none() {
            return Err(invalido());
        }
        let (fonte, _) = resolver(&c, id)?;
        drop(c);
        servir(req, fonte)
    }
}

/// `Range: bytes=...` de um só intervalo. `Err(())` = não satisfatório (416); `Ok(None)` = sem
/// `Range` útil (vale o 200 inteiro).
fn intervalo(cab: Option<&str>, total: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(v) = cab else { return Ok(None) };
    let Some(spec) = v.trim().strip_prefix("bytes=") else {
        return Ok(None);
    };
    if spec.contains(',') {
        return Ok(None);
    }
    let (a, b) = spec.split_once('-').ok_or(())?;
    let (ini, fim) = if a.is_empty() {
        let n: u64 = b.trim().parse().map_err(|_| ())?;
        if n == 0 {
            return Err(());
        }
        (total.saturating_sub(n), total.saturating_sub(1))
    } else {
        let ini: u64 = a.trim().parse().map_err(|_| ())?;
        let fim = if b.trim().is_empty() {
            total.saturating_sub(1)
        } else {
            b.trim()
                .parse::<u64>()
                .map_err(|_| ())?
                .min(total.saturating_sub(1))
        };
        (ini, fim)
    };
    if total == 0 || ini >= total || ini > fim {
        return Err(());
    }
    Ok(Some((ini, fim)))
}

fn servir(req: &Requisicao, fonte: Fonte) -> Rota<Resposta> {
    let (mime, total) = match &fonte {
        Fonte::Arquivo { caminho, mime } => {
            let m = std::fs::metadata(caminho)
                .ok()
                .filter(std::fs::Metadata::is_file)
                .ok_or_else(ErroRota::nao_encontrado)?;
            (mime.clone(), m.len())
        }
        Fonte::Membro { tamanho, mime, .. } => (mime.clone(), *tamanho),
    };
    let faixa = intervalo(req.cabecalho("range"), total)
        .map_err(|()| ErroRota::novo(416, "RANGE_NOT_SATISFIABLE", "intervalo fora do conteúdo"));
    let faixa = match faixa {
        Ok(f) => f,
        Err(e) => {
            return Ok(Resposta::from(e).com("Content-Range", format!("bytes */{total}")));
        }
    };
    let (ini, tam, status) = match faixa {
        Some((i, f)) => (i, f - i + 1, 206),
        None => (0, total, 200),
    };
    let gerador: crate::http::Gerador = match fonte {
        Fonte::Arquivo { caminho, .. } => {
            Box::new(move |saida| copiar_arquivo(&caminho, ini, tam, saida))
        }
        Fonte::Membro {
            conteiner, caminho, ..
        } => Box::new(move |saida| copiar_membro(&conteiner, &caminho, ini, tam, saida)),
    };
    let mut r = Resposta::novo(status)
        .com("Content-Type", mime)
        .com("Accept-Ranges", "bytes");
    if status == 206 {
        r = r.com(
            "Content-Range",
            format!("bytes {ini}-{}/{total}", ini + tam - 1),
        );
    }
    r.corpo = Corpo::Fluxo(tam, gerador);
    Ok(r)
}

fn copiar_arquivo(caminho: &Path, ini: u64, tam: u64, saida: &mut dyn Write) -> io::Result<()> {
    let mut f = File::open(caminho)?;
    f.seek(SeekFrom::Start(ini))?;
    copiar_n(&mut f, tam, saida)
}

fn copiar_n(de: &mut dyn Read, mut n: u64, saida: &mut dyn Write) -> io::Result<()> {
    let mut buf = vec![0u8; 64 * 1024];
    while n > 0 {
        let q = usize::try_from(n.min(buf.len() as u64)).unwrap_or(buf.len());
        let lidos = de.read(&mut buf[..q])?;
        if lidos == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        saida.write_all(&buf[..lidos])?;
        n -= lidos as u64;
    }
    Ok(())
}

/// Lê o Contêiner em fluxo e na memória (ADR 0006): nada é extraído nem gravado em disco. Os
/// formatos não permitem posicionar direto no Membro, então `Range` pula os bytes lidos.
fn copiar_membro(
    conteiner: &Path,
    caminho: &[u8],
    ini: u64,
    tam: u64,
    saida: &mut dyn Write,
) -> io::Result<()> {
    let f = File::open(conteiner)?;
    let mut leitor = Registro::completo()
        .abrir(Box::new(f), None)
        .map_err(|e| io::Error::other(e.to_string()))?
        .ok_or_else(|| io::Error::other("não é um Contêiner"))?;
    let mut achou = false;
    let mut falha: Option<io::Error> = None;
    let r = leitor.percorrer(&mut |info, conteudo| {
        if info.caminho != caminho {
            return Ok(Controle::Continuar);
        }
        achou = true;
        let mut pular = conteudo.take(ini);
        io::copy(&mut pular, &mut io::sink())?;
        if let Err(e) = copiar_n(conteudo, tam, saida) {
            falha = Some(e);
        }
        Ok(Controle::Parar)
    });
    if let Some(e) = falha {
        return Err(e);
    }
    match r {
        Ok(_) | Err(ErroConteiner::Cancelado) if achou => Ok(()),
        Ok(_) => Err(io::Error::other("Membro não encontrado")),
        Err(e) => Err(io::Error::other(e.to_string())),
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(intervalo(None, 100), Ok(None));
        assert_eq!(intervalo(Some("bytes=0-9"), 100), Ok(Some((0, 9))));
        assert_eq!(intervalo(Some("bytes=90-"), 100), Ok(Some((90, 99))));
        assert_eq!(intervalo(Some("bytes=-10"), 100), Ok(Some((90, 99))));
        assert_eq!(intervalo(Some("bytes=50-500"), 100), Ok(Some((50, 99))));
        assert_eq!(intervalo(Some("bytes=100-"), 100), Err(()));
        assert_eq!(intervalo(Some("bytes=9-5"), 100), Err(()));
        assert_eq!(intervalo(Some("bytes=0-1,5-6"), 100), Ok(None));
        assert_eq!(intervalo(Some("itens=0-1"), 100), Ok(None));
    }
}
