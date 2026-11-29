//! Sessão de Curadoria no agente: continua depois de pausa, interrupção e reinício; só a fila
//! vazia e o cancelamento explícito a fecham.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use dag_agent::{Agente, ExtratorLivro, SaidaExtracao};
use dag_biblio::{
    Campo, EstadoLeitura, Evidencia, FormatoLivro, OrigemEvidencia, ResultadoExtracao,
    ValorSugerido,
};
use dag_core::biblioteca::{DesfechoSessao, MotivoPausaSessao};
use dag_core::{
    Autor, Comando, ConfigBiblioteca, DadosBiblioteca, DispositivoDescoberto, ModoVarredura,
    MotivoFila, Resposta, ResumoProcessamento, SessaoCuradoria, TipoDispositivo, VolumeDescoberto,
};
use tempfile::TempDir;

fn volume(raiz: &Path) -> VolumeDescoberto {
    let dev = fs::metadata(raiz).unwrap().dev();
    VolumeDescoberto {
        platform_id: format!("SSD-{dev}"),
        st_dev: dev,
        rotulo: Some("SSD".into()),
        fs_type: "teste".into(),
        capacidade_bytes: Some(1_000_000),
        livre_bytes: Some(400_000),
        pontos_de_montagem: vec![raiz.as_os_str().as_bytes().to_vec()],
        pseudo: false,
        classe: dag_core::ClasseVolume::Fisico,
        sistema: false,
        dispositivo: Some(DispositivoDescoberto {
            identificador: "disco-ssd".into(),
            modelo: None,
            tipo: TipoDispositivo::Ssd,
            removivel: false,
        }),
    }
}

struct Extrator;

impl ExtratorLivro for Extrator {
    fn nome(&self) -> String {
        "falso".into()
    }

    fn extrair(
        &self,
        caminho: &Path,
        formato: FormatoLivro,
        _cfg: &ConfigBiblioteca,
    ) -> Result<SaidaExtracao, String> {
        let nome = caminho.file_stem().unwrap().to_string_lossy().into_owned();
        let ev = Evidencia {
            origem: OrigemEvidencia::MetadadoInterno,
            pagina: None,
            trecho: Some(nome.clone()),
            detalhe: None,
            confianca: 0.8,
        };
        Ok(SaidaExtracao {
            resultado: ResultadoExtracao {
                formato,
                estado: EstadoLeitura::Lido,
                metadados: vec![ValorSugerido {
                    campo: Campo::Titulo,
                    valor: Some(format!("Título de {nome}")),
                    lista: Vec::new(),
                    confianca: 0.8,
                    evidencias: vec![ev],
                }],
                isbns: Vec::new(),
                sumario: Vec::new(),
                paginas: Vec::new(),
                total_paginas: Some(10),
                ficha_catalografica: None,
                capa: None,
                capa_mime: None,
                paginas_ocr: Vec::new(),
                avisos: Vec::new(),
            },
            paginas_ocr: 0,
            capa: None,
            avisos: Vec::new(),
        })
    }
}

struct Ambiente {
    _tmp: TempDir,
    raiz: PathBuf,
    downloads: PathBuf,
    catalogo: PathBuf,
    relogio: Arc<AtomicI64>,
}

impl Ambiente {
    fn novo(livros: u8) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let raiz = fs::canonicalize(tmp.path()).unwrap().join("acervo");
        let downloads = raiz.join("Downloads");
        fs::create_dir_all(&downloads).unwrap();
        for i in 0..livros {
            let corpo: Vec<u8> = (0..20_000_usize)
                .map(|k| i.wrapping_mul(37).wrapping_add((k % 251) as u8))
                .collect();
            fs::write(downloads.join(format!("livro{i}.pdf")), corpo).unwrap();
        }
        let catalogo = tmp.path().join("dados/catalogo.sqlite");
        let e = Self {
            _tmp: tmp,
            raiz,
            downloads,
            catalogo,
            relogio: Arc::new(AtomicI64::new(1_700_000_000)),
        };
        let mut a = e.agente();
        a.executar(Comando::IniciarScan {
            modo: ModoVarredura::FullScan,
            raizes: vec![e.raiz.to_str().unwrap().to_string()],
            sem_hash: false,
            elevar: false,
            releitura_total: false,
            threads_por_disco: None,
            max_discos: None,
        });
        a.executar(Comando::BibliotecaEnfileirar {
            raizes: vec![e.downloads.to_str().unwrap().into()],
            motivo: Some(MotivoFila::Novo),
        });
        e
    }

    /// Um agente novo sobre o mesmo Catálogo (simula o reinício do processo).
    fn agente(&self) -> Agente {
        let r = Arc::clone(&self.relogio);
        Agente::abrir(&self.catalogo)
            .unwrap()
            .silencioso()
            .com_autor(Autor::Gui)
            .com_volumes_fixos(vec![volume(&self.raiz)])
            .com_extrator_livro(Arc::new(Extrator))
            .com_relogio_biblioteca(move || r.load(Ordering::SeqCst))
    }

    fn avancar(&self, s: i64) {
        self.relogio.fetch_add(s, Ordering::SeqCst);
    }
}

fn processar(a: &mut Agente, limite: Option<u32>) -> ResumoProcessamento {
    match a.executar(Comando::BibliotecaProcessar { limite, ia: false }) {
        Resposta::Biblioteca {
            dados: DadosBiblioteca::Processada { resumo },
        } => resumo,
        o => panic!("{o:?}"),
    }
}

