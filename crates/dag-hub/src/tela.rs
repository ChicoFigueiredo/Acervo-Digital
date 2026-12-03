//! Monta a Tela `visao-geral` (Componentes do kit declarativo do Hub) a partir do [`Instantaneo`].
//!
//! Só usa Componentes que o `screen.schema.json` permite: `section`, `metric`, `list`, `text`.
//! A Tela é sempre inteira; `version` e `generatedAt` entram na publicação, não aqui, para que
//! "mudou?" compare só o conteúdo.

use dag_core::formato::inteiro_pt_br;
use dag_core::{EstadoExecucao, PapelRegistro, StatusExecucao};
use serde_json::{Value, json};

use crate::instantaneo::{EstadoChave, Instantaneo, SituacaoChave, trabalho_ativo};
use crate::util::{iso_utc, truncar};

/// `screenId` da Tela inicial (`homeScreen` do manifesto).
pub const TELA_VISAO_GERAL: &str = "visao-geral";

const MAX_ITENS_LISTA: usize = 20;

/// Conteúdo da Tela, sem `version` nem `generatedAt`.
#[must_use]
pub fn montar(inst: &Instantaneo) -> Value {
    // Ordem pedida pelo Chico: o progresso no topo, como no dag-app; a Fila de Serviço por último.
    let mut componentes = Vec::new();
    if let Some(s) = secao_progresso(inst) {
        componentes.push(s);
    }
    // Busca do Acervo (ADR 0014): logo depois do progresso.
    componentes.push(crate::tela_acervo::campo_busca());
    componentes.extend([
        secao_biblioteca(inst),
        secao_catalogo(inst),
        secao_varredura(inst),
        secao_chaves(&inst.chaves),
    ]);
    if let Some(g) = &inst.guardados {
        componentes.push(crate::tela_guardados::secao_visao_geral(g));
    }
    if let Some(s) = secao_trabalhos(inst) {
        componentes.push(s);
    }
    componentes.push(secao_pedidos(inst));
    json!({
        "schemaVersion": 1,
        "screenId": TELA_VISAO_GERAL,
        "title": "DAG: visão geral",
        "components": componentes,
    })
}

/// Acrescenta `version` e `generatedAt` ao conteúdo.
#[must_use]
pub fn finalizar(mut conteudo: Value, versao: u64, gerado_em_unix: i64) -> Value {
    if let Some(o) = conteudo.as_object_mut() {
        o.insert("version".into(), json!(versao));
        o.insert("generatedAt".into(), json!(iso_utc(gerado_em_unix)));
    }
    conteudo
}

fn texto(id: &str, t: &str, estilo: &str) -> Value {
    json!({"type": "text", "id": id, "text": truncar(t, 2000), "style": estilo})
}

fn metrica_inteira(id: &str, rotulo: &str, valor: u64, banda: Option<&str>) -> Value {
    let mut m = json!({"type": "metric", "id": id, "label": rotulo, "value": valor});
    if let Some(b) = banda {
        m["band"] = json!(b);
    }
    m
}

