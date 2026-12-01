//! **A Pasta dos Guardados** (ADR 0010): a única pasta onde o DAG cria arquivos, e este módulo é
//! a única porta de escrita em disco do crate.
//!
//! Regras que o código impõe, não só documenta:
//!
//! * Toda escrita cai dentro de `<raiz>/<subpasta>/`, onde `<subpasta>` é um nome simples (sem
//!   `/`, sem `..`), é pasta de verdade e não link simbólico. Não há como pedir um caminho
//!   arbitrário.
//! * Só se grava [`ARQUIVOS_GRAVAVEIS`] (metadados e Transcrição). Mídia nunca é criada,
//!   sobrescrita nem apagada aqui: quem a escreve é o yt-dlp, com `cwd` na subpasta.
//! * Reescrever os metadados é atômico (arquivo temporário vizinho e `rename`).
//! * Nada aqui apaga arquivo.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::erro::{ErroGuardados, Resultado};

/// Arquivos que o DAG escreve dentro da subpasta de um Guardado.
pub const ARQUIVOS_GRAVAVEIS: [&str; 3] = ["metadados.json", "transcricao.json", "transcricao.txt"];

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
        if !ARQUIVOS_GRAVAVEIS.contains(&arquivo) {
            return Err(ErroGuardados::Pasta(format!(
                "o DAG só escreve {ARQUIVOS_GRAVAVEIS:?} na Pasta dos Guardados, não {arquivo:?}"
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
