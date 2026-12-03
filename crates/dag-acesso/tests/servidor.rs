#![allow(clippy::unwrap_used)]
//! O servidor do Acesso Direto de ponta a ponta: pareamento, autenticação, revogação, busca,
//! Range, Raiz Privada e leitura de Contêiner em fluxo, sobre um Catálogo de verdade e um
//! cliente HTTP cru.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};

use dag_acesso::token::{base64url, hex, sha256};
use dag_acesso::{Contexto, Escritor, ServidorHttp};
use dag_core::{AcaoAcesso, DadosAcesso};
use dag_store::Catalogo;
use dag_store::acervo::indexar_lote;
use dag_store::acesso as db;
use serde_json::{Value, json};

/// Escritor de teste: faz o que o agente faz, direto no Catálogo.
struct EscritorTeste(Mutex<Catalogo>);

impl Escritor for EscritorTeste {
    fn executar(&self, acao: AcaoAcesso) -> Result<DadosAcesso, (String, String)> {
        let c = self.0.lock().unwrap();
        let conn = c.armazem().conexao();
        match acao {
            AcaoAcesso::Consumir {
                codigo_hash,
                aparelho_id,
                nome,
                chave_hash,
            } => {
                let h = |t: &str| -> Vec<u8> {
                    (0..t.len() / 2)
                        .map(|i| u8::from_str_radix(&t[2 * i..2 * i + 2], 16).unwrap())
                        .collect()
                };
                if db::parear(
                    conn,
                    &h(&codigo_hash),
                    &aparelho_id,
                    &nome,
                    &h(&chave_hash),
                    1_800_000_000,
                )
                .unwrap()
                {
                    Ok(DadosAcesso::Pareado { aparelho_id })
                } else {
                    Err(("pareamento_invalido".into(), "x".into()))
                }
            }
            _ => Err(("nao_implementado".into(), "x".into())),
        }
    }
}

struct Resp {
    status: u16,
    cab: Vec<(String, String)>,
    corpo: Vec<u8>,
}

impl Resp {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.corpo).unwrap()
    }
    fn cab(&self, n: &str) -> Option<&str> {
        self.cab
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(n))
            .map(|(_, v)| v.as_str())
    }
}

fn http(
    a: SocketAddr,
    metodo: &str,
    alvo: &str,
    chave: Option<&str>,
    extra: &[(&str, &str)],
    corpo: &str,
) -> Resp {
    let mut s = TcpStream::connect(a).unwrap();
    let mut req = format!("{metodo} {alvo} HTTP/1.1\r\nHost: x\r\nConnection: close\r\n");
    if let Some(c) = chave {
        req.push_str(&format!("Authorization: Bearer {c}\r\n"));
    }
    for (k, v) in extra {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str(&format!("Content-Length: {}\r\n\r\n{corpo}", corpo.len()));
    s.write_all(req.as_bytes()).unwrap();
    let mut bruto = Vec::new();
    s.read_to_end(&mut bruto).unwrap();
    let fim = bruto.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let cab_txt = String::from_utf8_lossy(&bruto[..fim]).into_owned();
    let mut linhas = cab_txt.lines();
    let status = linhas
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let cab = linhas
        .map(|l| {
            let (k, v) = l.split_once(':').unwrap();
            (k.trim().to_string(), v.trim().to_string())
        })
        .collect();
    Resp {
        status,
        cab,
        corpo: bruto[fim + 4..].to_vec(),
    }
}

struct Cenario {
    _dir: tempfile::TempDir,
    addr: SocketAddr,
    _srv: ServidorHttp,
    escritor: Arc<EscritorTeste>,
    raiz: std::path::PathBuf,
}

fn gravar(p: &Path, bytes: &[u8]) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, bytes).unwrap();
}

