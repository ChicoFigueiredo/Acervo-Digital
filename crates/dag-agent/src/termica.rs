//! Autopausa Térmica e descanso entre lotes (ADR 0013).
//!
//! - **Pausa:** a MÉDIA das leituras de CPU ou de GPU nos últimos `janela_media_s` (padrão 2 min)
//!   acima do limite (padrão 85 °C, estritamente maior) pausa as Chaves IA e Leitura de Livros (e
//!   a Varredura, se `incluir_varredura`) em [`EstadoChave::Autopausa`] com motivo
//!   "autopausa térmica: CPU média 2 min 86 °C". Um pico isolado não pausa, e a janela precisa
//!   estar preenchida (partida a frio não pausa com uma leitura só).
//! - **Retomada:** só quando as duas temperaturas ficam em `retomar_abaixo_c` ou menos por
//!   `estabilidade_s` segundos seguidos. Leitura desconhecida nunca pausa e não impede a retomada.
//! - **Independência:** só pausa Chave que está rodando e só religa a que ela mesma pausou (motivo
//!   com [`PREFIXO_AUTOPAUSA_TERMICA`]): pausa do usuário e Autopausa por tokens/s não são tocadas.
//! - **Descanso:** espera interrompível depois de cada lote enviado à IA.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use dag_core::{Chave, ConfigAutopausaTermica, EstadoChave, PREFIXO_AUTOPAUSA_TERMICA};
use dag_store::configuracao;
use rusqlite::Connection;

use crate::autopausa::{Relogio, relogio_real};
use crate::chaves::Chaves;
use crate::erro::ErroAgente;

/// Destino dos avisos de sensor ausente.
pub type Aviso = Arc<dyn Fn(&str) + Send + Sync>;

/// Intervalo mínimo entre duas leituras dos sensores.
pub const INTERVALO_LEITURA_MS: u64 = 20_000;

/// Guarda a leitura e descarta as mais velhas que a janela.
fn empurrar(janela: &mut VecDeque<(u64, u32)>, agora: u64, valor: u32, janela_ms: u64) {
    janela.push_back((agora, valor));
    while janela
        .front()
        .is_some_and(|(t, _)| agora.saturating_sub(*t) > janela_ms)
    {
        janela.pop_front();
    }
}

/// Média da janela em °C. `None` se vazia.
fn media(janela: &VecDeque<(u64, u32)>) -> Option<f64> {
    if janela.is_empty() {
        return None;
    }
    let soma: f64 = janela.iter().map(|(_, v)| f64::from(*v)).sum();
    #[allow(clippy::cast_precision_loss)]
    Some(soma / janela.len() as f64)
}

/// A janela cobre quase todo o tempo pedido? (a leitura mais velha tem pelo menos
/// `janela − 1 intervalo` de idade.)
fn janela_preenchida(janela: &VecDeque<(u64, u32)>, agora: u64, janela_ms: u64) -> bool {
    janela.front().is_some_and(|(t, _)| {
        agora.saturating_sub(*t) >= janela_ms.saturating_sub(INTERVALO_LEITURA_MS)
    })
}

/// "2 min", "90 s" ou "2 min 30 s" para o motivo da pausa.
fn rotulo_janela(s: u32) -> String {
    match (s / 60, s % 60) {
        (0, r) => format!("{r} s"),
        (m, 0) => format!("{m} min"),
        (m, r) => format!("{m} min {r} s"),
    }
}

fn travar<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

// ---------------------------------------------------------------------------------------------
// Sondas
// ---------------------------------------------------------------------------------------------

/// Lê as temperaturas (°C). `None`: sem sensor ou leitura falhou.
pub trait SondaTermica: Send + Sync {
    fn cpu_c(&self) -> Option<u32>;
    fn gpu_c(&self) -> Option<u32>;
}

/// Sensores do sistema: hwmon do Linux para a CPU e `nvidia-smi` para a GPU. Só lê.
#[derive(Debug, Clone)]
pub struct SondaSistema {
    hwmon: PathBuf,
    thermal: PathBuf,
}

impl Default for SondaSistema {
    fn default() -> Self {
        Self {
            hwmon: PathBuf::from("/sys/class/hwmon"),
            thermal: PathBuf::from("/sys/class/thermal"),
        }
    }
}

