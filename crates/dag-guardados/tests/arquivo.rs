//! Guardado de arquivo (foto, PDF, vídeo) e metadados completos da plataforma (ADR 0017), sem
//! rede: yt-dlp, transcrição e extrator de PDF falsos em memória, fonte de Envios em memória.
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use dag_core::{ArquivoGuardado, EstadoExtracao, EstadoGuardado, EstadoTranscricao, OrigemAchado};
use dag_guardados::baixador::{Baixador, ErroDownload, MidiaBaixada, PedidoDownload};
use dag_guardados::transcritor::{ErroTranscricao, Transcricao, Transcritor};
use dag_guardados::{Config, Dependencias, Envio, ExtratorDeTexto, FonteEmMemoria, Servico};
use dag_store::Catalogo;
use dag_store::guardados as db;
use dag_store::guardados::{MetadadosMidia, SegmentoTranscricao};
use sha2::{Digest, Sha256};

const T0: i64 = 2_000_000;

fn sha(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

fn arq(nome: &str, mime: &str, b: &[u8]) -> ArquivoGuardado {
    ArquivoGuardado {
        nome: nome.into(),
        mime: mime.into(),
        tamanho: b.len() as u64,
        sha256: sha(b),
    }
}

fn envio(id: &str, a: Option<ArquivoGuardado>) -> Envio {
    Envio {
        id: id.into(),
        arquivo: a,
        ..Envio::default()
    }
}

// ------------------------------------------------------------------------------ falsos

/// yt-dlp falso: escreve uma mídia e o `midia.info.json` que o teste mandar.
struct BaixadorFalso {
    info: String,
}

impl Baixador for BaixadorFalso {
    fn baixar(&self, p: &PedidoDownload<'_>) -> Result<MidiaBaixada, ErroDownload> {
        std::fs::write(p.destino.join("midia.mp4"), b"VIDEO").unwrap();
        std::fs::write(p.destino.join("midia.info.json"), &self.info).unwrap();
        Ok(MidiaBaixada {
            arquivo: "midia.mp4".into(),
            meta: MetadadosMidia::default(),
        })
    }
}

struct TranscritorFalso;
impl Transcritor for TranscritorFalso {
    fn transcrever(&self, midia: &Path) -> Result<Transcricao, ErroTranscricao> {
        assert!(midia.ends_with("arquivo.mp4"), "{midia:?}");
        Ok(Transcricao {
            idioma: Some("pt".into()),
            segmentos: vec![SegmentoTranscricao {
                inicio_s: 12.0,
                fim_s: 15.0,
                texto: "o tombamento da curva fechada".into(),
            }],
        })
    }
}

struct ExtratorFalso(Result<String, String>);
impl ExtratorDeTexto for ExtratorFalso {
    fn extrair(&self, pdf: &Path) -> Result<String, String> {
        assert!(pdf.ends_with("arquivo.pdf"), "{pdf:?}");
        self.0.clone()
    }
}

struct Cenario {
    mundo: tempfile::TempDir,
    cat: Catalogo,
    cfg: Config,
}

impl Cenario {
    fn novo() -> Self {
        let mundo = tempfile::tempdir().unwrap();
        let cfg = Config {
            pasta: Some(mundo.path().join("g").to_string_lossy().into_owned()),
            ..Config::default()
        };
        Self {
            mundo,
            cat: Catalogo::em_memoria().unwrap(),
            cfg,
        }
    }

    fn conn(&self) -> &rusqlite::Connection {
        self.cat.armazem().conexao()
    }

    fn servico(&self, info: &str, transcrever: bool, pdf: Result<String, String>) -> Servico<'_> {
        let deps = Dependencias {
            baixador: Arc::new(BaixadorFalso { info: info.into() }),
            transcritor: transcrever.then(|| Arc::new(TranscritorFalso) as Arc<dyn Transcritor>),
            sugestor: None,
            cifrador: None,
            lixeira: None,
        };
        Servico::novo(self.conn(), self.cfg.clone(), deps)
            .unwrap()
            .com_extrator(Arc::new(ExtratorFalso(pdf)))
    }

    fn pasta(&self) -> PathBuf {
        self.mundo.path().join("g")
    }
}

fn achados(c: &Cenario, termo: &str) -> Vec<(i64, OrigemAchado)> {
    db::buscar(c.conn(), termo, 50)
        .unwrap()
        .into_iter()
        .map(|a| (a.guardado_id, a.origem))
        .collect()
}

// ------------------------------------------------------------------- Guardado de arquivo

