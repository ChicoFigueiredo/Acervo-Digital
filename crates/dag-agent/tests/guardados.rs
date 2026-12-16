//! Guardados no agente (ADR 0010) de ponta a ponta: configuração, adicionar, processar com
//! yt-dlp falso, busca, cookies pelo Cofre, Pasta dos Guardados como Raiz comum e remoção para a
//! `DAG-Lixeira` do Volume. Sem rede externa.
#![allow(clippy::unwrap_used)]

use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bancada_segredos::testes::ChaveiroEmMemoria;
use dag_agent::Agente;
use dag_core::{
    AcaoGuardados, Comando, DadosGuardados, EstadoGuardado, ModoVarredura, Resposta,
    VolumeDescoberto,
};

fn volume(raiz: &Path) -> VolumeDescoberto {
    let dev = fs::metadata(raiz).unwrap().dev();
    VolumeDescoberto {
        platform_id: format!("g-{dev}"),
        st_dev: dev,
        rotulo: Some("G".into()),
        fs_type: "teste".into(),
        capacidade_bytes: Some(1_000_000),
        livre_bytes: Some(400_000),
        pontos_de_montagem: vec![raiz.as_os_str().as_bytes().to_vec()],
        pseudo: false,
        classe: dag_core::ClasseVolume::Fisico,
        sistema: false,
        dispositivo: None,
    }
}

struct Mundo {
    _tmp: tempfile::TempDir,
    raiz: PathBuf,
    catalogo: PathBuf,
    ytdlp: PathBuf,
}

fn mundo() -> Mundo {
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let raiz = base.join("hd");
    fs::create_dir_all(&raiz).unwrap();
    let scripts = base.join("scripts");
    fs::create_dir_all(&scripts).unwrap();
    let ytdlp = scripts.join("yt-dlp");
    fs::write(
        &ytdlp,
        r#"#!/bin/sh
out=""
while [ $# -gt 0 ]; do case "$1" in -o) out="$2"; shift 2;; *) shift;; esac; done
d=$(dirname "$out")
printf 'VIDEO-%s' "$$" > "$d/midia.mp4"
printf '{"title":"Gilles Villeneuve","uploader":"Canal","duration":60,"upload_date":"20240131","extractor_key":"Youtube"}' > "$d/midia.info.json"
"#,
    )
    .unwrap();
    fs::set_permissions(&ytdlp, fs::Permissions::from_mode(0o755)).unwrap();
    Mundo {
        catalogo: base.join("dados/catalogo.sqlite"),
        _tmp: tmp,
        raiz,
        ytdlp,
    }
}

fn agente(m: &Mundo) -> Agente {
    Agente::abrir(&m.catalogo)
        .unwrap()
        .silencioso()
        .com_volumes_fixos(vec![volume(&m.raiz)])
        .com_chaveiro(Arc::new(ChaveiroEmMemoria::novo()))
}

fn g(a: &mut Agente, acao: AcaoGuardados) -> Resposta {
    a.executar(Comando::Guardados { acao })
}

fn dados(r: Resposta) -> DadosGuardados {
    match r {
        Resposta::Guardados { dados } => dados,
        outra => panic!("{outra:?}"),
    }
}

fn configurar(a: &mut Agente, m: &Mundo) -> PathBuf {
    let pasta = m.raiz.join("guardados");
    let r = g(
        a,
        AcaoGuardados::ConfigDefinir {
            alteracoes: serde_json::json!({
                "pasta": pasta.to_str().unwrap(),
                "ytdlp": m.ytdlp.to_str().unwrap(),
            }),
        },
    );
    assert!(matches!(dados(r), DadosGuardados::Config { config } if config.ligado));
    pasta
}

#[test]
fn desligado_ate_configurar_a_pasta() {
    let m = mundo();
    let mut a = agente(&m);
    let r = g(
        &mut a,
        AcaoGuardados::Adicionar {
            url: "https://youtu.be/x".into(),
            texto: String::new(),
            tags: vec![],
        },
    );
    assert!(
        matches!(&r, Resposta::Erro { codigo, .. } if codigo == "guardados_desligado"),
        "{r:?}"
    );
    assert!(!m.raiz.join("guardados").exists(), "nada foi criado");
    // Config pode ser lida (desligada).
    assert!(
        matches!(dados(g(&mut a, AcaoGuardados::ConfigObter)), DadosGuardados::Config { config } if !config.ligado)
    );
}

#[test]
fn ponta_a_ponta_adicionar_processar_buscar_scan_e_remover() {
    let m = mundo();
    let mut a = agente(&m);
    let pasta = configurar(&mut a, &m);
    let DadosGuardados::Guardado { guardado } = dados(g(
        &mut a,
        AcaoGuardados::Adicionar {
            url: "https://youtu.be/gv".into(),
            texto: "ver depois".into(),
            tags: vec!["F1".into()],
        },
    )) else {
        panic!()
    };
    let id = guardado.id;
    let r = dados(g(&mut a, AcaoGuardados::Processar { limite: None }));
    assert!(
        matches!(&r, DadosGuardados::Processado { resumo } if resumo.baixados == 1),
        "{r:?}"
    );

    // Busca pelo título que o yt-dlp trouxe.
    let DadosGuardados::Busca { achados } = dados(g(
        &mut a,
        AcaoGuardados::Buscar {
            termo: "gilles".into(),
            limite: None,
        },
    )) else {
        panic!()
    };
    assert_eq!(achados.len(), 1);
    assert_eq!(achados[0].guardado_id, id);

    // A Pasta dos Guardados é uma Raiz comum: o scan cataloga a mídia com hash.
    let r = a.executar(Comando::IniciarScan {
        modo: ModoVarredura::FullScan,
        raizes: vec![pasta.to_str().unwrap().into()],
        sem_hash: false,
        elevar: false,
        releitura_total: false,
        threads_por_disco: None,
        max_discos: None,
    });
    assert!(matches!(r, Resposta::ScanConcluido { .. }), "{r:?}");
    let conn = a.catalogo().armazem().conexao();
    let n_midia: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM files WHERE name_display = 'midia.mp4'",
            [],
            |l| l.get(0),
        )
        .unwrap();
    assert_eq!(n_midia, 1);
    let com_hash: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM hashes h JOIN files f ON f.id = h.file_id WHERE f.name_display = 'midia.mp4'",
            [],
            |l| l.get(0),
        )
        .unwrap_or(0);
    assert_eq!(
        com_hash, 1,
        "a mídia recebeu Hash Completo como qualquer arquivo"
    );

    // Remover = mover para a DAG-Lixeira do Volume (nada apagado).
    let sub = pasta.join(format!("{id:06}-youtube"));
    let antes: Vec<_> = fs::read_dir(&sub)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert!(antes.len() >= 3);
    let r = dados(g(&mut a, AcaoGuardados::Remover { id }));
    assert!(matches!(r, DadosGuardados::Ok { .. }));
    assert_eq!(
        fs::read_dir(&sub).unwrap().count(),
        0,
        "a subpasta ficou vazia"
    );
    let lixeira = m.raiz.join("DAG-Lixeira");
    let mut movidos = Vec::new();
    fn rec(d: &Path, v: &mut Vec<PathBuf>) {
        for e in fs::read_dir(d).unwrap().flatten() {
            if e.file_type().unwrap().is_dir() {
                rec(&e.path(), v);
            } else {
                v.push(e.path());
            }
        }
    }
    rec(&lixeira, &mut movidos);
    assert_eq!(
        movidos.len(),
        antes.len(),
        "todos os arquivos foram para a Lixeira: {movidos:?}"
    );
    assert!(
        movidos
            .iter()
            .any(|p| fs::read_to_string(p).is_ok_and(|t| t.starts_with("VIDEO-")))
    );
    let DadosGuardados::Lista { itens } = dados(g(
        &mut a,
        AcaoGuardados::Listar {
            estado: None,
            tag: None,
            limite: None,
        },
    )) else {
        panic!()
    };
    assert!(itens.is_empty());
    let DadosGuardados::Guardado { guardado } = dados(g(&mut a, AcaoGuardados::Detalhar { id }))
    else {
        panic!()
    };
    assert_eq!(guardado.estado, EstadoGuardado::Removido);
}

