//! Testes do serviço dos Guardados, sem rede externa: yt-dlp falso (script `sh`), serviço de
//! transcrição falso (servidor TCP local) e IA, Cofre e Lixeira falsos em memória.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use dag_core::{CausaFalha, EstadoGuardado, EstadoTranscricao, OrigemAchado};
use dag_guardados::sugestor::EntradaSugestao;
use dag_guardados::{
    Cifrador, Config, Dependencias, Envio, ErroGuardados, ErroSugestao, FonteEmMemoria,
    HttpTranscritor, Lixeira, Servico, SugestorDeTags, Transcritor, YtDlp,
};
use dag_store::Catalogo;
use dag_store::guardados as db;

const T0: i64 = 1_000_000;
const HORA: i64 = 3600;

// ------------------------------------------------------------------------ yt-dlp falso

/// Script que imita o yt-dlp. O modo vem do arquivo `modo` ao lado dele (`ok`, `login`, `rede`).
struct YtDlpFalso {
    dir: tempfile::TempDir,
}

impl YtDlpFalso {
    fn novo() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("yt-dlp");
        std::fs::write(
            &script,
            r#"#!/bin/sh
d=$(dirname "$0")
out=""; cookies=""; url=""
while [ $# -gt 0 ]; do
  case "$1" in
    -o) out="$2"; shift 2;;
    --cookies) cookies="$2"; shift 2;;
    --) url="$2"; shift 2;;
    *) shift;;
  esac
done
modo=$(cat "$d/modo" 2>/dev/null || echo ok)
c="sem-cookies"
if [ -n "$cookies" ]; then
  c="$cookies:$(stat -c %a "$cookies"):$(grep -c sessionid "$cookies")"
fi
echo "url=$url cwd=$PWD out=$out cookies=$c" >> "$d/chamadas.log"
case "$modo" in
  login) echo "ERROR: [instagram] x: Instagram sent an empty media response. Use --cookies" >&2; exit 1;;
  rede) echo "ERROR: Unable to download webpage: <urlopen error timed out>" >&2; exit 1;;
esac
dir=$(dirname "$out")
printf VIDEO > "$dir/midia.mp4"
printf '{"title":"Corrida histórica","uploader":"Canal F1","duration":125.5,"upload_date":"20240131","extractor_key":"Youtube"}' > "$dir/midia.info.json"
"#,
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let f = Self { dir };
        f.modo("ok");
        f
    }

    fn modo(&self, m: &str) {
        std::fs::write(self.dir.path().join("modo"), m).unwrap();
    }

    fn binario(&self) -> String {
        self.dir
            .path()
            .join("yt-dlp")
            .to_string_lossy()
            .into_owned()
    }

    fn chamadas(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.path().join("chamadas.log"))
            .unwrap_or_default()
            .lines()
            .map(String::from)
            .collect()
    }
}

// --------------------------------------------------------------- serviço de transcrição falso

type Pedidos = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

/// Servidor HTTP mínimo: responde cada POST com `resposta(n)` (n = ordem do pedido, de 0).
fn servidor_whisper(
    resposta: impl Fn(usize) -> (u16, String) + Send + 'static,
) -> (String, Pedidos) {
    let ouvinte = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", ouvinte.local_addr().unwrap());
    let pedidos: Pedidos = Arc::default();
    let p = Arc::clone(&pedidos);
    std::thread::spawn(move || {
        for (n, c) in ouvinte.incoming().enumerate() {
            let Ok(mut c) = c else { continue };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 8192];
            let (fim_cab, tam) = loop {
                let n = c.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break (0, 0);
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let cab = String::from_utf8_lossy(&buf[..i]).to_lowercase();
                    let tam = cab
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    break (i + 4, tam);
                }
            };
            while buf.len() < fim_cab + tam {
                let n = c.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            let linha = String::from_utf8_lossy(&buf[..buf.len().min(80)])
                .lines()
                .next()
                .unwrap_or("")
                .to_string();
            p.lock().unwrap().push((linha, buf[fim_cab..].to_vec()));
            let (status, corpo) = resposta(n);
            let _ = write!(
                c,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{corpo}",
                corpo.len()
            );
        }
    });
    (url, pedidos)
}

fn resposta_verbose() -> String {
    r#"{"language":"pt","duration":125.5,"text":"x","segments":[
        {"id":0,"start":0.0,"end":4.5,"text":" Hoje vamos falar de automobilismo."},
        {"id":1,"start":61.2,"end":66.8,"text":"A história de Gilles Villeneuve na Ferrari."},
        {"id":2,"start":66.8,"end":70.0,"text":"Um piloto inesquecível."}]}"#
        .to_string()
}

// ------------------------------------------------------------------------ outros falsos

#[derive(Default)]
struct CofreFalso {
    disponivel: bool,
}
impl Cifrador for CofreFalso {
    fn disponivel(&self) -> bool {
        self.disponivel
    }
    fn cifrar(&self, t: &str) -> Option<Vec<u8>> {
        // "Cifra" reversível mas sem o texto em claro.
        Some(t.bytes().map(|b| b ^ 0x5a).collect())
    }
    fn decifrar(&self, b: &[u8]) -> Option<String> {
        String::from_utf8(b.iter().map(|b| b ^ 0x5a).collect()).ok()
    }
}