fn banda_se_positivo(n: u64, banda: &'static str) -> Option<&'static str> {
    (n > 0).then_some(banda)
}

/// Bytes na maior unidade binária que mantém o número legível.
fn bytes_legiveis(b: u64) -> (f64, &'static str) {
    const UN: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UN.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    ((v * 100.0).round() / 100.0, UN[i])
}

fn metrica_bytes(id: &str, rotulo: &str, bytes: u64, legenda: Option<&str>) -> Value {
    let (v, un) = bytes_legiveis(bytes);
    let mut m = json!({"type": "metric", "id": id, "label": rotulo, "value": v, "unit": un});
    if let Some(l) = legenda {
        m["caption"] = json!(truncar(l, 200));
    }
    m
}

fn n(x: i64) -> u64 {
    u64::try_from(x).unwrap_or(0)
}

fn secao_biblioteca(inst: &Instantaneo) -> Value {
    let mut f: Vec<Value> = Vec::new();
    match &inst.bibliotecas {
        Some(lista) if !lista.is_empty() => {
            let soma = |papel: PapelRegistro| -> Option<u64> {
                let mut it = lista.iter().filter(|b| b.papel == papel).peekable();
                it.peek()?;
                Some(it.map(|b| n(b.livros)).sum())
            };
            if let Some(h) = soma(PapelRegistro::Homologada) {
                f.push(metrica_inteira(
                    "livros-homologada",
                    "Livros na Homologada",
                    h,
                    None,
                ));
            }
            if let Some(c) = soma(PapelRegistro::AClassificar) {
                f.push(metrica_inteira(
                    "livros-a-classificar",
                    "A Classificar",
                    c,
                    None,
                ));
            }
        }
        Some(_) => f.push(texto(
            "sem-biblioteca",
            "Nenhuma biblioteca registrada.",
            "caption",
        )),
        None => f.push(texto(
            "biblioteca-indisponivel",
            "Bibliotecas ainda não lidas.",
            "caption",
        )),
    }
    if let Some(a) = inst.aguardando_ia {
        f.push(metrica_inteira(
            "aguardando-ia",
            "Aguardando IA",
            a,
            banda_se_positivo(a, "attention"),
        ));
    }
    if let Some(r) = &inst.resumo_biblioteca {
        f.push(metrica_inteira(
            "fila-pendentes",
            "Pendentes na fila",
            n(r.fila.pendentes),
            None,
        ));
        f.push(metrica_inteira(
            "fila-em-andamento",
            "Em andamento na fila",
            n(r.fila.em_andamento),
            None,
        ));
        f.push(metrica_inteira(
            "fila-falhas",
            "Falhas na fila",
            n(r.fila.falhos),
            banda_se_positivo(n(r.fila.falhos), "attention"),
        ));
        f.push(metrica_inteira(
            "revisoes-pendentes",
            "Revisões pendentes",
            n(r.revisoes_pendentes),
            banda_se_positivo(n(r.revisoes_pendentes), "attention"),
        ));
        f.push(metrica_inteira(
            "duplicidades-abertas",
            "Candidatos a duplicidade",
            n(r.candidatos_duplicidade_abertos),
            None,
        ));
        f.push(metrica_bytes(
            "espaco-recuperavel",
            "Espaço recuperável com segurança",
            r.bytes_recuperaveis_exatos,
            Some("Estimativa em cópias exatas de livros que já estão na Homologada."),
        ));
        f.push(metrica_inteira(
            "alertas-nao-vistos",
            "Alertas da Biblioteca não vistos",
            n(r.alertas_nao_vistos),
            banda_se_positivo(n(r.alertas_nao_vistos), "attention"),
        ));
    }
    json!({"type": "section", "id": "biblioteca", "title": "Biblioteca", "children": f})
}

fn secao_catalogo(inst: &Instantaneo) -> Value {
    let mut f: Vec<Value> = Vec::new();
    if let Some(c) = &inst.catalogo {
        f.push(metrica_inteira(
            "arquivos",
            "Arquivos catalogados",
            c.arquivos,
            None,
        ));
        f.push(metrica_inteira(
            "arquivos-com-hash",
            "Com Hash Completo",
            c.arquivos_com_hash,
            None,
        ));
        f.push(metrica_bytes(
            "dados",
            "Tamanho lógico",
            c.bytes_logicos,
            None,
        ));
    } else {
        f.push(texto(
            "catalogo-indisponivel",
            "Catálogo ainda não lido.",
            "caption",
        ));
    }
    json!({"type": "section", "id": "catalogo", "title": "Catálogo", "children": f})
}

/// Rótulo em português do estado gravado da execução.
fn rotulo_desfecho(detalhe: &str) -> String {
    match detalhe {
        "em_andamento" => "em andamento".into(),
        "concluida" => "concluída".into(),
        "concluida_com_avisos" => "concluída com avisos".into(),
        "concluida_com_erros" => "concluída com erros".into(),
        "interrompida" => "interrompida".into(),
        "cancelada" => "cancelada".into(),
        "pausada" => "pausada".into(),
        "falhou" => "falhou".into(),
        outro => outro.replace('_', " "),
    }
}

fn status_da_execucao(e: &StatusExecucao) -> &'static str {
    if e.estado == EstadoExecucao::Falhou || e.estado_detalhe == "concluida_com_erros" {
        "critical"
    } else if matches!(
        e.estado,
        EstadoExecucao::EmAndamento | EstadoExecucao::Pausada | EstadoExecucao::Pendente
    ) || e.retomando
    {
        "attention"
    } else if e.estado == EstadoExecucao::Concluida {
        "ok"
    } else {
        "neutral"
    }
}

/// Barra de progresso (0 a 100 %), sempre na banda "ok": quem avança não está em alerta.
fn barra(id: &str, rotulo: &str, feitos: u64, total: u64, legenda: &str) -> Value {
    #[allow(clippy::cast_precision_loss)]
    let pct = (feitos.min(total) as f64 / total as f64 * 1000.0).round() / 10.0;
    json!({
        "type": "metric", "id": id, "label": rotulo,
        "value": pct, "unit": "%", "max": 100, "band": "ok",
        "caption": truncar(legenda, 200),
    })
}

