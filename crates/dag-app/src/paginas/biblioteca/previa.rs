//! Aba "Visualização" da Revisão: prévia somente leitura do arquivo em revisão.
//!
//! * PDF: uma página por vez, renderizada pelo `pdftoppm` (poppler) com o PNG lido do stdout.
//! * EPUB: a capa (ou, sem capa, o texto da primeira seção), lida do zip em memória.
//! * DjVu: uma página pelo `ddjvu`, lida do stdout, se o djvulibre estiver instalado.
//! * Outros formatos: só a mensagem e os metadados.
//!
//! Nada é gravado em disco, nem em temporário (ADR 0006), e o arquivo nunca é alterado: as
//! ferramentas só leem. Um Membro de Contêiner é lido em memória (`dag-biblio-ebook`) e entregue
//! às ferramentas por um `memfd` (stdin), nunca extraído. O trabalho roda em uma thread à parte;
//! a interface só pergunta "já chegou?" a cada quadro e guarda algumas páginas em cache.

use std::ffi::{OsStr, OsString};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use bancada_casca::egui;
use dag_biblio::FormatoLivro;
use dag_biblio_ebook::{Extraido, OpcoesExtracao, extrair_arquivo, extrair_bytes};
use dag_biblio_pdf::proc::{Entrada, criar_memfd, executar};

/// Quantas páginas já renderizadas ficam em cache.
const PAGINAS_EM_CACHE: usize = 4;
/// Resolução do `pdftoppm`, em dpi.
const DPI_PDF: u32 = 72;
/// Lado do quadrado em que o `ddjvu` renderiza a página.
const LADO_DJVU: u32 = 900;
/// Maior lado de uma imagem guardada em textura (maiores são reduzidas).
const LADO_MAXIMO: u32 = 2048;
/// Teto da saída de uma ferramenta.
const SAIDA_MAXIMA: usize = 96 << 20;
/// Tempo máximo de uma ferramenta.
const TEMPO_MAXIMO: Duration = Duration::from_secs(40);
/// Mensagem do Membro de Contêiner que não dá para ler em memória.
pub const MSG_MEMBRO_INDISPONIVEL: &str =
    "visualização de membro de contêiner ainda não disponível";

// ---------------------------------------------------------------------------------- tipo

/// O que a aba sabe mostrar de um formato.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TipoPrevia {
    Pdf,
    Epub,
    Djvu,
    Outro,
}

/// Tipo da prévia pelo formato catalogado, ou pela extensão do caminho.
#[must_use]
pub fn tipo_da_previa(formato: Option<&str>, caminho: Option<&str>) -> TipoPrevia {
    let ext = caminho
        .and_then(|c| Path::new(c).extension())
        .and_then(OsStr::to_str);
    let f = formato
        .filter(|f| !f.trim().is_empty())
        .and_then(FormatoLivro::da_extensao)
        .or_else(|| ext.and_then(FormatoLivro::da_extensao));
    match f {
        Some(FormatoLivro::Pdf) => TipoPrevia::Pdf,
        Some(FormatoLivro::Epub) => TipoPrevia::Epub,
        Some(FormatoLivro::Djvu) => TipoPrevia::Djvu,
        _ => TipoPrevia::Outro,
    }
}

// ---------------------------------------------------------------------------------- linhas de comando

fn pagina_arg(pagina: u32) -> OsString {
    OsString::from(pagina.max(1).to_string())
}

/// Argumentos do `pdftoppm` para uma página em PNG. Com um só argumento posicional (o arquivo),
/// o `pdftoppm` escreve o PNG no stdout: nada vai para o disco.
#[must_use]
pub fn argumentos_pdftoppm(arquivo: &OsStr, pagina: u32, dpi: u32) -> Vec<OsString> {
    vec![
        "-f".into(),
        pagina_arg(pagina),
        "-l".into(),
        pagina_arg(pagina),
        "-r".into(),
        dpi.to_string().into(),
        "-png".into(),
        arquivo.to_os_string(),
    ]
}

/// Argumentos do `pdfinfo` (número de páginas).
#[must_use]
pub fn argumentos_pdfinfo(arquivo: &OsStr) -> Vec<OsString> {
    vec![arquivo.to_os_string()]
}

/// Argumentos do `ddjvu`: uma página em PPM no stdout, dentro de um quadrado `lado` x `lado`.
#[must_use]
pub fn argumentos_ddjvu(arquivo: &OsStr, pagina: u32, lado: u32) -> Vec<OsString> {
    vec![
        "-format=ppm".into(),
        format!("-page={}", pagina.max(1)).into(),
        format!("-size={lado}x{lado}").into(),
        arquivo.to_os_string(),
    ]
}

