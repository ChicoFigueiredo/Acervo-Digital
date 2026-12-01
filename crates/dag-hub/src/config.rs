//! Configuração do Hub: URL do Gateway, `pluginId`, `client_id` e o `client_secret` **cifrado**
//! pelo Cofre do DAG (o mesmo que guarda as senhas dos Contêineres).
//!
//! Mora ao lado do Catálogo, em `<catálogo>.hub.json` (0600). O segredo nunca é gravado em claro,
//! nunca aparece em `Debug`, log ou mensagem de erro.

use std::fmt;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use dag_scanner::Cofre;
use serde::{Deserialize, Serialize};

use crate::erro::{ErroHub, Resultado};

/// `pluginId` padrão do DAG no Hub.
pub const PLUGIN_ID_PADRAO: &str = "br.chico.dag";

/// Segredo em memória: sem `Display`, `Debug` redigido, sem `Clone` implícito do conteúdo.
pub struct Credencial(String);

impl Credencial {
    #[must_use]
    pub fn nova(valor: impl Into<String>) -> Self {
        Self(valor.into())
    }

    /// Expõe o valor só no ponto de uso (cabeçalho HTTP).
    #[must_use]
    pub(crate) fn expor(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Credencial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Credencial(***)")
    }
}

impl Clone for Credencial {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

/// Parte não secreta da configuração.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigHub {
    /// Base do Gateway, p. ex. `https://hub.exemplo.com` (HTTP só em loopback).
    pub url: String,
    #[serde(default = "plugin_padrao")]
    pub plugin_id: String,
    pub client_id: String,
}

fn plugin_padrao() -> String {
    PLUGIN_ID_PADRAO.to_string()
}

impl ConfigHub {
    /// Valida e normaliza (sem barra final).
    ///
    /// # Errors
    /// [`ErroHub::Config`] para URL, `pluginId` ou `client_id` fora do contrato do Gateway.
    pub fn validada(mut self) -> Resultado<Self> {
        self.url = self.url.trim().trim_end_matches('/').to_string();
        self.plugin_id = self.plugin_id.trim().to_string();
        self.client_id = self.client_id.trim().to_string();
        let (https, resto) = if let Some(r) = self.url.strip_prefix("https://") {
            (true, r)
        } else if let Some(r) = self.url.strip_prefix("http://") {
            (false, r)
        } else {
            return Err(ErroHub::Config("a URL deve começar com https://".into()));
        };
        if resto.is_empty() || resto.contains(['@', '?', '#', ' ']) {
            return Err(ErroHub::Config(
                "a URL não pode ter usuário, consulta, fragmento ou espaços".into(),
            ));
        }
        let host = resto.split('/').next().unwrap_or_default();
        let nome = host
            .strip_prefix('[')
            .and_then(|h| h.split(']').next())
            .unwrap_or_else(|| host.split(':').next().unwrap_or_default());
        if !https && !matches!(nome, "127.0.0.1" | "localhost" | "::1") {
            return Err(ErroHub::Config(
                "HTTP sem TLS só é aceito em loopback; use https://".into(),
            ));
        }
        if !plugin_id_valido(&self.plugin_id) {
            return Err(ErroHub::Config(
                "pluginId inválido (ex.: br.chico.dag)".into(),
            ));
        }
        if self.client_id.is_empty()
            || self.client_id.len() > 128
            || !self
                .client_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return Err(ErroHub::Config(
                "client_id inválido (letras, números, ponto, hífen e sublinhado)".into(),
            ));
        }
        Ok(self)
    }
}

/// `^[a-z][a-z0-9]*(\.[a-z][a-z0-9-]*)+$`, até 128 caracteres.
fn plugin_id_valido(id: &str) -> bool {
    if id.len() > 128 {
        return false;
    }
    let mut partes = id.split('.');
    let Some(primeira) = partes.next() else {
        return false;
    };
    let ok_primeira = primeira
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_lowercase())
        && primeira
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    let mut outras = 0;
    let ok_outras = partes.all(|p| {
        outras += 1;
        p.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
            && p.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    });
    ok_primeira && ok_outras && outras >= 1
}

/// O que fica em disco: a configuração mais o segredo cifrado (hex).
#[derive(Serialize, Deserialize)]
struct Arquivo {
    #[serde(flatten)]
    config: ConfigHub,
    segredo_cifrado: String,
}

