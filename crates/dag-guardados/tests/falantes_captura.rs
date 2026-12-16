//! Falantes e Captura da Página (ADR 0015) com falsos: baixador, transcritor, serviço de
//! diarização e navegador em memória, sem rede nem Chrome.
#![allow(clippy::unwrap_used)]

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};

use dag_core::{CausaFalha, OrigemAchado};
use dag_guardados::baixador::{MidiaBaixada, PedidoDownload};
use dag_guardados::capturador::{Captura, ImagemCapturada};
use dag_guardados::diarizador::{Diarizacao, TrechoDeFalante};
use dag_guardados::transcritor::Transcricao;
use dag_guardados::{
    Baixador, Capturador, Cifrador, Config, Dependencias, Diarizador, ErroCaptura, ErroDiarizacao,
    ErroDownload, ErroTranscricao, Estagios, Servico, Transcritor,
};
use dag_store::Catalogo;
use dag_store::guardados as db;
use dag_store::guardados::{MetadadosMidia, SegmentoTranscricao};
use dag_store::guardados_falantes as vozes;

const T0: i64 = 1_000_000;
const HORA: i64 = 3600;

// ------------------------------------------------------------------------------------ falsos

/// Baixa sem baixar nada: devolve `midia.mp4` e guarda o que recebeu de cookies.
#[derive(Default)]
struct BaixadorFalso {
    falha_por_login: bool,
    cookies_recebidos: Mutex<Vec<Option<String>>>,
}
impl Baixador for BaixadorFalso {
    fn baixar(&self, p: &PedidoDownload<'_>) -> Result<MidiaBaixada, ErroDownload> {
        self.cookies_recebidos
            .lock()
            .unwrap()
            .push(p.cookies.map(str::to_string));
        if self.falha_por_login {
            return Err(ErroDownload {
                causa: CausaFalha::Login,
                mensagem: "login".into(),
            });
        }
        Ok(MidiaBaixada {
            arquivo: "midia.mp4".into(),
            meta: MetadadosMidia::default(),
        })
    }
}

struct TranscritorFalso;
impl Transcritor for TranscritorFalso {
    fn transcrever(&self, _: &Path) -> Result<Transcricao, ErroTranscricao> {
        let s = |a: f64, b: f64, t: &str| SegmentoTranscricao {
            inicio_s: a,
            fim_s: b,
            texto: t.into(),
        };
        Ok(Transcricao {
            idioma: Some("pt".into()),
            segmentos: vec![
                s(0.0, 4.0, "Hoje vamos falar de automobilismo."),
                s(4.5, 9.0, "A história de Gilles Villeneuve na Ferrari."),
                s(9.5, 12.0, "Um piloto inesquecível."),
            ],
        })
    }
}

/// Serviço de diarização falso: cada chamada devolve a próxima resposta da fila.
struct DiarizadorFalso {
    respostas: Mutex<VecDeque<Result<Diarizacao, ErroDiarizacao>>>,
    chamadas: Mutex<u32>,
}
impl DiarizadorFalso {
    fn com(r: Vec<Result<Diarizacao, ErroDiarizacao>>) -> Arc<Self> {
        Arc::new(Self {
            respostas: Mutex::new(r.into()),
            chamadas: Mutex::new(0),
        })
    }
}
impl Diarizador for DiarizadorFalso {
    fn diarizar(&self, _: &Path) -> Result<Diarizacao, ErroDiarizacao> {
        *self.chamadas.lock().unwrap() += 1;
        self.respostas
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err(ErroDiarizacao("sem resposta preparada".into())))
    }
}

