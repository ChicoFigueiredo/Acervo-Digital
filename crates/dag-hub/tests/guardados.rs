//! Os Guardados no Hub contra um Gateway falso em loopback: Caixa de Entrada (long-poll, ack,
//! reentrega), Tags, Ações com Tela efêmera de resultados, as Telas contra o schema do Hub 0.2.0
//! e o alerta de cookie.
#![allow(clippy::unwrap_used)]

mod comum;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use comum::{
    CofreDeTeste, Falso, RelogioFalso, SCHEMA_TELA, conferir_destaques, conferir_link,
    erros_do_schema, validador, validador_def_completo,
};
use dag_core::{
    AchadoBusca, AlertaGuardados, CausaFalha, EstadoGuardado, EstadoTranscricao, FilaGuardados,
    GuardadoResumo, OrigemAchado,
};
use dag_guardados::FonteDeEnvios;
use dag_hub::alertas_guardados::{alerta_de_cookie, chave_cookie};
use dag_hub::tela_guardados::{
    ACAO_BUSCAR, ACAO_TAG_ACEITAR, ACAO_TAG_RECUSAR, TELA_GUARDADOS, tela_busca,
};
use dag_hub::{
    Cadencia, ClienteHub, ConfigHub, Credencial, FonteGateway, GuardadosVistos, Hub, Instantaneo,
    ResultadoCiclo, salvar,
};
use serde_json::{Value, json};

const CURTO: Duration = Duration::from_millis(50);

fn cliente(falso: &Falso) -> ClienteHub {
    ClienteHub::novo(
        &ConfigHub {
            url: falso.url.clone(),
            plugin_id: "br.chico.dag".into(),
            client_id: Falso::CLIENT_ID.into(),
        },
        Credencial::nova(Falso::SEGREDO),
    )
    .unwrap()
}

// ------------------------------------------------------------------------ Caixa de Entrada

#[test]
fn envio_chega_com_todos_os_campos_e_so_o_ack_o_confirma() {
    let falso = Falso::iniciar();
    falso.enviar(
        "share-aaaaaaaaaaaa",
        "https://youtu.be/gv?si=x",
        &["f1", "Gilles"],
        Some(("ver a volta de 1979", "voice_device")),
    );
    let c = cliente(&falso);
    let e = c.proximo_envio(CURTO).unwrap().expect("há um envio");
    assert_eq!(e.share_id, "share-aaaaaaaaaaaa");
    assert_eq!(e.url, "https://youtu.be/gv?si=x");
    assert_eq!(e.tags, ["f1", "Gilles"]);
    assert_eq!(e.nota.as_deref(), Some("ver a volta de 1979"));
    assert_eq!(e.origem_nota.as_deref(), Some("voice_device"));
    assert_eq!(e.entregas, 1);
    let guardado = e.como_envio();
    assert_eq!(guardado.texto, "ver a volta de 1979");
    assert_eq!(guardado.origem_texto.as_deref(), Some("voice_device"));
    assert_eq!(
        guardado.compartilhado_em,
        dag_hub::unix_de_iso("2026-12-01T09:59:30Z")
    );
    // Entregue, mas não confirmado: continua `delivered` até o ack.
    assert_eq!(
        falso.estado_do_envio("share-aaaaaaaaaaaa").unwrap().0,
        "delivered"
    );
    assert!(c.proximo_envio(CURTO).unwrap().is_none(), "fila vazia: 204");
    c.confirmar_envio("share-aaaaaaaaaaaa").unwrap();
    assert_eq!(
        falso.estado_do_envio("share-aaaaaaaaaaaa").unwrap().0,
        "confirmed"
    );
    // O ack é idempotente.
    c.confirmar_envio("share-aaaaaaaaaaaa").unwrap();
}