/// Configuração lida do disco, com o segredo ainda cifrado.
pub struct ConfigSalva {
    pub config: ConfigHub,
    segredo_cifrado: Vec<u8>,
}

impl fmt::Debug for ConfigSalva {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConfigSalva")
            .field("config", &self.config)
            .field("segredo_cifrado", &"***")
            .finish()
    }
}

impl ConfigSalva {
    /// Decifra o segredo com o Cofre do DAG.
    ///
    /// # Errors
    /// [`ErroHub::Cofre`] se o cofre não abre (sem keyring, chave trocada).
    pub fn segredo(&self, cofre: &dyn Cofre) -> Resultado<Credencial> {
        cofre
            .decifrar(&self.segredo_cifrado)
            .map(Credencial::nova)
            .ok_or_else(|| {
                ErroHub::Cofre(
                    "não foi possível decifrar o client_secret (cofre trancado ou indisponível)"
                        .into(),
                )
            })
    }
}

/// `<catálogo>.hub.json`.
#[must_use]
pub fn caminho_config(catalogo: &Path) -> PathBuf {
    sufixo(catalogo, ".hub.json")
}

/// `<catálogo>.hub-estado.json` (alertas abertos no Gateway).
#[must_use]
pub fn caminho_estado(catalogo: &Path) -> PathBuf {
    sufixo(catalogo, ".hub-estado.json")
}

fn sufixo(catalogo: &Path, s: &str) -> PathBuf {
    // Canônico quando o Catálogo existe: a CLI e o agente chegam ao mesmo arquivo por qualquer
    // caminho (link simbólico, `..`).
    let base = fs::canonicalize(catalogo).unwrap_or_else(|_| catalogo.to_path_buf());
    let mut o = base.into_os_string();
    o.push(s);
    PathBuf::from(o)
}

/// Grava (atomicamente, 0600) a configuração com o segredo cifrado pelo `cofre`.
///
/// # Errors
/// Configuração inválida, cofre indisponível ou E/S.
pub fn salvar(
    catalogo: &Path,
    config: ConfigHub,
    segredo: &Credencial,
    cofre: &dyn Cofre,
) -> Resultado<ConfigHub> {
    let config = config.validada()?;
    if segredo.expor().is_empty() {
        return Err(ErroHub::Config("o client_secret está vazio".into()));
    }
    let blob = cofre.cifrar(segredo.expor()).ok_or_else(|| {
        ErroHub::Cofre(
            "o cofre do DAG está indisponível (sem keyring do sistema): o segredo não foi gravado"
                .into(),
        )
    })?;
    let arquivo = Arquivo {
        config: config.clone(),
        segredo_cifrado: hex(&blob),
    };
    let texto = serde_json::to_vec_pretty(&arquivo).map_err(|e| ErroHub::Es(e.to_string()))?;
    escrever_privado(&caminho_config(catalogo), &texto)?;
    Ok(config)
}

/// Lê a configuração; `None` se o Hub nunca foi configurado.
///
/// # Errors
/// Arquivo ilegível ou corrompido.
pub fn carregar(catalogo: &Path) -> Resultado<Option<ConfigSalva>> {
    let caminho = caminho_config(catalogo);
    let bytes = match fs::read(&caminho) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(ErroHub::Es(format!("ler {}: {e}", caminho.display()))),
    };
    let a: Arquivo = serde_json::from_slice(&bytes)
        .map_err(|_| ErroHub::Config(format!("{} está corrompido", caminho.display())))?;
    let segredo_cifrado = deshex(&a.segredo_cifrado)
        .ok_or_else(|| ErroHub::Config("segredo cifrado ilegível".into()))?;
    Ok(Some(ConfigSalva {
        config: a.config.validada()?,
        segredo_cifrado,
    }))
}

/// Escrita atômica (temporário + rename) com modo 0600.
pub(crate) fn escrever_privado(destino: &Path, dados: &[u8]) -> Resultado<()> {
    let mut tmp = destino.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let es = |e: std::io::Error| ErroHub::Es(format!("gravar {}: {e}", destino.display()));
    let _ = fs::remove_file(&tmp);
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(es)?;
    f.write_all(dados).map_err(es)?;
    f.sync_all().map_err(es)?;
    fs::rename(&tmp, destino).map_err(es)
}

