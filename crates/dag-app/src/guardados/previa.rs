//! Prévia visual do Guardado, no topo do painel de detalhe: um quadro do vídeo, a foto, a
//! primeira página do PDF, a miniatura da Captura da Página e as imagens do post.
//!
//! Só leitura, e nada vai para o disco, nem em temporário (ADR 0006): o `ffmpeg` e o `pdftoppm`
//! escrevem o PNG no stdout, que é decodificado na memória. O trabalho roda numa thread à parte
//! (a interface só pergunta "já chegou?" a cada quadro), com tempo-limite e o processo morto se
//! passar dele. Os caminhos saem sempre da Pasta dos Guardados pela mesma validação da mídia
//! ([`caminho_da_midia`]). O resultado fica em cache por Guardado e é descartado se o Guardado
//! mudar (mídia baixada, Captura pronta).

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::Duration;

use bancada_casca::egui;
use dag_biblio_pdf::proc::{Entrada, ErroProc, executar};

use super::Detalhe;
use crate::paginas::biblioteca::previa::{ImagemRgba, decodificar_imagem, ferramenta, reduzir};

/// Tempo máximo de uma ferramenta externa.
const TEMPO_MAXIMO: Duration = Duration::from_secs(10);
/// Teto da saída de uma ferramenta.
const SAIDA_MAXIMA: usize = 32 << 20;
/// Teto de um arquivo de imagem lido para a prévia.
const IMAGEM_MAXIMA: u64 = 64 << 20;
/// Lado maior (px) do quadro pedido ao `ffmpeg` e da página pedida ao `pdftoppm`.
const LADO_QUADRO: u32 = 800;
/// Lado maior (px) de cada miniatura da faixa de imagens e da Captura.
const LADO_MINIATURA: u32 = 480;
/// Quantas imagens do post entram na faixa.
const MAX_IMAGENS: usize = 24;
/// Quantas prévias ficam em cache.
const EM_CACHE: usize = 8;
/// Altura da faixa de miniaturas, em pontos.
const ALTURA_FAIXA: f32 = 84.0;

// ------------------------------------------------------------------------------ lógica pura

/// O que a mídia principal do Guardado é, para decidir como tirar a prévia.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TipoMidia {
    Video,
    Foto,
    Pdf,
}

impl TipoMidia {
    fn rotulo(self) -> &'static str {
        match self {
            Self::Video => "Vídeo",
            Self::Foto => "Foto",
            Self::Pdf => "PDF",
        }
    }
}

/// Tipo da mídia pelo tipo MIME (Guardado de arquivo) ou, sem ele, pela extensão do nome.
/// `None` para o que não tem imagem (áudio, tipo desconhecido sem extensão).
#[must_use]
pub fn tipo_da_midia(mime: Option<&str>, nome: &str) -> Option<TipoMidia> {
    let mime = mime.map(|m| m.trim().to_ascii_lowercase());
    if let Some(m) = mime.as_deref() {
        if m.starts_with("image/") {
            return Some(TipoMidia::Foto);
        }
        if m == "application/pdf" {
            return Some(TipoMidia::Pdf);
        }
        if m.starts_with("video/") {
            return Some(TipoMidia::Video);
        }
        if m.starts_with("audio/") {
            return None;
        }
    }
    let ext = Path::new(nome).extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" | "png" | "webp" | "gif" | "heic" | "heif" | "avif" | "bmp" => {
            Some(TipoMidia::Foto)
        }
        "pdf" => Some(TipoMidia::Pdf),
        "mp3" | "m4a" | "opus" | "ogg" | "oga" | "wav" | "flac" | "aac" => None,
        _ => Some(TipoMidia::Video),
    }
}

/// Instante (segundos) do quadro: perto de 10% da duração, no mínimo 1 s, e nunca além da
/// metade de um vídeo muito curto. Sem duração conhecida, 1 s.
#[must_use]
pub fn instante_do_quadro(duracao_s: Option<f64>) -> f64 {
    match duracao_s {
        Some(d) if d.is_finite() && d > 0.0 => (d * 0.1).max(1.0).min(d / 2.0),
        _ => 1.0,
    }
}

fn segundos(s: f64) -> String {
    let mut t = format!("{s:.2}");
    while t.ends_with('0') {
        t.pop();
    }
    if t.ends_with('.') {
        t.pop();
    }
    t
}

/// Argumentos do `ffmpeg`: um quadro em `instante_s` (`None` = foto, sem busca), reduzido a no
/// máximo `lado` px de largura, em PNG no stdout (`pipe:1`). O arquivo entra pelo protocolo
/// `file:` para um nome que comece com `-` nunca virar opção.
#[must_use]
pub fn argumentos_ffmpeg(arquivo: &Path, instante_s: Option<f64>, lado: u32) -> Vec<OsString> {
    let mut a: Vec<OsString> = ["-v", "error", "-nostdin"].map(OsString::from).to_vec();
    if let Some(s) = instante_s {
        a.extend(["-ss".into(), segundos(s.max(0.0)).into()]);
    }
    let mut entrada = OsString::from("file:");
    entrada.push(arquivo);
    a.extend(["-i".into(), entrada]);
    a.extend(
        [
            "-frames:v",
            "1",
            "-vf",
            &format!("scale='min({lado},iw)':-2"),
            "-f",
            "image2pipe",
            "-vcodec",
            "png",
            "pipe:1",
        ]
        .map(OsString::from),
    );
    a
}