fn cenario() -> Cenario {
    let dir = tempfile::tempdir().unwrap();
    let raiz = dir.path().canonicalize().unwrap();
    let cat_path = raiz.join("catalogo.db");
    let cat = Catalogo::abrir(&cat_path).unwrap();
    {
        let c = cat.armazem().conexao();
        c.execute(
            "INSERT INTO volumes (id, platform_id, mounted) VALUES (1, 'v1', 1)",
            [],
        )
        .unwrap();
        // Duas Raízes: uma pública e uma privada.
        let pub_dir = raiz.join("publica");
        let priv_dir = raiz.join("privada");
        let mut fid = 0;
        let mut arquivos = Vec::new();
        for (dir, nome, bytes) in [
            (
                &pub_dir,
                "relatorio-vila.txt",
                b"0123456789abcdefghij".to_vec(),
            ),
            (&pub_dir, "Ação especial.pdf", b"%PDF-1.4 fake".to_vec()),
            (&priv_dir, "segredo-vila.txt", b"nao deve sair".to_vec()),
        ] {
            let p = dir.join(nome);
            gravar(&p, &bytes);
            arquivos.push((dir.clone(), p));
        }
        for d in [&pub_dir, &priv_dir] {
            fid += 1;
            let raw = d.to_str().unwrap().as_bytes().to_vec();
            c.execute(
                "INSERT INTO folders (id, volume_id, parent_folder_id, path_raw, path_display, name_raw, name_display)
                 VALUES (?1, 1, NULL, ?2, ?3, ?2, ?3)",
                rusqlite::params![fid, raw, d.to_str().unwrap()],
            )
            .unwrap();
        }
        for (d, p) in &arquivos {
            let pasta = if d == &pub_dir { 1 } else { 2 };
            let nome = p.file_name().unwrap().to_str().unwrap();
            let raw = p.to_str().unwrap().as_bytes().to_vec();
            c.execute(
                "INSERT INTO files (volume_id, folder_id, path_raw, path_display, name_raw, name_display, logical_bytes)
                 VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6)",
                rusqlite::params![pasta, raw, p.to_str().unwrap(), nome.as_bytes(), nome, std::fs::metadata(p).unwrap().len() as i64],
            )
            .unwrap();
        }
        // Um Guardado com mídia e transcrição.
        let guardados = raiz.join("guardados");
        gravar(
            &guardados.join("g1").join("video.mp4"),
            b"VIDEOBYTES-0123456789",
        );
        c.execute(
            "INSERT INTO configuracoes (chave, valor) VALUES ('guardados.config', ?1)",
            [json!({"pasta": guardados.to_str().unwrap()}).to_string()],
        )
        .unwrap();
        c.execute(
            "INSERT INTO guardados (id, url, url_canonica, recebido_em, titulo, estado, pasta, midia, transcricao_estado, plataforma)
             VALUES (1, 'https://youtu.be/abc', 'yt:abc', 1, 'Palestra sobre Villeneuve', 'com_midia', 'g1', 'video.mp4', 'pronta', 'youtube')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO guardado_segmentos (guardado_id, ordem, inicio_s, fim_s, texto) VALUES (1, 0, 754.2, 760.0, 'a história da vila velha')",
            [],
        )
        .unwrap();
        // Falante nomeado num segundo segmento e arquivos da Captura da Página.
        c.execute(
            "INSERT INTO guardado_segmentos (guardado_id, ordem, inicio_s, fim_s, texto, falante) VALUES (1, 1, 761.0, 765.0, 'concordo', 'Falante 2')",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO guardado_falantes (guardado_id, rotulo, nome, nome_chave) VALUES (1, 'Falante 2', 'Ana', 'ana')",
            [],
        )
        .unwrap();
        gravar(
            &guardados.join("g1").join("captura.txt"),
            b"TEXTO-DA-PAGINA",
        );
        gravar(&guardados.join("g1").join("imagem-01.jpg"), b"JPEGBYTES");
        c.execute(
            "INSERT INTO guardados_fts (texto, guardado_id, origem, inicio_s) VALUES ('a história da vila velha', 1, 'transcricao', 754.2)",
            [],
        )
        .unwrap();
        // Um livro com formato PDF.
        c.execute(
            "INSERT INTO bibliotecas_calibre (id, caminho, papel, criado_em, atualizado_em) VALUES (1, '/b', 'homologada', 1, 1)",
            [],
        )
        .unwrap();
        c.execute(
            "INSERT INTO livros_homologados (id, biblioteca_id, calibre_id, titulo, titulo_norm, autores_json, atualizado_em)
             VALUES (1, 1, 1, 'Duna', 'duna', '[\"Frank Herbert\"]', 1)",
            [],
        )
        .unwrap();
        let pdf = raiz.join("publica").join("duna.pdf");
        gravar(&pdf, b"%PDF duna");
        c.execute(
            "INSERT INTO formatos_homologados (livro_id, biblioteca_id, formato, caminho, tamanho) VALUES (1, 1, 'PDF', ?1, 9)",
            [pdf.to_str().unwrap()],
        )
        .unwrap();
        // Indexa tudo (a fila e o preenchimento inicial).
        while indexar_lote(c, 100).unwrap().processados > 0 {}
        // Raiz Privada.
        db::marcar_raiz_privada(c, priv_dir.to_str().unwrap().as_bytes(), 1).unwrap();
        // Código de pareamento conhecido.
        db::criar_codigo(c, &sha256(b"ABCD2345"), 1_800_000_000 - 10).unwrap();
    }
    let escritor = Arc::new(EscritorTeste(Mutex::new(cat)));
    let mut ctx = Contexto::novo(cat_path, escritor.clone(), [5u8; 32], "9.9.9");
    ctx.relogio = Box::new(|| 1_800_000_000);
    let srv = dag_acesso::iniciar(Arc::new(ctx), "127.0.0.1:0".parse().unwrap()).unwrap();
    Cenario {
        _dir: dir,
        addr: srv.endereco(),
        _srv: srv,
        escritor,
        raiz,
    }
}

