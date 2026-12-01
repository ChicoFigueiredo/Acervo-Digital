//! Cadência, recuo em falhas, ausência de configuração e ciclo de vida dos Alertas, com o Hub do
//! agente ligado a um Gateway falso (sem rede externa).
#![allow(clippy::unwrap_used)]

mod comum;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use comum::{CofreDeTeste, Falso, RelogioFalso, execucao, job, pedido};
use dag_core::{EstadoExecucao, EstadoJob, TipoJob};
use dag_hub::hub::Tela;
use dag_hub::{
    Alerta, Cadencia, ConfigHub, Credencial, Efeito, EstadoChave, Hub, Instantaneo, ResultadoCiclo,
    Severidade, SituacaoChave, caminho_config, ler_estado, salvar,
};

/// O registro global é por processo: os testes que o usam andam um de cada vez.
static GLOBAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Cenario {
    _dir: tempfile::TempDir,
    catalogo: PathBuf,
    relogio: RelogioFalso,
    falso: Falso,
}

impl Cenario {
    fn novo() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let catalogo = dir.path().join("catalogo.sqlite");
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
        Self {
            _dir: dir,
            catalogo,
            relogio: RelogioFalso::novo(),
            falso,
        }
    }

    fn hub(&self) -> Hub {
        Hub::com(
            &self.catalogo,
            Arc::new(CofreDeTeste(true)),
            self.relogio.relogio(),
            Cadencia {
                ritmo: Duration::ZERO,
                ..Cadencia::default()
            },
        )
    }
}

fn tela_do(r: &ResultadoCiclo) -> Tela {
    match r {
        ResultadoCiclo::Feito { tela, .. } => tela.clone(),
        ResultadoCiclo::NaoConfigurado => panic!("não configurado"),
    }
}

fn erro_do(r: &ResultadoCiclo) -> Option<String> {
    match r {
        ResultadoCiclo::Feito { erro, .. } => erro.clone(),
        ResultadoCiclo::NaoConfigurado => None,
    }
}

fn trabalhando() -> Instantaneo {
    Instantaneo {
        jobs: vec![job(1, TipoJob::FullScan, EstadoJob::Executando)],
        ..Instantaneo::default()
    }
}

fn com_pedido(id: i64) -> Instantaneo {
    Instantaneo {
        pedidos: vec![pedido(id, "pedido_senha", "/mnt/x/a.7z")],
        ..Instantaneo::default()
    }
}

// ---------------------------------------------------------------- sem configuração

#[test]
fn sem_configuracao_nada_e_publicado_e_nada_quebra() {
    let dir = tempfile::tempdir().unwrap();
    let cat = dir.path().join("c.sqlite");
    let falso = Falso::iniciar();
    let hub = Hub::abrir(&cat, Arc::new(CofreDeTeste(true)));
    assert!(!hub.configurado());
    assert!(!hub.deve_coletar(true));
    assert_eq!(hub.ciclo(&trabalhando()), ResultadoCiclo::NaoConfigurado);
    assert_eq!(
        hub.publicar_alerta(Alerta::novo("a", Severidade::Info, "t", "m").unwrap())
            .unwrap(),
        Efeito::SemConfiguracao
    );
    assert_eq!(hub.resolver_alerta("a").unwrap(), Efeito::SemConfiguracao);
    assert!(falso.est().reqs.is_empty());
    assert!(!caminho_config(&cat).exists());
}

#[test]
fn funcoes_globais_sem_hub_registrado_nao_fazem_nada() {
    let _g = GLOBAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    dag_hub::desregistrar();
    let a = Alerta::novo("a", Severidade::Info, "t", "m").unwrap();
    assert_eq!(
        dag_hub::publicar_alerta(a).unwrap(),
        Efeito::SemConfiguracao
    );
    assert_eq!(
        dag_hub::resolver_alerta("a").unwrap(),
        Efeito::SemConfiguracao
    );
}

#[test]
fn cofre_trancado_vira_erro_registrado_e_nao_panico() {
    let c = Cenario::novo();
    let hub = Hub::com(
        &c.catalogo,
        Arc::new(CofreDeTeste(false)),
        c.relogio.relogio(),
        Cadencia {
            ritmo: Duration::ZERO,
            ..Cadencia::default()
        },
    );
    let r = hub.ciclo(&Instantaneo::default());
    assert!(erro_do(&r).unwrap().contains("cofre"));
    assert!(c.falso.est().reqs.is_empty());
    let e = ler_estado(&c.catalogo);
    assert_eq!(e.falhas_seguidas, 1);
    assert!(!format!("{e:?}").contains("s3gr3do"));
}

