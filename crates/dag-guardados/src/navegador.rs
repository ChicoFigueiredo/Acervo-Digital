//! O navegador do DAG (ADR 0015): Chrome por CDP, com perfil próprio, pelo `bancada-navegador`.
//! Serve a três coisas:
//!
//! * **Captura da Página** ([`ChromeCapturador`], a implementação real de [`Capturador`]): abre o
//!   link sem janela e devolve imagem da página inteira, HTML, texto, comentários visíveis e as
//!   fotos do post. O DAG só **lê**: a política injetada não clica nem preenche nada, e barra
//!   endereços da rede local.
//! * **Login** ([`login_interativo`]): abre o Chrome **visível** no mesmo perfil para o usuário
//!   entrar no Instagram e no Facebook uma vez (`dag guardados navegador login`).
//! * **Cookies do login** ([`ChromeCapturador::cookies_do_perfil`]): lê do perfil, por CDP, os
//!   cookies da plataforma e os entrega **em memória** ao yt-dlp.
//!
//! # Por que CDP e não `--cookies-from-browser`
//!
//! O yt-dlp com `--cookies-from-browser chrome:<perfil>` copia o banco de cookies do Chrome para um
//! diretório temporário (o `Cookies` fica cifrado com a chave fixa do `--password-store=basic`,
//! que é só ofuscação) e exige o Chrome fechado ou a cópia de um banco em uso. A exportação por
//! CDP não grava nada fora do perfil: os cookies saem do Chrome para a memória do DAG e vão ao
//! yt-dlp pelo mesmo arquivo `0600` em tmpfs, apagado ao fim, dos cookies do cofre (ADR 0011).
//! O segredo em disco continua sendo **só o perfil** do navegador (`0700`, fora da Pasta dos
//! Guardados). O cofre de cookies segue como reserva.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bancada_navegador::cdp::Cdp;
use bancada_navegador::chrome::{
    Chrome, Lancador, MARCADOR_DA_LISTA, OpcoesDoChrome, SCRIPT_DA_PONTE, TravaDoPerfil,
    VARIAVEIS_DO_CHROME,
};
use bancada_navegador::url::host_de;
use bancada_navegador::{Bloqueio, Candidato, Navegador, Politica};
use base64::Engine as _;
use serde_json::{Value, json};

use crate::capturador::{Captura, Capturador, ErroCaptura, ImagemCapturada};

/// Como achar e abrir o Chrome do DAG.
#[derive(Debug, Clone)]
pub struct OpcoesNavegador {
    /// O perfil do Chrome do DAG (guarda o login).
    pub perfil: PathBuf,
    /// Chrome ou Chromium (nome ou caminho); `None` = procura nos lugares de sempre.
    pub chrome: Option<String>,
    pub sem_sandbox: bool,
    /// Tempo-limite de uma Captura inteira.
    pub tempo_de_captura: Duration,
}

/// Onde se procura o Chrome quando não foi configurado.
const NOMES_DO_CHROME: [&str; 5] = [
    "google-chrome-stable",
    "google-chrome",
    "chromium",
    "chromium-browser",
    "chrome",
];
const CAMINHOS_FIXOS: [&str; 3] = [
    "/opt/google/chrome/chrome",
    "/snap/bin/chromium",
    "/usr/lib/chromium/chromium",
];

fn procurar_no_path(nome: &str) -> Option<PathBuf> {
    if nome.contains('/') {
        let p = PathBuf::from(nome);
        return p.is_file().then_some(p);
    }
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|d| d.join(nome))
        .find(|p| p.is_file())
}

/// O executável do Chrome (o configurado, ou o primeiro que existir).
#[must_use]
pub fn localizar_chrome(configurado: Option<&str>) -> Option<PathBuf> {
    if let Some(c) = configurado {
        return procurar_no_path(c);
    }
    NOMES_DO_CHROME
        .iter()
        .find_map(|n| procurar_no_path(n))
        .or_else(|| {
            CAMINHOS_FIXOS
                .iter()
                .map(PathBuf::from)
                .find(|p| p.is_file())
        })
}

/// Sobe o Chrome com ambiente mínimo (só o que ele precisa para abrir janela).
#[derive(Debug)]
struct LancadorDoDag {
    chrome: Option<String>,
    sem_sandbox: bool,
}

impl Lancador for LancadorDoDag {
    fn localizar_chrome(&self) -> Option<PathBuf> {
        localizar_chrome(self.chrome.as_deref())
    }