fn hex(b: &[u8]) -> String {
    use std::fmt::Write as _;
    b.iter()
        .fold(String::with_capacity(b.len() * 2), |mut s, x| {
            let _ = write!(s, "{x:02x}");
            s
        })
}

fn deshex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || !s.is_ascii() {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

#[cfg(test)]
mod testes {
    use super::*;

    /// Cofre de teste: XOR com um byte (basta para provar que o claro não vai a disco).
    struct CofreXor(bool);
    impl Cofre for CofreXor {
        fn disponivel(&self) -> bool {
            self.0
        }
        fn cifrar(&self, senha: &str) -> Option<Vec<u8>> {
            self.0.then(|| senha.bytes().map(|b| b ^ 0x5a).collect())
        }
        fn decifrar(&self, blob: &[u8]) -> Option<String> {
            self.0
                .then(|| String::from_utf8(blob.iter().map(|b| b ^ 0x5a).collect()).ok())
                .flatten()
        }
    }

    fn cfg(url: &str) -> ConfigHub {
        ConfigHub {
            url: url.into(),
            plugin_id: PLUGIN_ID_PADRAO.into(),
            client_id: "dag-agent".into(),
        }
    }

    #[test]
    fn url_exige_https_fora_do_loopback() {
        assert!(cfg("https://hub.exemplo.com/").validada().is_ok());
        assert!(cfg("http://127.0.0.1:8080").validada().is_ok());
        assert!(cfg("http://localhost:8080").validada().is_ok());
        assert!(cfg("http://hub.exemplo.com").validada().is_err());
        assert!(cfg("hub.exemplo.com").validada().is_err());
        assert!(cfg("https://u:p@hub.exemplo.com").validada().is_err());
        assert!(cfg("https://hub.exemplo.com/?a=1").validada().is_err());
        assert_eq!(
            cfg("https://hub.exemplo.com/").validada().unwrap().url,
            "https://hub.exemplo.com"
        );
    }

    #[test]
    fn plugin_id_e_client_id_seguem_o_contrato() {
        for ok in ["br.chico.dag", "a.b", "br.chico.vps-monitor"] {
            assert!(plugin_id_valido(ok), "{ok}");
        }
        for ruim in ["dag", "Br.chico.dag", "br..dag", "br.chico.", "1a.b", ""] {
            assert!(!plugin_id_valido(ruim), "{ruim}");
        }
        let mut c = cfg("https://h.exemplo.com");
        c.client_id = "com espaço".into();
        assert!(c.validada().is_err());
    }

    #[test]
    fn segredo_vai_cifrado_ao_disco_e_volta() {
        let d = tempfile::tempdir().unwrap();
        let cat = d.path().join("c.sqlite");
        let cofre = CofreXor(true);
        salvar(
            &cat,
            cfg("https://hub.exemplo.com"),
            &Credencial::nova("super-secreto-123"),
            &cofre,
        )
        .unwrap();
        let bruto = fs::read_to_string(caminho_config(&cat)).unwrap();
        assert!(!bruto.contains("super-secreto-123"));
        let lida = carregar(&cat).unwrap().unwrap();
        assert_eq!(lida.config.client_id, "dag-agent");
        assert_eq!(lida.segredo(&cofre).unwrap().expor(), "super-secreto-123");
        let modo = fs::metadata(caminho_config(&cat)).unwrap();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(modo.permissions().mode() & 0o777, 0o600);
        // Debug nunca mostra o segredo.
        assert!(!format!("{lida:?}").contains("secreto"));
        assert_eq!(format!("{:?}", Credencial::nova("x")), "Credencial(***)");
    }

    #[test]
    fn sem_cofre_nada_e_gravado() {
        let d = tempfile::tempdir().unwrap();
        let cat = d.path().join("c.sqlite");
        let e = salvar(
            &cat,
            cfg("https://hub.exemplo.com"),
            &Credencial::nova("x"),
            &CofreXor(false),
        )
        .unwrap_err();
        assert!(matches!(e, ErroHub::Cofre(_)));
        assert!(!caminho_config(&cat).exists());
        assert!(carregar(&cat).unwrap().is_none());
    }
}
