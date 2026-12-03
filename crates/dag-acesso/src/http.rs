//! HTTP/1.1 mínimo e síncrono, só o que o Acesso Direto precisa: GET, HEAD e POST com corpo
//! pequeno em JSON, resposta com `Content-Length`, conexão reaproveitada (`keep-alive`) e corpo
//! em fluxo. Escuta só no loopback; a Tailscale (`tailscale serve`) faz o TLS. O workspace não
//! usa runtime assíncrono, então um fio por conexão, com teto.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

/// Conexões simultâneas (acima disso responde 503 e fecha).
const MAX_CONEXOES: usize = 64;
/// Cabeçalhos: tamanho máximo da requisição antes do corpo.
const MAX_CABECALHO: usize = 16 * 1024;
/// Corpo (só o pareamento tem).
const MAX_CORPO: usize = 16 * 1024;
const ESPERA_LEITURA: Duration = Duration::from_secs(30);
const ESPERA_ESCRITA: Duration = Duration::from_secs(60);
const MAX_REQUISICOES_POR_CONEXAO: usize = 200;

/// Uma requisição já lida.
#[derive(Debug, Clone)]
pub struct Requisicao {
    pub metodo: String,
    /// Caminho sem a query, ainda codificado.
    pub caminho: String,
    pub query: Vec<(String, String)>,
    /// Nomes em minúsculas.
    pub cabecalhos: Vec<(String, String)>,
    pub corpo: Vec<u8>,
}

impl Requisicao {
    #[must_use]
    pub fn cabecalho(&self, nome: &str) -> Option<&str> {
        self.cabecalhos
            .iter()
            .find(|(n, _)| n == nome)
            .map(|(_, v)| v.as_str())
    }

    #[must_use]
    pub fn parametro(&self, nome: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(n, _)| n == nome)
            .map(|(_, v)| v.as_str())
    }
}

/// Gera o corpo diretamente no socket (arquivo, Membro de Contêiner), com o tamanho já conhecido.
pub type Gerador = Box<dyn FnOnce(&mut dyn Write) -> io::Result<()> + Send>;

pub enum Corpo {
    Vazio,
    Bytes(Vec<u8>),
    /// `tamanho` bytes escritos por `Gerador`.
    Fluxo(u64, Gerador),
}

impl std::fmt::Debug for Corpo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Vazio => f.write_str("Vazio"),
            Self::Bytes(b) => write!(f, "Bytes({})", b.len()),
            Self::Fluxo(n, _) => write!(f, "Fluxo({n})"),
        }
    }
}

#[derive(Debug)]
pub struct Resposta {
    pub status: u16,
    pub cabecalhos: Vec<(String, String)>,
    pub corpo: Corpo,
}

impl Resposta {
    #[must_use]
    pub fn novo(status: u16) -> Self {
        Self {
            status,
            cabecalhos: Vec::new(),
            corpo: Corpo::Vazio,
        }
    }

    #[must_use]
    pub fn json(status: u16, valor: &serde_json::Value) -> Self {
        let mut r = Self::novo(status);
        r.cabecalhos.push((
            "Content-Type".into(),
            "application/json; charset=utf-8".into(),
        ));
        r.corpo = Corpo::Bytes(serde_json::to_vec(valor).unwrap_or_default());
        r
    }

    #[must_use]
    pub fn erro(status: u16, codigo: &str, mensagem: &str) -> Self {
        Self::json(
            status,
            &serde_json::json!({"error": {"code": codigo, "message": mensagem}}),
        )
    }

    #[must_use]
    pub fn com(mut self, nome: &str, valor: impl Into<String>) -> Self {
        self.cabecalhos.push((nome.to_string(), valor.into()));
        self
    }
}

/// Quem atende as requisições.
pub trait Manipulador: Send + Sync + 'static {
    fn atender(&self, req: &Requisicao) -> Resposta;
}

fn razao(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        206 => "Partial Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        416 => "Range Not Satisfiable",
        429 => "Too Many Requests",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    }
}

/// Decodifica `%XX` (e `+` como espaço, só na query). Bytes inválidos viram `U+FFFD`.
#[must_use]
pub fn decodificar_percentual(s: &str, mais_e_espaco: bool) -> String {
    let b = s.as_bytes();
    let mut o = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                let h = std::str::from_utf8(&b[i + 1..i + 3])
                    .ok()
                    .and_then(|h| u8::from_str_radix(h, 16).ok());
                if let Some(v) = h {
                    o.push(v);
                    i += 3;
                } else {
                    o.push(b'%');
                    i += 1;
                }
            }
            b'+' if mais_e_espaco => {
                o.push(b' ');
                i += 1;
            }
            c => {
                o.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&o).into_owned()
}