// ---------------------------------------------------------------- cadência

#[test]
fn cadencia_de_um_minuto_com_trabalho_e_quinze_parado() {
    let c = Cenario::novo();
    let hub = c.hub();
    let ocioso = Instantaneo::default();

    // Primeira vez: coleta já.
    assert!(hub.deve_coletar(false));
    assert!(matches!(tela_do(&hub.ciclo(&ocioso)), Tela::Publicada(_)));
    // Parado: só de 15 em 15 min.
    assert!(!hub.deve_coletar(false));
    c.relogio.avancar(14 * 60);
    assert!(!hub.deve_coletar(false));
    c.relogio.avancar(60);
    assert!(hub.deve_coletar(false));

    // Começou a trabalhar: coleta na hora, mesmo antes dos 15 min.
    let c2 = Cenario::novo();
    let hub2 = c2.hub();
    hub2.ciclo(&ocioso);
    c2.relogio.avancar(5);
    assert!(!hub2.deve_coletar(false));
    assert!(hub2.deve_coletar(true), "idle -> trabalhando coleta já");
    hub2.ciclo(&trabalhando());
    // Trabalhando: de minuto em minuto.
    c2.relogio.avancar(59);
    assert!(!hub2.deve_coletar(true));
    c2.relogio.avancar(1);
    assert!(hub2.deve_coletar(true));
}

#[test]
fn so_publica_se_mudou_ou_passou_o_intervalo() {
    let c = Cenario::novo();
    let hub = c.hub();
    let a = trabalhando();
    let Tela::Publicada(v1) = tela_do(&hub.ciclo(&a)) else {
        panic!()
    };
    assert_eq!(c.falso.telas_publicadas(), 1);

    // Mesmo conteúdo, 1 min depois: nada vai.
    c.relogio.avancar(60);
    assert_eq!(tela_do(&hub.ciclo(&a)), Tela::SemMudanca);
    assert_eq!(c.falso.telas_publicadas(), 1);

    // Conteúdo mudou: vai, com versão maior.
    let mut b = a.clone();
    b.pedidos = vec![pedido(1, "pedido_senha", "/x")];
    c.relogio.avancar(60);
    let Tela::Publicada(v2) = tela_do(&hub.ciclo(&b)) else {
        panic!()
    };
    assert!(v2 > v1);
    assert_eq!(c.falso.telas_publicadas(), 2);

    // Sem mudança por 15 min: sinal de vida, ainda com versão maior.
    c.relogio.avancar(15 * 60);
    let Tela::Publicada(v3) = tela_do(&hub.ciclo(&b)) else {
        panic!()
    };
    assert!(v3 > v2);
    assert_eq!(c.falso.telas_publicadas(), 3);
    // O Gateway guarda a última.
    assert_eq!(c.falso.est().telas["visao-geral"].0, v3);
}

#[test]
fn versao_sempre_cresce_mesmo_depois_de_reiniciar_o_agente() {
    let c = Cenario::novo();
    let Tela::Publicada(v1) = tela_do(&c.hub().ciclo(&trabalhando())) else {
        panic!()
    };
    let Tela::Publicada(v2) = tela_do(&c.hub().ciclo(&Instantaneo::default())) else {
        panic!()
    };
    assert!(v2 > v1);
}

#[test]
fn gateway_com_versao_maior_e_alcancado_sem_falhar() {
    let c = Cenario::novo();
    let hub = c.hub();
    hub.ciclo(&Instantaneo::default());
    // O Gateway passa a ter uma versão muito acima da que o agente usaria.
    let maior = 9_000_000_000_000_000_u64; // abaixo de 2^53, o teto do schema
    {
        let mut e = c.falso.est();
        let (_, conteudo) = e.telas["visao-geral"].clone();
        e.telas.insert("visao-geral".into(), (maior, conteudo));
    }
    c.relogio.avancar(15 * 60);
    let Tela::Publicada(v) = tela_do(&hub.ciclo(&trabalhando())) else {
        panic!()
    };
    assert_eq!(v, maior + 1);
}