fn parear(c: &Cenario) -> String {
    let r = http(
        c.addr,
        "POST",
        "/v1/pareamento",
        None,
        &[],
        r#"{"codigo":"abcd2345","nomeAparelho":"Tablet do Chico"}"#,
    );
    assert_eq!(r.status, 201, "{:?}", String::from_utf8_lossy(&r.corpo));
    let j = r.json();
    assert!(j["aparelhoId"].as_str().unwrap().starts_with("ap_"));
    let chave = j["chave"].as_str().unwrap().to_string();
    assert_eq!(chave.len(), 43);
    chave
}

#[test]
fn pareamento_autenticacao_e_revogacao() {
    let c = cenario();
    // Sem chave: 401. Com chave inventada: 401.
    assert_eq!(http(c.addr, "GET", "/v1/saude", None, &[], "").status, 401);
    assert_eq!(
        http(c.addr, "GET", "/v1/saude", Some("x"), &[], "").status,
        401
    );
    let chave = parear(&c);
    // O código vale uma vez só.
    let de_novo = http(
        c.addr,
        "POST",
        "/v1/pareamento",
        None,
        &[],
        r#"{"codigo":"ABCD2345"}"#,
    );
    assert_eq!(de_novo.status, 401);
    assert_eq!(de_novo.json()["error"]["code"], "PAIRING_INVALID");
    let s = http(c.addr, "GET", "/v1/saude", Some(&chave), &[], "");
    assert_eq!(s.status, 200);
    assert_eq!(
        s.json(),
        json!({"versao": "9.9.9", "aparelho": "Tablet do Chico"})
    );
    // O Catálogo só tem o SHA-256 da chave.
    {
        let g = c.escritor.0.lock().unwrap();
        let hash: Vec<u8> = g
            .armazem()
            .conexao()
            .query_row("SELECT chave_hash FROM aparelhos_pareados", [], |l| {
                l.get(0)
            })
            .unwrap();
        assert_eq!(hash, sha256(chave.as_bytes()));
        assert_ne!(hash, chave.as_bytes());
    }
    // Revogar derruba a chave na hora.
    let id = {
        let g = c.escritor.0.lock().unwrap();
        let id = db::listar_aparelhos(g.armazem().conexao()).unwrap()[0]
            .id
            .clone();
        db::revogar_aparelho(g.armazem().conexao(), &id, 5).unwrap();
        id
    };
    assert!(id.starts_with("ap_"));
    assert_eq!(
        http(c.addr, "GET", "/v1/saude", Some(&chave), &[], "").status,
        401
    );
}

#[test]
fn cinco_erros_bloqueiam_o_pareamento() {
    let c = cenario();
    for _ in 0..5 {
        let r = http(
            c.addr,
            "POST",
            "/v1/pareamento",
            None,
            &[],
            r#"{"codigo":"ZZZZZZZZ"}"#,
        );
        assert_eq!(r.status, 401);
    }
    // Agora até o código certo é recusado.
    let r = http(
        c.addr,
        "POST",
        "/v1/pareamento",
        None,
        &[],
        r#"{"codigo":"ABCD2345"}"#,
    );
    assert_eq!(r.status, 429);
    assert_eq!(r.json()["error"]["code"], "RATE_LIMITED");
}

