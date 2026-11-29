//! Parâmetros vivos (ADR 0009): `BibliotecaConfigObter`/`Definir` e `ParametroDefinir` respondem na
//! hora, fora da fila, com um trabalho longo em curso; o processamento relê paralelismo e lote a
//! cada item; os valores persistem entre aberturas.
#![allow(clippy::unwrap_used)]

use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use dag_agent::{Agente, Cliente, ConfigServidor, ExtratorLivro, SaidaExtracao, Servidor};
use dag_biblio::{
    Campo, EstadoLeitura, Evidencia, FormatoLivro, OrigemEvidencia, ResultadoExtracao,
    ValorSugerido,
};
use dag_core::{
    Autor, Chave, Comando, ConfigBiblioteca, DadosBiblioteca, DispositivoDescoberto, ModoVarredura,
    MotivoFila, Pedido, Resposta, TipoDispositivo, TipoJob, VolumeDescoberto,
};
use serde_json::json;

fn volume_de(p: &Path) -> VolumeDescoberto {
    let dev = fs::metadata(p).unwrap().dev();
    VolumeDescoberto {
        platform_id: format!("SSD-{dev}"),
        st_dev: dev,
        rotulo: Some("SSD".into()),
        fs_type: "teste".into(),
        capacidade_bytes: Some(1_000_000),
        livre_bytes: Some(400_000),
        pontos_de_montagem: vec![p.as_os_str().as_bytes().to_vec()],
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

fn corpo(semente: u8, n: usize) -> Vec<u8> {
    (0..n)
        .map(|i| semente.wrapping_add((i % 251) as u8))
        .collect()
}

struct Cenario {
    _tmp: tempfile::TempDir,
    raiz: PathBuf,
    downloads: PathBuf,
    catalogo: PathBuf,
    socket: PathBuf,
}

fn cenario(livros: u8) -> Cenario {
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let raiz = base.join("acervo");
    let downloads = raiz.join("Downloads");
    fs::create_dir_all(&downloads).unwrap();
    for i in 0..livros {
        fs::write(
            downloads.join(format!("livro{i}.pdf")),
            corpo(100 + i, 30_000 + usize::from(i) * 100),
        )
        .unwrap();
    }
    Cenario {
        catalogo: base.join("dados/catalogo.sqlite"),
        socket: base.join("run/dag/agente.sock"),
        raiz,
        downloads,
        _tmp: tmp,
    }
}

fn scan(c: &Cenario) -> Comando {
    Comando::IniciarScan {
        modo: ModoVarredura::FullScan,
        raizes: vec![c.raiz.to_str().unwrap().into()],
        sem_hash: true,
        elevar: false,
        releitura_total: false,
        threads_por_disco: None,
        max_discos: None,
    }
}

fn config_servidor(c: &Cenario) -> ConfigServidor {
    let mut cfg = ConfigServidor::novo(&c.catalogo, &c.socket);
    cfg.monitor = false;
    cfg.volumes_fixos = Some(vec![volume_de(&c.raiz)]);
    cfg
}

fn enviar(socket: &Path, comando: Comando) -> Resposta {
    Cliente::conectar(socket)
        .unwrap()
        .enviar(
            Pedido {
                autor: Autor::Gui,
                comando,
            },
            &mut |_| {},
        )
        .unwrap()
}

fn esperar(descricao: &str, mut pronto: impl FnMut() -> bool) {
    let fim = Instant::now() + Duration::from_secs(60);
    while !pronto() {
        assert!(Instant::now() < fim, "tempo esgotado: {descricao}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn parametros(r: Resposta) -> Vec<dag_core::ParametroVivo> {
    match r {
        Resposta::Parametros { parametros } => parametros,
        outra => panic!("esperava Parametros, veio {outra:?}"),
    }
}

fn valor(l: &[dag_core::ParametroVivo], nome: &str) -> u32 {
    l.iter().find(|p| p.nome == nome).unwrap().valor
}

fn config(r: Resposta) -> ConfigBiblioteca {
    match r {
        Resposta::Biblioteca {
            dados: DadosBiblioteca::Config { config },
        } => config,
        outra => panic!("esperava Config, veio {outra:?}"),
    }
}

fn sem_abertura(socket: &Path) {
    esperar("abertura terminar", || {
        match enviar(socket, Comando::ListarJobs) {
            Resposta::Jobs { jobs } => !jobs.iter().any(|j| j.tipo == TipoJob::Abertura),
            outra => panic!("{outra:?}"),
        }
    });
}

#[test]
fn config_e_parametros_respondem_com_trabalho_em_curso_e_persistem() {
    let c = cenario(0);
    let srv = Servidor::iniciar(config_servidor(&c)).unwrap();
    sem_abertura(&c.socket);
    // Um trabalho longo ocupando o worker: o scan espera na Chave Varredura pausada.
    enviar(
        &c.socket,
        Comando::ChaveDefinir {
            chave: Chave::Varredura,
            ligada: false,
        },
    );
    let terminou = Arc::new(AtomicBool::new(false));
    let t = {
        let (socket, cmd, fim) = (c.socket.clone(), scan(&c), Arc::clone(&terminou));
        std::thread::spawn(move || {
            let r = enviar(&socket, cmd);
            fim.store(true, Ordering::SeqCst);
            r
        })
    };
    esperar("scan cadastrado", || {
        matches!(enviar(&c.socket, Comando::ListarJobs),
            Resposta::Jobs { jobs } if jobs.iter().any(|j| j.tipo == TipoJob::FullScan))
    });
    std::thread::sleep(Duration::from_millis(300));
    assert!(!terminou.load(Ordering::SeqCst), "o scan devia esperar");

    // Tudo responde na hora, sem esperar atrás do trabalho em curso.
    let ini = Instant::now();
    let cfg = config(enviar(
        &c.socket,
        Comando::BibliotecaConfigDefinir {
            alteracoes: json!({
                "max_discos_extracao": 3,
                "extracoes_por_dispositivo": 4,
                "ocr": {"paralelo": 5},
                "ia": {"lote": 6},
            }),
        },
    ));
    assert_eq!(
        (cfg.max_discos_extracao, cfg.extracoes_por_dispositivo),
        (3, 4)
    );
    assert_eq!((cfg.ocr.paralelo, cfg.ia.lote), (5, 6));
    let obtida = config(enviar(&c.socket, Comando::BibliotecaConfigObter));
    assert_eq!(obtida.max_discos_extracao, 3);
    for (nome, v) in [("scan.concorrencia", 9), ("hash.max_discos", 2)] {
        parametros(enviar(
            &c.socket,
            Comando::ParametroDefinir {
                nome: nome.into(),
                valor: v,
            },
        ));
    }
    let r = enviar(
        &c.socket,
        Comando::ConfigHash {
            threads_por_disco: Some(2),
            max_discos: None,
        },
    );
    assert!(
        matches!(
            r,
            Resposta::ConfigHash {
                threads_por_disco: 2,
                max_discos: 2
            }
        ),
        "{r:?}"
    );
    let l = parametros(enviar(&c.socket, Comando::ParametrosObter));
    assert_eq!(l.len(), 7);
    assert_eq!(valor(&l, "scan.concorrencia"), 9);
    assert_eq!(valor(&l, "ia.lote"), 6);
    // Fora da faixa: recusado, sem mudar nada.
    let r = enviar(
        &c.socket,
        Comando::ParametroDefinir {
            nome: "ia.lote".into(),
            valor: 0,
        },
    );
    assert!(matches!(r, Resposta::Erro { .. }), "{r:?}");
    assert!(
        ini.elapsed() < Duration::from_secs(10),
        "as respostas esperaram o trabalho em curso: {:?}",
        ini.elapsed()
    );
    assert!(!terminou.load(Ordering::SeqCst), "o scan seguia parado");

    // O scan segue ao religar a Chave, já com a concorrência nova.
    enviar(
        &c.socket,
        Comando::ChaveDefinir {
            chave: Chave::Varredura,
            ligada: true,
        },
    );
    let Resposta::ScanConcluido { desfecho, .. } = t.join().unwrap() else {
        panic!("esperava ScanConcluido")
    };
    assert_eq!(desfecho, "concluida");
    srv.encerrar();

    // Outro agente sobre o mesmo Catálogo: os valores persistiram.
    let srv = Servidor::iniciar(config_servidor(&c)).unwrap();
    let l = parametros(enviar(&c.socket, Comando::ParametrosObter));
    assert_eq!(valor(&l, "max_discos_extracao"), 3);
    assert_eq!(valor(&l, "extracoes_por_dispositivo"), 4);
    assert_eq!(valor(&l, "ocr.paralelo"), 5);
    assert_eq!(valor(&l, "ia.lote"), 6);
    assert_eq!(valor(&l, "scan.concorrencia"), 9);
    assert_eq!(valor(&l, "hash.max_discos"), 2);
    assert_eq!(valor(&l, "hash.threads_por_disco"), 2);
    srv.encerrar();
}

/// Extrator que segura cada extração até o portão abrir e mede a concorrência.
struct ExtratorPortao {
    portao: AtomicBool,
    marcou: AtomicBool,
    em_voo: AtomicUsize,
    pico_total: AtomicUsize,
    iniciadas: AtomicUsize,
    pico_apos: AtomicUsize,
    inicios_apos: AtomicUsize,
}

impl ExtratorPortao {
    fn novo() -> Arc<Self> {
        Arc::new(Self {
            portao: AtomicBool::new(false),
            marcou: AtomicBool::new(false),
            em_voo: AtomicUsize::new(0),
            pico_total: AtomicUsize::new(0),
            iniciadas: AtomicUsize::new(0),
            pico_apos: AtomicUsize::new(0),
            inicios_apos: AtomicUsize::new(0),
        })
    }

    fn abrir(&self) {
        self.portao.store(true, Ordering::SeqCst);
    }

    /// A partir daqui, cada extração que começa é medida em `pico_apos`.
    fn marcar_mudanca(&self) {
        self.marcou.store(true, Ordering::SeqCst);
    }

    fn voando(&self) -> usize {
        self.em_voo.load(Ordering::SeqCst)
    }
}

impl ExtratorLivro for ExtratorPortao {
    fn nome(&self) -> String {
        "portao".into()
    }

    fn extrair(
        &self,
        caminho: &Path,
        formato: FormatoLivro,
        _cfg: &ConfigBiblioteca,
    ) -> Result<SaidaExtracao, String> {
        let n = self.em_voo.fetch_add(1, Ordering::SeqCst) + 1;
        self.pico_total.fetch_max(n, Ordering::SeqCst);
        self.iniciadas.fetch_add(1, Ordering::SeqCst);
        if self.marcou.load(Ordering::SeqCst) {
            self.pico_apos.fetch_max(n, Ordering::SeqCst);
            self.inicios_apos.fetch_add(1, Ordering::SeqCst);
        }
        let fim = Instant::now() + Duration::from_secs(60);
        while !self.portao.load(Ordering::SeqCst) && Instant::now() < fim {
            std::thread::sleep(Duration::from_millis(5));
        }
        // Segura um pouco para que extrações simultâneas realmente se sobreponham.
        std::thread::sleep(Duration::from_millis(40));
        let nome = caminho.file_stem().unwrap().to_string_lossy().into_owned();
        let v = |campo, valor: &str, c| ValorSugerido {
            campo,
            valor: Some(valor.into()),
            lista: Vec::new(),
            confianca: c,
            evidencias: vec![Evidencia {
                origem: OrigemEvidencia::MetadadoInterno,
                pagina: None,
                trecho: Some(nome.clone()),
                detalhe: None,
                confianca: c,
            }],
        };
        let saida = SaidaExtracao {
            resultado: ResultadoExtracao {
                formato,
                estado: EstadoLeitura::Lido,
                metadados: vec![
                    v(Campo::Titulo, &format!("Título de {nome}"), 0.8),
                    v(Campo::Autores, "Autor Desconhecido", 0.7),
                ],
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
        };
        self.em_voo.fetch_sub(1, Ordering::SeqCst);
        Ok(saida)
    }
}

/// Agente com `livros` na fila e `extracoes_por_dispositivo` como limite inicial (um único
/// Dispositivo Físico, então esse é o limite de extrações em voo).
fn agente_com_fila(c: &Cenario, ext: &Arc<ExtratorPortao>, extracoes: u32) -> Agente {
    let mut a = Agente::abrir(&c.catalogo)
        .unwrap()
        .silencioso()
        .com_autor(Autor::Gui)
        .com_volumes_fixos(vec![volume_de(&c.raiz)])
        .com_extrator_livro(ext.clone());
    let r = a.executar(scan(c));
    assert!(matches!(r, Resposta::ScanConcluido { .. }), "{r:?}");
    let r = a.executar(Comando::BibliotecaEnfileirar {
        raizes: vec![c.downloads.to_str().unwrap().into()],
        motivo: Some(MotivoFila::Novo),
    });
    assert!(matches!(r, Resposta::Biblioteca { .. }), "{r:?}");
    let r = a.executar(Comando::BibliotecaConfigDefinir {
        alteracoes: json!({
            "max_discos_extracao": 1,
            "extracoes_por_dispositivo": extracoes,
        }),
    });
    assert!(matches!(r, Resposta::Biblioteca { .. }), "{r:?}");
    a
}

fn processar(a: &mut Agente) -> dag_core::ResumoProcessamento {
    match a.executar(Comando::BibliotecaProcessar {
        limite: None,
        ia: false,
    }) {
        Resposta::Biblioteca {
            dados: DadosBiblioteca::Processada { resumo },
        } => resumo,
        outra => panic!("esperava Processada, veio {outra:?}"),
    }
}

#[test]
fn limite_baixado_vale_para_o_proximo_item_e_o_que_estava_em_voo_termina() {
    let c = cenario(10);
    let ext = ExtratorPortao::novo();
    let mut a = agente_com_fila(&c, &ext, 4);
    let par = a.parametros();
    let t = std::thread::spawn(move || processar(&mut a));

    // Quatro extrações em voo, todas seguras no portão.
    esperar("quatro extrações em voo", || ext.voando() == 4);
    assert_eq!(ext.iniciadas.load(Ordering::SeqCst), 4);

    // Baixa o limite com o processamento em curso: responde na hora e vale já.
    let ini = Instant::now();
    par.definir("extracoes_por_dispositivo", 1).unwrap();
    assert!(ini.elapsed() < Duration::from_secs(2));
    assert_eq!(par.biblioteca().extracoes_por_dispositivo, 1);
    ext.marcar_mudanca();
    ext.abrir();

    let r = t.join().unwrap();
    assert_eq!(r.extraidos, 10, "{r:?}");
    // As quatro em voo terminaram; as seis seguintes foram despachadas uma de cada vez.
    assert_eq!(ext.pico_total.load(Ordering::SeqCst), 4);
    assert_eq!(ext.inicios_apos.load(Ordering::SeqCst), 6);
    assert_eq!(
        ext.pico_apos.load(Ordering::SeqCst),
        1,
        "depois da mudança nenhuma extração podia começar com outra em voo"
    );
}

#[test]
fn limite_elevado_vale_na_hora_mesmo_com_um_item_em_voo() {
    let c = cenario(8);
    let ext = ExtratorPortao::novo();
    let mut a = agente_com_fila(&c, &ext, 1);
    let par = a.parametros();
    let t = std::thread::spawn(move || processar(&mut a));

    esperar("uma extração em voo", || ext.voando() == 1);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(ext.iniciadas.load(Ordering::SeqCst), 1, "limite 1");

    // Sobe o limite com a primeira ainda presa: as próximas já saem, sem esperar o fim dela.
    par.definir("extracoes_por_dispositivo", 4).unwrap();
    esperar("quatro extrações em voo após subir o limite", || {
        ext.voando() == 4
    });
    ext.abrir();
    let r = t.join().unwrap();
    assert_eq!(r.extraidos, 8, "{r:?}");
    assert_eq!(ext.pico_total.load(Ordering::SeqCst), 4);
}