/// Duas vozes: A fala os dois primeiros segmentos; B, o último. Os vetores dizem quem é quem.
fn conversa(voz_a: [f32; 3], voz_b: [f32; 3]) -> Diarizacao {
    let t = |a: f64, b: f64, f: &str| TrechoDeFalante {
        inicio_s: a,
        fim_s: b,
        falante: f.into(),
    };
    Diarizacao {
        trechos: vec![t(0.0, 9.0, "SPEAKER_00"), t(9.2, 12.0, "SPEAKER_01")],
        vozes: vec![
            ("SPEAKER_00".into(), voz_a.to_vec()),
            ("SPEAKER_01".into(), voz_b.to_vec()),
        ],
    }
}

#[derive(Default)]
struct CapturadorFalso {
    resposta: Mutex<VecDeque<Result<Captura, ErroCaptura>>>,
    urls: Mutex<Vec<String>>,
    cookies_instagram: Mutex<Option<String>>,
}
impl Capturador for CapturadorFalso {
    fn capturar(&self, url: &str) -> Result<Captura, ErroCaptura> {
        self.urls.lock().unwrap().push(url.to_string());
        self.resposta
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err(ErroCaptura::Falhou("sem resposta preparada".into())))
    }
    fn cookies_do_perfil(&self, plataforma: &str) -> Result<Option<String>, ErroCaptura> {
        Ok(if plataforma == "instagram" {
            self.cookies_instagram.lock().unwrap().clone()
        } else {
            None
        })
    }
}

fn captura_do_post() -> Captura {
    Captura {
        titulo: Some("Post do Fulano".into()),
        texto: "Legenda: a pole histórica de Gilles em Zolder".into(),
        html: "<html><body>Legenda</body></html>".into(),
        comentarios: vec!["Que máquina!".into(), "Inesquecível, zolder 1979".into()],
        imagem_da_pagina: Some(vec![0x89, b'P', b'N', b'G']),
        imagens: vec![
            ImagemCapturada {
                extensao: "jpg".into(),
                bytes: vec![1, 2, 3],
                url: "https://cdn.exemplo/a.jpg".into(),
            },
            ImagemCapturada {
                extensao: "webp".into(),
                bytes: vec![4, 5],
                url: "https://cdn.exemplo/b.webp".into(),
            },
        ],
    }
}

struct CofreFalso;
impl Cifrador for CofreFalso {
    fn disponivel(&self) -> bool {
        true
    }
    fn cifrar(&self, t: &str) -> Option<Vec<u8>> {
        Some(t.bytes().map(|b| b ^ 0x5a).collect())
    }
    fn decifrar(&self, b: &[u8]) -> Option<String> {
        String::from_utf8(b.iter().map(|b| b ^ 0x5a).collect()).ok()
    }
}

// ----------------------------------------------------------------------------------- cenário

struct Cenario {
    mundo: tempfile::TempDir,
    cat: Catalogo,
    cfg: Config,
    baixador: Arc<BaixadorFalso>,
}

impl Cenario {
    fn novo() -> Self {
        let mundo = tempfile::tempdir().unwrap();
        let cfg = Config {
            pasta: Some(
                mundo
                    .path()
                    .join("guardados")
                    .to_string_lossy()
                    .into_owned(),
            ),
            diarizacao_limiar: 0.9,
            ..Config::default()
        };
        Self {
            mundo,
            cat: Catalogo::em_memoria().unwrap(),
            cfg,
            baixador: Arc::new(BaixadorFalso::default()),
        }
    }

    fn conn(&self) -> &rusqlite::Connection {
        self.cat.armazem().conexao()
    }

    fn servico(&self, estagios: Estagios) -> Servico<'_> {
        self.servico_com(estagios, None)
    }

    fn servico_com(&self, estagios: Estagios, cifrador: Option<Arc<dyn Cifrador>>) -> Servico<'_> {
        let deps = Dependencias {
            baixador: Arc::clone(&self.baixador) as Arc<dyn Baixador>,
            transcritor: Some(Arc::new(TranscritorFalso)),
            sugestor: None,
            cifrador,
            lixeira: None,
        };
        Servico::novo(self.conn(), self.cfg.clone(), deps)
            .unwrap()
            .com_estagios(estagios)
    }

    fn pasta_de(&self, id: i64, plataforma: &str) -> std::path::PathBuf {
        self.mundo
            .path()
            .join("guardados")
            .join(format!("{id:06}-{plataforma}"))
    }
}

