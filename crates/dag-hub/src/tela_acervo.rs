//! A Busca do Acervo no Hub (ADR 0014), o caminho de reserva de quem está sem Tailscale: o campo
//! `search` da Tela `visao-geral` dispara a Ação `acervo.buscar` e a resposta é uma Tela efêmera
//! `results`, como a de `guardados.buscar`. Abrir o conteúdo exige a Conexão Direta.

use dag_core::{AchadoAcervo, TipoAchado};
use serde_json::{Value, json};

use crate::tela_guardados::{
    MAX_RESULTADOS, instante_legivel, link_do_original, trecho_com_destaques, truncar_u16,
};

/// `actionId` do campo de busca do acervo.
pub const ACAO_ACERVO_BUSCAR: &str = "acervo.buscar";

/// O campo de busca, no topo da Tela `visao-geral`.
#[must_use]
pub fn campo_busca() -> Value {
    json!({
        "type": "search", "id": "busca-acervo", "actionId": ACAO_ACERVO_BUSCAR,
        "placeholder": "Buscar no acervo: Guardados, livros e arquivos", "dictation": true,
    })
}

/// A Tela efêmera de resultado da Busca do Acervo.
#[must_use]
pub fn tela_busca(termo: &str, achados: &[AchadoAcervo]) -> Value {
    let titulo = truncar_u16(&format!("Acervo: {}", termo.trim()), 80);
    let itens: Vec<Value> = achados
        .iter()
        .take(MAX_RESULTADOS)
        .map(|a| {
            let rotulo = match a.tipo {
                TipoAchado::Guardado => "Guardado",
                TipoAchado::Livro => "Livro",
                TipoAchado::Arquivo => "Arquivo",
            };
            let mut sub = rotulo.to_string();
            if let Some(s) = a.instante_s {
                sub.push_str(&format!(" · {}", instante_legivel(s)));
            }
            if !a.subtitulo.is_empty() {
                sub.push_str(&format!(" · {}", a.subtitulo));
            }
            let mut item = json!({
                "id": a.id,
                "title": truncar_u16(&a.titulo, 120),
                "subtitle": truncar_u16(&sub, 200),
            });
            let (texto, faixas) = trecho_com_destaques(&a.trecho);
            if !texto.trim().is_empty() {
                let hl: Vec<Value> = faixas
                    .iter()
                    .map(|(i, l)| json!({"start": i, "length": l}))
                    .collect();
                item["snippet"] = json!({"text": texto, "highlights": hl});
            }
            if let Some(url) = a
                .url_original
                .as_deref()
                .and_then(|u| link_do_original(u, a.instante_s))
            {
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
    fn tela_com_destaque_e_link() {
        let a = AchadoAcervo {
            tipo: TipoAchado::Guardado,
            id: "g1".into(),
            titulo: "Vídeo".into(),
            subtitulo: "Transcrição".into(),
            trecho: "uma [vila] boa".into(),
            instante_s: Some(65.0),
            mime: None,
            tamanho: None,
            url_original: Some("https://youtu.be/abc".into()),
            abrivel: true,
        };
        let t = tela_busca("vila", &[a]);
        let item = &t["components"][0]["items"][0];
        assert_eq!(item["snippet"]["highlights"][0]["start"], 4);
        assert_eq!(item["link"]["url"], "https://youtu.be/abc?t=65s");
        assert!(tela_busca("x", &[])["components"][0]["text"].is_string());
    }
}