#[test]
fn pdf_enviado_e_gravado_conferido_extraido_e_indexado() {
    let c = Cenario::novo();
    let bytes = b"%PDF-1.7 conteudo do contrato".to_vec();
    let a = arq("contrato.pdf", "application/pdf", &bytes);
    let mut fonte = FonteEmMemoria::novo(vec![envio("share-pdf-000000001", Some(a.clone()))])
        .com_arquivo("share-pdf-000000001", bytes.clone());
    let s = c.servico(
        "{}",
        false,
        Ok("Cláusula primeira\u{c}Foro da comarca de Campinas".into()),
    );

    let r = s.ingerir(&mut fonte, T0).unwrap();
    assert_eq!((r.novos, r.adiados, r.rejeitados), (1, 0, 0));
    assert_eq!(
        fonte.confirmados(),
        ["share-pdf-000000001"],
        "ack só depois de gravar"
    );
    let gravado = c.pasta().join("000001-arquivo/arquivo.pdf");
    assert_eq!(std::fs::read(&gravado).unwrap(), bytes);
    assert!(!c.pasta().join("000001-arquivo/.arquivo.parcial").exists());

    let g = db::obter(c.conn(), 1).unwrap().unwrap();
    assert_eq!(g.arquivo.as_ref(), Some(&a));
    assert_eq!(g.estado, EstadoGuardado::ComMidia);
    assert_eq!(g.midia.as_deref(), Some("arquivo.pdf"));
    assert_eq!(g.titulo.as_deref(), Some("contrato.pdf"));
    assert_eq!(g.plataforma, "arquivo");
    assert_eq!(g.extracao, EstadoExtracao::Pendente);
    assert_eq!(g.transcricao, EstadoTranscricao::SemMidia);

    // Não entra na fila de download (não é link) e o texto só entra no `Processar`.
    let p = s.processar(T0 + 1, 10).unwrap();
    assert_eq!(
        (p.baixados, p.falhas_download, p.textos_extraidos),
        (0, 0, 1)
    );
    assert_eq!(
        achados(&c, "comarca campinas"),
        [(1, OrigemAchado::Documento)]
    );
    assert_eq!(achados(&c, "contrato"), [(1, OrigemAchado::Titulo)]);
    assert_eq!(
        db::obter(c.conn(), 1).unwrap().unwrap().extracao,
        EstadoExtracao::Pronta
    );
    // Segunda passada: nada a refazer.
    assert_eq!(s.processar(T0 + 2, 10).unwrap().textos_extraidos, 0);
    let meta = std::fs::read_to_string(c.pasta().join("000001-arquivo/metadados.json")).unwrap();
    assert!(meta.contains("contrato.pdf") && meta.contains("\"extracao\": \"pronta\""));
}

#[test]
fn pdf_ilegivel_desiste_e_retentar_reabre() {
    let c = Cenario::novo();
    let bytes = b"%PDF quebrado".to_vec();
    let mut fonte = FonteEmMemoria::novo(vec![envio(
        "share-pdf-000000002",
        Some(arq("x.pdf", "application/pdf", &bytes)),
    )])
    .com_arquivo("share-pdf-000000002", bytes);
    let ruim = c.servico("{}", false, Err("o pdftotext falhou: Syntax Error".into()));
    ruim.ingerir(&mut fonte, T0).unwrap();
    assert_eq!(ruim.processar(T0, 10).unwrap().falhas_extracao, 1);
    assert_eq!(info_extracao(&c), EstadoExtracao::Desistiu);
    assert_eq!(
        ruim.processar(T0 + 9, 10).unwrap().falhas_extracao,
        0,
        "não insiste sozinho"
    );
    ruim.retentar(1, T0 + 10).unwrap();
    assert_eq!(info_extracao(&c), EstadoExtracao::Pendente);
    let bom = c.servico("{}", false, Ok("texto".into()));
    assert_eq!(bom.processar(T0 + 11, 10).unwrap().textos_extraidos, 1);
}

fn info_extracao(c: &Cenario) -> EstadoExtracao {
    db::obter(c.conn(), 1).unwrap().unwrap().extracao
}

