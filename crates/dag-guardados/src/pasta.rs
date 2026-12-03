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
//! * Nada aqui apaga arquivo.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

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
