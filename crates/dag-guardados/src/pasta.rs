//! **A Pasta dos Guardados** (ADR 0010): a única pasta onde o DAG cria arquivos, e este módulo é
//! a única porta de escrita em disco do crate.
//!
//! Regras que o código impõe, não só documenta:
//!
//! * Toda escrita cai dentro de `<raiz>/<subpasta>/`, onde `<subpasta>` é um nome simples (sem
//!   `/`, sem `..`), é pasta de verdade e não link simbólico. Não há como pedir um caminho
//!   arbitrário.
//! * Só se grava [`ARQUIVOS_GRAVAVEIS`] (metadados, Transcrição e Captura da Página) e as fotos
//!   `imagem-NN.<ext>` da Captura. Mídia nunca é criada, sobrescrita nem apagada aqui: quem a
//!   escreve é o yt-dlp, com `cwd` na subpasta.
//! * Reescrever os metadados é atômico (arquivo temporário vizinho e `rename`).
//! * O arquivo de um Guardado de arquivo (foto, PDF ou vídeo enviado pelo Hub, ADR 0017) entra
//!   por [`ArquivoEmGravacao`]: grava num `.arquivo.parcial` (retomável), confere tamanho e
//!   SHA-256 e só então vira `arquivo.<ext>` (extensão fixa pelo tipo de mídia), sem nunca
//!   sobrescrever um `arquivo.<ext>` que já exista.
//! * Nada aqui apaga arquivo.

use std::fs;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use dag_core::ArquivoGuardado;
use sha2::{Digest, Sha256};

use crate::erro::{ErroGuardados, Resultado};

/// Arquivos que o DAG escreve dentro da subpasta de um Guardado: os metadados, a Transcrição e a
/// Captura da Página (imagem da página inteira, HTML, texto legível e comentários visíveis).
pub const ARQUIVOS_GRAVAVEIS: [&str; 7] = [
    "metadados.json",
    "transcricao.json",
    "transcricao.txt",
    "captura.png",
    "captura.html",
    "captura.txt",
    "comentarios.txt",
];

/// Extensões das fotos do post guardadas pela Captura.
pub const EXTENSOES_DE_IMAGEM: [&str; 4] = ["jpg", "png", "webp", "gif"];

/// Nome de foto da Captura: `imagem-NN.<ext>` (NN de 01 a 99).
#[must_use]
pub fn nome_de_imagem(indice: u32, extensao: &str) -> Option<String> {
    if (1..=99).contains(&indice) && EXTENSOES_DE_IMAGEM.contains(&extensao) {
        Some(format!("imagem-{indice:02}.{extensao}"))
    } else {
        None
    }
}

fn e_imagem_da_captura(arquivo: &str) -> bool {
    let Some((base, ext)) = arquivo.rsplit_once('.') else {
        return false;
    };
    let Some(n) = base.strip_prefix("imagem-") else {
        return false;
    };
    EXTENSOES_DE_IMAGEM.contains(&ext)
        && n.len() == 2
        && n.bytes().all(|b| b.is_ascii_digit())
        && n != "00"
}

/// Extensão com que o arquivo de um Guardado de arquivo é gravado, pelo tipo de mídia (lista
/// fixa: nada vem do nome que o aparelho mandou). `None` = tipo que os Guardados não aceitam.
#[must_use]
pub fn extensao_do_mime(mime: &str) -> Option<&'static str> {
    Some(match mime.trim().to_ascii_lowercase().as_str() {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "application/pdf" => "pdf",
        "video/mp4" => "mp4",
        "video/quicktime" => "mov",
        "video/webm" => "webm",
        "video/x-matroska" => "mkv",
        "video/3gpp" => "3gp",
        "video/mpeg" => "mpg",
        "video/x-msvideo" => "avi",
        _ => return None,
    })
}

/// Nome do arquivo gravado para este tipo de mídia (`arquivo.pdf`).
#[must_use]
pub fn nome_do_arquivo_enviado(mime: &str) -> Option<String> {
    extensao_do_mime(mime).map(|e| format!("arquivo.{e}"))
}