/// Argumentos do `djvused` que imprimem o número de páginas.
#[must_use]
pub fn argumentos_djvused(arquivo: &OsStr) -> Vec<OsString> {
    vec!["-e".into(), "n".into(), arquivo.to_os_string()]
}

/// Número de páginas na saída do `pdfinfo` (`Pages:  12`).
#[must_use]
pub fn paginas_do_pdfinfo(saida: &str) -> Option<u32> {
    saida
        .lines()
        .find_map(|l| l.strip_prefix("Pages:"))
        .and_then(|r| r.trim().parse().ok())
        .filter(|&n| n > 0)
}

/// Número de páginas na saída do `djvused -e n`.
#[must_use]
pub fn paginas_do_djvused(saida: &str) -> Option<u32> {
    saida.trim().parse().ok().filter(|&n| n > 0)
}

/// Mantém a página entre 1 e `total` (sem total conhecido, só garante o mínimo de 1).
#[must_use]
pub fn pagina_valida(pagina: u32, total: Option<u32>) -> u32 {
    let p = pagina.max(1);
    total.map_or(p, |t| p.min(t.max(1)))
}

// ---------------------------------------------------------------------------------- EPUB

/// O que se mostra de um EPUB.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConteudoEpub {
    /// Imagem da capa (PNG, JPEG...).
    Capa(Vec<u8>),
    /// Sem capa: o texto da primeira seção.
    Texto(String),
    Vazio,
}

fn opcoes_epub() -> OpcoesExtracao {
    OpcoesExtracao {
        paginas_texto: 1,
        extrair_capa: true,
        ..OpcoesExtracao::default()
    }
}

fn conteudo_do_extraido(e: Extraido) -> ConteudoEpub {
    let Extraido::Livro(r) = e else {
        return ConteudoEpub::Vazio;
    };
    if let Some(capa) = r.capa.filter(|c| !c.is_empty()) {
        return ConteudoEpub::Capa(capa);
    }
    r.paginas
        .into_iter()
        .map(|p| p.texto)
        .find(|t| !t.trim().is_empty())
        .map_or(ConteudoEpub::Vazio, ConteudoEpub::Texto)
}

/// Capa (ou, sem capa, o texto inicial) de um EPUB inteiro em memória. Função pura: só lê o zip.
#[must_use]
pub fn conteudo_do_epub(bytes: &[u8]) -> ConteudoEpub {
    conteudo_do_extraido(extrair_bytes(
        bytes,
        Some("livro.epub"),
        Some(FormatoLivro::Epub),
        &opcoes_epub(),
    ))
}

// ---------------------------------------------------------------------------------- imagens

/// Imagem RGBA decodificada (pronta para virar textura).
#[derive(Clone, PartialEq, Eq)]
pub struct ImagemRgba {
    pub largura: u32,
    pub altura: u32,
    pub rgba: Vec<u8>,
}

impl std::fmt::Debug for ImagemRgba {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ImagemRgba({}x{})", self.largura, self.altura)
    }
}

fn decodificar_png(bytes: &[u8]) -> Result<ImagemRgba, String> {
    let mut dec = png::Decoder::new(Cursor::new(bytes));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut leitor = dec.read_info().map_err(|e| e.to_string())?;
    let tam = leitor
        .output_buffer_size()
        .ok_or_else(|| "imagem grande demais".to_string())?;
    let mut buf = vec![0; tam];
    let info = leitor.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let (largura, altura) = (info.width, info.height);
    let dados = &buf[..info.buffer_size()];
    let rgba = match info.color_type {
        png::ColorType::Rgba => dados.to_vec(),
        png::ColorType::Rgb => dados
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        png::ColorType::Grayscale => dados.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::GrayscaleAlpha => dados
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[0], p[0], p[1]])
            .collect(),
        png::ColorType::Indexed => return Err("PNG indexado sem expansão".into()),
    };
    Ok(ImagemRgba {
        largura,
        altura,
        rgba,
    })
}

