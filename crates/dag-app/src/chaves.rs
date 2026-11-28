//! Chaves do agente na GUI (ADR 0009): três alternâncias no Ribbon (Início > Controles), um
//! segmento por Chave na barra de status e o painel colorido da página Início.
//!
//! Cores pelo Tom da casca: verde (Sucesso) rodando, cinza (Neutro) pausada pelo usuário, âmbar
//! (Aviso) Autopausa e vermelho (Perigo) erro. O tom nunca é o único sinal: o texto diz o estado.

use bancada_casca::egui;
use bancada_casca::{SegmentoStatus, Tom};
use dag_core::{Chave, EstadoChave, StatusChave};

use crate::app::AppDag;

/// Id da Ação do Ribbon de cada Chave.
#[must_use]
pub fn id_da_acao(chave: Chave) -> &'static str {
    match chave {
        Chave::Varredura => "controle.varredura",
        Chave::LeituraDeLivros => "controle.leitura",
        Chave::Ia => "controle.ia",
    }
}

/// A Chave de uma Ação do Ribbon, se o id for de uma.
#[must_use]
pub fn chave_da_acao(id: &str) -> Option<Chave> {
    Chave::TODAS.into_iter().find(|c| id_da_acao(*c) == id)
}

/// Tom do estado: verde, cinza, âmbar, vermelho.
#[must_use]
pub fn tom_do_estado(e: &EstadoChave) -> Tom {
    match e {
        EstadoChave::Rodando => Tom::Sucesso,
        EstadoChave::PausadaPeloUsuario => Tom::Neutro,
        EstadoChave::Autopausa { .. } => Tom::Aviso,
        EstadoChave::Erro { .. } => Tom::Perigo,
    }
}

/// Cor do texto para o tom (a mesma família de `cor_do_tom` das páginas; o cinza é o do texto
/// fraco).
#[must_use]
pub fn cor_do_estado(ui: &egui::Ui, e: &EstadoChave) -> egui::Color32 {
    match tom_do_estado(e) {
        Tom::Sucesso => egui::Color32::from_rgb(76, 175, 80),
        Tom::Aviso => ui.visuals().warn_fg_color,
        Tom::Perigo => ui.visuals().error_fg_color,
        Tom::Neutro | Tom::Info => ui.visuals().weak_text_color(),
    }
}

/// "rodando", "pausada pelo usuário", "autopausa: motivo"...
#[must_use]
pub fn texto_do_estado(e: &EstadoChave) -> String {
    match e.motivo() {
        Some(m) => format!("{}: {m}", e.rotulo()),
        None => e.rotulo().to_string(),
    }
}

/// O que a Chave controla e o que o clique faz (dica do Ribbon e da barra de status).
#[must_use]
pub fn dica_da_chave(s: &StatusChave) -> String {
    let o_que = match s.chave {
        Chave::Varredura => "Full Scan, Fast Scan, hash, contêineres e a abertura do agente",
        Chave::LeituraDeLivros => "extração e OCR da curadoria de livros",
        Chave::Ia => {
            "análise dos livros pela IA local (o que for lido enquanto estiver pausada fica aguardando a IA)"
        }
    };
    let acao = if s.estado.rodando() {
        "Clique para pausar. Nada é cancelado: o trabalho espera e segue ao religar."
    } else {
        "Clique para ligar."
    };
    format!("{o_que}\nEstado: {}\n{acao}", texto_do_estado(&s.estado))
}

impl AppDag {
    /// Estado de uma Chave, quando o agente já informou.
    #[must_use]
    pub fn estado_da_chave(&self, chave: Chave) -> Option<&EstadoChave> {
        self.worker
            .chaves()
            .iter()
            .find(|s| s.chave == chave)
            .map(|s| &s.estado)
    }

    /// Liga a Chave se estava desligada e vice-versa (clique do Ribbon ou do painel).
    pub fn alternar_chave(&mut self, chave: Chave) {
        if let Some(m) = self.motivo_sem_escrita_config() {
            self.notificar("Controles", Tom::Aviso, m);
            return;
        }
        let ligada = self.estado_da_chave(chave).is_some_and(|e| !e.rodando());
        self.worker.definir_chave(chave, ligada);
    }

