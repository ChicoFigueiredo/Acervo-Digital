//! Chaves (ADR 0009): resposta imediata no agente em segundo plano, eventos para quem assina,
//! persistência entre reaberturas e a Chave Varredura segurando o scan sem cancelá-lo.
#![allow(clippy::unwrap_used)]

use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use dag_agent::{Agente, Assinatura, Cliente, ConfigServidor, Servidor};
use dag_core::{
    Autor, Chave, Comando, EstadoChave, EventoAgente, ModoVarredura, Pedido, Resposta, StatusChave,
    TipoJob, VolumeDescoberto,
};

fn volume_de(p: &Path) -> VolumeDescoberto {
    let dev = fs::metadata(p).unwrap().dev();
    VolumeDescoberto {
        platform_id: format!("teste-dev-{dev}"),
        st_dev: dev,
        rotulo: Some("teste".into()),
        fs_type: "teste".into(),
        capacidade_bytes: Some(1000),
        livre_bytes: Some(400),
        pontos_de_montagem: vec![p.as_os_str().as_bytes().to_vec()],
        pseudo: false,
        classe: dag_core::ClasseVolume::Fisico,
        sistema: false,
        dispositivo: None,
    }
}

struct Cenario {
    _tmp: tempfile::TempDir,
    raiz: PathBuf,
    catalogo: PathBuf,
    socket: PathBuf,
}

fn cenario() -> Cenario {
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let raiz = base.join("arvore");
    for d in 0..10 {
        fs::create_dir_all(raiz.join(format!("g{d}"))).unwrap();
        for f in 0..20 {
            fs::write(raiz.join(format!("g{d}/f{f}.txt")), vec![b'x'; 64 + f]).unwrap();
        }
    }
    Cenario {
        catalogo: base.join("dados/catalogo.sqlite"),
        socket: base.join("run/dag/agente.sock"),
        raiz,
        _tmp: tmp,
    }
}

