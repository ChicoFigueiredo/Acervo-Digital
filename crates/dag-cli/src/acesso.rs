//! `dag acesso ...`: Acesso Direto do app do Chico Hub (ADR 0014). Cada subcomando vira um
//! `Comando::Acesso`; só o agente escreve (ADR 0004). A chave de um aparelho nunca é mostrada
//! depois do pareamento (o DAG só guarda o SHA-256 dela).

use clap::Subcommand;
use dag_core::{AcaoAcesso, Comando, ConfigAcessoInfo, DadosAcesso};

#[derive(Subcommand, Debug)]
pub enum Acesso {
    /// Gera o código de pareamento (8 caracteres, vale 10 min, uso único)
    Parear,
    /// Lista os Aparelhos Pareados
    Aparelhos,
    /// Revoga um Aparelho Pareado na hora
    Revogar { aparelho_id: String },
    /// Mostra ou altera o servidor (vale na próxima partida do agente)
    Config {
        /// Liga o servidor
        #[arg(long, conflicts_with = "desligar")]
        ligar: bool,
        /// Desliga o servidor
        #[arg(long)]
        desligar: bool,
        /// Porta no loopback (padrão 8796)
        #[arg(long)]
        porta: Option<u16>,
        /// URL https da Tailscale mostrada no pareamento (vazia limpa)
        #[arg(long)]
        base_url: Option<String>,
    },
    /// Raízes Privadas: nunca aparecem na busca do app nem abrem fora do computador
    #[command(subcommand)]
    RaizPrivada(RaizPrivada),
    /// Busca do Acervo (Guardados, livros e Arquivos), como o app faz
    Buscar {
        #[arg(required = true)]
        termo: Vec<String>,
        #[arg(long)]
        limite: Option<u32>,
    },
}

#[derive(Subcommand, Debug)]
pub enum RaizPrivada {
    /// Marca uma Raiz catalogada como privada
    Marcar { caminho: String },
    /// Tira a marca
    Desmarcar { caminho: String },
    /// Lista as Raízes Privadas
    Listar,
}

#[must_use]
pub fn preparar(a: Acesso) -> Comando {
    let acao = match a {
        Acesso::Parear => AcaoAcesso::Parear,
        Acesso::Aparelhos => AcaoAcesso::Aparelhos,
        Acesso::Revogar { aparelho_id } => AcaoAcesso::Revogar { aparelho_id },
        Acesso::Config {
            ligar,
            desligar,
            porta,
            base_url,
        } => AcaoAcesso::Config {
            ligado: if ligar {
                Some(true)
            } else if desligar {
                Some(false)
            } else {
                None
            },
            porta,
            base_url,
        },
        Acesso::RaizPrivada(RaizPrivada::Marcar { caminho }) => {
            AcaoAcesso::MarcarRaizPrivada { caminho }
        }
        Acesso::RaizPrivada(RaizPrivada::Desmarcar { caminho }) => {
            AcaoAcesso::DesmarcarRaizPrivada { caminho }
        }
        Acesso::RaizPrivada(RaizPrivada::Listar) => AcaoAcesso::RaizesPrivadas,
        Acesso::Buscar { termo, limite } => AcaoAcesso::Buscar {
            termo: termo.join(" "),
            limite,
        },
    };
    Comando::Acesso { acao }
}

/// `https://maquina.tailnet.ts.net`, pelo `tailscale status --json`, se a Tailscale responde.
fn base_url_da_tailscale() -> Option<String> {
    let saida = std::process::Command::new("tailscale")
        .args(["status", "--json"])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let v: serde_json::Value = serde_json::from_slice(&saida.stdout).ok()?;
    let nome = v
        .get("Self")?
        .get("DNSName")?
        .as_str()?
        .trim_end_matches('.');
    (!nome.is_empty()).then(|| format!("https://{nome}"))
}

fn linhas_config(s: &mut String, c: &ConfigAcessoInfo) {
    use std::fmt::Write as _;
    let _ = writeln!(
        s,
        "servidor: {} em 127.0.0.1:{}",
        if c.ligado { "ligado" } else { "desligado" },
        c.porta
    );
    if let Some(u) = &c.base_url {
        let _ = writeln!(s, "baseUrl: {u}");
    }
}

#[must_use]
pub fn texto(d: &DadosAcesso) -> String {
    use std::fmt::Write as _;
    let mut s = String::new();
    match d {
        DadosAcesso::Ok { mensagem } => {
            let _ = writeln!(s, "{mensagem}");
        }
        DadosAcesso::Codigo {
            codigo,
            expira_em,
            config,
        } => {
            let base = config
                .base_url
                .clone()
                .or_else(base_url_da_tailscale)
                .unwrap_or_else(|| {
                    "(informe com `dag acesso config --base-url https://<maquina>.<tailnet>.ts.net`)"
                        .into()
                });
            let _ = writeln!(s, "Código de pareamento: {codigo}");
            let _ = writeln!(s, "baseUrl: {base}");
            let _ = writeln!(
                s,
                "Vale por 10 minutos, uma vez (até {}). No app: Conexão Direta do plugin DAG.",
                dag_hub::iso_utc(*expira_em)
            );
            if !config.ligado {
                let _ = writeln!(
                    s,
                    "Atenção: o servidor está desligado (`dag acesso config --ligar`)."
                );
            }
        }
        DadosAcesso::Pareado { aparelho_id } => {
            let _ = writeln!(s, "{aparelho_id} pareado");
        }
        DadosAcesso::Aparelhos { itens } => {
            if itens.is_empty() {
                s.push_str("Nenhum Aparelho Pareado.\n");
            }
            for a in itens {
                let _ = writeln!(
                    s,
                    "{}  {}  pareado em {}{}",
                    a.id,
                    a.nome,
                    dag_hub::iso_utc(a.criado_em),
                    a.revogado_em.map_or(String::new(), |r| format!(
                        "  REVOGADO em {}",
                        dag_hub::iso_utc(r)
                    ))
                );
            }
        }
        DadosAcesso::Config { config } => linhas_config(&mut s, config),
        DadosAcesso::Raizes { itens } => {
            if itens.is_empty() {
                s.push_str("Nenhuma Raiz Privada.\n");
            }
            for r in itens {
                let _ = writeln!(s, "{}  (volume {})", r.caminho, r.volume_id);
            }
        }
        DadosAcesso::Indice { progresso } => {
            let _ = writeln!(
                s,
                "{} itens indexados; faltam ~{}",
                progresso.processados, progresso.restantes
            );
        }
        DadosAcesso::Busca { achados } => {
            if achados.is_empty() {
                s.push_str("Nada encontrado.\n");
            }
            for a in achados {
                let _ = writeln!(
                    s,
                    "[{}] {}  {}  ({})",
                    a.tipo.como_texto(),
                    a.id,
                    a.titulo,
                    a.subtitulo
                );
            }
        }
    }
    s
}
