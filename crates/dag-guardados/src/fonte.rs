//! Caixa de entrada dos envios: o contrato e uma fonte em memória para teste e CLI. A do Gateway do
//! Chico Hub vive em `dag-hub` (`FonteGateway`).

use dag_core::ArquivoGuardado;

use crate::erro::{ErroGuardados, Resultado};
use crate::pasta::{ArquivoEmGravacao, PastaDosGuardados};

/// Um link ou arquivo compartilhado, como chegou.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Envio {
    /// Identificador na caixa de entrada (para confirmar o recebimento).
    pub id: String,
    /// O link. Vazio num Envio de arquivo.
    pub url: String,
    pub texto: String,
    pub tags: Vec<String>,
    /// Como o texto foi escrito (`typed`, `voice_service`, `voice_device`), se a caixa diz.
    pub origem_texto: Option<String>,
    /// Instante (segundos Unix) em que o usuário enviou o link, se a caixa diz.
    pub compartilhado_em: Option<i64>,
    /// Envio de arquivo (foto, PDF ou vídeo): os metadados do arquivo. Os bytes não vêm no
    /// Envio: a fonte os entrega à parte (no Gateway, por `GET .../shares/{id}/file`).
    pub arquivo: Option<ArquivoGuardado>,
    /// Texto que o aparelho leu na foto (OCR).
    pub ocr_texto: Option<String>,
    /// Quando a foto foi tirada (EXIF), segundos Unix.
    pub capturado_em: Option<i64>,
}

/// De onde vêm os envios. `proximos` não consome: só `confirmar` tira o envio da caixa, e só
/// depois que o Guardado foi gravado no Catálogo (nada se perde se o agente cair no meio).
pub trait FonteDeEnvios {
    /// Até `max` envios ainda não confirmados.
    ///
    /// # Errors
    /// Falha ao falar com a caixa de entrada.
    fn proximos(&mut self, max: usize) -> Resultado<Vec<Envio>>;

    /// Confirma o recebimento dos envios com estes ids.
    ///
    /// # Errors
    /// Falha ao falar com a caixa de entrada.
    fn confirmar(&mut self, ids: &[String]) -> Resultado<()>;

    /// Recusa o envio para sempre (link inválido): `motivo` aparece para o usuário. Por padrão
    /// confirma, para fontes que não distinguem.
    ///
    /// # Errors
    /// Falha ao falar com a caixa de entrada.
    fn rejeitar(&mut self, id: &str, _motivo: &str) -> Resultado<()> {
        self.confirmar(&[id.to_string()])
    }

    /// Entrega os bytes do arquivo de um Envio de arquivo, **em fluxo**, a `destino`. Retoma de
    /// `destino.escrito()` quando a fonte aceita (no Gateway, `Range`); se não aceita, chama
    /// `destino.recomecar()` e entrega tudo. Não confirma o Envio: quem chama confere o SHA-256
    /// ([`ArquivoEmGravacao::concluir`]), grava no Catálogo e só então confirma.
    ///
    /// # Errors
    /// Falha ao falar com a caixa de entrada, ou fonte que não entrega arquivos (o padrão).
    fn baixar_arquivo(&mut self, _id: &str, _destino: &mut ArquivoEmGravacao) -> Resultado<()> {
        Err(ErroGuardados::Fonte(
            "esta fonte não entrega arquivos".into(),
        ))
    }
}