fn so_diarizador(d: &Arc<DiarizadorFalso>) -> Estagios {
    Estagios {
        diarizador: Some(Arc::clone(d) as Arc<dyn Diarizador>),
        capturador: None,
    }
}

fn so_capturador(c: &Arc<CapturadorFalso>) -> Estagios {
    Estagios {
        diarizador: None,
        capturador: Some(Arc::clone(c) as Arc<dyn Capturador>),
    }
}

// ------------------------------------------------------------------------------- Falantes

#[test]
fn separa_as_vozes_numera_na_ordem_e_o_nome_entra_na_busca() {
    let c = Cenario::novo();
    let d = DiarizadorFalso::com(vec![Ok(conversa([1.0, 0.0, 0.0], [0.0, 1.0, 0.0]))]);
    let s = c.servico(so_diarizador(&d));
    let id = s
        .adicionar("https://youtu.be/aaa", "", &[], None, T0)
        .unwrap()
        .id;
    let r = s.processar(T0, 10).unwrap();
    assert_eq!(
        (r.baixados, r.transcritos, r.falantes_separados),
        (1, 1, 1),
        "{r:?}"
    );

    let (estado, f) = s.falantes(id).unwrap();
    assert_eq!(estado, "pronta");
    assert_eq!(f.len(), 2);
    assert_eq!((f[0].rotulo.as_str(), f[0].trechos), ("Falante 1", 2));
    assert_eq!((f[1].rotulo.as_str(), f[1].trechos), ("Falante 2", 1));
    assert!(f.iter().all(|x| x.nome.is_none()));

    // Sem nome, o rótulo já entra no índice; o instante é o do segmento.
    let a = db::buscar(c.conn(), "Falante 2 piloto", 10).unwrap();
    assert_eq!(a.len(), 1, "{a:?}");
    assert_eq!(a[0].origem, OrigemAchado::Transcricao);
    assert_eq!(a[0].instante_s, Some(9.5));
    assert!(
        db::buscar(c.conn(), "Falante 2 Ferrari", 10)
            .unwrap()
            .is_empty()
    );

    // Nomear: "o que Fulano falou".
    s.nomear_falante(id, "Falante 1", "  Ana   Souza ", T0)
        .unwrap();
    assert!(
        db::buscar(c.conn(), "Falante 1 Ferrari", 10)
            .unwrap()
            .is_empty()
    );
    let a = db::buscar(c.conn(), "ana souza ferrari", 10).unwrap();
    assert_eq!(a.len(), 1, "{a:?}");
    assert_eq!(a[0].instante_s, Some(4.5));
    assert!(db::buscar(c.conn(), "ana piloto", 10).unwrap().is_empty());
    assert!(matches!(
        s.nomear_falante(id, "Falante 9", "Ninguém", T0),
        Err(dag_guardados::ErroGuardados::Invalido(_))
    ));

    // Os arquivos da subpasta acompanham.
    let dir = c.pasta_de(id, "youtube");
    let txt = std::fs::read_to_string(dir.join("transcricao.txt")).unwrap();
    assert!(txt.contains("[00:00:04] Ana Souza: A história"), "{txt}");
    assert!(txt.contains("[00:00:09] Falante 2: Um piloto"), "{txt}");
    let json: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("transcricao.json")).unwrap())
            .unwrap();
    assert_eq!(json[1]["falante"], "Falante 1");
    assert_eq!(json[1]["nome"], "Ana Souza");
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("metadados.json")).unwrap())
            .unwrap();
    assert_eq!(meta["falantes"][0]["nome"], "Ana Souza");

    // Tirar o nome volta ao rótulo.
    s.nomear_falante(id, "Falante 1", "", T0).unwrap();
    assert_eq!(
        db::buscar(c.conn(), "falante 1 ferrari", 10).unwrap().len(),
        1
    );
}