impl SondaTermica for SondaSistema {
    fn cpu_c(&self) -> Option<u32> {
        ler_cpu(&self.hwmon, &self.thermal)
    }

    fn gpu_c(&self) -> Option<u32> {
        let mut filho = Command::new("nvidia-smi")
            .args([
                "--query-gpu=temperature.gpu",
                "--format=csv,noheader,nounits",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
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
                    return None;
                }
            }
        }
        let o = filho.wait_with_output().ok()?;
        o.status
            .success()
            .then(|| interpretar_temperatura_nvidia(&String::from_utf8_lossy(&o.stdout)))
            .flatten()
    }
}

/// Maior temperatura entre as GPUs (uma por linha), arredondada. Alguns drivers devolvem
/// decimais (`41.21`). `None` se nada legível.
#[must_use]
pub fn interpretar_temperatura_nvidia(saida: &str) -> Option<u32> {
    saida
        .lines()
        .filter_map(|l| l.trim().parse::<f32>().ok())
        .filter(|t| t.is_finite() && *t > 0.0)
        .map(|t| {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let c = t.round() as u32;
            c
        })
        .max()
}

fn ler_texto(p: &Path) -> Option<String> {
    std::fs::read_to_string(p)
        .ok()
        .map(|s| s.trim().to_string())
}

/// Milésimos de grau do sysfs para °C inteiros (arredonda). Zero ou ilegível: `None`.
fn miligraus(p: &Path) -> Option<u32> {
    let m: u64 = ler_texto(p)?.parse().ok()?;
    (m > 0).then(|| u32::try_from((m + 500) / 1000).unwrap_or(u32::MAX))
}

fn subdirs(raiz: &Path, prefixo: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(raiz)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(prefixo))
        .map(|e| e.path())
        .collect();
    v.sort();
    v
}

/// No hwmon `dir` (`nome` já conferido), a entrada `temp*_input` cujo `temp*_label` é `rotulo`.
fn entrada_rotulada(dir: &Path, rotulo: &str) -> Option<u32> {
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let nome = e.file_name().to_string_lossy().into_owned();
        let Some(n) = nome
            .strip_prefix("temp")
            .and_then(|r| r.strip_suffix("_label"))
        else {
            continue;
        };
        if ler_texto(&e.path()).as_deref() == Some(rotulo) {
            return miligraus(&dir.join(format!("temp{n}_input")));
        }
    }
    None
}

/// Temperatura da CPU: `k10temp` (Tctl), senão `coretemp` (Package id 0), senão o maior
/// `thermal_zone*` do tipo `x86_pkg_temp` ou `acpitz`.
#[must_use]
pub fn ler_cpu(hwmon: &Path, thermal: &Path) -> Option<u32> {
    let por_nome = |alvo: &str| {
        subdirs(hwmon, "hwmon")
            .into_iter()
            .filter(|d| ler_texto(&d.join("name")).as_deref() == Some(alvo))
            .collect::<Vec<_>>()
    };
    for d in por_nome("k10temp") {
        if let Some(t) = entrada_rotulada(&d, "Tctl").or_else(|| miligraus(&d.join("temp1_input")))
        {
            return Some(t);
        }
    }
    for d in por_nome("coretemp") {
        if let Some(t) = entrada_rotulada(&d, "Package id 0") {
            return Some(t);
        }
    }
    subdirs(thermal, "thermal_zone")
        .into_iter()
        .filter(|z| {
            matches!(
                ler_texto(&z.join("type")).as_deref(),
                Some("x86_pkg_temp" | "acpitz")
            )
        })
        .filter_map(|z| miligraus(&z.join("temp")))
        .max()
}

// ---------------------------------------------------------------------------------------------
// Política
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Default)]
struct Estado {
    ultima_leitura_ms: Option<u64>,
    cpu: Option<u32>,
    gpu: Option<u32>,
    /// Leituras `(instante ms, °C)` da CPU dentro da janela da média.
    janela_cpu: VecDeque<(u64, u32)>,
    /// Leituras `(instante ms, °C)` da GPU dentro da janela da média.
    janela_gpu: VecDeque<(u64, u32)>,
    /// Desde quando as duas temperaturas estão em `retomar_abaixo_c` ou menos.
    frio_desde_ms: Option<u64>,
    avisou_cpu: bool,
    avisou_gpu: bool,
}

