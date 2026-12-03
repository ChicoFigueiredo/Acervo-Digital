//! Envio de arquivo (SDK 0.7, foto, PDF e vídeo) contra o Gateway falso em loopback: o Envio
//! chega com `file`, `ocrText` e `capturedAt` e valida contra o schema do Hub; o arquivo baixa em
//! fluxo para a Pasta dos Guardados, retoma com `Range`, confere o SHA-256 e só então se dá o ack.
#![allow(clippy::unwrap_used)]

mod comum;

use std::sync::Arc;
use std::time::Duration;

use comum::{CofreDeTeste, Falso, SCHEMA_ENVIO, erros_do_schema, validador_def_completo};
use dag_core::ArquivoGuardado;
use dag_guardados::{ErroGuardados, FonteDeEnvios, PastaDosGuardados, gravar_arquivo_do_envio};
use dag_hub::{ClienteHub, ConfigHub, Credencial, FonteGateway, Hub, salvar};
use sha2::{Digest, Sha256};

const CURTO: Duration = Duration::from_millis(50);
const ID: &str = "share-arquivo-0001";

fn cliente(falso: &Falso) -> ClienteHub {
    ClienteHub::novo(
        &ConfigHub {
            url: falso.url.clone(),
            plugin_id: "br.chico.dag".into(),
            client_id: Falso::CLIENT_ID.into(),
        },
        Credencial::nova(Falso::SEGREDO),
    )
    .unwrap()
}

fn conteudo(n: usize) -> Vec<u8> {
    (0..n).map(|i| (i % 251) as u8).collect()
}

fn arquivo_de(nome: &str, mime: &str, b: &[u8]) -> ArquivoGuardado {
    ArquivoGuardado {
        nome: nome.into(),
        mime: mime.into(),
        tamanho: b.len() as u64,
        sha256: Sha256::digest(b)
            .iter()
            .map(|x| format!("{x:02x}"))
            .collect(),
    }
}

#[test]
fn envio_de_arquivo_chega_com_file_ocr_e_data_da_foto() {
    let falso = Falso::iniciar();
    let b = conteudo(300);
    falso.enviar_arquivo(
        ID,
        "IMG_20261201.jpg",
        "image/jpeg",
        &b,
        Some("Posto Ipiranga R$ 120,00"),
        Some("2026-12-01T08:15:00-03:00"),
    );
    // O registro que o Gateway falso entrega obedece ao schema `record` do Hub.
    let v = validador_def_completo(SCHEMA_ENVIO, "record");
    let registro = falso.est().envios[0].registro.clone();
    assert!(erros_do_schema(&v, &registro).is_empty(), "{registro}");

    let e = cliente(&falso).proximo_envio(CURTO).unwrap().unwrap();
    assert_eq!(e.url, "", "envio de arquivo não tem link");
    assert_eq!(
        e.arquivo,
        Some(arquivo_de("IMG_20261201.jpg", "image/jpeg", &b))
    );
    assert_eq!(e.ocr_texto.as_deref(), Some("Posto Ipiranga R$ 120,00"));
    let g = e.como_envio();
    assert_eq!(g.arquivo, e.arquivo);
    assert_eq!(g.ocr_texto, e.ocr_texto);
    assert_eq!(
        g.capturado_em,
        dag_hub::unix_de_iso("2026-12-01T08:15:00-03:00")
    );
    assert_eq!(g.capturado_em, Some(1_796_123_700));
}

#[test]
fn baixa_em_fluxo_confere_o_sha256_e_so_depois_o_ack_apaga_o_arquivo_do_gateway() {
    let falso = Falso::iniciar();
    let b = conteudo(700_000); // mais que o buffer de leitura: vários pedaços
    falso.enviar_arquivo(ID, "relatorio.pdf", "application/pdf", &b, None, None);
    let c = cliente(&falso);
    let e = c.proximo_envio(CURTO).unwrap().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let pasta = PastaDosGuardados::abrir(&dir.path().join("g")).unwrap();
    let arq = e.arquivo.clone().unwrap();
    let nome = gravar_arquivo_do_envio(&pasta, "000001-arquivo", &arq, |d| {
        c.baixar_arquivo(&e.share_id, d)
            .map_err(|x| ErroGuardados::Fonte(x.to_string()))
    })
    .unwrap();
    assert_eq!(nome, "arquivo.pdf");
    assert_eq!(
        std::fs::read(dir.path().join("g/000001-arquivo/arquivo.pdf")).unwrap(),
        b
    );
    assert_eq!(
        falso.estado_do_envio(ID).unwrap().0,
        "delivered",
        "baixar não confirma"
    );
    c.confirmar_envio(ID).unwrap();
    // Depois do ack o Gateway apagou o blob: baixar de novo é 404.
    let mut d = pasta.iniciar_arquivo("outra", &arq).unwrap();
    let erro = c.baixar_arquivo(ID, &mut d).unwrap_err();
    assert!(erro.to_string().contains("404"), "{erro}");
}