fn decodificar_jpeg(bytes: &[u8]) -> Result<ImagemRgba, String> {
    let mut dec = zune_jpeg::JpegDecoder::new(Cursor::new(bytes));
    let px = dec.decode().map_err(|e| format!("{e:?}"))?;
    let info = dec.info().ok_or_else(|| "JPEG sem cabeçalho".to_string())?;
    let (largura, altura) = (u32::from(info.width), u32::from(info.height));
    let n = (largura as usize) * (altura as usize);
    if n == 0 {
        return Err("JPEG vazio".into());
    }
    let rgba = if px.len() >= n * 3 {
        px.as_chunks::<3>()
            .0
            .iter()
            .take(n)
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect()
    } else if px.len() >= n {
        px.iter().take(n).flat_map(|&g| [g, g, g, 255]).collect()
    } else {
        return Err("JPEG com dados incompletos".into());
    };
    Ok(ImagemRgba {
        largura,
        altura,
        rgba,
    })
}

/// Próximo número do cabeçalho PNM (pula espaços e comentários).
fn numero_pnm(b: &[u8], pos: &mut usize) -> Option<usize> {
    loop {
        while *pos < b.len() && b[*pos].is_ascii_whitespace() {
            *pos += 1;
        }
        if b.get(*pos) == Some(&b'#') {
            while *pos < b.len() && b[*pos] != b'\n' {
                *pos += 1;
            }
        } else {
            break;
        }
    }
    let ini = *pos;
    while *pos < b.len() && b[*pos].is_ascii_digit() {
        *pos += 1;
    }
    std::str::from_utf8(&b[ini..*pos]).ok()?.parse().ok()
}

fn decodificar_pnm(b: &[u8]) -> Result<ImagemRgba, String> {
    let tipo = b.get(..2).ok_or("PNM curto")?;
    let mut pos = 2;
    let largura = numero_pnm(b, &mut pos).ok_or("PNM sem largura")?;
    let altura = numero_pnm(b, &mut pos).ok_or("PNM sem altura")?;
    let n = largura.checked_mul(altura).ok_or("PNM grande demais")?;
    if n == 0 || n > 64_000_000 {
        return Err("PNM com tamanho inválido".into());
    }
    let bits = |pos: &mut usize| numero_pnm(b, pos).ok_or("PNM sem valor máximo");
    let rgba = match tipo {
        b"P6" => {
            let _max = bits(&mut pos)?;
            let dados = b.get(pos + 1..).ok_or("PNM sem dados")?;
            if dados.len() < n * 3 {
                return Err("PNM incompleto".into());
            }
            dados[..n * 3]
                .as_chunks::<3>()
                .0
                .iter()
                .flat_map(|p| [p[0], p[1], p[2], 255])
                .collect()
        }
        b"P5" => {
            let _max = bits(&mut pos)?;
            let dados = b.get(pos + 1..).ok_or("PNM sem dados")?;
            if dados.len() < n {
                return Err("PNM incompleto".into());
            }
            dados[..n].iter().flat_map(|&g| [g, g, g, 255]).collect()
        }
        b"P4" => {
            let dados = b.get(pos + 1..).ok_or("PNM sem dados")?;
            let por_linha = largura.div_ceil(8);
            if dados.len() < por_linha * altura {
                return Err("PNM incompleto".into());
            }
            let mut v = Vec::with_capacity(n * 4);
            for y in 0..altura {
                for x in 0..largura {
                    let preto = dados[y * por_linha + x / 8] & (0x80 >> (x % 8)) != 0;
                    let g = if preto { 0 } else { 255 };
                    v.extend_from_slice(&[g, g, g, 255]);
                }
            }
            v
        }
        _ => return Err("formato PNM não reconhecido".into()),
    };
    Ok(ImagemRgba {
        largura: u32::try_from(largura).map_err(|_| "largura inválida")?,
        altura: u32::try_from(altura).map_err(|_| "altura inválida")?,
        rgba,
    })
}

/// Reduz (por média de blocos) uma imagem cujo maior lado passa de `maximo`.
#[must_use]
pub fn reduzir(img: ImagemRgba, maximo: u32) -> ImagemRgba {
    let maior = img.largura.max(img.altura);
    if maximo == 0 || maior <= maximo {
        return img;
    }
    let f = maior.div_ceil(maximo) as usize;
    let (w, h) = (img.largura as usize, img.altura as usize);
    let (nw, nh) = (w.div_ceil(f), h.div_ceil(f));
    let mut saida = vec![0_u8; nw * nh * 4];
    for ny in 0..nh {
        for nx in 0..nw {
            let mut soma = [0_u32; 4];
            let mut cont = 0_u32;
            for y in (ny * f)..((ny + 1) * f).min(h) {
                for x in (nx * f)..((nx + 1) * f).min(w) {
                    let i = (y * w + x) * 4;
                    for (c, s) in soma.iter_mut().enumerate() {
                        *s += u32::from(img.rgba[i + c]);
                    }
                    cont += 1;
                }
            }
            let o = (ny * nw + nx) * 4;
            for (c, s) in soma.iter().enumerate() {
                saida[o + c] = u8::try_from(s / cont.max(1)).unwrap_or(255);
            }
        }
    }
    ImagemRgba {
        largura: nw as u32,
        altura: nh as u32,
        rgba: saida,
    }
}

