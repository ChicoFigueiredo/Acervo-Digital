//! Visão Geral: progresso global da curadoria e linha da Sessão de Curadoria (ritmo por hora,
//! estimativa de término e estado). Os textos e as contas ficam em funções puras, testáveis.

use bancada_casca::egui;
use dag_core::painel::{duracao_curta, eta_texto};
use dag_core::{ContagemFila, SessaoCuradoria};

use crate::formato::{inteiro_pt_br, percentual};

/// Quantas horas de ritmo a Visão Geral pede ao agente e desenha.
pub const HORAS_DO_GRAFICO: u32 = 24;

fn natural(n: i64) -> u64 {
    u64::try_from(n).unwrap_or(0)
}

/// Total da fila de curadoria: tudo o que já entrou nela, em qualquer estado.
#[must_use]
pub fn total_da_fila(c: &ContagemFila) -> i64 {
    c.pendentes + c.em_andamento + c.concluidos + c.falhos + c.excecoes + c.aguardando_ia
}

/// Fração concluída da fila inteira (0 a 1); `None` com a fila vazia.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn fracao_global(c: &ContagemFila) -> Option<f32> {
    let total = total_da_fila(c);
    (total > 0).then(|| (c.concluidos.max(0) as f64 / total as f64).clamp(0.0, 1.0) as f32)
}

/// `9.225 de 233.012 concluídos (4,0%)`.
#[must_use]
pub fn texto_global(c: &ContagemFila) -> String {
    let total = total_da_fila(c);
    let pct = fracao_global(c).map(|f| f64::from(f) * 100.0);
    format!(
        "{} de {} concluídos ({})",
        inteiro_pt_br(natural(c.concluidos)),
        inteiro_pt_br(natural(total)),
        percentual(pct)
    )
}

/// `310 itens/h` ou `—`.
#[must_use]
pub fn ritmo(por_hora: Option<f64>) -> String {
    dag_core::formato::ritmo_texto(por_hora)
}

/// `última hora: 310 itens/h · média da sessão: 280 itens/h`.
#[must_use]
pub fn texto_ritmo(s: &SessaoCuradoria) -> String {
    format!(
        "última hora: {} · média da sessão: {}",
        ritmo(s.ritmo_ultima_hora()),
        ritmo(s.ritmo_medio_por_hora())
    )
}

/// `término estimado em 7h 12min`; sem ritmo, `estimando…`; sessão fechada, vazio.
#[must_use]
pub fn texto_eta(s: &SessaoCuradoria) -> String {
    if !s.aberta() {
        return String::new();
    }
    match s.eta_seg() {
        Some(0) => "fila esvaziada".to_owned(),
        Some(e) => format!("término estimado em {}", duracao_curta(natural(e))),
        None => eta_texto(None),
    }
}

/// A linha da sessão: `Sessão desde 29/11 14:03 · 1.234 concluídos · última hora: ... ·
/// término estimado em ... · rodando`. `inicio_local` já vem formatado no fuso do usuário.
#[must_use]
pub fn linha_sessao(s: &SessaoCuradoria, inicio_local: &str) -> String {
    let mut partes = vec![
        format!("Sessão desde {inicio_local}"),
        format!(
            "{} concluídos na sessão",
            inteiro_pt_br(natural(s.contadores.concluidos))
        ),
        texto_ritmo(s),
    ];
    let eta = texto_eta(s);
    if !eta.is_empty() {
        partes.push(eta);
    }
    partes.push(s.estado_texto());
    partes.join(" · ")
}

/// Itens processados em cada uma das últimas `n` horas cheias, até a hora de `agora` (a última
/// barra é a hora corrente). Horas sem atividade valem zero.
#[must_use]
pub fn barras_do_ritmo(s: &SessaoCuradoria, n: usize) -> Vec<i64> {
    let fim = s.fechada_em.unwrap_or(s.agora);
    let atual = fim - fim.rem_euclid(3600);
    (0..n)
        .rev()
        .map(|atras| {
            let hora = atual - i64::try_from(atras).unwrap_or(0) * 3600;
            s.horas.iter().find(|h| h.hora == hora).map_or(0, |h| {
                h.contadores.concluidos + h.contadores.excecoes + h.contadores.falhas
            })
        })
        .collect()
}

/// Data e hora no fuso local (`29/11 14:03`). O Rust padrão não conhece o fuso, então pergunta
/// ao `date` do sistema; sem ele, devolve UTC marcado.
#[must_use]
pub fn data_hora_local(segundos: i64) -> String {
    use std::sync::Mutex;
    static CACHE: Mutex<Option<(i64, String)>> = Mutex::new(None);
    if let Ok(g) = CACHE.lock()
        && let Some((t, txt)) = g.as_ref()
        && *t == segundos
    {
        return txt.clone();
    }
    let texto = std::process::Command::new("date")
        .arg("-d")
        .arg(format!("@{segundos}"))
        .arg("+%d/%m %H:%M")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| format!("{} UTC", dag_core::formato::data_hora_utc(segundos)));
    if let Ok(mut g) = CACHE.lock() {
        *g = Some((segundos, texto.clone()));
    }
    texto
}