// ---------------------------------------------------------------- falhas e recuo

#[test]
fn falha_de_rede_registra_e_recua_com_backoff_exponencial() {
    let c = Cenario::novo();
    let hub = c.hub();
    c.falso.est().derrubar = true;
    let r = hub.ciclo(&trabalhando());
    assert_eq!(tela_do(&r), Tela::Falhou);
    assert!(erro_do(&r).is_some());
    assert_eq!(ler_estado(&c.catalogo).falhas_seguidas, 1);

    // 1ª falha: espera 30 s.
    c.relogio.avancar(29);
    assert!(!hub.deve_coletar(true));
    c.relogio.avancar(1);
    assert!(hub.deve_coletar(true));
    // 2ª falha: 60 s.
    hub.ciclo(&trabalhando());
    c.relogio.avancar(59);
    assert!(!hub.deve_coletar(true));
    c.relogio.avancar(1);
    assert!(hub.deve_coletar(true));
    // 3ª: 120 s.
    hub.ciclo(&trabalhando());
    c.relogio.avancar(119);
    assert!(!hub.deve_coletar(true));
    c.relogio.avancar(1);
    assert!(hub.deve_coletar(true));
    assert_eq!(ler_estado(&c.catalogo).falhas_seguidas, 3);

    // A rede volta: publica, zera o contador e o erro.
    c.falso.est().derrubar = false;
    assert!(matches!(
        tela_do(&hub.ciclo(&trabalhando())),
        Tela::Publicada(_)
    ));
    let e = ler_estado(&c.catalogo);
    assert_eq!(e.falhas_seguidas, 0);
    assert!(e.ultimo_erro.is_none());
    assert!(e.tela_publicada_em.is_some());
}

#[test]
fn recuo_nao_passa_de_quinze_minutos() {
    let c = Cenario::novo();
    let hub = c.hub();
    c.falso.est().derrubar = true;
    for _ in 0..12 {
        hub.ciclo(&trabalhando());
        c.relogio.avancar(15 * 60);
        assert!(hub.deve_coletar(true), "depois de 15 min sempre tenta");
    }
}

#[test]
fn falha_do_gateway_5xx_nao_derruba_e_tentativa_seguinte_funciona() {
    let c = Cenario::novo();
    let hub = c.hub();
    hub.ciclo(&Instantaneo::default());
    c.falso.est().falhar_proximas.push_back(503);
    c.relogio.avancar(15 * 60);
    let r = hub.ciclo(&trabalhando());
    assert_eq!(tela_do(&r), Tela::Falhou);
    c.relogio.avancar(30);
    assert!(hub.deve_coletar(true));
    assert!(matches!(
        tela_do(&hub.ciclo(&trabalhando())),
        Tela::Publicada(_)
    ));
}

// ---------------------------------------------------------------- alertas

fn alertas_abertos(c: &Cenario) -> Vec<String> {
    c.falso
        .est()
        .alertas
        .iter()
        .filter(|a| !a.resolvido)
        .map(|a| a.event_id.clone())
        .collect()
}

#[test]
fn pedido_de_senha_vira_alerta_idempotente_e_resolve_quando_some() {
    let c = Cenario::novo();
    let hub = c.hub();
    hub.ciclo(&com_pedido(7));
    assert_eq!(alertas_abertos(&c), ["dag.pedidos-senha.7"]);
    assert_eq!(c.falso.contar("POST", "/v1/plugins/br.chico.dag/alerts"), 1);
    // O corpo é válido (o Gateway falso valida contra o schema) e não pede ação do usuário no Hub.
    assert_eq!(c.falso.est().alertas[0].corpo["ackRequired"], false);

    // Ciclos seguintes não republicam.
    c.relogio.avancar(15 * 60);
    hub.ciclo(&com_pedido(7));
    assert_eq!(c.falso.contar("POST", "/v1/plugins/br.chico.dag/alerts"), 1);

    // Reinício do agente: o estado gravado evita até a chamada repetida.
    let novo = c.hub();
    c.relogio.avancar(15 * 60);
    novo.ciclo(&com_pedido(7));
    assert_eq!(c.falso.contar("POST", "/v1/plugins/br.chico.dag/alerts"), 1);

    // A causa some: o alerta é resolvido (uma vez) e sai do estado.
    c.relogio.avancar(15 * 60);
    novo.ciclo(&Instantaneo::default());
    assert!(alertas_abertos(&c).is_empty());
    assert_eq!(
        c.falso
            .contar("POST", "/v1/plugins/br.chico.dag/alerts/al_1/resolve"),
        1
    );
    assert!(ler_estado(&c.catalogo).alertas.publicados.is_empty());
    c.relogio.avancar(15 * 60);
    novo.ciclo(&Instantaneo::default());
    assert_eq!(
        c.falso
            .contar("POST", "/v1/plugins/br.chico.dag/alerts/al_1/resolve"),
        1
    );
}

