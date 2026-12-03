//! `dag guardados ...`: vídeos e posts guardados (ADR 0010). Cada subcomando vira um
//! `Comando::Guardados` do protocolo; só o agente escreve (ADR 0004). Cookies só entram: nenhum
//! subcomando os mostra.

use std::io::Read;
use std::path::PathBuf;

use clap::{Subcommand, ValueEnum};
use dag_core::{
    AcaoGuardados, AchadoBusca, Comando, DadosGuardados, EstadoExtracao, EstadoGuardado,
    EstadoTranscricao, GuardadoInfo, Resposta,
};

/// Estado do Guardado, como filtro.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum EstadoArg {
    Pendente,
    Baixando,
    ComMidia,
    SemMidia,
    Removido,
}

impl From<EstadoArg> for EstadoGuardado {
    fn from(e: EstadoArg) -> Self {
        match e {
            EstadoArg::Pendente => Self::Pendente,
            EstadoArg::Baixando => Self::Baixando,
            EstadoArg::ComMidia => Self::ComMidia,
            EstadoArg::SemMidia => Self::SemMidia,
            EstadoArg::Removido => Self::Removido,
        }
    }
}

#[derive(Subcommand, Debug)]
pub enum Guardados {
    /// Guarda um link (vídeo ou post); o download entra na fila
    Adicionar {
        url: String,
        /// Texto livre do usuário
        #[arg(long, default_value = "")]
        texto: String,
        /// Tag (repita a opção para várias)
        #[arg(long = "tag", value_name = "TAG")]
        tags: Vec<String>,
    },
    /// Lista os Guardados (mais recentes primeiro)
    Listar {
        #[arg(long, value_enum)]
        estado: Option<EstadoArg>,
        #[arg(long)]
        tag: Option<String>,
        #[arg(long)]
        limite: Option<u32>,
    },
    /// Busca na Transcrição, no título, no texto e nas Tags; mostra o trecho e o instante
    Buscar {
        /// Termos (todos precisam aparecer no mesmo trecho)
        #[arg(required = true)]
        termo: Vec<String>,
        #[arg(long)]
        limite: Option<u32>,
    },
    /// Mostra um Guardado por inteiro
    Mostrar { id: i64 },
    /// Tags e Tags Sugeridas
    #[command(subcommand)]
    Tags(Tags),
    /// Trabalha a fila uma vez (download, Transcrição, Tags Sugeridas)
    Processar {
        #[arg(long)]
        limite: Option<u32>,
    },
    /// Lê o `midia.info.json` dos Guardados já baixados e grava Autor, descrição, hashtags,
    /// contagens e legendas no Catálogo e na busca (idempotente)
    Reprocessar {
        /// Quantos Guardados no máximo (padrão 1000)
        #[arg(long)]
        limite: Option<u32>,
        /// Refaz também os que já foram lidos
        #[arg(long)]
        todos: bool,
    },
    /// Tenta baixar de novo agora (zera as tentativas)
    Retentar { id: i64 },
    /// Move a mídia do Guardado para a Lixeira do Volume (nunca apaga)
    Remover { id: i64 },
    /// Mostra ou altera a configuração (sem Pasta dos Guardados o recurso fica desligado)
    Config {
        /// Pasta dos Guardados (caminho absoluto)
        #[arg(long)]
        pasta: Option<PathBuf>,
        /// Binário do yt-dlp
        #[arg(long)]
        ytdlp: Option<String>,
        /// Binário do ffmpeg (extrai o áudio antes de transcrever)
        #[arg(long)]
        ffmpeg: Option<String>,
        /// Serviço de transcrição compatível com /v1/audio/transcriptions (http://host:porta)
        #[arg(long)]
        transcricao_url: Option<String>,
        #[arg(long)]
        transcricao_modelo: Option<String>,
        /// Idioma da fala (ex.: pt)
        #[arg(long)]
        idioma: Option<String>,
        /// Modelo do Ollama das Tags Sugeridas
        #[arg(long)]
        ia_modelo: Option<String>,
        #[arg(long)]
        ia_endpoint: Option<String>,
    },
    /// Cookies de Instagram e Facebook (ficam cifrados no Cofre; nunca são mostrados)
    #[command(subcommand)]
    Cookies(Cookies),
    /// Alertas abertos (cookie vencido...), os que o Hub consulta
    Alertas,
    /// Pausa ou religa a Chave dos Guardados (a fila fica guardada)
    #[command(subcommand)]
    Chave(Chave),
}