    fn lancar(&self, programa: &std::path::Path, args: &[String]) -> Result<Child, String> {
        let mut cmd = Command::new(programa);
        cmd.args(args).env_clear();
        for k in VARIAVEIS_DO_CHROME {
            if let Some(v) = std::env::var_os(k) {
                cmd.env(k, v);
            }
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("não consegui abrir o Chrome: {e}"))
    }

    fn sem_sandbox(&self) -> bool {
        self.sem_sandbox
    }
}

/// Endereço da rede local ou do próprio computador? Captura nenhuma deve abrir isso (um link
/// compartilhado não pode fazer o DAG ler o roteador nem um serviço local).
#[must_use]
pub fn host_interno(host: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    if h == "localhost"
        || h.ends_with(".localhost")
        || h.ends_with(".local")
        || h.ends_with(".internal")
        || h.ends_with(".lan")
    {
        return true;
    }
    if let Ok(ip) = h.parse::<std::net::Ipv4Addr>() {
        return ip.is_loopback()
            || ip.is_private()
            || ip.is_link_local()
            || ip.is_unspecified()
            || ip.is_broadcast()
            // 100.64.0.0/10 (CGNAT, onde mora a Tailscale)
            || (ip.octets()[0] == 100 && (64..=127).contains(&ip.octets()[1]));
    }
    if let Ok(ip) = h.parse::<std::net::Ipv6Addr>() {
        let seg = ip.segments();
        return ip.is_loopback()
            || ip.is_unspecified()
            || (seg[0] & 0xfe00) == 0xfc00
            || (seg[0] & 0xffc0) == 0xfe80
            || ip
                .to_ipv4_mapped()
                .is_some_and(|v4| host_interno(&v4.to_string()));
    }
    false
}

/// A política do DAG: não há clique a conferir (o DAG só lê), e nenhuma requisição vai à rede
/// local. A ponte vai com a lista de bloqueio vazia.
#[derive(Debug, Default)]
struct PoliticaDoDag {
    /// No login o usuário navega à vontade: só vale o resto.
    livre: bool,
}

impl Politica for PoliticaDoDag {
    fn avaliar(&self, _candidato: &Candidato) -> Option<Bloqueio> {
        None
    }

    fn avaliar_url(&self, url: &str) -> Option<Bloqueio> {
        if self.livre {
            return None;
        }
        let host = host_de(url)?;
        host_interno(&host).then(|| Bloqueio {
            campo: "rede".into(),
            termo: host,
        })
    }

    fn script_da_ponte(&self) -> String {
        SCRIPT_DA_PONTE.replace(
            MARCADOR_DA_LISTA,
            r#"{"limite":300,"contem":[],"palavra":[],"frases":[],"excecoes":[]}"#,
        )
    }
}

fn texto_do_erro(e: &impl std::fmt::Display) -> String {
    e.to_string()
}

/// Abre o Chrome no perfil, sem tocar no perfil se o Chrome ou a trava faltarem.
fn abrir_chrome(o: &OpcoesNavegador, visivel: bool) -> Result<Chrome, ErroCaptura> {
    let lancador = LancadorDoDag {
        chrome: o.chrome.clone(),
        sem_sandbox: o.sem_sandbox,
    };
    let programa = lancador.localizar_chrome().ok_or_else(|| {
        ErroCaptura::Indisponivel("não achei o Chrome nem o Chromium instalado".into())
    })?;
    // O perfil é exclusivo por processo: com outra janela aberta (o login, por exemplo) a
    // Captura espera, sem contar falha.
    match TravaDoPerfil::obter(&o.perfil) {
        Ok(t) => drop(t),
        Err(e) => return Err(ErroCaptura::Indisponivel(texto_do_erro(&e))),
    }
    let opcoes = OpcoesDoChrome {
        programa: Some(programa),
        perfil: o.perfil.clone(),
        sem_janela: !visivel,
    };
    let politica = Arc::new(PoliticaDoDag { livre: visivel });
    Chrome::abrir(&opcoes, &lancador, politica).map_err(|e| {
        let t = texto_do_erro(&e);
        if t.contains("já está em uso") {
            ErroCaptura::Indisponivel(t)
        } else {
            ErroCaptura::Falhou(t)
        }
    })
}

// ------------------------------------------------------------------------------ Extras

/// O que o Chrome faz além do trait `Navegador`: ler a página inteira e tirar o retrato.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Leitura {
    pub titulo: Option<String>,
    pub texto: String,
    pub html: String,
    pub comentarios: Vec<String>,
}

