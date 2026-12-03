//! A Tela `guardados` e a Tela efêmera de resultado da busca, só com Componentes do kit
//! declarativo do Hub (0.2.0): `search`, `section`, `metric`, `text`, `list`, `action` e
//! `results`. Nada de HTML nem Markdown: os destaques do trecho são faixas em unidades UTF-16.

use dag_core::{
    AchadoBusca, EstadoGuardado, EstadoTranscricao, FalanteSugeridoPendente, GuardadoResumo,
    OrigemAchado,
};
use serde_json::{Value, json};

use crate::instantaneo::GuardadosVistos;

/// `screenId` da Tela dos Guardados.
pub const TELA_GUARDADOS: &str = "guardados";
/// `actionId` do campo de busca.
pub const ACAO_BUSCAR: &str = "guardados.buscar";
/// Aceita uma Tag Sugerida (`params`: `guardado`, `tag`; sem `tag` aceita todas as do Guardado).
pub const ACAO_TAG_ACEITAR: &str = "guardados.tag_aceitar";
/// Recusa uma Tag Sugerida (mesmos `params`).
pub const ACAO_TAG_RECUSAR: &str = "guardados.tag_recusar";

/// Dá nome a um Falante (`params`: `guardado`, `falante` = rótulo; o nome vem do campo de texto
/// da Ação, em `nome` ou, no campo de busca/ditado do Hub, em `query`).
pub const ACAO_FALANTE_NOMEAR: &str = "guardados.falante_nomear";
/// Aceita o Falante Sugerido (`params`: `guardado`, `falante`; `nome` opcional escolhe uma).
pub const ACAO_FALANTE_ACEITAR: &str = "guardados.falante_aceitar";
/// Recusa o Falante Sugerido (mesmos `params`); não volta.
pub const ACAO_FALANTE_RECUSAR: &str = "guardados.falante_recusar";

/// Quantos Guardados a Tela lista.
const MAX_RECENTES: usize = 20;
/// Guardados com Tags Sugeridas mostrados de uma vez, e Tags por Guardado.
const MAX_COM_SUGESTAO: usize = 4;
const MAX_SUGESTOES: usize = 6;
/// Falantes Sugeridos mostrados de uma vez.
const MAX_FALANTES_SUGERIDOS: usize = 6;
/// Resultados da busca na Tela efêmera.
pub const MAX_RESULTADOS: usize = 20;

/// Corta em `max` unidades UTF-16 (o que um `string.length` do JS conta), sem partir um par
/// substituto, e põe reticências se cortou.
#[must_use]
pub fn truncar_u16(s: &str, max: usize) -> String {
    if s.encode_utf16().count() <= max {
        return s.to_string();
    }
    let mut o = String::new();
    let mut n = 0;
    for c in s.chars() {
        let u = c.len_utf16();
        if n + u > max.saturating_sub(1) {
            break;
        }
        o.push(c);
        n += u;
    }
    o.push('…');
    o
}

/// `1:02` ou `1:02:05` (minutos e segundos; horas só quando passa de uma).
#[must_use]
pub fn instante_legivel(segundos: f64) -> String {
    let t = if segundos.is_finite() && segundos > 0.0 {
        segundos as u64
    } else {
        0
    };
    if t >= 3600 {
        format!("{}:{:02}:{:02}", t / 3600, (t % 3600) / 60, t % 60)
    } else {
        format!("{:02}:{:02}", t / 60, t % 60)
    }
}

fn rotulo_estado(g: &GuardadoResumo) -> (&'static str, &'static str) {
    match g.estado {
        EstadoGuardado::Pendente => ("Na fila", "neutral"),
        EstadoGuardado::Baixando => ("Baixando", "neutral"),
        EstadoGuardado::SemMidia => ("Sem mídia", "attention"),
        EstadoGuardado::Removido => ("Removido", "neutral"),
        EstadoGuardado::ComMidia => match g.transcricao {
            EstadoTranscricao::Pronta => ("Pronto", "ok"),
            EstadoTranscricao::Desistiu => ("Sem transcrição", "attention"),
            EstadoTranscricao::Pendente | EstadoTranscricao::SemMidia => {
                ("Transcrevendo", "neutral")
            }
        },
    }
}