#[test]
fn envio_sem_nota_e_rejeicao_com_mensagem() {
    let falso = Falso::iniciar();
    falso.enviar("share-bbbbbbbbbbbb", "https://exemplo.com/x", &[], None);
    let c = cliente(&falso);
    let e = c.proximo_envio(CURTO).unwrap().unwrap();
    assert!(e.nota.is_none() && e.origem_nota.is_none() && e.tags.is_empty());
    c.rejeitar_envio(&e.share_id, "link inválido (só http e https)\ncom quebra")
        .unwrap();
    let (estado, _, msg) = falso.estado_do_envio("share-bbbbbbbbbbbb").unwrap();
    assert_eq!(estado, "rejected");
    assert_eq!(
        msg.as_deref(),
        Some("link inválido (só http e https) com quebra")
    );
    // shareId fora do contrato nem sai do agente.
    assert!(c.confirmar_envio("curto").is_err());
    assert!(c.confirmar_envio("../../etc/passwd-0000000").is_err());
}

#[test]
fn reentrega_traz_o_mesmo_envio_com_contagem_maior() {
    let falso = Falso::iniciar();
    falso.est().reentregar = true;
    falso.enviar("share-cccccccccccc", "https://youtu.be/a", &[], None);
    let c = cliente(&falso);
    assert_eq!(c.proximo_envio(CURTO).unwrap().unwrap().entregas, 1);
    // Sem ack, o lease vence e o Gateway entrega de novo.
    let outra = c.proximo_envio(CURTO).unwrap().unwrap();
    assert_eq!(
        (outra.share_id.as_str(), outra.entregas),
        ("share-cccccccccccc", 2)
    );
}

#[test]
fn fonte_gateway_e_uma_fonte_de_envios_com_confirmar_e_rejeitar() {
    let falso = Falso::iniciar();
    falso.enviar(
        "share-dddddddddd01",
        "https://youtu.be/1",
        &["a"],
        Some(("um", "typed")),
    );
    falso.enviar("share-dddddddddd02", "https://youtu.be/2", &["b"], None);
    falso.enviar("share-dddddddddd03", "isto-nao-e-link", &[], None);
    let dir = tempfile::tempdir().unwrap();
    let catalogo = dir.path().join("catalogo.sqlite");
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
    let hub = Arc::new(Hub::abrir(&catalogo, Arc::new(CofreDeTeste(true))));
    let mut fonte = FonteGateway::nova(hub, CURTO);
    let lote = fonte.proximos(2).unwrap();
    assert_eq!(
        lote.len(),
        2,
        "respeita o máximo e recolhe os que já esperam"
    );
    assert_eq!(lote[0].id, "share-dddddddddd01");
    assert_eq!(lote[0].origem_texto.as_deref(), Some("typed"));
    assert_eq!(lote[0].tags, ["a"]);
    fonte
        .confirmar(&[lote[0].id.clone(), lote[1].id.clone()])
        .unwrap();
    let resto = fonte.proximos(10).unwrap();
    assert_eq!(resto.len(), 1);
    fonte.rejeitar(&resto[0].id, "link inválido").unwrap();
    assert_eq!(
        falso.estado_do_envio("share-dddddddddd01").unwrap().0,
        "confirmed"
    );
    assert_eq!(
        falso.estado_do_envio("share-dddddddddd02").unwrap().0,
        "confirmed"
    );
    let (estado, _, msg) = falso.estado_do_envio("share-dddddddddd03").unwrap();
    assert_eq!(
        (estado.as_str(), msg.as_deref()),
        ("rejected", Some("link inválido"))
    );
    // Sem configuração do Hub a fonte avisa em vez de quebrar.
    let sem = Arc::new(Hub::abrir(
        &dir.path().join("outro.sqlite"),
        Arc::new(CofreDeTeste(true)),
    ));
    assert!(FonteGateway::nova(sem, CURTO).proximos(1).is_err());
}

// ----------------------------------------------------------------------------------- Tags

#[test]
fn tags_publicadas_so_com_o_que_o_contrato_aceita() {
    let falso = Falso::iniciar();
    let c = cliente(&falso);
    let longa = "x".repeat(41);
    let tags: Vec<String> = [
        "f1",
        "F1",
        "gilles villeneuve",
        "a,b",
        "a;b",
        "<b>",
        " borda",
        &longa,
        "",
        "ação",
    ]
    .iter()
    .map(ToString::to_string)
    .collect();
    c.publicar_tags(&tags).unwrap();
    assert_eq!(
        falso.est().tags.clone().unwrap(),
        ["f1", "gilles villeneuve", "ação"],
        "repetida (sem diferenciar maiúsculas), com `,;<>`, com borda, vazia e longa ficam de fora"
    );
    // Lista vazia é válida (apaga as Tags).
    c.publicar_tags(&[]).unwrap();
    assert_eq!(falso.est().tags.clone().unwrap().len(), 0);
}

