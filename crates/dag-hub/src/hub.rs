//! O Hub do agente: decide **quando** coletar, **o que** publicar e cuida do recuo em falhas.
//!
//! Cadência: com trabalho rodando, olha a cada 1 min; parado, a cada 15 min; ao começar um
//! trabalho olha na hora. A Tela só vai se o conteúdo mudou ou se passaram 15 min desde a última
//! publicação (sinal de vida). Falha de rede nunca derruba o agente: o erro fica registrado e a
//! próxima tentativa espera um recuo exponencial (30 s, 1 min, 2 min... até 15 min).

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use dag_scanner::Cofre;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::alertas::{
    Alerta, EstadoAlertas, ResumoAlertas, alertas_do_instantaneo, reconciliar, resolver_publicado,
};
use crate::cliente::ClienteHub;
use crate::config::{self, ConfigHub, caminho_config, caminho_estado};
use crate::erro::{ErroHub, Resultado};
use crate::instantaneo::Instantaneo;
use crate::tela;
use crate::tela_guardados;
use crate::token::{Relogio, relogio_real};

/// Intervalos da publicação.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cadencia {
    /// Entre coletas com trabalho rodando.
    pub ativa: Duration,
    /// Entre coletas sem trabalho; também o sinal de vida da Tela parada.
    pub parada: Duration,
    /// Primeira espera depois de uma falha (dobra a cada falha seguida).
    pub recuo_inicial: Duration,
    pub recuo_maximo: Duration,
    /// Intervalo mínimo entre pedidos ao Gateway (ver [`crate::cliente::RITMO_PADRAO`]).
    pub ritmo: Duration,
}

impl Default for Cadencia {
    fn default() -> Self {
        Self {
            ativa: Duration::from_secs(60),
            parada: Duration::from_secs(15 * 60),
            recuo_inicial: Duration::from_secs(30),
            recuo_maximo: Duration::from_secs(15 * 60),
            ritmo: crate::cliente::RITMO_PADRAO,
        }
    }
}

/// Estado gravado em `<catálogo>.hub-estado.json` (lido por `dag hub estado`).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EstadoHub {
    #[serde(flatten)]
    pub alertas: EstadoAlertas,
    /// Última `version` da Tela aceita pelo Gateway.
    #[serde(default)]
    pub versao: u64,
    /// Segundos Unix da última Tela publicada.
    #[serde(default)]
    pub tela_publicada_em: Option<i64>,
    /// Segundos Unix do último ciclo de coleta.
    #[serde(default)]
    pub ultimo_ciclo_em: Option<i64>,
    #[serde(default)]
    pub ultimo_erro: Option<String>,
    #[serde(default)]
    pub falhas_seguidas: u32,
    /// Última `version` da Tela `guardados` aceita pelo Gateway (cada Tela tem a sua).
    #[serde(default)]
    pub versao_guardados: u64,
    /// Segundos Unix da última Tela `guardados` publicada.
    #[serde(default)]
    pub tela_guardados_publicada_em: Option<i64>,
}

/// Lê o estado gravado pelo agente (vazio se não existe).
#[must_use]
pub fn ler_estado(catalogo: &Path) -> EstadoHub {
    fs::read(caminho_estado(catalogo))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// O que um ciclo fez.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tela {
    /// Publicada com esta `version`.
    Publicada(u64),
    /// Nada mudou e ainda não venceu o sinal de vida.
    SemMudanca,
    Falhou,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResultadoCiclo {
    /// Sem configuração: nada foi feito.
    NaoConfigurado,
    Feito {
        tela: Tela,
        alertas: ResumoAlertas,
        /// Primeiro erro do ciclo (a próxima tentativa espera o recuo).
        erro: Option<String>,
    },
}

/// Efeito de [`Hub::publicar_alerta`] / [`Hub::resolver_alerta`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Efeito {
    /// O Hub não está configurado: o alerta foi descartado.
    SemConfiguracao,
    /// Feito no Gateway.
    Feito,
    /// O Gateway não respondeu; fica guardado e vai no próximo ciclo.
    Pendente(String),
}