/// Argumentos do `pdftoppm`: só a primeira página, em PNG com o maior lado em `lado` px. Sem
/// raiz de saída o PNG vai ao stdout (um `-` viraria um arquivo `-1.png` no disco).
#[must_use]
pub fn argumentos_pdftoppm(arquivo: &Path, lado: u32) -> Vec<OsString> {
    let mut a: Vec<OsString> = ["-png", "-f", "1", "-l", "1", "-scale-to"]
        .map(OsString::from)
        .to_vec();
    a.push(lado.to_string().into());
    a.push(arquivo.as_os_str().to_os_string());
    a
}

/// Subpasta do Guardado dentro da Pasta dos Guardados; recusa `..` e caminho absoluto.
#[must_use]
pub fn caminho_da_pasta(raiz: &Path, pasta: &str) -> Option<PathBuf> {
    let p = Path::new(pasta);
    (p.components().count() > 0 && p.components().all(|c| matches!(c, Component::Normal(_))))
        .then(|| raiz.join(p))
}

/// Nome de imagem do post: `imagem-NN.<ext>` (NN de 01 a 99).
fn e_imagem_do_post(nome: &str) -> bool {
    let Some((base, ext)) = nome.rsplit_once('.') else {
        return false;
    };
    let Some(n) = base.strip_prefix("imagem-") else {
        return false;
    };
    matches!(ext, "jpg" | "png" | "webp" | "gif")
        && n.len() == 2
        && n.bytes().all(|b| b.is_ascii_digit())
        && n != "00"
}

/// Das entradas da subpasta, as imagens do post em ordem (no máximo [`MAX_IMAGENS`]).
#[must_use]
pub fn imagens_do_post(nomes: &[String]) -> Vec<String> {
    let mut v: Vec<String> = nomes
        .iter()
        .filter(|n| e_imagem_do_post(n))
        .cloned()
        .collect();
    v.sort();
    v.truncate(MAX_IMAGENS);
    v
}

/// Nomes a tentar como miniatura local do vídeo, na ordem: o `thumbnail` do `midia.info.json`
/// (só se for um nome simples de arquivo, não uma URL nem um caminho) e os nomes que o `yt-dlp`
/// usa com `--write-thumbnail`.
#[must_use]
pub fn candidatas_de_miniatura(info_json: Option<&str>) -> Vec<String> {
    let mut v = Vec::new();
    let do_json = info_json
        .and_then(|j| serde_json::from_str::<serde_json::Value>(j).ok())
        .and_then(|j| j.get("thumbnail")?.as_str().map(str::to_string));
    if let Some(n) = do_json
        && !n.is_empty()
        && !n.contains(['/', '\\', ':'])
        && matches!(
            Path::new(&n).components().next(),
            Some(Component::Normal(_))
        )
        && !n.starts_with('.')
    {
        v.push(n);
    }
    for n in ["midia.jpg", "midia.jpeg", "midia.png"] {
        if !v.iter().any(|x| x == n) {
            v.push(n.to_string());
        }
    }
    v
}

/// As abas da prévia.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Aba {
    Principal(TipoMidia),
    Pagina,
    Imagens(usize),
}

impl Aba {
    #[must_use]
    pub fn rotulo(self) -> String {
        match self {
            Self::Principal(t) => t.rotulo().to_string(),
            Self::Pagina => "Página".to_string(),
            Self::Imagens(n) => format!("Imagens {n}"),
        }
    }

    /// Mesma aba, ignorando o contador (para manter a escolha quando o número muda).
    fn mesma(self, o: Self) -> bool {
        std::mem::discriminant(&self) == std::mem::discriminant(&o)
    }
}

/// Abas que há para mostrar, nesta ordem: mídia, Página, Imagens.
#[must_use]
pub fn abas(principal: Option<TipoMidia>, tem_pagina: bool, imagens: usize) -> Vec<Aba> {
    let mut v = Vec::new();
    if let Some(t) = principal {
        v.push(Aba::Principal(t));
    }
    if tem_pagina {
        v.push(Aba::Pagina);
    }
    if imagens > 0 {
        v.push(Aba::Imagens(imagens));
    }
    v
}

/// Maior altura da prévia: proporcional à largura do painel (16:9), entre 120 e 360 pontos.
#[must_use]
pub fn altura_da_previa(largura: f32) -> f32 {
    (largura * 9.0 / 16.0).clamp(120.0, 360.0)
}

/// Tamanho de uma imagem `(l, a)` dentro de `(max_l, max_a)`, sem ampliar e sem deformar.
#[must_use]
pub fn ajustar(imagem: (f32, f32), maximo: (f32, f32)) -> (f32, f32) {
    let (l, a) = imagem;
    if l <= 0.0 || a <= 0.0 || maximo.0 <= 0.0 || maximo.1 <= 0.0 {
        return (0.0, 0.0);
    }
    let e = (maximo.0 / l).min(maximo.1 / a).min(1.0);
    (l * e, a * e)
}

