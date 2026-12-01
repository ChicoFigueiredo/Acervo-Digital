//! `dag hub configurar|estado`: liga o DAG ao Chico Hub como plugin declarativo.
//!
//! Não usa o agente: grava a configuração ao lado do Catálogo (`<catálogo>.hub.json`), com o
//! `client_secret` cifrado no Cofre do DAG, e o agente a relê sozinho. O segredo vem só do stdin
//! (nunca de argumento de linha de comando, que apareceria em `ps` e no histórico do shell) e
//! nunca é impresso.

use std::io::{IsTerminal, Read};
use std::path::Path;
use std::process::ExitCode;

use clap::Subcommand;
use dag_agent::caminho_catalogo_do_ambiente;
use dag_agent::cofre::cofre_do_catalogo;
use dag_hub::{ConfigHub, Credencial, PLUGIN_ID_PADRAO, carregar, ler_estado, salvar};
use serde_json::json;

/// `dag hub ...`
#[derive(Subcommand, Debug)]
pub enum Hub {
    /// Grava URL do Gateway, pluginId e client_id; o client_secret é lido do stdin
    ///
    /// Exemplo: `printf '%s' "$SEGREDO" | dag hub configurar --url https://hub.exemplo.com
    /// --client-id dag-agent`. O agente em execução passa a publicar sem reiniciar.
    Configurar {
        /// Base do Gateway (https://...; http só em localhost)
        #[arg(long, value_name = "URL")]
        url: String,
        /// Identificador do plugin registrado no Gateway
        #[arg(long, value_name = "ID", default_value = PLUGIN_ID_PADRAO)]
        plugin_id: String,
        /// client_id da credencial M2M criada no admin do Gateway
        #[arg(long, value_name = "ID")]
        client_id: String,
    },
    /// Mostra a configuração (sem o segredo) e o que o agente publicou por último
    Estado,
}

fn falha(msg: &str, json: bool) -> ExitCode {
    if json {
        println!("{}", json!({ "erro": msg }));
    }
    eprintln!("erro: {msg}");
    ExitCode::from(1)
}

fn ler_segredo() -> Result<Credencial, String> {
    let mut e = std::io::stdin();
    if e.is_terminal() {
        eprintln!("Cole o client_secret e tecle Enter (ele não é exibido de volta):");
    }
    let mut s = String::new();
    e.read_to_string(&mut s)
        .map_err(|_| "não consegui ler o client_secret do stdin".to_string())?;
    let s = s.trim_end_matches(['\n', '\r']);
    if s.is_empty() {
        return Err("o client_secret veio vazio no stdin".into());
    }
    Ok(Credencial::nova(s))
}

fn iso(s: i64) -> String {
    dag_hub::iso_utc(s)
}

pub fn executar(h: Hub, catalogo: Option<&Path>, json: bool) -> ExitCode {
    let caminho = match caminho_catalogo_do_ambiente(catalogo) {
        Ok(c) => c,
        Err(e) => return falha(&e.to_string(), json),
    };
    let cofre = cofre_do_catalogo(&caminho);
    match h {
        Hub::Configurar {
            url,
            plugin_id,
            client_id,
        } => {
            let segredo = match ler_segredo() {
                Ok(s) => s,
                Err(e) => return falha(&e, json),
            };
            let cfg = ConfigHub {
                url,
                plugin_id,
                client_id,
            };
            match salvar(&caminho, cfg, &segredo, &cofre) {
                Ok(c) => {
                    if json {
                        println!(
                            "{}",
                            json!({"configurado": true, "url": c.url, "plugin_id": c.plugin_id,
                                   "client_id": c.client_id})
                        );
                    } else {
                        println!(
                            "Hub configurado: {} (plugin {}, client_id {}). O client_secret ficou \
                             cifrado no cofre do DAG. O agente em execução passa a publicar sozinho.",
                            c.url, c.plugin_id, c.client_id
                        );
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => falha(&e.to_string(), json),
            }
        }
        Hub::Estado => {
            let salva = match carregar(&caminho) {
                Ok(s) => s,
                Err(e) => return falha(&e.to_string(), json),
            };
            let Some(salva) = salva else {
                if json {
                    println!("{}", json!({"configurado": false}));
                } else {
                    println!(
                        "Hub não configurado: nada é publicado. Use `dag hub configurar --url ... \
                         --client-id ...` (o segredo vem do stdin)."
                    );
                }
                return ExitCode::SUCCESS;
            };
            let segredo_ok = salva.segredo(&cofre).is_ok();
            let e = ler_estado(&caminho);
            let abertos = e.alertas.publicados.len();
            if json {
                println!(
                    "{}",
                    json!({
                        "configurado": true,
                        "url": salva.config.url,
                        "plugin_id": salva.config.plugin_id,
                        "client_id": salva.config.client_id,
                        "segredo_legivel": segredo_ok,
                        "versao_da_tela": e.versao,
                        "tela_publicada_em": e.tela_publicada_em,
                        "ultimo_ciclo_em": e.ultimo_ciclo_em,
                        "falhas_seguidas": e.falhas_seguidas,
                        "ultimo_erro": e.ultimo_erro,
                        "alertas_abertos": abertos,
                    })
                );
            } else {
                println!("Gateway:   {}", salva.config.url);
                println!("Plugin:    {}", salva.config.plugin_id);
                println!("client_id: {}", salva.config.client_id);
                println!(
                    "Segredo:   {}",
                    if segredo_ok {
                        "cifrado no cofre do DAG (legível)"
                    } else {
                        "cifrado, mas o cofre não o abriu (sem keyring ou chave trocada)"
                    }
                );
                println!(
                    "Tela:      {}",
                    e.tela_publicada_em.map_or_else(
                        || "ainda não publicada (o agente publica quando está rodando)".into(),
                        |t| format!("versão {} publicada em {}", e.versao, iso(t)),
                    )
                );
                if let Some(t) = e.ultimo_ciclo_em {
                    println!("Ciclo:     último em {}", iso(t));
                }
                println!("Alertas:   {abertos} aberto(s) no Hub");
                if e.falhas_seguidas > 0 {
                    println!(
                        "Falhas:    {} seguida(s); último erro: {}",
                        e.falhas_seguidas,
                        e.ultimo_erro.as_deref().unwrap_or("?")
                    );
                }
            }
            ExitCode::SUCCESS
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod testes {
    use super::*;
    use clap::Parser;

    #[derive(Parser, Debug)]
    struct Raiz {
        #[command(subcommand)]
        h: Hub,
    }

    #[test]
    fn configurar_exige_url_e_client_id_e_tem_plugin_padrao() {
        assert!(Raiz::try_parse_from(["x", "configurar", "--url", "https://h"]).is_err());
        let Raiz { h } = Raiz::try_parse_from([
            "x",
            "configurar",
            "--url",
            "https://h.exemplo.com",
            "--client-id",
            "dag-agent",
        ])
        .unwrap();
        match h {
            Hub::Configurar {
                plugin_id,
                client_id,
                ..
            } => {
                assert_eq!(plugin_id, "br.chico.dag");
                assert_eq!(client_id, "dag-agent");
            }
            Hub::Estado => panic!(),
        }
    }

    #[test]
    fn nao_existe_flag_para_passar_o_segredo_na_linha_de_comando() {
        assert!(
            Raiz::try_parse_from([
                "x",
                "configurar",
                "--url",
                "https://h",
                "--client-id",
                "a",
                "--client-secret",
                "x",
            ])
            .is_err()
        );
    }
}
