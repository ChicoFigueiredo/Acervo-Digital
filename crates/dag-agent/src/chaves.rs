//! As três Chaves do agente (Varredura, Leitura de Livros, IA), compartilhadas entre o caminho de
//! controle (resposta imediata, ADR 0009), os trabalhos e a Abertura.
//!
//! O estado vive na memória (lido do Catálogo ao abrir) e cada mudança é gravada na hora, por uma
//! conexão curta e própria (uma única linha em `configuracoes`): o escritor do trabalho em curso
//! pode estar ocupado por horas e a Chave não espera por ele. Os trabalhos consultam as Chaves nos
//! mesmos pontos em que já olham a pausa.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

use dag_core::{Chave, EstadoChave, StatusChave};
use dag_store::configuracao;
use rusqlite::Connection;

use crate::erro::ErroAgente;

type Ouvinte = Arc<dyn Fn(StatusChave) + Send + Sync>;

/// Estado compartilhado das Chaves.
pub struct Chaves {
    estados: Mutex<Vec<StatusChave>>,
    mudou: Condvar,
    /// Espelho de "Varredura pausada" para a `ControleScan` do scanner.
    varredura_pausada: Arc<AtomicBool>,
    /// Catálogo onde persistir (`None`: só memória).
    caminho: Option<PathBuf>,
    ouvinte: Mutex<Option<Ouvinte>>,
}

impl std::fmt::Debug for Chaves {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Chaves")
            .field("estados", &*travar(&self.estados))
            .finish_non_exhaustive()
    }
}