#[test]
fn queda_no_meio_retoma_com_range_e_termina_certo() {
    let falso = Falso::iniciar();
    let b = conteudo(100_000);
    falso.enviar_arquivo(ID, "filme.mp4", "video/mp4", &b, None, None);
    falso.est().cortar_arquivo_em = Some(40_000);
    let c = cliente(&falso);
    let e = c.proximo_envio(CURTO).unwrap().unwrap();
    let arq = e.arquivo.clone().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let pasta = PastaDosGuardados::abrir(&dir.path().join("g")).unwrap();
    let baixar = |d: &mut dag_guardados::ArquivoEmGravacao| {
        c.baixar_arquivo(ID, d)
            .map_err(|x| ErroGuardados::Fonte(x.to_string()))
    };
    let r = gravar_arquivo_do_envio(&pasta, "000002-arquivo", &arq, baixar);
    assert!(r.is_err(), "a conexão caiu antes do fim");
    let parcial = dir.path().join("g/000002-arquivo/.arquivo.parcial");
    let ja = std::fs::metadata(&parcial).unwrap().len();
    assert!(ja > 0 && ja < 100_000, "{ja}");

    let nome = gravar_arquivo_do_envio(&pasta, "000002-arquivo", &arq, baixar).unwrap();
    assert_eq!(nome, "arquivo.mp4");
    assert_eq!(
        std::fs::read(dir.path().join("g/000002-arquivo/arquivo.mp4")).unwrap(),
        b
    );
    let faixa = falso
        .est()
        .reqs
        .iter()
        .filter_map(|r| r.cab.get("range").cloned())
        .collect::<Vec<_>>();
    assert_eq!(faixa, [format!("bytes={ja}-")], "só a retomada pede Range");
}

#[test]
fn gateway_que_ignora_o_range_manda_tudo_e_o_dag_recomeca_do_zero() {
    let falso = Falso::iniciar();
    let b = conteudo(50_000);
    falso.enviar_arquivo(ID, "a.webp", "image/webp", &b, None, None);
    falso.est().cortar_arquivo_em = Some(10_000);
    let c = cliente(&falso);
    let e = c.proximo_envio(CURTO).unwrap().unwrap();
    let arq = e.arquivo.clone().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let pasta = PastaDosGuardados::abrir(&dir.path().join("g")).unwrap();
    let baixar = |d: &mut dag_guardados::ArquivoEmGravacao| {
        c.baixar_arquivo(ID, d)
            .map_err(|x| ErroGuardados::Fonte(x.to_string()))
    };
    assert!(gravar_arquivo_do_envio(&pasta, "000003-arquivo", &arq, baixar).is_err());
    falso.est().ignorar_range = true;
    let nome = gravar_arquivo_do_envio(&pasta, "000003-arquivo", &arq, baixar).unwrap();
    assert_eq!(nome, "arquivo.webp");
    assert_eq!(
        std::fs::read(dir.path().join("g/000003-arquivo/arquivo.webp")).unwrap(),
        b
    );
}

#[test]
fn fonte_gateway_entrega_o_arquivo_como_fonte_de_envios() {
    let falso = Falso::iniciar();
    let b = conteudo(4096);
    falso.enviar_arquivo(ID, "nota.png", "image/png", &b, Some("total 99"), None);
    let dir = tempfile::tempdir().unwrap();
    let catalogo = dir.path().join("catalogo.sqlite");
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
    let hub = Arc::new(Hub::abrir(&catalogo, Arc::new(CofreDeTeste(true))));
    let mut fonte = FonteGateway::nova(hub, CURTO);
    let lote = fonte.proximos(5).unwrap();
    assert_eq!(lote.len(), 1);
    let arq = lote[0].arquivo.clone().unwrap();
    let pasta = PastaDosGuardados::abrir(&dir.path().join("g")).unwrap();
    let nome = gravar_arquivo_do_envio(&pasta, "000004-arquivo", &arq, |d| {
        fonte.baixar_arquivo(&lote[0].id, d)
    })
    .unwrap();
    assert_eq!(nome, "arquivo.png");
    fonte.confirmar(&[lote[0].id.clone()]).unwrap();
    assert_eq!(falso.estado_do_envio(ID).unwrap().0, "confirmed");
}