/// O topo da Tela: o progresso da curadoria do acervo e o do hash da última varredura.
fn secao_progresso(inst: &Instantaneo) -> Option<Value> {
    let mut f: Vec<Value> = Vec::new();
    if let Some(r) = &inst.resumo_biblioteca {
        let c = &r.fila;
        let total = n(c.pendentes)
            + n(c.em_andamento)
            + n(c.concluidos)
            + n(c.falhos)
            + n(c.excecoes)
            + n(c.aguardando_ia);
        if total > 0 {
            f.push(barra(
                "progresso-acervo",
                "Curadoria do acervo",
                n(c.concluidos),
                total,
                &format!(
                    "{} de {} concluídos",
                    inteiro_pt_br(n(c.concluidos)),
                    inteiro_pt_br(total)
                ),
            ));
        }
    }
    if let Some(e) = inst.ultima_execucao()
        && let Some(h) = &e.hash
    {
        let total = h.arquivos_hasheados + h.arquivos_pendentes;
        if total > 0 {
            let raizes = if e.raizes.is_empty() {
                "todas as Raízes".to_string()
            } else {
                e.raizes.join(", ")
            };
            let andamento = if e.estado == EstadoExecucao::EmAndamento {
                "em andamento"
            } else {
                "encerrada"
            };
            f.push(barra(
                "varredura-progresso",
                "Varredura (hash)",
                h.arquivos_hasheados,
                total,
                &format!(
                    "{} de {} arquivos · {raizes} · {andamento}",
                    inteiro_pt_br(h.arquivos_hasheados),
                    inteiro_pt_br(total)
                ),
            ));
        }
    }
    (!f.is_empty())
        .then(|| json!({"type": "section", "id": "progresso", "title": "Progresso", "children": f}))
}

fn secao_varredura(inst: &Instantaneo) -> Value {
    let mut f: Vec<Value> = Vec::new();
    let Some(e) = inst.ultima_execucao() else {
        f.push(texto(
            "sem-varredura",
            "Nenhuma varredura registrada ainda.",
            "caption",
        ));
        return json!({"type": "section", "id": "varredura", "title": "Varredura", "children": f});
    };
    let raizes = if e.raizes.is_empty() {
        "todas as Raízes".to_string()
    } else {
        e.raizes.join(", ")
    };
    f.push(json!({
        "type": "list",
        "id": "ultima-varredura",
        "title": "Última varredura",
        "items": [{
            "id": "execucao",
            "title": truncar(&format!("Raiz: {raizes}"), 120),
            "subtitle": truncar(
                &format!(
                    "execução {}, iniciada em {}{}",
                    e.id.0,
                    iso_utc(e.iniciada_em),
                    e.encerrada_em
                        .map(|t| format!(", encerrada em {}", iso_utc(t)))
                        .unwrap_or_default()
                ),
                200,
            ),
            "status": status_da_execucao(e),
            "trailing": truncar(&rotulo_desfecho(&e.estado_detalhe), 40),
        }],
    }));
    f.push(metrica_inteira(
        "varredura-arquivos",
        "Arquivos",
        e.arquivos,
        None,
    ));
    f.push(metrica_bytes(
        "varredura-bytes",
        "Tamanho lógico lido",
        e.bytes_logicos,
        None,
    ));
    if let Some(h) = &e.hash {
        f.push(metrica_inteira(
            "varredura-hasheados",
            "Arquivos com hash",
            h.arquivos_hasheados,
            None,
        ));
        f.push(metrica_bytes(
            "varredura-bytes-hasheados",
            "Bytes hasheados",
            h.bytes_hasheados,
            None,
        ));
    }
    f.push(metrica_inteira(
        "varredura-erros",
        "Erros",
        e.erros,
        banda_se_positivo(e.erros, "critical"),
    ));
    if let Some(job) = inst
        .jobs
        .iter()
        .find(|j| trabalho_ativo(j.estado) && j.etapa.is_some())
        && let Some(etapa) = &job.etapa
    {
        f.push(texto(
            "varredura-etapa",
            &format!("Etapa: {etapa}"),
            "caption",
        ));
    }
    json!({"type": "section", "id": "varredura", "title": "Varredura", "children": f})
}