/// O que a thread precisa saber do Guardado (montado sem tocar no disco).
#[derive(Debug, Clone, PartialEq)]
pub struct PedidoPrevia {
    /// Subpasta do Guardado, já validada.
    pub pasta: PathBuf,
    /// Mídia principal: arquivo e tipo.
    pub midia: Option<(PathBuf, TipoMidia)>,
    pub duracao_s: Option<f64>,
}

/// Pedido de prévia do Guardado, ou `None` se ele não tem subpasta na Pasta dos Guardados.
#[must_use]
pub fn pedido_do_detalhe(d: &Detalhe) -> Option<PedidoPrevia> {
    let raiz = Path::new(d.raiz.as_deref()?);
    let pasta = caminho_da_pasta(raiz, d.info.pasta.as_deref()?)?;
    let midia = d.arquivo().and_then(|arquivo| {
        let nome = d.info.midia.as_deref()?;
        let mime = d.info.arquivo.as_ref().map(|a| a.mime.as_str());
        Some((arquivo, tipo_da_midia(mime, nome)?))
    });
    Some(PedidoPrevia {
        pasta,
        midia,
        duracao_s: d.info.duracao_s,
    })
}

/// O que identifica a prévia no cache: muda quando a mídia ou a Captura mudam.
#[derive(Debug, Clone, PartialEq)]
pub struct ChavePrevia {
    id: i64,
    pedido: PedidoPrevia,
    captura: Option<(String, u32, Option<i64>)>,
}

/// Chave de cache do Guardado, ou `None` se ele não tem prévia possível.
#[must_use]
pub fn chave_da_previa(d: &Detalhe) -> Option<ChavePrevia> {
    Some(ChavePrevia {
        id: d.info.id,
        pedido: pedido_do_detalhe(d)?,
        captura: d
            .captura
            .as_ref()
            .map(|c| (c.estado.clone(), c.imagens, c.capturado_em)),
    })
}

// ------------------------------------------------------------------------- trabalho em thread

/// Por que não há imagem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SemImagem {
    /// A ferramenta não está instalada (nome do programa).
    SemFerramenta(&'static str),
    Falhou(String),
}

impl SemImagem {
    /// Texto do espaço da prévia.
    #[must_use]
    pub fn texto(&self) -> String {
        match self {
            Self::SemFerramenta("pdftoppm") => "Sem prévia (instale o poppler-utils)".into(),
            Self::SemFerramenta(n) => format!("Sem prévia (instale o {n})"),
            Self::Falhou(e) => format!("Sem prévia ({e})"),
        }
    }
}

/// Uma imagem (ou o motivo de não haver) e o arquivo que ela representa.
#[derive(Debug, Clone)]
pub struct Bruta {
    pub arquivo: PathBuf,
    pub imagem: Result<ImagemRgba, SemImagem>,
}

/// O que a thread devolve.
#[derive(Debug, Clone, Default)]
pub struct Bruto {
    pub principal: Option<(TipoMidia, Bruta)>,
    pub pagina: Option<Bruta>,
    pub imagens: Vec<Bruta>,
}

fn saida_de(programa: &'static str, args: &[OsString]) -> Result<Vec<u8>, SemImagem> {
    let Some(caminho) = ferramenta(programa) else {
        return Err(SemImagem::SemFerramenta(programa));
    };
    match executar(
        &caminho,
        args,
        Entrada::Nenhuma,
        &[],
        TEMPO_MAXIMO,
        SAIDA_MAXIMA,
    ) {
        Ok(s) if s.sucesso && !s.stdout.is_empty() => Ok(s.stdout),
        Ok(s) => Err(SemImagem::Falhou(
            s.stderr.lines().next().unwrap_or("sem saída").to_string(),
        )),
        Err(ErroProc::Timeout(_)) => Err(SemImagem::Falhou(format!(
            "o {programa} demorou mais de {} s",
            TEMPO_MAXIMO.as_secs()
        ))),
        Err(e) => Err(SemImagem::Falhou(e.to_string())),
    }
}

fn decodificar(bytes: &[u8], maximo: u32) -> Result<ImagemRgba, SemImagem> {
    decodificar_imagem(bytes)
        .map(|i| reduzir(i, maximo))
        .map_err(SemImagem::Falhou)
}

fn ler_imagem(arquivo: &Path) -> Result<Vec<u8>, SemImagem> {
    let meta = std::fs::metadata(arquivo).map_err(|e| SemImagem::Falhou(e.to_string()))?;
    if !meta.is_file() || meta.len() > IMAGEM_MAXIMA {
        return Err(SemImagem::Falhou("arquivo de imagem grande demais".into()));
    }
    std::fs::read(arquivo).map_err(|e| SemImagem::Falhou(e.to_string()))
}