fn travar<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Chaves {
    /// Todas rodando, sem persistência.
    #[must_use]
    pub fn em_memoria() -> Arc<Self> {
        Self::criar(Vec::new(), None)
    }

    /// Lê o estado gravado em `conn` (o Catálogo em `caminho`); mudanças futuras são gravadas lá.
    pub(crate) fn carregar(conn: &Connection, caminho: PathBuf) -> Arc<Self> {
        let lidas = configuracao::ler_chaves(conn).unwrap_or_default();
        Self::criar(lidas, Some(caminho))
    }

    fn criar(lidas: Vec<StatusChave>, caminho: Option<PathBuf>) -> Arc<Self> {
        let estados: Vec<StatusChave> = Chave::TODAS
            .into_iter()
            .map(|chave| StatusChave {
                chave,
                estado: lidas
                    .iter()
                    .find(|s| s.chave == chave)
                    .map_or(EstadoChave::Rodando, |s| s.estado.clone()),
            })
            .collect();
        let varredura_pausada = estados
            .iter()
            .any(|s| s.chave == Chave::Varredura && !s.estado.rodando());
        Arc::new(Self {
            estados: Mutex::new(estados),
            mudou: Condvar::new(),
            varredura_pausada: Arc::new(AtomicBool::new(varredura_pausada)),
            caminho,
            ouvinte: Mutex::new(None),
        })
    }

    /// Quem é avisado a cada mudança de estado (o registro de eventos do servidor).
    pub fn ao_mudar(&self, f: impl Fn(StatusChave) + Send + Sync + 'static) {
        *travar(&self.ouvinte) = Some(Arc::new(f));
    }

    /// Estado de todas as Chaves, na ordem de [`Chave::TODAS`].
    #[must_use]
    pub fn todas(&self) -> Vec<StatusChave> {
        travar(&self.estados).clone()
    }

    #[must_use]
    pub fn estado(&self, chave: Chave) -> EstadoChave {
        travar(&self.estados)
            .iter()
            .find(|s| s.chave == chave)
            .map_or(EstadoChave::Rodando, |s| s.estado.clone())
    }

    /// A Chave está desligada (pausada pelo usuário, em Autopausa ou com erro)?
    #[must_use]
    pub fn pausada(&self, chave: Chave) -> bool {
        !self.estado(chave).rodando()
    }

    /// Alça para a `ControleScan`: `true` enquanto a Chave Varredura está desligada.
    #[must_use]
    pub fn porteira_varredura(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.varredura_pausada)
    }

    /// Liga (`ligada`) ou pausa pelo usuário. Devolve o estado de todas as Chaves.
    ///
    /// # Errors
    /// Falha ao gravar no Catálogo (o estado em memória não muda).
    pub fn definir(&self, chave: Chave, ligada: bool) -> Result<Vec<StatusChave>, ErroAgente> {
        let novo = if ligada {
            EstadoChave::Rodando
        } else {
            EstadoChave::PausadaPeloUsuario
        };
        self.definir_estado(chave, novo)
    }

    /// Grava um estado qualquer (Autopausa e erro entram por aqui nos incrementos seguintes).
    ///
    /// # Errors
    /// Falha ao gravar no Catálogo (o estado em memória não muda).
    pub fn definir_estado(
        &self,
        chave: Chave,
        estado: EstadoChave,
    ) -> Result<Vec<StatusChave>, ErroAgente> {
        let mut g = travar(&self.estados);
        let Some(pos) = g.iter().position(|s| s.chave == chave) else {
            return Ok(g.clone());
        };
        if g[pos].estado == estado {
            return Ok(g.clone());
        }
        let mut proximo = g.clone();
        proximo[pos].estado = estado;
        self.gravar(&proximo)?;
        *g = proximo;
        if chave == Chave::Varredura {
            self.varredura_pausada
                .store(!g[pos].estado.rodando(), Ordering::SeqCst);
        }
        let mudada = g[pos].clone();
        let todas = g.clone();
        drop(g);
        self.mudou.notify_all();
        let ouvinte = travar(&self.ouvinte).clone();
        if let Some(o) = ouvinte {
            o(mudada);
        }
        Ok(todas)
    }

    fn gravar(&self, estados: &[StatusChave]) -> Result<(), ErroAgente> {
        let Some(caminho) = &self.caminho else {
            return Ok(());
        };
        let conn = Connection::open(caminho)?;
        conn.busy_timeout(Duration::from_secs(30))?;
        configuracao::gravar_chaves(&conn, estados)?;
        Ok(())
    }

    /// Espera (até `ate`) a Chave voltar a rodar, ou `parar()` ser verdadeiro. Devolve `true` se a
    /// Chave está rodando.
    pub fn esperar_rodando(
        &self,
        chave: Chave,
        parar: &dyn Fn() -> bool,
        ate: Option<Duration>,
    ) -> bool {
        let inicio = std::time::Instant::now();
        let mut g = travar(&self.estados);
        loop {
            if g.iter().any(|s| s.chave == chave && s.estado.rodando()) {
                return true;
            }
            if parar() || ate.is_some_and(|t| inicio.elapsed() >= t) {
                return false;
            }
            g = self
                .mudou
                .wait_timeout(g, Duration::from_millis(100))
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn definir_muda_notifica_e_espelha_a_porteira() {
        let c = Chaves::em_memoria();
        let vistos = Arc::new(Mutex::new(Vec::new()));
        let v = Arc::clone(&vistos);
        c.ao_mudar(move |s| v.lock().unwrap().push(s));
        assert!(!c.pausada(Chave::Varredura));
        c.definir(Chave::Varredura, false).unwrap();
        assert!(c.pausada(Chave::Varredura));
        assert!(c.porteira_varredura().load(Ordering::SeqCst));
        // Repetir o mesmo estado não notifica.
        c.definir(Chave::Varredura, false).unwrap();
        c.definir(Chave::Varredura, true).unwrap();
        assert!(!c.porteira_varredura().load(Ordering::SeqCst));
        assert_eq!(vistos.lock().unwrap().len(), 2);
    }

    #[test]
    fn esperar_rodando_acorda_ao_ligar() {
        let c = Chaves::em_memoria();
        c.definir(Chave::Ia, false).unwrap();
        let c2 = Arc::clone(&c);
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            c2.definir(Chave::Ia, true).unwrap();
        });
        assert!(c.esperar_rodando(Chave::Ia, &|| false, Some(Duration::from_secs(10))));
        t.join().unwrap();
        c.definir(Chave::Ia, false).unwrap();
        assert!(!c.esperar_rodando(Chave::Ia, &|| true, None));
    }
}
