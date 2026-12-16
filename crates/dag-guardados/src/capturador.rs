//! Captura da Página (ADR 0015): o retrato da página de origem de um Guardado, feito pelo
//! navegador do DAG no momento do arquivamento. Este módulo define a porta ([`Capturador`]) e o
//! que ela devolve ([`Captura`]); o Chrome de verdade está em [`crate::navegador`].
//!
//! Sem navegador disponível (Chrome ausente, perfil em uso por outra janela) o estágio **fica
//! pendente, sem erro**: é [`ErroCaptura::Indisponivel`], que não conta tentativa.

/// Uma foto do post.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImagemCapturada {
    /// `jpg`, `png`, `webp` ou `gif`.
    pub extensao: String,
    pub bytes: Vec<u8>,
    /// De onde veio (só para registro; não é gravado em lugar nenhum além do texto de apoio).
    pub url: String,
}

/// O que a Captura traz.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Captura {
    /// O título da página (`document.title`).
    pub titulo: Option<String>,
    /// O texto legível da página.
    pub texto: String,
    /// O HTML (sem `<script>`).
    pub html: String,
    /// Comentários visíveis, melhor esforço.
    pub comentarios: Vec<String>,
    /// A imagem da página inteira (PNG).
    pub imagem_da_pagina: Option<Vec<u8>>,
    pub imagens: Vec<ImagemCapturada>,
}

/// Por que não saiu a Captura.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ErroCaptura {
    /// Não há navegador para usar agora (sem Chrome, perfil em uso...). Não é falha do link:
    /// o Guardado continua pendente e **sem erro registrado**.
    #[error("navegador indisponível: {0}")]
    Indisponivel(String),
    /// A página não abriu ou a captura quebrou; conta tentativa e agenda outra.
    #[error("{0}")]
    Falhou(String),
}

/// Quem captura páginas.
pub trait Capturador: Send + Sync {
    /// Abre `url` e devolve o retrato da página.
    ///
    /// # Errors
    /// [`ErroCaptura`]: indisponível (fica pendente) ou falha (nova tentativa mais tarde).
    fn capturar(&self, url: &str) -> Result<Captura, ErroCaptura>;

    /// Cookies (formato Netscape) do login que o usuário fez **no perfil do navegador do DAG**
    /// para `plataforma`, em memória, ou `None` se não há login ali (ou não há navegador). O
    /// yt-dlp os recebe pelo mesmo arquivo temporário em tmpfs dos cookies do cofre.
    ///
    /// # Errors
    /// [`ErroCaptura`] se o navegador falhou; quem chama cai no cofre de cookies.
    fn cookies_do_perfil(&self, _plataforma: &str) -> Result<Option<String>, ErroCaptura> {
        Ok(None)
    }
}

/// A Captura como arquivos legíveis: `captura.txt` (título e texto) e `comentarios.txt`.
#[must_use]
pub fn texto_legivel(c: &Captura, url: &str) -> String {
    let mut s = String::new();
    s.push_str(&format!("Link: {url}\n"));
    if let Some(t) = &c.titulo {
        s.push_str(&format!("Título: {t}\n"));
    }
    s.push('\n');
    s.push_str(c.texto.trim());
    s.push('\n');
    s
}

/// Os comentários, um por bloco.
#[must_use]
pub fn comentarios_legiveis(c: &Captura) -> String {
    c.comentarios
        .iter()
        .map(|x| format!("{}\n", x.trim()))
        .collect::<Vec<_>>()
        .join("\n---\n")
}
