//! Cookies entregues ao yt-dlp (Instagram e Facebook exigem login).
//!
//! # Por que arquivo temporário e não pipe ou `/dev/fd`
//!
//! A preferência era um pipe (`--cookies /dev/fd/N`), para o cookie em claro nunca existir como
//! arquivo. Não funciona de forma confiável: o yt-dlp abre o arquivo mais de uma vez (carrega o
//! jar e, ao sair, o **regrava** no mesmo caminho para atualizar sessões), e um pipe só se lê uma
//! vez e não se reescreve. A escolha foi então o plano B pedido: um arquivo `0600` (modo do
//! `tempfile::NamedTempFile`) dentro de uma pasta privada `0700`, criada em `XDG_RUNTIME_DIR`
//! (tmpfs por usuário, na memória, quando existe) ou no diretório temporário do sistema, e
//! **apagado assim que este valor é solto**, isto é, logo depois do yt-dlp terminar (ou falhar).
//! O cookie em claro nunca vai ao Catálogo, a log, à Pasta dos Guardados nem à linha de comando.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use tempfile::{NamedTempFile, TempDir};

/// Arquivo de cookies que vive só enquanto este valor existir.
#[derive(Debug)]
pub struct ArquivoDeCookies {
    // A pasta privada some junto; a ordem dos campos garante o arquivo apagado antes dela.
    arquivo: NamedTempFile,
    _pasta: TempDir,
}

fn base() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(std::env::temp_dir)
}

impl ArquivoDeCookies {
    /// Cria o arquivo `0600` com `conteudo` (formato Netscape).
    ///
    /// # Errors
    /// Falha de E/S ao criar a pasta ou o arquivo.
    pub fn criar(conteudo: &str) -> std::io::Result<Self> {
        Self::criar_em(&base(), conteudo)
    }

    /// Como [`criar`](Self::criar), numa base escolhida (testes).
    ///
    /// # Errors
    /// Falha de E/S ao criar a pasta ou o arquivo.
    pub fn criar_em(base: &Path, conteudo: &str) -> std::io::Result<Self> {
        let pasta = tempfile::Builder::new()
            .prefix("dag-guardados-")
            .tempdir_in(base)?;
        // O `tempdir` herda a umask (em geral 0755): fecha a pasta antes de criar o arquivo.
        std::fs::set_permissions(pasta.path(), std::fs::Permissions::from_mode(0o700))?;
        let mut arquivo = NamedTempFile::new_in(pasta.path())?;
        arquivo.write_all(conteudo.as_bytes())?;
        arquivo.flush()?;
        Ok(Self {
            arquivo,
            _pasta: pasta,
        })
    }

    #[must_use]
    pub fn caminho(&self) -> &Path {
        self.arquivo.path()
    }
}

/// O texto parece um arquivo de cookies Netscape (ao menos uma linha de 7 campos por tabulação)?
#[must_use]
pub fn parece_netscape(conteudo: &str) -> bool {
    conteudo.lines().any(|l| {
        let l = l.trim_start_matches("#HttpOnly_");
        !l.starts_with('#') && l.split('\t').count() >= 7
    })
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn arquivo_0600_em_pasta_0700_e_some_ao_soltar() {
        let base = tempfile::tempdir().unwrap();
        let (arq, pasta) = {
            let c = ArquivoDeCookies::criar_em(base.path(), "x\ty").unwrap();
            let arq = c.caminho().to_path_buf();
            let pasta = arq.parent().unwrap().to_path_buf();
            assert_eq!(
                std::fs::metadata(&arq).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                std::fs::metadata(&pasta).unwrap().permissions().mode() & 0o777,
                0o700
            );
            assert_eq!(std::fs::read_to_string(&arq).unwrap(), "x\ty");
            (arq, pasta)
        };
        assert!(!arq.exists());
        assert!(!pasta.exists());
    }

    #[test]
    fn reconhece_formato_netscape() {
        assert!(parece_netscape(
            "# Netscape HTTP Cookie File\n.instagram.com\tTRUE\t/\tTRUE\t0\tsessionid\tabc\n"
        ));
        assert!(parece_netscape(
            "#HttpOnly_.instagram.com\tTRUE\t/\tTRUE\t0\tsessionid\tabc\n"
        ));
        assert!(!parece_netscape("sessionid=abc"));
    }
}