/// A Autopausa Térmica, compartilhada entre o vigia e o caminho da IA (descanso).
pub struct Termica {
    chaves: Arc<Chaves>,
    caminho: Option<PathBuf>,
    config: Mutex<ConfigAutopausaTermica>,
    sonda: Mutex<Arc<dyn SondaTermica>>,
    relogio: Mutex<Relogio>,
    estado: Mutex<Estado>,
    /// Avisos de "sem sensor" (uma vez por sensor), para o log do agente.
    aviso: Mutex<Option<Aviso>>,
}

impl std::fmt::Debug for Termica {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Termica")
            .field("config", &*travar(&self.config))
            .finish_non_exhaustive()
    }
}

impl Termica {
    /// Só memória, padrões, sondas reais e relógio real.
    #[must_use]
    pub fn em_memoria(chaves: Arc<Chaves>) -> Arc<Self> {
        Self::criar(chaves, None, ConfigAutopausaTermica::default())
    }

    /// Lê os limites gravados em `conn` (o Catálogo em `caminho`); mudanças são gravadas lá.
    pub(crate) fn carregar(conn: &Connection, caminho: PathBuf, chaves: Arc<Chaves>) -> Arc<Self> {
        let cfg = configuracao::ler_autopausa_termica(conn).unwrap_or_default();
        Self::criar(chaves, Some(caminho), cfg)
    }

    fn criar(
        chaves: Arc<Chaves>,
        caminho: Option<PathBuf>,
        config: ConfigAutopausaTermica,
    ) -> Arc<Self> {
        Arc::new(Self {
            chaves,
            caminho,
            config: Mutex::new(config),
            sonda: Mutex::new(Arc::new(SondaSistema::default())),
            relogio: Mutex::new(relogio_real()),
            estado: Mutex::new(Estado::default()),
            aviso: Mutex::new(Some(Arc::new(|m| eprintln!("{m}")))),
        })
    }

    /// Troca a sonda (testes).
    pub fn usar_sonda(&self, s: Arc<dyn SondaTermica>) {
        *travar(&self.sonda) = s;
    }

    /// Troca o relógio (testes).
    pub fn usar_relogio(&self, r: Relogio) {
        *travar(&self.relogio) = r;
    }

    /// Troca (ou remove) o destino dos avisos de sensor ausente (testes silenciam).
    pub fn usar_aviso(&self, f: Option<Aviso>) {
        *travar(&self.aviso) = f;
    }

    fn agora_ms(&self) -> u64 {
        let r = Arc::clone(&travar(&self.relogio));
        r()
    }

    #[must_use]
    pub fn config(&self) -> ConfigAutopausaTermica {
        travar(&self.config).clone()
    }

    /// Aplica as alterações, valida e grava no Catálogo.
    ///
    /// # Errors
    /// Limite inválido ou falha ao gravar (nada muda).
    pub fn alterar(
        &self,
        alteracao: impl FnOnce(&mut ConfigAutopausaTermica),
    ) -> Result<ConfigAutopausaTermica, ErroAgente> {
        let mut g = travar(&self.config);
        let mut nova = g.clone();
        alteracao(&mut nova);
        nova.validar().map_err(ErroAgente::Invalido)?;
        if nova != *g {
            if let Some(caminho) = &self.caminho {
                let conn = Connection::open(caminho)?;
                conn.busy_timeout(Duration::from_secs(30))?;
                configuracao::gravar_autopausa_termica(&conn, &nova)?;
            }
            g.clone_from(&nova);
        }
        Ok(nova)
    }

    /// Últimas temperaturas lidas `(cpu, gpu)`.
    #[must_use]
    pub fn temperaturas(&self) -> (Option<u32>, Option<u32>) {
        let e = travar(&self.estado);
        (e.cpu, e.gpu)
    }

