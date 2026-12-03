//! `dag`: CLI do DAG. Cada subcomando monta um [`Comando`] e o envia ao agente em segundo plano
//! (`dag agente`), se houver um servindo o Catálogo, ou o executa numa sessão em processo pelo
//! `dag-agent` (escritor único do Catálogo).
//!
//! Códigos de saída: 0 ok; 1 erro; 2 ainda não implementado; 130 varredura cancelada (Ctrl-C).

mod acesso;
mod biblioteca;
mod escrita;
mod guardados;
mod hub;
mod lixeira;
mod modelos;
mod ouro;
mod saida;
mod saida_biblioteca;
mod seguir;

use clap::{Args, Parser, Subcommand, ValueEnum};
use dag_agent::{
    Cancelador, Conexao, ConfigServidor, ExibidorStderr, OpcoesConexao, Servidor,
    caminho_catalogo_do_ambiente, caminho_socket_padrao, incremento_pendente,
};
use dag_core::{
    AcaoServico, Alvo, ArquivoId, Autor, Comando, ExecucaoId, GrupoId, MarcacaoId, ModoVarredura,
    NivelEspaco, OrdemDuplicados, Pedido, Resposta, TipoRelatorio,
};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Parser, Debug)]
#[command(
    name = "dag",
    version,
    about = "DAG: catalogador de acervo digital (nunca apaga arquivos; só move para a DAG-Lixeira, a seu pedido)"
)]
struct Cli {
    /// Saída em JSON
    #[arg(long, global = true)]
    json: bool,
    /// Arquivo do Catálogo (padrão: $DAG_CATALOGO, senão $XDG_DATA_HOME/dag/catalogo.sqlite)
    #[arg(long, global = true, value_name = "ARQUIVO")]
    catalogo: Option<PathBuf>,
    /// Socket do agente em segundo plano (padrão: $DAG_SOCKET, senão $XDG_RUNTIME_DIR/dag/agente.sock)
    #[arg(long, global = true, value_name = "ARQUIVO")]
    socket: Option<PathBuf>,
    /// Não usa o agente em segundo plano: executa em processo e vira o escritor do Catálogo
    /// (testes e máquinas sem como subir um processo; também `DAG_SEM_AGENTE=1`). Não enxerga nem
    /// controla o que outros processos fazem
    #[arg(long, global = true)]
    sem_agente: bool,
    #[command(subcommand)]
    comando: Sub,
}

#[derive(Args, Debug)]
struct ExecArg {
    /// Id da execução (padrão: a única em andamento)
    #[arg(long)]
    execucao: Option<i64>,
}

/// Qual trabalho do agente controlar: a execução ou o id do trabalho (`dag jobs`).
#[derive(Args, Debug)]
struct ControleArg {
    /// Id da execução (padrão: a única em andamento)
    #[arg(long, conflicts_with = "job")]
    execucao: Option<i64>,
    /// Id do trabalho do agente, como aparece em `dag jobs` (inclui os que ainda estão na fila)
    #[arg(long)]
    job: Option<u64>,
}

#[derive(Args, Debug)]
struct StatusArg {
    /// Id da execução (padrão: as mais recentes)
    #[arg(long)]
    execucao: Option<i64>,
    /// Fica acompanhando o fluxo de eventos do agente (trabalhos, progresso, monitor) até Ctrl-C
    #[arg(long, conflicts_with = "execucao")]
    seguir: bool,
}

/// Alvo de uma Marcação: exatamente um dos quatro.
#[derive(Args, Debug)]
#[group(required = true, multiple = false)]
struct AlvoMarcacao {
    /// Arquivo: caminho catalogado ou id numérico (hard link vale pelo arquivo físico)
    #[arg(long, value_name = "CAMINHO|ID")]
    arquivo: Option<String>,
    /// Grupo de Duplicados (id). Backup: todas as cópias; Deleção: todas menos a Cópia Principal
    #[arg(long, value_name = "ID")]
    grupo: Option<i64>,
    /// Regra para o Volume inteiro (id, rótulo ou ponto de montagem)
    #[arg(long, value_name = "VOLUME")]
    volume: Option<String>,
    /// Regra para a pasta catalogada inteira
    #[arg(long, value_name = "PASTA")]
    pasta: Option<String>,
}

impl AlvoMarcacao {
    fn alvo(self) -> Alvo {
        if let Some(a) = self.arquivo {
            Alvo::from_arquivo_arg(&a)
        } else if let Some(g) = self.grupo {
            Alvo::Grupo(GrupoId(g))
        } else if let Some(v) = self.volume {
            Alvo::Volume(v)
        } else {
            Alvo::Pasta(self.pasta.unwrap_or_default())
        }
    }
}

/// Extensão local: `--arquivo` aceita id numérico ou caminho (absolutizado).
trait AlvoExt {
    fn from_arquivo_arg(s: &str) -> Alvo;
}

impl AlvoExt for Alvo {
    fn from_arquivo_arg(s: &str) -> Alvo {
        match s.parse::<i64>() {
            Ok(id) if !s.is_empty() => Alvo::Arquivo(ArquivoId(id)),
            _ => Alvo::Caminho(absoluto(s)),
        }
    }
}

fn absoluto(s: &str) -> String {
    std::path::absolute(s)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| s.to_string())
}

/// Tamanho com unidade binária opcional: `10`, `500K`, `10MB`, `1,5GiB`.
fn parse_tamanho(s: &str) -> Result<u64, String> {
    let t = s.trim().replace(',', ".");
    let pos = t
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(t.len());
    let (num, un) = t.split_at(pos);
    let n: f64 = num
        .parse()
        .map_err(|_| format!("tamanho inválido: `{s}`"))?;
    let mult: f64 = match un.trim().to_ascii_lowercase().as_str() {
        "" | "b" => 1.0,
        "k" | "kb" | "kib" => 1024.0,
        "m" | "mb" | "mib" => 1024.0 * 1024.0,
        "g" | "gb" | "gib" => 1024.0 * 1024.0 * 1024.0,
        "t" | "tb" | "tib" => 1024.0_f64.powi(4),
        _ => return Err(format!("unidade desconhecida em `{s}` (use B, K, M, G, T)")),
    };
    Ok((n * mult) as u64)
}

#[derive(ValueEnum, Debug, Clone, Copy)]
enum AcaoDuplicados {
    Reconstruir,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum AcaoConteineres {
    /// Lê o conteúdo dos contêineres pendentes
    Ler,
}

/// Fila de Serviço (pedidos de senha e falhas de leitura de contêineres).
#[derive(Subcommand, Debug)]
enum AcaoFila {
    /// Lista os itens abertos (`--todos` inclui os já resolvidos ou descartados)
    Listar {
        #[arg(long)]
        todos: bool,
    },
    /// Fornece a senha de um Contêiner cifrado (lida da entrada padrão, sem eco no terminal) e
    /// o lê de novo
    Senha { id: i64 },
    /// Descarta o item: o Contêiner fica sem conteúdo catalogado
    Descartar { id: i64 },
    /// Reenfileira o Contêiner do item (por exemplo depois de consertar a falha de leitura)
    TentarDeNovo { id: i64 },
}

/// Como agrupar o resumo de `dag erros`.
#[derive(ValueEnum, Debug, Clone, Copy)]
enum AgruparArg {
    Codigo,
    Pasta,
}

/// Regras de "Erros aceitos" (a classificação embutida aparece em `dag erros regras`).
#[derive(Subcommand, Debug)]
enum AcaoErros {
    /// Mostra as regras embutidas, as regras aceitas e as exclusões
    Regras,
    /// Aceita um tipo de erro numa pasta: o que casar passa a contar como "aceito"
    Aceitar {
        /// Glob de caminho (`~`, `*`, `**`, `?`); uma pasta vale para tudo dentro dela
        padrao: String,
        /// Código de erro a aceitar (padrão: qualquer, `*`)
        #[arg(long)]
        codigo: Option<String>,
        /// Por que este erro é aceitável
        #[arg(long)]
        motivo: Option<String>,
    },
    /// Remove uma regra aceita (id em `dag erros regras`)
    Remover { id: i64 },
    /// Remove uma exclusão (id em `dag erros regras`)
    RemoverExclusao { id: i64 },
}

#[derive(clap::Args, Debug)]
#[command(args_conflicts_with_subcommands = true)]
struct ErrosArg {
    #[command(subcommand)]
    acao: Option<AcaoErros>,
    /// Execução a examinar (padrão: a última terminada)
    #[arg(long, value_name = "N")]
    execucao: Option<i64>,
    /// Agrupamento principal da saída (a outra visão aparece abaixo)
    #[arg(long, value_enum, default_value = "codigo")]
    agrupar: AgruparArg,
    /// Só este código de erro
    #[arg(long)]
    codigo: Option<String>,
    /// Só esta pasta (prefixo)
    #[arg(long)]
    pasta: Option<String>,
    /// Amostras por grupo (padrão 3)
    #[arg(long)]
    amostras: Option<u32>,
}

/// Cofre de Senhas: senhas tentadas automaticamente nos Contêineres cifrados.
#[derive(Subcommand, Debug)]
enum AcaoCofre {
    /// Mostra a situação do chaveiro e os rótulos guardados (nunca os valores)
    Listar,
    /// Guarda uma senha (lida da entrada padrão, sem eco no terminal)
    Adicionar { rotulo: String },
    /// Remove uma senha do Cofre
    Remover { id: i64 },
}

#[derive(ValueEnum, Debug, Clone, Copy)]
enum OrdemArg {
    Recuperavel,
    Tamanho,
}

#[derive(ValueEnum, Debug, Clone, Copy)]
enum TipoRel {
    Cobertura,
    SemCobertura,
    Espaco,
    Marcacoes,
}

#[derive(ValueEnum, Debug, Clone, Copy)]
enum NivelArg {
    Computador,
    Volume,
    Pasta,
    Grupo,
}

/// Paralelismo do Hash Completo (vence a flag do agente e o valor persistido).
#[derive(clap::Args, Debug, Clone, Copy, Default)]
struct ArgsHash {
    /// Leitores simultâneos por disco no Hash Completo (1 a 8; padrão 1: o melhor para HDD)
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=8))]
    threads_por_disco: Option<u32>,
    /// Discos lendo ao mesmo tempo no Hash Completo (1 a 16; padrão 16)
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..=16))]
    max_discos: Option<u32>,
}