fn metrica(id: &str, rotulo: &str, valor: u32, banda: Option<&str>) -> Value {
    let mut m = json!({"type": "metric", "id": id, "label": rotulo, "value": valor});
    if let Some(b) = banda {
        m["band"] = json!(b);
    }
    m
}

/// A seção "Guardados" da Tela `visao-geral`: o kit declarativo não tem componente de
/// navegação, então ela só mostra os números e diz onde estão os Guardados.
#[must_use]
pub fn secao_visao_geral(g: &GuardadosVistos) -> Value {
    let f = &g.fila;
    let na_fila = f.pendentes + f.baixando + f.transcricao_pendente;
    let mut filhos = vec![
        metrica("guardados-total", "Guardados", f.total, None),
        metrica(
            "guardados-na-fila",
            "Na fila (download ou Transcrição)",
            na_fila,
            None,
        ),
        metrica(
            "guardados-sem-midia",
            "Sem mídia",
            f.sem_midia,
            (f.sem_midia > 0).then_some("attention"),
        ),
        metrica(
            "guardados-tags-sugeridas",
            "Com Tags Sugeridas a decidir",
            f.com_tags_sugeridas,
            None,
        ),
    ];
    if f.pausada {
        filhos.push(json!({
            "type": "text", "id": "guardados-pausada",
            "text": "A Chave dos Guardados está pausada: a fila fica guardada.",
            "style": "caption",
        }));
    }
    filhos.push(json!({
        "type": "text", "id": "guardados-onde",
        "text": "Busca, últimos Guardados e Tags Sugeridas: Tela \"Guardados\" deste plugin.",
        "style": "caption",
    }));
    json!({"type": "section", "id": "guardados", "title": "Guardados", "children": filhos})
}

/// A Tela `guardados` (sem `version` nem `generatedAt`): busca com ditado, a fila, as Tags
/// Sugeridas pendentes (botões aceitar e recusar) e os últimos Guardados com o estado.
#[must_use]
pub fn montar(g: &GuardadosVistos) -> Value {
    let f = &g.fila;
    let na_fila = f.pendentes + f.baixando + f.transcricao_pendente;
    let mut componentes = vec![
        json!({
            "type": "search", "id": "busca", "actionId": ACAO_BUSCAR,
            "placeholder": "Buscar no que foi dito, nas Tags e nas notas", "dictation": true,
        }),
        json!({"type": "section", "id": "fila", "title": "Fila", "children": [
            metrica("total", "Guardados", f.total, None),
            metrica("na-fila", "Na fila (download ou Transcrição)", na_fila, None),
            metrica("sem-midia", "Sem mídia", f.sem_midia, (f.sem_midia > 0).then_some("attention")),
        ]}),
    ];
    if f.pausada {
        componentes.push(json!({
            "type": "text", "id": "pausada",
            "text": "A Chave dos Guardados está pausada: nada é baixado nem transcrito até religar.",
            "style": "caption",
        }));
    }
    if let Some(s) = secao_sugestoes(&g.recentes) {
        componentes.push(s);
    }
    if let Some(s) = secao_falantes_sugeridos(&g.falantes_sugeridos) {
        componentes.push(s);
    }
    let itens: Vec<Value> = g
        .recentes
        .iter()
        .filter(|r| r.estado != EstadoGuardado::Removido)
        .take(MAX_RECENTES)
        .map(|r| {
            let (rotulo, status) = rotulo_estado(r);
            let titulo = r.titulo.as_deref().filter(|t| !t.trim().is_empty());
            let mut sub = r.plataforma.clone();
            if !r.tags.is_empty() {
                sub.push_str(" · ");
                sub.push_str(&r.tags.join(", "));
            }
            json!({
                "id": format!("g{}", r.id),
                "title": truncar_u16(titulo.unwrap_or(&r.url), 120),
                "subtitle": truncar_u16(&sub, 200),
                "status": status,
                "trailing": rotulo,
            })
        })
        .collect();
    if itens.is_empty() {
        componentes.push(json!({
            "type": "text", "id": "vazio",
            "text": "Nenhum Guardado ainda. Compartilhe um link pelo Chico Hub e escolha \"Guardar no DAG\".",
            "style": "caption",
        }));
    } else {
        componentes.push(
            json!({"type": "list", "id": "recentes", "title": "Últimos Guardados", "items": itens}),
        );
    }
    json!({
        "schemaVersion": 1,
        "screenId": TELA_GUARDADOS,
        "title": "Guardados",
        "components": componentes,
    })
}