/// Decodifica PNG, JPEG ou PNM pela assinatura.
///
/// # Errors
/// Formato desconhecido ou dados inválidos.
pub fn decodificar_imagem(bytes: &[u8]) -> Result<ImagemRgba, String> {
    let img = if bytes.starts_with(b"\x89PNG") {
        decodificar_png(bytes)?
    } else if bytes.starts_with(&[0xFF, 0xD8]) {
        decodificar_jpeg(bytes)?
    } else if bytes.starts_with(b"P6") || bytes.starts_with(b"P5") || bytes.starts_with(b"P4") {
        decodificar_pnm(bytes)?
    } else {
        return Err("formato de imagem não reconhecido".into());
    };
    Ok(reduzir(img, LADO_MAXIMO))
}

// ---------------------------------------------------------------------------------- renderização

/// De onde vêm os bytes do arquivo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FontePrevia {
    /// Arquivo catalogado, lido só para leitura.
    Arquivo(PathBuf),
    /// Membro de um compactado, lido em memória.
    Membro { conteiner: PathBuf, interno: String },
}

/// O que a thread devolve para uma página.
#[derive(Debug, Clone)]
pub enum Renderizado {
    Imagem(ImagemRgba),
    Texto(String),
    /// Nada a mostrar (a razão vai em texto).
    Mensagem(String),
}

/// Resultado de uma página: o conteúdo e o total de páginas, se foi descoberto.
#[derive(Debug, Clone)]
pub struct Pagina {
    pub conteudo: Renderizado,
    pub total: Option<u32>,
}

/// Procura `nome` no `PATH`.
pub(crate) fn ferramenta(nome: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).find_map(|d| {
        let c = d.join(nome);
        let meta = std::fs::metadata(&c).ok()?;
        (meta.is_file() && meta.permissions().mode() & 0o111 != 0).then_some(c)
    })
}

fn ler_membro(conteiner: &Path, interno: &str) -> Result<Vec<u8>, String> {
    dag_biblio_ebook::ler_membro_de_compactado(conteiner, interno, &OpcoesExtracao::default())
        .map_err(|_| MSG_MEMBRO_INDISPONIVEL.to_string())
}

/// Executa uma ferramenta e devolve o stdout.
fn rodar(
    programa: &Path,
    args: &[OsString],
    entrada: Entrada<'_>,
    limite: usize,
) -> Result<Vec<u8>, String> {
    let s =
        executar(programa, args, entrada, &[], TEMPO_MAXIMO, limite).map_err(|e| e.to_string())?;
    if !s.sucesso || s.stdout.is_empty() {
        let linha = s.stderr.lines().next().unwrap_or("sem saída").to_string();
        return Err(format!("a ferramenta falhou: {linha}"));
    }
    Ok(s.stdout)
}