/// Chave do agente (ADR 0009).
#[derive(ValueEnum, Debug, Clone, Copy)]
enum ChaveArg {
    /// Scan, hash, contêineres e a abertura
    Varredura,
    /// Extração e OCR da curadoria de livros
    Leitura,
    /// Análise dos livros pela IA local
    Ia,
}

impl From<ChaveArg> for dag_core::Chave {
    fn from(c: ChaveArg) -> Self {
        match c {
            ChaveArg::Varredura => Self::Varredura,
            ChaveArg::Leitura => Self::LeituraDeLivros,
            ChaveArg::Ia => Self::Ia,
        }
    }
}

/// Parâmetros vivos de paralelismo e lote (ADR 0009).
#[derive(Subcommand, Debug)]
enum ControleSub {
    /// Lista os parâmetros com o valor atual, a faixa e quando a mudança passa a valer
    Parametros,
    /// Muda um parâmetro (`dag controle parametros` mostra os nomes). Responde na hora, mesmo com
    /// um trabalho longo em curso; vale a partir do próximo item
    Definir {
        /// Nome do parâmetro (ex.: `max_discos_extracao`, `ia.lote`, `scan.concorrencia`)
        parametro: String,
        valor: u32,
    },
    /// Regra de Autopausa da IA: sem opções mostra os limites; com opções grava (vale na hora)
    Autopausa {
        /// Abaixo disso (tokens/s) a IA conta como lenta (padrão 20)
        #[arg(long, value_name = "N")]
        min_tokens: Option<u32>,
        /// Minutos seguidos de lentidão até pausar (padrão 10)
        #[arg(long, value_name = "MIN")]
        janela_min: Option<u32>,
        /// De quantos em quantos minutos testar a retomada pela VRAM livre (padrão 15)
        #[arg(long, value_name = "MIN")]
        verificar_min: Option<u32>,
        /// VRAM que o modelo ocupa, em MiB, que a VRAM livre precisa comportar (padrão 9216, gemma3:12b com contexto de 8k)
        #[arg(long, value_name = "MIB")]
        vram_modelo_mib: Option<u64>,
        /// Liga ou desliga a regra
        #[arg(long, value_name = "true|false")]
        ativa: Option<bool>,
    },
    /// Autopausa Térmica e descanso entre lotes: sem opções mostra os limites e as temperaturas
    /// atuais; com opções grava (vale na hora)
    Termica {
        /// Média da CPU na janela acima daqui (°C) pausa IA, Leitura e Varredura (padrão 85)
        #[arg(long, value_name = "C")]
        limite_cpu: Option<u32>,
        /// Média da GPU na janela acima daqui (°C) pausa (padrão 85)
        #[arg(long, value_name = "C")]
        limite_gpu: Option<u32>,
        /// Janela da média das temperaturas, em segundos: 20 a 1800 (padrão 120)
        #[arg(long, value_name = "S")]
        janela_media_s: Option<u32>,
        /// Só religa com CPU e GPU neste valor ou abaixo (padrão 70)
        #[arg(long, value_name = "C")]
        retomar_abaixo: Option<u32>,
        /// Segundos seguidos frio até religar (padrão 120)
        #[arg(long, value_name = "S")]
        estabilidade_s: Option<u32>,
        /// A Varredura (hash) também pausa pelo calor (padrão true)
        #[arg(long, value_name = "true|false")]
        incluir_varredura: Option<bool>,
        /// Descanso depois de cada lote enviado à IA, em ms; 0 desliga (padrão 2000)
        #[arg(long, value_name = "MS")]
        descanso_ms: Option<u32>,
        /// Liga ou desliga a regra
        #[arg(long, value_name = "true|false")]
        ativa: Option<bool>,
    },
}

#[derive(ValueEnum, Debug, Clone, Copy)]
enum AcaoChaveArg {
    /// Volta a rodar
    Ligar,
    /// Pausa pelo usuário (nada é cancelado; o trabalho espera)
    Pausar,
}

#[derive(Subcommand, Debug)]
enum Config {
    /// Mostra ou define o paralelismo padrão do Hash Completo (persistido no Catálogo; vale a
    /// partir da próxima execução ou retomada)
    Hash(ArgsHash),
}