#[test]
fn busca_com_prefixo_destaques_e_raiz_privada() {
    let c = cenario();
    let k = parear(&c);
    let r = http(c.addr, "GET", "/v1/busca?q=vi", Some(&k), &[], "");
    assert_eq!(r.status, 200);
    let j = r.json();
    let res = j["resultados"].as_array().unwrap();
    let titulos: Vec<&str> = res.iter().map(|x| x["titulo"].as_str().unwrap()).collect();
    assert!(titulos.contains(&"relatorio-vila.txt"), "{titulos:?}");
    // A Raiz Privada nunca aparece, nem pelo caminho.
    assert!(
        !titulos.iter().any(|t| t.contains("segredo")),
        "{titulos:?}"
    );
    let g = http(
        c.addr,
        "GET",
        "/v1/busca?q=hist%C3%B3ria%20vila&tipos=guardado",
        Some(&k),
        &[],
        "",
    )
    .json();
    let a = &g["resultados"][0];
    assert_eq!(a["tipo"], "guardado");
    assert_eq!(a["instanteS"], 754.2);
    assert_eq!(a["linkOriginal"], "https://youtu.be/abc?t=754s");
    assert_eq!(a["abrivel"], true);
    // Destaques em UTF-16 sobre o trecho devolvido.
    let trecho: Vec<u16> = a["trecho"].as_str().unwrap().encode_utf16().collect();
    let d = a["destaques"][0].as_array().unwrap();
    let (i, f) = (
        d[0].as_u64().unwrap() as usize,
        d[1].as_u64().unwrap() as usize,
    );
    assert!(
        String::from_utf16_lossy(&trecho[i..f])
            .to_lowercase()
            .starts_with("hist")
    );
    // Sem acento também acha ("remove_diacritics 2"), no nome do arquivo.
    let p = http(
        c.addr,
        "GET",
        "/v1/busca?q=acao&tipos=arquivo",
        Some(&k),
        &[],
        "",
    )
    .json();
    assert_eq!(p["resultados"][0]["titulo"], "Ação especial.pdf");
    // Livro e tipo inválido.
    let l = http(
        c.addr,
        "GET",
        "/v1/busca?q=herb&tipos=livro",
        Some(&k),
        &[],
        "",
    )
    .json();
    assert_eq!(l["resultados"][0]["id"], "l1");
    assert_eq!(
        http(c.addr, "GET", "/v1/busca?q=a&tipos=foto", Some(&k), &[], "").status,
        400
    );
    assert_eq!(
        http(c.addr, "GET", "/v1/busca", Some(&k), &[], "").status,
        400
    );
    // Paginação por cursor opaco.
    let p1 = http(
        c.addr,
        "GET",
        "/v1/busca?q=vila&limite=1",
        Some(&k),
        &[],
        "",
    )
    .json();
    assert_eq!(p1["resultados"].as_array().unwrap().len(), 1);
    let cur = p1["proximo"].as_str().unwrap();
    let p2 = http(
        c.addr,
        "GET",
        &format!("/v1/busca?q=vila&limite=1&cursor={cur}"),
        Some(&k),
        &[],
        "",
    )
    .json();
    assert_ne!(p1["resultados"][0]["id"], p2["resultados"][0]["id"]);
    // Marcar a Raiz pública como privada some com os resultados sem reindexar.
    {
        let g = c.escritor.0.lock().unwrap();
        db::marcar_raiz_privada(
            g.armazem().conexao(),
            c.raiz.join("publica").to_str().unwrap().as_bytes(),
            2,
        )
        .unwrap();
    }
    let depois = http(
        c.addr,
        "GET",
        "/v1/busca?q=vila&tipos=arquivo",
        Some(&k),
        &[],
        "",
    )
    .json();
    assert!(depois["resultados"].as_array().unwrap().is_empty());
}