struct LixeiraFalsa {
    destino: PathBuf,
    movidos: Mutex<Vec<PathBuf>>,
}
impl Lixeira for LixeiraFalsa {
    fn mover(&self, arquivo: &Path) -> Result<PathBuf, String> {
        let n = self.movidos.lock().unwrap().len();
        let alvo = self.destino.join(format!(
            "{n}-{}",
            arquivo.file_name().unwrap().to_string_lossy()
        ));
        std::fs::rename(arquivo, &alvo).map_err(|e| e.to_string())?;
        self.movidos.lock().unwrap().push(alvo.clone());
        Ok(alvo)
    }
}

struct SugestorFalso {
    tags: Vec<String>,
    chamadas: Mutex<Vec<EntradaSugestao>>,
    fora_do_ar: bool,
}
impl SugestorDeTags for SugestorFalso {
    fn sugerir(&self, e: &EntradaSugestao) -> Result<Vec<String>, ErroSugestao> {
        self.chamadas.lock().unwrap().push(e.clone());
        if self.fora_do_ar {
            return Err(ErroSugestao("IA fora do ar".into()));
        }
        Ok(dag_guardados::sugestor::limpar_tags(
            &self.tags,
            &[e.tags_atuais.clone(), e.tags_recusadas.clone()].concat(),
        ))
    }
}

// ------------------------------------------------------------------------------- cenário

struct Cenario {
    mundo: tempfile::TempDir,
    cat: Catalogo,
    ytdlp: YtDlpFalso,
    cfg: Config,
}

impl Cenario {
    fn novo() -> Self {
        let mundo = tempfile::tempdir().unwrap();
        std::fs::create_dir(mundo.path().join("intocado")).unwrap();
        std::fs::write(mundo.path().join("intocado/livro.pdf"), "conteudo").unwrap();
        let ytdlp = YtDlpFalso::novo();
        let cfg = Config {
            pasta: Some(
                mundo
                    .path()
                    .join("guardados")
                    .to_string_lossy()
                    .into_owned(),
            ),
            ytdlp: ytdlp.binario(),
            ..Config::default()
        };
        Self {
            mundo,
            cat: Catalogo::em_memoria().unwrap(),
            ytdlp,
            cfg,
        }
    }

    fn conn(&self) -> &rusqlite::Connection {
        self.cat.armazem().conexao()
    }

    fn deps(&self) -> Dependencias {
        Dependencias {
            baixador: Arc::new(YtDlp::novo(
                self.ytdlp.binario(),
                std::time::Duration::from_secs(30),
            )),
            transcritor: None,
            sugestor: None,
            cifrador: None,
            lixeira: None,
        }
    }

    fn servico(&self, deps: Dependencias) -> Servico<'_> {
        Servico::novo(self.conn(), self.cfg.clone(), deps).unwrap()
    }

    fn pasta(&self) -> PathBuf {
        self.mundo.path().join("guardados")
    }
}

fn arvore(raiz: &Path) -> BTreeSet<String> {
    fn rec(d: &Path, base: &Path, s: &mut BTreeSet<String>) {
        for e in std::fs::read_dir(d).unwrap().flatten() {
            let p = e.path();
            let rel = p.strip_prefix(base).unwrap().to_string_lossy().into_owned();
            let md = std::fs::symlink_metadata(&p).unwrap();
            if md.is_dir() {
                s.insert(format!("{rel}/"));
                rec(&p, base, s);
            } else {
                s.insert(format!("{rel}:{}", md.len()));
            }
        }
    }
    let mut s = BTreeSet::new();
    rec(raiz, raiz, &mut s);
    s
}

fn info(c: &Cenario, id: i64) -> dag_core::GuardadoInfo {
    db::obter(c.conn(), id).unwrap().unwrap()
}

// ---------------------------------------------------------------------------------- testes

#[test]
fn sem_pasta_configurada_o_recurso_esta_desligado() {
    let cat = Catalogo::em_memoria().unwrap();
    let r = Servico::novo(
        cat.armazem().conexao(),
        Config::default(),
        Dependencias::da_config(&Config::default(), None, None),
    );
    assert!(matches!(r, Err(ErroGuardados::Desligado)));
}