// ----------------------------------------------------------------------------------- Ações

fn achado(
    id: i64,
    titulo: &str,
    url: &str,
    origem: OrigemAchado,
    instante: Option<f64>,
    trecho: &str,
) -> AchadoBusca {
    AchadoBusca {
        guardado_id: id,
        titulo: Some(titulo.into()),
        url: url.into(),
        origem,
        trecho: trecho.into(),
        instante_s: instante,
    }
}

#[test]
fn busca_responde_com_tela_efemera_valida_no_schema() {
    let falso = Falso::iniciar();
    falso.acao("ac_1", ACAO_BUSCAR, json!({"query": "Gilles Villeneuve"}));
    let c = cliente(&falso);
    let a = c.proxima_acao(CURTO).unwrap().expect("há uma ação");
    assert_eq!((a.id.as_str(), a.acao.as_str()), ("ac_1", ACAO_BUSCAR));
    assert_eq!(a.texto("query"), Some("Gilles Villeneuve"));
    assert!(c.proxima_acao(CURTO).unwrap().is_none());

    let achados = vec![
        achado(
            1,
            "Ferrari 312T4",
            "https://youtube.com/watch?v=abc",
            OrigemAchado::Transcricao,
            Some(222.7),
            "…a volta do [Gilles] [Villeneuve] em Zandvoort…",
        ),
        achado(
            2,
            "Reel 😀 ação",
            "https://www.instagram.com/reel/x/",
            OrigemAchado::Transcricao,
            Some(61.0),
            "😀 o [Gilles] fez ação",
        ),
        achado(
            3,
            "Sem link seguro",
            "http://inseguro.example/x",
            OrigemAchado::Texto,
            None,
            "nota sobre [Gilles]",
        ),
    ];
    let tela = tela_busca("Gilles Villeneuve", &achados);
    c.responder_acao("ac_1", true, Some("3 resultados."), Some(&tela))
        .unwrap();
    let (id, corpo) = falso.est().resultados[0].clone();
    assert_eq!(id, "ac_1");
    assert_eq!(corpo["ok"], true);
    let itens = corpo["screen"]["components"][0]["items"]
        .as_array()
        .unwrap();
    assert_eq!(itens.len(), 3);
    // Título do Guardado, trecho, faixas, instante e link.
    assert_eq!(itens[0]["title"], "Ferrari 312T4");
    assert_eq!(itens[0]["subtitle"], "Transcrição · 03:42");
    assert_eq!(
        itens[0]["link"]["url"],
        "https://youtube.com/watch?v=abc&t=222s"
    );
    let texto = itens[0]["snippet"]["text"].as_str().unwrap();
    assert_eq!(texto, "…a volta do Gilles Villeneuve em Zandvoort…");
    let hl = &itens[0]["snippet"]["highlights"];
    conferir_destaques(texto, hl);
    let u: Vec<u16> = texto.encode_utf16().collect();
    let h0 = &hl[0];
    let (ini, len) = (
        h0["start"].as_u64().unwrap() as usize,
        h0["length"].as_u64().unwrap() as usize,
    );
    assert_eq!(String::from_utf16_lossy(&u[ini..ini + len]), "Gilles");
    // Emoji (2 unidades UTF-16) antes do destaque: as faixas contam UTF-16, não caracteres.
    let t2 = itens[1]["snippet"]["text"].as_str().unwrap();
    let u2: Vec<u16> = t2.encode_utf16().collect();
    let h = &itens[1]["snippet"]["highlights"][0];
    let (i2, l2) = (
        h["start"].as_u64().unwrap() as usize,
        h["length"].as_u64().unwrap() as usize,
    );
    assert_eq!(String::from_utf16_lossy(&u2[i2..i2 + l2]), "Gilles");
    conferir_destaques(t2, &itens[1]["snippet"]["highlights"]);
    assert_eq!(itens[1]["link"]["url"], "https://www.instagram.com/reel/x/");
    // Link http não vira link.
    assert!(itens[2].get("link").is_none());
    assert_eq!(itens[2]["subtitle"], "Sua nota");
    for it in itens {
        if let Some(l) = it.get("link") {
            conferir_link(l["url"].as_str().unwrap());
        }
    }
}