/// Imagem de um arquivo (PNG, JPEG ou PNM direto; o resto, como WebP, pelo `ffmpeg`).
fn imagem_do_arquivo(arquivo: &Path, maximo: u32) -> Result<ImagemRgba, SemImagem> {
    let direto = ler_imagem(arquivo).and_then(|b| decodificar(&b, maximo));
    if direto.is_ok() {
        return direto;
    }
    match saida_de("ffmpeg", &argumentos_ffmpeg(arquivo, None, maximo)) {
        Ok(png) => decodificar(&png, maximo),
        Err(SemImagem::SemFerramenta(_)) => direto,
        Err(e) => Err(e),
    }
}

fn quadro_do_video(
    arquivo: &Path,
    pasta: &Path,
    duracao_s: Option<f64>,
) -> Result<ImagemRgba, SemImagem> {
    let instante = instante_do_quadro(duracao_s);
    let mut r = saida_de(
        "ffmpeg",
        &argumentos_ffmpeg(arquivo, Some(instante), LADO_QUADRO),
    );
    // Instante além do fim (duração errada no Catálogo): tenta o primeiro quadro.
    if matches!(&r, Err(SemImagem::Falhou(e)) if !e.contains("demorou")) {
        r = saida_de(
            "ffmpeg",
            &argumentos_ffmpeg(arquivo, Some(0.0), LADO_QUADRO),
        );
    }
    match r {
        Ok(png) => decodificar(&png, LADO_QUADRO),
        Err(SemImagem::SemFerramenta(f)) => {
            miniatura_local(pasta).ok_or(SemImagem::SemFerramenta(f))
        }
        Err(e) => Err(e),
    }
}

/// Miniatura que já está na subpasta (sem ffmpeg não se baixa nada: só se usa o que há).
fn miniatura_local(pasta: &Path) -> Option<ImagemRgba> {
    let info = std::fs::read_to_string(pasta.join("midia.info.json")).ok();
    candidatas_de_miniatura(info.as_deref())
        .into_iter()
        .find_map(|n| {
            let bytes = ler_imagem(&pasta.join(n)).ok()?;
            decodificar(&bytes, LADO_QUADRO).ok()
        })
}

fn primeira_pagina_do_pdf(arquivo: &Path) -> Result<ImagemRgba, SemImagem> {
    let png = saida_de("pdftoppm", &argumentos_pdftoppm(arquivo, LADO_QUADRO))?;
    decodificar(&png, LADO_QUADRO)
}

/// Gera a prévia (roda na thread de fundo).
#[must_use]
pub fn gerar(p: &PedidoPrevia) -> Bruto {
    let mut b = Bruto::default();
    if let Some((arquivo, tipo)) = &p.midia {
        let imagem = match tipo {
            TipoMidia::Video => quadro_do_video(arquivo, &p.pasta, p.duracao_s),
            TipoMidia::Foto => imagem_do_arquivo(arquivo, LADO_QUADRO),
            TipoMidia::Pdf => primeira_pagina_do_pdf(arquivo),
        };
        b.principal = Some((
            *tipo,
            Bruta {
                arquivo: arquivo.clone(),
                imagem,
            },
        ));
    }
    let captura = p.pasta.join("captura.png");
    if captura.is_file() {
        b.pagina = Some(Bruta {
            imagem: imagem_do_arquivo(&captura, LADO_MINIATURA),
            arquivo: captura,
        });
    }
    let nomes: Vec<String> = std::fs::read_dir(&p.pasta)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    for n in imagens_do_post(&nomes) {
        let arquivo = p.pasta.join(n);
        if let Ok(i) = ler_imagem(&arquivo).and_then(|bytes| decodificar(&bytes, LADO_MINIATURA)) {
            b.imagens.push(Bruta {
                arquivo,
                imagem: Ok(i),
            });
        }
    }
    b
}

// ------------------------------------------------------------------------------------ estado

struct Tela {
    arquivo: PathBuf,
    textura: Result<egui::TextureHandle, SemImagem>,
}

struct Pronta {
    principal: Option<(TipoMidia, Tela)>,
    pagina: Option<Tela>,
    imagens: Vec<Tela>,
}

fn tela(ctx: &egui::Context, nome: &str, b: Bruta) -> Tela {
    Tela {
        textura: b.imagem.map(|i| {
            let img = egui::ColorImage::from_rgba_unmultiplied(
                [i.largura as usize, i.altura as usize],
                &i.rgba,
            );
            ctx.load_texture(nome.to_string(), img, egui::TextureOptions::LINEAR)
        }),
        arquivo: b.arquivo,
    }
}

fn texturas(ctx: &egui::Context, id: i64, b: Bruto) -> Pronta {
    Pronta {
        principal: b
            .principal
            .map(|(t, x)| (t, tela(ctx, &format!("guardado-{id}-principal"), x))),
        pagina: b
            .pagina
            .map(|x| tela(ctx, &format!("guardado-{id}-pagina"), x)),
        imagens: b
            .imagens
            .into_iter()
            .enumerate()
            .map(|(i, x)| tela(ctx, &format!("guardado-{id}-imagem-{i}"), x))
            .collect(),
    }
}

