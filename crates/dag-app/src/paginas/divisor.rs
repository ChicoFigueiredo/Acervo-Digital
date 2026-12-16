//! Divisor arrastável entre a lista (esquerda) e o painel (direita) das páginas de duas colunas
//! (Revisão, Duplicados, Duplicatas); a Revisão ainda tem um segundo divisor, para a
//! visualização ao lado. A fração da largura da esquerda fica na memória do egui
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
    limitar_entre(fracao, padrao, FRACAO_MINIMA, FRACAO_MAXIMA)
}

/// Como [`limitar`], com o intervalo `[minimo, maximo]` dado (um `maximo` abaixo do `minimo`
/// vale o `minimo`).
#[must_use]
pub fn limitar_entre(fracao: f32, padrao: f32, minimo: f32, maximo: f32) -> f32 {
    let maximo = maximo.max(minimo);
    if fracao.is_finite() {
        fracao.clamp(minimo, maximo)
    } else {
        padrao.clamp(minimo, maximo)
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

/// Como [`fracao`], com limites próprios (divisores que não são o da lista).
#[must_use]
pub fn fracao_entre(ctx: &Context, id: &str, padrao: f32, minimo: f32, maximo: f32) -> f32 {
    let guardada = ctx.data_mut(|d| d.get_persisted::<f32>(id_da(id)));
    limitar_entre(guardada.unwrap_or(padrao), padrao, minimo, maximo)
}

/// Desenha a alça fina de `altura` e devolve a fração (já guardada) depois do arrasto; duplo
/// clique volta ao `padrao`. `largura_total` é a largura do contêiner das duas colunas.
pub fn alca(ui: &mut Ui, id: &str, altura: f32, largura_total: f32, padrao: f32) -> f32 {
    alca_entre(
        ui,
        id,
        altura,
        largura_total,
        (padrao, FRACAO_MINIMA, FRACAO_MAXIMA),
        false,
    )
}

/// Alça com limites próprios `(padrao, minimo, maximo)` da fração. Com `inverter`, arrastar para
/// a direita diminui a fração (a alça fica à esquerda da coluna que ela dimensiona).
pub fn alca_entre(
    ui: &mut Ui,
    id: &str,
    altura: f32,
    largura_total: f32,
    (padrao, minimo, maximo): (f32, f32, f32),
    inverter: bool,
) -> f32 {
    let atual = fracao_entre(ui.ctx(), id, padrao, minimo, maximo);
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
        limitar_entre(padrao, padrao, minimo, maximo)
    } else if resp.dragged() && largura_total > 1.0 {
        let delta = if inverter {
            -resp.drag_delta().x
        } else {
            resp.drag_delta().x
        };
        limitar_entre(atual + delta / largura_total, padrao, minimo, maximo)
    } else {
        atual
    };
    if (nova - atual).abs() > f32::EPSILON {
        ui.ctx().data_mut(|d| d.insert_persisted(id_da(id), nova));
    }
    nova
}

// ------------------------------------------------------------------ três colunas (Revisão)

/// Largura mínima da lista de arquivos, em pontos.
pub const LISTA_MINIMA: f32 = 220.0;
/// Largura mínima do painel do meio (Campos e Cópias), em pontos.
pub const MEIO_MINIMO: f32 = 520.0;
/// Largura mínima da visualização ao lado, em pontos.
pub const PREVIA_MINIMA: f32 = 260.0;
/// Menor largura total em que a visualização cabe ao lado; abaixo dela volta a ser uma aba.
pub const LARGURA_PARA_PREVIA_AO_LADO: f32 = LISTA_MINIMA + MEIO_MINIMO + PREVIA_MINIMA + 120.0;

/// Larguras das três colunas, em pontos.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tres {
    pub lista: f32,
    pub meio: f32,
    pub previa: f32,
}

/// A visualização cabe ao lado (e o usuário não a escondeu) numa área de `largura_total`?
#[must_use]
pub fn previa_ao_lado(largura_total: f32, escondida: bool) -> bool {
    !escondida && largura_total >= LARGURA_PARA_PREVIA_AO_LADO
}

/// Parte útil da largura: sem as duas alças e os espaços entre as quatro peças.
#[must_use]
pub fn largura_util(largura_total: f32, espaco: f32) -> f32 {
    (largura_total - 2.0 * LARGURA_ALCA - 4.0 * espaco).max(0.0)
}

/// Divide a largura útil em lista, meio e visualização pelas frações guardadas (da largura
/// total). O meio nunca fica abaixo de [`MEIO_MINIMO`]: o que faltar sai primeiro da
/// visualização e depois da lista, até os respectivos mínimos.
#[must_use]
pub fn dividir_em_tres(largura_total: f32, util: f32, f_lista: f32, f_previa: f32) -> Tres {
    let mut lista = (largura_total * f_lista).max(LISTA_MINIMA);
    let mut previa = (largura_total * f_previa).max(PREVIA_MINIMA);
    let falta = lista + previa + MEIO_MINIMO - util;
    if falta > 0.0 {
        let da_previa = falta.min(previa - PREVIA_MINIMA);
        previa -= da_previa;
        lista = (lista - (falta - da_previa)).max(LISTA_MINIMA);
    }
    Tres {
        lista,
        meio: (util - lista - previa).max(0.0),
        previa,
    }
}