fn pagina_de_ferramenta(
    tipo: TipoPrevia,
    fonte: &FontePrevia,
    pagina: u32,
    total_conhecido: Option<u32>,
) -> Result<Pagina, String> {
    let (nome_render, nome_total) = match tipo {
        TipoPrevia::Pdf => ("pdftoppm", "pdfinfo"),
        _ => ("ddjvu", "djvused"),
    };
    let Some(render) = ferramenta(nome_render) else {
        return Ok(Pagina {
            conteudo: Renderizado::Mensagem(format!(
                "Instale o `{nome_render}` ({}) para ver a página.",
                if tipo == TipoPrevia::Pdf {
                    "poppler-utils"
                } else {
                    "djvulibre-bin"
                }
            )),
            total: None,
        });
    };
    // Membro: os bytes ficam em memória e a ferramenta os lê de `/dev/stdin` (memfd).
    let memoria = match fonte {
        FontePrevia::Arquivo(_) => None,
        FontePrevia::Membro { conteiner, interno } => Some(
            criar_memfd("dag-previa", &ler_membro(conteiner, interno)?)
                .map_err(|e| e.to_string())?,
        ),
    };
    let arquivo: OsString = match fonte {
        FontePrevia::Arquivo(p) => p.as_os_str().to_os_string(),
        FontePrevia::Membro { .. } => "/dev/stdin".into(),
    };
    let entrada = || memoria.as_ref().map_or(Entrada::Nenhuma, Entrada::Memoria);
    let total = total_conhecido.or_else(|| {
        let ferr = ferramenta(nome_total)?;
        let args = if tipo == TipoPrevia::Pdf {
            argumentos_pdfinfo(&arquivo)
        } else {
            argumentos_djvused(&arquivo)
        };
        let saida = rodar(&ferr, &args, entrada(), 1 << 20).ok()?;
        let t = String::from_utf8_lossy(&saida);
        if tipo == TipoPrevia::Pdf {
            paginas_do_pdfinfo(&t)
        } else {
            paginas_do_djvused(&t)
        }
    });
    let pagina = pagina_valida(pagina, total);
    let args = if tipo == TipoPrevia::Pdf {
        argumentos_pdftoppm(&arquivo, pagina, DPI_PDF)
    } else {
        argumentos_ddjvu(&arquivo, pagina, LADO_DJVU)
    };
    let saida = rodar(&render, &args, entrada(), SAIDA_MAXIMA)?;
    Ok(Pagina {
        conteudo: Renderizado::Imagem(decodificar_imagem(&saida)?),
        total,
    })
}

fn pagina_de_epub(fonte: &FontePrevia) -> Result<Pagina, String> {
    let conteudo = match fonte {
        FontePrevia::Arquivo(p) => {
            let e = extrair_arquivo(p, Some(FormatoLivro::Epub), &opcoes_epub())
                .map_err(|e| e.to_string())?;
            conteudo_do_extraido(e)
        }
        FontePrevia::Membro { conteiner, interno } => {
            conteudo_do_epub(&ler_membro(conteiner, interno)?)
        }
    };
    let conteudo = match conteudo {
        ConteudoEpub::Capa(b) => Renderizado::Imagem(decodificar_imagem(&b)?),
        ConteudoEpub::Texto(t) => Renderizado::Texto(t),
        ConteudoEpub::Vazio => {
            Renderizado::Mensagem("O EPUB não tem capa nem texto para mostrar.".into())
        }
    };
    Ok(Pagina {
        conteudo,
        total: Some(1),
    })
}

/// Renderiza a página `pagina` (1-based). Roda na thread da prévia.
///
/// # Errors
/// Falha ao ler o arquivo, ao rodar a ferramenta ou ao decodificar a imagem.
pub fn renderizar(
    tipo: TipoPrevia,
    fonte: &FontePrevia,
    pagina: u32,
    total_conhecido: Option<u32>,
) -> Result<Pagina, String> {
    match tipo {
        TipoPrevia::Pdf | TipoPrevia::Djvu => {
            pagina_de_ferramenta(tipo, fonte, pagina, total_conhecido)
        }
        TipoPrevia::Epub => pagina_de_epub(fonte),
        TipoPrevia::Outro => Err("formato sem visualização".into()),
    }
}

// ---------------------------------------------------------------------------------- estado

/// Uma página pronta para desenhar.
enum Pronta {
    Imagem(egui::TextureHandle),
    Texto(String),
    Mensagem(String),
    Erro(String),
}

impl std::fmt::Debug for Pronta {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Imagem(_) => f.write_str("Imagem"),
            Self::Texto(_) => f.write_str("Texto"),
            Self::Mensagem(m) | Self::Erro(m) => write!(f, "Mensagem({m})"),
        }
    }
}

struct EmVoo {
    pagina: u32,
    rx: Receiver<Result<Pagina, String>>,
}

impl std::fmt::Debug for EmVoo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "EmVoo({})", self.pagina)
    }
}

/// Alvo da prévia: o arquivo (ou Membro) em revisão.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlvoPrevia {
    pub file_id: i64,
    pub membro: Option<String>,
    pub tipo: TipoPrevia,
    /// `None`: sem caminho no Catálogo.
    pub fonte: Option<FontePrevia>,
}

/// Estado da aba Visualização.
#[derive(Debug, Default)]
pub struct Previa {
    alvo: Option<(i64, Option<String>)>,
    pub pagina: u32,
    pub total: Option<u32>,
    cache: Vec<(u32, Pronta)>,
    em_voo: Option<EmVoo>,
}

