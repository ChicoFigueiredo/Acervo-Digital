//! Os Guardados ligados ao Chico Hub, de ponta a ponta: o agente de verdade (`Servidor`) contra um
//! Gateway falso em loopback que valida tudo o que recebe contra os schemas do Hub 0.2.0.
//! Envio na Caixa de Entrada -> Guardado -> ack, reentrega sem duplicar, `Processar` agendado
//! (yt-dlp, transcrição e IA falsos), busca com Tela efêmera, Tags Sugeridas, Tags publicadas e
//! alerta de cookie aberto e resolvido. Sem rede externa.
#![allow(clippy::unwrap_used)]

#[path = "../../dag-hub/tests/comum/mod.rs"]
mod comum;

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use comum::{CofreDeTeste, Falso, conferir_destaques, conferir_link};
use dag_agent::{CadenciaGuardados, Cliente, CofreHub, ConfigServidor, Servidor};
use dag_core::{
    AcaoGuardados, Autor, Comando, DadosGuardados, EstadoGuardado, EstadoTranscricao, Pedido,
    Resposta,
};
use dag_hub::{ConfigHub, Credencial, salvar};
use serde_json::{Value, json};

/// O Hub do agente é registrado num estático do processo: um cenário por vez.
static SERIAL: Mutex<()> = Mutex::new(());

const CADENCIA: CadenciaGuardados = CadenciaGuardados {
    espera: Duration::from_millis(100),
    agenda: Duration::from_millis(200),
    agenda_ociosa: Duration::from_millis(400),
    recuo_inicial: Duration::from_millis(50),
};

fn esperar<T>(motivo: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let fim = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(Instant::now() < fim, "tempo esgotado: {motivo}");
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Serviços locais falsos: transcrição (`/v1/audio/transcriptions`) e IA (`/api/chat`, Ollama).
struct Servicos {
    url: String,
    parar: Arc<AtomicBool>,
}

impl Servicos {
    fn iniciar() -> Self {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.set_nonblocking(true).unwrap();
        let url = format!("http://127.0.0.1:{}", l.local_addr().unwrap().port());
        let parar = Arc::new(AtomicBool::new(false));
        let p = Arc::clone(&parar);
        std::thread::spawn(move || {
            while !p.load(Ordering::SeqCst) {
                let Ok((mut s, _)) = l.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                s.set_nonblocking(false).unwrap();
                s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut buf = Vec::new();
                let mut tmp = [0u8; 8192];
                // Lê o cabeçalho e depois o corpo (por Content-Length, ou em pedaços até o fim).
                let mut fim_cab = None;
                while fim_cab.is_none() {
                    let n = s.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    fim_cab = buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4);
                }
                let Some(fim_cab) = fim_cab else { continue };
                let cab = String::from_utf8_lossy(&buf[..fim_cab]).to_lowercase();
                let linha1 = cab.lines().next().unwrap_or_default().to_string();
                let tam: usize = cab
                    .lines()
                    .find_map(|l| {
                        l.strip_prefix("content-length:")
                            .map(|v| v.trim().parse().unwrap_or(0))
                    })
                    .unwrap_or(0);
                let chunked = cab.contains("transfer-encoding: chunked");
                while (!chunked && buf.len() < fim_cab + tam)
                    || (chunked && !buf.ends_with(b"0\r\n\r\n"))
                {
                    let n = s.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let corpo = if linha1.contains("/audio/transcriptions") {
                    json!({"language": "pt", "text": "x", "segments": [
                        {"id": 0, "start": 0.0, "end": 4.0, "text": " Abertura do vídeo "},
                        {"id": 1, "start": 222.5, "end": 226.0, "text": "a volta do Gilles Villeneuve em Zandvoort"}]})
                } else {
                    json!({"model": "m", "message": {"role": "assistant",
                        "content": "{\"tags\":[\"rally\",\"história da f1\"]}"},
                        "done": true, "done_reason": "stop"})
                }
                .to_string();
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{corpo}",
                    corpo.len()
                );
            }
        });
        Self { url, parar }
    }
}

impl Drop for Servicos {
    fn drop(&mut self) {
        self.parar.store(true, Ordering::SeqCst);
    }
}