struct Carregado {
    config: ConfigHub,
    cliente: Arc<ClienteHub>,
    mtime: Option<SystemTime>,
}

struct Interno {
    carregado: Option<Carregado>,
    estado: EstadoHub,
    ultima_coleta: Option<Instant>,
    ultima_publicacao: Option<Instant>,
    ultimo_conteudo: Option<Value>,
    ultima_publicacao_guardados: Option<Instant>,
    ultimo_conteudo_guardados: Option<Value>,
    proxima_tentativa: Option<Instant>,
    trabalhando_antes: bool,
    auto: Vec<Alerta>,
    externos: BTreeMap<String, Alerta>,
}

pub struct Hub {
    catalogo: PathBuf,
    cofre: Arc<dyn Cofre>,
    relogio: Relogio,
    cadencia: Cadencia,
    interno: Mutex<Interno>,
    /// Ligado por [`cancelar`](Self::cancelar): o cliente não manda mais pedidos.
    cancelado: Arc<std::sync::atomic::AtomicBool>,
}

impl std::fmt::Debug for Hub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hub")
            .field("catalogo", &self.catalogo)
            .finish_non_exhaustive()
    }
}

fn agora_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

fn agora_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

impl Hub {
    /// Hub do Catálogo `catalogo`; a configuração é lida (e relida se mudar) de `<catálogo>.hub.json`.
    #[must_use]
    pub fn abrir(catalogo: &Path, cofre: Arc<dyn Cofre>) -> Self {
        Self::com(catalogo, cofre, relogio_real(), Cadencia::default())
    }

    /// Como [`abrir`](Self::abrir), com relógio e cadência injetáveis (testes).
    #[must_use]
    pub fn com(
        catalogo: &Path,
        cofre: Arc<dyn Cofre>,
        relogio: Relogio,
        cadencia: Cadencia,
    ) -> Self {
        let estado = ler_estado(catalogo);
        Self {
            catalogo: catalogo.to_path_buf(),
            cofre,
            relogio,
            cadencia,
            cancelado: Arc::default(),
            interno: Mutex::new(Interno {
                carregado: None,
                estado,
                ultima_coleta: None,
                ultima_publicacao: None,
                ultimo_conteudo: None,
                ultima_publicacao_guardados: None,
                ultimo_conteudo_guardados: None,
                proxima_tentativa: None,
                trabalhando_antes: false,
                auto: Vec::new(),
                externos: BTreeMap::new(),
            }),
        }
    }

    fn travar(&self) -> MutexGuard<'_, Interno> {
        self.interno.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// (Re)carrega a configuração se o arquivo mudou. `Ok(false)` = sem configuração.
    fn garantir(&self, i: &mut Interno) -> Resultado<bool> {
        let mtime = fs::metadata(caminho_config(&self.catalogo))
            .and_then(|m| m.modified())
            .ok();
        if mtime.is_none() {
            i.carregado = None;
            return Ok(false);
        }
        if i.carregado.as_ref().is_some_and(|c| c.mtime == mtime) {
            return Ok(true);
        }
        i.carregado = None;
        let Some(salva) = config::carregar(&self.catalogo)? else {
            return Ok(false);
        };
        let segredo = salva.segredo(self.cofre.as_ref())?;
        let cliente = ClienteHub::com_relogio(
            &salva.config,
            segredo,
            Arc::clone(&self.relogio),
            Duration::from_secs(20),
        )?
        .com_ritmo(self.cadencia.ritmo)
        .com_cancelamento(Arc::clone(&self.cancelado));
        i.carregado = Some(Carregado {
            config: salva.config,
            cliente: Arc::new(cliente),
            mtime,
        });
        // Configuração nova: tenta já, sem esperar recuo nem intervalo.
        i.proxima_tentativa = None;
        i.ultima_coleta = None;
        Ok(true)
    }