/// Operações da aba que o `Navegador` do `bancada-navegador` não cobre. Em produção, são CDP
/// numa segunda conexão com a aba; nos testes, um falso.
pub trait Extras {
    /// Rola a página até o fim (e volta) para carregar o que é preguiçoso.
    ///
    /// # Errors
    /// Mensagem do navegador.
    fn rolar(&mut self) -> Result<(), String>;
    /// Título, texto, HTML (sem scripts) e comentários visíveis.
    ///
    /// # Errors
    /// Mensagem do navegador.
    fn ler(&mut self) -> Result<Leitura, String>;
    /// A página inteira em PNG.
    ///
    /// # Errors
    /// Mensagem do navegador.
    fn imagem_da_pagina(&mut self) -> Result<Option<Vec<u8>>, String>;
    /// As fotos grandes do post (já carregadas pela página).
    ///
    /// # Errors
    /// Mensagem do navegador.
    fn fotos(&mut self) -> Result<Vec<ImagemCapturada>, String>;
}

/// Maior texto e HTML guardados.
const MAX_TEXTO: usize = 2 * 1024 * 1024;
const MAX_HTML: usize = 8 * 1024 * 1024;
const MAX_COMENTARIOS: usize = 300;

fn cortar(mut s: String, max: usize) -> String {
    if s.len() > max {
        let mut n = max;
        while !s.is_char_boundary(n) {
            n -= 1;
        }
        s.truncate(n);
    }
    s
}

/// Pausa bombeando os eventos do navegador (a política de rede só avança quando a conexão da aba
/// é lida).
fn assentar<N: Navegador>(nav: &mut N, tempo: Duration) {
    let fim = Instant::now() + tempo;
    while Instant::now() < fim {
        let _ = nav.visivel("body");
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// A Captura numa aba qualquer: navega, deixa carregar, rola, lê, tira o retrato e junta as fotos.
/// Leitura e retrato valem mais que as fotos: a falta destas não derruba a Captura.
///
/// # Errors
/// [`ErroCaptura::Falhou`] se a página não abriu, não se leu ou o prazo acabou.
pub fn capturar_na_aba<N: Navegador, E: Extras>(
    nav: &mut N,
    extras: &mut E,
    url: &str,
    prazo: Instant,
    espera: Duration,
) -> Result<Captura, ErroCaptura> {
    let falha = |m: String| ErroCaptura::Falhou(m);
    let no_prazo = |etapa: &str| {
        if Instant::now() >= prazo {
            Err(ErroCaptura::Falhou(format!(
                "tempo-limite da Captura estourou ({etapa})"
            )))
        } else {
            Ok(())
        }
    };
    nav.navegar(url)
        .map_err(|e| falha(format!("não abriu a página: {e}")))?;
    no_prazo("abrir")?;
    assentar(nav, espera);
    let _ = extras.rolar();
    assentar(nav, espera);
    no_prazo("rolar")?;
    let l = extras
        .ler()
        .map_err(|e| falha(format!("não li a página: {e}")))?;
    let titulo = l
        .titulo
        .clone()
        .filter(|t| !t.trim().is_empty())
        .or_else(|| {
            nav.pagina()
                .ok()
                .map(|p| p.titulo)
                .filter(|t| !t.is_empty())
        });
    no_prazo("ler")?;
    let imagem_da_pagina = extras.imagem_da_pagina().ok().flatten();
    no_prazo("imagem")?;
    let imagens = extras.fotos().unwrap_or_default();
    Ok(Captura {
        titulo,
        texto: cortar(l.texto, MAX_TEXTO),
        html: cortar(l.html, MAX_HTML),
        comentarios: l.comentarios.into_iter().take(MAX_COMENTARIOS).collect(),
        imagem_da_pagina,
        imagens,
    })
}

/// Lê a página inteira (roda na página; devolve JSON).
const JS_LEITURA: &str = r#"(() => {
  const limpa = (t) => String(t || '').replace(/[ \t]+\n/g, '\n').trim();
  const c = document.documentElement.cloneNode(true);
  c.querySelectorAll('script,noscript').forEach((e) => e.remove());
  const seletores = [
    '[itemprop="comment"]', 'ytd-comment-thread-renderer #content-text',
    '[data-testid*="comment" i]', '[role="article"][aria-label*="omment" i]',
    '[role="article"][aria-label*="omentário" i]', '.comment', '.comments li', '[id^="comment" i]'
  ];
  const vistos = new Set();
  const comentarios = [];
  for (const s of seletores) {
    let achados = [];
    try { achados = document.querySelectorAll(s); } catch (e) { continue; }
    for (const el of achados) {
      const t = limpa(el.innerText);
      if (t.length < 2 || t.length > 2000 || vistos.has(t)) continue;
      vistos.add(t);
      comentarios.push(t);
      if (comentarios.length >= 300) break;
    }
  }
  return {
    titulo: document.title || '',
    texto: document.body ? limpa(document.body.innerText) : '',
    html: '<!doctype html>\n' + c.outerHTML,
    comentarios
  };
})()"#;