#[test]
fn itens_abrir_e_conteudo_com_range() {
    let c = cenario();
    let k = parear(&c);
    let busca = http(
        c.addr,
        "GET",
        "/v1/busca?q=relatorio&tipos=arquivo",
        Some(&k),
        &[],
        "",
    )
    .json();
    let id = busca["resultados"][0]["id"].as_str().unwrap().to_string();
    let det = http(c.addr, "GET", &format!("/v1/itens/{id}"), Some(&k), &[], "").json();
    assert_eq!(det["titulo"], "relatorio-vila.txt");
    assert_eq!(det["tamanho"], 20);
    let ab = http(
        c.addr,
        "POST",
        &format!("/v1/itens/{id}/abrir"),
        Some(&k),
        &[],
        "",
    );
    assert_eq!(ab.status, 200);
    let url = ab.json()["url"].as_str().unwrap().to_string();
    assert!(url.starts_with(&format!("/v1/conteudo/{id}?t=")));
    // O conteúdo não pede Authorization: só o token.
    let inteiro = http(c.addr, "GET", &url, None, &[], "");
    assert_eq!(inteiro.status, 200);
    assert_eq!(inteiro.corpo, b"0123456789abcdefghij");
    assert_eq!(inteiro.cab("Accept-Ranges"), Some("bytes"));
    let r = http(c.addr, "GET", &url, None, &[("Range", "bytes=5-9")], "");
    assert_eq!(r.status, 206);
    assert_eq!(r.corpo, b"56789");
    assert_eq!(r.cab("Content-Range"), Some("bytes 5-9/20"));
    let fim = http(c.addr, "GET", &url, None, &[("Range", "bytes=-4")], "");
    assert_eq!(fim.corpo, b"ghij");
    let ruim = http(c.addr, "GET", &url, None, &[("Range", "bytes=50-")], "");
    assert_eq!(ruim.status, 416);
    assert_eq!(ruim.cab("Content-Range"), Some("bytes */20"));
    // Token de outro item não serve; token adulterado também não.
    let outro = http(c.addr, "GET", "/v1/conteudo/a2?t=x.y", None, &[], "");
    assert_eq!(outro.status, 401);
    let t = url.split("t=").nth(1).unwrap();
    assert_eq!(
        http(
            c.addr,
            "GET",
            &format!("/v1/conteudo/a2?t={t}"),
            None,
            &[],
            ""
        )
        .status,
        401
    );
    // O Guardado abre a mídia, e o livro abre o PDF (anexos são itens válidos).
    let g = http(c.addr, "POST", "/v1/itens/g1/abrir", Some(&k), &[], "").json();
    let gc = http(
        c.addr,
        "GET",
        g["url"].as_str().unwrap(),
        None,
        &[("Range", "bytes=0-4")],
        "",
    );
    assert_eq!((gc.status, gc.corpo.as_slice()), (206, b"VIDEO".as_slice()));
    assert_eq!(gc.cab("Content-Type"), Some("video/mp4"));
    let gd = http(c.addr, "GET", "/v1/itens/g1", Some(&k), &[], "").json();
    assert_eq!(gd["segmentos"][0]["falante"], "Falante 1");
    assert_eq!(gd["segmentos"][0]["inicioS"], 754.2);
    assert_eq!(gd["segmentos"][1]["falante"], "Ana");
    // Anexos: os arquivos da Captura, com ids que abrem em /itens/{id} e em /abrir/conteúdo.
    let anexos = gd["anexos"].as_array().unwrap();
    let rotulos: Vec<&str> = anexos
        .iter()
        .map(|a| a["rotulo"].as_str().unwrap())
        .collect();
    assert_eq!(rotulos, ["Texto da página", "Imagem 01"]);
    let txt = anexos[0]["id"].as_str().unwrap().to_string();
    assert_eq!(
        http(
            c.addr,
            "GET",
            &format!("/v1/itens/{txt}"),
            Some(&k),
            &[],
            ""
        )
        .status,
        200
    );
    let ab = http(
        c.addr,
        "POST",
        &format!("/v1/itens/{txt}/abrir"),
        Some(&k),
        &[],
        "",
    )
    .json();
    let conteudo = http(c.addr, "GET", ab["url"].as_str().unwrap(), None, &[], "");
    assert_eq!(conteudo.corpo, b"TEXTO-DA-PAGINA");
    // Um id de captura que não existe (ou de Guardado alheio) não abre.
    assert_eq!(
        http(c.addr, "GET", "/v1/itens/c1001", Some(&k), &[], "").status,
        404
    );
    let ld = http(c.addr, "GET", "/v1/itens/l1", Some(&k), &[], "").json();
    let anexo = ld["anexos"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(
        http(
            c.addr,
            "GET",
            &format!("/v1/itens/{anexo}"),
            Some(&k),
            &[],
            ""
        )
        .status,
        200
    );
    let lab = http(c.addr, "POST", "/v1/itens/l1/abrir", Some(&k), &[], "").json();
    let lc = http(c.addr, "GET", lab["url"].as_str().unwrap(), None, &[], "");
    assert_eq!(lc.corpo, b"%PDF duna");
    // Revogar o aparelho mata o token que ele já tinha.
    {
        let g = c.escritor.0.lock().unwrap();
        let ap = db::listar_aparelhos(g.armazem().conexao()).unwrap()[0]
            .id
            .clone();
        db::revogar_aparelho(g.armazem().conexao(), &ap, 9).unwrap();
    }
    assert_eq!(http(c.addr, "GET", &url, None, &[], "").status, 401);
}

#[test]
fn item_de_raiz_privada_nao_existe_nem_abre() {
    let c = cenario();
    let k = parear(&c);
    let id: i64 = {
        let g = c.escritor.0.lock().unwrap();
        g.armazem()
            .conexao()
            .query_row(
                "SELECT id FROM files WHERE name_display = 'segredo-vila.txt'",
                [],
                |l| l.get(0),
            )
            .unwrap()
    };
    assert_eq!(
        http(
            c.addr,
            "GET",
            &format!("/v1/itens/a{id}"),
            Some(&k),
            &[],
            ""
        )
        .status,
        404
    );
    assert_eq!(
        http(
            c.addr,
            "POST",
            &format!("/v1/itens/a{id}/abrir"),
            Some(&k),
            &[],
            ""
        )
        .status,
        404
    );
    // Mesmo com um token legítimo emitido antes da marcação, o conteúdo recusa.
    let t = dag_acesso::token::emitir(&[5u8; 32], &format!("a{id}"), "ap_x", 1_800_003_600);
    let r = http(
        c.addr,
        "GET",
        &format!("/v1/conteudo/a{id}?t={t}"),
        None,
        &[],
        "",
    );
    assert!(matches!(r.status, 401 | 404));
    assert!(!String::from_utf8_lossy(&r.corpo).contains("nao deve sair"));
}

#[test]
fn membro_de_conteiner_sai_em_fluxo() {
    use std::io::Cursor;
    let c = cenario();
    let k = parear(&c);
    // Um .tar na Raiz pública com um Membro, catalogado como o agente faria.
    let mut tar = Vec::new();
    {
        let mut b = tar::Builder::new(&mut tar);
        let dados = b"conteudo-do-membro";
        let mut h = tar::Header::new_gnu();
        h.set_size(dados.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        b.append_data(&mut h, "dir/nota.txt", Cursor::new(dados))
            .unwrap();
        b.finish().unwrap();
    }
    let caminho = c.raiz.join("publica").join("pacote.tar");
    gravar(&caminho, &tar);
    let id_membro = {
        let g = c.escritor.0.lock().unwrap();
        let conn = g.armazem().conexao();
        let nome = "pacote.tar";
        conn.execute(
            "INSERT INTO files (volume_id, folder_id, path_raw, path_display, name_raw, name_display, logical_bytes)
             VALUES (1, 1, ?1, ?2, ?3, ?5, ?4)",
            rusqlite::params![caminho.to_str().unwrap().as_bytes(), caminho.to_str().unwrap(), nome.as_bytes(), tar.len() as i64, nome],
        )
        .unwrap();
        let fid = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO membros (conteiner_file_id, ordem, caminho_raw, caminho_display, tipo, tamanho, estado)
             VALUES (?1, 0, CAST('dir/nota.txt' AS BLOB), 'dir/nota.txt', 'arquivo', 18, 'lido')",
            [fid],
        )
        .unwrap();
        conn.last_insert_rowid()
    };
    let id = format!("m{id_membro}");
    let ab = http(
        c.addr,
        "POST",
        &format!("/v1/itens/{id}/abrir"),
        Some(&k),
        &[],
        "",
    )
    .json();
    let url = ab["url"].as_str().unwrap();
    let todo = http(c.addr, "GET", url, None, &[], "");
    assert_eq!(
        (todo.status, todo.corpo.as_slice()),
        (200, b"conteudo-do-membro".as_slice())
    );
    let parte = http(c.addr, "GET", url, None, &[("Range", "bytes=9-14")], "");
    assert_eq!(
        (parte.status, parte.corpo.as_slice()),
        (206, b"do-mem".as_slice())
    );
    let _ = (base64url(b""), hex(b""));
}