/// Fração máxima da lista dado o que a visualização ocupa (o meio mantém [`MEIO_MINIMO`]).
#[must_use]
pub fn maximo_da_lista(largura_total: f32, util: f32, previa: f32) -> f32 {
    if largura_total <= 1.0 {
        return FRACAO_MAXIMA;
    }
    ((util - MEIO_MINIMO - previa) / largura_total).clamp(LISTA_MINIMA / largura_total, 0.45)
}

/// Fração máxima da visualização dada a largura da lista.
#[must_use]
pub fn maximo_da_previa(largura_total: f32, util: f32, lista: f32) -> f32 {
    if largura_total <= 1.0 {
        return 0.5;
    }
    ((util - MEIO_MINIMO - lista) / largura_total).clamp(PREVIA_MINIMA / largura_total, 0.5)
}

/// A visualização lateral foi escondida pelo usuário? (guardado junto com os divisores)
#[must_use]
pub fn previa_escondida(ctx: &Context, id: &str) -> bool {
    ctx.data_mut(|d| d.get_persisted::<bool>(id_da(id)))
        .unwrap_or(false)
}

/// Guarda se a visualização lateral está escondida.
pub fn esconder_previa(ctx: &Context, id: &str, escondida: bool) {
    ctx.data_mut(|d| d.insert_persisted(id_da(id), escondida));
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
    fn previa_so_cabe_ao_lado_em_janela_larga_e_se_nao_escondida() {
        assert!(previa_ao_lado(1400.0, false));
        assert!(!previa_ao_lado(1400.0, true));
        assert!(!previa_ao_lado(LARGURA_PARA_PREVIA_AO_LADO - 1.0, false));
        assert!(previa_ao_lado(LARGURA_PARA_PREVIA_AO_LADO, false));
    }

    #[test]
    fn tres_colunas_somam_o_util_e_respeitam_os_minimos() {
        let espaco = 8.0;
        for total in [LARGURA_PARA_PREVIA_AO_LADO, 1200.0, 1600.0, 2400.0] {
            let util = largura_util(total, espaco);
            for (fl, fp) in [
                (0.15, 0.20),
                (0.30, 0.30),
                (0.45, 0.50),
                (0.60, 0.50),
                (0.01, 0.01),
            ] {
                let t = dividir_em_tres(total, util, fl, fp);
                assert!(t.lista >= LISTA_MINIMA - 0.01, "{total} {fl} {fp}: {t:?}");
                assert!(t.previa >= PREVIA_MINIMA - 0.01, "{total} {fl} {fp}: {t:?}");
                assert!(t.meio >= MEIO_MINIMO - 0.01, "{total} {fl} {fp}: {t:?}");
                assert!((t.lista + t.meio + t.previa - util).abs() < 0.01);
            }
        }
    }

    #[test]
    fn faltando_espaco_a_previa_cede_primeiro_e_depois_a_lista() {
        let total = 1100.0;
        let util = largura_util(total, 8.0);
        let t = dividir_em_tres(total, util, 0.30, 0.50);
        assert!((t.meio - MEIO_MINIMO).abs() < 0.01, "{t:?}");
        assert!(t.previa < 0.50 * total);
        assert!(t.lista >= LISTA_MINIMA);
    }

    #[test]
    fn maximos_deixam_o_meio_com_o_minimo() {
        let total = 1500.0;
        let util = largura_util(total, 8.0);
        let max_lista = maximo_da_lista(total, util, 400.0);
        assert!((max_lista * total + 400.0 + MEIO_MINIMO - util).abs() < 0.5);
        let max_previa = maximo_da_previa(total, util, 300.0);
        assert!(max_previa <= 0.5 && max_previa >= PREVIA_MINIMA / total);
        // Janela degenerada não dá NaN nem pânico.
        assert!(maximo_da_lista(0.0, 0.0, 0.0).is_finite());
        assert!(maximo_da_previa(0.0, 0.0, 0.0).is_finite());
    }

    #[test]
    fn esconder_previa_persiste_no_contexto() {
        let ctx = Context::default();
        assert!(!previa_escondida(&ctx, "p"));
        esconder_previa(&ctx, "p", true);
        assert!(previa_escondida(&ctx, "p"));
        esconder_previa(&ctx, "p", false);
        assert!(!previa_escondida(&ctx, "p"));
    }

    #[test]
    fn limites_proprios_valem_tambem_para_o_padrao_invalido() {
        assert!((limitar_entre(0.9, 0.3, 0.2, 0.5) - 0.5).abs() < 1e-6);
        assert!((limitar_entre(f32::NAN, 0.9, 0.2, 0.5) - 0.5).abs() < 1e-6);
        // Máximo abaixo do mínimo: vale o mínimo.
        assert!((limitar_entre(0.3, 0.3, 0.4, 0.1) - 0.4).abs() < 1e-6);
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