#[test]
fn voz_nomeada_gera_falante_sugerido_em_guardado_novo_e_recusado_nao_volta() {
    let mut c = Cenario::novo();
    c.cfg.diarizacao_limiar = 0.95;
    let d = DiarizadorFalso::com(vec![
        Ok(conversa([1.0, 0.0, 0.0], [0.0, 1.0, 0.0])),
        // B: o primeiro falante é a Ana (quase igual), o segundo é outra voz.
        Ok(conversa([0.99, 0.05, 0.0], [0.0, 0.0, 1.0])),
    ]);
    let s = c.servico(so_diarizador(&d));
    let a = s
        .adicionar("https://youtu.be/aaa", "", &[], None, T0)
        .unwrap()
        .id;
    s.processar(T0, 10).unwrap();
    s.nomear_falante(a, "Falante 1", "Ana", T0).unwrap();

    let b = s
        .adicionar("https://youtu.be/bbb", "", &[], None, T0 + 1)
        .unwrap()
        .id;
    let r = s.processar(T0 + 1, 10).unwrap();
    assert_eq!(
        (r.falantes_separados, r.falantes_sugeridos),
        (1, 1),
        "{r:?}"
    );
    let (_, f) = s.falantes(b).unwrap();
    assert_eq!(f[0].nome, None, "sugerido ainda não vale");
    assert_eq!(f[0].sugeridos.len(), 1);
    assert_eq!(f[0].sugeridos[0].nome, "Ana");
    assert!(f[0].sugeridos[0].similaridade > 0.95);
    assert!(f[1].sugeridos.is_empty(), "voz diferente não é sugerida");
    // Enquanto não aceita, o nome não aparece na busca.
    assert!(
        db::buscar(c.conn(), "ana ferrari", 10)
            .unwrap()
            .iter()
            .all(|x| x.guardado_id == a)
    );

    // Aceitar dá o nome e indexa.
    let ac = s.aceitar_falantes(b, &[], None, T0 + 2).unwrap();
    assert_eq!(ac, vec![("Falante 1".to_string(), "Ana".to_string())]);
    assert_eq!(s.falantes(b).unwrap().1[0].nome.as_deref(), Some("Ana"));
    assert!(
        db::buscar(c.conn(), "ana ferrari", 10)
            .unwrap()
            .iter()
            .any(|x| x.guardado_id == b)
    );

    // Um terceiro Guardado: recusa, e a recusa não volta nem quando outro nome força a reavaliação.
    let d3 = DiarizadorFalso::com(vec![Ok(conversa([1.0, 0.02, 0.0], [0.0, 0.0, 1.0]))]);
    let s3 = c.servico(so_diarizador(&d3));
    let g = s3
        .adicionar("https://youtu.be/ccc", "", &[], None, T0 + 3)
        .unwrap()
        .id;
    s3.processar(T0 + 3, 10).unwrap();
    assert_eq!(s3.falantes(g).unwrap().1[0].sugeridos.len(), 1);
    let rec = s3.recusar_falantes(g, &[], None, T0 + 4).unwrap();
    assert_eq!(rec.len(), 1);
    assert!(s3.falantes(g).unwrap().1[0].sugeridos.is_empty());
    s3.nomear_falante(a, "Falante 2", "Beto", T0 + 5).unwrap();
    let r = s3.processar(T0 + 6, 10).unwrap();
    assert_eq!(r.falantes_sugeridos, 0, "{r:?}");
    assert!(s3.falantes(g).unwrap().1[0].sugeridos.is_empty());
    assert_eq!(s3.falantes(g).unwrap().1[0].nome, None);
    assert!(
        s3.falantes_sugeridos(10)
            .unwrap()
            .iter()
            .all(|x| x.guardado_id != g)
    );
}