fn sessao(a: &mut Agente) -> Option<SessaoCuradoria> {
    match a.executar(Comando::BibliotecaSessao { horas: Some(24) }) {
        Resposta::Biblioteca {
            dados: DadosBiblioteca::Sessao { sessao },
        } => sessao,
        o => panic!("{o:?}"),
    }
}

#[test]
fn fila_vazia_fecha_a_sessao_com_os_contadores_e_a_hora() {
    let e = Ambiente::novo(3);
    let mut a = e.agente();
    assert!(sessao(&mut a).is_none());
    let r = processar(&mut a, None);
    assert_eq!((r.processados, r.pendentes_restantes), (3, 0));
    let s = sessao(&mut a).unwrap();
    assert!(!s.aberta());
    assert_eq!(s.desfecho, Some(DesfechoSessao::FilaVazia));
    assert_eq!(s.fila_inicial, 3);
    assert_eq!(s.contadores.concluidos, 3);
    assert_eq!(s.contadores.bytes_lidos, 60_000);
    assert_eq!(s.horas.len(), 1);
    assert_eq!(s.horas[0].contadores.concluidos, 3);
    assert_eq!(s.horas[0].hora, 1_700_000_000 - 1_700_000_000 % 3600);
    assert_eq!(s.fila.concluidos, 3);
}

#[test]
fn processamento_que_para_com_fila_deixa_a_sessao_aberta_e_a_proxima_continua() {
    let e = Ambiente::novo(4);
    let mut a = e.agente();
    let r = processar(&mut a, Some(1));
    assert_eq!(r.processados, 1);
    let s1 = sessao(&mut a).unwrap();
    assert!(s1.aberta(), "sobrou fila: a sessão não fecha");
    assert_eq!(s1.contadores.concluidos, 1);
    assert_eq!(
        s1.pausa_atual().map(|p| p.motivo),
        Some(MotivoPausaSessao::Interrompida)
    );
    // Reinício do agente: outro processo sobre o mesmo Catálogo.
    drop(a);
    e.avancar(7200);
    let mut a2 = e.agente();
    a2.sessao_marcar_reinicio();
    let s = sessao(&mut a2).unwrap();
    assert_eq!(
        s.pausa_atual().map(|p| p.motivo),
        Some(MotivoPausaSessao::ReinicioAgente)
    );
    let r = processar(&mut a2, None);
    assert_eq!(r.processados, 3);
    let s2 = sessao(&mut a2).unwrap();
    assert_eq!(s2.id, s1.id, "continua a mesma sessão");
    assert_eq!(s2.desfecho, Some(DesfechoSessao::FilaVazia));
    assert_eq!(s2.contadores.concluidos, 4);
    assert_eq!(s2.fila_inicial, 4);
    assert!(s2.pausas.iter().all(|p| p.fim.is_some()));
    // Duas horas diferentes no ritmo.
    assert_eq!(s2.horas.len(), 2);
}

#[test]
fn troca_de_binario_pausa_e_nao_fecha() {
    let e = Ambiente::novo(3);
    let mut a = e.agente();
    // O servidor encerra o trabalho com `encerrar()` (troca de binário ou reinício).
    a.controle().encerrar();
    let r = processar(&mut a, None);
    assert!(r.interrompido);
    let s = sessao(&mut a).unwrap();
    assert!(s.aberta());
    let id = s.id;
    assert_eq!(
        s.pausa_atual().map(|p| p.motivo),
        Some(MotivoPausaSessao::ReinicioAgente)
    );
    // O binário novo retoma e termina.
    drop(a);
    let mut b = e.agente();
    let r = processar(&mut b, None);
    assert_eq!(r.processados, 3);
    let s = sessao(&mut b).unwrap();
    assert_eq!(s.id, id);
    assert_eq!(s.desfecho, Some(DesfechoSessao::FilaVazia));
}

#[test]
fn cancelamento_explicito_fecha_a_sessao() {
    let e = Ambiente::novo(3);
    let mut a = e.agente();
    a.controle().cancelar();
    let r = processar(&mut a, None);
    assert!(r.interrompido);
    let s = sessao(&mut a).unwrap();
    assert!(!s.aberta());
    assert_eq!(s.desfecho, Some(DesfechoSessao::Cancelada));
    // Sobrou fila: um novo processamento abre outra sessão.
    drop(a);
    let mut b = e.agente();
    let r = processar(&mut b, Some(1));
    assert_eq!(r.processados, 1);
    let nova = sessao(&mut b).unwrap();
    assert!(nova.aberta() && nova.id != s.id);
}

#[test]
fn pausa_manual_fica_registrada_e_nao_fecha() {
    let e = Ambiente::novo(2);
    let mut a = e.agente();
    let controle = a.controle();
    controle.pausar();
    let c2 = controle.clone();
    let t = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(400));
        c2.continuar();
    });
    let r = processar(&mut a, None);
    t.join().unwrap();
    assert_eq!(r.processados, 2);
    let s = sessao(&mut a).unwrap();
    assert_eq!(s.desfecho, Some(DesfechoSessao::FilaVazia));
    assert!(
        s.pausas
            .iter()
            .any(|p| p.motivo == MotivoPausaSessao::Manual && p.fim.is_some()),
        "{:?}",
        s.pausas
    );
}
