//! Uma faixa por Chave (ADR 0009, incremento 4): varredura e curadoria andam ao mesmo tempo, a
//! fila de cada faixa segue em ordem, controlar um trabalho não toca o outro e as gravações
//! concorrentes não dão SQLITE_BUSY.
#![allow(clippy::unwrap_used)]

use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use dag_agent::{Cliente, ConfigServidor, ExtratorLivro, SaidaExtracao, Servidor};
use dag_biblio::{
    Campo, EstadoLeitura, Evidencia, FormatoLivro, OrigemEvidencia, ResultadoExtracao,
    ValorSugerido,
};
use dag_core::{
    Autor, Chave, Comando, ConfigBiblioteca, DadosBiblioteca, DispositivoDescoberto, EstadoJob,
    ModoVarredura, MotivoFila, Pedido, Resposta, TipoDispositivo, TipoJob, VolumeDescoberto,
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

struct Cenario {
    _tmp: tempfile::TempDir,
    raiz: PathBuf,
    downloads: PathBuf,
    catalogo: PathBuf,
    socket: PathBuf,
}

fn cenario(livros: usize, outros: usize) -> Cenario {
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let raiz = base.join("acervo");
    let downloads = raiz.join("Downloads");
    fs::create_dir_all(&downloads).unwrap();
    for i in 0..livros {
        let corpo: Vec<u8> = (0..2000 + i).map(|k| ((k + i * 7) % 251) as u8).collect();
        fs::write(downloads.join(format!("livro{i}.pdf")), corpo).unwrap();
    }
    let diversos = raiz.join("diversos");
    fs::create_dir_all(&diversos).unwrap();
    for i in 0..outros {
        fs::write(diversos.join(format!("f{i}.txt")), vec![b'x'; 50 + i]).unwrap();
    }
    Cenario {
        catalogo: base.join("dados/catalogo.sqlite"),
        socket: base.join("run/dag/agente.sock"),
        raiz,
        downloads,
        _tmp: tmp,
    }
}

fn scan(c: &Cenario, sem_hash: bool) -> Comando {
    Comando::IniciarScan {
        modo: ModoVarredura::FullScan,
        raizes: vec![c.raiz.to_str().unwrap().into()],
        sem_hash,
        elevar: false,
        releitura_total: false,
        threads_por_disco: None,
        max_discos: None,
    }
}

fn processar() -> Comando {
    Comando::BibliotecaProcessar {
        limite: None,
        ia: false,
    }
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

/// Envia numa thread e devolve a resposta no `join`.
fn enviar_em_thread(socket: &Path, comando: Comando) -> JoinHandle<Resposta> {
    let socket = socket.to_path_buf();
    std::thread::spawn(move || enviar(&socket, comando))
}

fn esperar(descricao: &str, mut pronto: impl FnMut() -> bool) {
    let fim = Instant::now() + Duration::from_secs(60);
    while !pronto() {
        assert!(Instant::now() < fim, "tempo esgotado: {descricao}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn jobs(socket: &Path) -> Vec<dag_core::JobInfo> {
    match enviar(socket, Comando::ListarJobs) {
        Resposta::Jobs { jobs } => jobs,
        outra => panic!("{outra:?}"),
    }
}

fn estado_do(socket: &Path, tipo: TipoJob) -> Option<EstadoJob> {
    jobs(socket)
        .iter()
        .find(|j| j.tipo == tipo)
        .map(|j| j.estado)
}

fn sem_abertura(socket: &Path) {
    esperar("abertura terminar", || {
        !jobs(socket).iter().any(|j| j.tipo == TipoJob::Abertura)
    });
}

fn chave(socket: &Path, chave: Chave, ligada: bool) {
    let r = enviar(socket, Comando::ChaveDefinir { chave, ligada });
    assert!(matches!(r, Resposta::Chaves { .. }), "{r:?}");
}

fn resumo(r: Resposta) -> dag_core::ResumoProcessamento {
    match r {
        Resposta::Biblioteca {
            dados: DadosBiblioteca::Processada { resumo },
        } => resumo,
        outra => panic!("esperava Processada, veio {outra:?}"),
    }
}

fn execucao_do_scan(r: Resposta) -> i64 {
    match r {
        Resposta::ScanConcluido {
            execucao, desfecho, ..
        } => {
            assert!(desfecho.starts_with("concluida"), "{desfecho}");
            execucao.0
        }
        outra => panic!("esperava ScanConcluido, veio {outra:?}"),
    }
}

/// Extrator que segura cada extração até o portão abrir.
struct ExtratorPortao {
    portao: AtomicBool,
    iniciadas: AtomicUsize,
    concluidas: AtomicUsize,
}

impl ExtratorPortao {
    fn novo(aberto: bool) -> Arc<Self> {
        Arc::new(Self {
            portao: AtomicBool::new(aberto),
            iniciadas: AtomicUsize::new(0),
            concluidas: AtomicUsize::new(0),
        })
    }

    fn abrir(&self) {
        self.portao.store(true, Ordering::SeqCst);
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
        self.iniciadas.fetch_add(1, Ordering::SeqCst);
        let fim = Instant::now() + Duration::from_secs(60);
        while !self.portao.load(Ordering::SeqCst) && Instant::now() < fim {
            std::thread::sleep(Duration::from_millis(5));
        }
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
        self.concluidas.fetch_add(1, Ordering::SeqCst);
        Ok(saida)
    }
}

/// Servidor com o extrator dado, a abertura já terminada, os livros catalogados e enfileirados
/// e a extração limitada a uma por vez (ordem e pausa previsíveis).
fn servidor_com_fila(c: &Cenario, ext: &Arc<ExtratorPortao>) -> Servidor {
    let mut cfg = ConfigServidor::novo(&c.catalogo, &c.socket);
    cfg.monitor = false;
    cfg.volumes_fixos = Some(vec![volume_de(&c.raiz)]);
    let ext = Arc::clone(ext);
    let srv = Servidor::iniciar_com(cfg, move |a| a.com_extrator_livro(ext)).unwrap();
    sem_abertura(&c.socket);
    execucao_do_scan(enviar(&c.socket, scan(c, true)));
    let r = enviar(
        &c.socket,
        Comando::BibliotecaEnfileirar {
            raizes: vec![c.downloads.to_str().unwrap().into()],
            motivo: Some(MotivoFila::Novo),
        },
    );
    assert!(matches!(r, Resposta::Biblioteca { .. }), "{r:?}");
    let r = enviar(
        &c.socket,
        Comando::BibliotecaConfigDefinir {
            alteracoes: json!({"max_discos_extracao": 1, "extracoes_por_dispositivo": 1}),
        },
    );
    assert!(matches!(r, Resposta::Biblioteca { .. }), "{r:?}");
    srv
}

#[test]
fn scan_roda_e_termina_com_o_processar_em_curso() {
    let c = cenario(6, 5);
    let ext = ExtratorPortao::novo(false);
    let srv = servidor_com_fila(&c, &ext);

    // O processar começa e fica preso no portão do extrator.
    let proc = enviar_em_thread(&c.socket, processar());
    esperar("extração em voo", || {
        ext.iniciadas.load(Ordering::SeqCst) >= 1
    });
    assert_eq!(
        estado_do(&c.socket, TipoJob::Biblioteca),
        Some(EstadoJob::Executando)
    );

    // Um scan inteiro (arquivos novos incluídos) começa e termina com o processar parado.
    fs::write(c.raiz.join("diversos/novo.txt"), b"novo").unwrap();
    let r = enviar(&c.socket, scan(&c, false));
    execucao_do_scan(r);
    assert!(!proc.is_finished(), "o processar devia seguir preso");
    assert_eq!(ext.concluidas.load(Ordering::SeqCst), 0);
    assert_eq!(
        estado_do(&c.socket, TipoJob::Biblioteca),
        Some(EstadoJob::Executando)
    );

    // Pelo caminho inverso: o scan preso (Chave) não segura a curadoria.
    chave(&c.socket, Chave::Varredura, false);
    let preso = enviar_em_thread(&c.socket, scan(&c, true));
    esperar("scan executando", || {
        estado_do(&c.socket, TipoJob::FullScan) == Some(EstadoJob::Executando)
    });
    // Dois trabalhos "executando" ao mesmo tempo, no registro que o `dag jobs` e a GUI leem.
    let em_curso: Vec<TipoJob> = jobs(&c.socket)
        .iter()
        .filter(|j| j.estado == EstadoJob::Executando)
        .map(|j| j.tipo)
        .collect();
    assert!(em_curso.contains(&TipoJob::FullScan), "{em_curso:?}");
    assert!(em_curso.contains(&TipoJob::Biblioteca), "{em_curso:?}");
    ext.abrir();
    let r = resumo(proc.join().unwrap());
    assert_eq!(r.extraidos, 6, "{r:?}");
    assert!(!preso.is_finished(), "o scan seguia preso na Chave");
    chave(&c.socket, Chave::Varredura, true);
    execucao_do_scan(preso.join().unwrap());
    srv.encerrar();
}

#[test]
fn dois_scans_enfileiram_em_ordem_na_faixa_da_varredura() {
    let c = cenario(0, 20);
    let mut cfg = ConfigServidor::novo(&c.catalogo, &c.socket);
    cfg.monitor = false;
    cfg.volumes_fixos = Some(vec![volume_de(&c.raiz)]);
    let srv = Servidor::iniciar(cfg).unwrap();
    sem_abertura(&c.socket);

    chave(&c.socket, Chave::Varredura, false);
    let a = enviar_em_thread(&c.socket, scan(&c, true));
    esperar("primeiro scan executando", || {
        estado_do(&c.socket, TipoJob::FullScan) == Some(EstadoJob::Executando)
    });
    let b = enviar_em_thread(&c.socket, scan(&c, true));
    esperar("segundo scan enfileirado", || {
        jobs(&c.socket)
            .iter()
            .filter(|j| j.tipo == TipoJob::FullScan)
            .count()
            == 2
    });
    // Um executa e o outro espera: nunca dois scans ao mesmo tempo.
    let lista = jobs(&c.socket);
    let scans: Vec<_> = lista
        .iter()
        .filter(|j| j.tipo == TipoJob::FullScan)
        .collect();
    assert_eq!(
        scans
            .iter()
            .filter(|j| j.estado == EstadoJob::Executando)
            .count(),
        1,
        "{scans:?}"
    );
    let primeiro = scans
        .iter()
        .find(|j| j.estado == EstadoJob::Executando)
        .unwrap()
        .id;
    let segundo = scans
        .iter()
        .find(|j| j.estado == EstadoJob::Enfileirado)
        .unwrap()
        .id;
    assert!(primeiro < segundo, "a fila segue a ordem de chegada");
    chave(&c.socket, Chave::Varredura, true);
    let (ea, eb) = (
        execucao_do_scan(a.join().unwrap()),
        execucao_do_scan(b.join().unwrap()),
    );
    assert!(ea < eb, "primeiro scan = execução {ea}, segundo = {eb}");
    srv.encerrar();
}

#[test]
fn pausar_ou_cancelar_um_trabalho_nao_mexe_no_outro() {
    let c = cenario(5, 10);
    let ext = ExtratorPortao::novo(false);
    let srv = servidor_com_fila(&c, &ext);

    let proc = enviar_em_thread(&c.socket, processar());
    esperar("extração em voo", || {
        ext.iniciadas.load(Ordering::SeqCst) >= 1
    });
    chave(&c.socket, Chave::Varredura, false);
    let preso = enviar_em_thread(&c.socket, scan(&c, true));
    esperar("scan executando", || {
        estado_do(&c.socket, TipoJob::FullScan) == Some(EstadoJob::Executando)
    });
    let id_scan = jobs(&c.socket)
        .iter()
        .find(|j| j.tipo == TipoJob::FullScan)
        .unwrap()
        .id;
    let id_proc = jobs(&c.socket)
        .iter()
        .find(|j| j.tipo == TipoJob::Biblioteca)
        .unwrap()
        .id;

    // Pausar o processar não pausa o scan.
    let r = enviar(&c.socket, Comando::PausarJob { job: id_proc });
    assert!(matches!(r, Resposta::Ok { .. }), "{r:?}");
    assert_eq!(
        estado_do(&c.socket, TipoJob::Biblioteca),
        Some(EstadoJob::Pausado)
    );
    assert_eq!(
        estado_do(&c.socket, TipoJob::FullScan),
        Some(EstadoJob::Executando)
    );

    // Cancelar o scan não toca o processar pausado, e a fila da varredura segue livre.
    let r = enviar(&c.socket, Comando::CancelarJob { job: id_scan });
    assert!(matches!(r, Resposta::Ok { .. }), "{r:?}");
    chave(&c.socket, Chave::Varredura, true);
    let Resposta::ScanConcluido { desfecho, .. } = preso.join().unwrap() else {
        panic!("esperava ScanConcluido do scan cancelado")
    };
    assert_eq!(desfecho, "cancelada");
    assert_eq!(
        estado_do(&c.socket, TipoJob::Biblioteca),
        Some(EstadoJob::Pausado),
        "o processar seguiu pausado"
    );
    // Outro scan roda inteiro com o processar ainda pausado.
    execucao_do_scan(enviar(&c.socket, scan(&c, true)));

    // Retoma o processar: termina os cinco livros.
    ext.abrir();
    let r = enviar(&c.socket, Comando::RetomarJob { job: id_proc });
    assert!(matches!(r, Resposta::Ok { .. }), "{r:?}");
    let r = resumo(proc.join().unwrap());
    assert_eq!(r.extraidos, 5, "{r:?}");
    assert!(!r.interrompido, "{r:?}");
    srv.encerrar();
}

#[test]
fn faixa_geral_responde_com_as_duas_faixas_ocupadas() {
    let c = cenario(3, 5);
    let ext = ExtratorPortao::novo(false);
    let srv = servidor_com_fila(&c, &ext);
    let proc = enviar_em_thread(&c.socket, processar());
    esperar("extração em voo", || {
        ext.iniciadas.load(Ordering::SeqCst) >= 1
    });
    chave(&c.socket, Chave::Varredura, false);
    let preso = enviar_em_thread(&c.socket, scan(&c, true));
    esperar("scan executando", || {
        estado_do(&c.socket, TipoJob::FullScan) == Some(EstadoJob::Executando)
    });
    // Pedido sem Chave (vai à fila, não é resposta imediata): não espera nenhum dos dois.
    let ini = Instant::now();
    let r = enviar(
        &c.socket,
        Comando::Excluir {
            padrao: "/nada/aqui/**".into(),
            motivo: Some("teste".into()),
        },
    );
    assert!(!matches!(r, Resposta::Erro { .. }), "{r:?}");
    assert!(
        ini.elapsed() < Duration::from_secs(10),
        "{:?}",
        ini.elapsed()
    );
    assert!(!proc.is_finished() && !preso.is_finished());
    ext.abrir();
    chave(&c.socket, Chave::Varredura, true);
    execucao_do_scan(preso.join().unwrap());
    assert_eq!(resumo(proc.join().unwrap()).extraidos, 3);
    srv.encerrar();
}

#[test]
fn cadastrar_na_faixa_calibre_roda_com_a_leitura_ocupada() {
    let c = cenario(3, 5);
    let ext = ExtratorPortao::novo(false);
    let srv = servidor_com_fila(&c, &ext);
    let proc = enviar_em_thread(&c.socket, processar());
    esperar("extração em voo", || {
        ext.iniciadas.load(Ordering::SeqCst) >= 1
    });
    // Sem Biblioteca Homologada o cadastro falha na hora, mas só se a faixa dele estiver livre:
    // a resposta chega com o `processar` da Leitura ainda preso.
    let ini = Instant::now();
    let r = enviar(&c.socket, Comando::BibliotecaCadastrar { itens: vec![1] });
    assert!(
        matches!(&r, Resposta::Erro { codigo, .. } if codigo == "sem_homologada"),
        "{r:?}"
    );
    let r = enviar(
        &c.socket,
        Comando::BibliotecaHomologar {
            item: 1,
            aprovacao: None,
        },
    );
    assert!(matches!(r, Resposta::Erro { .. }), "{r:?}");
    assert!(
        ini.elapsed() < Duration::from_secs(10),
        "{:?}",
        ini.elapsed()
    );
    assert!(!proc.is_finished(), "o processar seguia preso");
    assert_eq!(
        estado_do(&c.socket, TipoJob::Biblioteca),
        Some(EstadoJob::Executando),
        "o processar não foi tocado"
    );
    ext.abrir();
    assert_eq!(resumo(proc.join().unwrap()).extraidos, 3);
    srv.encerrar();
}

#[test]
fn escritas_concorrentes_das_faixas_nao_dao_sqlite_busy() {
    const LIVROS: usize = 120;
    let c = cenario(LIVROS, 150);
    let ext = ExtratorPortao::novo(true);
    let srv = servidor_com_fila(&c, &ext);
    let r = enviar(
        &c.socket,
        Comando::BibliotecaConfigDefinir {
            alteracoes: json!({"max_discos_extracao": 1, "extracoes_por_dispositivo": 4}),
        },
    );
    assert!(matches!(r, Resposta::Biblioteca { .. }), "{r:?}");

    let proc = enviar_em_thread(&c.socket, processar());
    // Enquanto o processar grava item a item: scans com hash (muitas gravações), a
    // reconstrução dos Grupos de Duplicados e pedidos da faixa Geral.
    let mut respostas = Vec::new();
    for rodada in 0..3 {
        fs::write(
            c.raiz.join(format!("diversos/rodada{rodada}.txt")),
            vec![b'r'; 100 + rodada],
        )
        .unwrap();
        respostas.push(enviar(&c.socket, scan(&c, false)));
        let geral = enviar_em_thread(
            &c.socket,
            Comando::Excluir {
                padrao: format!("/nada/{rodada}/**"),
                motivo: None,
            },
        );
        respostas.push(enviar(&c.socket, Comando::ReconstruirDuplicados));
        respostas.push(geral.join().unwrap());
    }
    respostas.push(proc.join().unwrap());
    for r in &respostas {
        if let Resposta::Erro { codigo, mensagem } = r {
            panic!("erro sob escrita concorrente: {codigo}: {mensagem}");
        }
    }
    let r = resumo(respostas.pop().unwrap());
    assert_eq!(r.extraidos as usize, LIVROS, "{r:?}");
    assert_eq!(r.falhas, 0, "{r:?}");
    srv.encerrar();
}