impl Previa {
    /// Esquece tudo (outro arquivo selecionado).
    pub fn limpar(&mut self) {
        *self = Self::default();
    }

    fn pronta(&self, pagina: u32) -> Option<&Pronta> {
        self.cache
            .iter()
            .find(|(p, _)| *p == pagina)
            .map(|(_, r)| r)
    }

    fn guardar(&mut self, pagina: u32, p: Pronta) {
        self.cache.retain(|(n, _)| *n != pagina);
        self.cache.push((pagina, p));
        while self.cache.len() > PAGINAS_EM_CACHE {
            self.cache.remove(0);
        }
    }

    /// Recolhe o que a thread terminou.
    fn recolher(&mut self, ctx: &egui::Context) {
        let Some(v) = &self.em_voo else { return };
        let r = match v.rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("a prévia parou".into()),
        };
        let pagina = v.pagina;
        self.em_voo = None;
        let pronta = match r {
            Ok(p) => {
                if p.total.is_some() {
                    self.total = p.total;
                }
                match p.conteudo {
                    Renderizado::Imagem(i) => {
                        let img = egui::ColorImage::from_rgba_unmultiplied(
                            [i.largura as usize, i.altura as usize],
                            &i.rgba,
                        );
                        Pronta::Imagem(ctx.load_texture(
                            format!("dag-previa-{pagina}"),
                            img,
                            egui::TextureOptions::LINEAR,
                        ))
                    }
                    Renderizado::Texto(t) => Pronta::Texto(t),
                    Renderizado::Mensagem(m) => Pronta::Mensagem(m),
                }
            }
            Err(e) => Pronta::Erro(e),
        };
        self.guardar(pagina, pronta);
    }

    fn pedir(&mut self, ctx: &egui::Context, alvo: &AlvoPrevia, pagina: u32) {
        let Some(fonte) = alvo.fonte.clone() else {
            return;
        };
        let (tipo, total) = (alvo.tipo, self.total);
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        let ok = std::thread::Builder::new()
            .name("dag-previa".into())
            .spawn(move || {
                let _ = tx.send(renderizar(tipo, &fonte, pagina, total));
                ctx.request_repaint();
            })
            .is_ok();
        if ok {
            self.em_voo = Some(EmVoo { pagina, rx });
        } else {
            self.guardar(
                pagina,
                Pronta::Erro("não foi possível iniciar a prévia".into()),
            );
        }
    }

    /// Desenha a aba: controles de página e o conteúdo, e dispara a thread quando falta página.
    pub fn desenhar(&mut self, ui: &mut egui::Ui, alvo: &AlvoPrevia, altura: f32) {
        let chave = (alvo.file_id, alvo.membro.clone());
        if self.alvo.as_ref() != Some(&chave) {
            self.limpar();
            self.alvo = Some(chave);
        }
        self.pagina = pagina_valida(self.pagina, self.total);
        self.recolher(ui.ctx());
        if alvo.tipo == TipoPrevia::Outro || alvo.fonte.is_none() {
            return;
        }
        self.controles(ui);
        let pagina = self.pagina;
        if self.pronta(pagina).is_none() && self.em_voo.as_ref().is_none_or(|v| v.pagina != pagina)
        {
            self.pedir(ui.ctx(), alvo, pagina);
        }
        // A página seguinte já fica a caminho (cache de poucas páginas).
        let area = egui::vec2(ui.available_width(), (altura - 40.0).max(160.0));
        egui::ScrollArea::both()
            .id_salt("bib-rev-previa")
            .max_height(area.y)
            .auto_shrink([false, false])
            .show(ui, |ui| match self.pronta(pagina) {
                Some(Pronta::Imagem(t)) => {
                    let tam = t.size_vec2();
                    let escala = (area.x / tam.x).clamp(0.1, 1.0);
                    ui.add(egui::Image::new(egui::load::SizedTexture::new(
                        t.id(),
                        tam * escala,
                    )));
                }
                Some(Pronta::Texto(t)) => {
                    ui.add(egui::Label::new(super::texto::texto_puro(t, 4000)).wrap());
                }
                Some(Pronta::Mensagem(m)) => {
                    ui.weak(m);
                }
                Some(Pronta::Erro(e)) => {
                    ui.colored_label(
                        ui.visuals().warn_fg_color,
                        format!(
                            "Não foi possível mostrar a página: {}",
                            super::texto::texto_puro(e, 300)
                        ),
                    );
                }
                None => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.weak("Carregando a página…");
                    });
                }
            });
    }

    fn controles(&mut self, ui: &mut egui::Ui) {
        let total = self.total;
        ui.horizontal(|ui| {
            let anterior = ui.add_enabled(self.pagina > 1, egui::Button::new("◀ Anterior"));
            if anterior.clicked() {
                self.pagina = pagina_valida(self.pagina.saturating_sub(1), total);
            }
            ui.label(match total {
                Some(t) => format!("Página {} de {t}", self.pagina),
                None => format!("Página {}", self.pagina),
            });
            let ha_mais = total.is_none_or(|t| self.pagina < t);
            let proxima = ui.add_enabled(ha_mais, egui::Button::new("Próxima ▶"));
            if proxima.clicked() {
                self.pagina = pagina_valida(self.pagina + 1, total);
            }
            if self.em_voo.is_some() {
                ui.spinner();
            }
        });
    }
}

