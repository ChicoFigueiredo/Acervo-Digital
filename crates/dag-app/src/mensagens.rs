//! Mensagens curtas para o usuário, com o texto técnico completo guardado em "Detalhes".
//!
//! A Notificação da casca não tem campo de detalhes, mas aceita Botões: o texto visível é uma
//! frase curta (até [`LIMITE`] caracteres) e o botão "Detalhes" abre um diálogo com o texto
//! completo e o botão "Copiar" (ver [`dialogo_de_detalhes`]).

use bancada_casca::egui;

use crate::app::AppDag;

/// Tamanho máximo, em caracteres, do texto visível de uma Notificação.
pub const LIMITE: usize = 80;

/// Id do Botão da Notificação que abre os Detalhes.
pub const BOTAO_DETALHES: &str = "detalhes";

/// O texto visível e, quando há, o texto técnico completo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resumo {
    pub curto: String,
    pub detalhes: Option<String>,
}

/// Frase curta para um erro conhecido do agente; vale o código estável (`Resposta::Erro`) ou o
/// texto bruto (cadeia de erros do Rust).
#[must_use]
pub fn frase_do_erro(codigo: &str, bruto: &str) -> Option<&'static str> {
    let b = bruto.to_lowercase();
    let c = codigo.to_lowercase();
    let tem = |trechos: &[&str]| trechos.iter().any(|t| b.contains(t));
    if c == "sem_agente" || tem(&["nenhum agente do dag está em execução", "semagente"]) {
        Some("Não há agente em execução para atender o pedido.")
    } else if c == "agente_indisponivel"
        || c == "ipc"
        || tem(&[
            "não foi possível falar com o agente",
            "connection refused",
            "broken pipe",
        ])
    {
        Some("Não consegui falar com o agente em segundo plano.")
    } else if c == "escritor_ocupado" || tem(&["outro processo do dag já é o escritor"]) {
        Some("Outro processo do DAG já está escrevendo neste catálogo.")
    } else if c == "catalogo_desatualizado"
        || tem(&["esquema", "schema", "está em versão", "versão do catálogo"])
    {
        Some("O catálogo é de outra versão do DAG; atualize o programa ou migre o catálogo.")
    } else if c == "sem_catalogo" || tem(&["catálogo não encontrado"]) {
        Some("O catálogo ainda não existe; faça uma varredura para criá-lo.")
    } else if tem(&["database is locked", "database is busy", "busy", "ocupado"]) {
        Some("O catálogo está ocupado; tente de novo em instantes.")
    } else if tem(&[
        "permission denied",
        "permissão negada",
        "operation not permitted",
    ]) {
        Some("Sem permissão para acessar o arquivo ou a pasta.")
    } else if c == "nao_encontrado"
        || tem(&["no such file", "not found", "não encontrad", "não existe"])
    {
        Some("Não encontrei o arquivo ou a pasta.")
    } else if c == "nada_em_execucao" {
        Some("Nenhuma varredura em andamento.")
    } else if c == "sem_raizes" {
        Some("Escolha ao menos uma raiz para varrer.")
    } else {
        None
    }
}

/// Primeira frase de `texto`, cortada em [`LIMITE`] caracteres com reticências.
fn primeira_frase(texto: &str) -> String {
    let linha = texto.lines().next().unwrap_or("").trim();
    let fim = linha
        .char_indices()
        .find(|&(i, c)| {
            matches!(c, '.' | ';' | '!' | '?')
                && linha[i + c.len_utf8()..].starts_with(char::is_whitespace)
        })
        .map_or(linha.len(), |(i, c)| i + c.len_utf8());
    let frase = linha[..fim].trim();
    if frase.chars().count() <= LIMITE {
        return frase.to_string();
    }
    let mut corte: String = frase.chars().take(LIMITE - 1).collect();
    if let Some(i) = corte.rfind(' ')
        && i > LIMITE / 2
    {
        corte.truncate(i);
    }
    format!("{}…", corte.trim_end_matches([',', ';', ':', ' ']))
}

/// O texto parece técnico (cadeia de erros, caminho, código entre colchetes)?
fn parece_tecnico(texto: &str) -> bool {
    texto.contains(": erro")
        || texto.starts_with("erro:")
        || texto.contains("sqlite")
        || texto.contains("os error")
        || texto.contains("/home/")
        || texto.contains("/tmp/")
        || texto.contains("\\\\")
        || texto.contains('\n')
}