    /// Médias `(cpu, gpu)` das leituras na janela, arredondadas (`None`: sem leituras).
    #[must_use]
    pub fn medias(&self) -> (Option<u32>, Option<u32>) {
        let e = travar(&self.estado);
        let arred = |j: &VecDeque<(u64, u32)>| {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            media(j).map(|m| m.round() as u32)
        };
        (arred(&e.janela_cpu), arred(&e.janela_gpu))
    }

    /// Alguma Chave está em Autopausa Térmica agora?
    #[must_use]
    pub fn pausando(&self) -> bool {
        Chave::TODAS
            .into_iter()
            .any(|c| self.chaves.estado(c).autopausa_termica())
    }

    fn avisar(&self, texto: &str) {
        let f = travar(&self.aviso).clone();
        if let Some(f) = f {
            f(texto);
        }
    }

    /// Lê os sensores se a última leitura tem mais de [`INTERVALO_LEITURA_MS`]; senão devolve o
    /// cache. `true` se leu agora.
    fn atualizar_leitura(&self, agora: u64) -> bool {
        {
            let e = travar(&self.estado);
            if e.ultima_leitura_ms
                .is_some_and(|t| agora.saturating_sub(t) < INTERVALO_LEITURA_MS)
            {
                return false;
            }
        }
        let sonda = Arc::clone(&travar(&self.sonda));
        let (cpu, gpu) = (sonda.cpu_c(), sonda.gpu_c());
        let janela_ms = u64::from(self.config().janela_media_s) * 1000;
        let mut e = travar(&self.estado);
        e.ultima_leitura_ms = Some(agora);
        e.cpu = cpu;
        e.gpu = gpu;
        // Leitura desconhecida não entra na janela (e nunca pausa).
        if let Some(c) = cpu {
            empurrar(&mut e.janela_cpu, agora, c, janela_ms);
        }
        if let Some(g) = gpu {
            empurrar(&mut e.janela_gpu, agora, g, janela_ms);
        }
        let mut avisos = Vec::new();
        if cpu.is_none() && !e.avisou_cpu {
            e.avisou_cpu = true;
            avisos.push("autopausa térmica: sem leitura da temperatura da CPU (hwmon)");
        }
        if gpu.is_none() && !e.avisou_gpu {
            e.avisou_gpu = true;
            avisos.push("autopausa térmica: sem leitura da temperatura da GPU (nvidia-smi)");
        }
        drop(e);
        for a in avisos {
            self.avisar(a);
        }
        true
    }

    /// Um passo da política: lê (no máximo a cada 20 s), pausa se quente, religa se estável frio.
    pub fn passo(&self) {
        let agora = self.agora_ms();
        let cfg = self.config();
        if !cfg.ativa {
            self.liberar_proprias();
            travar(&self.estado).frio_desde_ms = None;
            return;
        }
        self.atualizar_leitura(agora);
        let (cpu, gpu) = self.temperaturas();
        let janela_ms = u64::from(cfg.janela_media_s) * 1000;
        // Média da janela acima do limite (estritamente) e janela já preenchida.
        let (quente_cpu, quente_gpu) = {
            let mut guarda = travar(&self.estado);
            let e = &mut *guarda;
            // Janela encolhida pela config: descarta o que passou do novo tamanho.
            for j in [&mut e.janela_cpu, &mut e.janela_gpu] {
                while j
                    .front()
                    .is_some_and(|(t, _)| agora.saturating_sub(*t) > janela_ms)
                {
                    j.pop_front();
                }
            }
            let quente = |j: &VecDeque<(u64, u32)>, limite: u32| {
                if !janela_preenchida(j, agora, janela_ms) {
                    return None;
                }
                media(j).filter(|m| *m > f64::from(limite))
            };
            (
                quente(&e.janela_cpu, cfg.limite_cpu_c),
                quente(&e.janela_gpu, cfg.limite_gpu_c),
            )
        };
        if quente_cpu.is_some() || quente_gpu.is_some() {
            travar(&self.estado).frio_desde_ms = None;
            let mut partes = Vec::new();
            if let Some(t) = quente_cpu {
                partes.push(format!(
                    "CPU média {} {} °C",
                    rotulo_janela(cfg.janela_media_s),
                    t.round()
                ));
            }
            if let Some(t) = quente_gpu {
                partes.push(format!(
                    "GPU média {} {} °C",
                    rotulo_janela(cfg.janela_media_s),
                    t.round()
                ));
            }
            let motivo = format!("{PREFIXO_AUTOPAUSA_TERMICA}: {}", partes.join(", "));
            let mut alvos = vec![Chave::Ia, Chave::LeituraDeLivros];
            if cfg.incluir_varredura {
                alvos.push(Chave::Varredura);
            }
            for c in alvos {
                // Só pausa quem está rodando: pausa do usuário e outra Autopausa ficam como estão.
                if self.chaves.estado(c).rodando() {
                    let _ = self.chaves.definir_estado(
                        c,
                        EstadoChave::Autopausa {
                            motivo: motivo.clone(),
                        },
                    );
                }
            }
            return;
        }
        if !self.pausando() {
            travar(&self.estado).frio_desde_ms = None;
            return;
        }
        let frio = cpu.is_none_or(|t| t <= cfg.retomar_abaixo_c)
            && gpu.is_none_or(|t| t <= cfg.retomar_abaixo_c);
        let liberar = {
            let mut e = travar(&self.estado);
            if frio {
                let desde = *e.frio_desde_ms.get_or_insert(agora);
                agora.saturating_sub(desde) >= u64::from(cfg.estabilidade_s) * 1000
            } else {
                e.frio_desde_ms = None;
                false
            }
        };
        if liberar {
            self.liberar_proprias();
            travar(&self.estado).frio_desde_ms = None;
        }
    }