#[test]
fn nomear_depois_propoe_nos_guardados_que_ja_estavam_prontos() {
    let c = Cenario::novo();
    let d = DiarizadorFalso::com(vec![
        Ok(conversa([1.0, 0.0, 0.0], [0.0, 1.0, 0.0])),
        Ok(conversa([1.0, 0.01, 0.0], [0.0, 0.0, 1.0])),
    ]);
    let s = c.servico(so_diarizador(&d));
    let a = s
        .adicionar("https://youtu.be/aaa", "", &[], None, T0)
        .unwrap()
        .id;
    let b = s
        .adicionar("https://youtu.be/bbb", "", &[], None, T0)
        .unwrap()
        .id;
    s.processar(T0, 10).unwrap();
    assert!(s.falantes_sugeridos(10).unwrap().is_empty());
    s.nomear_falante(a, "Falante 1", "Ana", T0).unwrap();
    let r = s.processar(T0 + 1, 10).unwrap();
    assert_eq!(r.falantes_sugeridos, 1, "{r:?}");
    let sug = s.falantes_sugeridos(10).unwrap();
    assert_eq!((sug[0].guardado_id, sug[0].nome.as_str()), (b, "Ana"));
}

#[test]
fn sem_servico_de_diarizacao_o_estagio_fica_parado_sem_erro() {
    let c = Cenario::novo();
    let s = c.servico(Estagios::default());
    let id = s
        .adicionar("https://youtu.be/aaa", "", &[], None, T0)
        .unwrap()
        .id;
    let r = s.processar(T0, 10).unwrap();
    assert_eq!((r.falantes_separados, r.falhas_falantes), (0, 0));
    let fila = db::contar_fila(c.conn(), T0, true, false, false, false).unwrap();
    assert_eq!(
        (fila.falantes_pendentes, fila.prontos_agora),
        (1, 0),
        "{fila:?}"
    );
    let (estado, f) = s.falantes(id).unwrap();
    assert_eq!((estado.as_str(), f.len()), ("pendente", 0));
    let erro: Option<String> = c
        .conn()
        .query_row(
            "SELECT falantes_erro FROM guardados WHERE id = ?1",
            [id],
            |l| l.get(0),
        )
        .unwrap();
    assert_eq!(erro, None);
    // Com o serviço configurado, o mesmo Guardado entra na fila e é trabalhado.
    let fila = db::contar_fila(c.conn(), T0, true, false, true, false).unwrap();
    assert_eq!(fila.prontos_agora, 1);
}

#[test]
fn falha_da_diarizacao_recua_desiste_e_retentar_reabre() {
    let mut c = Cenario::novo();
    c.cfg.max_tentativas_falantes = 2;
    let d = DiarizadorFalso::com(vec![
        Err(ErroDiarizacao("GPU ocupada".into())),
        Err(ErroDiarizacao("GPU ocupada".into())),
        Ok(conversa([1.0, 0.0, 0.0], [0.0, 1.0, 0.0])),
    ]);
    let s = c.servico(so_diarizador(&d));
    let id = s
        .adicionar("https://youtu.be/aaa", "", &[], None, T0)
        .unwrap()
        .id;
    let r = s.processar(T0, 10).unwrap();
    assert_eq!(r.falhas_falantes, 1);
    // Ainda dentro da espera: nada acontece.
    assert_eq!(s.processar(T0 + 60, 10).unwrap().falhas_falantes, 0);
    assert_eq!(*d.chamadas.lock().unwrap(), 1);
    // Vencida a espera, a segunda falha esgota as tentativas.
    let r = s.processar(T0 + HORA + 1, 10).unwrap();
    assert_eq!(r.falhas_falantes, 1);
    assert_eq!(s.falantes(id).unwrap().0, "desistiu");
    assert_eq!(s.processar(T0 + 40 * HORA, 10).unwrap().falhas_falantes, 0);
    // `retentar` reabre.
    s.retentar(id, T0 + 41 * HORA).unwrap();
    let r = s.processar(T0 + 41 * HORA, 10).unwrap();
    assert_eq!(r.falantes_separados, 1);
    assert_eq!(s.falantes(id).unwrap().0, "pronta");
}

