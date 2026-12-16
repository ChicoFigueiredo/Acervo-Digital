//! Regra de Autopausa da Chave IA (ADR 0009).
//!
//! - **Pausa:** a IA local abaixo de `min_tokens_por_seg` por `janela_min` minutos seguidos,
//!   enquanto recebe lotes, põe a Chave IA em [`EstadoChave::Autopausa`]. Os livros lidos passam
//!   a `aguardando_ia`, como numa pausa do usuário.
//! - **Retomada:** a cada `verificar_retomada_min` minutos, com a Chave em Autopausa (mesmo com
//!   o `processar` parado), vê se a VRAM livre comporta o modelo e religa. Uma pausa do usuário
//!   nunca é religada aqui; e quem liga ou desliga a Chave à mão sempre vence.
//!
//! A regra em si ([`ReguladorIa`]) é pura: recebe amostras com marcas de tempo e devolve uma
//! decisão. A sonda de VRAM ([`SondaVram`]) e o relógio são injetáveis.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::{Duration, Instant};

use dag_biblio_ia::{EntradaClassificacao, ResultadoClassificacao};
use dag_core::{Chave, ConfigAutopausa, EstadoChave};
use dag_store::configuracao;
use rusqlite::Connection;

use crate::biblioteca::ClassificadorIa;
use crate::chaves::Chaves;
use crate::erro::ErroAgente;

const MS_POR_MIN: u64 = 60_000;
/// Separa o motivo da Autopausa do aviso de que a retomada automática não é possível.
const SEPARADOR_AVISO: &str = " | ";

/// Relógio em milissegundos (monotônico). Injetável nos testes.
pub type Relogio = Arc<dyn Fn() -> u64 + Send + Sync>;

/// O relógio real: milissegundos desde a primeira leitura no processo.
#[must_use]
pub fn relogio_real() -> Relogio {
    static INICIO: OnceLock<Instant> = OnceLock::new();
    Arc::new(|| {
        let ms = INICIO.get_or_init(Instant::now).elapsed().as_millis();
        u64::try_from(ms).unwrap_or(u64::MAX)
    })
}

fn travar<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

// ---------------------------------------------------------------------------------------------
// A regra
// ---------------------------------------------------------------------------------------------

/// Uma chamada da IA que gerou texto.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Amostra {
    /// Quando a chamada terminou (ms, do relógio do agente).
    pub fim_ms: u64,
    /// Tempo de parede da chamada (ms).
    pub duracao_ms: u64,
    /// Tokens gerados.
    pub tokens: f64,
    /// Tempo de geração (ms) que o servidor informou; 0 se não informou (vale a parede).
    pub geracao_ms: f64,
}

impl Amostra {
    #[allow(clippy::cast_precision_loss)]
    fn ms_efetivos(&self) -> f64 {
        if self.geracao_ms > 0.0 {
            self.geracao_ms
        } else {
            self.duracao_ms as f64
        }
    }

    /// Tokens por segundo: pelo tempo de geração do servidor, se houver; senão pela parede.
    #[must_use]
    pub fn tokens_por_seg(&self) -> f64 {
        let ms = self.ms_efetivos();
        if ms > 0.0 {
            self.tokens * 1000.0 / ms
        } else {
            f64::INFINITY
        }
    }

    fn inicio_ms(&self) -> u64 {
        self.fim_ms.saturating_sub(self.duracao_ms)
    }
}

/// O que a regra manda fazer com a IA.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decisao {
    Continuar,
    Pausar { motivo: String },
}

/// Janela de lentidão: pausa quando toda amostra de `janela_min` minutos seguidos ficou abaixo
/// do mínimo. Uma amostra boa, ou a IA ficar parada por mais que a janela, zera a contagem.
#[derive(Debug, Default)]
pub struct ReguladorIa {
    /// Início da sequência de amostras lentas.
    desde_ms: Option<u64>,
    ultimo_fim_ms: u64,
    tokens: f64,
    ms: f64,
}

impl ReguladorIa {
    #[must_use]
    pub fn novo() -> Self {
        Self::default()
    }

    /// Esquece a sequência de lentidão.
    pub fn reiniciar(&mut self) {
        *self = Self::default();
    }