#[test]
fn adicionar_cria_subpasta_metadados_e_junta_o_mesmo_link() {
    let c = Cenario::novo();
    let s = c.servico(c.deps());
    let a = s
        .adicionar(
            "https://www.youtube.com/watch?v=abc&utm_source=x",
            "primeiro texto",
            &["F1".into()],
            None,
            T0,
        )
        .unwrap();
    assert!(a.novo);
    let b = s
        .adicionar(
            "https://youtu.be/abc?si=zzz",
            "segundo texto",
            &["Ferrari".into(), "f1".into()],
            None,
            T0 + 5,
        )
        .unwrap();
    assert_eq!((b.id, b.novo), (a.id, false));
    let i = info(&c, a.id);
    assert_eq!(i.plataforma, "youtube");
    assert_eq!(i.estado, EstadoGuardado::Pendente);
    assert_eq!(i.tags, vec!["f1", "ferrari"]);
    assert!(i.texto.contains("primeiro texto") && i.texto.contains("segundo texto"));
    let meta = std::fs::read_to_string(
        c.pasta()
            .join(format!("{:06}-youtube/metadados.json", a.id)),
    )
    .unwrap();
    let v: serde_json::Value = serde_json::from_str(&meta).unwrap();
    assert_eq!(v["url"], "https://www.youtube.com/watch?v=abc&utm_source=x");
    assert_eq!(v["tags"], serde_json::json!(["f1", "ferrari"]));
    assert!(matches!(
        s.adicionar("javascript:alert(1)", "", &[], None, T0),
        Err(ErroGuardados::Invalido(_))
    ));
}

#[test]
fn fluxo_completo_baixa_transcreve_e_a_busca_acha_o_minuto() {
    let mut c = Cenario::novo();
    let (url, pedidos) = servidor_whisper(|_| (200, resposta_verbose()));
    c.cfg.transcricao_url = Some(url.clone());
    c.cfg.idioma = Some("pt".into());
    let deps = Dependencias {
        transcritor: Some(Arc::new(HttpTranscritor::novo(
            &url,
            &c.cfg.transcricao_modelo,
            c.cfg.idioma.clone(),
            None,
            std::time::Duration::from_secs(10),
        ))),
        ..c.deps()
    };
    let s = c.servico(deps);
    let id = s
        .adicionar(
            "https://youtu.be/gv1",
            "para ver depois",
            &["corrida".into()],
            None,
            T0,
        )
        .unwrap()
        .id;
    let r = s.processar(T0, 10).unwrap();
    assert_eq!((r.baixados, r.transcritos), (1, 1), "{r:?}");

    let i = info(&c, id);
    assert_eq!(i.estado, EstadoGuardado::ComMidia);
    assert_eq!(i.transcricao, EstadoTranscricao::Pronta);
    assert_eq!(i.titulo.as_deref(), Some("Corrida histórica"));
    assert_eq!(i.autor.as_deref(), Some("Canal F1"));
    assert_eq!(i.duracao_s, Some(125.5));
    assert_eq!(i.data_envio, Some(1_706_659_200));
    assert_eq!(i.midia.as_deref(), Some("midia.mp4"));
    assert_eq!(i.segmentos, 3);

    // O pedido ao serviço seguiu a API OpenAI com verbose_json.
    let p = pedidos.lock().unwrap();
    assert!(
        p[0].0.starts_with("POST /v1/audio/transcriptions"),
        "{}",
        p[0].0
    );
    let corpo = String::from_utf8_lossy(&p[0].1);
    for esperado in [
        "name=\"response_format\"\r\n\r\nverbose_json",
        "name=\"language\"\r\n\r\npt",
        "name=\"model\"",
        "VIDEO",
    ] {
        assert!(corpo.contains(esperado), "faltou {esperado}");
    }
    drop(p);

    // Busca: o termo acha o segmento e o instante dele; sem distinguir maiúsculas nem acentos.
    for termo in [
        "Gilles Villeneuve",
        "gilles villeneuve",
        "VILLENEUVE gilles",
        "historia",
    ] {
        let achados = db::buscar(c.conn(), termo, 10).unwrap();
        let a = achados
            .iter()
            .find(|a| a.origem == OrigemAchado::Transcricao)
            .unwrap_or_else(|| panic!("sem achado de transcrição para {termo}: {achados:?}"));
        assert_eq!(a.guardado_id, id);
        if termo != "historia" {
            assert_eq!(a.instante_s, Some(61.2), "{termo}");
            assert!(
                a.trecho.contains("[Gilles]") || a.trecho.contains("[Villeneuve]"),
                "{}",
                a.trecho
            );
        }
        assert_eq!(a.url, "https://youtu.be/gv1");
    }
    // Título, texto do usuário e Tag também são buscáveis, sem instante.
    for (termo, origem) in [
        ("histórica", OrigemAchado::Titulo),
        ("depois", OrigemAchado::Texto),
        ("corrida", OrigemAchado::Tags),
    ] {
        let a = db::buscar(c.conn(), termo, 10).unwrap();
        let a = a
            .iter()
            .find(|a| a.origem == origem)
            .unwrap_or_else(|| panic!("{termo}: {a:?}"));
        assert_eq!(a.instante_s, None);
    }
    assert!(db::buscar(c.conn(), "inexistente", 10).unwrap().is_empty());
    // Operadores do FTS não vazam: entrada hostil não quebra a consulta.
    for hostil in ["\"", "a OR", "NEAR(", "*", "-x", "col:valor", ""] {
        assert!(db::buscar(c.conn(), hostil, 10).is_ok(), "{hostil}");
    }

    // Arquivos do Guardado.
    let sub = c.pasta().join(format!("{id:06}-youtube"));
    let txt = std::fs::read_to_string(sub.join("transcricao.txt")).unwrap();
    assert!(
        txt.contains("[00:01:01] A história de Gilles Villeneuve"),
        "{txt}"
    );
    let tj: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(sub.join("transcricao.json")).unwrap())
            .unwrap();
    assert_eq!(tj[1]["inicio_s"], 61.2);
    assert!(sub.join("midia.mp4").is_file());
}