const PARCIAL: &str = ".arquivo.parcial";

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// SHA-256 e tamanho de um arquivo, lido em fluxo.
fn resumo_do_arquivo(caminho: &Path) -> std::io::Result<(u64, Sha256)> {
    let mut f = fs::File::open(caminho)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    let mut total = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        total += n as u64;
    }
    Ok((total, h))
}

/// O arquivo de um Guardado de arquivo sendo gravado, em pedaços, na subpasta dele. Retomável:
/// reabrir encontra o `.arquivo.parcial` e continua de onde parou ([`escrito`](Self::escrito)).
#[derive(Debug)]
pub struct ArquivoEmGravacao {
    arquivo: fs::File,
    parcial: PathBuf,
    destino: PathBuf,
    nome: String,
    tamanho: u64,
    sha256: String,
    escrito: u64,
    hash: Sha256,
}

impl ArquivoEmGravacao {
    /// Tamanho declarado do arquivo.
    #[must_use]
    pub fn tamanho(&self) -> u64 {
        self.tamanho
    }

    /// Quantos bytes já estão gravados (de onde a retomada deve continuar).
    #[must_use]
    pub fn escrito(&self) -> u64 {
        self.escrito
    }

    /// Acrescenta o próximo pedaço.
    ///
    /// # Errors
    /// [`ErroGuardados::Fonte`] se passar do tamanho declarado; E/S.
    pub fn gravar(&mut self, bytes: &[u8]) -> Resultado<()> {
        if self.escrito + bytes.len() as u64 > self.tamanho {
            return Err(ErroGuardados::Fonte(
                "o arquivo recebido é maior do que o declarado".into(),
            ));
        }
        self.arquivo.write_all(bytes)?;
        self.hash.update(bytes);
        self.escrito += bytes.len() as u64;
        Ok(())
    }

    /// Descarta o que foi gravado e recomeça do zero (o parcial é truncado, não apagado).
    ///
    /// # Errors
    /// E/S.
    pub fn recomecar(&mut self) -> Resultado<()> {
        self.arquivo = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&self.parcial)?;
        self.hash = Sha256::new();
        self.escrito = 0;
        Ok(())
    }

    /// Confere tamanho e SHA-256 e, estando certos, grava o arquivo definitivo (`arquivo.<ext>`)
    /// e devolve o nome. Se não conferem, o parcial é truncado (o próximo envio começa limpo) e
    /// o erro diz por quê.
    ///
    /// # Errors
    /// [`ErroGuardados::Fonte`] se tamanho ou SHA-256 não batem (corrupção no caminho: vale
    /// tentar de novo); [`ErroGuardados::Pasta`] se o
    /// destino já existe com outro conteúdo; E/S.
    pub fn concluir(mut self) -> Resultado<String> {
        self.arquivo.sync_all()?;
        if self.escrito != self.tamanho {
            let (a, d) = (self.escrito, self.tamanho);
            self.recomecar()?;
            return Err(ErroGuardados::Fonte(format!(
                "o arquivo recebido tem {a} bytes, o Envio declarou {d}"
            )));
        }
        if hex(&self.hash.clone().finalize()) != self.sha256 {
            self.recomecar()?;
            return Err(ErroGuardados::Fonte(
                "o SHA-256 do arquivo recebido não confere com o do Envio".into(),
            ));
        }
        if fs::symlink_metadata(&self.destino).is_ok() {
            return Err(ErroGuardados::Pasta(format!(
                "{} já existe: o DAG não sobrescreve arquivo da Pasta dos Guardados",
                self.destino.display()
            )));
        }
        fs::rename(&self.parcial, &self.destino)?;
        Ok(self.nome)
    }
}

/// A Pasta dos Guardados aberta.
#[derive(Debug, Clone)]
pub struct PastaDosGuardados {
    raiz: PathBuf,
}

fn nome_simples(n: &str) -> bool {
    !n.is_empty() && n.len() <= 200 && n != "." && n != ".." && !n.contains(['/', '\\', '\0'])
}