fn secao_sugestoes(recentes: &[GuardadoResumo]) -> Option<Value> {
    let mut filhos: Vec<Value> = Vec::new();
    for g in recentes
        .iter()
        .filter(|g| !g.tags_sugeridas.is_empty() && g.estado != EstadoGuardado::Removido)
        .take(MAX_COM_SUGESTAO)
    {
        let titulo = g.titulo.as_deref().filter(|t| !t.trim().is_empty());
        filhos.push(json!({
            "type": "text", "id": format!("sug-{}", g.id),
            "text": truncar_u16(titulo.unwrap_or(&g.url), 200),
            "style": "title",
        }));
        filhos.push(json!({
            "type": "action", "id": format!("aceitar-todas-{}", g.id),
            "actionId": ACAO_TAG_ACEITAR, "label": "Aceitar todas", "style": "primary",
            "params": {"guardado": g.id},
        }));
        for (n, t) in g.tags_sugeridas.iter().take(MAX_SUGESTOES).enumerate() {
            filhos.push(json!({
                "type": "action", "id": format!("aceitar-{}-{n}", g.id),
                "actionId": ACAO_TAG_ACEITAR, "label": truncar_u16(&format!("Aceitar: {t}"), 40),
                "style": "secondary", "params": {"guardado": g.id, "tag": t},
            }));
            filhos.push(json!({
                "type": "action", "id": format!("recusar-{}-{n}", g.id),
                "actionId": ACAO_TAG_RECUSAR, "label": truncar_u16(&format!("Recusar: {t}"), 40),
                "style": "secondary", "params": {"guardado": g.id, "tag": t},
            }));
        }
    }
    (!filhos.is_empty()).then(|| {
        json!({"type": "section", "id": "tags-sugeridas", "title": "Tags Sugeridas", "children": filhos})
    })
}

/// Falantes Sugeridos: "Falante 2 pode ser Fulano (82%)", com aceitar e recusar.
fn secao_falantes_sugeridos(itens: &[FalanteSugeridoPendente]) -> Option<Value> {
    let mut filhos: Vec<Value> = Vec::new();
    for (n, s) in itens.iter().take(MAX_FALANTES_SUGERIDOS).enumerate() {
        let onde = s
            .titulo
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .map_or_else(
                || format!("Guardado {}", s.guardado_id),
                ToString::to_string,
            );
        filhos.push(json!({
            "type": "text", "id": format!("fal-{n}"),
            "text": truncar_u16(
                &format!("{onde}: {} pode ser {} ({:.0}%)", s.rotulo, s.nome, s.similaridade * 100.0),
                200,
            ),
            "style": "body",
        }));
        let params = json!({"guardado": s.guardado_id, "falante": s.rotulo, "nome": s.nome});
        filhos.push(json!({
            "type": "action", "id": format!("fal-aceitar-{n}"),
            "actionId": ACAO_FALANTE_ACEITAR,
            "label": truncar_u16(&format!("Aceitar: {}", s.nome), 40),
            "style": "primary", "params": params,
        }));
        filhos.push(json!({
            "type": "action", "id": format!("fal-recusar-{n}"),
            "actionId": ACAO_FALANTE_RECUSAR,
            "label": truncar_u16(&format!("Recusar: {}", s.nome), 40),
            "style": "secondary", "params": params,
        }));
    }
    (!filhos.is_empty()).then(|| {
        json!({"type": "section", "id": "falantes-sugeridos", "title": "Falantes Sugeridos", "children": filhos})
    })
}

// ------------------------------------------------------------------------------------ busca