#[test]
fn falha_de_download_deixa_sem_midia_e_retenta_com_backoff() {
    let c = Cenario::novo();
    c.ytdlp.modo("rede");
    let s = c.servico(c.deps());
    let id = s
        .adicionar("https://youtu.be/x1", "texto fica", &[], None, T0)
        .unwrap()
        .id;

    let r = s.processar(T0, 10).unwrap();
    assert_eq!(r.falhas_download, 1);
    let i = info(&c, id);
    assert_eq!(i.estado, EstadoGuardado::SemMidia);
    assert_eq!(i.texto, "texto fica", "o Guardado mantém link e texto");
    assert_eq!((i.tentativas, i.causa_erro), (1, Some(CausaFalha::Rede)));
    assert_eq!(i.proxima_tentativa, Some(T0 + HORA));
    assert!(i.ultimo_erro.unwrap().contains("timed out"));
    assert_eq!(c.ytdlp.chamadas().len(), 1);

    // Antes da hora não tenta; na hora, tenta e agenda 6 h.
    assert_eq!(s.processar(T0 + HORA - 1, 10).unwrap().falhas_download, 0);
    assert_eq!(c.ytdlp.chamadas().len(), 1);
    s.processar(T0 + HORA, 10).unwrap();
    assert_eq!(info(&c, id).proxima_tentativa, Some(T0 + HORA + 6 * HORA));
    // Terceira falha: 24 h.
    s.processar(T0 + 7 * HORA, 10).unwrap();
    assert_eq!(
        info(&c, id).proxima_tentativa,
        Some(T0 + 7 * HORA + 24 * HORA)
    );
    // A rede volta: o próximo vencimento baixa e limpa o erro.
    c.ytdlp.modo("ok");
    let r = s.processar(T0 + 31 * HORA, 10).unwrap();
    assert_eq!(r.baixados, 1);
    let i = info(&c, id);
    assert_eq!(
        (i.estado, i.tentativas, i.ultimo_erro, i.proxima_tentativa),
        (EstadoGuardado::ComMidia, 0, None, None)
    );
}

#[test]
fn esgotado_o_backoff_para_ate_pedirem_retentar() {
    let mut c = Cenario::novo();
    c.cfg.backoff_s = vec![60, 120];
    c.ytdlp.modo("rede");
    let s = c.servico(c.deps());
    let id = s
        .adicionar("https://exemplo.org/v/1", "", &[], None, T0)
        .unwrap()
        .id;
    s.processar(T0, 10).unwrap();
    s.processar(T0 + 60, 10).unwrap();
    s.processar(T0 + 180, 10).unwrap();
    let i = info(&c, id);
    assert_eq!(
        (i.estado, i.tentativas, i.proxima_tentativa),
        (EstadoGuardado::SemMidia, 3, None)
    );
    assert_eq!(s.processar(T0 + 10_000_000, 10).unwrap().falhas_download, 0);
    assert_eq!(c.ytdlp.chamadas().len(), 3);
    c.ytdlp.modo("ok");
    s.retentar(id, T0 + 10_000_000).unwrap();
    assert_eq!(s.processar(T0 + 10_000_000, 10).unwrap().baixados, 1);
}

