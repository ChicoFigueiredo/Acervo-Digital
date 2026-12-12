//! Biblioteca > Modelos IA: a IA (local em loopback, ou o IA Hub na rede privada da Tailscale) e o
//! OCR. Lê e define a parte `ia` e `ocr` da configuração da Curadoria. A IA começa desligada e
//! no modo direto; um endpoint fora do loopback (ou, no Hub, fora da Tailscale) é recusado (aqui e
//! pelo agente). As chaves do Hub nunca passam por aqui: só o NOME da variável de ambiente.

use bancada_casca::egui;
use dag_core::{ConfigBiblioteca, ModoHub, ProvedorIa};

use super::configuracoes::{Edicao, rodape, salvar, texto_opcional, validar};
use super::{Consulta, acao, estado_da_consulta, quadro};
use crate::app::AppDag;
use crate::paginas::{DefGrupo, DefPagina, cabecalho};

pub static PAGINA: DefPagina = DefPagina {
    id: "biblioteca-modelos-ia",
    rotulo: "Modelos IA",
    keytip: "O",
    icone: "modelos",
    grupos: &[DefGrupo {
        id: "biblioteca.modelos_ia",
        rotulo: "Modelos IA",
        acoes: &[acao(
            "biblioteca.ia_recarregar",
            "Recarregar modelos",
            "Descarta o que você digitou e relê a configuração da IA e do OCR",
        )],
    }],
    resumo: "IA local em loopback ou IA Hub na Tailscale (desligada por padrão), modelos primário e secundário e OCR.",
    desenhar,
};

const CHAVES: [&str; 2] = ["ia", "ocr"];

#[derive(Debug, Default)]
pub struct Ui {
    pub ed: Edicao,
}

impl Ui {
    pub fn carregar(&mut self, c: &ConfigBiblioteca) {
        self.ed.carregar(c);
    }
}