    /// Registra uma amostra e diz se a IA deve parar.
    pub fn registrar(&mut self, a: Amostra, cfg: &ConfigAutopausa) -> Decisao {
        if !cfg.ativa || a.tokens_por_seg() >= f64::from(cfg.min_tokens_por_seg) {
            self.reiniciar();
            return Decisao::Continuar;
        }
        let janela_ms = u64::from(cfg.janela_min) * MS_POR_MIN;
        // A IA ficou parada por mais que a janela entre duas amostras lentas: não é seguido.
        if self.desde_ms.is_some() && a.inicio_ms() > self.ultimo_fim_ms.saturating_add(janela_ms) {
            self.reiniciar();
        }
        let desde = *self.desde_ms.get_or_insert(a.inicio_ms());
        self.ultimo_fim_ms = a.fim_ms;
        self.tokens += a.tokens;
        self.ms += a.ms_efetivos();
        if a.fim_ms.saturating_sub(desde) < janela_ms {
            return Decisao::Continuar;
        }
        let media = if self.ms > 0.0 {
            self.tokens * 1000.0 / self.ms
        } else {
            0.0
        };
        Decisao::Pausar {
            motivo: format!(
                "IA lenta: {media:.0} tok/s por {} min (mínimo {})",
                cfg.janela_min, cfg.min_tokens_por_seg
            ),
        }
    }
}

/// Amostra de uma chamada, a partir dos registros de inferência dos resultados. Usa
/// `eval_count`/`eval_duration` do servidor; sem eles, o tamanho da resposta (4 caracteres por
/// token) sobre o tempo da chamada. Passadas de visão não contam.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn amostra_dos_resultados<'a>(
    resultados: impl IntoIterator<Item = &'a ResultadoClassificacao>,
    fim_ms: u64,
    duracao_ms: u64,
) -> Option<Amostra> {
    let (mut tokens, mut geracao_ms, mut tempo_ms) = (0.0_f64, 0.0_f64, 0_u64);
    for r in resultados {
        for reg in r.registros.iter().filter(|g| g.etapa == "texto") {
            if reg.erro.is_some() {
                continue;
            }
            match (reg.metricas.tokens_saida, reg.metricas.ms_geracao) {
                (Some(n), Some(ms)) if ms > 0.0 => {
                    tokens += n as f64;
                    geracao_ms += ms;
                }
                _ => {
                    let n = reg.metricas.tokens_saida.unwrap_or_else(|| {
                        reg.resposta_bruta
                            .as_deref()
                            .map_or(0, |t| t.chars().count() as u64 / 4)
                    });
                    if n > 0 && reg.tempo_ms > 0 {
                        tokens += n as f64;
                        geracao_ms += reg.tempo_ms as f64;
                    }
                }
            }
            tempo_ms += reg.tempo_ms;
        }
    }
    if tokens <= 0.0 {
        return None;
    }
    Some(Amostra {
        fim_ms,
        duracao_ms: if duracao_ms > 0 { duracao_ms } else { tempo_ms },
        tokens,
        geracao_ms,
    })
}

// ---------------------------------------------------------------------------------------------
// VRAM
// ---------------------------------------------------------------------------------------------

/// Resultado da sonda de VRAM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Vram {
    Livre {
        livre_mib: u64,
        total_mib: u64,
    },
    /// Sem `nvidia-smi` (ou ele falhou): não dá para decidir.
    Desconhecida(String),
}

/// Diz quanta VRAM está livre. Só lê: nunca mexe nos processos da GPU.
pub trait SondaVram: Send + Sync {
    fn sondar(&self) -> Vram;
}

/// `nvidia-smi --query-gpu=memory.free,memory.total --format=csv,noheader,nounits`. Com mais de
/// uma GPU vale a de mais memória livre (o Ollama carrega o modelo numa só).
#[derive(Debug, Default, Clone, Copy)]
pub struct NvidiaSmi;