#[derive(Subcommand, Debug)]
pub enum Tags {
    /// Acrescenta Tags
    Adicionar {
        id: i64,
        #[arg(required = true)]
        tags: Vec<String>,
    },
    /// Aceita Tags Sugeridas (sem nomes, todas)
    Aceitar { id: i64, tags: Vec<String> },
    /// Recusa Tags Sugeridas (sem nomes, todas); não voltam a ser propostas
    Recusar { id: i64, tags: Vec<String> },
}

#[derive(Subcommand, Debug)]
pub enum Cookies {
    /// Guarda os cookies (cookies.txt no formato Netscape; `-` lê da entrada padrão)
    Definir {
        /// instagram, facebook...
        plataforma: String,
        #[arg(long, value_name = "ARQUIVO")]
        arquivo: PathBuf,
    },
    Remover {
        plataforma: String,
    },
    /// Plataformas com cookie guardado
    Listar,
}

#[derive(Subcommand, Debug)]
pub enum Chave {
    Pausar,
    Religar,
}

fn erro(m: impl Into<String>) -> Box<Resposta> {
    Box::new(Resposta::Erro {
        codigo: "argumento_invalido".into(),
        mensagem: m.into(),
    })
}

/// Converte o subcomando em `Comando`.
///
/// # Errors
/// `Resposta::Erro` (`argumento_invalido`) se o arquivo de cookies não puder ser lido.
pub fn preparar(g: Guardados) -> Result<Comando, Box<Resposta>> {
    let acao = match g {
        Guardados::Adicionar { url, texto, tags } => AcaoGuardados::Adicionar { url, texto, tags },
        Guardados::Listar {
            estado,
            tag,
            limite,
        } => AcaoGuardados::Listar {
            estado: estado.map(Into::into),
            tag,
            limite,
        },
        Guardados::Buscar { termo, limite } => AcaoGuardados::Buscar {
            termo: termo.join(" "),
            limite,
        },
        Guardados::Mostrar { id } => AcaoGuardados::Detalhar { id },
        Guardados::Tags(Tags::Adicionar { id, tags }) => AcaoGuardados::TagsAdicionar { id, tags },
        Guardados::Tags(Tags::Aceitar { id, tags }) => AcaoGuardados::TagsAceitar { id, tags },
        Guardados::Tags(Tags::Recusar { id, tags }) => AcaoGuardados::TagsRecusar { id, tags },
        Guardados::Processar { limite } => AcaoGuardados::Processar { limite },
        Guardados::Reprocessar { limite, todos } => {
            AcaoGuardados::ReprocessarMetadados { limite, todos }
        }
        Guardados::Retentar { id } => AcaoGuardados::Retentar { id },
        Guardados::Remover { id } => AcaoGuardados::Remover { id },
        Guardados::Config {
            pasta,
            ytdlp,
            ffmpeg,
            transcricao_url,
            transcricao_modelo,
            idioma,
            ia_modelo,
            ia_endpoint,
        } => {
            let mut alt = serde_json::Map::new();
            let mut p = |k: &str, v: Option<serde_json::Value>| {
                if let Some(v) = v {
                    alt.insert(k.into(), v);
                }
            };
            p(
                "pasta",
                pasta.map(|p| crate::absoluto(&p.to_string_lossy()).into()),
            );
            p("ytdlp", ytdlp.map(Into::into));
            p("ffmpeg", ffmpeg.map(Into::into));
            p("transcricao_url", transcricao_url.map(Into::into));
            p("transcricao_modelo", transcricao_modelo.map(Into::into));
            p("idioma", idioma.map(Into::into));
            p("ia_modelo", ia_modelo.map(Into::into));
            p("ia_endpoint", ia_endpoint.map(Into::into));
            if alt.is_empty() {
                AcaoGuardados::ConfigObter
            } else {
                AcaoGuardados::ConfigDefinir {
                    alteracoes: alt.into(),
                }
            }
        }
        Guardados::Cookies(Cookies::Definir {
            plataforma,
            arquivo,
        }) => {
            let mut conteudo = String::new();
            if arquivo.as_os_str() == "-" {
                std::io::stdin()
                    .read_to_string(&mut conteudo)
                    .map_err(|e| erro(format!("lendo a entrada padrão: {e}")))?;
            } else {
                conteudo = std::fs::read_to_string(&arquivo)
                    .map_err(|e| erro(format!("{}: {e}", arquivo.display())))?;
            }
            AcaoGuardados::CookiesDefinir {
                plataforma,
                conteudo,
            }
        }
        Guardados::Cookies(Cookies::Remover { plataforma }) => {
            AcaoGuardados::CookiesRemover { plataforma }
        }
        Guardados::Cookies(Cookies::Listar) => AcaoGuardados::CookiesListar,
        Guardados::Alertas => AcaoGuardados::Alertas,
        Guardados::Chave(Chave::Pausar) => AcaoGuardados::Chave { pausada: true },
        Guardados::Chave(Chave::Religar) => AcaoGuardados::Chave { pausada: false },
    };
    Ok(Comando::Guardados { acao })
}