fn desenhar(ui: &mut egui::Ui, app: &mut AppDag) {
    cabecalho(ui, &PAGINA);
    app.bib_quadro(ui.ctx());
    app.bib_carregar(&[Consulta::Config]);
    estado_da_consulta(ui, &app.biblioteca, Consulta::Config);
    if app.biblioteca.config.is_none() {
        return;
    }
    let mut ed = std::mem::take(&mut app.biblioteca.ia.ed);
    quadro(ui, "IA", |ui| {
        ui.checkbox(&mut ed.cfg.ia.ativa, "Usar a IA no processamento");
        ui.weak(if ed.cfg.ia.ativa {
            "Ligada: o processamento pode consultar os modelos abaixo (Visão Geral > Processar)."
        } else {
            "Desligada: o DAG usa só extração e regras determinísticas."
        });
        ui.horizontal(|ui| {
            ui.label("Provedor");
            ui.selectable_value(
                &mut ed.cfg.ia.provedor,
                ProvedorIa::Direto,
                "Direto (Ollama local)",
            );
            ui.selectable_value(
                &mut ed.cfg.ia.provedor,
                ProvedorIa::Hub,
                "IA Hub (Tailscale)",
            );
        });
        ui.weak(match ed.cfg.ia.provedor {
            ProvedorIa::Direto => {
                "Direto: o texto dos livros só vai para o Ollama/llama-server desta máquina."
            }
            ProvedorIa::Hub => {
                "IA Hub: o texto dos livros vai ao Hub na rede privada da Tailscale, nunca à \
                 nuvem (Transbordo proibido). Rollback: volte para Direto e salve."
            }
        });
        egui::Grid::new("bib-ia-campos")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                ui.label("Endpoint direto (somente loopback)");
                ui.add(
                    egui::TextEdit::singleline(&mut ed.cfg.ia.endpoint)
                        .hint_text("http://127.0.0.1:11434")
                        .desired_width(340.0),
                );
                ui.end_row();
                ui.label("Modelo primário");
                ui.add(
                    egui::TextEdit::singleline(&mut ed.cfg.ia.modelo_primario)
                        .hint_text("gemma3:12b")
                        .desired_width(340.0),
                );
                ui.end_row();
                ui.label("Modelo secundário (segundo parecer)");
                texto_opcional(ui, &mut ed.cfg.ia.modelo_secundario, "opcional", 340.0);
                ui.end_row();
                ui.label("Usar visão (capa e páginas)");
                ui.checkbox(&mut ed.cfg.ia.usar_visao, "");
                ui.end_row();
                ui.label("Tempo limite por consulta (s)");
                ui.add(egui::DragValue::new(&mut ed.cfg.ia.timeout_s).range(5..=3600));
                ui.end_row();
            });
        ui.weak(
            "O modelo secundário só é consultado quando o primário tem confiança baixa ou os dois \
             divergem; a evidência (página e trecho) continua obrigatória.",
        );
    });
    ui.add_space(6.0);
    if ed.cfg.ia.provedor == ProvedorIa::Hub {
        quadro(ui, "IA Hub", |ui| {
            egui::Grid::new("bib-hub-campos")
                .num_columns(2)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Domínio da tailnet");
                    ui.add(
                        egui::TextEdit::singleline(&mut ed.cfg.ia.hub.dominio_tailnet)
                            .hint_text("tailaf0880.ts.net")
                            .desired_width(340.0),
                    );
                    ui.end_row();
                    ui.label("Endereço síncrono (LiteLLM)");
                    ui.add(
                        egui::TextEdit::singleline(&mut ed.cfg.ia.hub.url_sincrono)
                            .hint_text("http://cerebro.tailaf0880.ts.net:4000/v1")
                            .desired_width(340.0),
                    );
                    ui.end_row();
                    ui.label("Endereço dos jobs (miolo)");
                    ui.add(
                        egui::TextEdit::singleline(&mut ed.cfg.ia.hub.url_jobs)
                            .hint_text("http://cerebro.tailaf0880.ts.net:8010")
                            .desired_width(340.0),
                    );
                    ui.end_row();
                    ui.label("Modo");
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut ed.cfg.ia.hub.modo, ModoHub::Sincrono, "Síncrono");
                        ui.selectable_value(&mut ed.cfg.ia.hub.modo, ModoHub::Jobs, "Jobs (lotes)");
                    });
                    ui.end_row();
                    ui.label("Capacidade primária");
                    ui.add(
                        egui::TextEdit::singleline(&mut ed.cfg.ia.hub.modelo_primario)
                            .hint_text("llm-rapido")
                            .desired_width(340.0),
                    );
                    ui.end_row();
                    ui.label("Capacidade secundária");
                    texto_opcional(
                        ui,
                        &mut ed.cfg.ia.hub.modelo_secundario,
                        "opcional (llm-forte)",
                        340.0,
                    );
                    ui.end_row();
                    ui.label("Variável da chave síncrona");
                    ui.add(
                        egui::TextEdit::singleline(&mut ed.cfg.ia.hub.chave_env)
                            .hint_text("IA_HUB_CHAVE")
                            .desired_width(340.0),
                    );
                    ui.end_row();
                    ui.label("Variável da chave dos jobs");
                    ui.add(
                        egui::TextEdit::singleline(&mut ed.cfg.ia.hub.chave_jobs_env)
                            .hint_text("IA_HUB_CHAVE_JOBS")
                            .desired_width(340.0),
                    );
                    ui.end_row();
                    ui.label("Espera máxima por job (s)");
                    ui.add(
                        egui::DragValue::new(&mut ed.cfg.ia.hub.espera_jobs_s).range(30..=86_400),
                    );
                    ui.end_row();
                });
            ui.weak(
                "As chaves ficam em variáveis de ambiente do agente (veja docs/IA-HUB.md): aqui \
                 vai só o nome da variável. Sem a chave, a IA fica indisponível e o \
                 processamento segue só com a extração. O Hub não tem Capacidade de visão: a \
                 passada de visão fica desligada nesse modo.",
            );
        });
        ui.add_space(6.0);
    }
    quadro(ui, "OCR dos PDFs digitalizados", |ui| {
        ui.checkbox(
            &mut ed.cfg.ocr.ativo,
            "Fazer OCR quando o PDF não tem texto",
        );
        egui::Grid::new("bib-ocr-campos")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                ui.label("Idiomas (códigos do Tesseract, separados por vírgula)");
                ui.add(egui::TextEdit::singleline(&mut ed.idiomas).desired_width(200.0));
                ui.end_row();
                ui.label("Resolução (DPI)");
                ui.add(egui::DragValue::new(&mut ed.cfg.ocr.dpi).range(72..=1200));
                ui.end_row();
                ui.label("Páginas com OCR por livro (no máximo)");
                ui.add(egui::DragValue::new(&mut ed.cfg.ocr.max_paginas).range(1..=200));
                ui.end_row();
                ui.label("Páginas iniciais examinadas");
                ui.add(egui::DragValue::new(&mut ed.cfg.ocr.paginas_iniciais).range(1..=500));
                ui.end_row();
            });
    });
    ui.add_space(4.0);
    let (enviar, descartar) = rodape(ui, app, &ed, &CHAVES);
    if descartar && let Some(b) = ed.base.clone() {
        ed.carregar(&b);
    }
    app.biblioteca.ia.ed = ed;
    if let Some(p) = enviar {
        salvar(app, p);
    }
}