impl SondaVram for NvidiaSmi {
    fn sondar(&self) -> Vram {
        let filho = Command::new("nvidia-smi")
            .args([
                "--query-gpu=memory.free,memory.total",
                "--format=csv,noheader,nounits",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        let mut filho = match filho {
            Ok(f) => f,
            Err(e) => return Vram::Desconhecida(format!("nvidia-smi indisponível ({e})")),
        };
        let limite = Instant::now() + Duration::from_secs(15);
        loop {
            match filho.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if Instant::now() < limite => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                _ => {
                    let _ = filho.kill();
                    let _ = filho.wait();
                    return Vram::Desconhecida("nvidia-smi não respondeu".into());
                }
            }
        }
        match filho.wait_with_output() {
            Ok(o) if o.status.success() => {
                interpretar_nvidia_smi(&String::from_utf8_lossy(&o.stdout))
            }
            Ok(o) => Vram::Desconhecida(format!("nvidia-smi falhou ({})", o.status)),
            Err(e) => Vram::Desconhecida(format!("nvidia-smi falhou ({e})")),
        }
    }
}

/// Lê a saída CSV (`livre, total` em MiB, uma linha por GPU).
#[must_use]
pub fn interpretar_nvidia_smi(saida: &str) -> Vram {
    saida
        .lines()
        .filter_map(|l| {
            let (livre, total) = l.split_once(',')?;
            Some((
                livre.trim().parse::<u64>().ok()?,
                total.trim().parse::<u64>().ok()?,
            ))
        })
        .max_by_key(|(livre, _)| *livre)
        .map_or_else(
            || Vram::Desconhecida("saída do nvidia-smi ilegível".into()),
            |(livre_mib, total_mib)| Vram::Livre {
                livre_mib,
                total_mib,
            },
        )
}

// ---------------------------------------------------------------------------------------------
// O conjunto: configuração, regra, sonda, retomada
// ---------------------------------------------------------------------------------------------

/// O que a verificação de retomada concluiu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Retomada {
    /// A Chave IA não está em Autopausa (rodando, ou pausada pelo usuário): nada a fazer.
    NaoAplicavel,
    Retomou {
        livre_mib: u64,
    },
    Insuficiente {
        livre_mib: u64,
        necessario_mib: u64,
    },
    /// Sem como medir a VRAM: não religa.
    Desconhecida(String),
}

/// A Regra de Autopausa da IA, compartilhada entre o caminho da IA, o controle e o vigia.
pub struct Autopausa {
    chaves: Arc<Chaves>,
    caminho: Option<PathBuf>,
    config: Mutex<ConfigAutopausa>,
    regulador: Mutex<ReguladorIa>,
    sonda: Mutex<Arc<dyn SondaVram>>,
    relogio: Mutex<Relogio>,
    /// De onde conta a próxima conferência de retomada (início da Autopausa ou da última).
    ref_retomada_ms: Mutex<Option<u64>>,
}

impl std::fmt::Debug for Autopausa {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Autopausa")
            .field("config", &*travar(&self.config))
            .finish_non_exhaustive()
    }
}

impl Autopausa {
    /// Só memória, padrões, sonda real e relógio real.
    #[must_use]
    pub fn em_memoria(chaves: Arc<Chaves>) -> Arc<Self> {
        Self::criar(chaves, None, ConfigAutopausa::default())
    }

    /// Lê os limites gravados em `conn` (o Catálogo em `caminho`); mudanças são gravadas lá.
    pub(crate) fn carregar(conn: &Connection, caminho: PathBuf, chaves: Arc<Chaves>) -> Arc<Self> {
        let cfg = configuracao::ler_autopausa(conn).unwrap_or_default();
        Self::criar(chaves, Some(caminho), cfg)
    }

    fn criar(chaves: Arc<Chaves>, caminho: Option<PathBuf>, config: ConfigAutopausa) -> Arc<Self> {
        Arc::new(Self {
            chaves,
            caminho,
            config: Mutex::new(config),
            regulador: Mutex::new(ReguladorIa::novo()),
            sonda: Mutex::new(Arc::new(NvidiaSmi)),
            relogio: Mutex::new(relogio_real()),
            ref_retomada_ms: Mutex::new(None),
        })
    }

    /// Troca a sonda de VRAM (testes).
    pub fn usar_sonda(&self, s: Arc<dyn SondaVram>) {
        *travar(&self.sonda) = s;
    }

    /// Troca o relógio (testes).
    pub fn usar_relogio(&self, r: Relogio) {
        *travar(&self.relogio) = r;
    }

    fn agora_ms(&self) -> u64 {
        let r = Arc::clone(&travar(&self.relogio));
        r()
    }

    #[must_use]
    pub fn config(&self) -> ConfigAutopausa {
        travar(&self.config).clone()
    }