#[test]
fn busca_sem_achados_e_tela_efemera_so_com_ok() {
    let falso = Falso::iniciar();
    let c = cliente(&falso);
    let tela = tela_busca("nada \"aqui\"", &[]);
    assert!(
        erros_do_schema(&validador_def_completo(SCHEMA_TELA, "resultScreen"), &tela).is_empty()
    );
    c.responder_acao("ac_2", true, Some("Nada encontrado."), Some(&tela))
        .unwrap();
    // `screen` com ok: false é erro do cliente, antes de ir ao Gateway.
    assert!(
        c.responder_acao("ac_3", false, Some("x"), Some(&tela))
            .is_err()
    );
    c.responder_acao("ac_3", false, Some("Ação desconhecida"), None)
        .unwrap();
    assert_eq!(falso.est().resultados.len(), 2);
    // Tela efêmera grande demais não sai.
    let enorme = json!({"schemaVersion": 1, "title": "t", "components": [
        {"type": "text", "text": "x".repeat(70_000)}]});
    assert!(c.responder_acao("ac_4", true, None, Some(&enorme)).is_err());
}

// ----------------------------------------------------------------------- Telas e o Hub

fn resumo(
    id: i64,
    estado: EstadoGuardado,
    transc: EstadoTranscricao,
    sug: &[&str],
) -> GuardadoResumo {
    GuardadoResumo {
        id,
        url: format!("https://youtu.be/v{id}"),
        plataforma: "youtube".into(),
        titulo: (id % 2 == 0).then(|| format!("Vídeo {id} 😀")),
        estado,
        transcricao: transc,
        tags: vec!["f1".into()],
        tags_sugeridas: sug.iter().map(ToString::to_string).collect(),
        recebido_em: 1_796_000_000 + id,
    }
}

fn vistos() -> GuardadosVistos {
    GuardadosVistos {
        fila: FilaGuardados {
            ligado: true,
            pausada: false,
            total: 5,
            pendentes: 1,
            baixando: 1,
            com_midia: 2,
            sem_midia: 1,
            transcricao_pendente: 1,
            com_tags_sugeridas: 1,
            prontos_agora: 2,
            proxima_em: None,
            ..FilaGuardados::default()
        },
        recentes: vec![
            resumo(
                5,
                EstadoGuardado::Pendente,
                EstadoTranscricao::SemMidia,
                &[],
            ),
            resumo(
                4,
                EstadoGuardado::Baixando,
                EstadoTranscricao::SemMidia,
                &[],
            ),
            resumo(
                3,
                EstadoGuardado::ComMidia,
                EstadoTranscricao::Pendente,
                &[],
            ),
            resumo(
                2,
                EstadoGuardado::ComMidia,
                EstadoTranscricao::Pronta,
                &["rally", "história da f1"],
            ),
            resumo(
                1,
                EstadoGuardado::SemMidia,
                EstadoTranscricao::SemMidia,
                &[],
            ),
        ],
        falantes_sugeridos: vec![dag_core::FalanteSugeridoPendente {
            guardado_id: 2,
            titulo: Some("Corrida histórica".into()),
            rotulo: "Falante 2".into(),
            nome: "Fulano".into(),
            similaridade: 0.82,
        }],
    }
}