#[test]
fn falha_de_login_vira_alerta_e_cookie_novo_resolve_sem_vazar() {
    let c = Cenario::novo();
    c.ytdlp.modo("login");
    let cofre = Arc::new(CofreFalso { disponivel: true });
    let deps = Dependencias {
        cifrador: Some(cofre),
        ..c.deps()
    };
    let s = c.servico(deps);
    let id = s
        .adicionar("https://www.instagram.com/reel/AbC/", "reel", &[], None, T0)
        .unwrap()
        .id;
    s.processar(T0, 10).unwrap();
    let i = info(&c, id);
    assert_eq!(i.causa_erro, Some(CausaFalha::Login));
    assert_eq!(i.estado, EstadoGuardado::SemMidia);

    // O Hub consulta e vê o alerta (um só, mesmo com várias falhas).
    s.processar(T0 + HORA, 10).unwrap();
    let alertas = db::alertas_abertos(c.conn()).unwrap();
    assert_eq!(alertas.len(), 1);
    assert_eq!(
        (
            alertas[0].plataforma.as_str(),
            alertas[0].causa,
            alertas[0].guardado_id
        ),
        ("instagram", CausaFalha::Login, Some(id))
    );

    // Cookies novos: cifrados no Catálogo (nunca em claro), alerta resolvido, retentativa já.
    let cookies =
        "# Netscape HTTP Cookie File\n.instagram.com\tTRUE\t/\tTRUE\t0\tsessionid\tSEGREDO123\n";
    assert!(
        s.definir_cookies("instagram", "sessionid=abc", T0 + 2 * HORA)
            .is_err(),
        "formato inválido"
    );
    assert_eq!(
        s.definir_cookies("Instagram", cookies, T0 + 2 * HORA)
            .unwrap(),
        1
    );
    assert!(db::alertas_abertos(c.conn()).unwrap().is_empty());
    let blob = db::ler_cookies_cifrados(c.conn(), "instagram")
        .unwrap()
        .unwrap();
    assert!(!String::from_utf8_lossy(&blob).contains("SEGREDO123"));
    assert_eq!(
        db::plataformas_com_cookies(c.conn()).unwrap(),
        vec!["instagram"]
    );
    assert_eq!(info(&c, id).proxima_tentativa, Some(T0 + 2 * HORA));

    c.ytdlp.modo("ok");
    assert_eq!(s.processar(T0 + 2 * HORA, 10).unwrap().baixados, 1);
    // O yt-dlp recebeu o cookie num arquivo 0600 que já não existe.
    let ultima = c.ytdlp.chamadas().pop().unwrap();
    let campo = ultima.split("cookies=").nth(1).unwrap();
    let (caminho, resto) = campo.split_once(":600:").expect(campo);
    assert_eq!(resto, "1", "o cookie chegou ao yt-dlp");
    assert!(!Path::new(caminho).exists(), "arquivo de cookies apagado");
    assert!(
        !Path::new(caminho).parent().unwrap().exists(),
        "pasta privada apagada"
    );
    // Nem na pasta dos Guardados, nem no metadados.json.
    for f in arvore(&c.pasta()) {
        assert!(!f.contains("cookie"), "{f}");
    }
    let meta = std::fs::read_to_string(c.pasta().join(format!("{id:06}-instagram/metadados.json")))
        .unwrap();
    assert!(!meta.contains("SEGREDO123"));
}

#[test]
fn cookies_exigem_cofre_disponivel() {
    let c = Cenario::novo();
    let cookies = ".instagram.com\tTRUE\t/\tTRUE\t0\tsessionid\tx\n";
    let sem = c.servico(c.deps());
    assert!(matches!(
        sem.definir_cookies("instagram", cookies, T0),
        Err(ErroGuardados::SemCofre)
    ));
    let trancado = c.servico(Dependencias {
        cifrador: Some(Arc::new(CofreFalso { disponivel: false })),
        ..c.deps()
    });
    assert!(matches!(
        trancado.definir_cookies("instagram", cookies, T0),
        Err(ErroGuardados::SemCofre)
    ));
    assert!(db::plataformas_com_cookies(c.conn()).unwrap().is_empty());
}

#[test]
fn download_interrompido_recomeca_ao_retomar() {
    let c = Cenario::novo();
    let s = c.servico(c.deps());
    let id = s
        .adicionar("https://youtu.be/q", "", &[], None, T0)
        .unwrap()
        .id;
    db::marcar_baixando(c.conn(), id).unwrap(); // o agente caiu no meio
    assert!(
        db::proximos_downloads(c.conn(), T0 + 10, 10)
            .unwrap()
            .is_empty()
    );
    let r = s.processar(T0 + 10, 10).unwrap();
    assert_eq!((r.recuperados, r.baixados), (1, 1));
}

#[test]
fn transcricao_tenta_de_novo_e_depois_desiste() {
    let mut c = Cenario::novo();
    let (url, pedidos) = servidor_whisper(|n| {
        if n < 1 {
            (503, "ocupado".into())
        } else {
            (200, resposta_verbose())
        }
    });
    let t: Arc<dyn Transcritor> = Arc::new(HttpTranscritor::novo(
        &url,
        "m",
        None,
        None,
        std::time::Duration::from_secs(10),
    ));
    let s = c.servico(Dependencias {
        transcritor: Some(t),
        ..c.deps()
    });
    let id = s
        .adicionar("https://youtu.be/t", "", &[], None, T0)
        .unwrap()
        .id;
    let r = s.processar(T0, 10).unwrap();
    assert_eq!((r.baixados, r.transcritos, r.falhas_transcricao), (1, 0, 1));
    assert_eq!(info(&c, id).transcricao, EstadoTranscricao::Pendente);
    assert_eq!(
        s.processar(T0 + 10, 10).unwrap().transcritos,
        0,
        "ainda no backoff"
    );
    assert_eq!(s.processar(T0 + HORA, 10).unwrap().transcritos, 1);
    assert_eq!(pedidos.lock().unwrap().len(), 2);

    // Serviço que nunca responde bem: desiste depois do máximo de tentativas.
    c.cfg.max_tentativas_transcricao = 2;
    let (url2, _) = servidor_whisper(|_| (500, "erro".into()));
    let t2: Arc<dyn Transcritor> = Arc::new(HttpTranscritor::novo(
        &url2,
        "m",
        None,
        None,
        std::time::Duration::from_secs(10),
    ));
    let s2 = c.servico(Dependencias {
        transcritor: Some(t2),
        ..c.deps()
    });
    let id2 = s2
        .adicionar("https://youtu.be/t2", "", &[], None, T0)
        .unwrap()
        .id;
    s2.processar(T0, 10).unwrap();
    s2.processar(T0 + HORA, 10).unwrap();
    assert_eq!(info(&c, id2).transcricao, EstadoTranscricao::Desistiu);
}

