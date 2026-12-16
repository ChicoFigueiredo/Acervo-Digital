//! Compara o modo direto (Ollama local) com o IA Hub nos mesmos casos (piloto #10 do IA Hub).
//!
//! ```sh
//! DAG_IA_HUB_CHAVE=ihk_... cargo run --release -p dag-biblio-ia --example comparar_hub -- \
//!     <pasta de casos> [modelo Ollama] [Capacidade do Hub] [URL do Hub]
//! ```
//!
//! Os casos são os de `dag biblioteca ouro exportar --com-texto` (o gabarito não é usado: a
//! referência é a saída do modo direto). Imprime, por caso, quantos campos coincidem, e um resumo
//! em JSON com tempos, erros de esquema e revisões humanas de cada modo.
#![allow(clippy::unwrap_used, clippy::print_stdout, clippy::print_stderr)]

use std::path::PathBuf;
use std::time::{Duration, Instant};

use dag_biblio_ia::benchmark::carregar_casos;
use dag_biblio_ia::{
    Backend, Classificador, ClienteLlm, ConfigCliente, ModoHub, PapelModelo, PerfilModelo,
    ResultadoClassificacao, ViaHub,
};
use serde_json::{Value, json};

fn resumo(rs: &[ResultadoClassificacao], tempo: Duration) -> Value {
    let erros: Vec<String> = rs
        .iter()
        .flat_map(|r| r.registros.iter().filter_map(|g| g.erro.clone()))
        .collect();
    json!({
        "segundos": tempo.as_secs_f64(),
        "segundos_por_livro": tempo.as_secs_f64() / rs.len().max(1) as f64,
        "chamadas": rs.iter().map(|r| r.registros.len()).sum::<usize>(),
        "erros": erros,
        "rejeicoes_do_validador": rs.iter().map(|r| r.rejeicoes.len()).sum::<usize>(),
        "revisoes_humanas": rs.iter().map(|r| r.revisao_humana.len()).sum::<usize>(),
        "campos_conhecidos": rs.iter().map(|r| r.valores.iter().filter(|v| v.valor.is_some()).count()).sum::<usize>(),
    })
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let casos = carregar_casos(&PathBuf::from(&args[1])).unwrap();
    let modelo = args.get(2).map_or("gemma3:12b", String::as_str);
    let capacidade = args.get(3).map_or("llm-visao", String::as_str);
    let url = args
        .get(4)
        .map_or("http://100.82.105.82:8010", String::as_str);
    let entradas: Vec<_> = casos.iter().map(|c| c.entrada.clone()).collect();
    let cc = ConfigCliente {
        timeout: Duration::from_secs(600),
        diario_hub: std::env::var_os("DAG_IA_HUB_DIARIO").map(PathBuf::from),
        ..ConfigCliente::default()
    };

    let direto = PerfilModelo::ollama(modelo, true, PapelModelo::Primario);
    let mut hub = PerfilModelo::ollama(capacidade, true, PapelModelo::Primario);
    hub.endpoint = url.to_owned();
    hub.backend = Backend::OpenAi;
    hub.hub = Some(ViaHub {
        modo: ModoHub::Jobs,
        chave_env: None,
    });

    let mut saidas = Vec::new();
    for (nome, perfil) in [("direto", direto), ("hub", hub)] {
        let c = Classificador::novo(ClienteLlm::novo(perfil, cc.clone()).unwrap(), None);
        eprintln!("{nome}: {} livros...", entradas.len());
        let t = Instant::now();
        let rs = c.classificar_lote(&entradas);
        let tempo = t.elapsed();
        eprintln!("{nome}: {:.1} s", tempo.as_secs_f64());
        saidas.push((nome, rs, tempo));
        if nome == "direto" {
            // Devolve a VRAM do Ollama antes do Hub carregar o modelo dele.
            let _ = std::process::Command::new("curl")
                .args([
                    "-s",
                    "-o",
                    "/dev/null",
                    "http://127.0.0.1:11434/api/generate",
                    "-d",
                ])
                .arg(format!("{{\"model\":\"{modelo}\",\"keep_alive\":0}}"))
                .status();
            // Espera o Ollama soltar a VRAM: o llama-server do Hub decide o que vai para a GPU na
            // carga (`--fit`), e com o Ollama ainda carregado ele ficaria quase todo na CPU.
            for _ in 0..60 {
                let ps = std::process::Command::new("curl")
                    .args(["-s", "http://127.0.0.1:11434/api/ps"])
                    .output()
                    .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                    .unwrap_or_default();
                if !ps.contains(modelo) {
                    break;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
            std::thread::sleep(Duration::from_secs(3));
        }
    }

    let (a, b) = (&saidas[0].1, &saidas[1].1);
    let (mut iguais, mut total) = (0usize, 0usize);
    let mut por_caso = Vec::new();
    for (i, caso) in casos.iter().enumerate() {
        let mut dif = Vec::new();
        for va in &a[i].valores {
            let vb = b[i].valores.iter().find(|v| v.campo == va.campo);
            let igual = vb.is_some_and(|vb| vb.valor == va.valor && vb.lista == va.lista);
            total += 1;
            if igual {
                iguais += 1;
            } else {
                dif.push(json!({
                    "campo": va.campo,
                    "direto": va.valor,
                    "hub": vb.and_then(|v| v.valor.clone()),
                }));
            }
        }
        println!(
            "{}: {} de {} campos iguais",
            caso.id,
            a[i].valores.len() - dif.len(),
            a[i].valores.len()
        );
        por_caso.push(json!({"caso": caso.id, "diferencas": dif}));
    }
    let r = json!({
        "casos": casos.len(),
        "campos_iguais": iguais,
        "campos": total,
        "direto": resumo(a, saidas[0].2),
        "hub": resumo(b, saidas[1].2),
        "por_caso": por_caso,
    });
    println!("{}", serde_json::to_string_pretty(&r).unwrap());
}
