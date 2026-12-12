//! Parâmetros vivos do agente (ADR 0009): a configuração da curadoria, o paralelismo do hash e a
//! concorrência da varredura, compartilhados entre o caminho de controle (resposta imediata,
//! fora da fila) e os trabalhos.
//!
//! Os valores vivem na memória (lidos do Catálogo ao abrir) e cada mudança é gravada na hora, por
//! uma conexão curta e própria: o escritor do trabalho em curso pode estar ocupado por horas e a
//! mudança não espera por ele. Os trabalhos releem o registro a cada item despachado, sem
//! reabrir o Catálogo.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, RwLock};
use std::time::Duration;

use dag_core::{
    ConfigBiblioteca, OpcoesHash, ParametroVivo, ParamsHash, def_parametro, validar_parametro,
};
use dag_scanner::{Cofre, LimiteVivo, SemCofre};
use dag_store::configuracao;
use rusqlite::Connection;
use serde_json::json;

use crate::biblioteca::{
    CHAVE_CONFIG, endereco_local, guardar_chave_hub, guardar_senha_servidor, ler_config, mesclar,
    tem_chave_hub, tem_senha_servidor,
};
use crate::erro::ErroAgente;

/// Concorrência padrão da varredura (`scan.concorrencia`).
const SCAN_CONCORRENCIA_PADRAO: usize = 4;

/// Registro compartilhado dos parâmetros vivos.
pub struct Parametros {
    biblioteca: RwLock<ConfigBiblioteca>,
    scan: LimiteVivo,
    hash_max_discos: LimiteVivo,
    hash_threads: LimiteVivo,
    /// Catálogo onde persistir (`None`: só memória).
    caminho: Option<PathBuf>,
    /// Serializa as gravações (ler-mesclar-gravar do JSON da configuração).
    escrita: Mutex<()>,
}

impl std::fmt::Debug for Parametros {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Parametros").finish_non_exhaustive()
    }
}