/// Grava na subpasta o arquivo de um Envio de arquivo: se ele já está lá completo (a gravação
/// terminou antes de uma queda), só devolve o nome; senão abre (ou retoma) o parcial, chama
/// `baixar` para encher e confere tamanho e SHA-256. Devolve o nome definitivo (`arquivo.pdf`).
///
/// # Errors
/// O erro de `baixar`; [`ErroGuardados::Fonte`] se o fluxo acabou antes do tamanho declarado
/// (o parcial fica, e a próxima entrega retoma) ou se o SHA-256 não confere; pasta e E/S.
pub fn gravar_arquivo_do_envio(
    pasta: &PastaDosGuardados,
    subpasta: &str,
    arq: &ArquivoGuardado,
    baixar: impl FnOnce(&mut ArquivoEmGravacao) -> Resultado<()>,
) -> Resultado<String> {
    if let Some(nome) = pasta.arquivo_enviado(subpasta, arq)? {
        return Ok(nome);
    }
    let mut destino = pasta.iniciar_arquivo(subpasta, arq)?;
    if destino.escrito() < arq.tamanho {
        baixar(&mut destino)?;
    }
    if destino.escrito() < arq.tamanho {
        return Err(ErroGuardados::Fonte(format!(
            "o arquivo chegou pela metade ({} de {} bytes); a próxima entrega retoma",
            destino.escrito(),
            arq.tamanho
        )));
    }
    destino.concluir()
}

/// Fonte de teste: uma fila em memória.
#[derive(Debug, Default)]
pub struct FonteEmMemoria {
    pendentes: Vec<Envio>,
    confirmados: Vec<String>,
    rejeitados: Vec<(String, String)>,
    /// Bytes dos arquivos dos Envios de arquivo, por id do Envio.
    arquivos: std::collections::HashMap<String, Vec<u8>>,
    /// Quantos bytes entregar por vez antes de "cair" (testes de retomada); `None` = tudo.
    corte: Option<usize>,
}

impl FonteEmMemoria {
    #[must_use]
    pub fn novo(envios: Vec<Envio>) -> Self {
        Self {
            pendentes: envios,
            confirmados: Vec::new(),
            rejeitados: Vec::new(),
            arquivos: std::collections::HashMap::new(),
            corte: None,
        }
    }

    /// Os bytes que a fonte entrega para o Envio de arquivo `id`.
    #[must_use]
    pub fn com_arquivo(mut self, id: &str, bytes: Vec<u8>) -> Self {
        self.arquivos.insert(id.to_string(), bytes);
        self
    }

    /// A próxima entrega de arquivo para depois de `n` bytes e falha (queda de rede); as
    /// seguintes entregam tudo.
    pub fn cair_depois_de(&mut self, n: usize) {
        self.corte = Some(n);
    }

    #[must_use]
    pub fn confirmados(&self) -> &[String] {
        &self.confirmados
    }

    /// Envios recusados, com o motivo.
    #[must_use]
    pub fn rejeitados(&self) -> &[(String, String)] {
        &self.rejeitados
    }

    #[must_use]
    pub fn restantes(&self) -> usize {
        self.pendentes.len()
    }
}

impl FonteDeEnvios for FonteEmMemoria {
    fn proximos(&mut self, max: usize) -> Resultado<Vec<Envio>> {
        Ok(self.pendentes.iter().take(max).cloned().collect())
    }

    fn confirmar(&mut self, ids: &[String]) -> Resultado<()> {
        self.pendentes.retain(|e| !ids.contains(&e.id));
        self.confirmados.extend(ids.iter().cloned());
        Ok(())
    }

    fn rejeitar(&mut self, id: &str, motivo: &str) -> Resultado<()> {
        self.pendentes.retain(|e| e.id != id);
        self.rejeitados.push((id.to_string(), motivo.to_string()));
        Ok(())
    }

    fn baixar_arquivo(&mut self, id: &str, destino: &mut ArquivoEmGravacao) -> Resultado<()> {
        let bytes = self
            .arquivos
            .get(id)
            .ok_or_else(|| ErroGuardados::Fonte(format!("sem arquivo para o Envio {id}")))?;
        let de = usize::try_from(destino.escrito()).unwrap_or(usize::MAX);
        let resto = bytes.get(de..).unwrap_or_default();
        if let Some(n) = self.corte.take() {
            destino.gravar(&resto[..n.min(resto.len())])?;
            return Err(ErroGuardados::Fonte("conexão caiu".into()));
        }
        destino.gravar(resto)
    }
}