/// Separa o trecho do FTS (termo entre `[` e `]`) em texto puro e faixas `(início, tamanho)` em
/// unidades UTF-16, ordenadas e sem sobreposição. O texto é cortado em 400 unidades e há no
/// máximo 10 faixas (limites do contrato). Um `[` ou `]` do próprio texto pode virar um destaque
/// torto, nunca uma faixa inválida.
#[must_use]
pub fn trecho_com_destaques(marcado: &str) -> (String, Vec<(usize, usize)>) {
    const MAX_TEXTO: usize = 400;
    const MAX_FAIXAS: usize = 10;
    let mut texto = String::new();
    let mut u16s = 0usize;
    let mut aberto: Option<usize> = None;
    let mut faixas: Vec<(usize, usize)> = Vec::new();
    for c in marcado.chars() {
        match c {
            '[' if aberto.is_none() => aberto = Some(u16s),
            ']' if aberto.is_some() => {
                if let Some(ini) = aberto.take()
                    && u16s > ini
                    && faixas.len() < MAX_FAIXAS
                {
                    faixas.push((ini, u16s - ini));
                }
            }
            _ => {
                let u = c.len_utf16();
                if u16s + u > MAX_TEXTO {
                    break;
                }
                texto.push(c);
                u16s += u;
            }
        }
    }
    // Faixa que passou do corte ou ficou aberta não vale.
    faixas.retain(|(i, l)| i + l <= u16s);
    (texto, faixas)
}

fn e_youtube(host: &str) -> bool {
    host == "youtu.be" || host == "youtube.com" || host.ends_with(".youtube.com")
}

/// O link do original que o Hub abre ao toque: só `https`, sem credencial nem espaço, até 2048
/// caracteres. No YouTube, com `&t=<s>s` (ou `?t=<s>s`) para cair no instante do trecho. `None`
/// se o link não serve (o resultado sai sem link).
#[must_use]
pub fn link_do_original(url: &str, instante_s: Option<f64>) -> Option<String> {
    let url = url.trim();
    if url.len() < 9
        || !url.get(..8)?.eq_ignore_ascii_case("https://")
        || url.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let sem_frag = url.split('#').next()?;
    let resto = &sem_frag[8..];
    let (autoridade, _) = resto.split_once(['/', '?']).unwrap_or((resto, ""));
    if autoridade.is_empty() || autoridade.contains('@') {
        return None;
    }
    let host = autoridade.split(':').next()?.to_lowercase();
    let mut saida = sem_frag.to_string();
    if let Some(s) = instante_s.filter(|s| s.is_finite() && *s >= 1.0)
        && e_youtube(&host)
    {
        let (base, query) = saida
            .split_once('?')
            .map_or((saida.as_str(), ""), |(b, q)| (b, q));
        let mut params: Vec<&str> = query
            .split('&')
            .filter(|p| !p.is_empty() && !p.starts_with("t=") && !p.starts_with("start="))
            .collect();
        let t = format!("t={}s", s as u64);
        params.push(&t);
        saida = format!("{base}?{}", params.join("&"));
    }
    (saida.len() <= 2048).then_some(saida)
}