const JS_ROLAR: &str = r#"(async () => {
  const h = () => document.documentElement.scrollHeight;
  for (let i = 0; i < 6; i++) {
    window.scrollTo(0, h());
    await new Promise((r) => setTimeout(r, 600));
  }
  window.scrollTo(0, 0);
  return true;
})()"#;

/// A página, o retrato e as fotos pela segunda conexão CDP com a aba.
struct ExtrasCdp {
    cdp: Cdp,
}

/// Altura máxima do retrato (px); páginas infinitas são cortadas aqui.
const ALTURA_MAXIMA: f64 = 12_000.0;
/// Foto pequena demais é ícone, não foto do post.
const FOTO_MINIMA: u64 = 15_000;
const FOTO_MAXIMA: u64 = 15 * 1024 * 1024;
const MAX_FOTOS: usize = 12;

fn decodificar(b64: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD.decode(b64).ok()
}

fn extensao_da_imagem(mime: &str) -> Option<&'static str> {
    match mime {
        "image/jpeg" | "image/jpg" => Some("jpg"),
        "image/png" => Some("png"),
        "image/webp" => Some("webp"),
        "image/gif" => Some("gif"),
        _ => None,
    }
}

/// Recursos de imagem da árvore da página: `(frame, url, mime, tamanho)`.
fn recursos_de_imagem(arvore: &Value, saida: &mut Vec<(String, String, String, u64)>) {
    let frame = arvore["frame"]["id"].as_str().unwrap_or("").to_string();
    if let Some(rs) = arvore["resources"].as_array() {
        for r in rs {
            if r["type"] == "Image"
                && let (Some(url), Some(mime)) = (r["url"].as_str(), r["mimeType"].as_str())
            {
                saida.push((
                    frame.clone(),
                    url.to_string(),
                    mime.to_string(),
                    r["contentSize"].as_u64().unwrap_or(0),
                ));
            }
        }
    }
    if let Some(fs) = arvore["childFrames"].as_array() {
        for f in fs {
            recursos_de_imagem(f, saida);
        }
    }
}

/// Escolhe as fotos do post entre os recursos: formato conhecido, nem ícone nem gigante, as
/// maiores primeiro, sem repetir o endereço.
#[must_use]
pub fn escolher_fotos(
    recursos: Vec<(String, String, String, u64)>,
) -> Vec<(String, String, &'static str)> {
    let mut v: Vec<_> = recursos
        .into_iter()
        .filter(|(_, u, _, t)| (FOTO_MINIMA..=FOTO_MAXIMA).contains(t) && u.starts_with("http"))
        .filter_map(|(f, u, m, t)| Some((f, u, extensao_da_imagem(&m)?, t)))
        .collect();
    v.sort_by_key(|a| std::cmp::Reverse(a.3));
    let mut vistos = std::collections::HashSet::new();
    v.into_iter()
        .filter(|(_, u, _, _)| vistos.insert(u.clone()))
        .take(MAX_FOTOS)
        .map(|(f, u, e, _)| (f, u, e))
        .collect()
}