#[test]
fn chave_pausada_congela_falantes_e_captura() {
    let c = Cenario::novo();
    let d = DiarizadorFalso::com(vec![Ok(conversa([1.0, 0.0, 0.0], [0.0, 1.0, 0.0]))]);
    let cap = Arc::new(CapturadorFalso::default());
    let s = c.servico(Estagios {
        diarizador: Some(Arc::clone(&d) as Arc<dyn Diarizador>),
        capturador: Some(Arc::clone(&cap) as Arc<dyn Capturador>),
    });
    s.adicionar("https://youtu.be/aaa", "", &[], None, T0)
        .unwrap();
    db::definir_chave(c.conn(), "guardados", true).unwrap();
    let r = s.processar(T0, 10).unwrap();
    assert!(r.pausado);
    assert_eq!(*d.chamadas.lock().unwrap(), 0);
    assert!(cap.urls.lock().unwrap().is_empty());
}

#[test]
fn nova_transcricao_descarta_os_falantes_antigos() {
    let c = Cenario::novo();
    let d = DiarizadorFalso::com(vec![Ok(conversa([1.0, 0.0, 0.0], [0.0, 1.0, 0.0]))]);
    let s = c.servico(so_diarizador(&d));
    let id = s
        .adicionar("https://youtu.be/aaa", "", &[], None, T0)
        .unwrap()
        .id;
    s.processar(T0, 10).unwrap();
    s.nomear_falante(id, "Falante 1", "Ana", T0).unwrap();
    let segs = db::segmentos(c.conn(), id).unwrap();
    db::gravar_transcricao(c.conn(), id, Some("pt"), &segs).unwrap();
    assert_eq!(s.falantes(id).unwrap(), ("pendente".to_string(), vec![]));
    assert!(db::buscar(c.conn(), "ana ferrari", 10).unwrap().is_empty());
    assert_eq!(db::buscar(c.conn(), "gilles ferrari", 10).unwrap().len(), 1);
    assert_eq!(
        vozes::estado_falantes(c.conn(), id).unwrap().as_deref(),
        Some("pendente")
    );
}

// -------------------------------------------------------------------------------- Captura

#[test]
fn captura_grava_na_subpasta_indexa_o_texto_e_vale_para_link_sem_video() {
    let mut c = Cenario::novo();
    c.baixador = Arc::new(BaixadorFalso {
        falha_por_login: true,
        ..BaixadorFalso::default()
    });
    let cap = Arc::new(CapturadorFalso::default());
    cap.resposta
        .lock()
        .unwrap()
        .push_back(Ok(captura_do_post()));
    let s = c.servico(so_capturador(&cap));
    let id = s
        .adicionar(
            "https://www.instagram.com/p/abc123/",
            "foto da pole",
            &[],
            None,
            T0,
        )
        .unwrap()
        .id;
    let r = s.processar(T0, 10).unwrap();
    // O download falhou por login, mas a Captura sai: ela vale para todo link.
    assert_eq!(
        (r.falhas_download, r.capturas, r.falhas_captura),
        (1, 1, 0),
        "{r:?}"
    );
    assert_eq!(
        *cap.urls.lock().unwrap(),
        vec!["https://www.instagram.com/p/abc123/"]
    );

    let dir = c.pasta_de(id, "instagram");
    assert_eq!(
        std::fs::read(dir.join("captura.png")).unwrap(),
        [0x89, b'P', b'N', b'G']
    );
    assert!(
        std::fs::read_to_string(dir.join("captura.html"))
            .unwrap()
            .contains("<body>")
    );
    let txt = std::fs::read_to_string(dir.join("captura.txt")).unwrap();
    assert!(
        txt.contains("Título: Post do Fulano") && txt.contains("pole histórica"),
        "{txt}"
    );
    let com = std::fs::read_to_string(dir.join("comentarios.txt")).unwrap();
    assert!(com.contains("Que máquina!") && com.contains("---"), "{com}");
    assert_eq!(std::fs::read(dir.join("imagem-01.jpg")).unwrap(), [1, 2, 3]);
    assert_eq!(std::fs::read(dir.join("imagem-02.webp")).unwrap(), [4, 5]);

    let info = s.captura(id).unwrap();
    assert_eq!((info.estado.as_str(), info.imagens), ("pronta", 2));
    assert_eq!(info.titulo_da_pagina.as_deref(), Some("Post do Fulano"));

    // O texto capturado e os comentários entram no índice.
    for termo in ["zolder", "pole histórica", "Que máquina"] {
        let a = db::buscar(c.conn(), termo, 10).unwrap();
        assert!(
            a.iter()
                .any(|x| x.guardado_id == id && x.origem == OrigemAchado::Pagina),
            "{termo}: {a:?}"
        );
    }
    // Mexer em Tags não derruba o texto da página do índice.
    s.adicionar_tags(id, &["f1".into()]).unwrap();
    assert!(!db::buscar(c.conn(), "zolder", 10).unwrap().is_empty());
    let meta: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("metadados.json")).unwrap())
            .unwrap();
    assert_eq!(meta["captura"]["estado"], "pronta");

    // Já capturado: não captura de novo.
    assert_eq!(s.processar(T0 + 1, 10).unwrap().capturas, 0);
}

