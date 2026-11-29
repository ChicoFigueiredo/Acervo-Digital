//! Divisor arrastável entre a lista (esquerda) e o painel (direita) das páginas de duas colunas
//! (Revisão, Duplicados, Duplicatas). A fração da largura da esquerda fica na memória do egui
//! (persistida quando o hospedeiro persiste a memória) e é sempre limitada a 15%-60%.

use bancada_casca::egui::{self, Context, CursorIcon, Id, Sense, Stroke, Ui, vec2};

/// Menor fração da largura para a lista.
pub const FRACAO_MINIMA: f32 = 0.15;
/// Maior fração da largura para a lista.
pub const FRACAO_MAXIMA: f32 = 0.60;
/// Largura da alça de arrasto, em pontos.
const LARGURA_ALCA: f32 = 7.0;

/// Limita a fração ao intervalo permitido; valor inválido (NaN, infinito) cai no `padrao`.
#[must_use]
pub fn limitar(fracao: f32, padrao: f32) -> f32 {
    if fracao.is_finite() {
        fracao.clamp(FRACAO_MINIMA, FRACAO_MAXIMA)
    } else {
        padrao.clamp(FRACAO_MINIMA, FRACAO_MAXIMA)
    }
}

/// Nova fração depois de arrastar `delta_x` pontos numa área de `largura_total`.
#[must_use]
pub fn fracao_apos_arrasto(atual: f32, delta_x: f32, largura_total: f32, padrao: f32) -> f32 {
    if largura_total <= 1.0 {
        return limitar(atual, padrao);
    }
    limitar(atual + delta_x / largura_total, padrao)
}

fn id_da(id: &str) -> Id {
    Id::new(("dag-divisor", id))
}

/// Fração guardada para o divisor `id` (ou `padrao`), já limitada.
#[must_use]
pub fn fracao(ctx: &Context, id: &str, padrao: f32) -> f32 {
    let guardada = ctx.data_mut(|d| d.get_persisted::<f32>(id_da(id)));
    limitar(guardada.unwrap_or(padrao), padrao)
}

/// Guarda a fração do divisor `id`.
pub fn guardar(ctx: &Context, id: &str, valor: f32, padrao: f32) {
    let v = limitar(valor, padrao);
    ctx.data_mut(|d| d.insert_persisted(id_da(id), v));
}

/// Desenha a alça fina de `altura` e devolve a fração (já guardada) depois do arrasto; duplo
/// clique volta ao `padrao`. `largura_total` é a largura do contêiner das duas colunas.
pub fn alca(ui: &mut Ui, id: &str, altura: f32, largura_total: f32, padrao: f32) -> f32 {
    let atual = fracao(ui.ctx(), id, padrao);
    let (rect, resp) = ui.allocate_exact_size(vec2(LARGURA_ALCA, altura), Sense::click_and_drag());
    let ativa = resp.hovered() || resp.dragged();
    if ativa {
        ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
    }
    let cor = if ativa {
        ui.visuals().widgets.hovered.bg_stroke.color
    } else {
        ui.visuals().widgets.noninteractive.bg_stroke.color
    };
    let x = rect.center().x;
    ui.painter().line_segment(
        [egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())],
        Stroke::new(if ativa { 2.0 } else { 1.0 }, cor),
    );
    let resp = resp.on_hover_text("Arraste para ajustar a largura; duplo clique restaura");
    let nova = if resp.double_clicked() {
        padrao
    } else if resp.dragged() {
        fracao_apos_arrasto(atual, resp.drag_delta().x, largura_total, padrao)
    } else {
        atual
    };
    if (nova - atual).abs() > f32::EPSILON {
        guardar(ui.ctx(), id, nova, padrao);
    }
    nova
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn fracao_e_limitada_entre_15_e_60_por_cento() {
        assert!((limitar(0.05, 0.3) - 0.15).abs() < 1e-6);
        assert!((limitar(0.9, 0.3) - 0.60).abs() < 1e-6);
        assert!((limitar(0.33, 0.3) - 0.33).abs() < 1e-6);
        assert!((limitar(f32::NAN, 0.3) - 0.3).abs() < 1e-6);
        assert!((limitar(f32::INFINITY, 0.7) - 0.60).abs() < 1e-6);
    }

    #[test]
    fn arrastar_move_a_fracao_proporcional_a_largura_e_respeita_os_limites() {
        let f = fracao_apos_arrasto(0.30, 100.0, 1000.0, 0.3);
        assert!((f - 0.40).abs() < 1e-6);
        assert!((fracao_apos_arrasto(0.30, 10_000.0, 1000.0, 0.3) - 0.60).abs() < 1e-6);
        assert!((fracao_apos_arrasto(0.30, -10_000.0, 1000.0, 0.3) - 0.15).abs() < 1e-6);
        assert!((fracao_apos_arrasto(0.30, 50.0, 0.0, 0.3) - 0.30).abs() < 1e-6);
    }

    #[test]
    fn fracao_guardada_volta_limitada() {
        let ctx = Context::default();
        assert!((fracao(&ctx, "x", 0.3) - 0.3).abs() < 1e-6);
        guardar(&ctx, "x", 0.45, 0.3);
        assert!((fracao(&ctx, "x", 0.3) - 0.45).abs() < 1e-6);
        guardar(&ctx, "x", 5.0, 0.3);
        assert!((fracao(&ctx, "x", 0.3) - 0.60).abs() < 1e-6);
    }
}