fn separar_alvo(alvo: &str) -> (String, Vec<(String, String)>) {
    let (caminho, query) = alvo.split_once('?').unwrap_or((alvo, ""));
    let query = query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (n, v) = p.split_once('=').unwrap_or((p, ""));
            (
                decodificar_percentual(n, true),
                decodificar_percentual(v, true),
            )
        })
        .collect();
    (caminho.to_string(), query)
}

enum Leitura {
    Requisicao(Requisicao),
    Fim,
    Invalida(u16, &'static str),
}

fn ler_requisicao(leitor: &mut BufReader<TcpStream>) -> io::Result<Leitura> {
    let mut linha = String::new();
    let mut total = 0usize;
    // Linha da requisição (ignora linhas em branco antes dela).
    loop {
        linha.clear();
        let n = leitor
            .by_ref()
            .take(MAX_CABECALHO as u64)
            .read_line(&mut linha)?;
        if n == 0 {
            return Ok(Leitura::Fim);
        }
        total += n;
        if !linha.trim().is_empty() {
            break;
        }
        if total > MAX_CABECALHO {
            return Ok(Leitura::Invalida(400, "requisição longa demais"));
        }
    }
    let mut partes = linha.split_whitespace();
    let (Some(metodo), Some(alvo), Some(versao)) = (partes.next(), partes.next(), partes.next())
    else {
        return Ok(Leitura::Invalida(400, "linha de requisição inválida"));
    };
    if !versao.starts_with("HTTP/1.") {
        return Ok(Leitura::Invalida(400, "só HTTP/1.x"));
    }
    let (metodo, alvo) = (metodo.to_string(), alvo.to_string());
    let mut cabecalhos: Vec<(String, String)> = Vec::new();
    loop {
        linha.clear();
        let n = leitor
            .by_ref()
            .take(MAX_CABECALHO as u64)
            .read_line(&mut linha)?;
        if n == 0 {
            return Ok(Leitura::Fim);
        }
        total += n;
        if total > MAX_CABECALHO {
            return Ok(Leitura::Invalida(400, "cabeçalhos longos demais"));
        }
        let l = linha.trim_end_matches(['\r', '\n']);
        if l.is_empty() {
            break;
        }
        if let Some((n, v)) = l.split_once(':') {
            cabecalhos.push((n.trim().to_ascii_lowercase(), v.trim().to_string()));
        } else {
            return Ok(Leitura::Invalida(400, "cabeçalho inválido"));
        }
    }
    if cabecalhos.iter().any(|(n, _)| n == "transfer-encoding") {
        return Ok(Leitura::Invalida(400, "Transfer-Encoding não é aceito"));
    }
    let tam: usize = match cabecalhos.iter().find(|(n, _)| n == "content-length") {
        Some((_, v)) => match v.parse() {
            Ok(n) => n,
            Err(_) => return Ok(Leitura::Invalida(400, "Content-Length inválido")),
        },
        None => 0,
    };
    if tam > MAX_CORPO {
        return Ok(Leitura::Invalida(413, "corpo grande demais"));
    }
    let mut corpo = vec![0u8; tam];
    leitor.read_exact(&mut corpo)?;
    let (caminho, query) = separar_alvo(&alvo);
    Ok(Leitura::Requisicao(Requisicao {
        metodo,
        caminho,
        query,
        cabecalhos,
        corpo,
    }))
}

fn escrever_resposta(
    s: &mut TcpStream,
    r: Resposta,
    so_cabecalho: bool,
    manter: bool,
) -> io::Result<bool> {
    let tamanho = match &r.corpo {
        Corpo::Vazio => 0,
        Corpo::Bytes(b) => b.len() as u64,
        Corpo::Fluxo(n, _) => *n,
    };
    let mut cab = format!("HTTP/1.1 {} {}\r\n", r.status, razao(r.status));
    for (n, v) in &r.cabecalhos {
        cab.push_str(&format!("{n}: {v}\r\n"));
    }
    cab.push_str(&format!("Content-Length: {tamanho}\r\n"));
    // `sandbox`: um HTML do acervo (ex.: captura.html) nunca roda script na origem do Acesso Direto.
    cab.push_str(
        "Cache-Control: private, no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: sandbox\r\n",
    );
    cab.push_str(if manter {
        "Connection: keep-alive\r\n\r\n"
    } else {
        "Connection: close\r\n\r\n"
    });
    s.write_all(cab.as_bytes())?;
    if so_cabecalho {
        return Ok(manter);
    }
    match r.corpo {
        Corpo::Vazio => {}
        Corpo::Bytes(b) => s.write_all(&b)?,
        Corpo::Fluxo(n, gerar) => {
            let mut contado = Contado { s, escritos: 0 };
            let res = gerar(&mut contado);
            // Se o gerador falhou ou ficou curto, o `Content-Length` já foi prometido: só resta
            // fechar a conexão (o cliente vê o corte).
            if res.is_err() || contado.escritos != n {
                return Ok(false);
            }
        }
    }
    s.flush()?;
    Ok(manter)
}

struct Contado<'a> {
    s: &'a mut TcpStream,
    escritos: u64,
}