#[test]
fn tela_guardados_obedece_ao_schema_e_mostra_estado_busca_e_sugestoes() {
    let t = dag_hub::tela_guardados::montar(&vistos());
    let t = dag_hub::tela::finalizar(t, 1_796_000_000_000, 1_796_000_000);
    let v = validador(SCHEMA_TELA);
    let erros = erros_do_schema(&v, &t);
    assert!(erros.is_empty(), "{erros:#?}");
    assert_eq!(t["screenId"], TELA_GUARDADOS);
    let texto = t.to_string();
    for esperado in [
        "Baixando",
        "Transcrevendo",
        "Pronto",
        "Sem mídia",
        "Na fila",
        "Últimos Guardados",
    ] {
        assert!(texto.contains(esperado), "falta {esperado}");
    }
    // Falantes Sugeridos com aceitar e recusar, ligados aos Guardados certos.
    assert!(texto.contains("Falante 2 pode ser Fulano (82%)"));
    let acoes: Vec<&serde_json::Value> = t["components"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|c| c["id"] == "falantes-sugeridos")
        .flat_map(|c| c["children"].as_array().unwrap())
        .filter(|c| c["type"] == "action")
        .collect();
    assert_eq!(acoes.len(), 2);
    assert!(
        acoes
            .iter()
            .any(|a| a["actionId"] == dag_hub::ACAO_FALANTE_ACEITAR
                && a["params"]["guardado"] == 2
                && a["params"]["falante"] == "Falante 2")
    );
    assert!(
        acoes
            .iter()
            .any(|a| a["actionId"] == dag_hub::ACAO_FALANTE_RECUSAR)
    );
    // Campo de busca com ditado e a Ação certa.
    let busca = &t["components"][0];
    assert_eq!(busca["type"], "search");
    assert_eq!(busca["actionId"], ACAO_BUSCAR);
    assert_eq!(busca["dictation"], true);
    // Botões das Tags Sugeridas: aceitar e recusar, com `params` escalares.
    let acoes: Vec<Value> = t["components"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|c| c["children"].as_array().cloned().unwrap_or_default())
        .filter(|c| c["type"] == "action")
        .collect();
    assert!(
        acoes
            .iter()
            .any(|a| a["actionId"] == ACAO_TAG_ACEITAR && a["params"]["tag"] == "rally")
    );
    assert!(
        acoes
            .iter()
            .any(|a| a["actionId"] == ACAO_TAG_RECUSAR && a["params"]["tag"] == "história da f1")
    );
    assert!(
        acoes
            .iter()
            .any(|a| a["actionId"] == ACAO_TAG_ACEITAR && a["params"].get("tag").is_none()),
        "aceitar todas"
    );
    // Ids únicos na Tela inteira.
    let mut ids = std::collections::HashSet::new();
    fn percorrer(v: &Value, ids: &mut std::collections::HashSet<String>) {
        if let Some(id) = v.get("id").and_then(Value::as_str) {
            assert!(ids.insert(id.to_string()), "id repetido: {id}");
        }
        for k in ["children", "items", "components"] {
            for f in v.get(k).and_then(Value::as_array).into_iter().flatten() {
                percorrer(f, ids);
            }
        }
    }
    percorrer(&t, &mut ids);
}

#[test]
fn tela_guardados_vazia_e_pausada_tambem_vale() {
    let g = GuardadosVistos {
        fila: FilaGuardados {
            ligado: true,
            pausada: true,
            ..FilaGuardados::default()
        },
        recentes: vec![],
        ..GuardadosVistos::default()
    };
    let t = dag_hub::tela::finalizar(dag_hub::tela_guardados::montar(&g), 1, 1_796_000_000);
    assert!(erros_do_schema(&validador(SCHEMA_TELA), &t).is_empty());
    assert!(t.to_string().contains("pausada"));
}

#[test]
fn visao_geral_ganha_a_secao_guardados_e_continua_valida() {
    let inst = Instantaneo {
        guardados: Some(vistos()),
        ..Instantaneo::default()
    };
    let t = dag_hub::tela::finalizar(dag_hub::montar_tela(&inst), 1, 1_796_000_000);
    assert!(erros_do_schema(&validador(SCHEMA_TELA), &t).is_empty());
    let texto = t.to_string();
    assert!(
        texto.contains("Com Tags Sugeridas a decidir") && texto.contains("Tela \\\"Guardados\\\"")
    );
    let sem = dag_hub::montar_tela(&Instantaneo::default()).to_string();
    assert!(!sem.contains("Com Tags Sugeridas"));
}