/// Texto visível curto e, se foi preciso cortar ou traduzir, o completo como detalhes.
#[must_use]
pub fn resumir(codigo: &str, bruto: &str) -> Resumo {
    let bruto = bruto.trim();
    if let Some(frase) = frase_do_erro(codigo, bruto) {
        let detalhes = (bruto != frase).then(|| detalhar(codigo, bruto));
        return Resumo {
            curto: frase.to_string(),
            detalhes,
        };
    }
    if bruto.chars().count() <= LIMITE && !parece_tecnico(bruto) {
        return Resumo {
            curto: bruto.to_string(),
            detalhes: None,
        };
    }
    let curto = primeira_frase(bruto);
    let detalhes = (curto != bruto).then(|| detalhar(codigo, bruto));
    Resumo { curto, detalhes }
}

fn detalhar(codigo: &str, bruto: &str) -> String {
    if codigo.is_empty() {
        bruto.to_string()
    } else {
        format!("{bruto}\n\nCódigo: {codigo}")
    }
}

/// Diálogo com o texto completo da Notificação em que o usuário clicou "Detalhes".
pub fn dialogo_de_detalhes(ctx: &egui::Context, app: &mut AppDag) {
    let Some((assunto, texto)) = app.detalhes_abertos.clone() else {
        return;
    };
    let mut aberto = true;
    let mut copiar = false;
    egui::Window::new(format!("Detalhes: {assunto}"))
        .id(egui::Id::new("dag-detalhes-da-notificacao"))
        .collapsible(false)
        .default_width(520.0)
        .open(&mut aberto)
        .show(ctx, |ui| {
            egui::ScrollArea::vertical()
                .max_height(260.0)
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(egui::RichText::new(&texto).monospace()).selectable(true),
                    );
                });
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button("Copiar").clicked() {
                    copiar = true;
                }
            });
        });
    if copiar {
        ctx.copy_text(texto);
    }
    if !aberto {
        app.detalhes_abertos = None;
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn erros_conhecidos_viram_frases_curtas_e_o_bruto_vai_para_detalhes() {
        let casos = [
            (
                "sem_agente",
                "nenhum agente do DAG está em execução: pausar",
            ),
            (
                "catalogo",
                "erro: catálogo: erro do SQLite: database is locked",
            ),
            ("es", "abrindo /home/u/x: Permission denied (os error 13)"),
            ("nao_encontrado", "arquivo 42 não encontrado"),
            (
                "catalogo_desatualizado",
                "catálogo em /x está em versão 3 (esperada 5)",
            ),
        ];
        for (codigo, bruto) in casos {
            let r = resumir(codigo, bruto);
            assert!(r.curto.chars().count() <= 90, "{}", r.curto);
            assert!(!r.curto.contains('/'), "{}", r.curto);
            assert!(r.detalhes.as_deref().unwrap().contains(bruto));
        }
        assert_eq!(
            resumir(
                "catalogo",
                "erro: catálogo: erro do SQLite: database is locked"
            )
            .curto,
            "O catálogo está ocupado; tente de novo em instantes."
        );
    }

    #[test]
    fn texto_curto_e_humano_passa_sem_detalhes() {
        let r = resumir("", "Reconectado.");
        assert_eq!(r.curto, "Reconectado.");
        assert_eq!(r.detalhes, None);
    }

    #[test]
    fn texto_longo_vira_primeira_frase_com_o_completo_em_detalhes() {
        let bruto = "Hash: 4 thread(s) por disco, 2 disco(s) em paralelo. Discos em paralelo valem na hora; threads por disco, a partir do próximo trabalho.";
        let r = resumir("", bruto);
        assert_eq!(
            r.curto,
            "Hash: 4 thread(s) por disco, 2 disco(s) em paralelo."
        );
        assert_eq!(r.detalhes.as_deref(), Some(bruto));
        let longo = "a".repeat(200);
        let r = resumir("", &longo);
        assert!(r.curto.chars().count() <= LIMITE);
        assert_eq!(r.detalhes.as_deref(), Some(longo.as_str()));
    }
}