impl Write for Contado<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = self.s.write(b)?;
        self.escritos += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.s.flush()
    }
}

fn atender_conexao(mut s: TcpStream, m: &dyn Manipulador) {
    let _ = s.set_read_timeout(Some(ESPERA_LEITURA));
    let _ = s.set_write_timeout(Some(ESPERA_ESCRITA));
    let _ = s.set_nodelay(true);
    let Ok(clone) = s.try_clone() else { return };
    let mut leitor = BufReader::new(clone);
    for _ in 0..MAX_REQUISICOES_POR_CONEXAO {
        match ler_requisicao(&mut leitor) {
            Ok(Leitura::Requisicao(req)) => {
                let fechar = req
                    .cabecalho("connection")
                    .is_some_and(|c| c.eq_ignore_ascii_case("close"));
                let so_cab = req.metodo == "HEAD";
                let resp = if matches!(req.metodo.as_str(), "GET" | "HEAD" | "POST") {
                    m.atender(&req)
                } else {
                    Resposta::erro(405, "METHOD_NOT_ALLOWED", "só GET, HEAD e POST")
                        .com("Allow", "GET, HEAD, POST")
                };
                match escrever_resposta(&mut s, resp, so_cab, !fechar) {
                    Ok(true) => {}
                    _ => return,
                }
            }
            Ok(Leitura::Invalida(status, msg)) => {
                let _ = escrever_resposta(
                    &mut s,
                    Resposta::erro(status, "BAD_REQUEST", msg),
                    false,
                    false,
                );
                return;
            }
            Ok(Leitura::Fim) | Err(_) => return,
        }
    }
}

/// O servidor em execução. Descartar (ou [`parar`](Self::parar)) o encerra.
#[derive(Debug)]
pub struct ServidorHttp {
    endereco: SocketAddr,
    parar: Arc<AtomicBool>,
    fio: Option<JoinHandle<()>>,
}

impl ServidorHttp {
    /// Começa a escutar em `endereco` (use porta 0 para uma livre, nos testes).
    ///
    /// # Errors
    /// Porta ocupada ou sem permissão.
    pub fn iniciar(endereco: SocketAddr, m: Arc<dyn Manipulador>) -> io::Result<Self> {
        let listener = TcpListener::bind(endereco)?;
        listener.set_nonblocking(true)?;
        let endereco = listener.local_addr()?;
        let parar = Arc::new(AtomicBool::new(false));
        let ativas = Arc::new(AtomicUsize::new(0));
        let p = Arc::clone(&parar);
        let fio = std::thread::Builder::new()
            .name("dag-acesso-http".into())
            .spawn(move || {
                while !p.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((s, _)) => {
                            let _ = s.set_nonblocking(false);
                            if ativas.fetch_add(1, Ordering::SeqCst) >= MAX_CONEXOES {
                                ativas.fetch_sub(1, Ordering::SeqCst);
                                let mut s = s;
                                let _ = escrever_resposta(
                                    &mut s,
                                    Resposta::erro(503, "BUSY", "servidor ocupado"),
                                    false,
                                    false,
                                );
                                continue;
                            }
                            let m = Arc::clone(&m);
                            let a = Arc::clone(&ativas);
                            let r = std::thread::Builder::new()
                                .name("dag-acesso-conexao".into())
                                .spawn(move || {
                                    atender_conexao(s, m.as_ref());
                                    a.fetch_sub(1, Ordering::SeqCst);
                                });
                            if r.is_err() {
                                ativas.fetch_sub(1, Ordering::SeqCst);
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(20));
                        }
                        Err(_) => std::thread::sleep(Duration::from_millis(200)),
                    }
                }
            })?;
        Ok(Self {
            endereco,
            parar,
            fio: Some(fio),
        })
    }

    #[must_use]
    pub fn endereco(&self) -> SocketAddr {
        self.endereco
    }

    /// Para de aceitar conexões (as em curso terminam sozinhas).
    pub fn parar(&mut self) {
        self.parar.store(true, Ordering::SeqCst);
        if let Some(f) = self.fio.take() {
            let _ = f.join();
        }
    }
}

impl Drop for ServidorHttp {
    fn drop(&mut self) {
        self.parar();
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn percentual_e_query() {
        assert_eq!(decodificar_percentual("a%20b%C3%A7", false), "a bç");
        assert_eq!(decodificar_percentual("a+b", true), "a b");
        assert_eq!(decodificar_percentual("100%", false), "100%");
        assert_eq!(decodificar_percentual("%zz", false), "%zz");
        let (c, q) = separar_alvo("/v1/busca?q=vila%20n&limite=3&x");
        assert_eq!(c, "/v1/busca");
        assert_eq!(q[0], ("q".into(), "vila n".into()));
        assert_eq!(q[2], ("x".into(), String::new()));
    }
}