#[test]
fn hub_publica_as_duas_telas_cada_uma_com_a_sua_versao() {
    let falso = Falso::iniciar();
    let dir = tempfile::tempdir().unwrap();
    let catalogo: PathBuf = dir.path().join("catalogo.sqlite");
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
    let relogio = RelogioFalso::novo();
    let hub = Hub::com(
        &catalogo,
        Arc::new(CofreDeTeste(true)),
        relogio.relogio(),
        Cadencia {
            ritmo: Duration::ZERO,
            ..Cadencia::default()
        },
    );
    let inst = Instantaneo {
        guardados: Some(vistos()),
        ..Instantaneo::default()
    };
    let r = hub.ciclo(&inst);
    assert!(
        matches!(&r, ResultadoCiclo::Feito { erro: None, .. }),
        "{r:?}"
    );
    {
        let e = falso.est();
        assert!(e.telas.contains_key("visao-geral") && e.telas.contains_key("guardados"));
    }
    // Nada mudou: nenhuma das duas é republicada.
    let antes = falso.telas_publicadas();
    hub.ciclo(&inst);
    assert_eq!(falso.telas_publicadas(), antes);
    // Mudou só a dos Guardados.
    let mut inst2 = inst.clone();
    inst2.guardados.as_mut().unwrap().fila.total = 6;
    hub.ciclo(&inst2);
    assert_eq!(
        falso.telas_publicadas(),
        antes + 2,
        "a visão geral também mostra o total"
    );
    // Sem Guardados a Tela dos Guardados não é publicada.
    let falso2 = Falso::iniciar();
    let dir2 = tempfile::tempdir().unwrap();
    let cat2 = dir2.path().join("c.sqlite");
    salvar(
        &cat2,
        ConfigHub {
            url: falso2.url.clone(),
            plugin_id: "br.chico.dag".into(),
            client_id: Falso::CLIENT_ID.into(),
        },
        &Credencial::nova(Falso::SEGREDO),
        &CofreDeTeste(true),
    )
    .unwrap();
    let hub2 = Hub::com(
        &cat2,
        Arc::new(CofreDeTeste(true)),
        relogio.relogio(),
        Cadencia {
            ritmo: Duration::ZERO,
            ..Cadencia::default()
        },
    );
    hub2.ciclo(&Instantaneo::default());
    assert!(!falso2.est().telas.contains_key("guardados"));
}

// ----------------------------------------------------------------------- alerta de cookie

#[test]
fn alerta_de_cookie_abre_e_resolve_por_event_id_estavel() {
    let falso = Falso::iniciar();
    let dir = tempfile::tempdir().unwrap();
    let catalogo = dir.path().join("catalogo.sqlite");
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
    let hub = Hub::abrir(&catalogo, Arc::new(CofreDeTeste(true)));
    let reg = AlertaGuardados {
        id: 3,
        plataforma: "instagram".into(),
        causa: CausaFalha::Login,
        mensagem: "Cookies de instagram ausentes, inválidos ou vencidos: renove-os".into(),
        guardado_id: Some(1),
        criado_em: 1_796_000_000,
    };
    let a = alerta_de_cookie(&reg).unwrap().unwrap();
    assert_eq!(a.chave, "dag.guardados.cookie.instagram.3");
    assert_eq!(
        hub.publicar_alerta(a.clone()).unwrap(),
        dag_hub::Efeito::Feito
    );
    // De novo (o agente publica a cada passada): deduplicado, um só alerta no Gateway.
    hub.publicar_alerta(a).unwrap();
    {
        let e = falso.est();
        assert_eq!(e.alertas.len(), 1);
        assert_eq!(e.alertas[0].event_id, chave_cookie(&reg));
        assert_eq!(e.alertas[0].corpo["severity"], "important");
        assert!(!e.alertas[0].resolvido);
    }
    assert_eq!(
        hub.alertas_externos_publicados("dag.guardados.cookie."),
        ["dag.guardados.cookie.instagram.3"]
    );
    hub.resolver_alerta("dag.guardados.cookie.instagram.3")
        .unwrap();
    assert!(falso.est().alertas[0].resolvido);
    assert!(
        hub.alertas_externos_publicados("dag.guardados.cookie.")
            .is_empty()
    );
}