#[cfg(test)]
mod testes {
    use super::*;
    use std::io::Write;

    #[test]
    fn linha_de_comando_do_pdftoppm_escreve_o_png_no_stdout() {
        let a = argumentos_pdftoppm(OsStr::new("/livros/a b.pdf"), 7, 72);
        let t: Vec<&str> = a.iter().filter_map(|s| s.to_str()).collect();
        assert_eq!(
            t,
            ["-f", "7", "-l", "7", "-r", "72", "-png", "/livros/a b.pdf"]
        );
        // Um só argumento posicional (o arquivo): sem raiz de saída, o PNG vai ao stdout.
        assert_eq!(t.iter().filter(|x| !x.starts_with('-')).count(), 4);
        // Página 0 vira 1.
        assert_eq!(argumentos_pdftoppm(OsStr::new("x"), 0, 72)[1], "1");
    }

    #[test]
    fn linhas_de_comando_do_ddjvu_e_do_djvused() {
        let a = argumentos_ddjvu(OsStr::new("/d.djvu"), 3, 900);
        let t: Vec<&str> = a.iter().filter_map(|s| s.to_str()).collect();
        assert_eq!(t, ["-format=ppm", "-page=3", "-size=900x900", "/d.djvu"]);
        let a = argumentos_djvused(OsStr::new("/d.djvu"));
        assert_eq!(a, ["-e", "n", "/d.djvu"]);
    }

    #[test]
    fn total_de_paginas_das_ferramentas() {
        assert_eq!(
            paginas_do_pdfinfo("Title: x\nPages:           12\nEncrypted: no"),
            Some(12)
        );
        assert_eq!(paginas_do_pdfinfo("Pages: 0"), None);
        assert_eq!(paginas_do_pdfinfo("sem nada"), None);
        assert_eq!(paginas_do_djvused("245\n"), Some(245));
        assert_eq!(paginas_do_djvused("erro"), None);
    }

    #[test]
    fn pagina_fica_entre_um_e_o_total() {
        assert_eq!(pagina_valida(0, Some(10)), 1);
        assert_eq!(pagina_valida(11, Some(10)), 10);
        assert_eq!(pagina_valida(4, None), 4);
        assert_eq!(pagina_valida(5, Some(0)), 1);
    }

    #[test]
    fn tipo_da_previa_pelo_formato_ou_pela_extensao() {
        assert_eq!(tipo_da_previa(Some("pdf"), None), TipoPrevia::Pdf);
        assert_eq!(
            tipo_da_previa(Some("EPUB"), Some("/x/y.bin")),
            TipoPrevia::Epub
        );
        assert_eq!(tipo_da_previa(None, Some("/x/y.djvu")), TipoPrevia::Djvu);
        assert_eq!(
            tipo_da_previa(Some("mobi"), Some("/x/y.mobi")),
            TipoPrevia::Outro
        );
        assert_eq!(tipo_da_previa(None, None), TipoPrevia::Outro);
    }

    /// PNG 2x1 mínimo (vermelho e verde), codificado com a própria crate `png`.
    fn png_2x1() -> Vec<u8> {
        let mut v = Vec::new();
        {
            let mut e = png::Encoder::new(&mut v, 2, 1);
            e.set_color(png::ColorType::Rgb);
            e.set_depth(png::BitDepth::Eight);
            let mut w = e.write_header().unwrap();
            w.write_image_data(&[255, 0, 0, 0, 255, 0]).unwrap();
        }
        v
    }