    /// Aplica as alterações, valida e grava no Catálogo. Devolve os limites vigentes.
    ///
    /// # Errors
    /// Limite inválido ou falha ao gravar (nada muda).
    pub fn alterar(
        &self,
        alteracao: impl FnOnce(&mut ConfigAutopausa),
    ) -> Result<ConfigAutopausa, ErroAgente> {
        let mut g = travar(&self.config);
        let mut nova = g.clone();
        alteracao(&mut nova);
        nova.validar().map_err(ErroAgente::Invalido)?;
        if nova != *g {
            if let Some(caminho) = &self.caminho {
                let conn = Connection::open(caminho)?;
                conn.busy_timeout(Duration::from_secs(30))?;
                configuracao::gravar_autopausa(&conn, &nova)?;
            }
            g.clone_from(&nova);
        }
        drop(g);
        if !nova.ativa {
            travar(&self.regulador).reiniciar();
        }
        Ok(nova)
    }

    /// Alimenta a regra com uma chamada da IA; pausa a Chave se a janela de lentidão fechou.
    /// Devolve `true` se pausou.
    pub fn registrar(&self, amostra: Amostra) -> bool {
        let cfg = self.config();
        let mut reg = travar(&self.regulador);
        if !self.chaves.estado(Chave::Ia).rodando() {
            reg.reiniciar();
            return false;
        }
        let Decisao::Pausar { motivo } = reg.registrar(amostra, &cfg) else {
            return false;
        };
        reg.reiniciar();
        drop(reg);
        // Só pausa quem está rodando: uma pausa do usuário feita agora não é sobrescrita.
        if !self.chaves.estado(Chave::Ia).rodando() {
            return false;
        }
        if self
            .chaves
            .definir_estado(Chave::Ia, EstadoChave::Autopausa { motivo })
            .is_err()
        {
            return false;
        }
        *travar(&self.ref_retomada_ms) = Some(self.agora_ms());
        true
    }

    /// Vê se a VRAM livre comporta o modelo e, se sim, religa a Chave IA (só em Autopausa).
    pub fn verificar_retomada(&self) -> Retomada {
        let EstadoChave::Autopausa { motivo } = self.chaves.estado(Chave::Ia) else {
            return Retomada::NaoAplicavel;
        };
        // A Autopausa Térmica tem a sua própria retomada: esta não a religa (ADR 0013).
        if self.chaves.estado(Chave::Ia).autopausa_termica() {
            return Retomada::NaoAplicavel;
        }
        let necessario_mib = self.config().vram_modelo_mib;
        let sonda = Arc::clone(&travar(&self.sonda));
        match sonda.sondar() {
            Vram::Livre { livre_mib, .. } if livre_mib >= necessario_mib => {
                // Se alguém mexeu na Chave enquanto sondava, o gesto dele vale.
                if matches!(self.chaves.estado(Chave::Ia), EstadoChave::Autopausa { .. })
                    && self
                        .chaves
                        .definir_estado(Chave::Ia, EstadoChave::Rodando)
                        .is_ok()
                {
                    travar(&self.regulador).reiniciar();
                    return Retomada::Retomou { livre_mib };
                }
                Retomada::NaoAplicavel
            }
            Vram::Livre { livre_mib, .. } => Retomada::Insuficiente {
                livre_mib,
                necessario_mib,
            },
            Vram::Desconhecida(m) => {
                let base = motivo.split(SEPARADOR_AVISO).next().unwrap_or(&motivo);
                let novo = format!("{base}{SEPARADOR_AVISO}retomada automática indisponível: {m}");
                if matches!(self.chaves.estado(Chave::Ia), EstadoChave::Autopausa { .. }) {
                    let _ = self
                        .chaves
                        .definir_estado(Chave::Ia, EstadoChave::Autopausa { motivo: novo });
                }
                Retomada::Desconhecida(m)
            }
        }
    }

    /// Um passo do vigia: com a Chave em Autopausa, confere a retomada a cada
    /// `verificar_retomada_min` (contados do início da Autopausa ou da última conferência).
    pub fn passo_do_vigia(&self) -> Option<Retomada> {
        if !matches!(self.chaves.estado(Chave::Ia), EstadoChave::Autopausa { .. }) {
            *travar(&self.ref_retomada_ms) = None;
            return None;
        }
        let agora = self.agora_ms();
        let intervalo = u64::from(self.config().verificar_retomada_min) * MS_POR_MIN;
        {
            let mut r = travar(&self.ref_retomada_ms);
            match *r {
                None => {
                    *r = Some(agora);
                    return None;
                }
                Some(t) if agora.saturating_sub(t) < intervalo => return None,
                Some(_) => *r = Some(agora),
            }
        }
        Some(self.verificar_retomada())
    }