fn config(c: &Cenario) -> ConfigServidor {
    let mut cfg = ConfigServidor::novo(&c.catalogo, &c.socket);
    cfg.monitor = false;
    cfg.volumes_fixos = Some(vec![volume_de(&c.raiz)]);
    cfg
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
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn chaves(r: Resposta) -> Vec<StatusChave> {
    match r {
        Resposta::Chaves { chaves } => chaves,
        outra => panic!("esperava Chaves, veio {outra:?}"),
    }
}

fn estado(l: &[StatusChave], c: Chave) -> EstadoChave {
    l.iter().find(|s| s.chave == c).unwrap().estado.clone()
}

fn sem_abertura(socket: &Path) {
    esperar("abertura terminar", || {
        match enviar(socket, Comando::ListarJobs) {
            Resposta::Jobs { jobs } => !jobs.iter().any(|j| j.tipo == TipoJob::Abertura),
            outra => panic!("{outra:?}"),
        }
    });
}

fn proximo(ass: &mut Assinatura, pred: impl Fn(&EventoAgente) -> bool) -> EventoAgente {
    let fim = Instant::now() + Duration::from_secs(30);
    loop {
        assert!(Instant::now() < fim, "tempo esgotado esperando o evento");
        if let Some(e) = ass.proximo(Duration::from_millis(200)).unwrap()
            && pred(&e)
        {
            return e;
        }
    }
}

#[test]
fn estado_das_chaves_persiste_entre_aberturas() {
    let tmp = tempfile::tempdir().unwrap();
    let caminho = tmp.path().join("catalogo.sqlite");
    {
        let mut a = Agente::abrir(&caminho).unwrap().silencioso();
        let l = chaves(a.executar(Comando::ChavesObter));
        assert_eq!(l.len(), 3);
        assert!(l.iter().all(|s| s.estado.rodando()));
        let l = chaves(a.executar(Comando::ChaveDefinir {
            chave: Chave::Ia,
            ligada: false,
        }));
        assert_eq!(estado(&l, Chave::Ia), EstadoChave::PausadaPeloUsuario);
        a.executar(Comando::ChaveDefinir {
            chave: Chave::LeituraDeLivros,
            ligada: false,
        });
        a.executar(Comando::ChaveDefinir {
            chave: Chave::LeituraDeLivros,
            ligada: true,
        });
    }
    let mut a = Agente::abrir(&caminho).unwrap().silencioso();
    let l = chaves(a.executar(Comando::ChavesObter));
    assert_eq!(estado(&l, Chave::Ia), EstadoChave::PausadaPeloUsuario);
    assert_eq!(estado(&l, Chave::LeituraDeLivros), EstadoChave::Rodando);
    assert_eq!(estado(&l, Chave::Varredura), EstadoChave::Rodando);
}

#[test]
fn agente_responde_na_hora_avisa_quem_assina_e_lembra_apos_reiniciar() {
    let c = cenario();
    let srv = Servidor::iniciar(config(&c)).unwrap();
    sem_abertura(&c.socket);
    let mut ass = Cliente::conectar(&c.socket).unwrap().assinar().unwrap();
    let EventoAgente::Instantaneo { chaves: l, .. } =
        proximo(&mut ass, |e| matches!(e, EventoAgente::Instantaneo { .. }))
    else {
        unreachable!()
    };
    assert_eq!(l.len(), 3);
    assert!(l.iter().all(|s| s.estado.rodando()));

    let l = chaves(enviar(
        &c.socket,
        Comando::ChaveDefinir {
            chave: Chave::Ia,
            ligada: false,
        },
    ));
    assert_eq!(estado(&l, Chave::Ia), EstadoChave::PausadaPeloUsuario);
    let EventoAgente::ChaveAlterada { chave } = proximo(&mut ass, |e| {
        matches!(e, EventoAgente::ChaveAlterada { .. })
    }) else {
        unreachable!()
    };
    assert_eq!(chave.chave, Chave::Ia);
    assert_eq!(chave.estado, EstadoChave::PausadaPeloUsuario);
    srv.encerrar();

    // Outro agente sobre o mesmo Catálogo: a Chave continua pausada.
    let srv = Servidor::iniciar(config(&c)).unwrap();
    let l = chaves(enviar(&c.socket, Comando::ChavesObter));
    assert_eq!(estado(&l, Chave::Ia), EstadoChave::PausadaPeloUsuario);
    assert_eq!(estado(&l, Chave::Varredura), EstadoChave::Rodando);
    srv.encerrar();
}

#[test]
fn varredura_pausada_segura_o_scan_sem_cancelar_e_ele_segue_ao_religar() {
    let c = cenario();
    let srv = Servidor::iniciar(config(&c)).unwrap();
    sem_abertura(&c.socket);
    chaves(enviar(
        &c.socket,
        Comando::ChaveDefinir {
            chave: Chave::Varredura,
            ligada: false,
        },
    ));
    let terminou = Arc::new(AtomicBool::new(false));
    let t = {
        let (socket, cmd, fim) = (c.socket.clone(), scan(&c), Arc::clone(&terminou));
        std::thread::spawn(move || {
            let r = enviar(&socket, cmd);
            fim.store(true, Ordering::SeqCst);
            r
        })
    };
    // O trabalho entra no agente e espera na pausa; as Chaves respondem na hora mesmo assim.
    esperar("scan cadastrado", || {
        matches!(enviar(&c.socket, Comando::ListarJobs),
            Resposta::Jobs { jobs } if jobs.iter().any(|j| j.tipo == TipoJob::FullScan))
    });
    std::thread::sleep(Duration::from_millis(800));
    assert!(
        !terminou.load(Ordering::SeqCst),
        "o scan não devia terminar com a Varredura pausada"
    );
    let l = chaves(enviar(&c.socket, Comando::ChavesObter));
    assert_eq!(
        estado(&l, Chave::Varredura),
        EstadoChave::PausadaPeloUsuario
    );

    chaves(enviar(
        &c.socket,
        Comando::ChaveDefinir {
            chave: Chave::Varredura,
            ligada: true,
        },
    ));
    let Resposta::ScanConcluido { desfecho, .. } = t.join().unwrap() else {
        panic!("esperava ScanConcluido")
    };
    assert_eq!(desfecho, "concluida");
    srv.encerrar();
}