struct Mundo {
    _tmp: tempfile::TempDir,
    base: PathBuf,
    catalogo: PathBuf,
    socket: PathBuf,
    ytdlp: PathBuf,
    falso: Falso,
    servicos: Servicos,
    srv: Option<Servidor>,
}

fn mundo() -> Mundo {
    let tmp = tempfile::tempdir().unwrap();
    let base = fs::canonicalize(tmp.path()).unwrap();
    let scripts = base.join("scripts");
    fs::create_dir_all(&scripts).unwrap();
    let ytdlp = scripts.join("yt-dlp");
    fs::write(
        &ytdlp,
        r#"#!/bin/sh
out=""
while [ $# -gt 0 ]; do case "$1" in -o) out="$2"; shift 2;; *) shift;; esac; done
d=$(dirname "$out")
if [ -f "$(dirname "$0")/modo-login" ]; then
  echo "ERROR: [instagram] abc: login required to view this content" >&2
  exit 1
fi
ext=Youtube
[ -f "$(dirname "$0")/extrator" ] && ext=$(cat "$(dirname "$0")/extrator")
printf 'VIDEO-%s' "$$" > "$d/midia.mp4"
printf '{"title":"Ferrari 312T4","uploader":"Canal","duration":300,"upload_date":"20240131","extractor_key":"%s"}' "$ext" > "$d/midia.info.json"
"#,
    )
    .unwrap();
    fs::set_permissions(&ytdlp, fs::Permissions::from_mode(0o755)).unwrap();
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
    Mundo {
        socket: base.join("run/dag/agente.sock"),
        catalogo,
        base,
        ytdlp,
        falso,
        servicos: Servicos::iniciar(),
        _tmp: tmp,
        srv: None,
    }
}

impl Mundo {
    fn subir(&mut self) -> Cliente {
        let mut cfg = ConfigServidor::novo(&self.catalogo, &self.socket);
        cfg.monitor = false;
        cfg.cofre_hub = Some(CofreHub(Arc::new(CofreDeTeste(true))));
        cfg.cadencia_guardados = CADENCIA;
        self.srv = Some(Servidor::iniciar(cfg).unwrap());
        Cliente::conectar(&self.socket).unwrap()
    }

    fn configurar(&self, cli: &mut Cliente, pasta: &Path, com_servicos: bool) -> Resposta {
        let mut alt = json!({
            "pasta": pasta.to_str().unwrap(),
            "ytdlp": self.ytdlp.to_str().unwrap(),
        });
        if com_servicos {
            alt["transcricao_url"] = json!(self.servicos.url);
            alt["ia_modelo"] = json!("modelo-falso");
            alt["ia_endpoint"] = json!(self.servicos.url);
        }
        g(cli, AcaoGuardados::ConfigDefinir { alteracoes: alt })
    }
}

impl Drop for Mundo {
    fn drop(&mut self) {
        if let Some(s) = self.srv.take() {
            s.encerrar();
        }
    }
}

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

fn dados(r: Resposta) -> DadosGuardados {
    match r {
        Resposta::Guardados { dados } => dados,
        outra => panic!("{outra:?}"),
    }
}

fn lista(cli: &mut Cliente) -> Vec<dag_core::GuardadoResumo> {
    match dados(g(
        cli,
        AcaoGuardados::Listar {
            estado: None,
            tag: None,
            limite: Some(100),
        },
    )) {
        DadosGuardados::Lista { itens } => itens,
        o => panic!("{o:?}"),
    }
}

fn detalhe(cli: &mut Cliente, id: i64) -> dag_core::GuardadoInfo {
    match dados(g(cli, AcaoGuardados::Detalhar { id })) {
        DadosGuardados::Guardado { guardado } => *guardado,
        o => panic!("{o:?}"),
    }
}

fn resultado(falso: &Falso, id: &str) -> Option<Value> {
    falso
        .est()
        .resultados
        .iter()
        .find(|(i, _)| i == id)
        .map(|(_, c)| c.clone())
}

#[test]
fn envio_vira_guardado_so_depois_de_gravado_e_a_reentrega_nao_duplica() {
    let _g = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut m = mundo();
    let mut cli = m.subir();
    // Pasta dos Guardados impossível (dentro de um arquivo): os envios chegam, mas não dá para
    // gravar. Nada pode ser confirmado.
    let arquivo = m.base.join("arquivo");
    fs::write(&arquivo, "x").unwrap();
    m.configurar(&mut cli, &arquivo.join("guardados"), false);
    {
        let mut e = m.falso.est();
        e.reentregar = true;
        e.falhar_acks = 1;
    }
    m.falso.enviar(
        "share-0000000001",
        "https://youtu.be/gv?si=rastreio",
        &["F1", "Gilles"],
        Some(("ver a volta de 1979", "voice_device")),
    );
    m.falso
        .enviar("share-0000000002", "https://semponto/x", &[], None);
    esperar("o envio ser entregue mais de uma vez sem gravar", || {
        (m.falso.estado_do_envio("share-0000000001")?.1 >= 2).then_some(())
    });
    assert_eq!(
        m.falso.estado_do_envio("share-0000000001").unwrap().0,
        "delivered",
        "sem Guardado gravado não há confirmação"
    );
    // O link inválido, esse, é recusado com o motivo (não depende da pasta).
    // Agora a pasta passa a funcionar: a reentrega grava, o primeiro ack falha (500) e a próxima
    // reentrega confirma.
    let pasta = m.base.join("guardados");
    assert!(matches!(
        dados(m.configurar(&mut cli, &pasta, true)),
        DadosGuardados::Config { config } if config.ligado
    ));
    esperar("o envio ser confirmado", || {
        (m.falso.estado_do_envio("share-0000000001")?.0 == "confirmed").then_some(())
    });
    let (estado, entregas, _) = m.falso.estado_do_envio("share-0000000001").unwrap();
    assert_eq!(estado, "confirmed");
    assert!(entregas >= 3, "reentregue até o ack passar: {entregas}");
    // Um só Guardado, com tudo o que o envio trazia.
    let itens = esperar("o Guardado existir", || {
        let l = lista(&mut cli);
        (!l.is_empty()).then_some(l)
    });
    assert_eq!(itens.len(), 1, "a reentrega não duplica");
    let d = detalhe(&mut cli, itens[0].id);
    assert_eq!(d.url, "https://youtu.be/gv?si=rastreio");
    assert!(d.texto.contains("ver a volta de 1979"));
    assert_eq!(d.origem_texto.as_deref(), Some("voice_device"));
    assert_eq!(
        d.compartilhado_em,
        dag_hub::unix_de_iso("2026-12-01T09:59:30Z")
    );
    assert_eq!(d.tags, ["f1", "gilles"]);
    // Link inválido: recusado com mensagem, nunca vira Guardado.
    esperar("o link inválido ser recusado", || {
        (m.falso.estado_do_envio("share-0000000002")?.0 == "rejected").then_some(())
    });
    let (_, _, msg) = m.falso.estado_do_envio("share-0000000002").unwrap();
    assert!(msg.unwrap().contains("link inválido"));
    assert_eq!(lista(&mut cli).len(), 1);

    // Tags publicadas: as do Guardado, sem repetir.
    esperar("as Tags serem publicadas", || {
        (m.falso.est().tags.clone()? == ["f1", "gilles"]).then_some(())
    });
}

#[test]
fn agenda_processa_busca_responde_com_tela_efemera_e_tags_sugeridas_se_decidem() {
    let _g = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut m = mundo();
    let mut cli = m.subir();
    m.configurar(&mut cli, &m.base.join("guardados"), true);
    m.falso.enviar(
        "share-0000000011",
        "https://youtube.com/watch?v=gv79",
        &["f1"],
        Some(("corrida de 1979", "typed")),
    );
    // O laço da agenda baixa (yt-dlp falso), transcreve e pede as Tags Sugeridas sozinho.
    let id = esperar("o Guardado nascer", || {
        lista(&mut cli).first().map(|g| g.id)
    });
    let d = esperar("download, Transcrição e Tags Sugeridas", || {
        let d = detalhe(&mut cli, id);
        (d.estado == EstadoGuardado::ComMidia
            && d.transcricao == EstadoTranscricao::Pronta
            && d.tags_sugeridas.len() == 2)
            .then_some(d)
    });
    assert_eq!(d.titulo.as_deref(), Some("Ferrari 312T4"));
    assert_eq!(d.origem_texto.as_deref(), Some("typed"));

    // A Tela `guardados` e a `visao-geral` com a seção dos Guardados chegam ao Hub.
    esperar(
        "a Tela dos Guardados ser publicada com o estado e as sugestões",
        || {
            let e = m.falso.est();
            let (_, t) = e.telas.get("guardados")?;
            let s = t.to_string();
            (s.contains("Pronto") && s.contains("Aceitar: rally")).then_some(())
        },
    );
    {
        let e = m.falso.est();
        let (_, v) = e.telas.get("visao-geral").unwrap();
        assert!(v.to_string().contains("Com Tags Sugeridas a decidir"));
        assert!(
            v.to_string().contains("\"Guardados\""),
            "a Chave Guardados aparece"
        );
    }

    // Busca: a Ação `guardados.buscar` volta com Tela efêmera de resultados.
    m.falso.acao(
        "ac_busca_1",
        "guardados.buscar",
        json!({"query": "Gilles Villeneuve"}),
    );
    let r = esperar("a resposta da busca", || resultado(&m.falso, "ac_busca_1"));
    assert_eq!(r["ok"], true);
    let item = &r["screen"]["components"][0]["items"][0];
    assert_eq!(item["title"], "Ferrari 312T4");
    assert_eq!(item["subtitle"], "Transcrição · 03:42");
    assert_eq!(
        item["link"]["url"],
        "https://youtube.com/watch?v=gv79&t=222s"
    );
    conferir_link(item["link"]["url"].as_str().unwrap());
    let texto = item["snippet"]["text"].as_str().unwrap();
    conferir_destaques(texto, &item["snippet"]["highlights"]);
    let u: Vec<u16> = texto.encode_utf16().collect();
    let h = &item["snippet"]["highlights"][0];
    let (i, l) = (
        h["start"].as_u64().unwrap() as usize,
        h["length"].as_u64().unwrap() as usize,
    );
    assert_eq!(
        String::from_utf16_lossy(&u[i..i + l]).to_lowercase(),
        "gilles"
    );
    // Busca sem nada, e Ação que o DAG não conhece.
    m.falso.acao(
        "ac_busca_2",
        "guardados.buscar",
        json!({"query": "zzzinexistente"}),
    );
    m.falso
        .acao("ac_estranha", "guardados.inventada", json!({}));
    let r = esperar("a busca vazia", || resultado(&m.falso, "ac_busca_2"));
    assert_eq!(r["ok"], true);
    assert!(
        r["screen"]["components"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Nada encontrado")
    );
    let r = esperar("a ação desconhecida", || {
        resultado(&m.falso, "ac_estranha")
    });
    assert_eq!(r["ok"], false);
    assert!(r.get("screen").is_none());

    // Tags Sugeridas: aceita uma e recusa a outra pelos botões da Tela.
    m.falso.acao(
        "ac_tag_1",
        "guardados.tag_aceitar",
        json!({"guardado": id, "tag": "rally"}),
    );
    m.falso.acao(
        "ac_tag_2",
        "guardados.tag_recusar",
        json!({"guardado": id, "tag": "história da f1"}),
    );
    assert_eq!(
        esperar("aceitar", || resultado(&m.falso, "ac_tag_1"))["ok"],
        true
    );
    assert_eq!(
        esperar("recusar", || resultado(&m.falso, "ac_tag_2"))["ok"],
        true
    );
    let d = detalhe(&mut cli, id);
    assert!(d.tags.contains(&"rally".to_string()), "{:?}", d.tags);
    assert!(d.tags_sugeridas.is_empty());
    // A Tag aceita entra na lista publicada.
    esperar("a Tag nova ser publicada", || {
        m.falso
            .est()
            .tags
            .clone()?
            .contains(&"rally".to_string())
            .then_some(())
    });
    // Tag recusada nunca volta.
    assert!(
        !m.falso
            .est()
            .tags
            .clone()
            .unwrap()
            .contains(&"história da f1".to_string())
    );
}

#[test]
fn alerta_de_cookie_abre_no_hub_e_resolve_quando_o_login_volta() {
    let _g = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut m = mundo();
    let mut cli = m.subir();
    m.configurar(&mut cli, &m.base.join("guardados"), false);
    fs::write(m.ytdlp.parent().unwrap().join("modo-login"), "").unwrap();
    fs::write(m.ytdlp.parent().unwrap().join("extrator"), "Instagram").unwrap();
    m.falso.enviar(
        "share-0000000021",
        "https://www.instagram.com/reel/AbC123/",
        &[],
        None,
    );
    // O download falha por login: o alerta abre no Catálogo e sobe ao Hub com `eventId` estável.
    let alerta = esperar("o alerta de cookie no Hub", || {
        m.falso
            .est()
            .alertas
            .iter()
            .find(|a| a.event_id.starts_with("dag.guardados.cookie.instagram."))
            .cloned()
    });
    assert_eq!(alerta.corpo["severity"], "important");
    assert!(
        alerta.corpo["message"]
            .as_str()
            .unwrap()
            .contains("instagram")
    );
    assert!(!alerta.resolvido);
    let aberto = match dados(g(&mut cli, AcaoGuardados::Alertas)) {
        DadosGuardados::Alertas { alertas } => alertas,
        o => panic!("{o:?}"),
    };
    assert_eq!(aberto.len(), 1);
    assert_eq!(
        alerta.event_id,
        format!("dag.guardados.cookie.instagram.{}", aberto[0].id)
    );
    // Não duplica a cada passada.
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(m.falso.est().alertas.len(), 1);

    // O login volta (cookie renovado): um download dá certo, o alerta fecha e o Hub o resolve.
    fs::remove_file(m.ytdlp.parent().unwrap().join("modo-login")).unwrap();
    let id = lista(&mut cli)[0].id;
    assert!(matches!(
        g(&mut cli, AcaoGuardados::Retentar { id }),
        Resposta::Guardados { .. }
    ));
    esperar("o alerta ser resolvido no Hub", || {
        m.falso.est().alertas[0].resolvido.then_some(())
    });
    assert!(matches!(
        dados(g(&mut cli, AcaoGuardados::Alertas)),
        DadosGuardados::Alertas { alertas } if alertas.is_empty()
    ));
    // Passadas seguintes não o reabrem.
    std::thread::sleep(Duration::from_millis(600));
    let e = m.falso.est();
    assert_eq!(e.alertas.len(), 1);
    assert!(e.alertas[0].resolvido);
}

#[test]
fn chave_pausada_congela_a_caixa_e_a_agenda_ate_religar() {
    let _g = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut m = mundo();
    let mut cli = m.subir();
    m.configurar(&mut cli, &m.base.join("guardados"), false);
    assert!(matches!(
        dados(g(&mut cli, AcaoGuardados::Chave { pausada: true })),
        DadosGuardados::Ok { .. }
    ));
    std::thread::sleep(Duration::from_millis(500));
    m.falso
        .enviar("share-0000000031", "https://youtu.be/pausa", &[], None);
    std::thread::sleep(Duration::from_millis(1200));
    assert_eq!(
        m.falso.estado_do_envio("share-0000000031").unwrap().0,
        "pending",
        "pausada: a Caixa de Entrada não é consumida"
    );
    assert!(lista(&mut cli).is_empty());
    g(&mut cli, AcaoGuardados::Chave { pausada: false });
    esperar("consumir depois de religar", || {
        (m.falso.estado_do_envio("share-0000000031")?.0 == "confirmed").then_some(())
    });
    assert_eq!(lista(&mut cli).len(), 1);
}

#[test]
fn sem_configuracao_do_hub_nada_e_consumido() {
    let _g = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut m = mundo();
    fs::remove_file(dag_hub::caminho_config(&m.catalogo)).unwrap();
    let mut cli = m.subir();
    m.configurar(&mut cli, &m.base.join("guardados"), false);
    m.falso
        .enviar("share-0000000041", "https://youtu.be/solto", &[], None);
    std::thread::sleep(Duration::from_millis(800));
    assert!(m.falso.est().reqs.is_empty(), "nenhuma chamada ao Gateway");
    assert_eq!(
        m.falso.estado_do_envio("share-0000000041").unwrap().0,
        "pending"
    );
}

// -------------------------------------------------------------------------- Envio de arquivo

#[test]
fn envio_de_arquivo_baixa_confere_grava_na_subpasta_e_so_entao_confirma() {
    let _g = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut m = mundo();
    let mut cli = m.subir();
    let pasta = m.base.join("guardados");
    m.configurar(&mut cli, &pasta, true);
    let foto: Vec<u8> = (0..=255u8).cycle().take(300_000).collect();
    m.falso.enviar_arquivo(
        "share-foto-0000001",
        "IMG_1.jpg",
        "image/jpeg",
        &foto,
        Some("Posto Ipiranga nota 4521"),
        Some("2026-12-01T08:15:00-03:00"),
    );
    esperar("o envio de arquivo ser confirmado", || {
        (m.falso.estado_do_envio("share-foto-0000001")?.0 == "confirmed").then_some(())
    });
    let id = lista(&mut cli)[0].id;
    let d = detalhe(&mut cli, id);
    let a = d.arquivo.clone().unwrap();
    assert_eq!(
        (a.nome.as_str(), a.mime.as_str()),
        ("IMG_1.jpg", "image/jpeg")
    );
    assert_eq!(a.tamanho, 300_000);
    assert_eq!(d.estado, EstadoGuardado::ComMidia);
    assert_eq!(d.ocr_texto.as_deref(), Some("Posto Ipiranga nota 4521"));
    assert_eq!(d.capturado_em, Some(1_796_123_700));
    let gravado = pasta.join(d.pasta.as_ref().unwrap()).join("arquivo.jpg");
    assert_eq!(fs::read(&gravado).unwrap(), foto);
    // O ack apagou o blob no Gateway: o agente não ficou com o único exemplar nem o contrário.
    assert!(!m.falso.est().arquivos.contains_key("share-foto-0000001"));
    // A busca acha pelo texto lido na foto.
    match dados(g(
        &mut cli,
        AcaoGuardados::Buscar {
            termo: "ipiranga".into(),
            limite: None,
        },
    )) {
        DadosGuardados::Busca { achados } => {
            assert_eq!(achados.len(), 1);
            assert_eq!(achados[0].guardado_id, id);
        }
        o => panic!("{o:?}"),
    }
}

#[test]
fn video_enviado_pelo_hub_e_transcrito_pela_fila() {
    let _g = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut m = mundo();
    let mut cli = m.subir();
    m.configurar(&mut cli, &m.base.join("guardados"), true);
    m.falso.enviar_arquivo(
        "share-video-000001",
        "viagem.mp4",
        "video/mp4",
        b"bytes-de-um-video",
        None,
        None,
    );
    let id = esperar("o Guardado nascer", || {
        lista(&mut cli).first().map(|x| x.id)
    });
    let d = esperar("a Transcrição do vídeo enviado", || {
        let d = detalhe(&mut cli, id);
        (d.transcricao == EstadoTranscricao::Pronta).then_some(d)
    });
    assert_eq!(d.midia.as_deref(), Some("arquivo.mp4"));
    esperar("o envio de vídeo ser confirmado", || {
        (m.falso.estado_do_envio("share-video-000001")?.0 == "confirmed").then_some(())
    });
}

#[test]
fn queda_no_download_nao_confirma_e_a_reentrega_retoma_do_parcial() {
    let _g = SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut m = mundo();
    let mut cli = m.subir();
    let pasta = m.base.join("guardados");
    m.configurar(&mut cli, &pasta, false);
    let bytes: Vec<u8> = (0..=255u8).cycle().take(200_000).collect();
    m.falso.est().reentregar = true;
    m.falso.est().cortar_arquivo_em = Some(50_000);
    m.falso.enviar_arquivo(
        "share-queda-000001",
        "a.pdf",
        "application/pdf",
        &bytes,
        None,
        None,
    );
    esperar("o arquivo ser baixado e o Envio confirmado", || {
        (m.falso.estado_do_envio("share-queda-000001")?.0 == "confirmed").then_some(())
    });
    let (_, entregas, _) = m.falso.estado_do_envio("share-queda-000001").unwrap();
    assert!(entregas >= 2, "a queda obrigou a nova entrega: {entregas}");
    let id = lista(&mut cli)[0].id;
    let d = detalhe(&mut cli, id);
    assert_eq!(
        fs::read(pasta.join(d.pasta.unwrap()).join("arquivo.pdf")).unwrap(),
        bytes
    );
    assert!(
        m.falso
            .est()
            .reqs
            .iter()
            .any(|r| r.cab.get("range").is_some_and(|v| v.starts_with("bytes="))),
        "a retomada usou Range"
    );
}