/// Estado da prévia: cache por Guardado, o trabalho em voo e a aba escolhida.
#[derive(Default)]
pub struct EstadoPrevia {
    cache: Vec<(ChavePrevia, Pronta)>,
    em_voo: Option<(ChavePrevia, Receiver<Bruto>)>,
    aba: Option<Aba>,
    aba_de: Option<i64>,
}

impl std::fmt::Debug for EstadoPrevia {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "EstadoPrevia({} em cache)", self.cache.len())
    }
}

/// O que o clique na prévia pede.
#[derive(Debug, Clone, PartialEq)]
pub enum CliquePrevia {
    /// Abre o vídeo no mpv, do começo.
    Video,
    /// Abre a imagem (ou o PDF) no visualizador do sistema.
    Imagem(PathBuf),
}

impl EstadoPrevia {
    /// Esquece o que está em voo e o cache (outro Catálogo, por exemplo).
    pub fn limpar(&mut self) {
        *self = Self::default();
    }

    fn recolher(&mut self, ctx: &egui::Context) {
        let Some((_, rx)) = &self.em_voo else {
            return;
        };
        let bruto = match rx.try_recv() {
            Ok(b) => b,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Bruto::default(),
        };
        let Some((chave, _)) = self.em_voo.take() else {
            return;
        };
        let pronta = texturas(ctx, chave.id, bruto);
        self.cache.retain(|(c, _)| *c != chave);
        self.cache.push((chave, pronta));
        while self.cache.len() > EM_CACHE {
            self.cache.remove(0);
        }
    }

    fn pedir(&mut self, ctx: &egui::Context, chave: &ChavePrevia) {
        if self.em_voo.as_ref().is_some_and(|(c, _)| c == chave) {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let pedido = chave.pedido.clone();
        let ctx = ctx.clone();
        let ok = std::thread::Builder::new()
            .name("dag-guardado-previa".into())
            .spawn(move || {
                let _ = tx.send(gerar(&pedido));
                ctx.request_repaint();
            })
            .is_ok();
        // Trocar de Guardado larga o trabalho anterior: a thread termina sozinha (no máximo o
        // tempo-limite) e o resultado dela é descartado.
        self.em_voo = ok.then(|| (chave.clone(), rx));
    }

    /// Desenha a prévia do Guardado `d`, se ele tem uma. Devolve o clique do usuário.
    pub fn desenhar(&mut self, ui: &mut egui::Ui, d: &Detalhe) -> Option<CliquePrevia> {
        let chave = chave_da_previa(d)?;
        self.recolher(ui.ctx());
        if self.em_voo.as_ref().is_some_and(|(c, _)| *c != chave) {
            self.em_voo = None;
        }
        let Some(i) = self.cache.iter().position(|(c, _)| *c == chave) else {
            self.pedir(ui.ctx(), &chave);
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak("Gerando a prévia…");
            });
            return None;
        };
        let pronta = &self.cache[i].1;
        let todas = abas(
            pronta.principal.as_ref().map(|(t, _)| *t),
            pronta.pagina.is_some(),
            pronta.imagens.len(),
        );
        if todas.is_empty() {
            return None;
        }
        if self.aba_de != Some(d.info.id) {
            self.aba_de = Some(d.info.id);
            self.aba = None;
        }
        let atual = self
            .aba
            .and_then(|a| todas.iter().copied().find(|t| t.mesma(a)))
            .unwrap_or(todas[0]);
        if todas.len() > 1 {
            ui.horizontal(|ui| {
                for a in &todas {
                    if ui.selectable_label(*a == atual, a.rotulo()).clicked() {
                        self.aba = Some(*a);
                    }
                }
            });
        }
        let pronta = &self.cache[i].1;
        let maxima = altura_da_previa(ui.available_width());
        match atual {
            Aba::Principal(t) => pronta
                .principal
                .as_ref()
                .and_then(|(_, x)| quadro(ui, x, maxima, t == TipoMidia::Video)),
            Aba::Pagina => pronta
                .pagina
                .as_ref()
                .and_then(|x| quadro(ui, x, maxima, false)),
            Aba::Imagens(_) => faixa(ui, &pronta.imagens),
        }
    }
}

/// Uma imagem grande, clicável; sem imagem, o espaço com o motivo.
fn quadro(ui: &mut egui::Ui, t: &Tela, maxima: f32, video: bool) -> Option<CliquePrevia> {
    let acao = || {
        if video {
            CliquePrevia::Video
        } else {
            CliquePrevia::Imagem(t.arquivo.clone())
        }
    };
    match &t.textura {
        Ok(tex) => {
            let (l, a) = ajustar(
                (tex.size_vec2().x, tex.size_vec2().y),
                (ui.available_width(), maxima),
            );
            let r = ui
                .add(
                    egui::Image::new(egui::load::SizedTexture::new(tex.id(), egui::vec2(l, a)))
                        .sense(egui::Sense::click()),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(if video {
                    "Abre o vídeo no mpv"
                } else {
                    "Abre no visualizador do sistema"
                });
            r.clicked().then(acao)
        }
        Err(e) => {
            let h = (maxima * 0.5).max(80.0);
            let (rect, r) =
                ui.allocate_exact_size(egui::vec2(ui.available_width(), h), egui::Sense::click());
            ui.painter()
                .rect_filled(rect, 4.0, ui.visuals().faint_bg_color);
            let icone = if video { "▶" } else { "🖼" };
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                format!("{icone}\n{}", e.texto()),
                egui::TextStyle::Body.resolve(ui.style()),
                ui.visuals().weak_text_color(),
            );
            let r = r.on_hover_cursor(egui::CursorIcon::PointingHand);
            r.clicked().then(acao)
        }
    }
}