    /// Sobe a thread do vigia: roda [`Self::passo_do_vigia`] a cada segundo, mesmo com o
    /// `processar` parado, e termina quando o último dono da regra a larga.
    pub fn iniciar_vigia(self: &Arc<Self>) {
        let fraca: Weak<Self> = Arc::downgrade(self);
        let _ = std::thread::Builder::new()
            .name("dag-autopausa".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_secs(1));
                    let Some(a) = fraca.upgrade() else { return };
                    a.passo_do_vigia();
                }
            });
    }
}

// ---------------------------------------------------------------------------------------------
// A IA medida
// ---------------------------------------------------------------------------------------------

/// Chamadas, tokens e tempo de geração da IA desde a última retirada: alimenta a Sessão de
/// Curadoria sem que o classificador conheça o Catálogo.
#[derive(Debug, Default)]
pub(crate) struct ContadorIa {
    chamadas: AtomicU64,
    tokens: AtomicU64,
    ms: AtomicU64,
}

impl ContadorIa {
    fn somar(&self, chamadas: u64, tokens: f64, ms: f64) {
        self.chamadas.fetch_add(chamadas, Ordering::Relaxed);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        {
            self.tokens
                .fetch_add(tokens.max(0.0) as u64, Ordering::Relaxed);
            self.ms.fetch_add(ms.max(0.0) as u64, Ordering::Relaxed);
        }
    }

    /// Retira (e zera) o acumulado: `(chamadas, tokens, ms de geração)`.
    pub(crate) fn tomar(&self) -> (u64, u64, u64) {
        (
            self.chamadas.swap(0, Ordering::Relaxed),
            self.tokens.swap(0, Ordering::Relaxed),
            self.ms.swap(0, Ordering::Relaxed),
        )
    }
}

/// Envolve o classificador e alimenta a regra com a velocidade de cada chamada.
pub(crate) struct IaMedida {
    pub(crate) interna: Arc<dyn ClassificadorIa>,
    pub(crate) regra: Arc<Autopausa>,
    pub(crate) contador: Arc<ContadorIa>,
}

impl IaMedida {
    fn medir<'a>(
        &self,
        inicio_ms: u64,
        resultados: impl IntoIterator<Item = &'a ResultadoClassificacao>,
    ) {
        let fim = self.regra.agora_ms();
        let resultados: Vec<&ResultadoClassificacao> = resultados.into_iter().collect();
        let chamadas = resultados.len() as u64;
        if let Some(a) = amostra_dos_resultados(resultados, fim, fim.saturating_sub(inicio_ms)) {
            self.contador.somar(chamadas, a.tokens, a.ms_efetivos());
            self.regra.registrar(a);
        } else {
            self.contador.somar(chamadas, 0.0, 0.0);
        }
    }
}

impl ClassificadorIa for IaMedida {
    fn nome(&self) -> String {
        self.interna.nome()
    }

    fn classificar(
        &self,
        entrada: &EntradaClassificacao,
    ) -> Result<ResultadoClassificacao, String> {
        let t0 = self.regra.agora_ms();
        let r = self.interna.classificar(entrada);
        self.medir(t0, r.as_ref().ok());
        r
    }