impl PastaDosGuardados {
    /// Abre (criando só a própria pasta, se faltar) a Pasta dos Guardados.
    ///
    /// # Errors
    /// [`ErroGuardados::Pasta`] se o caminho não for absoluto ou existir e não for uma pasta.
    pub fn abrir(raiz: &Path) -> Resultado<Self> {
        if !raiz.is_absolute() {
            return Err(ErroGuardados::Pasta(format!(
                "{} não é um caminho absoluto",
                raiz.display()
            )));
        }
        match fs::symlink_metadata(raiz) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => {
                return Err(ErroGuardados::Pasta(format!(
                    "{} existe e não é uma pasta",
                    raiz.display()
                )));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir_all(raiz).map_err(|e| {
                    ErroGuardados::Pasta(format!("criando {}: {e}", raiz.display()))
                })?;
            }
            Err(e) => return Err(ErroGuardados::Pasta(format!("{}: {e}", raiz.display()))),
        }
        Ok(Self {
            raiz: raiz.to_path_buf(),
        })
    }

    #[must_use]
    pub fn raiz(&self) -> &Path {
        &self.raiz
    }

    fn caminho_da_subpasta(&self, nome: &str) -> Resultado<PathBuf> {
        if !nome_simples(nome) {
            return Err(ErroGuardados::Pasta(format!(
                "nome de subpasta inválido: {nome:?}"
            )));
        }
        Ok(self.raiz.join(nome))
    }

    /// Cria a subpasta do Guardado se faltar e devolve o caminho. Recusa link simbólico.
    ///
    /// # Errors
    /// [`ErroGuardados::Pasta`] com o motivo.
    pub fn garantir_subpasta(&self, nome: &str) -> Resultado<PathBuf> {
        let p = self.caminho_da_subpasta(nome)?;
        match fs::symlink_metadata(&p) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => {
                return Err(ErroGuardados::Pasta(format!(
                    "{} existe e não é uma pasta (ou é um link simbólico)",
                    p.display()
                )));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&p)
                    .map_err(|e| ErroGuardados::Pasta(format!("criando {}: {e}", p.display())))?;
            }
            Err(e) => return Err(ErroGuardados::Pasta(format!("{}: {e}", p.display()))),
        }
        Ok(p)
    }

    /// Caminho da subpasta se ela existe (sem criar).
    ///
    /// # Errors
    /// [`ErroGuardados::Pasta`] se o nome for inválido.
    pub fn subpasta(&self, nome: &str) -> Resultado<Option<PathBuf>> {
        let p = self.caminho_da_subpasta(nome)?;
        Ok(fs::symlink_metadata(&p)
            .ok()
            .filter(|m| m.is_dir())
            .map(|_| p))
    }

    /// Grava (ou reescreve, atomicamente) um dos [`ARQUIVOS_GRAVAVEIS`] na subpasta.
    ///
    /// # Errors
    /// [`ErroGuardados::Pasta`] se o arquivo não for da lista ou a subpasta for inválida; E/S.
    pub fn gravar(&self, subpasta: &str, arquivo: &str, bytes: &[u8]) -> Resultado<()> {
        if !(ARQUIVOS_GRAVAVEIS.contains(&arquivo) || e_imagem_da_captura(arquivo)) {
            return Err(ErroGuardados::Pasta(format!(
                "o DAG só escreve {ARQUIVOS_GRAVAVEIS:?} (e imagem-NN.<ext>) na Pasta dos Guardados, não {arquivo:?}"
            )));
        }
        let dir = self.garantir_subpasta(subpasta)?;
        let destino = dir.join(arquivo);
        if fs::symlink_metadata(&destino).is_ok_and(|m| !m.is_file()) {
            return Err(ErroGuardados::Pasta(format!(
                "{} existe e não é um arquivo comum",
                destino.display()
            )));
        }
        let tmp = dir.join(format!(".{arquivo}.tmp"));
        {
            let mut f = fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&tmp)?;
            f.write_all(bytes)?;
            f.sync_all()?;
        }
        fs::rename(&tmp, &destino)?;
        Ok(())
    }

    /// O arquivo definitivo de um Guardado de arquivo, se já está na subpasta com o tamanho e o
    /// SHA-256 do Envio (a gravação terminou antes de uma queda). Devolve o nome.
    ///
    /// # Errors
    /// [`ErroGuardados::Invalido`] para tipo de mídia não aceito; [`ErroGuardados::Pasta`];
    /// E/S.
    pub fn arquivo_enviado(
        &self,
        subpasta: &str,
        arq: &ArquivoGuardado,
    ) -> Resultado<Option<String>> {
        let nome = nome_do_arquivo_enviado(&arq.mime).ok_or_else(|| tipo_nao_aceito(&arq.mime))?;
        let Some(dir) = self.subpasta(subpasta)? else {
            return Ok(None);
        };
        let caminho = dir.join(&nome);
        if !fs::symlink_metadata(&caminho).is_ok_and(|m| m.is_file() && m.len() == arq.tamanho) {
            return Ok(None);
        }
        let (_, h) = resumo_do_arquivo(&caminho)?;
        Ok((hex(&h.finalize()) == arq.sha256).then_some(nome))
    }

    /// Tamanho do arquivo comum `nome` da subpasta, se existe (só lê os metadados).
    ///
    /// # Errors
    /// [`ErroGuardados::Pasta`] se a subpasta ou o nome forem inválidos.
    pub fn tamanho_do_arquivo(&self, subpasta: &str, nome: &str) -> Resultado<Option<u64>> {
        if !nome_simples(nome) {
            return Err(ErroGuardados::Pasta(format!("nome inválido: {nome:?}")));
        }
        Ok(self.subpasta(subpasta)?.and_then(|d| {
            fs::symlink_metadata(d.join(nome))
                .ok()
                .filter(fs::Metadata::is_file)
                .map(|m| m.len())
        }))
    }

    /// Começa (ou retoma) a gravação do arquivo de um Guardado de arquivo na subpasta.
    ///
    /// # Errors
    /// [`ErroGuardados::Invalido`] para tipo de mídia não aceito, tamanho zero ou SHA-256 que
    /// não é hexadecimal de 64 dígitos; [`ErroGuardados::Pasta`]; E/S.
    pub fn iniciar_arquivo(
        &self,
        subpasta: &str,
        arq: &ArquivoGuardado,
    ) -> Resultado<ArquivoEmGravacao> {
        let nome = nome_do_arquivo_enviado(&arq.mime).ok_or_else(|| tipo_nao_aceito(&arq.mime))?;
        if arq.tamanho == 0
            || arq.sha256.len() != 64
            || !arq
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(ErroGuardados::Invalido(
                "o Envio traz tamanho ou SHA-256 inválidos".into(),
            ));
        }
        let dir = self.garantir_subpasta(subpasta)?;
        let parcial = dir.join(PARCIAL);
        if fs::symlink_metadata(&parcial).is_ok_and(|m| !m.is_file()) {
            return Err(ErroGuardados::Pasta(format!(
                "{} existe e não é um arquivo comum",
                parcial.display()
            )));
        }
        // Retomada: o que já está no parcial vale se não passa do declarado; senão recomeça.
        let (ja, hash) = match resumo_do_arquivo(&parcial) {
            Ok((n, h)) if n <= arq.tamanho => (n, h),
            _ => (0, Sha256::new()),
        };
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(ja == 0)
            .open(&parcial)?;
        f.seek(SeekFrom::Start(ja))?;
        Ok(ArquivoEmGravacao {
            arquivo: f,
            parcial,
            destino: dir.join(&nome),
            nome,
            tamanho: arq.tamanho,
            sha256: arq.sha256.clone(),
            escrito: ja,
            hash,
        })
    }

    /// Todos os arquivos comuns da subpasta (recursivo, sem seguir links), em ordem.
    ///
    /// # Errors
    /// E/S ao listar.
    pub fn arquivos(&self, subpasta: &str) -> Resultado<Vec<PathBuf>> {
        let Some(dir) = self.subpasta(subpasta)? else {
            return Ok(Vec::new());
        };
        let mut saida = Vec::new();
        percorrer(&dir, &mut saida)?;
        saida.sort();
        Ok(saida)
    }
}