#[test]
fn cookies_vao_cifrados_para_o_cofre_e_nao_voltam() {
    let m = mundo();
    let mut a = agente(&m);
    configurar(&mut a, &m);
    let cookies = ".instagram.com\tTRUE\t/\tTRUE\t0\tsessionid\tSEGREDO-XYZ\n";
    let r = g(
        &mut a,
        AcaoGuardados::CookiesDefinir {
            plataforma: "instagram".into(),
            conteudo: cookies.into(),
        },
    );
    assert!(matches!(dados(r), DadosGuardados::Ok { .. }));
    let DadosGuardados::Cookies { plataformas } = dados(g(&mut a, AcaoGuardados::CookiesListar))
    else {
        panic!()
    };
    assert_eq!(plataformas, vec!["instagram"]);
    // O Catálogo guarda só o texto cifrado; nenhuma resposta traz o conteúdo.
    let blob: Vec<u8> = a
        .catalogo()
        .armazem()
        .conexao()
        .query_row("SELECT cifrado FROM guardados_cookies", [], |l| l.get(0))
        .unwrap();
    assert!(!String::from_utf8_lossy(&blob).contains("SEGREDO-XYZ"));
    let todas = format!("{:?}", g(&mut a, AcaoGuardados::CookiesListar));
    assert!(!todas.contains("SEGREDO"));
}

#[test]
fn chave_pausada_e_alertas_sao_consultaveis() {
    let m = mundo();
    let mut a = agente(&m);
    configurar(&mut a, &m);
    assert!(matches!(
        dados(g(&mut a, AcaoGuardados::Chave { pausada: true })),
        DadosGuardados::Ok { .. }
    ));
    g(
        &mut a,
        AcaoGuardados::Adicionar {
            url: "https://youtu.be/z".into(),
            texto: String::new(),
            tags: vec![],
        },
    );
    let r = dados(g(&mut a, AcaoGuardados::Processar { limite: None }));
    assert!(
        matches!(&r, DadosGuardados::Processado { resumo } if resumo.pausado && resumo.baixados == 0)
    );
    assert!(
        matches!(dados(g(&mut a, AcaoGuardados::Alertas)), DadosGuardados::Alertas { alertas } if alertas.is_empty())
    );
}