#[derive(Subcommand, Debug)]
enum Sub {
    /// Lista Volumes (padrão: só os reais: físicos, removíveis e de rede)
    Volumes {
        /// Mostra também os volumes de imagem/virtuais (snap, loop, zram...), com a coluna CLASSE
        #[arg(long)]
        todos: bool,
    },
    /// Inicia uma varredura
    Scan {
        /// Full Scan: inventário, Hash Completo, Grupos de Duplicados e reavaliação das Marcações
        #[arg(long, conflicts_with = "fast", required_unless_present_any = ["fast", "retomar"])]
        full: bool,
        /// Pula Hash, duplicados e reavaliação (inventário rápido, sem leitura do conteúdo)
        #[arg(long, conflicts_with_all = ["fast", "retomar"])]
        sem_hash: bool,
        /// Com --full: lê o conteúdo de todos os arquivos de novo, em vez de reaproveitar o hash
        /// dos que não mudaram (a abertura do agente nunca faz isso sozinha)
        #[arg(long, requires = "full", conflicts_with = "sem_hash")]
        reler_tudo: bool,
        /// Fast Scan: reconcilia reaproveitando o que não mudou
        #[arg(long, required_unless_present_any = ["full", "retomar"])]
        fast: bool,
        /// Pastas que negam acesso: pede ao Polkit (pkexec + dag-helper) a leitura só dos
        /// metadados delas. Nunca roda o DAG como root; a senha vai só ao diálogo do sistema
        #[arg(long, conflicts_with = "retomar")]
        elevar: bool,
        /// Retoma a execução ID (cancelada, pausada ou interrompida)
        #[arg(long, value_name = "ID", conflicts_with_all = ["full", "fast", "raizes"])]
        retomar: Option<i64>,
        #[command(flatten)]
        hash: ArgsHash,
        /// Raízes da varredura
        /// (Fast Scan sem raízes: todas as raízes já varridas)
        #[arg(required_unless_present_any = ["retomar", "fast"])]
        raizes: Vec<String>,
    },
    /// Monitora as raízes (inotify) e reconcilia o Catálogo; roda até Ctrl-C
    Monitorar {
        /// Raízes a monitorar (padrão: todas as raízes já varridas)
        raizes: Vec<String>,
        /// Intervalo da reconciliação periódica (ex.: 30m, 90s, 2h, 1d; 0 ou nunca desliga)
        #[arg(long, value_name = "INTERVALO", value_parser = parse_intervalo)]
        reconciliar_a_cada: Option<u64>,
        /// Não calcula Hash Completo após as reconciliações
        #[arg(long)]
        sem_hash: bool,
    },
    /// Erros da varredura: esperados, aceitos, avisos e erros reais, por código e por pasta
    Erros(ErrosArg),
    /// Exclui do escopo das próximas varreduras o que casar o glob (ex.: `~/.cache`)
    Excluir {
        /// Glob de caminho (`~`, `*`, `**`, `?`); o que casar não é varrido
        padrao: String,
        /// Justificativa registrada (A-19)
        #[arg(long)]
        motivo: Option<String>,
    },
    /// Lista os eventos de arquivos/volumes persistidos (mais recentes primeiro)
    Eventos {
        /// Máximo de eventos (padrão 50)
        #[arg(long)]
        limite: Option<u32>,
    },
    /// Lista os filhos de uma pasta catalogada, do maior para o menor
    Explorar {
        /// Pasta (padrão: as Raízes catalogadas)
        pasta: Option<String>,
        /// Máximo de entradas (padrão 50)
        #[arg(long)]
        limite: Option<u32>,
        /// Cursor da página seguinte (impresso ao fim da página anterior)
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Pausa uma varredura (de qualquer cliente: GUI, CLI, MCP ou a abertura do agente)
    Pausar(ControleArg),
    /// Retoma uma varredura pausada
    Retomar(ControleArg),
    /// Cancela uma varredura (ou um trabalho ainda na fila)
    Cancelar(ControleArg),
    /// Mostra o progresso das varreduras (`--seguir` acompanha os eventos do agente)
    Status(StatusArg),
    /// Acompanha os eventos do agente: trabalhos iniciados por qualquer cliente, progresso,
    /// monitor e Ponto de Confiança (o mesmo que `status --seguir`)
    Acompanhar,
    /// Lista os trabalhos do agente (em andamento e na fila) e quem os iniciou
    Jobs,
    /// Fila de Serviço: pedidos de senha e falhas de leitura de contêineres
    Fila {
        #[command(subcommand)]
        acao: AcaoFila,
    },
    /// Cofre de Senhas dos contêineres (as senhas ficam no chaveiro do sistema)
    Cofre {
        #[command(subcommand)]
        acao: AcaoCofre,
    },
    /// Conteúdo de contêineres (compactados): `ler` roda a etapa; sem ação mostra o andamento
    Conteineres {
        #[arg(value_enum)]
        acao: Option<AcaoConteineres>,
    },
    /// Lista o conteúdo de um contêiner catalogado (pasta virtual)
    Conteudo {
        /// Arquivo contêiner (zip, 7z, rar, tar...)
        conteiner: String,
        /// Pasta dentro do contêiner (padrão: raiz)
        #[arg(default_value = "")]
        pasta: String,
        /// Entra no Membro aninhado de ordem N (veja a coluna ORDEM)
        #[arg(long)]
        aninhado: Option<i64>,
        #[arg(long)]
        limite: Option<u32>,
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Lista Grupos de Duplicados (maior espaço recuperável primeiro)
    Duplicados {
        /// `reconstruir`: refaz os Grupos de Duplicados a partir dos hashes atuais (minutos em
        /// Catálogos grandes; roda no agente com progresso) em vez de listar
        #[arg(value_enum)]
        acao: Option<AcaoDuplicados>,
        /// Só grupos com cópia neste Volume (id, rótulo ou ponto de montagem)
        #[arg(long)]
        volume: Option<String>,
        /// Tamanho mínimo do arquivo (ex.: 10M, 1,5G; unidades binárias)
        #[arg(long, value_name = "TAMANHO", value_parser = parse_tamanho)]
        min_tamanho: Option<u64>,
        #[arg(long, value_enum)]
        ordem: Option<OrdemArg>,
        /// Máximo de grupos (padrão 50)
        #[arg(long)]
        limite: Option<u32>,
        /// Cursor da página seguinte (impresso ao fim da página anterior)
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Mostra um Grupo de Duplicados: cópias, Marcações, Cobertura
    Grupo {
        /// Id do grupo (veja `dag duplicados`)
        id: i64,
    },
    /// Define a Cópia Principal de um grupo (persiste entre varreduras)
    Principal {
        grupo: i64,
        /// Arquivo (caminho catalogado ou id) que passa a ser a Cópia Principal
        #[arg(required_unless_present = "auto")]
        arquivo: Option<String>,
        /// Volta à escolha automática pela Prioridade de Volume
        #[arg(long, conflicts_with = "arquivo")]
        auto: bool,
    },
    /// Cria uma Marcação (somente no Catálogo; nada é apagado nem movido)
    #[command(subcommand)]
    Marcar(Marcar),
    /// Remove uma Marcação
    Desmarcar(AlvoMarcacao),
    /// Lixeira em dois níveis: mover para a DAG-Lixeira do Volume, restaurar e listar
    #[command(subcommand)]
    Lixeira(Lixeira),
    /// Confirma de novo uma Marcação Pendente (conteúdo mudou depois de marcada)
    Confirmar {
        /// Id da Marcação (veja `dag relatorio marcacoes`)
        marcacao: i64,
    },
    /// Define a Prioridade de Volume (do mais ao menos prioritário): Volumes ou pastas
    Prioridade {
        #[arg(required = true, value_name = "VOLUME|PASTA")]
        ordem: Vec<String>,
    },
    /// Relatórios: cobertura, sem-cobertura, espaco, marcacoes
    Relatorio {
        #[arg(value_enum)]
        tipo: TipoRel,
        /// Nível do relatório de espaço
        #[arg(long, value_enum)]
        nivel: Option<NivelArg>,
        /// Grava o relatório inteiro neste arquivo (.csv ou .json; não sobrescreve)
        #[arg(long, value_name = "ARQUIVO")]
        saida: Option<PathBuf>,
        #[arg(long)]
        limite: Option<u32>,
        #[arg(long)]
        cursor: Option<String>,
    },
    /// Verificação de Integridade
    Verificar {
        /// Raízes (padrão: todas)
        raizes: Vec<String>,
        #[command(flatten)]
        hash: ArgsHash,
    },
    /// Chaves do agente (varredura, leitura de livros, IA): sem argumentos lista o estado; com
    /// `<chave> <ligar|pausar>` liga ou pausa. O estado persiste e vale na hora. Também mostra
    /// (`parametros`) e muda (`definir <param> <valor>`) o paralelismo e o lote, na hora
    #[command(args_conflicts_with_subcommands = true)]
    Controle {
        #[arg(requires = "acao")]
        chave: Option<ChaveArg>,
        #[arg(requires = "chave")]
        acao: Option<AcaoChaveArg>,
        #[command(subcommand)]
        sub: Option<ControleSub>,
    },
    /// Configurações persistidas no Catálogo
    #[command(subcommand)]
    Config(Config),
    /// Gerencia o serviço em segundo plano
    #[command(subcommand)]
    Servico(Servico),
    /// Atalho no menu de aplicativos e na área de trabalho (KDE e GNOME)
    #[command(subcommand)]
    Desktop(Desktop),
    /// Operações sobre o Catálogo
    #[command(subcommand)]
    Catalogo(Catalogo),
    /// Curadoria Bibliográfica (Calibre): registrar, sincronizar, duplicatas, fila, revisão,
    /// cadastro e homologação. A Biblioteca Homologada é só leitura
    #[command(subcommand)]
    Biblioteca(biblioteca::Biblioteca),
    /// Guardados: vídeos e posts da internet com Tags e Transcrição pesquisável
    #[command(subcommand)]
    Guardados(guardados::Guardados),
    /// Acesso Direto do app do Chico Hub pela Tailscale: parear aparelhos, Raízes Privadas, busca
    #[command(subcommand)]
    Acesso(acesso::Acesso),
    /// Modelos de IA local: perfis e benchmark (não usa o agente)
    #[command(subcommand)]
    Modelos(modelos::Modelos),
    /// Plugin do Chico Hub: configura a conexão com o Gateway e mostra o estado (não usa o
    /// agente; ele relê a configuração sozinho)
    #[command(subcommand)]
    Hub(hub::Hub),
    /// Servidor MCP por stdio
    Mcp,
    /// Agente em segundo plano: único escritor do Catálogo, serve o socket local e monitora as
    /// raízes (processo em primeiro plano; a unidade systemd o usa)
    Agente {
        /// Não monitora as raízes catalogadas
        #[arg(long)]
        sem_monitor: bool,
        /// Não retoma sozinho as execuções interrompidas (queda, falta de energia); elas ficam
        /// `interrompida` até `dag scan --retomar <id>`
        #[arg(long)]
        sem_retomar_automatico: bool,
        /// Quando verificar as raízes ao abrir (Fast Scan, hash só do que é novo ou mudou):
        /// `sempre` (padrão), `nao-confiaveis` (só as fora do Ponto de Confiança) ou `nunca`
        #[arg(long, value_name = "QUANDO", default_value = "sempre")]
        verificar_ao_abrir: dag_agent::VerificarAoAbrir,
        /// Teto de passadas de verificação por abertura até uma passada sem mudanças
        #[arg(long, value_name = "N", default_value_t = 3)]
        max_passadas: u32,
        /// O que fazer quando o executável do agente é trocado (`cargo install`): `reiniciar-agora`
        /// (padrão: o trabalho em curso é interrompido num ponto seguro e retomado sozinho pelo
        /// agente novo, sem perda), `esperar-trabalho` (reinicia quando não houver trabalho) ou
        /// `avisar` (só avisa os clientes; o botão da GUI ou `dag servico reiniciar` aplica)
        #[arg(long, value_name = "POLITICA", default_value_t = dag_agent::PoliticaAtualizacao::default())]
        ao_atualizar: dag_agent::PoliticaAtualizacao,
        /// Leitores por disco no hash deste agente (vence o persistido; o pedido vence este)
        #[command(flatten)]
        hash: ArgsHash,
    },
}

#[derive(Subcommand, Debug)]
enum Marcar {
    /// Marcação de Backup: a cópia é intencional e deve ser preservada
    Backup(AlvoMarcacao),
    /// Marcação para Deleção: candidata a descarte (não apaga nada)
    Delecao(AlvoMarcacao),
}

/// Alvos da Lixeira: repita as flags para vários.
#[derive(Args, Debug)]
struct AlvosLixeira {
    /// Arquivo: caminho catalogado ou id numérico
    #[arg(long, value_name = "CAMINHO|ID")]
    arquivo: Vec<String>,
    /// Pasta catalogada: só vai se todo arquivo catalogado dentro dela tem Marcação para Deleção
    #[arg(long, value_name = "PASTA")]
    pasta: Vec<String>,
    /// Grupo de Duplicados (id): as cópias dele com Marcação para Deleção
    #[arg(long, value_name = "ID")]
    grupo: Vec<i64>,
}

impl AlvosLixeira {
    fn alvos(self) -> Vec<Alvo> {
        let mut v: Vec<Alvo> = self
            .arquivo
            .iter()
            .map(|a| Alvo::from_arquivo_arg(a))
            .collect();
        v.extend(self.pasta.iter().map(|p| Alvo::Pasta(absoluto(p))));
        v.extend(self.grupo.into_iter().map(|g| Alvo::Grupo(GrupoId(g))));
        v
    }
}

#[derive(Subcommand, Debug)]
enum Lixeira {
    /// Move cópias com Marcação para Deleção para a DAG-Lixeira do próprio Volume (rename; nunca
    /// apaga nem copia). Pede confirmação duas vezes
    Mover {
        #[command(flatten)]
        alvos: AlvosLixeira,
        /// Confirma que mover Única Cópia (sem outra cópia no Catálogo) é intencional
        #[arg(long)]
        ultima_copia: bool,
        /// Passo explícito: marca para deleção o que falta numa pasta antes de movê-la
        #[arg(long)]
        marcar_tudo: bool,
        /// Confirma sem perguntar; dado duas vezes (`--sim --sim`) dispensa as duas perguntas
        #[arg(long, action = clap::ArgAction::Count)]
        sim: u8,
        /// Equivale a `--sim --sim`
        #[arg(long)]
        confirmar_duas_vezes: bool,
        /// Só mostra o que seria movido
        #[arg(long)]
        simular: bool,
    },
    /// Devolve Na Lixeira para a origem (nome com sufixo se estiver ocupada)
    Restaurar {
        #[command(flatten)]
        alvos: AlvosLixeira,
        /// Restaura tudo o que está Na Lixeira de um Volume (id, rótulo ou ponto de montagem)
        #[arg(long, value_name = "VOLUME")]
        volume: Vec<String>,
    },
    /// Lista o que está Na Lixeira
    Listar {
        #[arg(long)]
        limite: Option<u32>,
        #[arg(long)]
        cursor: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
enum Desktop {
    /// Instala ícone, entrada no menu e lançador na área de trabalho (idempotente)
    Instalar,
    /// Remove tudo o que `instalar` criou
    Remover,
}

#[derive(Subcommand, Debug)]
enum Servico {
    /// Estado do serviço (instalado, autostart, ativo, PID, linger)
    #[command(alias = "status")]
    Estado,
    /// Instala (ou atualiza) a unidade systemd de usuário, habilita e inicia. Se um agente
    /// lançado pela GUI já serve o Catálogo, ele é encerrado com limpeza e o serviço retoma
    Instalar {
        /// Só escreve a unidade (não habilita nem inicia)
        #[arg(long)]
        sem_iniciar: bool,
        /// Liga também o linger (`loginctl enable-linger`): sobe no boot e sobrevive ao logout
        #[arg(long)]
        iniciar_no_boot: bool,
    },
    /// Para, desabilita e remove a unidade
    Remover,
    Iniciar,
    Parar,
    Reiniciar,
    /// Liga ou desliga a inicialização automática (no login)
    Autostart {
        #[arg(value_parser = ["on", "off"])]
        estado: String,
    },
    /// Linger: mantém o serviço de usuário desde o boot e após o último logout
    /// (`loginctl enable-linger`; pode pedir autorização do Polkit)
    Linger {
        #[arg(value_parser = ["on", "off"])]
        estado: String,
    },
}

#[derive(Subcommand, Debug)]
enum Catalogo {
    /// Backup consistente do Catálogo
    Backup { destino: String },
}

/// `30m`, `90s`, `2h`, `1d` ou segundos puros; `0`/`nunca` desliga (devolve 0).
fn parse_intervalo(t: &str) -> Result<u64, String> {
    let t = t.trim().to_lowercase();
    if t == "nunca" || t == "0" {
        return Ok(0);
    }
    let (num, mult) = match t.chars().last() {
        Some('s') => (&t[..t.len() - 1], 1),
        Some('m') => (&t[..t.len() - 1], 60),
        Some('h') => (&t[..t.len() - 1], 3600),
        Some('d') => (&t[..t.len() - 1], 86_400),
        _ => (t.as_str(), 1),
    };
    let n: u64 = num
        .trim()
        .parse()
        .map_err(|_| format!("intervalo inválido: {t} (use 30m, 90s, 2h, 1d)"))?;
    n.checked_mul(mult)
        .ok_or_else(|| "intervalo grande demais".to_string())
}

/// Lê uma senha da entrada padrão. Em terminal, pede sem eco (via `stty`) e nunca a aceita em
/// argumento de linha de comando (ficaria visível em `ps` e no histórico do shell).
fn ler_senha(pergunta: &str) -> Option<dag_core::Senha> {
    use std::io::{BufRead, IsTerminal, Write};
    let tty = std::io::stdin().is_terminal();
    if tty {
        eprint!("{pergunta}");
        let _ = std::io::stderr().flush();
        let _ = std::process::Command::new("stty").arg("-echo").status();
    }
    let mut linha = String::new();
    let lido = std::io::stdin().lock().read_line(&mut linha);
    if tty {
        let _ = std::process::Command::new("stty").arg("echo").status();
        eprintln!();
    }
    if lido.is_err() {
        return None;
    }
    let s = linha.trim_end_matches(['\n', '\r']).to_string();
    if s.is_empty() {
        eprintln!("erro: senha vazia");
        return None;
    }
    Some(dag_core::Senha(s))
}

fn exec_controle(a: &ControleArg) -> Option<ExecucaoId> {
    a.execucao.map(ExecucaoId)
}

/// `None` para `dag mcp`, que não é um `Comando`.
fn montar(sub: Sub) -> Option<Comando> {
    Some(match sub {
        Sub::Volumes { .. } => Comando::ListarVolumes,
        Sub::Scan {
            retomar: Some(id),
            hash,
            ..
        } => Comando::Retomar {
            execucao: Some(ExecucaoId(id)),
            threads_por_disco: hash.threads_por_disco,
            max_discos: hash.max_discos,
        },
        Sub::Scan {
            full,
            raizes,
            sem_hash,
            elevar,
            reler_tudo,
            hash,
            ..
        } => Comando::IniciarScan {
            modo: if full {
                ModoVarredura::FullScan
            } else {
                ModoVarredura::FastScan
            },
            raizes,
            sem_hash,
            elevar,
            releitura_total: reler_tudo,
            threads_por_disco: hash.threads_por_disco,
            max_discos: hash.max_discos,
        },
        Sub::Monitorar {
            raizes,
            reconciliar_a_cada,
            sem_hash,
        } => Comando::Monitorar {
            raizes,
            reconciliar_a_cada_s: reconciliar_a_cada,
            sem_hash,
        },
        Sub::Eventos { limite } => Comando::Eventos { limite },
        Sub::Excluir { padrao, motivo } => Comando::Excluir { padrao, motivo },
        Sub::Erros(e) => match e.acao {
            Some(AcaoErros::Regras) => Comando::ErrosRegras,
            Some(AcaoErros::Aceitar {
                padrao,
                codigo,
                motivo,
            }) => Comando::ErrosAceitar {
                padrao,
                codigo,
                motivo,
            },
            Some(AcaoErros::Remover { id }) => Comando::ErrosRemover { id },
            Some(AcaoErros::RemoverExclusao { id }) => Comando::ExclusaoRemover { id },
            None => Comando::ErrosDaVarredura {
                execucao: e.execucao.map(ExecucaoId),
                agrupar: Some(match e.agrupar {
                    AgruparArg::Codigo => dag_core::erros::AgruparErros::Codigo,
                    AgruparArg::Pasta => dag_core::erros::AgruparErros::Pasta,
                }),
                codigo: e.codigo,
                pasta: e.pasta,
                amostras: e.amostras,
            },
        },
        Sub::Explorar {
            pasta,
            limite,
            cursor,
        } => Comando::Explorar {
            pasta,
            limite,
            cursor,
        },
        Sub::Pausar(a) => match a.job {
            Some(job) => Comando::PausarJob { job },
            None => Comando::Pausar {
                execucao: exec_controle(&a),
            },
        },
        Sub::Retomar(a) => match a.job {
            Some(job) => Comando::RetomarJob { job },
            None => Comando::Retomar {
                execucao: exec_controle(&a),
                threads_por_disco: None,
                max_discos: None,
            },
        },
        Sub::Cancelar(a) => match a.job {
            Some(job) => Comando::CancelarJob { job },
            None => Comando::Cancelar {
                execucao: exec_controle(&a),
            },
        },
        Sub::Status(a) => Comando::Status {
            execucao: a.execucao.map(ExecucaoId),
        },
        Sub::Jobs => Comando::ListarJobs,
        Sub::Fila { acao } => match acao {
            AcaoFila::Listar { todos } => Comando::ListarPedidos {
                incluir_encerrados: todos,
            },
            AcaoFila::Senha { id } => Comando::ResolverPedido {
                id,
                senha: ler_senha("Senha do contêiner: ")?,
            },
            AcaoFila::Descartar { id } => Comando::DispensarPedido { id },
            AcaoFila::TentarDeNovo { id } => Comando::TentarDeNovo { id },
        },
        Sub::Cofre { acao } => match acao {
            AcaoCofre::Listar => Comando::CofreListar,
            AcaoCofre::Adicionar { rotulo } => Comando::CofreAdicionar {
                rotulo,
                senha: ler_senha("Senha a guardar no Cofre: ")?,
            },
            AcaoCofre::Remover { id } => Comando::CofreRemover { id },
        },
        Sub::Conteineres { acao } => match acao {
            Some(AcaoConteineres::Ler) => Comando::LerConteineres,
            None => Comando::StatusConteineres,
        },
        Sub::Conteudo {
            conteiner,
            pasta,
            aninhado,
            limite,
            cursor,
        } => Comando::ExplorarConteiner {
            conteiner,
            pai_ordem: aninhado,
            pasta,
            limite,
            cursor,
        },
        Sub::Duplicados {
            acao: Some(AcaoDuplicados::Reconstruir),
            ..
        } => Comando::ReconstruirDuplicados,
        Sub::Duplicados {
            acao: None,
            volume,
            min_tamanho,
            ordem,
            limite,
            cursor,
        } => Comando::ListarDuplicados {
            volume,
            tamanho_minimo: min_tamanho,
            ordem: ordem.map(|o| match o {
                OrdemArg::Recuperavel => OrdemDuplicados::Recuperavel,
                OrdemArg::Tamanho => OrdemDuplicados::Tamanho,
            }),
            limite,
            cursor,
        },
        Sub::Grupo { id } => Comando::DetalharGrupo { grupo: GrupoId(id) },
        Sub::Principal {
            grupo,
            arquivo,
            auto,
        } => Comando::DefinirCopiaPrincipal {
            grupo: GrupoId(grupo),
            arquivo: if auto {
                None
            } else {
                arquivo.as_deref().map(Alvo::from_arquivo_arg)
            },
        },
        Sub::Marcar(Marcar::Backup(a)) => Comando::MarcarBackup { alvo: a.alvo() },
        Sub::Marcar(Marcar::Delecao(a)) => Comando::MarcarDelecao { alvo: a.alvo() },
        Sub::Desmarcar(a) => Comando::Desmarcar { alvo: a.alvo() },
        Sub::Lixeira(Lixeira::Mover {
            alvos,
            ultima_copia,
            marcar_tudo,
            simular,
            ..
        }) => Comando::MoverParaLixeira {
            alvos: alvos.alvos(),
            confirmacao_unica_copia: ultima_copia,
            marcar_tudo,
            simular,
        },
        Sub::Lixeira(Lixeira::Restaurar { alvos, volume }) => {
            let mut a = alvos.alvos();
            a.extend(volume.into_iter().map(Alvo::Volume));
            Comando::RestaurarDaLixeira { alvos: a }
        }
        Sub::Lixeira(Lixeira::Listar { limite, cursor }) => {
            Comando::ListarLixeira { limite, cursor }
        }
        Sub::Confirmar { marcacao } => Comando::ConfirmarMarcacao {
            marcacao: MarcacaoId(marcacao),
        },
        Sub::Prioridade { ordem } => Comando::DefinirPrioridadeVolume { ordem },
        Sub::Relatorio {
            tipo,
            nivel,
            saida,
            limite,
            cursor,
        } => Comando::Relatorio {
            tipo: match tipo {
                TipoRel::Cobertura => TipoRelatorio::Cobertura,
                TipoRel::SemCobertura => TipoRelatorio::SemCobertura,
                TipoRel::Espaco => TipoRelatorio::Espaco,
                TipoRel::Marcacoes => TipoRelatorio::Marcacoes,
            },
            nivel: nivel.map(|n| match n {
                NivelArg::Computador => NivelEspaco::Computador,
                NivelArg::Volume => NivelEspaco::Volume,
                NivelArg::Pasta => NivelEspaco::Pasta,
                NivelArg::Grupo => NivelEspaco::Grupo,
            }),
            limite,
            cursor,
            saida: saida.map(|p| absoluto(&p.to_string_lossy())),
        },
        Sub::Verificar { raizes, hash } => Comando::VerificarIntegridade {
            raizes: raizes.iter().map(|r| absoluto(r)).collect(),
            threads_por_disco: hash.threads_por_disco,
            max_discos: hash.max_discos,
        },
        Sub::Controle {
            sub:
                Some(ControleSub::Autopausa {
                    min_tokens,
                    janela_min,
                    verificar_min,
                    vram_modelo_mib,
                    ativa,
                }),
            ..
        } => Comando::AutopausaConfig {
            ativa,
            min_tokens_por_seg: min_tokens,
            janela_min,
            verificar_retomada_min: verificar_min,
            vram_modelo_mib,
        },
        Sub::Controle {
            sub:
                Some(ControleSub::Termica {
                    limite_cpu,
                    limite_gpu,
                    janela_media_s,
                    retomar_abaixo,
                    estabilidade_s,
                    incluir_varredura,
                    descanso_ms,
                    ativa,
                }),
            ..
        } => Comando::AutopausaTermicaConfig {
            ativa,
            limite_cpu_c: limite_cpu,
            limite_gpu_c: limite_gpu,
            janela_media_s,
            retomar_abaixo_c: retomar_abaixo,
            estabilidade_s,
            incluir_varredura,
            descanso_entre_lotes_ms: descanso_ms,
        },
        Sub::Controle {
            sub: Some(ControleSub::Parametros),
            ..
        } => Comando::ParametrosObter,
        Sub::Controle {
            sub: Some(ControleSub::Definir { parametro, valor }),
            ..
        } => Comando::ParametroDefinir {
            nome: parametro,
            valor,
        },
        Sub::Controle {
            chave: Some(chave),
            acao: Some(acao),
            ..
        } => Comando::ChaveDefinir {
            chave: chave.into(),
            ligada: matches!(acao, AcaoChaveArg::Ligar),
        },
        Sub::Controle { .. } => Comando::ChavesObter,
        Sub::Config(Config::Hash(h)) => Comando::ConfigHash {
            threads_por_disco: h.threads_por_disco,
            max_discos: h.max_discos,
        },
        Sub::Servico(s) => Comando::Servico {
            acao: match s {
                Servico::Estado => AcaoServico::Estado,
                Servico::Reiniciar => AcaoServico::Reiniciar,
                Servico::Linger { estado } => AcaoServico::PersistirSemSessao {
                    ativo: estado == "on",
                },
                Servico::Instalar {
                    sem_iniciar: true, ..
                } => AcaoServico::Instalar,
                Servico::Instalar {
                    iniciar_no_boot, ..
                } => AcaoServico::InstalarEAtivar {
                    boot: iniciar_no_boot,
                },
                Servico::Remover => AcaoServico::Remover,
                Servico::Iniciar => AcaoServico::Iniciar,
                Servico::Parar => AcaoServico::Parar,
                Servico::Autostart { estado } => AcaoServico::Autostart {
                    ativo: estado == "on",
                },
            },
        },
        Sub::Catalogo(Catalogo::Backup { destino }) => Comando::BackupCatalogo { destino },
        Sub::Mcp
        | Sub::Agente { .. }
        | Sub::Acompanhar
        | Sub::Desktop(_)
        | Sub::Biblioteca(_)
        | Sub::Guardados(_)
        | Sub::Acesso(_)
        | Sub::Modelos(_)
        | Sub::Hub(_) => return None,
    })
}

static INTERROMPIDO: AtomicBool = AtomicBool::new(false);

/// Primeiro Ctrl-C cancela a varredura com limpeza (a fila fica retomável); o segundo aborta.
/// Com o agente em segundo plano, o cancelamento vai pelo socket e o trabalho dele é que para.
fn instalar_ctrl_c(cancelador: Cancelador) {
    let r = ctrlc::set_handler(move || {
        if INTERROMPIDO.swap(true, Ordering::SeqCst) {
            std::process::exit(130);
        }
        if !cancelador.cancelar() {
            // Ainda na fila: o trabalho em andamento é de outro e segue.
            eprintln!("\nsaindo: o pedido ainda esperava na fila; o trabalho em andamento segue");
            std::process::exit(130);
        }
        eprintln!("\ncancelando: gravando o que já foi lido (Ctrl-C de novo aborta)...");
    });
    if let Err(e) = r {
        eprintln!("aviso: Ctrl-C não tratado ({e})");
    }
}

fn codigo_de_saida(r: &Resposta) -> u8 {
    match r {
        Resposta::Erro { codigo, .. } if codigo == "nao_implementado" => 2,
        Resposta::Erro { .. } => 1,
        Resposta::ScanConcluido { desfecho, .. } if desfecho == "cancelada" => 130,
        Resposta::Biblioteca {
            dados: dag_core::DadosBiblioteca::Processada { resumo },
        } if resumo.interrompido => 130,
        Resposta::Biblioteca {
            dados: dag_core::DadosBiblioteca::Enfileirada { resumo },
        } if resumo.interrompido => 130,
        Resposta::Lixeira { resultado }
            if resultado.total_arquivos == 0 && !resultado.recusados.is_empty() =>
        {
            1
        }
        _ => 0,
    }
}

/// Resultado de um comando e, para `dag status`, quem o atendeu.
struct Execucao {
    resposta: Resposta,
    /// `Some(None)`: sem agente (sessão); `Some(Some(..))`: agente em segundo plano.
    agente: Option<Option<dag_agent::InfoServidor>>,
    /// Só em `dag status` com agente: os trabalhos dele.
    jobs: Option<Vec<dag_core::JobInfo>>,
    /// Só em `dag status` com agente: Autopausa Térmica e temperaturas.
    termica: Option<Resposta>,
}

fn executar(cli: Cli) -> Execucao {
    let sem = |resposta| Execucao {
        resposta,
        agente: None,
        jobs: None,
        termica: None,
    };
    // Mover para a Lixeira confirma duas vezes (flags dispensam), depois da simulação.
    let confirmacao = match &cli.comando {
        Sub::Lixeira(Lixeira::Mover {
            sim,
            confirmar_duas_vezes,
            ..
        }) => Some(lixeira::Confirmacao {
            sim: *sim,
            duas_vezes: *confirmar_duas_vezes,
        }),
        _ => None,
    };
    let mut fluxo = biblioteca::Fluxo::Simples;
    // `dag guardados navegador login`: o Chrome abre aqui, na sessão de quem digitou.
    let mut login_no_navegador: Option<String> = None;
    let comando = match cli.comando {
        Sub::Biblioteca(b) => match biblioteca::preparar(b, saida::agora_s()) {
            Ok((c, f)) => {
                fluxo = f;
                c
            }
            Err(e) => return sem(*e),
        },
        Sub::Acesso(a) => acesso::preparar(a),
        Sub::Guardados(g) => {
            login_no_navegador = guardados::pedido_de_login(&g);
            match guardados::preparar(g) {
                Ok(c) => c,
                Err(e) => return sem(*e),
            }
        }
        outro => match montar(outro) {
            Some(c) => c,
            None => {
                return sem(Resposta::Erro {
                    codigo: "nao_implementado".into(),
                    mensagem: "subcomando sem comando associado".into(),
                });
            }
        },
    };
    if let Some(n) = incremento_pendente(&comando) {
        return sem(Resposta::Erro {
            codigo: "nao_implementado".into(),
            mensagem: format!("ainda não implementado (incremento {n})"),
        });
    }
    let caminho = match caminho_catalogo_do_ambiente(cli.catalogo.as_deref()) {
        Ok(c) => c,
        Err(e) => return sem(e.para_resposta()),
    };
    // O serviço é gerido direto no systemd do usuário: não abre o Catálogo (que pode estar com o
    // agente em segundo plano) nem cria nada.
    if let Comando::Servico { acao } = &comando {
        let resposta = dag_agent::servico::executar_avulso(*acao, &caminho);
        if matches!(
            acao,
            AcaoServico::Instalar | AcaoServico::InstalarEAtivar { .. }
        ) && !matches!(resposta, Resposta::Erro { .. })
        {
            eprintln!(
                "dica: para o ícone no menu e na área de trabalho, rode `dag desktop instalar`."
            );
        }
        return sem(resposta);
    }
    let socket = cli.socket.unwrap_or_else(caminho_socket_padrao);
    let opcoes = OpcoesConexao::novo(cli.sem_agente);
    let mut conexao = match Conexao::abrir_para_com(&caminho, &socket, &comando, &opcoes) {
        Ok(c) => c,
        Err(e) => return sem(e.para_resposta()),
    };
    instalar_ctrl_c(conexao.cancelador());
    if let Some(plataforma) = login_no_navegador {
        let mut enviar = |c: Comando| match conexao.enviar(
            Pedido {
                autor: Autor::Cli,
                comando: c,
            },
            &mut |_| {},
        ) {
            Ok(r) => r,
            Err(e) => e.para_resposta(),
        };
        return sem(guardados::fluxo_login(&plataforma, &mut enviar, &mut |m| {
            eprintln!("{m}")
        }));
    }
    // Fluxos de vários passos da curadoria (homologação com confirmação dupla, conjunto ouro).
    match fluxo {
        biblioteca::Fluxo::Simples => {}
        biblioteca::Fluxo::Homologar(op) => {
            let mut exibidor = ExibidorStderr::novo();
            let mut enviar = |c: Comando| match conexao.enviar(
                Pedido {
                    autor: Autor::Cli,
                    comando: c,
                },
                &mut |p| exibidor.mostrar(p),
            ) {
                Ok(r) => r,
                Err(e) => e.para_resposta(),
            };
            let stdin = std::io::stdin();
            let tem_terminal = std::io::IsTerminal::is_terminal(&stdin);
            return sem(biblioteca::fluxo_homologar(
                &op,
                &mut enviar,
                tem_terminal,
                &mut stdin.lock(),
                &mut std::io::stderr(),
            ));
        }
        biblioteca::Fluxo::OuroExportar(op) => {
            let mut exibidor = ExibidorStderr::novo();
            let mut enviar = |c: Comando| match conexao.enviar(
                Pedido {
                    autor: Autor::Cli,
                    comando: c,
                },
                &mut |p| exibidor.mostrar(p),
            ) {
                Ok(r) => r,
                Err(e) => e.para_resposta(),
            };
            return sem(biblioteca::fluxo_ouro_exportar(&op, &mut enviar));
        }
    }
    if let (
        Some(conf),
        Comando::MoverParaLixeira {
            simular: false,
            alvos,
            confirmacao_unica_copia,
            marcar_tudo,
        },
    ) = (confirmacao, &comando)
    {
        let previa = Comando::MoverParaLixeira {
            alvos: alvos.clone(),
            confirmacao_unica_copia: *confirmacao_unica_copia,
            marcar_tudo: *marcar_tudo,
            simular: true,
        };
        match conexao.enviar(
            Pedido {
                autor: Autor::Cli,
                comando: previa,
            },
            &mut |_| {},
        ) {
            Ok(Resposta::Lixeira { resultado }) if resultado.total_arquivos > 0 => {
                eprint!("{}", saida::lixeira(&resultado));
                let stdin = std::io::stdin();
                if let Err(m) =
                    lixeira::confirmar(&resultado, conf, &mut stdin.lock(), &mut std::io::stderr())
                {
                    return sem(Resposta::Erro {
                        codigo: "cancelado".into(),
                        mensagem: m,
                    });
                }
            }
            // Nada a mover (tudo recusado) ou erro: mostra a resposta da simulação.
            Ok(outra) => return sem(outra),
            Err(e) => return sem(e.para_resposta()),
        }
    }
    let eh_status = matches!(comando, Comando::Status { .. });
    // Trabalhos longos da curadoria terminam mostrando `dag jobs` (o que o agente ainda faz).
    let quer_jobs = eh_status
        || matches!(
            comando,
            Comando::BibliotecaProcessar { .. }
                | Comando::BibliotecaSincronizar { .. }
                | Comando::BibliotecaEnfileirar { .. }
                | Comando::BibliotecaCadastrar { .. }
        );
    let mut exibidor = ExibidorStderr::novo();
    let resposta = match conexao.enviar(
        Pedido {
            autor: Autor::Cli,
            comando,
        },
        &mut |p| exibidor.mostrar(p),
    ) {
        Ok(r) => r,
        Err(e) => e.para_resposta(),
    };
    let agente = eh_status.then(|| conexao.info_daemon());
    // O estado de um agente inclui o que ele está fazendo, seja quem for que pediu.
    let jobs = (quer_jobs && conexao.eh_daemon())
        .then(|| {
            conexao
                .enviar(
                    Pedido {
                        autor: Autor::Cli,
                        comando: Comando::ListarJobs,
                    },
                    &mut |_| {},
                )
                .ok()
        })
        .flatten()
        .and_then(|r| match r {
            Resposta::Jobs { jobs } => Some(jobs),
            _ => None,
        });
    let termica = (eh_status && conexao.eh_daemon())
        .then(|| {
            conexao
                .enviar(
                    Pedido {
                        autor: Autor::Cli,
                        comando: Comando::AutopausaTermicaConfig {
                            ativa: None,
                            limite_cpu_c: None,
                            limite_gpu_c: None,
                            janela_media_s: None,
                            retomar_abaixo_c: None,
                            estabilidade_s: None,
                            incluir_varredura: None,
                            descanso_entre_lotes_ms: None,
                        },
                    },
                    &mut |_| {},
                )
                .ok()
        })
        .flatten()
        .filter(|r| matches!(r, Resposta::AutopausaTermica { .. }));
    Execucao {
        resposta,
        agente,
        jobs,
        termica,
    }
}

/// `dag agente`: roda o agente em primeiro plano até SIGTERM/SIGINT e encerra com checkpoint.
fn rodar_agente(
    catalogo: Option<&std::path::Path>,
    socket: Option<PathBuf>,
    sem_monitor: bool,
    abertura: dag_agent::PoliticaAbertura,
    hash: ArgsHash,
    ao_atualizar: dag_agent::PoliticaAtualizacao,
) -> ExitCode {
    let falha = |e: &dyn std::fmt::Display| {
        eprintln!("erro: {e}");
        ExitCode::from(1)
    };
    let caminho = match caminho_catalogo_do_ambiente(catalogo) {
        Ok(c) => c,
        Err(e) => return falha(&e),
    };
    let socket = socket.unwrap_or_else(caminho_socket_padrao);
    let mut cfg = ConfigServidor::novo(caminho, socket);
    cfg.politica_atualizacao = ao_atualizar;
    // Acesso Direto (ADR 0014): ligado, a menos que DAG_SEM_ACESSO=1 (testes) ou a configuração o desligue.
    cfg.acesso = std::env::var_os("DAG_SEM_ACESSO").is_none_or(|v| v != "1");
    // Ajuste fino da vigia do executável (testes): DAG_VIGIA_EXE_MS e DAG_ESTABILIDADE_EXE_MS.
    let ms = |var: &str| {
        std::env::var(var)
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map(std::time::Duration::from_millis)
    };
    if let (Some((i, e)), Some(novo_i)) = (cfg.vigia_exe.as_mut(), ms("DAG_VIGIA_EXE_MS")) {
        *i = novo_i;
        if let Some(novo_e) = ms("DAG_ESTABILIDADE_EXE_MS") {
            *e = novo_e;
        }
    }
    cfg.monitor = !sem_monitor;
    cfg.abertura = abertura;
    cfg.opcoes_hash = dag_core::OpcoesHash {
        threads_por_disco: hash.threads_por_disco,
        max_discos: hash.max_discos,
    };
    let servidor = match Servidor::iniciar(cfg) {
        Ok(s) => s,
        Err(e) => return falha(&e),
    };
    let (tx, rx) = std::sync::mpsc::channel();
    // `termination`: SIGINT, SIGTERM e SIGHUP.
    if let Err(e) = ctrlc::set_handler(move || {
        let _ = tx.send(());
    }) {
        return falha(&e);
    }
    loop {
        match rx.recv_timeout(std::time::Duration::from_millis(500)) {
            Ok(()) => {
                eprintln!("agente: sinal recebido; encerrando com checkpoint...");
                break;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) if servidor.ativo() => {
                if let Some(pedido) = servidor.reinicio_pedido() {
                    // `exec` no lugar: mesmo PID, então systemd e `systemd-run` nem notam.
                    let e = servidor.reexecutar(&pedido);
                    return falha(&format!("não consegui reiniciar para {}: {e}", pedido.para));
                }
            }
            Err(_) => break,
        }
    }
    servidor.encerrar();
    ExitCode::SUCCESS
}

/// `dag mcp`: servidor MCP por stdio (só quadros do protocolo no stdout; logs no stderr).
fn servir_mcp(
    catalogo: Option<&std::path::Path>,
    socket: Option<PathBuf>,
    sem_agente: bool,
) -> ExitCode {
    let caminho = match caminho_catalogo_do_ambiente(catalogo) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("erro: {e}");
            return ExitCode::from(1);
        }
    };
    let socket = socket.unwrap_or_else(caminho_socket_padrao);
    match dag_mcp::servir_stdio_com(&caminho, &socket, OpcoesConexao::novo(sem_agente)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("erro: {e}");
            ExitCode::from(1)
        }
    }
}

/// `dag status --seguir` e `dag acompanhar`.
fn acompanhar(
    catalogo: Option<&std::path::Path>,
    socket: Option<&std::path::Path>,
    json: bool,
) -> ExitCode {
    match caminho_catalogo_do_ambiente(catalogo) {
        Ok(c) => ExitCode::from(seguir::seguir(&c, socket, json)),
        Err(e) => {
            eprintln!("erro: {e}");
            ExitCode::from(1)
        }
    }
}

fn agente_json(info: Option<&dag_agent::InfoServidor>) -> serde_json::Value {
    match info {
        Some(i) => serde_json::json!({
            "servindo": true,
            "pid": i.pid,
            "catalogo": i.catalogo,
            "monitor": i.monitor,
            "versao": i.versao,
            "binario": i.binario,
            "atualizacao_pendente": i.atualizacao_pendente,
            "atualizacao_recusada": i.atualizacao_recusada,
            "politica_atualizacao": i.politica_atualizacao,
            "iniciado_em": i.iniciado_em,
            "aviso_versao": aviso_de_versao(i),
        }),
        None => serde_json::json!({ "servindo": false }),
    }
}

/// Aviso "agente desatualizado" comparando o agente com este programa.
fn aviso_de_versao(i: &dag_agent::InfoServidor) -> Option<String> {
    dag_agent::comparar(i, &dag_agent::IdentidadeBinario::propria()).aviso()
}

fn agente_texto(
    info: Option<&dag_agent::InfoServidor>,
    monitor: Option<&dag_core::SaudeMonitorInfo>,
) -> String {
    match info {
        // A situação do monitor vem da mesma fonte da linha "Monitor:" (a resposta do agente).
        Some(i) => {
            let versao = i
                .binario
                .as_ref()
                .map_or_else(|| i.versao.clone(), dag_agent::IdentidadeBinario::rotulo);
            let mut t = format!(
                "Agente: servindo (pid {}, versão {versao}, monitor {})\n",
                i.pid,
                monitor.map_or_else(
                    || if i.monitor { "habilitado" } else { "desligado" }.to_string(),
                    saida::situacao_monitor
                )
            );
            if let Some(a) = aviso_de_versao(i) {
                t.push_str(&format!("AVISO: {a}\n"));
            }
            t
        }
        None => "Agente: nenhum em execução (este comando rodou numa sessão em processo)\n".into(),
    }
}

/// `dag desktop instalar|remover`: não abre o Catálogo nem fala com o agente.
fn atalho_desktop(d: &Desktop) -> ExitCode {
    use dag_platform_linux::atalho;
    let Some(amb) = atalho::Ambiente::real() else {
        eprintln!("erro: HOME não definido");
        return ExitCode::from(1);
    };
    let resultado = match d {
        Desktop::Instalar => {
            let Some(exec) = atalho::localizar_dag_app() else {
                eprintln!(
                    "erro: `dag-app` não encontrado ao lado de `dag` nem no PATH \
                     (instale com `cargo install --path crates/dag-app --root ~/.local`)"
                );
                return ExitCode::from(1);
            };
            println!("Aplicativo: {}", exec.display());
            atalho::instalar(&amb, &exec).map(|r| ("Instalado", r.escritos, r.dicas))
        }
        Desktop::Remover => atalho::remover(&amb).map(|r| ("Removido", r.removidos, r.dicas)),
    };
    match resultado {
        Ok((verbo, arquivos, dicas)) => {
            for a in &arquivos {
                println!("{verbo}: {}", a.display());
            }
            if arquivos.is_empty() {
                println!("Nada a fazer.");
            }
            for d in dicas {
                println!("dica: {d}");
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("erro: {e}");
            ExitCode::from(1)
        }
    }
}

fn main() -> ExitCode {
    // Consulta barata e só de leitura do agente antes de reexecutar-se neste binário.
    if std::env::args_os()
        .nth(1)
        .is_some_and(|a| a == dag_agent::versao::ARG_ESQUEMA_MAX)
    {
        println!("{}", dag_agent::versao::esquema_max_proprio());
        return ExitCode::SUCCESS;
    }
    let cli = Cli::parse();
    if matches!(cli.comando, Sub::Mcp) {
        return servir_mcp(cli.catalogo.as_deref(), cli.socket, cli.sem_agente);
    }
    if let Sub::Agente {
        sem_monitor,
        sem_retomar_automatico,
        verificar_ao_abrir,
        max_passadas,
        ao_atualizar,
        hash,
    } = cli.comando
    {
        let abertura = dag_agent::PoliticaAbertura {
            retomar_automaticamente: !sem_retomar_automatico,
            verificar: verificar_ao_abrir,
            max_passadas,
            monitor_ativo: false,
        };
        return rodar_agente(
            cli.catalogo.as_deref(),
            cli.socket,
            sem_monitor,
            abertura,
            hash,
            ao_atualizar,
        );
    }
    if let Sub::Desktop(d) = &cli.comando {
        return atalho_desktop(d);
    }
    if let Sub::Modelos(m) = cli.comando {
        return modelos::executar(m, cli.json);
    }
    if let Sub::Hub(h) = cli.comando {
        return hub::executar(h, cli.catalogo.as_deref(), cli.json);
    }
    if let Sub::Biblioteca(biblioteca::Biblioteca::Ouro(biblioteca::Ouro::Avaliar { casos })) =
        cli.comando
    {
        return ouro::comando_avaliar(&casos, cli.json);
    }
    let json = cli.json;
    if matches!(cli.comando, Sub::Acompanhar)
        || matches!(cli.comando, Sub::Status(StatusArg { seguir: true, .. }))
    {
        return acompanhar(cli.catalogo.as_deref(), cli.socket.as_deref(), json);
    }
    let todos = matches!(cli.comando, Sub::Volumes { todos: true });
    let Execucao {
        resposta,
        agente,
        jobs,
        termica,
    } = executar(cli);
    let codigo = codigo_de_saida(&resposta);
    if json {
        let mut valor = match serde_json::to_value(&resposta) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("erro ao serializar resposta: {e}");
                return ExitCode::from(1);
            }
        };
        if let (Some(info), Some(obj)) = (&agente, valor.as_object_mut()) {
            obj.insert("agente".into(), agente_json(info.as_ref()));
        }
        if let (Some(j), Some(obj)) = (&jobs, valor.as_object_mut()) {
            obj.insert(
                "jobs".into(),
                serde_json::to_value(j).unwrap_or(serde_json::Value::Null),
            );
        }
        if let (Some(t), Some(obj)) = (&termica, valor.as_object_mut()) {
            obj.insert(
                "termica".into(),
                serde_json::to_value(t).unwrap_or(serde_json::Value::Null),
            );
        }
        println!("{valor}");
        if let Resposta::Erro { mensagem, .. } = &resposta {
            eprintln!("erro: {mensagem}");
        }
    } else {
        if let Some(info) = &agente {
            let monitor = match &resposta {
                Resposta::Status { monitor, .. } => monitor.as_ref(),
                _ => None,
            };
            print!("{}", agente_texto(info.as_ref(), monitor));
        }
        saida::imprimir(&resposta, todos);
        if let Some(Resposta::AutopausaTermica {
            config,
            cpu_c,
            gpu_c,
            media_cpu_c,
            media_gpu_c,
            pausando,
        }) = &termica
        {
            println!(
                "\n{}",
                saida::termica_status(
                    config,
                    (*cpu_c, *media_cpu_c),
                    (*gpu_c, *media_gpu_c),
                    *pausando
                )
            );
        }
        if let Some(j) = &jobs {
            let catalogo = match &resposta {
                Resposta::Status { catalogo, .. } => Some(dag_core::painel::TotaisCatalogoPainel {
                    arquivos: catalogo.arquivos,
                    com_hash: Some(catalogo.arquivos_com_hash),
                }),
                _ => None,
            };
            print!(
                "\n{}",
                saida::jobs_com_catalogo(j, catalogo, Some(saida::agora_s()))
            );
        }
    }
    ExitCode::from(codigo)
}

#[cfg(test)]
mod testes_servico {
    use super::*;

    fn acao(args: &[&str]) -> AcaoServico {
        let mut v = vec!["dag", "servico"];
        v.extend_from_slice(args);
        let cli = Cli::try_parse_from(v).expect("parse");
        match montar(cli.comando) {
            Some(Comando::Servico { acao }) => acao,
            o => panic!("{o:?}"),
        }
    }

    #[test]
    fn servico_instalar_e_status() {
        assert_eq!(
            acao(&["instalar"]),
            AcaoServico::InstalarEAtivar { boot: false }
        );
        assert_eq!(
            acao(&["instalar", "--iniciar-no-boot"]),
            AcaoServico::InstalarEAtivar { boot: true }
        );
        assert_eq!(acao(&["instalar", "--sem-iniciar"]), AcaoServico::Instalar);
        assert_eq!(acao(&["status"]), AcaoServico::Estado);
        assert_eq!(acao(&["parar"]), AcaoServico::Parar);
        assert_eq!(acao(&["iniciar"]), AcaoServico::Iniciar);
        assert_eq!(acao(&["remover"]), AcaoServico::Remover);
    }
}