#[test]
fn foto_usa_o_ocr_e_a_data_da_foto_e_nao_tem_etapa_a_fazer() {
    let c = Cenario::novo();
    let bytes = vec![0xff, 0xd8, 0xff, 0xe0, 1, 2, 3];
    let mut e = envio(
        "share-foto-00000001",
        Some(arq("IMG_1.jpg", "image/jpeg", &bytes)),
    );
    e.ocr_texto = Some("Nota fiscal 4521 Posto Ipiranga".into());
    e.capturado_em = Some(1_700_000_000);
    e.texto = "abasteci aqui".into();
    let mut fonte = FonteEmMemoria::novo(vec![e]).com_arquivo("share-foto-00000001", bytes);
    let s = c.servico("{}", true, Ok(String::new()));
    s.ingerir(&mut fonte, T0).unwrap();
    let g = db::obter(c.conn(), 1).unwrap().unwrap();
    assert_eq!(
        g.ocr_texto.as_deref(),
        Some("Nota fiscal 4521 Posto Ipiranga")
    );
    assert_eq!(g.capturado_em, Some(1_700_000_000));
    assert_eq!(g.extracao, EstadoExtracao::NaoSeAplica);
    assert_eq!(g.transcricao, EstadoTranscricao::SemMidia);
    assert!(c.pasta().join("000001-arquivo/arquivo.jpg").exists());
    assert_eq!(achados(&c, "ipiranga"), [(1, OrigemAchado::Ocr)]);
    assert_eq!(achados(&c, "abasteci"), [(1, OrigemAchado::Texto)]);
    let p = s.processar(T0 + 1, 10).unwrap();
    assert_eq!(
        (
            p.transcritos,
            p.textos_extraidos,
            p.baixados,
            p.falhas_download
        ),
        (0, 0, 0, 0)
    );
}

#[test]
fn video_enviado_entra_na_fila_da_transcricao() {
    let c = Cenario::novo();
    let bytes = b"fake-mp4-bytes".to_vec();
    let mut fonte = FonteEmMemoria::novo(vec![envio(
        "share-video-0000001",
        Some(arq("passeio.mp4", "video/mp4", &bytes)),
    )])
    .com_arquivo("share-video-0000001", bytes);
    let s = c.servico("{}", true, Ok(String::new()));
    s.ingerir(&mut fonte, T0).unwrap();
    assert_eq!(
        db::obter(c.conn(), 1).unwrap().unwrap().transcricao,
        EstadoTranscricao::Pendente
    );
    let p = s.processar(T0 + 1, 10).unwrap();
    assert_eq!((p.transcritos, p.falhas_transcricao), (1, 0));
    let achado = db::buscar(c.conn(), "tombamento curva", 5).unwrap();
    assert_eq!(achado[0].origem, OrigemAchado::Transcricao);
    assert_eq!(achado[0].instante_s, Some(12.0));
}

#[test]
fn queda_no_meio_deixa_o_parcial_sem_confirmar_e_a_reentrega_retoma() {
    let c = Cenario::novo();
    let bytes: Vec<u8> = (0..=255u8).cycle().take(5000).collect();
    let a = arq("grande.mp4", "video/mp4", &bytes);
    let mut fonte = FonteEmMemoria::novo(vec![envio("share-queda-0000001", Some(a))])
        .com_arquivo("share-queda-0000001", bytes.clone());
    fonte.cair_depois_de(1234);
    let s = c.servico("{}", false, Ok(String::new()));
    let r = s.ingerir(&mut fonte, T0).unwrap();
    assert_eq!((r.novos, r.adiados), (0, 1));
    assert!(
        fonte.confirmados().is_empty(),
        "sem ack: o Gateway entrega de novo"
    );
    let sub = c.pasta().join("000001-arquivo");
    assert_eq!(
        std::fs::metadata(sub.join(".arquivo.parcial"))
            .unwrap()
            .len(),
        1234
    );
    assert!(!sub.join("arquivo.mp4").exists());
    assert_eq!(
        db::obter(c.conn(), 1).unwrap().unwrap().estado,
        EstadoGuardado::Pendente,
        "sem arquivo ainda"
    );

    // A reentrega retoma de onde parou e fecha.
    let r = s.ingerir(&mut fonte, T0 + 300).unwrap();
    assert_eq!((r.repetidos, r.adiados), (1, 0));
    assert_eq!(std::fs::read(sub.join("arquivo.mp4")).unwrap(), bytes);
    assert_eq!(fonte.confirmados(), ["share-queda-0000001"]);
}

#[test]
fn conteudo_diferente_do_declarado_nao_vira_arquivo_nem_e_confirmado() {
    let c = Cenario::novo();
    let bom = b"conteudo certo".to_vec();
    let a = arq("a.pdf", "application/pdf", &bom);
    let mut fonte = FonteEmMemoria::novo(vec![envio("share-sha-00000001", Some(a))])
        .com_arquivo("share-sha-00000001", b"conteudo ERRO!".to_vec());
    let s = c.servico("{}", false, Ok(String::new()));
    let r = s.ingerir(&mut fonte, T0).unwrap();
    assert_eq!(r.adiados, 1);
    assert!(fonte.confirmados().is_empty() && fonte.rejeitados().is_empty());
    assert!(!c.pasta().join("000001-arquivo/arquivo.pdf").exists());
}