fn tipo_nao_aceito(mime: &str) -> ErroGuardados {
    ErroGuardados::Invalido(format!(
        "tipo de arquivo não aceito pelos Guardados: {}",
        mime.chars().take(60).collect::<String>()
    ))
}

fn percorrer(dir: &Path, saida: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for e in fs::read_dir(dir)? {
        let e = e?;
        let t = e.file_type()?;
        if t.is_dir() {
            percorrer(&e.path(), saida)?;
        } else if t.is_file() {
            saida.push(e.path());
        }
    }
    Ok(())
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn grava_so_dentro_da_subpasta_e_so_arquivos_da_lista() {
        let t = tempfile::tempdir().unwrap();
        let raiz = t.path().join("guardados");
        let p = PastaDosGuardados::abrir(&raiz).unwrap();
        p.gravar("000001-youtube", "metadados.json", b"{}").unwrap();
        assert_eq!(
            fs::read(raiz.join("000001-youtube/metadados.json")).unwrap(),
            b"{}"
        );
        p.gravar("000001-youtube", "metadados.json", b"{\"a\":1}")
            .unwrap();
        assert_eq!(
            fs::read(raiz.join("000001-youtube/metadados.json")).unwrap(),
            b"{\"a\":1}"
        );
        for (sub, arq) in [
            ("000001-youtube", "midia.mp4"),
            ("000001-youtube", "../fora.json"),
            ("..", "metadados.json"),
            ("a/b", "metadados.json"),
            ("", "metadados.json"),
        ] {
            assert!(p.gravar(sub, arq, b"x").is_err(), "{sub}/{arq}");
        }
        assert!(!t.path().join("fora.json").exists());
    }

    fn arquivo(conteudo: &[u8], mime: &str) -> ArquivoGuardado {
        let mut h = Sha256::new();
        h.update(conteudo);
        ArquivoGuardado {
            nome: "foto.jpg".into(),
            mime: mime.into(),
            tamanho: conteudo.len() as u64,
            sha256: hex(&h.finalize()),
        }
    }

    #[test]
    fn grava_o_arquivo_enviado_em_pedacos_e_so_entao_o_nome_definitivo() {
        let t = tempfile::tempdir().unwrap();
        let p = PastaDosGuardados::abrir(&t.path().join("g")).unwrap();
        let a = arquivo(b"0123456789", "application/pdf");
        let mut g = p.iniciar_arquivo("000001-arquivo", &a).unwrap();
        g.gravar(b"01234").unwrap();
        g.gravar(b"56789").unwrap();
        assert!(
            !t.path().join("g/000001-arquivo/arquivo.pdf").exists(),
            "só existe depois de conferido"
        );
        assert_eq!(g.concluir().unwrap(), "arquivo.pdf");
        assert_eq!(
            fs::read(t.path().join("g/000001-arquivo/arquivo.pdf")).unwrap(),
            b"0123456789"
        );
        assert!(!t.path().join("g/000001-arquivo/.arquivo.parcial").exists());
        assert_eq!(
            p.arquivo_enviado("000001-arquivo", &a).unwrap().as_deref(),
            Some("arquivo.pdf")
        );
    }

    #[test]
    fn retoma_o_parcial_de_onde_parou_e_confere_o_todo() {
        let t = tempfile::tempdir().unwrap();
        let p = PastaDosGuardados::abrir(&t.path().join("g")).unwrap();
        let a = arquivo(b"abcdefghij", "video/mp4");
        let mut g = p.iniciar_arquivo("000002-arquivo", &a).unwrap();
        g.gravar(b"abcd").unwrap();
        drop(g); // a queda no meio
        let mut g = p.iniciar_arquivo("000002-arquivo", &a).unwrap();
        assert_eq!(g.escrito(), 4);
        g.gravar(b"efghij").unwrap();
        assert_eq!(g.concluir().unwrap(), "arquivo.mp4");
    }

    #[test]
    fn sha_errado_ou_tamanho_errado_recusa_e_o_proximo_envio_recomeca() {
        let t = tempfile::tempdir().unwrap();
        let p = PastaDosGuardados::abrir(&t.path().join("g")).unwrap();
        let a = arquivo(b"conteudo", "image/png");
        let mut g = p.iniciar_arquivo("000003-arquivo", &a).unwrap();
        g.gravar(b"conteuda").unwrap();
        assert!(matches!(g.concluir(), Err(ErroGuardados::Fonte(_))));
        assert!(!t.path().join("g/000003-arquivo/arquivo.png").exists());
        let mut g = p.iniciar_arquivo("000003-arquivo", &a).unwrap();
        assert_eq!(g.escrito(), 0, "o parcial ruim foi descartado");
        g.gravar(b"conte").unwrap();
        assert!(g.concluir().is_err(), "tamanho menor que o declarado");
        let mut g = p.iniciar_arquivo("000003-arquivo", &a).unwrap();
        assert!(g.gravar(b"conteudo e mais").is_err(), "passou do declarado");
    }

    #[test]
    fn recusa_tipo_de_midia_fora_da_lista_e_nao_sobrescreve_o_definitivo() {
        let t = tempfile::tempdir().unwrap();
        let p = PastaDosGuardados::abrir(&t.path().join("g")).unwrap();
        assert!(
            p.iniciar_arquivo("000004-arquivo", &arquivo(b"x", "application/x-sh"))
                .is_err()
        );
        let a = arquivo(b"novo", "image/webp");
        let dir = p.garantir_subpasta("000004-arquivo").unwrap();
        fs::write(dir.join("arquivo.webp"), b"antigo").unwrap();
        let mut g = p.iniciar_arquivo("000004-arquivo", &a).unwrap();
        g.gravar(b"novo").unwrap();
        assert!(matches!(g.concluir(), Err(ErroGuardados::Pasta(_))));
        assert_eq!(fs::read(dir.join("arquivo.webp")).unwrap(), b"antigo");
    }

    #[test]
    fn grava_a_captura_e_as_fotos_mas_so_com_nome_certo() {
        let t = tempfile::tempdir().unwrap();
        let raiz = t.path().join("guardados");
        let p = PastaDosGuardados::abrir(&raiz).unwrap();
        for a in [
            "captura.png",
            "captura.html",
            "captura.txt",
            "comentarios.txt",
        ] {
            p.gravar("000002-instagram", a, b"x").unwrap();
        }
        let foto = nome_de_imagem(3, "jpg").unwrap();
        assert_eq!(foto, "imagem-03.jpg");
        p.gravar("000002-instagram", &foto, b"jpg").unwrap();
        assert!(nome_de_imagem(0, "jpg").is_none());
        assert!(nome_de_imagem(100, "jpg").is_none());
        assert!(nome_de_imagem(1, "exe").is_none());
        for ruim in [
            "imagem-3.jpg",
            "imagem-00.jpg",
            "imagem-001.jpg",
            "imagem-01.exe",
            "imagem-01.jpg/../x",
            "midia.mp4",
            "imagem-aa.png",
        ] {
            assert!(p.gravar("000002-instagram", ruim, b"x").is_err(), "{ruim}");
        }
    }

    #[test]
    fn recusa_subpasta_que_e_link_simbolico() {
        let t = tempfile::tempdir().unwrap();
        let raiz = t.path().join("g");
        let fora = t.path().join("fora");
        fs::create_dir(&fora).unwrap();
        let p = PastaDosGuardados::abrir(&raiz).unwrap();
        std::os::unix::fs::symlink(&fora, raiz.join("espertinha")).unwrap();
        assert!(p.gravar("espertinha", "metadados.json", b"x").is_err());
        assert_eq!(fs::read_dir(&fora).unwrap().count(), 0);
    }
}