fn travar<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Parametros {
    /// Valores lidos de `conn` (o Catálogo em `caminho`); mudanças futuras são gravadas lá.
    pub(crate) fn carregar(conn: &Connection, caminho: PathBuf) -> Self {
        let hash: ParamsHash = configuracao::ler_hash(conn)
            .ok()
            .and_then(|o| o.resolver().ok())
            .unwrap_or_default();
        let scan = configuracao::ler_scan_concorrencia(conn)
            .ok()
            .flatten()
            .and_then(|n| validar_parametro("scan.concorrencia", n).ok().map(|_| n))
            .map_or(SCAN_CONCORRENCIA_PADRAO, |n| n as usize);
        Self {
            biblioteca: RwLock::new(ler_config(conn)),
            scan: LimiteVivo::novo(scan),
            hash_max_discos: LimiteVivo::novo(hash.max_discos as usize),
            hash_threads: LimiteVivo::novo(hash.threads_por_disco as usize),
            caminho: Some(caminho),
            escrita: Mutex::new(()),
        }
    }

    /// A configuração da curadoria em vigor (cópia).
    #[must_use]
    pub fn biblioteca(&self) -> ConfigBiblioteca {
        self.biblioteca
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Limite vivo de threads de leitura de diretórios da varredura.
    #[must_use]
    pub fn scan_concorrencia(&self) -> LimiteVivo {
        self.scan.clone()
    }

    /// Limite vivo de discos simultâneos no Hash Completo.
    #[must_use]
    pub fn hash_max_discos(&self) -> LimiteVivo {
        self.hash_max_discos.clone()
    }

    /// Threads por disco do Hash Completo em vigor (vale a partir do próximo trabalho).
    #[must_use]
    pub fn hash_threads_por_disco(&self) -> usize {
        self.hash_threads.ler()
    }

    /// Valores persistidos do hash (já com os padrões aplicados).
    #[must_use]
    pub fn hash(&self) -> ParamsHash {
        ParamsHash {
            threads_por_disco: u32::try_from(self.hash_threads.ler()).unwrap_or(u32::MAX),
            max_discos: u32::try_from(self.hash_max_discos.ler()).unwrap_or(u32::MAX),
        }
    }

    /// Conexão curta e própria para gravar (a mesma ideia de `Chaves`).
    fn conexao(&self) -> Result<Option<Connection>, ErroAgente> {
        let Some(caminho) = &self.caminho else {
            return Ok(None);
        };
        let conn = Connection::open(caminho)?;
        conn.busy_timeout(Duration::from_secs(30))?;
        Ok(Some(conn))
    }

    /// A configuração como vai às respostas: `homologacao.senha_no_cofre` diz se há senha do
    /// servidor guardada; a senha em si nunca sai.
    #[must_use]
    pub fn config_publica(&self) -> ConfigBiblioteca {
        let mut c = self.biblioteca();
        c.homologacao.senha_no_cofre = self
            .conexao()
            .ok()
            .flatten()
            .is_some_and(|conn| tem_senha_servidor(&conn));
        if let Some(h) = &mut c.ia.hub {
            h.chave_no_cofre = self
                .conexao()
                .ok()
                .flatten()
                .is_some_and(|conn| tem_chave_hub(&conn));
        }
        c
    }

    /// Merge-patch da configuração da curadoria (campos ausentes ficam como estão), validando o
    /// resultado. Responde na hora, fora da fila: grava por conexão própria e o registro vivo
    /// muda no mesmo instante.
    ///
    /// # Errors
    /// Configuração inválida, Cofre indisponível (senha) ou falha ao gravar no Catálogo (o
    /// registro não muda).
    pub fn definir_config(
        &self,
        alt: &serde_json::Value,
        cofre: &dyn Cofre,
    ) -> Result<ConfigBiblioteca, ErroAgente> {
        // A senha do servidor entra aqui (`homologacao.senha`), vai para o Cofre e é tirada do
        // patch antes de qualquer mesclagem, validação ou mensagem de erro: nunca é gravada no
        // JSON da configuração nem volta em resposta.
        let mut alt = alt.clone();
        let mut senha: Option<String> = None;
        if let Some(h) = alt
            .get_mut("homologacao")
            .and_then(serde_json::Value::as_object_mut)
        {
            if let Some(v) = h.remove("senha") {
                senha = Some(v.as_str().map(str::to_owned).unwrap_or_default());
            }
            h.remove("senha_no_cofre");
        }
        // A chave do IA Hub (`ia.hub.chave`) segue o mesmo caminho da senha: Cofre, nunca o JSON.
        let mut chave_hub: Option<String> = None;
        if let Some(h) = alt
            .get_mut("ia")
            .and_then(|i| i.get_mut("hub"))
            .and_then(serde_json::Value::as_object_mut)
        {
            if let Some(v) = h.remove("chave") {
                chave_hub = Some(v.as_str().map(str::to_owned).unwrap_or_default());
            }
            h.remove("chave_no_cofre");
        }
        let _g = travar(&self.escrita);
        let atual = self.biblioteca();
        let mut v =
            serde_json::to_value(&atual).map_err(|e| ErroAgente::Invalido(e.to_string()))?;
        mesclar(&mut v, &alt);
        let mut nova: ConfigBiblioteca = serde_json::from_value(v)
            .map_err(|e| ErroAgente::biblio("config_invalida", e.to_string()))?;
        if nova.ia.ativa && !endereco_local(&nova.ia.endpoint) {
            return Err(ErroAgente::biblio(
                "config_invalida",
                "a IA só pode usar um endpoint local (loopback)",
            ));
        }
        if let Some(h) = &nova.ia.hub {
            if !dag_biblio_ia::hub::endpoint_privado(&h.url) {
                return Err(ErroAgente::biblio(
                    "config_invalida",
                    "o IA Hub precisa de um endereço http:// na rede local ou na tailnet",
                ));
            }
            if h.capacidade.trim().is_empty() {
                return Err(ErroAgente::biblio(
                    "config_invalida",
                    "ia.hub.capacidade não pode ficar vazia",
                ));
            }
        }
        if !nova.aging_por_hora.is_finite() || nova.aging_por_hora < 0.0 {
            return Err(ErroAgente::biblio(
                "config_invalida",
                "aging_por_hora precisa ser um número maior ou igual a zero",
            ));
        }
        nova.homologacao.senha_no_cofre = false; // derivado: nunca persistido
        if let Some(h) = &mut nova.ia.hub {
            h.chave_no_cofre = false;
        }
        let txt = serde_json::to_string(&nova).map_err(|e| ErroAgente::Invalido(e.to_string()))?;
        if let Some(conn) = self.conexao()? {
            if let Some(s) = &senha {
                guardar_senha_servidor(&conn, cofre, s)?;
            }
            if let Some(k) = &chave_hub {
                guardar_chave_hub(&conn, cofre, k)?;
            }
            configuracao::gravar(&conn, CHAVE_CONFIG, &txt)?;
        }
        *self
            .biblioteca
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = nova;
        drop(_g);
        Ok(self.config_publica())
    }

    /// Grava o paralelismo do Hash Completo (os campos `None` ficam como estavam) e o põe em
    /// vigor: `max_discos` vale para o próximo disco a ligar; `threads_por_disco`, a partir do
    /// próximo trabalho.
    ///
    /// # Errors
    /// Valor fora da faixa ou falha ao gravar.
    pub fn definir_hash(&self, o: OpcoesHash) -> Result<ParamsHash, ErroAgente> {
        o.validar().map_err(ErroAgente::Invalido)?;
        let _g = travar(&self.escrita);
        if !o.vazia()
            && let Some(conn) = self.conexao()?
        {
            configuracao::gravar_hash(&conn, &o)?;
        }
        if let Some(t) = o.threads_por_disco {
            self.hash_threads.definir(t as usize);
        }
        if let Some(d) = o.max_discos {
            self.hash_max_discos.definir(d as usize);
        }
        Ok(self.hash())
    }

    /// Valor atual de um parâmetro vivo.
    fn valor(&self, nome: &str) -> u32 {
        let c = self.biblioteca();
        match nome {
            "scan.concorrencia" => u32::try_from(self.scan.ler()).unwrap_or(u32::MAX),
            "hash.max_discos" => self.hash().max_discos,
            "hash.threads_por_disco" => self.hash().threads_por_disco,
            "max_discos_extracao" => c.max_discos_extracao,
            "extracoes_por_dispositivo" => c.extracoes_por_dispositivo,
            "ocr.paralelo" => c.ocr.paralelo,
            "ia.lote" => u32::try_from(c.ia.lote).unwrap_or(u32::MAX),
            _ => 0,
        }
    }

    /// Todos os parâmetros vivos com o valor atual.
    #[must_use]
    pub fn listar(&self) -> Vec<ParametroVivo> {
        dag_core::PARAMETROS
            .iter()
            .map(|d| ParametroVivo::de(d, self.valor(d.nome)))
            .collect()
    }

    /// Muda um parâmetro vivo e devolve todos. Responde na hora.
    ///
    /// # Errors
    /// Parâmetro desconhecido, valor fora da faixa ou falha ao gravar.
    pub fn definir(&self, nome: &str, valor: u32) -> Result<Vec<ParametroVivo>, ErroAgente> {
        validar_parametro(nome, valor).map_err(ErroAgente::Invalido)?;
        // Nenhum parâmetro numérico mexe em senha: o Cofre nunca é tocado por aqui.
        let cofre = &SemCofre;
        match nome {
            "scan.concorrencia" => {
                let _g = travar(&self.escrita);
                if let Some(conn) = self.conexao()? {
                    configuracao::gravar_scan_concorrencia(&conn, valor)?;
                }
                self.scan.definir(valor as usize);
            }
            "hash.max_discos" => {
                self.definir_hash(OpcoesHash {
                    threads_por_disco: None,
                    max_discos: Some(valor),
                })?;
            }
            "hash.threads_por_disco" => {
                self.definir_hash(OpcoesHash {
                    threads_por_disco: Some(valor),
                    max_discos: None,
                })?;
            }
            "max_discos_extracao" | "extracoes_por_dispositivo" => {
                self.definir_config(&json!({ nome: valor }), cofre)?;
            }
            "ocr.paralelo" => {
                self.definir_config(&json!({"ocr": {"paralelo": valor}}), cofre)?;
            }
            "ia.lote" => {
                self.definir_config(&json!({"ia": {"lote": valor}}), cofre)?;
            }
            _ => {
                debug_assert!(def_parametro(nome).is_none(), "parâmetro sem tratamento");
                return Err(ErroAgente::Invalido(format!(
                    "parâmetro desconhecido: {nome}"
                )));
            }
        }
        Ok(self.listar())
    }
}
