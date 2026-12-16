//! Plugin do Chico Hub dentro do agente: a thread que coleta o retrato do DAG e o entrega ao
//! [`Hub`](dag_hub::Hub) (crate `dag-hub`), que decide cadência, publicação e Alertas.
//!
//! A coleta usa as mesmas consultas que a GUI faz ao Catálogo (`Status`, `BibliotecaListar`,
//! `BibliotecaResumo`, `ListarPedidos`, `ListarJobs`), só leitura, pelo mesmo caminho dos clientes
//! do socket. Só chamadas HTTP de saída: o agente não abre porta nenhuma por causa disto.

use std::sync::Arc;
use std::time::Duration;

use dag_core::{AcaoGuardados, Comando, DadosBiblioteca, DadosGuardados, JobInfo, Resposta};
use dag_hub::{
    EstadoChave, GuardadosVistos, Hub, Instantaneo, ResultadoCiclo, SituacaoChave, hub::Tela,
};

/// O que a thread do Hub precisa do agente.
pub(crate) trait FonteHub: Send + Sync {
    /// Resposta a um comando só de leitura (`None` se o agente não o atende).
    fn consultar(&self, comando: Comando) -> Option<Resposta>;
    /// Executa um comando (de leitura ou escrita) e espera a resposta. Escrita vai à fila do
    /// escritor único: pode esperar atrás de um trabalho longo.
    fn executar(&self, comando: Comando) -> Resposta;
    fn jobs(&self) -> Vec<JobInfo>;
    fn chaves(&self) -> Vec<EstadoChave>;
    fn encerrando(&self) -> bool;
}

/// Retrato do DAG agora. Cada consulta que falha deixa o campo vazio; a Tela diz "ainda não lido".
pub(crate) fn coletar(f: &dyn FonteHub) -> Instantaneo {
    let mut i = Instantaneo {
        jobs: f.jobs(),
        chaves: f.chaves(),
        ..Instantaneo::default()
    };
    if let Some(Resposta::Status {
        execucoes,
        catalogo,
        ..
    }) = f.consultar(Comando::Status { execucao: None })
    {
        i.execucoes = execucoes;
        i.catalogo = Some(catalogo);
    }
    if let Some(Resposta::Biblioteca {
        dados: DadosBiblioteca::Bibliotecas { itens },
    }) = f.consultar(Comando::BibliotecaListar)
    {
        i.bibliotecas = Some(itens);
    }
    if let Some(Resposta::Biblioteca {
        dados: DadosBiblioteca::Resumo { resumo },
    }) = f.consultar(Comando::BibliotecaResumo { desde: None })
    {
        i.resumo_biblioteca = Some(resumo);
    }
    if let Some(Resposta::Pedidos { pedidos }) = f.consultar(Comando::ListarPedidos {
        incluir_encerrados: false,
    }) {
        i.pedidos = pedidos;
    }
    i.guardados = coletar_guardados(f);
    if let Some(g) = &i.guardados {
        i.chaves.push(chave_guardados(g.fila.pausada));
    }
    i
}

/// Os Guardados vistos pelo Hub: `None` com o recurso desligado (sem Pasta dos Guardados).
fn coletar_guardados(f: &dyn FonteHub) -> Option<GuardadosVistos> {
    let guardados = |acao| f.consultar(Comando::Guardados { acao });
    let Some(Resposta::Guardados {
        dados: DadosGuardados::Fila { fila },
    }) = guardados(AcaoGuardados::Fila)
    else {
        return None;
    };
    if !fila.ligado {
        return None;
    }
    let recentes = match guardados(AcaoGuardados::Listar {
        estado: None,
        tag: None,
        limite: Some(60),
    }) {
        Some(Resposta::Guardados {
            dados: DadosGuardados::Lista { itens },
        }) => itens,
        _ => Vec::new(),
    };
    let falantes_sugeridos = match guardados(AcaoGuardados::FalantesSugeridos { limite: Some(20) })
    {
        Some(Resposta::Guardados {
            dados: DadosGuardados::FalantesSugeridos { itens },
        }) => itens,
        _ => Vec::new(),
    };
    Some(GuardadosVistos {
        fila,
        recentes,
        falantes_sugeridos,
    })
}

/// Chave **Guardados** (a Pasta dos Guardados existe): rodando ou Pausada pelo Usuário.
pub(crate) fn chave_guardados(pausada: bool) -> EstadoChave {
    EstadoChave {
        nome: "Guardados".into(),
        situacao: if pausada {
            SituacaoChave::PausadaPeloUsuario
        } else {
            SituacaoChave::Rodando
        },
        motivo: pausada.then(|| "fila dos Guardados congelada".to_string()),
        desde: None,
    }
}

/// Laço da thread: olha o relógio a cada 200 ms (barato) e só coleta quando o Hub manda.
pub(crate) fn rodar(f: &Arc<dyn FonteHub>, hub: &Hub) {
    let mut configurado_avisado = false;
    while !f.encerrando() {
        std::thread::sleep(Duration::from_millis(200));
        let trabalhando = dag_hub::jobs_trabalhando(&f.jobs());
        if !hub.deve_coletar(trabalhando) {
            continue;
        }
        if !configurado_avisado {
            configurado_avisado = true;
            if let Some(c) = hub.config() {
                eprintln!(
                    "agente: publicando no Hub {} (plugin {})",
                    c.url, c.plugin_id
                );
            }
        }
        let inst = coletar(f.as_ref());
        match hub.ciclo(&inst) {
            ResultadoCiclo::Feito {
                erro: Some(e),
                tela,
                ..
            } => {
                let tela = if tela == Tela::Falhou {
                    "Tela"
                } else {
                    "Alertas"
                };
                eprintln!("agente: Hub ({tela}): {e}; nova tentativa com recuo");
            }
            ResultadoCiclo::Feito { .. } | ResultadoCiclo::NaoConfigurado => {}
        }
    }
}

/// Chave **Varredura** vista do controle em memória (as Chaves persistentes do ADR 0009 ainda não
/// existem no Catálogo; quando existirem, esta função passa a lê-las).
pub(crate) fn chave_varredura(pausada: bool) -> EstadoChave {
    EstadoChave {
        nome: "Varredura".into(),
        situacao: if pausada {
            SituacaoChave::PausadaPeloUsuario
        } else {
            SituacaoChave::Rodando
        },
        motivo: pausada.then(|| "varredura em curso pausada".to_string()),
        desde: None,
    }
}