    fn classificar_lote(
        &self,
        entradas: &[EntradaClassificacao],
    ) -> Vec<Result<ResultadoClassificacao, String>> {
        let t0 = self.regra.agora_ms();
        let r = self.interna.classificar_lote(entradas);
        self.medir(t0, r.iter().filter_map(|x| x.as_ref().ok()));
        r
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    fn cfg() -> ConfigAutopausa {
        ConfigAutopausa::default() // 20 tok/s, janela 10 min
    }

    /// Amostra de 1 min terminando em `fim_min`, com `tps` tokens/s.
    fn am(fim_min: u64, tps: f64) -> Amostra {
        Amostra {
            fim_ms: fim_min * MS_POR_MIN,
            duracao_ms: MS_POR_MIN,
            tokens: tps * 60.0,
            geracao_ms: 60_000.0,
        }
    }

    #[test]
    fn abaixo_do_minimo_por_menos_que_a_janela_nao_pausa() {
        let mut r = ReguladorIa::novo();
        for m in 1..=9 {
            assert_eq!(r.registrar(am(m, 12.0), &cfg()), Decisao::Continuar, "{m}");
        }
    }

    #[test]
    fn abaixo_do_minimo_pela_janela_toda_pausa_com_motivo() {
        let mut r = ReguladorIa::novo();
        for m in 1..=9 {
            assert_eq!(r.registrar(am(m, 12.0), &cfg()), Decisao::Continuar);
        }
        assert_eq!(
            r.registrar(am(10, 12.0), &cfg()),
            Decisao::Pausar {
                motivo: "IA lenta: 12 tok/s por 10 min (mínimo 20)".into()
            }
        );
    }

    #[test]
    fn recuperar_dentro_da_janela_zera_a_contagem() {
        let mut r = ReguladorIa::novo();
        for m in 1..=8 {
            r.registrar(am(m, 12.0), &cfg());
        }
        assert_eq!(r.registrar(am(9, 45.0), &cfg()), Decisao::Continuar);
        // Recomeça do zero: mais 9 minutos lentos ainda não bastam.
        for m in 10..=18 {
            assert_eq!(r.registrar(am(m, 12.0), &cfg()), Decisao::Continuar, "{m}");
        }
        assert!(matches!(
            r.registrar(am(19, 12.0), &cfg()),
            Decisao::Pausar { .. }
        ));
    }

    #[test]
    fn ia_parada_por_mais_que_a_janela_quebra_a_sequencia() {
        let mut r = ReguladorIa::novo();
        r.registrar(am(1, 5.0), &cfg());
        // Uma hora depois: a lentidão de antes não conta.
        assert_eq!(r.registrar(am(61, 5.0), &cfg()), Decisao::Continuar);
    }

    #[test]
    fn regra_desligada_nunca_pausa() {
        let c = ConfigAutopausa {
            ativa: false,
            ..cfg()
        };
        let mut r = ReguladorIa::novo();
        assert_eq!(r.registrar(am(30, 1.0), &c), Decisao::Continuar);
    }

    #[test]
    fn amostra_usa_eval_count_e_cai_para_o_tamanho_da_resposta() {
        use dag_biblio_ia::{Metricas, PapelModelo, RegistroInferencia};
        let mut reg = RegistroInferencia {
            papel: PapelModelo::Primario,
            modelo: "m".into(),
            versao_modelo: "m".into(),
            info_servidor: None,
            etapa: "texto".into(),
            versao_prompt: "p".into(),
            hash_prompt: String::new(),
            seed: 0,
            temperatura: 0.0,
            metricas: Metricas::default(),
            tempo_ms: 0,
            resposta_bruta: None,
            erro: None,
            decisao: None,
            material_truncado: false,
            suspeitas_injecao: Vec::new(),
            inicio_unix_ms: 0,
        };
        reg.metricas = Metricas {
            tokens_saida: Some(50),
            ms_geracao: Some(2000.0),
            ..Metricas::default()
        };
        let r = ResultadoClassificacao {
            registros: vec![reg.clone()],
            ..ResultadoClassificacao::default()
        };
        let a = amostra_dos_resultados([&r], 10_000, 3000).unwrap();
        assert!((a.tokens_por_seg() - 25.0).abs() < 1e-9);
        // Sem métricas: 400 caracteres ≈ 100 tokens em 5 s = 20 tok/s.
        reg.metricas = Metricas::default();
        reg.resposta_bruta = Some("x".repeat(400));
        reg.tempo_ms = 5000;
        let r = ResultadoClassificacao {
            registros: vec![reg],
            ..ResultadoClassificacao::default()
        };
        let a = amostra_dos_resultados([&r], 10_000, 5000).unwrap();
        assert!((a.tokens_por_seg() - 20.0).abs() < 1e-9);
        assert!(amostra_dos_resultados([&ResultadoClassificacao::default()], 1, 1).is_none());
    }

    #[test]
    fn nvidia_smi_interpreta_a_saida() {
        assert_eq!(
            interpretar_nvidia_smi("1200, 8192\n7000, 12288\n"),
            Vram::Livre {
                livre_mib: 7000,
                total_mib: 12288
            }
        );
        assert!(matches!(interpretar_nvidia_smi(""), Vram::Desconhecida(_)));
        assert!(matches!(
            interpretar_nvidia_smi("No devices were found"),
            Vram::Desconhecida(_)
        ));
    }

    struct Fixa(Vram);
    impl SondaVram for Fixa {
        fn sondar(&self) -> Vram {
            self.0.clone()
        }
    }

    fn com_sonda(v: Vram) -> (Arc<Chaves>, Arc<Autopausa>) {
        let c = Chaves::em_memoria();
        let a = Autopausa::em_memoria(Arc::clone(&c));
        a.usar_sonda(Arc::new(Fixa(v)));
        (c, a)
    }

    fn pausar_lenta(c: &Chaves) {
        c.definir_estado(
            Chave::Ia,
            EstadoChave::Autopausa {
                motivo: "IA lenta: 12 tok/s por 10 min (mínimo 20)".into(),
            },
        )
        .unwrap();
    }

    #[test]
    fn vram_suficiente_religa_a_autopausa() {
        let (c, a) = com_sonda(Vram::Livre {
            livre_mib: 10_000,
            total_mib: 12288,
        });
        pausar_lenta(&c);
        assert_eq!(
            a.verificar_retomada(),
            Retomada::Retomou { livre_mib: 10_000 }
        );
        assert!(c.estado(Chave::Ia).rodando());
    }

    #[test]
    fn vram_insuficiente_mantem_a_autopausa() {
        let (c, a) = com_sonda(Vram::Livre {
            livre_mib: 2000,
            total_mib: 12288,
        });
        pausar_lenta(&c);
        assert!(matches!(
            a.verificar_retomada(),
            Retomada::Insuficiente { .. }
        ));
        assert_eq!(c.estado(Chave::Ia).rotulo(), "autopausa");
    }

    #[test]
    fn vram_desconhecida_nao_religa_e_diz_no_motivo() {
        let (c, a) = com_sonda(Vram::Desconhecida("nvidia-smi indisponível".into()));
        pausar_lenta(&c);
        assert!(matches!(a.verificar_retomada(), Retomada::Desconhecida(_)));
        a.verificar_retomada(); // repetir não empilha avisos
        let e = c.estado(Chave::Ia);
        let m = e.motivo().unwrap();
        assert!(m.starts_with("IA lenta: 12 tok/s"), "{m}");
        assert_eq!(
            m.matches("retomada automática indisponível").count(),
            1,
            "{m}"
        );
        assert!(m.contains("nvidia-smi indisponível"), "{m}");
    }

    #[test]
    fn pausa_do_usuario_nunca_e_religada() {
        let (c, a) = com_sonda(Vram::Livre {
            livre_mib: 99_999,
            total_mib: 99_999,
        });
        c.definir(Chave::Ia, false).unwrap();
        assert_eq!(a.verificar_retomada(), Retomada::NaoAplicavel);
        assert_eq!(a.passo_do_vigia(), None);
        assert_eq!(c.estado(Chave::Ia), EstadoChave::PausadaPeloUsuario);
    }

    #[test]
    fn vigia_confere_a_cada_intervalo() {
        let (c, a) = com_sonda(Vram::Livre {
            livre_mib: 10_000,
            total_mib: 12288,
        });
        let t = Arc::new(AtomicU64::new(0));
        let t2 = Arc::clone(&t);
        a.usar_relogio(Arc::new(move || t2.load(Ordering::SeqCst)));
        pausar_lenta(&c);
        assert_eq!(a.passo_do_vigia(), None); // marca o início
        t.store(14 * MS_POR_MIN, Ordering::SeqCst);
        assert_eq!(a.passo_do_vigia(), None);
        t.store(15 * MS_POR_MIN, Ordering::SeqCst);
        assert_eq!(
            a.passo_do_vigia(),
            Some(Retomada::Retomou { livre_mib: 10_000 })
        );
    }

    #[test]
    fn alterar_valida_os_limites() {
        let (_, a) = com_sonda(Vram::Desconhecida("x".into()));
        let nova = a.alterar(|c| c.janela_min = 3).unwrap();
        assert_eq!(nova.janela_min, 3);
        assert!(a.alterar(|c| c.janela_min = 0).is_err());
        assert_eq!(a.config().janela_min, 3);
    }
}