#[test]
fn tags_sugeridas_so_valem_depois_de_aceitas_e_recusadas_nao_voltam() {
    let c = Cenario::novo();
    let (url, _) = servidor_whisper(|_| (200, resposta_verbose()));
    let sug = Arc::new(SugestorFalso {
        tags: vec![
            "Fórmula 1".into(),
            "Gilles Villeneuve".into(),
            "ferrari".into(),
            "corrida".into(),
        ],
        chamadas: Mutex::default(),
        fora_do_ar: false,
    });
    let deps = Dependencias {
        transcritor: Some(Arc::new(HttpTranscritor::novo(
            &url,
            "m",
            None,
            None,
            std::time::Duration::from_secs(10),
        ))),
        sugestor: Some(sug.clone()),
        ..c.deps()
    };
    let s = c.servico(deps);
    let id = s
        .adicionar("https://youtu.be/s", "", &["corrida".into()], None, T0)
        .unwrap()
        .id;
    let r = s.processar(T0, 10).unwrap();
    assert_eq!(r.tags_sugeridas, 1);

    // A IA viu a transcrição e as Tags que já existem.
    let visto = sug.chamadas.lock().unwrap()[0].clone();
    assert!(visto.transcricao.contains("Gilles Villeneuve"));
    assert_eq!(visto.tags_atuais, vec!["corrida"]);

    // Sugeridas não são Tags: não aparecem em `tags` nem na busca por Tag.
    let i = info(&c, id);
    assert_eq!(i.tags, vec!["corrida"]);
    assert_eq!(
        i.tags_sugeridas,
        vec!["ferrari", "fórmula 1", "gilles villeneuve"]
    );
    assert!(
        db::buscar(c.conn(), "ferrari", 10)
            .unwrap()
            .iter()
            .all(|a| a.origem != OrigemAchado::Tags)
    );

    // Aceitar uma: vira Tag e entra no metadados.json e na busca por Tag.
    assert_eq!(
        s.aceitar_tags(id, &["Ferrari".into()], T0 + 1).unwrap(),
        vec!["ferrari"]
    );
    // Recusar outra: some das sugeridas.
    assert_eq!(
        s.recusar_tags(id, &["fórmula 1".into()], T0 + 2).unwrap(),
        vec!["fórmula 1"]
    );
    let i = info(&c, id);
    assert_eq!(i.tags, vec!["corrida", "ferrari"]);
    assert_eq!(i.tags_sugeridas, vec!["gilles villeneuve"]);
    assert!(
        db::buscar(c.conn(), "ferrari", 10)
            .unwrap()
            .iter()
            .any(|a| a.origem == OrigemAchado::Tags)
    );
    let meta =
        std::fs::read_to_string(c.pasta().join(format!("{id:06}-youtube/metadados.json"))).unwrap();
    assert!(meta.contains("\"ferrari\""));

    // Pedir sugestões de novo: a recusada não volta, a aceita não é proposta outra vez.
    c.conn()
        .execute("UPDATE guardados SET sugestao_pendente = 1", [])
        .unwrap();
    s.processar(T0 + 3, 10).unwrap();
    let i = info(&c, id);
    assert_eq!(i.tags_sugeridas, vec!["gilles villeneuve"]);
    assert_eq!(
        sug.chamadas.lock().unwrap()[1].tags_recusadas,
        vec!["fórmula 1"]
    );

    // Aceitar todas (lista vazia).
    assert_eq!(
        s.aceitar_tags(id, &[], T0 + 4).unwrap(),
        vec!["gilles villeneuve"]
    );
    assert!(info(&c, id).tags_sugeridas.is_empty());
}

#[test]
fn sem_ia_ou_com_a_chave_ia_pausada_segue_sem_sugestao_e_retoma_depois() {
    let c = Cenario::novo();
    let (url, _) = servidor_whisper(|_| (200, resposta_verbose()));
    let sug = Arc::new(SugestorFalso {
        tags: vec!["automobilismo".into()],
        chamadas: Mutex::default(),
        fora_do_ar: false,
    });
    let mk = || Dependencias {
        transcritor: Some(Arc::new(HttpTranscritor::novo(
            &url,
            "m",
            None,
            None,
            std::time::Duration::from_secs(10),
        ))),
        sugestor: Some(sug.clone()),
        ..c.deps()
    };
    let s = c.servico(mk());
    let id = s
        .adicionar("https://youtu.be/ia", "", &[], None, T0)
        .unwrap()
        .id;
    db::definir_chave(c.conn(), "ia", true).unwrap();
    let r = s.processar(T0, 10).unwrap();
    assert_eq!(
        (r.baixados, r.transcritos, r.tags_sugeridas),
        (1, 1, 0),
        "o resto segue sem IA"
    );
    assert!(sug.chamadas.lock().unwrap().is_empty());
    assert!(info(&c, id).tags_sugeridas.is_empty());
    db::definir_chave(c.conn(), "ia", false).unwrap();
    assert_eq!(s.processar(T0 + 1, 10).unwrap().tags_sugeridas, 1);
    assert_eq!(info(&c, id).tags_sugeridas, vec!["automobilismo"]);

    // IA fora do ar: nada quebra e a etapa continua pendente.
    let fora = Arc::new(SugestorFalso {
        tags: vec![],
        chamadas: Mutex::default(),
        fora_do_ar: true,
    });
    let s2 = c.servico(Dependencias {
        sugestor: Some(fora),
        ..mk()
    });
    let id2 = s2
        .adicionar("https://youtu.be/ia2", "", &[], None, T0)
        .unwrap()
        .id;
    assert_eq!(s2.processar(T0 + 2, 10).unwrap().tags_sugeridas, 0);
    let pendente: i64 = c
        .conn()
        .query_row(
            "SELECT sugestao_pendente FROM guardados WHERE id = ?1",
            [id2],
            |l| l.get(0),
        )
        .unwrap();
    assert_eq!(pendente, 1);
}