    /// Por que as alternâncias estão desabilitadas, se estão.
    #[must_use]
    pub fn motivo_chave_desabilitada(&self, chave: Chave) -> Option<String> {
        if let Some(m) = self.motivo_sem_escrita_config() {
            return Some(m.to_string());
        }
        self.estado_da_chave(chave)
            .is_none()
            .then(|| "Aguardando o agente informar o estado das Chaves".to_string())
    }

    /// Um segmento da barra de status por Chave.
    #[must_use]
    pub fn segmentos_das_chaves(&self) -> Vec<SegmentoStatus> {
        self.worker
            .chaves()
            .iter()
            .map(|s| {
                SegmentoStatus::novo(
                    format!("chave.{}", s.chave.nome()),
                    format!("{}: {}", s.chave.rotulo(), s.estado.rotulo()),
                )
                .tom(tom_do_estado(&s.estado))
                .dica(dica_da_chave(s))
            })
            .collect()
    }

    /// O agente informou as Chaves: avisa quando uma entrou em Autopausa ou em erro.
    pub fn chaves_atualizadas(&mut self, novas: &[StatusChave]) {
        let mut avisos = Vec::new();
        for n in novas {
            let antes = self.chaves_vistas.iter().find(|a| a.chave == n.chave);
            if antes.is_some_and(|a| a.estado == n.estado) {
                continue;
            }
            match &n.estado {
                EstadoChave::Autopausa { motivo } => avisos.push((
                    Tom::Aviso,
                    format!("{} em autopausa: {motivo}", n.chave.rotulo()),
                )),
                EstadoChave::Erro { motivo } => avisos.push((
                    Tom::Perigo,
                    format!("{} com erro: {motivo}", n.chave.rotulo()),
                )),
                _ => {}
            }
        }
        self.chaves_vistas = novas.to_vec();
        for (tom, texto) in avisos {
            self.notificar("Controles", tom, texto);
        }
    }
}

/// Painel "Controles" da página Início: uma linha por Chave, colorida pelo estado.
pub fn desenhar_controles(ui: &mut egui::Ui, app: &mut AppDag) {
    ui.strong("Controles do agente");
    let estados: Vec<StatusChave> = app.worker.chaves().to_vec();
    if estados.is_empty() {
        ui.weak("Aguardando o agente informar o estado das Chaves…");
        return;
    }
    let mut alternar = None;
    for s in &estados {
        ui.horizontal(|ui| {
            ui.colored_label(cor_do_estado(ui, &s.estado), "●");
            ui.label(format!("{}:", s.chave.rotulo()));
            ui.colored_label(cor_do_estado(ui, &s.estado), texto_do_estado(&s.estado));
            let rotulo = if s.estado.rodando() {
                "Pausar"
            } else {
                "Ligar"
            };
            let b = ui
                .add_enabled(
                    app.motivo_chave_desabilitada(s.chave).is_none(),
                    egui::Button::new(rotulo),
                )
                .on_hover_text(dica_da_chave(s));
            if b.clicked() {
                alternar = Some(s.chave);
            }
        });
    }
    if let Some(c) = alternar {
        app.alternar_chave(c);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_das_acoes_ida_e_volta() {
        for c in Chave::TODAS {
            assert_eq!(chave_da_acao(id_da_acao(c)), Some(c));
        }
        assert_eq!(chave_da_acao("varredura.pausar"), None);
    }

    #[test]
    fn tons_por_estado() {
        assert_eq!(tom_do_estado(&EstadoChave::Rodando), Tom::Sucesso);
        assert_eq!(tom_do_estado(&EstadoChave::PausadaPeloUsuario), Tom::Neutro);
        let a = EstadoChave::Autopausa { motivo: "x".into() };
        assert_eq!(tom_do_estado(&a), Tom::Aviso);
        assert_eq!(texto_do_estado(&a), "autopausa: x");
        assert_eq!(
            tom_do_estado(&EstadoChave::Erro { motivo: "y".into() }),
            Tom::Perigo
        );
    }

    #[test]
    fn dica_traz_o_motivo_da_autopausa() {
        let s = StatusChave {
            chave: Chave::Ia,
            estado: EstadoChave::Autopausa {
                motivo: "abaixo de 20 tokens/s".into(),
            },
        };
        let d = dica_da_chave(&s);
        assert!(d.contains("abaixo de 20 tokens/s"), "{d}");
        assert!(d.contains("Clique para ligar"), "{d}");
    }
}
