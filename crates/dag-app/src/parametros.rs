//! Parâmetros vivos de paralelismo e lote na GUI (ADR 0009): controles numéricos compactos no
//! painel "Controles" da página Início. Cada mudança vai ao agente por conexão própria e é
//! respondida na hora, mesmo com a curadoria rodando; o trabalho em curso obedece a partir do
//! próximo item.

use std::time::Duration;

use bancada_casca::egui;
use dag_core::ParametroVivo;

use crate::app::AppDag;

/// Intervalo entre consultas ao agente enquanto o painel está visível (mudanças feitas pela CLI
/// ou pelo MCP aparecem aqui).
const RECONSULTA_S: f64 = 5.0;

fn id_edicao(nome: &str) -> egui::Id {
    egui::Id::new(("parametro-edicao", nome.to_string()))
}

fn id_consulta() -> egui::Id {
    egui::Id::new("parametros-ultima-consulta")
}

/// Título curto do parâmetro para a grade (o nome técnico fica na dica).
#[must_use]
pub fn rotulo(nome: &str) -> &'static str {
    match nome {
        "scan.concorrencia" => "Varredura: threads de diretórios",
        "hash.max_discos" => "Hash: discos em paralelo",
        "hash.threads_por_disco" => "Hash: threads por disco",
        "max_discos_extracao" => "Livros: discos extraindo",
        "extracoes_por_dispositivo" => "Livros: extrações por disco",
        "ocr.paralelo" => "Livros: OCR em paralelo (0 = auto)",
        "ia.lote" => "IA: livros por lote",
        _ => "Parâmetro",
    }
}

/// Dica do controle: nome técnico, faixa, descrição e quando vale.
#[must_use]
pub fn dica(p: &ParametroVivo) -> String {
    format!(
        "{}\n{}\nFaixa: {} a {} (padrão {}). Vale {}.",
        p.nome,
        p.descricao,
        p.minimo,
        p.maximo,
        p.padrao,
        p.vigencia.rotulo()
    )
}

/// Controles numéricos dos parâmetros vivos, para o painel "Controles".
pub fn desenhar_parametros(ui: &mut egui::Ui, app: &mut AppDag) {
    let agora = ui.input(|i| i.time);
    let ultima: f64 = ui
        .data(|d| d.get_temp(id_consulta()))
        .unwrap_or(f64::NEG_INFINITY);
    if agora - ultima >= RECONSULTA_S {
        app.worker.consultar_parametros();
        ui.data_mut(|d| d.insert_temp(id_consulta(), agora));
        // O que o usuário digitou e o agente não confirmou não fica preso na tela.
        for p in app.worker.parametros() {
            ui.data_mut(|d| d.remove::<u32>(id_edicao(&p.nome)));
        }
    }
    ui.ctx()
        .request_repaint_after(Duration::from_secs_f64(RECONSULTA_S));

    ui.add_space(6.0);
    ui.strong("Paralelismo e lote");
    let atuais: Vec<ParametroVivo> = app.worker.parametros().to_vec();
    if atuais.is_empty() {
        ui.weak("Aguardando o agente informar os parâmetros…");
        return;
    }
    let bloqueio = app.motivo_sem_escrita_config();
    let mut enviar: Option<(String, u32)> = None;
    egui::Grid::new("inicio-parametros")
        .num_columns(2)
        .spacing([12.0, 4.0])
        .show(ui, |ui| {
            for p in &atuais {
                let id = id_edicao(&p.nome);
                let editado: Option<u32> = ui.data(|d| d.get_temp(id));
                if editado == Some(p.valor) {
                    ui.data_mut(|d| d.remove::<u32>(id));
                }
                let mut v = editado.unwrap_or(p.valor);
                ui.label(rotulo(&p.nome)).on_hover_text(dica(p));
                let r = ui
                    .add_enabled(
                        bloqueio.is_none(),
                        egui::DragValue::new(&mut v).range(p.minimo..=p.maximo),
                    )
                    .on_hover_text(dica(p));
                if r.changed() {
                    ui.data_mut(|d| d.insert_temp(id, v));
                }
                let terminou = r.drag_stopped() || r.lost_focus();
                if terminou && v != p.valor {
                    enviar = Some((p.nome.clone(), v));
                }
                ui.end_row();
            }
        });
    ui.weak("Valem na hora, no próximo item; o que já está em andamento termina.");
    if let Some((nome, v)) = enviar {
        app.worker.definir_parametro(&nome, v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn todo_parametro_tem_rotulo() {
        for d in dag_core::PARAMETROS {
            assert_ne!(rotulo(d.nome), "Parâmetro", "{}", d.nome);
        }
    }
}