/// Gráfico de barras minúsculo do ritmo por hora (uma barra por hora, a última é a corrente).
pub fn desenhar_ritmo(ui: &mut egui::Ui, barras: &[i64]) {
    let maximo = barras.iter().copied().max().unwrap_or(0);
    let (resp, pintor) = ui.allocate_painter(
        egui::vec2(barras.len() as f32 * 6.0, 28.0),
        egui::Sense::hover(),
    );
    if maximo <= 0 {
        return;
    }
    let cor = ui.visuals().selection.bg_fill;
    let ret = resp.rect;
    for (i, &v) in barras.iter().enumerate() {
        if v <= 0 {
            continue;
        }
        let altura = (v as f32 / maximo as f32 * ret.height()).max(1.5);
        let x = ret.left() + i as f32 * 6.0;
        pintor.rect_filled(
            egui::Rect::from_min_max(
                egui::pos2(x + 1.0, ret.bottom() - altura),
                egui::pos2(x + 5.0, ret.bottom()),
            ),
            0.0,
            cor,
        );
    }
    resp.on_hover_text(format!(
        "Itens por hora nas últimas {} horas (pico: {})",
        barras.len(),
        inteiro_pt_br(natural(maximo))
    ));
}

#[cfg(test)]
mod testes {
    use super::*;
    use dag_core::{ContadoresSessao, HoraSessao, MotivoPausaSessao, PausaSessao};

    fn fila(c: i64, p: i64) -> ContagemFila {
        ContagemFila {
            concluidos: c,
            pendentes: p,
            ..Default::default()
        }
    }

    fn sessao() -> SessaoCuradoria {
        let hora = |h: i64, n: i64| HoraSessao {
            hora: h,
            contadores: ContadoresSessao {
                concluidos: n,
                ..Default::default()
            },
        };
        SessaoCuradoria {
            id: 1,
            aberta_em: 36_000,
            fechada_em: None,
            desfecho: None,
            fila_inicial: 1000,
            contadores: ContadoresSessao {
                concluidos: 450,
                ..Default::default()
            },
            pausas: vec![],
            horas: vec![hora(39_600, 250), hora(43_200, 200)],
            agora: 43_200 + 1800,
            fila: fila(450, 550),
        }
    }

    #[test]
    fn barra_global_mostra_concluidos_sobre_o_total_com_percentual() {
        let c = fila(9_225, 223_787);
        assert_eq!(texto_global(&c), "9.225 de 233.012 concluídos (4,0%)");
        let f = fracao_global(&c).unwrap();
        assert!((f - 0.0396).abs() < 0.001, "{f}");
        assert_eq!(fracao_global(&ContagemFila::default()), None);
    }

    #[test]
    fn ritmo_e_eta_em_texto() {
        let s = sessao();
        // 2,5 h de trabalho (36000 a 45000), 450 itens: média de 180 itens/h; a última hora
        // soma 200 + 250 * 0,5 = 325 itens.
        assert_eq!(ritmo(None), "—");
        assert_eq!(ritmo(Some(1234.4)), "1.234 itens/h");
        let t = texto_ritmo(&s);
        assert!(t.contains("última hora: 325 itens/h"), "{t}");
        assert!(t.contains("média da sessão: 180 itens/h"), "{t}");
        // 550 restantes a 325 itens/h: 1,69 h = 1h 41min.
        assert_eq!(texto_eta(&s), "término estimado em 1h 41min");
    }

    #[test]
    fn eta_sem_ritmo_estima_e_sessao_fechada_nao_tem() {
        let mut s = sessao();
        s.horas.clear();
        s.contadores = ContadoresSessao::default();
        assert_eq!(texto_eta(&s), "estimando…");
        s.fechada_em = Some(s.agora);
        s.desfecho = Some(dag_core::DesfechoSessao::Cancelada);
        assert_eq!(texto_eta(&s), "");
    }

    #[test]
    fn linha_da_sessao_junta_inicio_contagem_ritmo_eta_e_estado() {
        let mut s = sessao();
        let l = linha_sessao(&s, "29/11 14:03");
        assert!(l.starts_with("Sessão desde 29/11 14:03 · 450 concluídos na sessão · última hora"));
        assert!(l.ends_with("rodando"), "{l}");
        s.pausas.push(PausaSessao {
            motivo: MotivoPausaSessao::Autopausa,
            detalhe: Some("IA lenta".into()),
            inicio: s.agora,
            fim: None,
        });
        assert!(linha_sessao(&s, "x").ends_with("pausada: autopausa (IA lenta)"));
    }

    #[test]
    fn barras_cobrem_as_ultimas_horas_com_zero_onde_nao_houve_trabalho() {
        let s = sessao();
        assert_eq!(barras_do_ritmo(&s, 4), vec![0, 0, 250, 200]);
        assert_eq!(barras_do_ritmo(&s, 1), vec![200]);
    }
}