#[test]
fn sem_navegador_a_captura_fica_pendente_sem_erro_e_nao_conta_tentativa() {
    let c = Cenario::novo();
    let cap = Arc::new(CapturadorFalso::default());
    cap.resposta
        .lock()
        .unwrap()
        .push_back(Err(ErroCaptura::Indisponivel("perfil em uso".into())));
    let s = c.servico(so_capturador(&cap));
    let id = s
        .adicionar("https://youtu.be/aaa", "", &[], None, T0)
        .unwrap()
        .id;
    s.adicionar("https://youtu.be/bbb", "", &[], None, T0)
        .unwrap();
    let r = s.processar(T0, 10).unwrap();
    assert_eq!((r.capturas, r.falhas_captura), (0, 0));
    // A primeira indisponibilidade encerra o estágio na passada (não bate em cada Guardado).
    assert_eq!(cap.urls.lock().unwrap().len(), 1);
    let i = s.captura(id).unwrap();
    assert_eq!(
        (i.estado.as_str(), i.tentativas, i.ultimo_erro),
        ("pendente", 0, None)
    );
    // Sem capturador nenhum (Chrome não instalado): idem, e fora da fila de prontos.
    let s2 = c.servico(Estagios::default());
    assert_eq!(s2.processar(T0, 10).unwrap().capturas, 0);
    let fila = db::contar_fila(c.conn(), T0, false, false, false, false).unwrap();
    assert_eq!(fila.captura_pendente, 2);
    assert_eq!(fila.prontos_agora, 0, "{fila:?}");
    // O navegador volta: a mesma fila é atendida.
    cap.resposta
        .lock()
        .unwrap()
        .push_back(Ok(captura_do_post()));
    cap.resposta
        .lock()
        .unwrap()
        .push_back(Ok(captura_do_post()));
    assert_eq!(s.processar(T0 + 1, 10).unwrap().capturas, 2);
}