#[test]
fn tipo_nao_aceito_e_recusado_com_motivo_e_nao_cria_guardado() {
    let c = Cenario::novo();
    let b = b"#!/bin/sh".to_vec();
    let mut fonte = FonteEmMemoria::novo(vec![envio(
        "share-sh-000000001",
        Some(arq("x.sh", "application/x-sh", &b)),
    )])
    .com_arquivo("share-sh-000000001", b);
    let s = c.servico("{}", false, Ok(String::new()));
    let r = s.ingerir(&mut fonte, T0).unwrap();
    assert_eq!(r.rejeitados, 1);
    assert!(fonte.rejeitados()[0].1.contains("não aceito"));
    assert!(db::listar(c.conn(), None, None, 10).unwrap().is_empty());
}

#[test]
fn reentrega_nao_baixa_de_novo_e_mesmo_arquivo_e_um_guardado_so() {
    let c = Cenario::novo();
    let bytes = b"mesmo conteudo".to_vec();
    let a = arq("a.png", "image/png", &bytes);
    let mut fonte = FonteEmMemoria::novo(vec![envio("share-dup-00000001", Some(a.clone()))])
        .com_arquivo("share-dup-00000001", bytes.clone());
    let s = c.servico("{}", false, Ok(String::new()));
    s.ingerir(&mut fonte, T0).unwrap();

    // Reentrega do mesmo Envio, agora sem bytes na fonte: nada muda e confirma.
    let mut sem_bytes = FonteEmMemoria::novo(vec![envio("share-dup-00000001", Some(a.clone()))]);
    let r = s.ingerir(&mut sem_bytes, T0 + 300).unwrap();
    assert_eq!((r.repetidos, r.adiados), (1, 0));

    // Outro Envio com o mesmo conteúdo e outra nota: o mesmo Guardado, texto somado.
    let mut outro = envio("share-dup-00000002", Some(a));
    outro.texto = "de novo".into();
    let mut f2 = FonteEmMemoria::novo(vec![outro]);
    let r = s.ingerir(&mut f2, T0 + 400).unwrap();
    assert_eq!((r.novos, r.repetidos, r.adiados), (0, 1, 0));
    assert_eq!(db::listar(c.conn(), None, None, 10).unwrap().len(), 1);
    assert_eq!(db::obter(c.conn(), 1).unwrap().unwrap().texto, "de novo");
}

// ------------------------------------------------------------------- metadados completos

const INFO: &str = r#"{
    "id": "abc123", "title": "Corrida histórica", "uploader": "Canal F1",
    "uploader_id": "@canalf1", "channel": "Canal F1 Oficial", "channel_id": "UC123",
    "channel_url": "https://www.youtube.com/channel/UC123",
    "description": "A volta decisiva em Monza #Monza", "tags": ["Fórmula 1", "ferrari"],
    "view_count": 1500, "like_count": 90, "comment_count": 12, "duration": 125.5,
    "timestamp": 1706700000, "extractor_key": "Youtube",
    "subtitles": {"pt": [{"ext": "vtt"}]}, "automatic_captions": {"en": [{"ext": "vtt"}]}
}"#;

#[test]
fn download_grava_autor_descricao_hashtags_contagens_legendas_e_indexa() {
    let c = Cenario::novo();
    let s = c.servico(INFO, false, Ok(String::new()));
    let id = s
        .adicionar("https://www.youtube.com/watch?v=abc123", "", &[], None, T0)
        .unwrap()
        .id;
    assert_eq!(s.processar(T0, 5).unwrap().baixados, 1);
    let g = db::obter(c.conn(), id).unwrap().unwrap();
    let d = g.detalhes.unwrap();
    let a = d.autor.unwrap();
    assert_eq!(a.nome.as_deref(), Some("Canal F1"));
    assert_eq!(a.usuario.as_deref(), Some("@canalf1"));
    assert_eq!(a.canal.as_deref(), Some("Canal F1 Oficial"));
    assert_eq!(
        a.canal_url.as_deref(),
        Some("https://www.youtube.com/channel/UC123")
    );
    assert_eq!(
        d.descricao.as_deref(),
        Some("A volta decisiva em Monza #Monza")
    );
    assert_eq!(d.hashtags, ["ferrari", "fórmula 1", "monza"]);
    assert_eq!(d.id_plataforma.as_deref(), Some("abc123"));
    assert_eq!(
        (d.visualizacoes, d.curtidas, d.comentarios),
        (Some(1500), Some(90), Some(12))
    );
    assert_eq!(d.legendas.len(), 2);
    assert_eq!(g.data_envio, Some(1_706_700_000));
    assert_eq!(g.plataforma, "youtube");

    // Busca por Autor, canal, @, descrição e hashtag, sem acento nem maiúsculas.
    assert_eq!(achados(&c, "canalf1"), [(id, OrigemAchado::Autor)]);
    assert_eq!(achados(&c, "oficial"), [(id, OrigemAchado::Autor)]);
    assert_eq!(achados(&c, "decisiva"), [(id, OrigemAchado::Descricao)]);
    assert_eq!(achados(&c, "FORMULA"), [(id, OrigemAchado::Hashtags)]);
    let meta = std::fs::read_to_string(c.pasta().join("000001-youtube/metadados.json")).unwrap();
    assert!(meta.contains("UC123") && meta.contains("ferrari"));
}