#[test]
fn estado_perdido_nao_duplica_alerta_no_gateway() {
    let c = Cenario::novo();
    c.hub().ciclo(&com_pedido(7));
    std::fs::remove_file(dag_hub::caminho_estado(&c.catalogo)).unwrap();
    let novo = c.hub();
    novo.ciclo(&com_pedido(7));
    // O Gateway deduplica pelo eventId.
    assert_eq!(c.falso.est().alertas.len(), 1);
    assert_eq!(c.falso.contar("POST", "/v1/plugins/br.chico.dag/alerts"), 2);
    // E o novo estado já conhece o alertId.
    let e = ler_estado(&c.catalogo);
    assert_eq!(
        e.alertas.publicados["dag.pedidos-senha.7"]
            .alert_id
            .as_deref(),
        Some("al_1")
    );
}

#[test]
fn falha_de_leitura_nao_alerta_so_pedido_de_senha() {
    let c = Cenario::novo();
    let i = Instantaneo {
        pedidos: vec![pedido(3, "falha_leitura", "/mnt/x/b.zip")],
        ..Instantaneo::default()
    };
    c.hub().ciclo(&i);
    assert!(alertas_abertos(&c).is_empty());
}

#[test]
fn varredura_com_erro_alerta_e_resolve_quando_uma_posterior_passa() {
    let c = Cenario::novo();
    let hub = c.hub();
    let ruim = execucao(
        5,
        EstadoExecucao::Concluida,
        "concluida_com_erros",
        &["/mnt/e2"],
    );
    let falhou = execucao(6, EstadoExecucao::Falhou, "falhou", &["/mnt/e3"]);
    let boa_de_outra_raiz = execucao(7, EstadoExecucao::Concluida, "concluida", &["/mnt/e9"]);
    let mut i = Instantaneo {
        execucoes: vec![ruim.clone(), falhou.clone(), boa_de_outra_raiz.clone()],
        ..Instantaneo::default()
    };
    hub.ciclo(&i);
    let mut ids = alertas_abertos(&c);
    ids.sort();
    assert_eq!(ids, ["dag.varredura.5", "dag.varredura.6"]);
    let corpo = c.falso.est().alertas[0].corpo.clone();
    assert!(corpo["message"].as_str().unwrap().contains("/mnt/e2"));

    // Uma varredura posterior da mesma Raiz sem erro resolve só a dela.
    i.execucoes.push(execucao(
        8,
        EstadoExecucao::Concluida,
        "concluida_com_avisos",
        &["/mnt/e2"],
    ));
    c.relogio.avancar(15 * 60);
    hub.ciclo(&i);
    assert_eq!(alertas_abertos(&c), ["dag.varredura.6"]);
}

#[test]
fn varredura_interrompida_ou_cancelada_nao_alerta() {
    let c = Cenario::novo();
    let i = Instantaneo {
        execucoes: vec![
            execucao(1, EstadoExecucao::Pausada, "interrompida", &["/a"]),
            execucao(2, EstadoExecucao::Cancelada, "cancelada", &["/b"]),
            execucao(
                3,
                EstadoExecucao::Concluida,
                "concluida_com_avisos",
                &["/c"],
            ),
        ],
        ..Instantaneo::default()
    };
    c.hub().ciclo(&i);
    assert!(alertas_abertos(&c).is_empty());
}