    /// Religa só as Chaves que esta regra pausou (se alguém mexeu nelas, o gesto dele vale).
    fn liberar_proprias(&self) {
        for c in Chave::TODAS {
            if self.chaves.estado(c).autopausa_termica() {
                let _ = self.chaves.definir_estado(c, EstadoChave::Rodando);
            }
        }
    }

    /// Sobe a thread do vigia: roda [`Self::passo`] a cada segundo e termina quando o último dono
    /// da regra a larga.
    pub fn iniciar_vigia(self: &Arc<Self>) {
        let fraca: Weak<Self> = Arc::downgrade(self);
        let _ = std::thread::Builder::new()
            .name("dag-termica".into())
            .spawn(move || {
                loop {
                    std::thread::sleep(Duration::from_secs(1));
                    let Some(t) = fraca.upgrade() else { return };
                    t.passo();
                }
            });
    }

    /// Descanso depois de um lote da IA: dorme `descanso_entre_lotes_ms` em fatias de 50 ms e para
    /// assim que `interromper()` for verdadeiro. 0 não espera nada.
    pub fn descansar(&self, interromper: &dyn Fn() -> bool) {
        descansar_com(
            self.config().descanso_entre_lotes_ms,
            interromper,
            &mut std::thread::sleep,
        );
    }
}