/// Texto de uma linha para a descrição (sem quebras e com no máximo `max` caracteres).
fn resumir(t: &str, max: usize) -> String {
    let uma: String = t.split_whitespace().collect::<Vec<_>>().join(" ");
    if uma.chars().count() > max {
        let c: String = uma.chars().take(max).collect();
        format!("{c}…")
    } else {
        uma
    }
}

/// Tamanho legível (`1,5 MiB`).
fn tamanho_legivel(b: u64) -> String {
    const U: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{b} B")
    } else {
        format!("{v:.1} {}", U[i]).replace('.', ",")
    }
}

/// Os campos de metadados e de arquivo do Guardado (linhas já com o recuo).
fn campos_extras(g: &GuardadoInfo) -> String {
    use std::fmt::Write as _;
    let mut s = String::new();
    if let Some(a) = &g.arquivo {
        let _ = writeln!(
            s,
            "  arquivo:     {} ({}, {})",
            a.nome,
            a.mime,
            tamanho_legivel(a.tamanho)
        );
        let _ = writeln!(s, "  sha256:      {}", a.sha256);
    }
    if let Some(c) = g.capturado_em {
        let _ = writeln!(s, "  tirada em:   {}", dag_core::formato::data_hora_utc(c));
    }
    if let Some(o) = &g.ocr_texto {
        let _ = writeln!(s, "  texto da foto: {}", resumir(o, 300));
    }
    if g.extracao != EstadoExtracao::NaoSeAplica {
        let _ = writeln!(
            s,
            "  texto do PDF: {}",
            match g.extracao {
                EstadoExtracao::Pendente => "extração pendente",
                EstadoExtracao::Pronta => "extraído e indexado",
                EstadoExtracao::Desistiu => "extração desistiu (veja `retentar`)",
                EstadoExtracao::NaoSeAplica => "",
            }
        );
    }
    let Some(d) = &g.detalhes else {
        return s;
    };
    if let Some(a) = &d.autor {
        let _ = writeln!(
            s,
            "  Autor:       {}{}",
            a.nome.as_deref().unwrap_or("(sem nome)"),
            a.usuario
                .as_deref()
                .map(|u| format!(" ({u})"))
                .unwrap_or_default()
        );
        if let Some(c) = &a.canal {
            let _ = writeln!(s, "  canal:       {c}");
        }
        if let Some(u) = &a.canal_url {
            let _ = writeln!(s, "  canal (url): {u}");
        }
    }
    if let Some(i) = &d.id_plataforma {
        let _ = writeln!(s, "  id na plataforma: {i}");
    }
    let contagens: Vec<String> = [
        ("visualizações", d.visualizacoes),
        ("curtidas", d.curtidas),
        ("comentários", d.comentarios),
    ]
    .into_iter()
    .filter_map(|(n, v)| v.map(|v| format!("{v} {n}")))
    .collect();
    if !contagens.is_empty() {
        let _ = writeln!(s, "  números:     {}", contagens.join(", "));
    }
    if let Some(t) = &d.descricao {
        let _ = writeln!(s, "  descrição:   {}", resumir(t, 300));
    }
    if !d.hashtags.is_empty() {
        let _ = writeln!(
            s,
            "  hashtags:    {}",
            d.hashtags
                .iter()
                .map(|h| format!("#{h}"))
                .collect::<Vec<_>>()
                .join(" ")
        );
    }
    if !d.legendas.is_empty() {
        let lista = |auto: bool| {
            d.legendas
                .iter()
                .filter(|l| l.automatica == auto)
                .map(|l| l.idioma.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        };
        let (manuais, automaticas) = (lista(false), lista(true));
        if !manuais.is_empty() {
            let _ = writeln!(s, "  legendas:    {manuais}");
        }
        if !automaticas.is_empty() {
            let _ = writeln!(s, "  legendas automáticas: {}", resumir(&automaticas, 120));
        }
    }
    s
}

/// `3725.4` para `1:02:05`.
fn instante(s: f64) -> String {
    let t = s.max(0.0) as u64;
    if t >= 3600 {
        format!("{}:{:02}:{:02}", t / 3600, (t % 3600) / 60, t % 60)
    } else {
        format!("{}:{:02}", t / 60, t % 60)
    }
}

fn estado_txt(g: &GuardadoInfo) -> String {
    let base = match g.estado {
        EstadoGuardado::Pendente => "pendente",
        EstadoGuardado::Baixando => "baixando",
        EstadoGuardado::ComMidia => "com mídia",
        EstadoGuardado::SemMidia => "sem mídia",
        EstadoGuardado::Removido => "removido",
    };
    let t = match g.transcricao {
        EstadoTranscricao::Pronta => ", transcrito",
        EstadoTranscricao::Desistiu => ", transcrição desistiu",
        EstadoTranscricao::Pendente => ", transcrição pendente",
        EstadoTranscricao::SemMidia => "",
    };
    format!("{base}{t}")
}

fn achado(a: &AchadoBusca) -> String {
    let onde = match a.instante_s {
        Some(s) => format!("{} em {}", a.origem.como_texto(), instante(s)),
        None => a.origem.como_texto().to_string(),
    };
    format!(
        "#{} {}\n    {} ({onde})\n    {}\n",
        a.guardado_id,
        a.titulo.as_deref().unwrap_or("(sem título)"),
        a.trecho,
        a.url
    )
}

/// Texto da resposta.
#[must_use]
pub fn texto(d: &DadosGuardados) -> String {
    use std::fmt::Write as _;
    let mut s = String::new();
    match d {
        DadosGuardados::Ok { mensagem } => {
            let _ = writeln!(s, "{mensagem}");
        }
        DadosGuardados::Lista { itens } => {
            if itens.is_empty() {
                s.push_str("Nenhum Guardado.\n");
            }
            for g in itens {
                let _ = writeln!(
                    s,
                    "#{:<5} {:<10} {}  {}{}{}",
                    g.id,
                    g.plataforma,
                    g.titulo.as_deref().unwrap_or(&g.url),
                    format_args!(
                        "[{}]",
                        match g.estado {
                            EstadoGuardado::ComMidia => "com mídia",
                            EstadoGuardado::SemMidia => "sem mídia",
                            EstadoGuardado::Pendente => "pendente",
                            EstadoGuardado::Baixando => "baixando",
                            EstadoGuardado::Removido => "removido",
                        }
                    ),
                    if g.tags.is_empty() {
                        String::new()
                    } else {
                        format!(" tags: {}", g.tags.join(", "))
                    },
                    if g.tags_sugeridas.is_empty() {
                        String::new()
                    } else {
                        format!(" sugeridas: {}", g.tags_sugeridas.join(", "))
                    },
                );
            }
        }
        DadosGuardados::Busca { achados } => {
            if achados.is_empty() {
                s.push_str("Nada encontrado.\n");
            }
            for a in achados {
                s.push_str(&achado(a));
            }
        }
        DadosGuardados::Guardado { guardado: g } => {
            let _ = writeln!(
                s,
                "Guardado #{}: {}",
                g.id,
                g.titulo.as_deref().unwrap_or("(sem título)")
            );
            let _ = writeln!(s, "  link:        {}", g.url);
            let _ = writeln!(s, "  plataforma:  {}", g.plataforma);
            let _ = writeln!(s, "  estado:      {}", estado_txt(g));
            if g.detalhes.as_ref().is_none_or(|d| d.autor.is_none())
                && let Some(a) = &g.autor
            {
                let _ = writeln!(s, "  autor:       {a}");
            }
            if let Some(d) = g.duracao_s {
                let _ = writeln!(s, "  duração:     {}", instante(d));
            }
            if let Some(e) = g.data_envio {
                let _ = writeln!(s, "  publicado em: {}", dag_core::formato::data_hora_utc(e));
            }
            s.push_str(&campos_extras(g));
            let _ = writeln!(
                s,
                "  recebido em: {}",
                dag_core::formato::data_hora_utc(g.recebido_em)
            );
            if !g.texto.is_empty() {
                let _ = writeln!(s, "  texto:       {}", g.texto.replace('\n', " "));
            }
            let _ = writeln!(
                s,
                "  tags:        {}",
                if g.tags.is_empty() {
                    "(nenhuma)".into()
                } else {
                    g.tags.join(", ")
                }
            );
            if !g.tags_sugeridas.is_empty() {
                let _ = writeln!(
                    s,
                    "  sugeridas:   {} (aceite com `dag guardados tags aceitar {}`)",
                    g.tags_sugeridas.join(", "),
                    g.id
                );
            }
            if let (Some(p), Some(m)) = (&g.pasta, &g.midia) {
                let _ = writeln!(s, "  mídia:       {p}/{m}");
            }
            if g.segmentos > 0 {
                let _ = writeln!(s, "  transcrição: {} trecho(s)", g.segmentos);
            }
            if let Some(e) = &g.ultimo_erro {
                let causa = g.causa_erro.map_or("", dag_core::CausaFalha::como_texto);
                let _ = writeln!(s, "  último erro: [{causa}] {e}");
                if let Some(p) = g.proxima_tentativa {
                    let _ = writeln!(
                        s,
                        "  próxima tentativa: {} (tentativa {})",
                        dag_core::formato::data_hora_utc(p),
                        g.tentativas
                    );
                }
            }
        }
        DadosGuardados::Processado { resumo: r } => {
            if r.pausado {
                s.push_str("A Chave dos Guardados está pausada: nada foi feito.\n");
            } else {
                let _ = writeln!(
                    s,
                    "Baixados: {} (falhas {}). Transcritos: {} (falhas {}). Textos de PDF: {} (falhas {}). Metadados lidos: {}. Tags Sugeridas: {}. Retomados: {}.",
                    r.baixados,
                    r.falhas_download,
                    r.transcritos,
                    r.falhas_transcricao,
                    r.textos_extraidos,
                    r.falhas_extracao,
                    r.metadados_lidos,
                    r.tags_sugeridas,
                    r.recuperados
                );
            }
        }
        DadosGuardados::Alertas { alertas } => {
            if alertas.is_empty() {
                s.push_str("Nenhum alerta aberto.\n");
            }
            for a in alertas {
                let _ = writeln!(
                    s,
                    "[{}] {}: {}",
                    a.causa.como_texto(),
                    a.plataforma,
                    a.mensagem
                );
            }
        }
        DadosGuardados::Config { config: c } => {
            let _ = writeln!(
                s,
                "Guardados: {}{}",
                if c.ligado {
                    "ligado"
                } else {
                    "DESLIGADO (defina --pasta)"
                },
                if c.pausada { " (Chave pausada)" } else { "" }
            );
            let _ = writeln!(
                s,
                "  pasta:              {}",
                c.pasta.as_deref().unwrap_or("(nenhuma)")
            );
            let _ = writeln!(s, "  yt-dlp:             {}", c.ytdlp);
            let _ = writeln!(
                s,
                "  ffmpeg:             {}",
                c.ffmpeg.as_deref().unwrap_or("(não usa)")
            );
            let _ = writeln!(
                s,
                "  transcrição:        {} (modelo {})",
                c.transcricao_url.as_deref().unwrap_or("(sem serviço)"),
                c.transcricao_modelo
            );
            let _ = writeln!(
                s,
                "  IA das Tags:        {} em {}",
                c.ia_modelo.as_deref().unwrap_or("(sem IA)"),
                c.ia_endpoint
            );
            let _ = writeln!(s, "  altura máxima:      {} p", c.altura_maxima);
        }
        DadosGuardados::Cookies { plataformas } => {
            if plataformas.is_empty() {
                s.push_str("Nenhum cookie guardado.\n");
            } else {
                let _ = writeln!(
                    s,
                    "Cookies guardados (cifrados) de: {}",
                    plataformas.join(", ")
                );
            }
        }
        DadosGuardados::Reprocessado { lidos } => {
            let _ = writeln!(
                s,
                "Metadados lidos do midia.info.json: {lidos} Guardado(s)."
            );
        }
        DadosGuardados::Recebido { id, novo, .. } => {
            let _ = writeln!(
                s,
                "Envio gravado no Guardado #{id}{}.",
                if *novo { "" } else { " (já existia)" }
            );
        }
        DadosGuardados::Fila { fila: f } => {
            let _ = writeln!(
                s,
                "{} Guardado(s): {} pendente(s), {} baixando, {} com mídia, {} sem mídia; {} pronto(s) para processar.",
                f.total, f.pendentes, f.baixando, f.com_midia, f.sem_midia, f.prontos_agora
            );
        }
        DadosGuardados::Tags { tags } => {
            let _ = writeln!(s, "{} Tag(s): {}", tags.len(), tags.join(", "));
        }
    }
    s
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod testes {
    use super::*;

    #[test]
    fn instante_formata_minutos_e_horas() {
        assert_eq!(instante(61.2), "1:01");
        assert_eq!(instante(3725.0), "1:02:05");
    }

    #[test]
    fn config_sem_opcoes_so_mostra() {
        let c = preparar(Guardados::Config {
            pasta: None,
            ytdlp: None,
            ffmpeg: None,
            transcricao_url: None,
            transcricao_modelo: None,
            idioma: None,
            ia_modelo: None,
            ia_endpoint: None,
        })
        .unwrap();
        assert_eq!(
            c,
            Comando::Guardados {
                acao: AcaoGuardados::ConfigObter
            }
        );
    }
}