    /// O agente está encerrando: o ciclo em curso e os laços que usam o cliente terminam sem
    /// mandar mais nenhum pedido ao Gateway (só o que já está no ar espera o prazo da rede).
    pub fn cancelar(&self) {
        self.cancelado
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// O Hub tem configuração utilizável (arquivo válido e segredo que o cofre decifra)?
    #[must_use]
    pub fn configurado(&self) -> bool {
        let mut i = self.travar();
        self.garantir(&mut i).unwrap_or(false)
    }

    /// Está na hora de coletar e publicar? Barato: só olha relógio e arquivo de configuração.
    #[must_use]
    pub fn deve_coletar(&self, trabalhando: bool) -> bool {
        let mut i = self.travar();
        let configurado = self.garantir(&mut i).unwrap_or(false);
        let comecou = trabalhando && !i.trabalhando_antes;
        i.trabalhando_antes = trabalhando;
        if !configurado {
            return false;
        }
        let agora = (self.relogio)();
        if i.proxima_tentativa.is_some_and(|p| agora < p) {
            return false;
        }
        // Passado o recuo, a nova tentativa não espera o intervalo normal.
        if i.estado.falhas_seguidas > 0 {
            return true;
        }
        let intervalo = if trabalhando {
            self.cadencia.ativa
        } else {
            self.cadencia.parada
        };
        comecou
            || i.ultima_coleta
                .is_none_or(|t| agora.duration_since(t) >= intervalo)
    }

    /// Um ciclo: publica a Tela (se mudou ou venceu o sinal de vida) e reconcilia os Alertas.
    /// Nunca entra em pânico nem propaga erro: falhas ficam no resultado e no estado gravado.
    pub fn ciclo(&self, inst: &Instantaneo) -> ResultadoCiclo {
        let mut i = self.travar();
        match self.garantir(&mut i) {
            Ok(true) => {}
            Ok(false) => return ResultadoCiclo::NaoConfigurado,
            Err(e) => {
                let msg = e.to_string();
                self.registrar_falha(&mut i, &msg);
                return ResultadoCiclo::Feito {
                    tela: Tela::Falhou,
                    alertas: ResumoAlertas::default(),
                    erro: Some(msg),
                };
            }
        }
        let agora = (self.relogio)();
        i.ultima_coleta = Some(agora);
        i.estado.ultimo_ciclo_em = Some(agora_unix());

        let conteudo = tela::montar(inst);
        let mudou = i.ultimo_conteudo.as_ref() != Some(&conteudo);
        let vivo = i
            .ultima_publicacao
            .is_none_or(|t| agora.duration_since(t) >= self.cadencia.parada);
        let mut erro: Option<String> = None;
        let mut resultado_tela = Tela::SemMudanca;
        let mut parar = false;
        if mudou || vivo {
            match self.publicar_tela(&mut i, &conteudo) {
                Ok(v) => resultado_tela = Tela::Publicada(v),
                Err(e) => {
                    parar = e.transitorio() || matches!(e, ErroHub::Credenciais);
                    erro = Some(e.to_string());
                    resultado_tela = Tela::Falhou;
                }
            }
        }
        if let Some(g) = &inst.guardados {
            let conteudo = tela_guardados::montar(g);
            let mudou = i.ultimo_conteudo_guardados.as_ref() != Some(&conteudo);
            let vivo = i
                .ultima_publicacao_guardados
                .is_none_or(|t| agora.duration_since(t) >= self.cadencia.parada);
            if (mudou || vivo)
                && !parar
                && let Err(e) = self.publicar_tela_guardados(&mut i, &conteudo)
            {
                parar = e.transitorio() || matches!(e, ErroHub::Credenciais);
                erro.get_or_insert_with(|| e.to_string());
                resultado_tela = Tela::Falhou;
            }
        }
        i.auto = alertas_do_instantaneo(inst);
        let alertas = if parar {
            ResumoAlertas::default()
        } else {
            self.reconciliar_agora(&mut i)
        };
        if erro.is_none() {
            erro.clone_from(&alertas.erro);
        }
        // Cancelado no meio do ciclo: não é falha do Gateway, e o recuo não vai para o disco.
        if self.cancelado.load(std::sync::atomic::Ordering::SeqCst) {
            return ResultadoCiclo::Feito {
                tela: resultado_tela,
                alertas,
                erro: None,
            };
        }
        match &erro {
            Some(msg) => self.registrar_falha(&mut i, msg),
            None => {
                i.estado.falhas_seguidas = 0;
                i.estado.ultimo_erro = None;
                i.proxima_tentativa = None;
                self.gravar(&i);
            }
        }
        ResultadoCiclo::Feito {
            tela: resultado_tela,
            alertas,
            erro,
        }
    }

    fn publicar_tela(&self, i: &mut Interno, conteudo: &Value) -> Resultado<u64> {
        let Some(c) = i.carregado.as_ref() else {
            return Err(ErroHub::NaoConfigurado);
        };
        let mut versao = (i.estado.versao + 1).max(agora_ms());
        for tentativa in 0..2 {
            let corpo = tela::finalizar(conteudo.clone(), versao, agora_unix());
            match c.cliente.publicar_tela(&corpo) {
                Ok(()) => {
                    i.estado.versao = versao;
                    i.estado.tela_publicada_em = Some(agora_unix());
                    i.ultimo_conteudo = Some(conteudo.clone());
                    i.ultima_publicacao = Some((self.relogio)());
                    return Ok(versao);
                }
                // O Gateway guarda uma versão maior (relógio voltou, banco restaurado): sobe.
                Err(ErroHub::VersaoAntiga { anterior }) if tentativa == 0 => {
                    versao = anterior.saturating_add(1);
                }
                Err(e) => return Err(e),
            }
        }
        Err(ErroHub::Invalido("versão da Tela recusada".into()))
    }

    /// Publica a Tela `guardados` (versão própria: cada Tela tem a sua no Gateway).
    fn publicar_tela_guardados(&self, i: &mut Interno, conteudo: &Value) -> Resultado<u64> {
        let Some(c) = i.carregado.as_ref() else {
            return Err(ErroHub::NaoConfigurado);
        };
        let mut versao = (i.estado.versao_guardados + 1).max(agora_ms());
        for tentativa in 0..2 {
            let corpo = tela::finalizar(conteudo.clone(), versao, agora_unix());
            match c.cliente.publicar_tela(&corpo) {
                Ok(()) => {
                    i.estado.versao_guardados = versao;
                    i.estado.tela_guardados_publicada_em = Some(agora_unix());
                    i.ultimo_conteudo_guardados = Some(conteudo.clone());
                    i.ultima_publicacao_guardados = Some((self.relogio)());
                    return Ok(versao);
                }
                Err(ErroHub::VersaoAntiga { anterior }) if tentativa == 0 => {
                    versao = anterior.saturating_add(1);
                }
                Err(e) => return Err(e),
            }
        }
        Err(ErroHub::Invalido("versão da Tela recusada".into()))
    }

    fn reconciliar_agora(&self, i: &mut Interno) -> ResumoAlertas {
        let externos: Vec<Alerta> = i.externos.values().cloned().collect();
        let Some(c) = i.carregado.as_ref() else {
            return ResumoAlertas::default();
        };
        let auto = i.auto.clone();
        let r = reconciliar(&c.cliente, &mut i.estado.alertas, &auto, &externos);
        // O que subiu ao Gateway deixa de ser "pendente": o estado gravado já o guarda.
        i.externos
            .retain(|k, _| !i.estado.alertas.publicados.contains_key(k));
        r
    }

    fn registrar_falha(&self, i: &mut Interno, msg: &str) {
        i.estado.falhas_seguidas = i.estado.falhas_seguidas.saturating_add(1);
        i.estado.ultimo_erro = Some(crate::util::linha_segura(msg, 300));
        let expoente = i.estado.falhas_seguidas.saturating_sub(1).min(16);
        let espera = self
            .cadencia
            .recuo_inicial
            .saturating_mul(1u32 << expoente)
            .min(self.cadencia.recuo_maximo);
        i.proxima_tentativa = Some((self.relogio)() + espera);
        self.gravar(i);
    }

    fn gravar(&self, i: &Interno) {
        if let Ok(b) = serde_json::to_vec_pretty(&i.estado) {
            let _ = config::escrever_privado(&caminho_estado(&self.catalogo), &b);
        }
    }

    /// Pede que `alerta` fique aberto no Hub até alguém chamar [`resolver_alerta`](Self::resolver_alerta).
    /// Idempotente pela `chave` (`eventId`). Sem configuração, descarta.
    ///
    /// # Errors
    /// Só configuração ilegível ou cofre indisponível; falha de rede vira [`Efeito::Pendente`].
    pub fn publicar_alerta(&self, alerta: Alerta) -> Resultado<Efeito> {
        let mut i = self.travar();
        if !self.garantir(&mut i)? {
            return Ok(Efeito::SemConfiguracao);
        }
        i.externos.insert(alerta.chave.clone(), alerta);
        let r = self.reconciliar_agora(&mut i);
        self.gravar(&i);
        Ok(match r.erro {
            Some(e) => Efeito::Pendente(e),
            None => Efeito::Feito,
        })
    }

    /// Resolve o alerta de `chave` no Hub (a causa sumiu). Chave desconhecida não é erro.
    ///
    /// # Errors
    /// Configuração ilegível; falha de rede vira [`Efeito::Pendente`] (o alerta continua e a
    /// próxima chamada tenta de novo).
    pub fn resolver_alerta(&self, chave: &str) -> Resultado<Efeito> {
        let mut i = self.travar();
        if !self.garantir(&mut i)? {
            return Ok(Efeito::SemConfiguracao);
        }
        let i = &mut *i;
        i.externos.remove(chave);
        let Some(c) = i.carregado.as_ref() else {
            return Ok(Efeito::SemConfiguracao);
        };
        let r = resolver_publicado(&c.cliente, &mut i.estado.alertas, chave);
        self.gravar(i);
        Ok(match r {
            Ok(_) => Efeito::Feito,
            Err(e) => Efeito::Pendente(e.to_string()),
        })
    }

    /// O cliente do Gateway da configuração em uso, para as esperas longas (Caixa de Entrada,
    /// Ações) e demais chamadas fora do ciclo. É um `Arc`: o Hub não fica travado durante a
    /// chamada, e uma troca de configuração vale a partir da próxima vez que se pedir o cliente.
    /// `None` = sem configuração.
    ///
    /// # Errors
    /// Configuração ilegível ou cofre indisponível.
    pub fn cliente(&self) -> Resultado<Option<Arc<ClienteHub>>> {
        let mut i = self.travar();
        if !self.garantir(&mut i)? {
            return Ok(None);
        }
        Ok(i.carregado.as_ref().map(|c| Arc::clone(&c.cliente)))
    }

    /// Pede que o próximo `deve_coletar` dê sim (algo mudou e a Tela deve refletir já, por
    /// exemplo depois de aceitar uma Tag Sugerida).
    pub fn forcar_coleta(&self) {
        let mut i = self.travar();
        i.ultima_coleta = None;
    }

    /// `eventId`s de Alertas de outros módulos que o Gateway já tem abertos e que começam por
    /// `prefixo` (o agente os confere ao subir: o que fechou durante a queda é resolvido).
    #[must_use]
    pub fn alertas_externos_publicados(&self, prefixo: &str) -> Vec<String> {
        self.travar()
            .estado
            .alertas
            .publicados
            .iter()
            .filter(|(k, p)| p.externo && k.starts_with(prefixo))
            .map(|(k, _)| k.clone())
            .collect()
    }

    /// Configuração em uso (sem segredo), se houver.
    #[must_use]
    pub fn config(&self) -> Option<ConfigHub> {
        let mut i = self.travar();
        self.garantir(&mut i).ok()?;
        i.carregado.as_ref().map(|c| c.config.clone())
    }
}