#[test]
fn chave_guardados_pausada_congela_o_trabalho_mas_adicionar_continua() {
    let c = Cenario::novo();
    let s = c.servico(c.deps());
    db::definir_chave(c.conn(), "guardados", true).unwrap();
    let id = s
        .adicionar("https://youtu.be/p", "", &[], None, T0)
        .unwrap()
        .id;
    let r = s.processar(T0, 10).unwrap();
    assert!(r.pausado);
    assert_eq!(info(&c, id).estado, EstadoGuardado::Pendente);
    assert!(c.ytdlp.chamadas().is_empty());
    db::definir_chave(c.conn(), "guardados", false).unwrap();
    assert_eq!(s.processar(T0, 10).unwrap().baixados, 1);
}

#[test]
fn remover_move_tudo_para_a_lixeira_e_tira_da_busca() {
    let c = Cenario::novo();
    let lix = tempfile::tempdir().unwrap();
    let lixeira = Arc::new(LixeiraFalsa {
        destino: lix.path().to_path_buf(),
        movidos: Mutex::default(),
    });
    let s = c.servico(Dependencias {
        lixeira: Some(lixeira.clone()),
        ..c.deps()
    });
    let id = s
        .adicionar(
            "https://youtu.be/r",
            "palavraunica",
            &["a".into()],
            None,
            T0,
        )
        .unwrap()
        .id;
    s.processar(T0, 10).unwrap();
    assert_eq!(db::buscar(c.conn(), "palavraunica", 10).unwrap().len(), 1);
    let antes = arvore(&c.pasta())
        .iter()
        .filter(|f| f.contains(':'))
        .count();
    assert!(antes >= 3, "midia, info.json e metadados");

    assert_eq!(s.remover(id).unwrap(), antes);
    assert_eq!(
        std::fs::read_dir(lix.path()).unwrap().count(),
        antes,
        "tudo foi movido, nada apagado"
    );
    assert_eq!(
        arvore(&c.pasta())
            .iter()
            .filter(|f| f.contains(':'))
            .count(),
        0
    );
    assert_eq!(info(&c, id).estado, EstadoGuardado::Removido);
    assert!(db::buscar(c.conn(), "palavraunica", 10).unwrap().is_empty());
    assert!(db::listar(c.conn(), None, None, 10).unwrap().is_empty());
    assert_eq!(s.remover(id).unwrap(), 0, "idempotente");
    // Sem Lixeira, recusa.
    let s2 = c.servico(c.deps());
    let id2 = s2
        .adicionar("https://youtu.be/r2", "", &[], None, T0)
        .unwrap()
        .id;
    assert!(matches!(s2.remover(id2), Err(ErroGuardados::SemLixeira)));
}

#[test]
fn escreve_somente_dentro_da_pasta_dos_guardados() {
    let c = Cenario::novo();
    let (url, _) = servidor_whisper(|_| (200, resposta_verbose()));
    let lix = tempfile::tempdir().unwrap();
    let deps = Dependencias {
        transcritor: Some(Arc::new(HttpTranscritor::novo(
            &url,
            "m",
            None,
            None,
            std::time::Duration::from_secs(10),
        ))),
        sugestor: Some(Arc::new(SugestorFalso {
            tags: vec!["x".into()],
            chamadas: Mutex::default(),
            fora_do_ar: false,
        })),
        cifrador: Some(Arc::new(CofreFalso { disponivel: true })),
        lixeira: Some(Arc::new(LixeiraFalsa {
            destino: lix.path().to_path_buf(),
            movidos: Mutex::default(),
        })),
        ..c.deps()
    };
    let s = c.servico(deps);
    let fora_antes = arvore(&c.mundo.path().join("intocado"));
    let mundo_antes: BTreeSet<String> = arvore(c.mundo.path())
        .into_iter()
        .filter(|f| !f.starts_with("guardados"))
        .collect();
    let a = s
        .adicionar("https://youtu.be/w1", "t", &["a".into()], None, T0)
        .unwrap()
        .id;
    let b = s
        .adicionar("https://youtu.be/w2", "t", &[], None, T0)
        .unwrap()
        .id;
    c.ytdlp.modo("ok");
    s.processar(T0, 10).unwrap();
    s.aceitar_tags(a, &[], T0).unwrap();
    s.adicionar_tags(b, &["z".into()]).unwrap();
    s.remover(b).unwrap();
    assert_eq!(arvore(&c.mundo.path().join("intocado")), fora_antes);
    let mundo_depois: BTreeSet<String> = arvore(c.mundo.path())
        .into_iter()
        .filter(|f| !f.starts_with("guardados"))
        .collect();
    assert_eq!(
        mundo_depois, mundo_antes,
        "nada fora da Pasta dos Guardados mudou"
    );
    // Dentro da pasta só há subpastas de Guardados.
    for f in arvore(&c.pasta()) {
        assert!(f.starts_with("0000"), "{f}");
    }
}