#[test]
fn falha_da_captura_recua_e_desiste_depois_das_tentativas() {
    let mut c = Cenario::novo();
    c.cfg.max_tentativas_captura = 2;
    let cap = Arc::new(CapturadorFalso::default());
    for _ in 0..2 {
        cap.resposta
            .lock()
            .unwrap()
            .push_back(Err(ErroCaptura::Falhou("tempo-limite".into())));
    }
    let s = c.servico(so_capturador(&cap));
    let id = s
        .adicionar("https://youtu.be/aaa", "", &[], None, T0)
        .unwrap()
        .id;
    assert_eq!(s.processar(T0, 10).unwrap().falhas_captura, 1);
    let i = s.captura(id).unwrap();
    assert_eq!((i.estado.as_str(), i.tentativas), ("pendente", 1));
    assert_eq!(i.ultimo_erro.as_deref(), Some("tempo-limite"));
    assert_eq!(i.proxima_tentativa, Some(T0 + HORA));
    // Antes da espera, nada.
    assert_eq!(s.processar(T0 + 10, 10).unwrap().falhas_captura, 0);
    assert_eq!(s.processar(T0 + HORA, 10).unwrap().falhas_captura, 1);
    assert_eq!(s.captura(id).unwrap().estado, "desistiu");
    assert_eq!(s.processar(T0 + 90 * HORA, 10).unwrap().falhas_captura, 0);
    // `retentar` reabre; agora o navegador acerta.
    cap.resposta
        .lock()
        .unwrap()
        .push_back(Ok(captura_do_post()));
    s.retentar(id, T0 + 91 * HORA).unwrap();
    assert_eq!(s.processar(T0 + 91 * HORA, 10).unwrap().capturas, 1);
}

#[test]
fn removido_nao_e_capturado() {
    let c = Cenario::novo();
    let cap = Arc::new(CapturadorFalso::default());
    let s = c.servico(so_capturador(&cap));
    let id = s
        .adicionar("https://youtu.be/aaa", "", &[], None, T0)
        .unwrap()
        .id;
    db::marcar_removido(c.conn(), id).unwrap();
    assert_eq!(s.processar(T0, 10).unwrap().falhas_captura, 0);
    assert!(cap.urls.lock().unwrap().is_empty());
}

// --------------------------------------------------------------------------------- login

#[test]
fn yt_dlp_usa_o_login_do_perfil_e_o_cofre_fica_de_reserva() {
    let c = Cenario::novo();
    let cap = Arc::new(CapturadorFalso::default());
    *cap.cookies_instagram.lock().unwrap() =
        Some("# Netscape HTTP Cookie File\ndo-perfil\n".into());
    let cofre: Arc<dyn Cifrador> = Arc::new(CofreFalso);
    let s = c.servico_com(so_capturador(&cap), Some(cofre));
    s.definir_cookies(
        "instagram",
        "# Netscape HTTP Cookie File\n.instagram.com\tTRUE\t/\tTRUE\t0\tsessionid\tdo-cofre\n",
        T0,
    )
    .unwrap();
    s.adicionar("https://www.instagram.com/reel/aaa/", "", &[], None, T0)
        .unwrap();
    s.adicionar("https://www.facebook.com/watch/?v=11", "", &[], None, T0)
        .unwrap();
    cap.resposta
        .lock()
        .unwrap()
        .push_back(Err(ErroCaptura::Indisponivel("x".into())));
    s.processar(T0, 10).unwrap();
    let recebidos = c.baixador.cookies_recebidos.lock().unwrap().clone();
    assert_eq!(recebidos.len(), 2);
    // Instagram: o do perfil vence o do cofre.
    assert!(
        recebidos[0].as_deref().unwrap().contains("do-perfil"),
        "{recebidos:?}"
    );
    // Facebook: o perfil não tem nada e o cofre também não: sem cookies.
    assert_eq!(recebidos[1], None);

    // Perfil sem login: cai no cofre.
    *cap.cookies_instagram.lock().unwrap() = None;
    s.adicionar("https://www.instagram.com/reel/bbb/", "", &[], None, T0)
        .unwrap();
    s.processar(T0 + 1, 10).unwrap();
    let recebidos = c.baixador.cookies_recebidos.lock().unwrap().clone();
    assert!(
        recebidos[2].as_deref().unwrap().contains("do-cofre"),
        "{recebidos:?}"
    );
}