fn secao_chaves(chaves: &[EstadoChave]) -> Value {
    let mut f: Vec<Value> = Vec::new();
    if chaves.is_empty() {
        f.push(texto(
            "chaves-indisponiveis",
            "O estado das Chaves ainda não está disponível neste agente.",
            "caption",
        ));
    } else {
        let itens: Vec<Value> = chaves
            .iter()
            .take(MAX_ITENS_LISTA)
            .enumerate()
            .map(|(i, c)| {
                let status = match c.situacao {
                    SituacaoChave::Rodando => "ok",
                    SituacaoChave::PausadaPeloUsuario => "neutral",
                    SituacaoChave::Autopausa => "attention",
                    SituacaoChave::Erro => "critical",
                };
                let mut item = json!({
                    "id": format!("chave-{i}"),
                    "title": truncar(&c.nome, 120),
                    "status": status,
                    "trailing": truncar(c.situacao.rotulo(), 40),
                });
                if let Some(m) = c.motivo.as_deref().filter(|m| !m.trim().is_empty()) {
                    item["subtitle"] = json!(truncar(m, 200));
                }
                item
            })
            .collect();
        f.push(json!({"type": "list", "id": "chaves-lista", "items": itens}));
    }
    json!({"type": "section", "id": "chaves", "title": "Chaves", "children": f})
}

fn secao_pedidos(inst: &Instantaneo) -> Value {
    let mut f: Vec<Value> = Vec::new();
    let abertos: Vec<_> = inst
        .pedidos
        .iter()
        .filter(|p| p.estado == "aberto")
        .collect();
    if abertos.is_empty() {
        f.push(texto(
            "sem-pedidos",
            "Nenhum Pedido de Serviço aberto.",
            "caption",
        ));
    } else {
        let itens: Vec<Value> = abertos
            .iter()
            .take(MAX_ITENS_LISTA)
            .map(|p| {
                let tipo = if p.tipo == "pedido_senha" {
                    "Senha de Contêiner"
                } else {
                    "Falha de leitura"
                };
                json!({
                    "id": format!("pedido-{}", p.id),
                    "title": truncar(p.objeto.as_deref().unwrap_or("(sem objeto)"), 120),
                    "subtitle": truncar(&p.motivo, 200),
                    "status": "attention",
                    "trailing": tipo,
                })
            })
            .collect();
        f.push(json!({
            "type": "list", "id": "pedidos-lista",
            "title": format!("{} aberto(s)", abertos.len()),
            "items": itens,
        }));
    }
    json!({"type": "section", "id": "pedidos", "title": "Fila de Serviço", "children": f})
}

fn secao_trabalhos(inst: &Instantaneo) -> Option<Value> {
    let itens: Vec<Value> = inst
        .jobs
        .iter()
        .filter(|j| j.tipo != dag_core::TipoJob::Monitor)
        .take(MAX_ITENS_LISTA)
        .map(|j| {
            let mut item = json!({
                "id": format!("job-{}", j.id),
                "title": j.tipo.rotulo(),
                "status": if trabalho_ativo(j.estado) { "ok" } else { "attention" },
                "trailing": j.estado.rotulo(),
            });
            if let Some(e) = j.etapa.as_deref().filter(|e| !e.trim().is_empty()) {
                item["subtitle"] = json!(truncar(e, 200));
            }
            item
        })
        .collect();
    (!itens.is_empty()).then(|| {
        json!({"type": "section", "id": "trabalhos", "title": "Trabalhos do agente",
               "children": [{"type": "list", "id": "trabalhos-lista", "items": itens}]})
    })
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn bytes_escolhem_a_unidade() {
        assert_eq!(bytes_legiveis(0), (0.0, "B"));
        assert_eq!(bytes_legiveis(1536), (1.5, "KiB"));
        assert_eq!(bytes_legiveis(5 * 1024 * 1024 * 1024), (5.0, "GiB"));
    }

    #[test]
    fn instantaneo_vazio_gera_tela_com_avisos_e_sem_ids_repetidos() {
        let t = montar(&Instantaneo::default());
        assert_eq!(t["screenId"], "visao-geral");
        let mut ids = std::collections::HashSet::new();
        let mut contar = |v: &Value| {
            fn rec(v: &Value, ids: &mut std::collections::HashSet<String>) {
                if let Some(id) = v.get("id").and_then(Value::as_str) {
                    assert!(ids.insert(id.to_string()), "id repetido: {id}");
                }
                for k in ["components", "children", "items"] {
                    if let Some(a) = v.get(k).and_then(Value::as_array) {
                        for x in a {
                            rec(x, ids);
                        }
                    }
                }
            }
            rec(v, &mut ids);
        };
        contar(&t);
    }
}