#[test]
fn ingerir_confirma_o_que_gravou_e_nao_trava_em_link_ruim() {
    let c = Cenario::novo();
    let s = c.servico(c.deps());
    let envio = |id: &str, url: &str| Envio {
        id: id.into(),
        url: url.into(),
        texto: format!("texto {id}"),
        tags: vec!["ig".into()],
        origem_texto: Some(if id == "e1" { "voice_device" } else { "typed" }.into()),
        compartilhado_em: Some(1_796_000_000),
        ..Envio::default()
    };
    let mut fonte = FonteEmMemoria::novo(vec![
        envio("e1", "https://youtu.be/i1"),
        envio("e2", "https://www.youtube.com/watch?v=i1&utm_x=1"),
        envio("e3", "isto não é link"),
    ]);
    let r = s.ingerir(&mut fonte, T0).unwrap();
    assert_eq!(
        (r.novos, r.repetidos, r.rejeitados, r.adiados),
        (1, 1, 1, 0)
    );
    assert_eq!(fonte.confirmados().len(), 2);
    assert_eq!(
        fonte.rejeitados().len(),
        1,
        "link ruim é recusado com motivo"
    );
    assert_eq!(fonte.rejeitados()[0].0, "e3");
    assert_eq!(fonte.restantes(), 0);
    let todos = db::listar(c.conn(), None, None, 10).unwrap();
    assert_eq!(todos.len(), 1);
    let g = db::obter(c.conn(), todos[0].id).unwrap().unwrap();
    assert!(g.texto.contains("texto e2"));
    assert_eq!(
        g.origem_texto.as_deref(),
        Some("voice_device"),
        "vale o pior selo entre os envios do mesmo link"
    );
    assert_eq!(g.compartilhado_em, Some(1_796_000_000));
}

#[test]
fn receber_e_idempotente_por_envio() {
    let c = Cenario::novo();
    let s = c.servico(c.deps());
    let e = Envio {
        id: "share-0000000001".into(),
        url: "https://youtu.be/r1".into(),
        texto: "ver depois".into(),
        tags: vec!["F1".into()],
        origem_texto: Some("voice_service".into()),
        compartilhado_em: Some(1_796_000_000),
        ..Envio::default()
    };
    let a = s.receber(&e, T0).unwrap();
    assert!(a.novo && !a.ja_recebido);
    // Reentrega (lease vencido): mesmo Guardado, nada muda, nem com texto diferente.
    let b = s
        .receber(
            &Envio {
                texto: "outro texto".into(),
                ..e.clone()
            },
            T0 + 400,
        )
        .unwrap();
    assert_eq!((b.id, b.novo, b.ja_recebido), (a.id, false, true));
    let g = db::obter(c.conn(), a.id).unwrap().unwrap();
    assert_eq!(g.texto, "ver depois");
    assert_eq!(g.tags, vec!["f1".to_string()]);
    assert_eq!(db::listar(c.conn(), None, None, 10).unwrap().len(), 1);
    // `metadados.json` guarda a origem do texto.
    let meta = std::fs::read_to_string(
        c.pasta()
            .join(g.pasta.as_deref().unwrap())
            .join("metadados.json"),
    )
    .unwrap();
    assert!(meta.contains("voice_service"), "{meta}");
}

#[test]
fn listar_filtra_por_estado_e_tag() {
    let c = Cenario::novo();
    let s = c.servico(c.deps());
    let a = s
        .adicionar("https://youtu.be/l1", "", &["x".into()], None, T0)
        .unwrap()
        .id;
    let _b = s
        .adicionar("https://youtu.be/l2", "", &["y".into()], None, T0 + 1)
        .unwrap()
        .id;
    c.ytdlp.modo("rede");
    s.processar(T0 + 1, 10).unwrap();
    assert_eq!(
        db::listar(c.conn(), Some(EstadoGuardado::SemMidia), None, 10)
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        db::listar(c.conn(), None, Some("X"), 10)
            .unwrap()
            .iter()
            .map(|g| g.id)
            .collect::<Vec<_>>(),
        vec![a]
    );
    assert_eq!(
        db::listar(c.conn(), Some(EstadoGuardado::ComMidia), None, 10)
            .unwrap()
            .len(),
        0
    );
}