#[test]
fn reprocessar_preenche_os_ja_baixados_e_e_idempotente() {
    let c = Cenario::novo();
    // Dois Guardados baixados "antes" desta versão: só o midia.info.json existe na subpasta.
    let s = c.servico("{}", false, Ok(String::new()));
    let a = s
        .adicionar("https://www.youtube.com/watch?v=um", "", &[], None, T0)
        .unwrap()
        .id;
    let b = s
        .adicionar("https://www.youtube.com/watch?v=dois", "", &[], None, T0)
        .unwrap()
        .id;
    assert_eq!(s.processar(T0, 5).unwrap().baixados, 2);
    for sub in ["000001-youtube", "000002-youtube"] {
        std::fs::write(c.pasta().join(sub).join("midia.info.json"), INFO).unwrap();
    }
    c.conn()
        .execute(
            "UPDATE guardados SET info_lido_em = NULL, descricao = NULL, autor_id = NULL",
            [],
        )
        .unwrap();
    c.conn()
        .execute("DELETE FROM guardado_hashtags", [])
        .unwrap();
    assert!(db::obter(c.conn(), a).unwrap().unwrap().detalhes.is_none());
    let fila = db::contar_fila(c.conn(), T0, false, false, false, false).unwrap();
    assert_eq!((fila.metadados_pendentes, fila.prontos_agora), (2, 2));

    assert_eq!(s.reprocessar_metadados(100, false, T0 + 5).unwrap(), 2);
    let linhas = |t: &str| -> i64 {
        c.conn()
            .query_row(&format!("SELECT COUNT(*) FROM {t}"), [], |l| l.get(0))
            .unwrap()
    };
    let (autores, hashtags, legendas, fts) = (
        linhas("guardados_autores"),
        linhas("guardado_hashtags"),
        linhas("guardado_legendas"),
        linhas("guardados_fts"),
    );
    assert_eq!(autores, 1, "o mesmo canal é um Autor só");
    for id in [a, b] {
        let d = db::obter(c.conn(), id).unwrap().unwrap().detalhes.unwrap();
        assert_eq!(d.autor.unwrap().id, 1);
    }
    // Sem `todos`, uma segunda passada não encontra mais nada; com `todos` refaz sem duplicar.
    assert_eq!(s.reprocessar_metadados(100, false, T0 + 6).unwrap(), 0);
    assert_eq!(s.reprocessar_metadados(100, true, T0 + 7).unwrap(), 2);
    assert_eq!(
        (
            linhas("guardados_autores"),
            linhas("guardado_hashtags"),
            linhas("guardado_legendas"),
            linhas("guardados_fts")
        ),
        (autores, hashtags, legendas, fts)
    );
    assert_eq!(
        db::contar_fila(c.conn(), T0, false, false, false, false)
            .unwrap()
            .metadados_pendentes,
        0
    );
}

#[test]
fn info_ausente_ou_ilegivel_nao_trava_o_reprocessamento() {
    let c = Cenario::novo();
    let s = c.servico("nao e json", false, Ok(String::new()));
    let id = s
        .adicionar("https://www.youtube.com/watch?v=x", "", &[], None, T0)
        .unwrap()
        .id;
    assert_eq!(s.processar(T0, 5).unwrap().baixados, 1);
    let g = db::obter(c.conn(), id).unwrap().unwrap();
    assert!(g.detalhes.is_none(), "info ilegível: nada inventado");
    assert_eq!(s.reprocessar_metadados(10, false, T0 + 1).unwrap(), 0);
    assert_eq!(
        db::contar_fila(c.conn(), T0, false, false, false, false)
            .unwrap()
            .metadados_pendentes,
        0
    );
}