#[test]
fn chave_em_autopausa_alerta_e_resolve_ao_religar() {
    let c = Cenario::novo();
    let hub = c.hub();
    let mut i = Instantaneo {
        chaves: vec![
            EstadoChave {
                nome: "IA".into(),
                situacao: SituacaoChave::Autopausa,
                motivo: Some("lenta".into()),
                desde: Some(1000),
            },
            EstadoChave {
                nome: "Varredura".into(),
                situacao: SituacaoChave::PausadaPeloUsuario,
                motivo: None,
                desde: Some(5),
            },
        ],
        ..Instantaneo::default()
    };
    hub.ciclo(&i);
    // Só a Autopausa pede atenção; a pausa do usuário foi decisão dele.
    assert_eq!(alertas_abertos(&c), ["dag.chave.ia.1000"]);
    i.chaves[0].situacao = SituacaoChave::Rodando;
    c.relogio.avancar(15 * 60);
    hub.ciclo(&i);
    assert!(alertas_abertos(&c).is_empty());
    // Nova Autopausa depois é outra ocorrência: outro eventId.
    i.chaves[0].situacao = SituacaoChave::Autopausa;
    i.chaves[0].desde = Some(2000);
    c.relogio.avancar(15 * 60);
    hub.ciclo(&i);
    assert_eq!(alertas_abertos(&c), ["dag.chave.ia.2000"]);
}

#[test]
fn alerta_ja_resolvido_no_gateway_nao_e_republicado_em_laco() {
    let c = Cenario::novo();
    let hub = c.hub();
    hub.ciclo(&com_pedido(7));
    // O usuário resolveu pelo app do Hub, mas o pedido continua aberto no DAG.
    c.falso.est().alertas[0].resolvido = true;
    std::fs::remove_file(dag_hub::caminho_estado(&c.catalogo)).unwrap();
    let novo = c.hub();
    c.relogio.avancar(15 * 60);
    novo.ciclo(&com_pedido(7));
    novo.ciclo(&com_pedido(7));
    let posts = c.falso.contar("POST", "/v1/plugins/br.chico.dag/alerts");
    c.relogio.avancar(15 * 60);
    novo.ciclo(&com_pedido(7));
    assert_eq!(
        c.falso.contar("POST", "/v1/plugins/br.chico.dag/alerts"),
        posts
    );
}

// ---------------------------------------------------------------- API para outros módulos

#[test]
fn outros_modulos_publicam_e_resolvem_alertas_pela_funcao_publica() {
    let _g = GLOBAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let c = Cenario::novo();
    let hub = Arc::new(c.hub());
    dag_hub::registrar(Arc::clone(&hub));
    let a = Alerta::novo(
        "dag.guardados.cookie.exemplo.2026-12-01",
        Severidade::Importante,
        "Cookie vencido",
        "O cookie de exemplo.com venceu; renove para baixar os vídeos.",
    )
    .unwrap();
    assert_eq!(dag_hub::publicar_alerta(a.clone()).unwrap(), Efeito::Feito);
    assert_eq!(
        alertas_abertos(&c),
        ["dag.guardados.cookie.exemplo.2026-12-01"]
    );
    // Repetir é idempotente.
    assert_eq!(dag_hub::publicar_alerta(a).unwrap(), Efeito::Feito);
    assert_eq!(c.falso.est().alertas.len(), 1);

    // O ciclo do agente (retrato sem essa causa) não o resolve: o dono é o outro módulo.
    c.relogio.avancar(15 * 60);
    hub.ciclo(&Instantaneo::default());
    assert_eq!(alertas_abertos(&c).len(), 1);
    // Nem depois de um reinício do agente.
    dag_hub::desregistrar();
    let novo = c.hub();
    c.relogio.avancar(15 * 60);
    novo.ciclo(&Instantaneo::default());
    assert_eq!(alertas_abertos(&c).len(), 1);

    // Resolver explicitamente.
    dag_hub::registrar(Arc::new(c.hub()));
    assert_eq!(
        dag_hub::resolver_alerta("dag.guardados.cookie.exemplo.2026-12-01").unwrap(),
        Efeito::Feito
    );
    assert!(alertas_abertos(&c).is_empty());
    // Chave desconhecida não é erro.
    assert_eq!(
        dag_hub::resolver_alerta("nao.existe").unwrap(),
        Efeito::Feito
    );
    dag_hub::desregistrar();
}