    fn epub(arquivos: &[(&str, &[u8])]) -> Vec<u8> {
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let opc = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (nome, dados) in arquivos {
            z.start_file(*nome, opc).unwrap();
            z.write_all(dados).unwrap();
        }
        z.finish().unwrap().into_inner()
    }

    const CONTAINER: &[u8] = br#"<?xml version="1.0"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
<rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#;

    fn opf(com_capa: bool) -> String {
        let capa_meta = if com_capa {
            r#"<meta name="cover" content="capa-img"/>"#
        } else {
            ""
        };
        let capa_item = if com_capa {
            r#"<item id="capa-img" href="capa.png" media-type="image/png"/>"#
        } else {
            ""
        };
        format!(
            r#"<?xml version="1.0"?>
<package xmlns="http://www.idpf.org/2007/opf" version="2.0" unique-identifier="id">
<metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
<dc:title>Livro de teste</dc:title><dc:identifier id="id">x</dc:identifier>{capa_meta}
</metadata>
<manifest>{capa_item}<item id="c1" href="c1.xhtml" media-type="application/xhtml+xml"/></manifest>
<spine><itemref idref="c1"/></spine>
</package>"#
        )
    }

    const XHTML: &[u8] = br#"<?xml version="1.0"?>
<html xmlns="http://www.w3.org/1999/xhtml"><body><p>Era uma vez um livro pequeno que cabia numa pagina.</p></body></html>"#;

    #[test]
    fn epub_com_capa_devolve_os_bytes_da_imagem() {
        let png = png_2x1();
        let o = opf(true);
        let z = epub(&[
            ("mimetype", b"application/epub+zip"),
            ("META-INF/container.xml", CONTAINER),
            ("OEBPS/content.opf", o.as_bytes()),
            ("OEBPS/capa.png", &png),
            ("OEBPS/c1.xhtml", XHTML),
        ]);
        assert_eq!(conteudo_do_epub(&z), ConteudoEpub::Capa(png));
    }

    #[test]
    fn epub_sem_capa_mostra_o_texto_da_primeira_secao() {
        let o = opf(false);
        let z = epub(&[
            ("mimetype", b"application/epub+zip"),
            ("META-INF/container.xml", CONTAINER),
            ("OEBPS/content.opf", o.as_bytes()),
            ("OEBPS/c1.xhtml", XHTML),
        ]);
        match conteudo_do_epub(&z) {
            ConteudoEpub::Texto(t) => assert!(t.contains("Era uma vez"), "{t}"),
            outro => panic!("esperava texto, veio {outro:?}"),
        }
    }

    #[test]
    fn bytes_que_nao_sao_epub_nao_viram_capa() {
        assert_eq!(conteudo_do_epub(b"nao e um zip"), ConteudoEpub::Vazio);
    }

    #[test]
    fn decodifica_png_e_pnm_e_reduz_imagens_grandes() {
        let i = decodificar_imagem(&png_2x1()).unwrap();
        assert_eq!((i.largura, i.altura), (2, 1));
        assert_eq!(&i.rgba[..8], &[255, 0, 0, 255, 0, 255, 0, 255]);
        let mut pnm = b"P6\n# c\n2 1\n255\n".to_vec();
        pnm.extend_from_slice(&[1, 2, 3, 4, 5, 6]);
        let p = decodificar_imagem(&pnm).unwrap();
        assert_eq!(p.rgba, [1, 2, 3, 255, 4, 5, 6, 255]);
        assert!(decodificar_imagem(b"lixo").is_err());
        let grande = ImagemRgba {
            largura: 4000,
            altura: 1000,
            rgba: vec![200; 4000 * 1000 * 4],
        };
        let r = reduzir(grande, 2048);
        assert_eq!((r.largura, r.altura), (2000, 500));
        assert_eq!(r.rgba[0], 200);
    }

    #[test]
    fn renderiza_um_pdf_de_verdade_quando_o_poppler_esta_instalado() {
        if ferramenta("pdftoppm").is_none() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let pdf = tmp.path().join("t.pdf");
        std::fs::write(
            &pdf,
            "%PDF-1.1\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n\
             2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n\
             3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 100]>>endobj\n\
             trailer<</Root 1 0 R>>\n",
        )
        .unwrap();
        let r = renderizar(TipoPrevia::Pdf, &FontePrevia::Arquivo(pdf), 1, None).unwrap();
        let Renderizado::Imagem(i) = r.conteudo else {
            panic!("esperava imagem");
        };
        assert_eq!((i.largura, i.altura), (200, 100));
        assert_eq!(r.total, Some(1));
    }
}