/// Faixa de miniaturas, rolável de lado; devolve a imagem clicada.
fn faixa(ui: &mut egui::Ui, imagens: &[Tela]) -> Option<CliquePrevia> {
    let mut clique = None;
    egui::ScrollArea::horizontal()
        .id_salt("guardados-previa-faixa")
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                for t in imagens {
                    let Ok(tex) = &t.textura else { continue };
                    let (l, a) = ajustar(
                        (tex.size_vec2().x, tex.size_vec2().y),
                        (ALTURA_FAIXA * 2.0, ALTURA_FAIXA),
                    );
                    let r = ui
                        .add(
                            egui::Image::new(egui::load::SizedTexture::new(
                                tex.id(),
                                egui::vec2(l, a),
                            ))
                            .sense(egui::Sense::click()),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text("Abre no visualizador do sistema");
                    if r.clicked() {
                        clique = Some(CliquePrevia::Imagem(t.arquivo.clone()));
                    }
                }
            });
        });
    clique
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn tipo_pela_mime_e_pela_extensao() {
        assert_eq!(
            tipo_da_midia(Some("image/jpeg"), "arquivo.jpg"),
            Some(TipoMidia::Foto)
        );
        assert_eq!(
            tipo_da_midia(Some("application/pdf"), "arquivo.pdf"),
            Some(TipoMidia::Pdf)
        );
        assert_eq!(
            tipo_da_midia(Some("video/mp4"), "arquivo.mp4"),
            Some(TipoMidia::Video)
        );
        assert_eq!(tipo_da_midia(Some("audio/mpeg"), "arquivo.mp3"), None);
        assert_eq!(tipo_da_midia(None, "midia.mp4"), Some(TipoMidia::Video));
        assert_eq!(tipo_da_midia(None, "midia.webm"), Some(TipoMidia::Video));
        assert_eq!(tipo_da_midia(None, "foto.JPG"), Some(TipoMidia::Foto));
        assert_eq!(tipo_da_midia(None, "midia.m4a"), None);
        assert_eq!(tipo_da_midia(None, "semextensao"), None);
    }

    #[test]
    fn instante_e_dez_por_cento_com_minimo_de_um_segundo() {
        assert!((instante_do_quadro(Some(600.0)) - 60.0).abs() < 1e-9);
        assert!((instante_do_quadro(Some(30.0)) - 3.0).abs() < 1e-9);
        // Curto: 1 s, e nunca além da metade.
        assert!((instante_do_quadro(Some(8.0)) - 1.0).abs() < 1e-9);
        assert!((instante_do_quadro(Some(1.0)) - 0.5).abs() < 1e-9);
        assert!((instante_do_quadro(None) - 1.0).abs() < 1e-9);
        assert!((instante_do_quadro(Some(f64::NAN)) - 1.0).abs() < 1e-9);
        assert!((instante_do_quadro(Some(0.0)) - 1.0).abs() < 1e-9);
    }

    fn texto(a: &[OsString]) -> Vec<String> {
        a.iter().map(|s| s.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn ffmpeg_busca_antes_da_entrada_e_escreve_o_png_no_stdout() {
        let a = texto(&argumentos_ffmpeg(
            Path::new("/g/a/midia.mp4"),
            Some(60.0),
            800,
        ));
        assert_eq!(
            a,
            [
                "-v",
                "error",
                "-nostdin",
                "-ss",
                "60",
                "-i",
                "file:/g/a/midia.mp4",
                "-frames:v",
                "1",
                "-vf",
                "scale='min(800,iw)':-2",
                "-f",
                "image2pipe",
                "-vcodec",
                "png",
                "pipe:1"
            ]
        );
        let foto = texto(&argumentos_ffmpeg(Path::new("-x.webp"), None, 480));
        assert!(!foto.contains(&"-ss".to_string()));
        assert!(foto.contains(&"file:-x.webp".to_string()));
        assert_eq!(foto.last().map(String::as_str), Some("pipe:1"));
        let frac = texto(&argumentos_ffmpeg(Path::new("/v"), Some(2.5), 800));
        assert_eq!(frac[4], "2.5");
    }

    #[test]
    fn pdftoppm_so_a_primeira_pagina_sem_raiz_de_saida() {
        let a = texto(&argumentos_pdftoppm(Path::new("/g/a/arquivo.pdf"), 800));
        assert_eq!(
            a,
            [
                "-png",
                "-f",
                "1",
                "-l",
                "1",
                "-scale-to",
                "800",
                "/g/a/arquivo.pdf"
            ]
        );
        // Sem `-` no fim: ele viraria um arquivo `-1.png` em disco.
        assert_ne!(a.last().map(String::as_str), Some("-"));
    }

    #[test]
    fn pasta_recusa_saida_da_raiz() {
        let raiz = Path::new("/guardados");
        assert_eq!(
            caminho_da_pasta(raiz, "2026/abc"),
            Some(PathBuf::from("/guardados/2026/abc"))
        );
        assert_eq!(caminho_da_pasta(raiz, "../fora"), None);
        assert_eq!(caminho_da_pasta(raiz, "/etc"), None);
        assert_eq!(caminho_da_pasta(raiz, "a/../../b"), None);
        assert_eq!(caminho_da_pasta(raiz, ""), None);
    }

    #[test]
    fn imagens_do_post_em_ordem_e_so_nomes_validos() {
        let nomes: Vec<String> = [
            "imagem-02.jpg",
            "imagem-01.png",
            "imagem-00.jpg",
            "imagem-1.jpg",
            "imagem-03.bmp",
            "captura.png",
            "imagem-10.webp",
            "ximagem-04.jpg",
            "midia.mp4",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(
            imagens_do_post(&nomes),
            ["imagem-01.png", "imagem-02.jpg", "imagem-10.webp"]
        );
        let muitas: Vec<String> = (1..=60).map(|i| format!("imagem-{i:02}.jpg")).collect();
        assert_eq!(imagens_do_post(&muitas).len(), MAX_IMAGENS);
    }

    #[test]
    fn miniatura_local_so_aceita_nome_simples() {
        assert_eq!(
            candidatas_de_miniatura(Some(r#"{"thumbnail":"capa.jpg"}"#)),
            ["capa.jpg", "midia.jpg", "midia.jpeg", "midia.png"]
        );
        for ruim in [
            "https://x/y.jpg",
            "../a.jpg",
            "a/b.jpg",
            ".oculto",
            "c:d.jpg",
            "",
        ] {
            let j = format!(r#"{{"thumbnail":"{ruim}"}}"#);
            assert_eq!(
                candidatas_de_miniatura(Some(&j)),
                ["midia.jpg", "midia.jpeg", "midia.png"],
                "{ruim}"
            );
        }
        assert_eq!(candidatas_de_miniatura(None).len(), 3);
        assert_eq!(candidatas_de_miniatura(Some("não é json")).len(), 3);
        // Sem repetir quando o thumbnail já é um dos nomes padrão.
        assert_eq!(
            candidatas_de_miniatura(Some(r#"{"thumbnail":"midia.jpg"}"#)).len(),
            3
        );
    }

    #[test]
    fn abas_na_ordem_midia_pagina_imagens() {
        assert!(abas(None, false, 0).is_empty());
        assert_eq!(
            abas(Some(TipoMidia::Foto), false, 0),
            [Aba::Principal(TipoMidia::Foto)]
        );
        let todas = abas(Some(TipoMidia::Video), true, 3);
        assert_eq!(
            todas.iter().map(|a| a.rotulo()).collect::<Vec<_>>(),
            ["Vídeo", "Página", "Imagens 3"]
        );
        assert_eq!(abas(None, true, 2), [Aba::Pagina, Aba::Imagens(2)]);
        assert!(Aba::Imagens(2).mesma(Aba::Imagens(5)));
        assert!(!Aba::Pagina.mesma(Aba::Imagens(5)));
    }

    #[test]
    fn altura_proporcional_a_largura_com_limites() {
        assert!((altura_da_previa(640.0) - 360.0).abs() < 1e-3);
        assert!((altura_da_previa(320.0) - 180.0).abs() < 1e-3);
        assert!((altura_da_previa(100.0) - 120.0).abs() < 1e-3);
        assert!((altura_da_previa(5000.0) - 360.0).abs() < 1e-3);
    }

    #[test]
    fn ajuste_nao_amplia_nem_deforma() {
        assert_eq!(ajustar((800.0, 400.0), (400.0, 400.0)), (400.0, 200.0));
        assert_eq!(ajustar((400.0, 800.0), (400.0, 200.0)), (100.0, 200.0));
        assert_eq!(ajustar((100.0, 50.0), (400.0, 400.0)), (100.0, 50.0));
        assert_eq!(ajustar((0.0, 50.0), (400.0, 400.0)), (0.0, 0.0));
    }

    #[test]
    fn mensagens_de_falta_de_ferramenta() {
        assert_eq!(
            SemImagem::SemFerramenta("ffmpeg").texto(),
            "Sem prévia (instale o ffmpeg)"
        );
        assert!(
            SemImagem::SemFerramenta("pdftoppm")
                .texto()
                .contains("poppler")
        );
        assert_eq!(SemImagem::Falhou("x".into()).texto(), "Sem prévia (x)");
    }

    fn detalhe(raiz: Option<&str>, pasta: Option<&str>, midia: Option<&str>) -> Detalhe {
        use dag_core::{EstadoGuardado, EstadoTranscricao, GuardadoInfo};
        let info: GuardadoInfo = serde_json::from_value(serde_json::json!({
            "id": 7, "url": "https://x/y", "plataforma": "youtube", "texto": "",
            "titulo": null, "autor": null, "duracao_s": 100.0, "data_envio": null,
            "recebido_em": 1, "estado": EstadoGuardado::ComMidia, "transcricao": EstadoTranscricao::Pendente,
            "pasta": pasta, "midia": midia, "tags": [], "tags_sugeridas": [], "segmentos": 0,
            "tentativas": 0, "proxima_tentativa": null, "ultimo_erro": null, "causa_erro": null
        }))
        .unwrap();
        Detalhe {
            info,
            segmentos: Vec::new(),
            raiz: raiz.map(String::from),
            falantes: Vec::new(),
            captura: None,
        }
    }

    #[test]
    fn pedido_so_com_pasta_valida_dentro_da_raiz() {
        let d = detalhe(Some("/g"), Some("2026/a"), Some("midia.mp4"));
        let p = pedido_do_detalhe(&d).unwrap();
        assert_eq!(p.pasta, PathBuf::from("/g/2026/a"));
        assert_eq!(
            p.midia,
            Some((PathBuf::from("/g/2026/a/midia.mp4"), TipoMidia::Video))
        );
        assert_eq!(p.duracao_s, Some(100.0));
        assert!(pedido_do_detalhe(&detalhe(Some("/g"), Some("../x"), Some("m.mp4"))).is_none());
        assert!(pedido_do_detalhe(&detalhe(Some("/g"), Some("/abs"), Some("m.mp4"))).is_none());
        assert!(pedido_do_detalhe(&detalhe(None, Some("a"), Some("m.mp4"))).is_none());
        // Mídia com nome que foge da pasta: sem mídia, mas a subpasta ainda serve à Captura.
        let fuga = pedido_do_detalhe(&detalhe(Some("/g"), Some("a"), Some("../m.mp4"))).unwrap();
        assert_eq!(fuga.midia, None);
        assert!(chave_da_previa(&d).is_some());
        assert_eq!(chave_da_previa(&d), chave_da_previa(&d));
    }

    #[test]
    fn gerar_acha_captura_e_imagens_na_subpasta_sem_gravar_nada() {
        let tmp = tempfile::tempdir().unwrap();
        let pasta = tmp.path().join("a");
        std::fs::create_dir(&pasta).unwrap();
        let png = |w: u32, h: u32| {
            let mut v = Vec::new();
            let mut e = png::Encoder::new(&mut v, w, h);
            e.set_color(png::ColorType::Rgba);
            e.set_depth(png::BitDepth::Eight);
            let mut w_ = e.write_header().unwrap();
            w_.write_image_data(&vec![200; (w * h * 4) as usize])
                .unwrap();
            drop(w_);
            v
        };
        std::fs::write(pasta.join("captura.png"), png(40, 20)).unwrap();
        std::fs::write(pasta.join("imagem-01.png"), png(8, 8)).unwrap();
        std::fs::write(pasta.join("imagem-02.png"), b"lixo").unwrap();
        let antes = std::fs::read_dir(&pasta).unwrap().count();
        let b = gerar(&PedidoPrevia {
            pasta: pasta.clone(),
            midia: None,
            duracao_s: None,
        });
        assert!(b.principal.is_none());
        let pagina = b.pagina.unwrap();
        assert_eq!(pagina.arquivo, pasta.join("captura.png"));
        assert_eq!(pagina.imagem.unwrap().largura, 40);
        // A imagem corrompida some da faixa.
        assert_eq!(b.imagens.len(), 1);
        assert_eq!(std::fs::read_dir(&pasta).unwrap().count(), antes);
    }

    #[test]
    fn video_sem_ffmpeg_usa_miniatura_local_ou_avisa() {
        let tmp = tempfile::tempdir().unwrap();
        // Sem nada local e sem a ferramenta, o motivo é o da ferramenta.
        assert!(miniatura_local(tmp.path()).is_none());
        let mut v = Vec::new();
        let mut e = png::Encoder::new(&mut v, 4, 4);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Eight);
        let mut w = e.write_header().unwrap();
        w.write_image_data(&[255; 64]).unwrap();
        drop(w);
        std::fs::write(tmp.path().join("midia.png"), v).unwrap();
        assert_eq!(miniatura_local(tmp.path()).unwrap().largura, 4);
    }

    #[test]
    fn quadro_de_video_real_quando_ha_ffmpeg() {
        if ferramenta("ffmpeg").is_none() {
            return;
        }
        let tmp = tempfile::tempdir().unwrap();
        let video = tmp.path().join("midia.mp4");
        let ok = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=d=3:s=320x240",
                "-y",
            ])
            .arg(&video)
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            return;
        }
        let b = gerar(&PedidoPrevia {
            pasta: tmp.path().to_path_buf(),
            midia: Some((video, TipoMidia::Video)),
            duracao_s: Some(3.0),
        });
        let (tipo, q) = b.principal.unwrap();
        assert_eq!(tipo, TipoMidia::Video);
        assert_eq!(q.imagem.unwrap().largura, 320);
    }
}
