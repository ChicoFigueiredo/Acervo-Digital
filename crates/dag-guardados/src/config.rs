//! Configuração dos Guardados, persistida no Catálogo (`configuracoes`, chave `guardados.config`).
//! **Sem Pasta dos Guardados o recurso fica desligado** (ADR 0010).

use dag_core::ConfigGuardadosInfo;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::erro::{ErroGuardados, Resultado};

/// Chave em `configuracoes`.
pub const CHAVE_CONFIG: &str = "guardados.config";

/// Retentativas do download: 1 h, 6 h, depois 24 h por uma semana.
pub const BACKOFF_PADRAO_S: [u64; 7] = [3600, 21600, 86400, 86400, 86400, 86400, 86400];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Pasta dos Guardados (absoluta). `None` = recurso desligado.
    pub pasta: Option<String>,
    /// Binário do yt-dlp (nome no `PATH` ou caminho).
    pub ytdlp: String,
    /// Binário do ffmpeg, para extrair o áudio antes de transcrever. `None` = envia a mídia.
    pub ffmpeg: Option<String>,
    /// Base do serviço de transcrição compatível com `POST /v1/audio/transcriptions`
    /// (faster-whisper-server, speaches...). `None` = sem Transcrição.
    pub transcricao_url: Option<String>,
    pub transcricao_modelo: String,
    /// Idioma da fala (código ISO, ex.: `pt`); `None` = o serviço detecta.
    pub idioma: Option<String>,
    /// Modelo do Ollama das Tags Sugeridas; `None` = sem sugestões.
    pub ia_modelo: Option<String>,
    pub ia_endpoint: String,
    /// Altura máxima do vídeo baixado.
    pub altura_maxima: u32,
    /// Esperas entre tentativas, em segundos; acabando a lista o Guardado fica "sem mídia" até
    /// alguém pedir `retentar` (ou renovar o cookie, se a causa foi login).
    pub backoff_s: Vec<u64>,
    pub timeout_download_s: u64,
    pub timeout_transcricao_s: u64,
    /// Tentativas da Transcrição antes de desistir.
    pub max_tentativas_transcricao: u32,
    /// Binário do `pdftotext` (poppler), que extrai o texto dos PDFs enviados pelo Hub.
    pub pdftotext: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            pasta: None,
            ytdlp: "yt-dlp".into(),
            ffmpeg: None,
            transcricao_url: None,
            transcricao_modelo: "Systran/faster-whisper-small".into(),
            idioma: None,
            ia_modelo: None,
            ia_endpoint: "http://127.0.0.1:11434".into(),
            altura_maxima: 1080,
            backoff_s: BACKOFF_PADRAO_S.to_vec(),
            timeout_download_s: 4 * 3600,
            timeout_transcricao_s: 2 * 3600,
            max_tentativas_transcricao: 3,
            pdftotext: "pdftotext".into(),
        }
    }
}

impl Config {
    #[must_use]
    pub fn ligado(&self) -> bool {
        self.pasta.is_some()
    }

    /// Lê a configuração (ausente ou ilegível = padrão, desligado).
    ///
    /// # Errors
    /// Falha do SQLite.
    pub fn ler(conn: &Connection) -> Resultado<Self> {
        Ok(dag_store::configuracao::ler(conn, CHAVE_CONFIG)?
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default())
    }

    /// Grava a configuração.
    ///
    /// # Errors
    /// Falha do SQLite.
    pub fn gravar(&self, conn: &Connection) -> Resultado<()> {
        dag_store::configuracao::gravar(conn, CHAVE_CONFIG, &serde_json::to_string(self)?)?;
        Ok(())
    }

    /// Mescla `alteracoes` (objeto JSON; só as chaves presentes mudam, `null` limpa um campo
    /// opcional) e valida. Chave desconhecida é erro.
    ///
    /// # Errors
    /// [`ErroGuardados::Invalido`] com o motivo.
    pub fn aplicar(&mut self, alteracoes: &serde_json::Value) -> Resultado<()> {
        let Some(obj) = alteracoes.as_object() else {
            return Err(ErroGuardados::Invalido(
                "as alterações devem ser um objeto JSON".into(),
            ));
        };
        let mut atual = serde_json::to_value(&*self)?;
        if let Some(a) = atual.as_object_mut() {
            for (k, v) in obj {
                a.insert(k.clone(), v.clone());
            }
        }
        let nova: Self = serde_json::from_value(atual)
            .map_err(|e| ErroGuardados::Invalido(format!("configuração inválida: {e}")))?;
        nova.validar()?;
        *self = nova;
        Ok(())
    }

    fn validar(&self) -> Resultado<()> {
        let inv = |m: &str| Err(ErroGuardados::Invalido(m.to_string()));
        if let Some(p) = &self.pasta {
            let p = std::path::Path::new(p);
            if !p.is_absolute() || p.parent().is_none() {
                return inv(
                    "a Pasta dos Guardados deve ser um caminho absoluto (e não a raiz do sistema)",
                );
            }
        }
        if self.ytdlp.trim().is_empty() {
            return inv("o binário do yt-dlp não pode ser vazio");
        }
        if let Some(u) = &self.transcricao_url
            && !u.starts_with("http://")
        {
            return inv("transcricao_url deve começar com http:// (serviço local, sem TLS)");
        }
        if !(144..=2160).contains(&self.altura_maxima) {
            return inv("altura_maxima deve ficar entre 144 e 2160");
        }
        if self.pdftotext.trim().is_empty() {
            return inv("o binário do pdftotext não pode ser vazio");
        }
        if self.timeout_download_s == 0 || self.timeout_transcricao_s == 0 {
            return inv("os tempos limite devem ser maiores que zero");
        }
        Ok(())
    }

    /// Visão pública (nenhum segredo vive na configuração).
    #[must_use]
    pub fn info(&self, pausada: bool) -> ConfigGuardadosInfo {
        ConfigGuardadosInfo {
            ligado: self.ligado(),
            pasta: self.pasta.clone(),
            ytdlp: self.ytdlp.clone(),
            ffmpeg: self.ffmpeg.clone(),
            transcricao_url: self.transcricao_url.clone(),
            transcricao_modelo: self.transcricao_modelo.clone(),
            idioma: self.idioma.clone(),
            ia_modelo: self.ia_modelo.clone(),
            ia_endpoint: self.ia_endpoint.clone(),
            altura_maxima: self.altura_maxima,
            backoff_s: self.backoff_s.clone(),
            pausada,
        }
    }
}

#[cfg(test)]
mod testes {
    use super::*;
    use serde_json::json;

    #[test]
    fn sem_pasta_esta_desligado() {
        assert!(!Config::default().ligado());
    }

    #[test]
    fn aplicar_mescla_valida_e_recusa_chave_desconhecida() {
        let mut c = Config::default();
        c.aplicar(&json!({"pasta": "/dados/guardados", "idioma": "pt"}))
            .unwrap();
        assert!(c.ligado());
        assert_eq!(c.idioma.as_deref(), Some("pt"));
        c.aplicar(&json!({"idioma": null})).unwrap();
        assert_eq!(c.idioma, None);
        assert!(c.aplicar(&json!({"pasta": "relativa"})).is_err());
        assert!(c.aplicar(&json!({"inventada": 1})).is_err());
        assert!(c.aplicar(&json!({"transcricao_url": "ftp://x"})).is_err());
        assert!(c.aplicar(&json!({"altura_maxima": 10})).is_err());
        assert_eq!(
            c.pasta.as_deref(),
            Some("/dados/guardados"),
            "erro não altera"
        );
    }
}