/// A Tela efêmera de resultado (`result.screen`): um Componente `results` com título do
/// Guardado, `snippet` com o trecho e `highlights`, subtítulo com o instante `mm:ss` e `link`
/// para o original (YouTube no instante).
#[must_use]
pub fn tela_busca(termo: &str, achados: &[AchadoBusca]) -> Value {
    let titulo = truncar_u16(&format!("Busca: {}", termo.trim()), 80);
    let itens: Vec<Value> = achados
        .iter()
        .take(MAX_RESULTADOS)
        .enumerate()
        .map(|(n, a)| {
            let instante = (a.origem == OrigemAchado::Transcricao)
                .then_some(a.instante_s)
                .flatten();
            let origem = match a.origem {
                OrigemAchado::Transcricao => "Transcrição",
                OrigemAchado::Titulo => "Título",
                OrigemAchado::Texto => "Sua nota",
                OrigemAchado::Tags => "Tags",
                OrigemAchado::Autor => "Autor",
                OrigemAchado::Descricao => "Descrição",
                OrigemAchado::Hashtags => "Hashtags",
                OrigemAchado::Documento => "Texto do PDF",
                OrigemAchado::Ocr => "Texto da foto",
                OrigemAchado::Pagina => "Página capturada",
            };
            let subtitulo = match instante {
                Some(s) => format!("{origem} · {}", instante_legivel(s)),
                None => origem.to_string(),
            };
            let (texto, faixas) = trecho_com_destaques(&a.trecho);
            let mut item = json!({
                "id": format!("r{}-{n}", a.guardado_id),
                "title": truncar_u16(a.titulo.as_deref().filter(|t| !t.trim().is_empty()).unwrap_or(&a.url), 120),
                "subtitle": subtitulo,
            });
            if !texto.trim().is_empty() {
                let hl: Vec<Value> = faixas
                    .iter()
                    .map(|(i, l)| json!({"start": i, "length": l}))
                    .collect();
                item["snippet"] = json!({"text": texto, "highlights": hl});
            }
            if let Some(url) = link_do_original(&a.url, instante) {
                item["link"] = json!({"url": url, "label": "Abrir original"});
            }
            item
        })
        .collect();
    let componentes = if itens.is_empty() {
        vec![json!({
            "type": "text", "id": "nada",
            "text": truncar_u16(&format!("Nada encontrado para \"{}\".", termo.trim()), 2000),
            "style": "body",
        })]
    } else {
        vec![json!({"type": "results", "id": "resultados", "title": "Resultados", "items": itens})]
    };
    json!({"schemaVersion": 1, "title": titulo, "components": componentes})
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn destaques_em_utf16_com_acento_e_emoji() {
        // "😀" ocupa 2 unidades UTF-16; "ação" tem 4.
        let (t, f) = trecho_com_destaques("😀 a [ação] de [Gilles] ok");
        assert_eq!(t, "😀 a ação de Gilles ok");
        assert_eq!(f, vec![(5, 4), (13, 6)]);
        let u: Vec<u16> = t.encode_utf16().collect();
        assert_eq!(String::from_utf16_lossy(&u[5..9]), "ação");
        assert_eq!(String::from_utf16_lossy(&u[13..19]), "Gilles");
    }

    #[test]
    fn destaque_aberto_ou_fora_do_corte_e_descartado() {
        let (t, f) = trecho_com_destaques("a [b");
        assert_eq!((t.as_str(), f.len()), ("a b", 0));
        let longo = format!("{} [fim]", "x".repeat(450));
        let (t, f) = trecho_com_destaques(&longo);
        assert_eq!(t.encode_utf16().count(), 400);
        assert!(f.is_empty());
    }

    #[test]
    fn link_do_youtube_leva_o_instante() {
        assert_eq!(
            link_do_original("https://youtube.com/watch?v=abc", Some(222.7)).as_deref(),
            Some("https://youtube.com/watch?v=abc&t=222s")
        );
        assert_eq!(
            link_do_original("https://youtu.be/abc?t=5&si=x#frag", Some(60.0)).as_deref(),
            Some("https://youtu.be/abc?si=x&t=60s")
        );
        assert_eq!(
            link_do_original("https://youtu.be/abc", Some(30.0)).as_deref(),
            Some("https://youtu.be/abc?t=30s")
        );
        // Outras plataformas: o link como está.
        assert_eq!(
            link_do_original("https://www.instagram.com/reel/x/", Some(30.0)).as_deref(),
            Some("https://www.instagram.com/reel/x/")
        );
    }

    #[test]
    fn link_inseguro_nao_sai() {
        for u in [
            "http://youtu.be/abc",
            "javascript:alert(1)",
            "https://user:senha@exemplo.com/x",
            "https://exemplo.com/a b",
            "https://",
        ] {
            assert_eq!(link_do_original(u, None), None, "{u}");
        }
    }

    #[test]
    fn instante_mm_ss() {
        assert_eq!(instante_legivel(222.9), "03:42");
        assert_eq!(instante_legivel(3725.0), "1:02:05");
        assert_eq!(instante_legivel(-1.0), "00:00");
    }

    #[test]
    fn truncar_u16_nao_parte_par_substituto() {
        let s = "😀".repeat(100);
        let t = truncar_u16(&s, 11);
        assert!(t.encode_utf16().count() <= 11);
        assert!(t.ends_with('…'));
    }
}
