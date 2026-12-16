//! O encerramento do agente tem prazo curto com todos os laços novos vivos (Hub, Guardados no Hub,
//! Acesso Direto e índice), inclusive com um `Processar` preso num download de horas: o
//! `systemctl stop` não pode chegar ao SIGKILL do systemd.
#![allow(clippy::unwrap_used)]

#[path = "../../dag-hub/tests/comum/mod.rs"]
mod comum;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use comum::{CofreDeTeste, Falso};
use dag_agent::{CadenciaGuardados, Cliente, CofreHub, ConfigServidor, Servidor};
use dag_core::{AcaoGuardados, Autor, Comando, Pedido, Resposta};
use dag_hub::{ConfigHub, Credencial, salvar};
use serde_json::json;

/// O Hub do agente é registrado num estático do processo: um cenário por vez.
static SERIAL: Mutex<()> = Mutex::new(());

const CADENCIA: CadenciaGuardados = CadenciaGuardados {
    espera: Duration::from_millis(100),
    agenda: Duration::from_millis(200),
    agenda_ociosa: Duration::from_millis(400),
    recuo_inicial: Duration::from_millis(50),
};

/// Folga sobre os prazos internos do agente (8 s + 4 s + 3 s no pior caso).
const TETO_PRESO: Duration = Duration::from_secs(20);
const TETO_LIVRE: Duration = Duration::from_secs(6);

fn g(cli: &mut Cliente, acao: AcaoGuardados) -> Resposta {
    cli.enviar(
        Pedido {
            autor: Autor::Cli,
            comando: Comando::Guardados { acao },
        },
        &mut |_| {},
    )
    .unwrap()
}

fn esperar(motivo: &str, mut f: impl FnMut() -> bool) {
    let fim = Instant::now() + Duration::from_secs(30);
    while !f() {
        assert!(Instant::now() < fim, "tempo esgotado: {motivo}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Sobe o agente com Hub (Gateway falso), Guardados no Hub e Acesso Direto (porta livre).
fn subir(base: &Path, ytdlp: &Path) -> (Servidor, Falso, Cliente) {
    let catalogo = base.join("dados/catalogo.sqlite");
    fs::create_dir_all(catalogo.parent().unwrap()).unwrap();
    let falso = Falso::iniciar();
    salvar(
        &catalogo,
        ConfigHub {
            url: falso.url.clone(),
            plugin_id: "br.chico.dag".into(),
            client_id: Falso::CLIENT_ID.into(),
        },
        &Credencial::nova(Falso::SEGREDO),
        &CofreDeTeste(true),
    )
    .unwrap();
    let socket = base.join("run/dag/agente.sock");
    let mut cfg = ConfigServidor::novo(&catalogo, &socket);
    cfg.monitor = false;
    cfg.cofre_hub = Some(CofreHub(Arc::new(CofreDeTeste(true))));
    cfg.cadencia_guardados = CADENCIA;
    cfg.acesso = true;
    cfg.acesso_porta = Some(0);
    let srv = Servidor::iniciar(cfg).unwrap();
    let mut cli = Cliente::conectar(&socket).unwrap();
    let pasta = base.join("guardados");
    let r = g(
        &mut cli,
        AcaoGuardados::ConfigDefinir {
            alteracoes: json!({"pasta": pasta.to_str().unwrap(), "ytdlp": ytdlp.to_str().unwrap()}),
        },
    );
    assert!(matches!(r, Resposta::Guardados { .. }), "{r:?}");
    (srv, falso, cli)
}

fn script(base: &Path, corpo: &str) -> std::path::PathBuf {
    let p = base.join("yt-dlp");
    fs::write(&p, corpo).unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    p
}

#[test]
fn encerra_em_segundos_com_todos_os_lacos_ativos() {
    let _s = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let ytdlp = script(&base, "#!/bin/sh\nexit 1\n");
    let (srv, falso, _cli) = subir(&base, &ytdlp);
    // O Gateway já tem um Envio e o Hub já publicou a Tela: os laços estão trabalhando.
    falso.enviar("envio-0123456789abcdef", "https://youtu.be/abc", &[], None);
    esperar("a Tela é publicada", || falso.telas_publicadas() > 0);
    let t = Instant::now();
    srv.encerrar();
    let gasto = t.elapsed();
    assert!(gasto < TETO_LIVRE, "encerrar levou {gasto:?}");
}

#[test]
fn encerra_no_prazo_mesmo_com_processar_preso_num_download_de_horas() {
    let _s = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let marca = base.join("iniciou");
    let pid = base.join("pid");
    let ytdlp = script(
        &base,
        &format!(
            "#!/bin/sh\necho $$ > {pid}\ntouch {marca}\nexec sleep 3600\n",
            pid = pid.display(),
            marca = marca.display()
        ),
    );
    let (srv, falso, mut cli) = subir(&base, &ytdlp);
    let r = g(
        &mut cli,
        AcaoGuardados::Adicionar {
            url: "https://youtu.be/preso".into(),
            texto: String::new(),
            tags: vec![],
        },
    );
    assert!(matches!(r, Resposta::Guardados { .. }), "{r:?}");
    falso.enviar("envio-0123456789abcdef", "https://youtu.be/abc", &[], None);
    // A agenda ou este pedido põe o yt-dlp falso para rodar (e ele não termina).
    let socket = base.join("run/dag/agente.sock");
    let mut outro = Cliente::conectar(&socket).unwrap();
    std::thread::spawn(move || {
        let _ = outro.enviar(
            Pedido {
                autor: Autor::Cli,
                comando: Comando::Guardados {
                    acao: AcaoGuardados::Processar { limite: None },
                },
            },
            &mut |_| {},
        );
    });
    esperar("o download começa", || marca.exists());
    let t = Instant::now();
    srv.encerrar();
    let gasto = t.elapsed();
    // Limpa o processo que ficou para trás (o systemd faria isso ao parar a unidade).
    if let Ok(p) = fs::read_to_string(&pid) {
        let _ = std::process::Command::new("kill").arg(p.trim()).status();
    }
    assert!(gasto < TETO_PRESO, "encerrar levou {gasto:?}");
}