/// Núcleo do descanso, com o `dormir` injetável. Devolve `true` se esperou o tempo todo.
pub fn descansar_com(
    ms: u32,
    interromper: &dyn Fn() -> bool,
    dormir: &mut dyn FnMut(Duration),
) -> bool {
    let fatia = 50_u32;
    let mut resta = ms;
    while resta > 0 {
        if interromper() {
            return false;
        }
        let d = resta.min(fatia);
        dormir(Duration::from_millis(u64::from(d)));
        resta -= d;
    }
    true
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;

    struct Falsa {
        cpu: Mutex<Option<u32>>,
        gpu: Mutex<Option<u32>>,
    }

    impl SondaTermica for Falsa {
        fn cpu_c(&self) -> Option<u32> {
            *travar(&self.cpu)
        }
        fn gpu_c(&self) -> Option<u32> {
            *travar(&self.gpu)
        }
    }

    struct Cena {
        chaves: Arc<Chaves>,
        t: Arc<Termica>,
        sonda: Arc<Falsa>,
        agora: Arc<AtomicU64>,
    }

    impl Cena {
        fn nova(cpu: Option<u32>, gpu: Option<u32>) -> Self {
            let chaves = Chaves::em_memoria();
            let t = Termica::em_memoria(Arc::clone(&chaves));
            let sonda = Arc::new(Falsa {
                cpu: Mutex::new(cpu),
                gpu: Mutex::new(gpu),
            });
            t.usar_sonda(sonda.clone());
            t.usar_aviso(None);
            let agora = Arc::new(AtomicU64::new(1_000_000));
            let a = Arc::clone(&agora);
            t.usar_relogio(Arc::new(move || a.load(Ordering::SeqCst)));
            Self {
                chaves,
                t,
                sonda,
                agora,
            }
        }

        fn temp(&self, cpu: Option<u32>, gpu: Option<u32>) {
            *travar(&self.sonda.cpu) = cpu;
            *travar(&self.sonda.gpu) = gpu;
        }

        /// Avança `s` segundos, passando a política a cada 5 s.
        fn avancar(&self, s: u64) {
            for _ in 0..(s / 5) {
                self.agora.fetch_add(5000, Ordering::SeqCst);
                self.t.passo();
            }
        }
    }

    #[test]
    fn media_sustentada_acima_do_limite_pausa_com_motivo_termico() {
        let c = Cena::nova(Some(86), Some(50));
        // Janela ainda vazia: nada de pausar com uma leitura só.
        c.t.passo();
        assert!(c.chaves.estado(Chave::Ia).rodando());
        c.avancar(90);
        assert!(!c.t.pausando(), "janela de 2 min ainda não preenchida");
        c.avancar(30);
        for ch in Chave::TODAS {
            let e = c.chaves.estado(ch);
            assert!(e.autopausa_termica(), "{ch:?}: {e:?}");
        }
        assert_eq!(
            c.chaves.estado(Chave::Ia).motivo(),
            Some("autopausa térmica: CPU média 2 min 86 °C")
        );
        assert!(c.t.pausando());
        assert_eq!(c.t.medias(), (Some(86), Some(50)));
    }

    #[test]
    fn exatamente_no_limite_nao_pausa_e_acima_pausa() {
        let c = Cena::nova(Some(85), Some(85));
        c.avancar(300);
        assert!(!c.t.pausando(), "85 não é acima de 85");
        assert_eq!(c.t.medias(), (Some(85), Some(85)));
        // Média 85,5 (alternando 85 e 86) passa do limite.
        let c = Cena::nova(Some(85), None);
        for i in 0..20 {
            c.temp(Some(if i % 2 == 0 { 85 } else { 86 }), None);
            c.avancar(20);
        }
        assert!(c.t.pausando());
    }

    #[test]
    fn media_abaixo_do_limite_nao_pausa_mesmo_com_picos() {
        let c = Cena::nova(Some(70), Some(60));
        c.avancar(200);
        // Um pico isolado de 95 °C numa janela de 70 °C: média ~71, não pausa.
        c.temp(Some(95), Some(60));
        c.avancar(20);
        c.temp(Some(70), Some(60));
        c.avancar(200);
        assert!(!c.t.pausando());
        // Pico de 3 leituras (60 s) em 70 °C: média de ~80, abaixo do limite.
        c.temp(Some(95), None);
        c.avancar(60);
        assert!(!c.t.pausando());
    }

    #[test]
    fn gpu_pausa_independente_da_cpu_e_varredura_pode_ficar_de_fora() {
        let c = Cena::nova(Some(50), Some(90));
        c.t.alterar(|x| x.incluir_varredura = false).unwrap();
        c.avancar(130);
        assert!(c.chaves.estado(Chave::Ia).autopausa_termica());
        assert!(c.chaves.estado(Chave::LeituraDeLivros).autopausa_termica());
        assert!(c.chaves.estado(Chave::Varredura).rodando());
        assert_eq!(
            c.chaves.estado(Chave::Ia).motivo(),
            Some("autopausa térmica: GPU média 2 min 90 °C")
        );
    }

    #[test]
    fn janela_configuravel_e_motivo_acompanha() {
        let c = Cena::nova(Some(90), None);
        c.t.alterar(|x| x.janela_media_s = 60).unwrap();
        c.avancar(70);
        assert_eq!(
            c.chaves.estado(Chave::Ia).motivo(),
            Some("autopausa térmica: CPU média 1 min 90 °C")
        );
        assert_eq!(rotulo_janela(90), "1 min 30 s");
        assert_eq!(rotulo_janela(30), "30 s");
    }

    #[test]
    fn leitura_desconhecida_nao_entra_na_janela() {
        let c = Cena::nova(Some(90), None);
        c.avancar(60);
        c.temp(None, None);
        c.avancar(100);
        // Sem novas leituras a janela envelhece, mas None nunca pausa por si.
        assert_eq!(c.t.medias().1, None);
        assert_eq!(c.t.temperaturas(), (None, None));
    }

    #[test]
    fn histerese_e_janela_de_estabilidade() {
        let c = Cena::nova(Some(90), None);
        c.avancar(130);
        assert!(c.t.pausando());
        // Esfriou, mas ainda acima de 70: segue pausada.
        c.temp(Some(75), None);
        c.avancar(300);
        assert!(c.t.pausando());
        // Abaixo de 70 por menos que a janela (120 s): segue pausada.
        c.temp(Some(65), None);
        c.avancar(100);
        assert!(c.t.pausando());
        // Esquentou um pouco no meio da janela: a contagem zera.
        c.temp(Some(72), None);
        c.avancar(30);
        c.temp(Some(65), None);
        c.avancar(100);
        assert!(c.t.pausando());
        c.avancar(30);
        assert!(!c.t.pausando());
        assert!(c.chaves.estado(Chave::Ia).rodando());
        assert!(c.chaves.estado(Chave::Varredura).rodando());
    }

    #[test]
    fn leitura_desconhecida_nunca_pausa() {
        let c = Cena::nova(None, None);
        c.avancar(60);
        assert!(!c.t.pausando());
        assert!(c.chaves.estado(Chave::Ia).rodando());
        assert_eq!(c.t.temperaturas(), (None, None));
    }

    #[test]
    fn nunca_religa_pausa_do_usuario_nem_a_dos_tokens() {
        let c = Cena::nova(Some(90), None);
        c.chaves.definir(Chave::Ia, false).unwrap(); // usuário
        c.chaves
            .definir_estado(
                Chave::LeituraDeLivros,
                EstadoChave::Autopausa {
                    motivo: "IA lenta".into(),
                },
            )
            .unwrap();
        c.avancar(130);
        assert_eq!(c.chaves.estado(Chave::Ia), EstadoChave::PausadaPeloUsuario);
        assert!(!c.chaves.estado(Chave::LeituraDeLivros).autopausa_termica());
        assert!(c.chaves.estado(Chave::Varredura).autopausa_termica());
        c.temp(Some(40), None);
        c.avancar(300);
        assert!(c.chaves.estado(Chave::Varredura).rodando());
        assert_eq!(c.chaves.estado(Chave::Ia), EstadoChave::PausadaPeloUsuario);
        assert_eq!(
            c.chaves.estado(Chave::LeituraDeLivros),
            EstadoChave::Autopausa {
                motivo: "IA lenta".into()
            }
        );
    }

    #[test]
    fn usuario_que_religa_durante_a_pausa_termica_vale() {
        let c = Cena::nova(Some(90), None);
        c.avancar(130);
        c.chaves.definir(Chave::Ia, true).unwrap();
        assert!(c.chaves.estado(Chave::Ia).rodando());
        // Segue quente: a política pausa de novo (proteção do hardware), mas só por estar quente.
        c.avancar(5);
        assert!(c.chaves.estado(Chave::Ia).autopausa_termica());
    }

    #[test]
    fn desligar_a_regra_libera_so_as_proprias() {
        let c = Cena::nova(Some(90), None);
        c.avancar(130);
        assert!(c.t.pausando());
        c.t.alterar(|x| x.ativa = false).unwrap();
        c.t.passo();
        assert!(!c.t.pausando());
        assert!(c.chaves.estado(Chave::Ia).rodando());
    }

    #[test]
    fn leitura_respeita_o_intervalo() {
        let c = Cena::nova(Some(50), None);
        c.t.passo();
        c.temp(Some(95), None);
        c.agora.fetch_add(5000, Ordering::SeqCst);
        c.t.passo(); // cache: ainda 50, nada novo na janela
        assert_eq!(c.t.temperaturas().0, Some(50));
        assert_eq!(c.t.medias().0, Some(50));
        c.agora.fetch_add(20_000, Ordering::SeqCst);
        c.t.passo();
        assert_eq!(c.t.temperaturas().0, Some(95));
        assert_eq!(c.t.medias().0, Some(73)); // (50 + 95) / 2 = 72,5
    }

    #[test]
    fn descanso_zero_nao_dorme_e_interrompe() {
        let mut dormiu = 0;
        assert!(descansar_com(0, &|| false, &mut |_| dormiu += 1));
        assert_eq!(dormiu, 0);
        let mut total = Duration::ZERO;
        assert!(descansar_com(2000, &|| false, &mut |d| total += d));
        assert_eq!(total, Duration::from_millis(2000));
        let n = std::cell::Cell::new(0);
        assert!(!descansar_com(2000, &|| n.get() > 0, &mut |_| n.set(n.get() + 1)));
        assert_eq!(n.get(), 1);
    }

    #[test]
    fn nvidia_smi_pega_a_maior() {
        assert_eq!(interpretar_temperatura_nvidia("61\n72\n"), Some(72));
        assert_eq!(interpretar_temperatura_nvidia("N/A\n"), None);
        assert_eq!(interpretar_temperatura_nvidia(""), None);
        assert_eq!(interpretar_temperatura_nvidia("41.21\n"), Some(41));
        assert_eq!(interpretar_temperatura_nvidia("41.5\n80.49\n"), Some(80));
    }

    fn escrever(dir: &Path, rel: &str, conteudo: &str) {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, conteudo).unwrap();
    }

    fn tmp(nome: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("dag-termica-{nome}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn hwmon_prefere_k10temp_tctl() {
        let d = tmp("k10");
        let (h, t) = (d.join("hwmon"), d.join("thermal"));
        escrever(&h, "hwmon0/name", "nvme\n");
        escrever(&h, "hwmon0/temp1_input", "30000\n");
        escrever(&h, "hwmon1/name", "k10temp\n");
        escrever(&h, "hwmon1/temp1_label", "Tctl\n");
        escrever(&h, "hwmon1/temp1_input", "84250\n");
        escrever(&h, "hwmon1/temp3_label", "Tccd1\n");
        escrever(&h, "hwmon1/temp3_input", "60000\n");
        escrever(&h, "hwmon2/name", "coretemp\n");
        escrever(&h, "hwmon2/temp1_label", "Package id 0\n");
        escrever(&h, "hwmon2/temp1_input", "50000\n");
        escrever(&t, "thermal_zone0/type", "acpitz\n");
        escrever(&t, "thermal_zone0/temp", "40000\n");
        assert_eq!(ler_cpu(&h, &t), Some(84));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn hwmon_cai_para_coretemp_e_depois_thermal_zone() {
        let d = tmp("core");
        let (h, t) = (d.join("hwmon"), d.join("thermal"));
        escrever(&h, "hwmon0/name", "coretemp\n");
        escrever(&h, "hwmon0/temp1_label", "Core 0\n");
        escrever(&h, "hwmon0/temp1_input", "40000\n");
        escrever(&h, "hwmon0/temp2_label", "Package id 0\n");
        escrever(&h, "hwmon0/temp2_input", "67000\n");
        assert_eq!(ler_cpu(&h, &t), Some(67));
        std::fs::remove_dir_all(&h).unwrap();
        escrever(&t, "thermal_zone0/type", "x86_pkg_temp\n");
        escrever(&t, "thermal_zone0/temp", "55000\n");
        escrever(&t, "thermal_zone1/type", "acpitz\n");
        escrever(&t, "thermal_zone1/temp", "61500\n");
        escrever(&t, "thermal_zone2/type", "iwlwifi\n");
        escrever(&t, "thermal_zone2/temp", "99000\n");
        assert_eq!(ler_cpu(&h, &t), Some(62));
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn sem_sensor_devolve_none() {
        let d = tmp("vazio");
        assert_eq!(ler_cpu(&d.join("a"), &d.join("b")), None);
        let (h, _) = (d.join("hwmon"), 0);
        escrever(&h, "hwmon0/name", "k10temp\n");
        escrever(&h, "hwmon0/temp1_input", "lixo\n");
        assert_eq!(ler_cpu(&h, &d.join("b")), None);
        let _ = std::fs::remove_dir_all(d);
    }
}
