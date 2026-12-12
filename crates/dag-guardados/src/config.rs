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
    /// Modelo do Ollama das Tags Sugeridas; `None` = sem sugestões. Com `ia_hub`, é a
    /// Capacidade do IA Hub (ex.: `llm-qwen3-14b`).
    pub ia_modelo: Option<String>,
    pub ia_endpoint: String,
    /// `true`: as Tags Sugeridas vão ao IA Hub (ADR 0018), com a URL e a chave da Biblioteca
    /// (`ia.hub`), em vez do Ollama em `ia_endpoint`. `false` (padrão) volta ao Ollama.
    pub ia_hub: bool,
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
    /// Base do serviço de diarização (separação de vozes), ver `deploy/diarizacao/`. `None` = o
    /// estágio dos Falantes fica parado, sem erro.
    pub diarizacao_url: Option<String>,
    /// Similaridade mínima (cosseno, 0 a 1) entre a voz de um Falante sem nome e a de um nomeado
    /// para propor um Falante Sugerido.
    pub diarizacao_limiar: f64,
    pub timeout_diarizacao_s: u64,
    /// Tentativas dos Falantes antes de desistir.
    pub max_tentativas_falantes: u32,
    /// Captura da Página ligada (precisa de Chrome; sem ele o estágio fica pendente, sem erro).
    pub captura: bool,
    /// Perfil do Chrome do DAG (fora da Pasta dos Guardados: guarda o login). `None` = o padrão
    /// em `$XDG_DATA_HOME/dag/navegador` (ou `~/.local/share/dag/navegador`).
    pub navegador_perfil: Option<String>,
    /// Chrome ou Chromium (nome ou caminho); `None` = procura nos lugares de sempre.
    pub chrome: Option<String>,
    /// Abre o Chrome sem o sandbox. Só para máquina sem *user namespaces*.
    pub chrome_sem_sandbox: bool,
    pub timeout_captura_s: u64,
    /// Tentativas da Captura antes de desistir (a lista `backoff_s` dá as esperas).
    pub max_tentativas_captura: u32,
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
            ia_hub: false,
            altura_maxima: 1080,
            backoff_s: BACKOFF_PADRAO_S.to_vec(),
            timeout_download_s: 4 * 3600,
            timeout_transcricao_s: 2 * 3600,
            max_tentativas_transcricao: 3,
            pdftotext: "pdftotext".into(),
            diarizacao_url: None,
            diarizacao_limiar: 0.70,
            timeout_diarizacao_s: 2 * 3600,
            max_tentativas_falantes: 3,
            captura: true,
            navegador_perfil: None,
            chrome: None,
            chrome_sem_sandbox: false,
            timeout_captura_s: 120,
            max_tentativas_captura: 4,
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
        if let Some(u) = &self.diarizacao_url
            && !u.starts_with("http://")
        {
            return inv("diarizacao_url deve começar com http:// (serviço local, sem TLS)");
        }
        if !(self.diarizacao_limiar > 0.0 && self.diarizacao_limiar <= 1.0) {
            return inv("diarizacao_limiar deve ficar entre 0 (exclusive) e 1");
        }
        if let Some(p) = &self.navegador_perfil
            && !std::path::Path::new(p).is_absolute()
        {
            return inv("navegador_perfil deve ser um caminho absoluto");
        }
        if matches!(&self.chrome, Some(c) if c.trim().is_empty()) {
            return inv("chrome não pode ser vazio (use null para procurar sozinho)");
        }
        if self.timeout_diarizacao_s == 0 || self.timeout_captura_s == 0 {
            return inv("os tempos limite devem ser maiores que zero");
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

    /// O perfil do Chrome do DAG: o configurado ou o padrão. `None` sem `HOME`.
    #[must_use]
    pub fn perfil_do_navegador(&self) -> Option<std::path::PathBuf> {
        if let Some(p) = &self.navegador_perfil {
            return Some(std::path::PathBuf::from(p));
        }
        let base = std::env::var_os("XDG_DATA_HOME")
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| {
                std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".local/share"))
            })?;
        Some(base.join("dag/navegador"))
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
            ia_hub: self.ia_hub,
            altura_maxima: self.altura_maxima,
            backoff_s: self.backoff_s.clone(),
            pausada,
            diarizacao_url: self.diarizacao_url.clone(),
            diarizacao_limiar: self.diarizacao_limiar,
            captura: self.captura,
            navegador_perfil: self
                .perfil_do_navegador()
                .map(|p| p.to_string_lossy().into_owned()),
            chrome: self.chrome.clone(),
            chrome_sem_sandbox: self.chrome_sem_sandbox,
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
        assert!(c.aplicar(&json!({"diarizacao_url": "https://x"})).is_err());
        assert!(c.aplicar(&json!({"diarizacao_limiar": 0.0})).is_err());
        assert!(c.aplicar(&json!({"diarizacao_limiar": 1.5})).is_err());
        assert!(c.aplicar(&json!({"navegador_perfil": "relativo"})).is_err());
        c.aplicar(&json!({"diarizacao_url": "http://127.0.0.1:8001", "diarizacao_limiar": 0.8}))
            .unwrap();
        assert_eq!(c.diarizacao_limiar, 0.8);
        assert_eq!(
            c.pasta.as_deref(),
            Some("/dados/guardados"),
            "erro não altera"
        );
    }
}