impl Extras for ExtrasCdp {
    fn rolar(&mut self) -> Result<(), String> {
        self.cdp
            .chamar(
                "Runtime.evaluate",
                &json!({"expression": JS_ROLAR, "awaitPromise": true, "returnByValue": true}),
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn ler(&mut self) -> Result<Leitura, String> {
        let v = self.cdp.avaliar(JS_LEITURA).map_err(|e| e.to_string())?;
        let texto = |k: &str| v[k].as_str().unwrap_or("").to_string();
        Ok(Leitura {
            titulo: Some(texto("titulo")).filter(|t| !t.trim().is_empty()),
            texto: texto("texto"),
            html: texto("html"),
            comentarios: v["comentarios"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|c| c.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
        })
    }

    fn imagem_da_pagina(&mut self) -> Result<Option<Vec<u8>>, String> {
        let m = self
            .cdp
            .chamar("Page.getLayoutMetrics", &json!({}))
            .map_err(|e| e.to_string())?;
        let tam = if m["cssContentSize"].is_object() {
            &m["cssContentSize"]
        } else {
            &m["contentSize"]
        };
        let largura = tam["width"].as_f64().unwrap_or(1280.0).clamp(320.0, 4000.0);
        let altura = tam["height"]
            .as_f64()
            .unwrap_or(900.0)
            .clamp(200.0, ALTURA_MAXIMA);
        let r = self
            .cdp
            .chamar(
                "Page.captureScreenshot",
                &json!({"format": "png", "captureBeyondViewport": true, "fromSurface": true,
                        "clip": {"x": 0, "y": 0, "width": largura, "height": altura, "scale": 1}}),
            )
            .map_err(|e| e.to_string())?;
        Ok(r["data"].as_str().and_then(decodificar))
    }

    fn fotos(&mut self) -> Result<Vec<ImagemCapturada>, String> {
        let r = self
            .cdp
            .chamar("Page.getResourceTree", &json!({}))
            .map_err(|e| e.to_string())?;
        let mut recursos = Vec::new();
        recursos_de_imagem(&r["frameTree"], &mut recursos);
        let mut saida = Vec::new();
        for (frame, url, ext) in escolher_fotos(recursos) {
            let Ok(c) = self.cdp.chamar(
                "Page.getResourceContent",
                &json!({"frameId": frame, "url": url}),
            ) else {
                continue;
            };
            let bytes = match (c["content"].as_str(), c["base64Encoded"].as_bool()) {
                (Some(t), Some(true)) => decodificar(t),
                _ => None,
            };
            if let Some(bytes) = bytes.filter(|b| !b.is_empty()) {
                saida.push(ImagemCapturada {
                    extensao: ext.to_string(),
                    bytes,
                    url,
                });
            }
        }
        Ok(saida)
    }
}

// --------------------------------------------------------------------------------- cookies

/// Sufixos de domínio e cookies que provam o login, por plataforma.
fn dominios_da_plataforma(plataforma: &str) -> (Vec<String>, &'static [&'static str]) {
    match plataforma {
        "instagram" => (vec!["instagram.com".into()], &["sessionid"]),
        "facebook" => (
            vec!["facebook.com".into(), "fb.com".into()],
            &["c_user", "xs"],
        ),
        outra => (vec![format!("{outra}.com")], &[]),
    }
}

/// Cookies do perfil no formato Netscape (`cookies.txt`), só os da plataforma e só se o cookie de
/// sessão existe (login feito) e não venceu. `agora` em segundos Unix. `cookies` é o `cookies`
/// de `Network.getAllCookies`.
#[must_use]
pub fn cookies_netscape(cookies: &Value, plataforma: &str, agora: i64) -> Option<String> {
    let (sufixos, sessao) = dominios_da_plataforma(plataforma);
    let lista = cookies.as_array()?;
    let mut linhas = Vec::new();
    let mut tem_sessao = sessao.is_empty();
    for c in lista {
        let Some(dominio) = c["domain"].as_str() else {
            continue;
        };
        let base = dominio.trim_start_matches('.').to_ascii_lowercase();
        if !sufixos
            .iter()
            .any(|s| base == *s || base.ends_with(&format!(".{s}")))
        {
            continue;
        }
        let expira = c["expires"].as_f64().unwrap_or(-1.0);
        let sessao_do_navegador = c["session"].as_bool().unwrap_or(expira <= 0.0);
        if !sessao_do_navegador && (expira as i64) <= agora {
            continue;
        }
        let nome = c["name"].as_str().unwrap_or("");
        let valor = c["value"].as_str().unwrap_or("");
        if nome.is_empty()
            || nome.contains(['\t', '\n', '\r'])
            || valor.contains(['\t', '\n', '\r'])
        {
            continue;
        }
        if sessao.contains(&nome) && !valor.is_empty() {
            tem_sessao = true;
        }
        let prefixo = if c["httpOnly"].as_bool().unwrap_or(false) {
            "#HttpOnly_"
        } else {
            ""
        };
        let com_subdominios = if dominio.starts_with('.') {
            "TRUE"
        } else {
            "FALSE"
        };
        let seguro = if c["secure"].as_bool().unwrap_or(false) {
            "TRUE"
        } else {
            "FALSE"
        };
        // Sessão do navegador: o yt-dlp trata 0 como "sem validade".
        let validade = if sessao_do_navegador {
            0
        } else {
            expira as i64
        };
        linhas.push(format!(
            "{prefixo}{dominio}\t{com_subdominios}\t{}\t{seguro}\t{validade}\t{nome}\t{valor}",
            c["path"].as_str().unwrap_or("/")
        ));
    }
    (tem_sessao && !linhas.is_empty())
        .then(|| format!("# Netscape HTTP Cookie File\n{}\n", linhas.join("\n")))
}

fn agora_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

fn cookies_do_chrome(chrome: &Chrome, plataforma: &str) -> Result<Option<String>, ErroCaptura> {
    let mut cdp =
        Cdp::conectar(chrome.alvo_da_pagina()).map_err(|e| ErroCaptura::Falhou(e.to_string()))?;
    let r = cdp
        .chamar("Network.getAllCookies", &json!({}))
        .map_err(|e| ErroCaptura::Falhou(e.to_string()))?;
    Ok(cookies_netscape(&r["cookies"], plataforma, agora_unix()))
}

// --------------------------------------------------------------------------- implementação

/// O [`Capturador`] real: um Chrome sem janela por Captura, no perfil do DAG.
#[derive(Debug, Clone)]
pub struct ChromeCapturador {
    opcoes: OpcoesNavegador,
}

impl ChromeCapturador {
    #[must_use]
    pub fn novo(opcoes: OpcoesNavegador) -> Self {
        Self { opcoes }
    }

    fn capturar_agora(opcoes: &OpcoesNavegador, url: &str) -> Result<Captura, ErroCaptura> {
        let prazo = Instant::now() + opcoes.tempo_de_captura;
        let mut chrome = abrir_chrome(opcoes, false)?;
        let r = (|| {
            let cdp = Cdp::conectar(chrome.alvo_da_pagina())
                .map_err(|e| ErroCaptura::Falhou(e.to_string()))?;
            let mut extras = ExtrasCdp { cdp };
            extras
                .cdp
                .chamar("Page.enable", &json!({}))
                .map_err(|e| ErroCaptura::Falhou(e.to_string()))?;
            capturar_na_aba(&mut chrome, &mut extras, url, prazo, Duration::from_secs(3))
        })();
        chrome.fechar();
        r
    }
}

impl Capturador for ChromeCapturador {
    fn capturar(&self, url: &str) -> Result<Captura, ErroCaptura> {
        // O Chrome dono do perfil roda numa thread: se o prazo estourar, o chamador segue e a
        // thread termina (e fecha o Chrome) pelos limites internos.
        let (tx, rx) = std::sync::mpsc::channel();
        let opcoes = self.opcoes.clone();
        let alvo = url.to_string();
        std::thread::spawn(move || {
            let _ = tx.send(Self::capturar_agora(&opcoes, &alvo));
        });
        match rx.recv_timeout(self.opcoes.tempo_de_captura + Duration::from_secs(30)) {
            Ok(r) => r,
            Err(_) => Err(ErroCaptura::Falhou(
                "tempo-limite da Captura estourou".into(),
            )),
        }
    }

    fn cookies_do_perfil(&self, plataforma: &str) -> Result<Option<String>, ErroCaptura> {
        // Sem perfil ainda (ninguém fez login): nada a ler, e não se cria o perfil à toa.
        if !self.opcoes.perfil.exists() {
            return Ok(None);
        }
        let chrome = abrir_chrome(&self.opcoes, false)?;
        let r = cookies_do_chrome(&chrome, plataforma);
        chrome.fechar();
        r
    }
}

/// O que o login deixou no perfil.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultadoLogin {
    /// O cookie de sessão da plataforma está no perfil.
    pub logado: bool,
}

/// Abre o Chrome **visível** no perfil do DAG na página de login da plataforma e espera o usuário
/// fechar a janela. Ao fim, confere se o login ficou no perfil. `aviso` recebe as mensagens para
/// o usuário.
///
/// # Errors
/// [`ErroCaptura::Indisponivel`] sem Chrome ou com o perfil em uso; [`ErroCaptura::Falhou`] se o
/// navegador quebrou.
pub fn login_interativo(
    opcoes: &OpcoesNavegador,
    plataforma: &str,
    aviso: &mut dyn FnMut(&str),
) -> Result<ResultadoLogin, ErroCaptura> {
    let plataforma = plataforma.trim().to_lowercase();
    let pagina = match plataforma.as_str() {
        "instagram" => "https://www.instagram.com/accounts/login/".to_string(),
        "facebook" => "https://www.facebook.com/login/".to_string(),
        outra => format!("https://www.{outra}.com/"),
    };
    let mut chrome = abrir_chrome(opcoes, true)?;
    aviso(&format!(
        "Chrome aberto no perfil do DAG ({}). Entre em {plataforma}, depois feche a janela.",
        opcoes.perfil.display()
    ));
    if let Err(e) = chrome.navegar(&pagina) {
        aviso(&format!(
            "Não consegui abrir a página de login sozinho ({e}); digite o endereço na janela."
        ));
    }
    // Espera a janela fechar: a aba some e as chamadas passam a falhar. Três falhas seguidas
    // (uma navegação em curso falha uma vez só) encerram.
    let limite = Instant::now() + Duration::from_secs(30 * 60);
    let mut falhas = 0;
    let mut ultimo_cookies: Option<bool> = None;
    while Instant::now() < limite && falhas < 3 {
        std::thread::sleep(Duration::from_secs(1));
        match chrome.visivel("body") {
            Ok(_) => falhas = 0,
            Err(_) => {
                falhas += 1;
                continue;
            }
        }
        if let Ok(c) = cookies_do_chrome(&chrome, &plataforma) {
            ultimo_cookies = Some(c.is_some());
        }
    }
    chrome.fechar();
    Ok(ResultadoLogin {
        logado: ultimo_cookies.unwrap_or(false),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod testes {
    use super::*;
    use bancada_navegador::Pagina;
    use bancada_navegador::falso::NavegadorFalso;

    #[derive(Default)]
    struct ExtrasFalsos {
        leitura: Option<Leitura>,
        imagem: Option<Vec<u8>>,
        fotos: Vec<ImagemCapturada>,
        quebra_fotos: bool,
        chamadas: Vec<&'static str>,
    }

    impl Extras for ExtrasFalsos {
        fn rolar(&mut self) -> Result<(), String> {
            self.chamadas.push("rolar");
            Ok(())
        }
        fn ler(&mut self) -> Result<Leitura, String> {
            self.chamadas.push("ler");
            self.leitura.clone().ok_or_else(|| "sem leitura".into())
        }
        fn imagem_da_pagina(&mut self) -> Result<Option<Vec<u8>>, String> {
            self.chamadas.push("imagem");
            Ok(self.imagem.clone())
        }
        fn fotos(&mut self) -> Result<Vec<ImagemCapturada>, String> {
            self.chamadas.push("fotos");
            if self.quebra_fotos {
                Err("quebrou".into())
            } else {
                Ok(self.fotos.clone())
            }
        }
    }

    fn navegador_com_pagina() -> NavegadorFalso {
        let mut n = NavegadorFalso::default();
        n.pagina_nomeada(
            "post",
            Pagina {
                url: "https://exemplo.test/post".into(),
                titulo: "Post do Fulano".into(),
                texto: "texto".into(),
                ..Pagina::default()
            },
        );
        n.rotas
            .insert("https://exemplo.test/post".into(), "post".into());
        n
    }

    fn leitura() -> Leitura {
        Leitura {
            titulo: None,
            texto: "Legenda do post".into(),
            html: "<html></html>".into(),
            comentarios: vec!["Lindo!".into()],
        }
    }

    #[test]
    fn captura_junta_leitura_retrato_e_fotos_e_usa_o_titulo_do_navegador() {
        let mut nav = navegador_com_pagina();
        let mut extras = ExtrasFalsos {
            leitura: Some(leitura()),
            imagem: Some(vec![1, 2, 3]),
            fotos: vec![ImagemCapturada {
                extensao: "jpg".into(),
                bytes: vec![9],
                url: "https://exemplo.test/a.jpg".into(),
            }],
            ..ExtrasFalsos::default()
        };
        let c = capturar_na_aba(
            &mut nav,
            &mut extras,
            "https://exemplo.test/post",
            Instant::now() + Duration::from_secs(30),
            Duration::from_millis(10),
        )
        .unwrap();
        assert_eq!(c.titulo.as_deref(), Some("Post do Fulano"));
        assert_eq!(c.texto, "Legenda do post");
        assert_eq!(c.comentarios, vec!["Lindo!"]);
        assert_eq!(c.imagem_da_pagina, Some(vec![1, 2, 3]));
        assert_eq!(c.imagens.len(), 1);
        assert_eq!(extras.chamadas, ["rolar", "ler", "imagem", "fotos"]);
    }

    #[test]
    fn falta_de_fotos_nao_derruba_a_captura_mas_falta_de_leitura_sim() {
        let mut nav = navegador_com_pagina();
        let mut extras = ExtrasFalsos {
            leitura: Some(leitura()),
            quebra_fotos: true,
            ..ExtrasFalsos::default()
        };
        let url = "https://exemplo.test/post";
        let prazo = Instant::now() + Duration::from_secs(30);
        let c =
            capturar_na_aba(&mut nav, &mut extras, url, prazo, Duration::from_millis(1)).unwrap();
        assert!(c.imagens.is_empty() && c.imagem_da_pagina.is_none());

        let mut sem = ExtrasFalsos::default();
        let e =
            capturar_na_aba(&mut nav, &mut sem, url, prazo, Duration::from_millis(1)).unwrap_err();
        assert!(matches!(e, ErroCaptura::Falhou(m) if m.contains("não li a página")));
    }

    #[test]
    fn prazo_vencido_e_falha() {
        let mut nav = navegador_com_pagina();
        let mut extras = ExtrasFalsos {
            leitura: Some(leitura()),
            ..ExtrasFalsos::default()
        };
        let e = capturar_na_aba(
            &mut nav,
            &mut extras,
            "https://exemplo.test/post",
            Instant::now(),
            Duration::from_millis(1),
        )
        .unwrap_err();
        assert!(matches!(e, ErroCaptura::Falhou(m) if m.contains("tempo-limite")));
    }

    #[test]
    fn rede_local_nao_se_captura() {
        for h in [
            "localhost",
            "app.localhost",
            "impressora.local",
            "127.0.0.1",
            "10.1.2.3",
            "192.168.0.1",
            "172.16.5.5",
            "169.254.1.1",
            "100.100.1.1",
            "::1",
            "fd00::1",
            "fe80::1",
            "::ffff:192.168.0.1",
        ] {
            assert!(host_interno(h), "{h}");
        }
        for h in ["instagram.com", "8.8.8.8", "100.63.0.1", "2001:db8::1"] {
            assert!(!host_interno(h), "{h}");
        }
        let p = PoliticaDoDag::default();
        assert!(p.avaliar_url("http://192.168.0.1/admin").is_some());
        assert!(p.avaliar_url("https://www.instagram.com/p/x/").is_none());
        assert!(
            PoliticaDoDag { livre: true }
                .avaliar_url("http://192.168.0.1/")
                .is_none()
        );
        assert!(p.script_da_ponte().contains(r#""contem":[]"#));
    }

    #[test]
    fn escolhe_fotos_grandes_sem_repetir() {
        let r = |u: &str, m: &str, t: u64| ("f".to_string(), u.to_string(), m.to_string(), t);
        let v = escolher_fotos(vec![
            r("https://a/icone.png", "image/png", 900),
            r("https://a/pequena.jpg", "image/jpeg", 20_000),
            r("https://a/grande.jpg", "image/jpeg", 900_000),
            r("https://a/grande.jpg", "image/jpeg", 900_000),
            r("https://a/anim.svg", "image/svg+xml", 500_000),
            r("data:image/png;base64,xx", "image/png", 500_000),
        ]);
        let urls: Vec<&str> = v.iter().map(|(_, u, _)| u.as_str()).collect();
        assert_eq!(urls, ["https://a/grande.jpg", "https://a/pequena.jpg"]);
    }

    #[test]
    fn exporta_cookies_so_da_plataforma_com_login() {
        let cookies = json!([
            {"name":"sessionid","value":"abc","domain":".instagram.com","path":"/",
             "expires":4102444800.0,"httpOnly":true,"secure":true,"session":false},
            {"name":"csrftoken","value":"zzz","domain":".instagram.com","path":"/",
             "expires":-1.0,"httpOnly":false,"secure":true,"session":true},
            {"name":"velho","value":"x","domain":".instagram.com","path":"/",
             "expires":100.0,"session":false},
            {"name":"c_user","value":"1","domain":".facebook.com","path":"/",
             "expires":4102444800.0,"session":false}
        ]);
        let t = cookies_netscape(&cookies, "instagram", 1_700_000_000).unwrap();
        assert!(t.starts_with("# Netscape HTTP Cookie File\n"));
        assert!(t.contains("#HttpOnly_.instagram.com\tTRUE\t/\tTRUE\t4102444800\tsessionid\tabc"));
        assert!(t.contains(".instagram.com\tTRUE\t/\tTRUE\t0\tcsrftoken\tzzz"));
        assert!(!t.contains("velho") && !t.contains("c_user"));
        // Sem o cookie de sessão não há login: nada a entregar.
        let sem_login = json!([{"name":"csrftoken","value":"z","domain":".instagram.com","path":"/",
                                "expires":-1.0,"session":true}]);
        assert!(cookies_netscape(&sem_login, "instagram", 1).is_none());
        assert!(cookies_netscape(&cookies, "facebook", 1_700_000_000).is_some());
        assert!(cookies_netscape(&json!([]), "facebook", 1).is_none());
    }
}