#[test]
fn alerta_externo_com_rede_caida_fica_pendente_e_vai_no_proximo_ciclo() {
    let c = Cenario::novo();
    let hub = c.hub();
    c.falso.est().derrubar = true;
    let a = Alerta::novo("dag.x.1", Severidade::Info, "t", "m").unwrap();
    assert!(matches!(
        hub.publicar_alerta(a).unwrap(),
        Efeito::Pendente(_)
    ));
    c.falso.est().derrubar = false;
    c.relogio.avancar(30);
    assert!(hub.deve_coletar(false));
    hub.ciclo(&Instantaneo::default());
    assert_eq!(alertas_abertos(&c), ["dag.x.1"]);
}

#[test]
fn configuracao_nova_vale_sem_reiniciar() {
    let dir = tempfile::tempdir().unwrap();
    let cat: &Path = &dir.path().join("c.sqlite");
    let falso = Falso::iniciar();
    let rel = RelogioFalso::novo();
    let hub = Hub::com(
        cat,
        Arc::new(CofreDeTeste(true)),
        rel.relogio(),
        Cadencia {
            ritmo: Duration::ZERO,
            ..Cadencia::default()
        },
    );
    assert_eq!(
        hub.ciclo(&Instantaneo::default()),
        ResultadoCiclo::NaoConfigurado
    );
    salvar(
        cat,
        ConfigHub {
            url: falso.url.clone(),
            plugin_id: "br.chico.dag".into(),
            client_id: Falso::CLIENT_ID.into(),
        },
        &Credencial::nova(Falso::SEGREDO),
        &CofreDeTeste(true),
    )
    .unwrap();
    assert!(hub.deve_coletar(false));
    assert!(matches!(
        tela_do(&hub.ciclo(&Instantaneo::default())),
        Tela::Publicada(_)
    ));
}

#[test]
fn muitos_pedidos_de_senha_viram_um_alerta_resumo() {
    let c = Cenario::novo();
    let hub = c.hub();
    let muitos = Instantaneo {
        pedidos: (10..250)
            .map(|id| pedido(id, "pedido_senha", &format!("/mnt/x/{id}.7z")))
            .collect(),
        ..Instantaneo::default()
    };
    hub.ciclo(&muitos);
    assert_eq!(alertas_abertos(&c), ["dag.pedidos-senha.10"]);
    assert_eq!(c.falso.contar("POST", "/v1/plugins/br.chico.dag/alerts"), 1);
    let corpo = c.falso.est().alertas[0].corpo.clone();
    assert_eq!(corpo["title"], "240 pedidos de senha aguardando");

    // Mais pedidos com o mesmo mais antigo: nada de novo no Hub.
    let mut mais = muitos.clone();
    mais.pedidos
        .push(pedido(900, "pedido_senha", "/mnt/x/novo.7z"));
    c.relogio.avancar(15 * 60);
    hub.ciclo(&mais);
    assert_eq!(c.falso.contar("POST", "/v1/plugins/br.chico.dag/alerts"), 1);

    // O mais antigo foi respondido: o resumo antigo resolve e abre outro, um só.
    mais.pedidos.retain(|p| p.id != 10);
    c.relogio.avancar(15 * 60);
    hub.ciclo(&mais);
    assert_eq!(alertas_abertos(&c), ["dag.pedidos-senha.11"]);
}

#[test]
fn publica_e_resolve_no_maximo_dez_alertas_por_ciclo() {
    let c = Cenario::novo();
    let hub = c.hub();
    let raizes: Vec<String> = (0..25).map(|i| format!("/mnt/r{i}")).collect();
    let ruins = Instantaneo {
        execucoes: (0..25)
            .map(|i| {
                execucao(
                    100 + i64::from(i),
                    EstadoExecucao::Falhou,
                    "falhou",
                    &[raizes[i as usize].as_str()],
                )
            })
            .collect(),
        ..Instantaneo::default()
    };
    for esperado in [10, 20, 25] {
        hub.ciclo(&ruins);
        assert_eq!(alertas_abertos(&c).len(), esperado);
        c.relogio.avancar(15 * 60);
    }
    for esperado in [15, 5, 0] {
        hub.ciclo(&Instantaneo::default());
        assert_eq!(alertas_abertos(&c).len(), esperado);
        c.relogio.avancar(15 * 60);
    }
}
