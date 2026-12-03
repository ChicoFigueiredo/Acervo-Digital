//! Texto de um PDF para o índice de busca (ADR 0017). O PDF é lido, nunca alterado; o texto sai
//! pela saída padrão do `pdftotext` (poppler) e nada é gravado em disco.
//!
//! Por que não o `dag-biblio-pdf`: ele serve à Curadoria Bibliográfica (amostra páginas para
//! identificar o livro, com OCR seletivo), não devolve o texto inteiro. Aqui o que importa é o
//! texto de todas as páginas, e o próprio `pdftotext` é o mesmo que ele usa.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use crate::executar::rodar;

/// Teto do texto extraído de um PDF.
const LIMITE_TEXTO: usize = 32 * 1024 * 1024;

/// Quem extrai o texto de um PDF. A implementação real é o [`PdfToText`]; os testes usam um
/// extrator falso.
pub trait ExtratorDeTexto: Send + Sync {
    /// Texto do PDF, com `\f` (form feed) entre as páginas, como o `pdftotext` entrega.
    ///
    /// # Errors
    /// Mensagem curta do motivo (ferramenta ausente, PDF ilegível, protegido...).
    fn extrair(&self, pdf: &Path) -> Result<String, String>;
}

/// `pdftotext` como processo externo.
#[derive(Debug, Clone)]
pub struct PdfToText {
    binario: String,
    tempo: Duration,
}

impl PdfToText {
    #[must_use]
    pub fn novo(binario: impl Into<String>, tempo: Duration) -> Self {
        Self {
            binario: binario.into(),
            tempo,
        }
    }
}

impl ExtratorDeTexto for PdfToText {
    fn extrair(&self, pdf: &Path) -> Result<String, String> {
        let mut cmd = Command::new(&self.binario);
        // `-q` cala avisos de fonte; o último `-` manda o texto para a saída padrão.
        cmd.args(["-q", "-enc", "UTF-8", "--"]);
        cmd.arg(pdf).arg("-");
        let saida = rodar(&mut cmd, self.tempo, LIMITE_TEXTO)
            .map_err(|e| format!("não consegui executar `{}`: {e}", self.binario))?;
        if saida.estourou_tempo {
            return Err(format!("o pdftotext passou de {:?}", self.tempo));
        }
        if saida.codigo != Some(0) {
            let e = String::from_utf8_lossy(&saida.stderr);
            let e: String = e
                .lines()
                .next()
                .unwrap_or("falhou")
                .chars()
                .take(200)
                .collect();
            return Err(format!("o pdftotext falhou: {e}"));
        }
        Ok(String::from_utf8_lossy(&saida.stdout).into_owned())
    }
}