/// Resumo de uma linha do que está configurado (para outras páginas).
#[must_use]
pub fn resumo_da_ia(c: &ConfigBiblioteca) -> String {
    if c.ia.ativa {
        let (primario, secundario, hub) = match c.ia.provedor {
            ProvedorIa::Direto => (&c.ia.modelo_primario, &c.ia.modelo_secundario, ""),
            ProvedorIa::Hub => (
                &c.ia.hub.modelo_primario,
                &c.ia.hub.modelo_secundario,
                " via IA Hub",
            ),
        };
        format!(
            "IA ligada: {primario}{}{hub}{}",
            secundario
                .as_deref()
                .map(|m| format!(" + {m}"))
                .unwrap_or_default(),
            if validar(c).is_empty() {
                ""
            } else {
                " (configuração com problemas)"
            }
        )
    } else {
        "IA desligada".into()
    }
}

#[cfg(test)]
mod testes {
    use super::*;
    use crate::paginas::biblioteca::comandos::patch_vazio;

    #[test]
    fn so_ia_e_ocr_vao_deste_buffer() {
        let mut ui = Ui::default();
        ui.carregar(&ConfigBiblioteca::default());
        assert!(patch_vazio(&ui.ed.patch(&CHAVES)));
        ui.ed.cfg.ia.ativa = true;
        ui.ed.cfg.ia.modelo_secundario = Some("qwen2.5vl:7b".into());
        ui.ed.idiomas = "por".into();
        ui.ed.cfg.tentativas_max = 9;
        let p = ui.ed.patch(&CHAVES);
        assert_eq!(p["ia"]["ativa"], true);
        assert_eq!(p["ia"]["modelo_secundario"], "qwen2.5vl:7b");
        assert_eq!(p["ocr"]["idiomas"], serde_json::json!(["por"]));
        assert!(p.get("tentativas_max").is_none());
    }

    #[test]
    fn resumo_da_ia_conta_o_estado() {
        let mut c = ConfigBiblioteca::default();
        assert_eq!(resumo_da_ia(&c), "IA desligada");
        c.ia.ativa = true;
        c.ia.modelo_secundario = Some("b".into());
        assert_eq!(resumo_da_ia(&c), "IA ligada: gemma3:12b + b");
        c.ia.endpoint = "http://exemplo.com".into();
        assert!(resumo_da_ia(&c).contains("problemas"));
        c.ia.endpoint = "http://127.0.0.1:11434".into();
        c.ia.provedor = ProvedorIa::Hub;
        assert_eq!(resumo_da_ia(&c), "IA ligada: llm-rapido via IA Hub");
    }

    #[test]
    fn o_patch_leva_o_provedor_e_o_bloco_hub_sem_segredos() {
        let mut ui = Ui::default();
        ui.carregar(&ConfigBiblioteca::default());
        ui.ed.cfg.ia.provedor = ProvedorIa::Hub;
        ui.ed.cfg.ia.hub.modo = ModoHub::Jobs;
        let p = ui.ed.patch(&CHAVES);
        assert_eq!(p["ia"]["provedor"], "hub");
        assert_eq!(p["ia"]["hub"]["modo"], "jobs");
        assert!(!p.to_string().contains("sk-") && !p.to_string().contains("ihk_"));
    }
}
