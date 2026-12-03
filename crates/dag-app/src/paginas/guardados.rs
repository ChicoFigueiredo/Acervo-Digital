//! Página Guardados (ADR 0010): vídeos e posts compartilhados, com Tags, Tags Sugeridas e
//! Transcrição. Lista à esquerda (ou resultados da busca), detalhe à direita. A página só lê o
//! Catálogo; aceitar ou recusar Tag Sugerida vai ao agente, como no Chico Hub.

use super::tabela::{Chave, Coluna, tabela};
use super::{DefAcao, DefGrupo, DefPagina, cabecalho, estado_da_carga, estado_vazio};
use crate::app::{AppDag, Proposito};
use crate::guardados::previa::{CliquePrevia, EstadoPrevia};
use crate::guardados::{
    CampoMeta, Detalhe, FiltroEstado, comando_aceitar_tags, comando_recusar_tags, filtrar,
    instante_do_segmento, linha_de_tags, metadados, minutagem, partes_do_trecho, rotulo_estado,
    rotulo_origem, rotulo_plataforma, titulo_ou_link,
};
use bancada_casca::{TamanhoAcao, Tom, egui};
use dag_core::AchadoBusca;

pub static PAGINA: DefPagina = DefPagina {
    id: "guardados",
    rotulo: "Guardados",
    keytip: "R",
    icone: "buscar",
    grupos: &[
        DefGrupo {
            id: "guardados.lista",
            rotulo: "Lista",
            icone: "buscar",
            prioridade: 8,
            acoes: &[DefAcao {
                id: "guardados.atualizar",
                tamanho: TamanhoAcao::Grande,
                icone: "atualizar",
                rotulo: "Atualizar",
                dica: "Relê os Guardados do Catálogo",
            }],
        },
        DefGrupo {
            id: "guardados.item",
            rotulo: "Guardado",
            icone: "abrir-catalogo",
            prioridade: 9,
            acoes: &[
                DefAcao {
                    id: "guardados.abrir_link",
                    tamanho: TamanhoAcao::Medio,
                    icone: "abrir-catalogo",
                    rotulo: "Abrir link",
                    dica: "Abre o link original no navegador do sistema",
                },
                DefAcao {
                    id: "guardados.abrir_video",
                    tamanho: TamanhoAcao::Medio,
                    icone: "iniciar",
                    rotulo: "Abrir no mpv",
                    dica: "Abre o vídeo baixado no mpv, do começo",
                },
            ],
        },
    ],
    resumo: "Vídeos e posts compartilhados, com Tags, Tags Sugeridas e Transcrição pesquisável.",
    desenhar,
};

const COLUNAS: [Coluna; 6] = [
    Coluna::esq("Título", 260.0),
    Coluna::esq("Autor", 120.0),
    Coluna::esq("Plataforma", 90.0),
    Coluna::dir("Duração", 70.0),
    Coluna::esq("Estado", 190.0),
    Coluna::esq("Tags", 160.0),
];

fn desenhar(ui: &mut egui::Ui, app: &mut AppDag) {
    cabecalho(ui, &PAGINA);
    let aviso = app.guardados.atualizar(&app.leitor, app.geracao);
    if let Some(a) = aviso {
        app.notificar("Guardados", Tom::Aviso, a);
    }
    barra(ui, app);
    estado_da_carga(ui, &app.guardados.lista);
    if app
        .guardados
        .lista
        .dado
        .as_ref()
        .is_some_and(|l| l.itens.is_empty())
        && app.guardados.termo.is_empty()
    {
        estado_vazio(
            ui,
            "Nenhum Guardado",
            PAGINA.resumo,
            "Compartilhe um link pelo Chico Hub ou pela CLI para ele aparecer aqui.",
        );
        return;
    }
    let altura = super::altura_livre(ui).max(320.0);
    let largura_total = ui.available_width();
    let mut escolhido = None;
    let mut achado = None;
    ui.horizontal_top(|ui| {
        let fracao = crate::paginas::divisor::fracao(ui.ctx(), "guardados", 0.55);
        ui.allocate_ui_with_layout(
            egui::vec2((largura_total * fracao).max(60.0), altura),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                if app.guardados.termo.is_empty() {
                    escolhido = lista(ui, app, altura);
                } else {
                    achado = resultados(ui, app);
                }
            },
        );
        crate::paginas::divisor::alca(ui, "guardados", altura, largura_total, 0.55);
        ui.vertical(|ui| detalhe(ui, app));
    });
    if let Some(id) = escolhido {
        app.guardados.selecionar(id);
    }
    if let Some(a) = achado
        && let Some(m) = app.guardados.escolher_achado(&a)
    {
        app.notificar("Guardados", Tom::Aviso, m);
    }
}

/// Campo de busca e filtros.
fn barra(ui: &mut egui::Ui, app: &mut AppDag) {
    ui.horizontal_wrapped(|ui| {
        let campo = ui.add(
            egui::TextEdit::singleline(&mut app.guardados.busca)
                .hint_text("Buscar em transcrição, título, texto e Tags")
                .desired_width(280.0),
        );
        let enter = campo.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if ui.button("Buscar").clicked() || enter {
            app.guardados.buscar(&app.leitor);
        }
        if !app.guardados.termo.is_empty() && ui.button("Limpar busca").clicked() {
            app.guardados.limpar_busca();
        }
        ui.separator();
        egui::ComboBox::from_id_salt("guardados-estado")
            .selected_text(app.guardados.filtro.estado.rotulo())
            .show_ui(ui, |ui| {
                for e in FiltroEstado::TODOS {
                    ui.selectable_value(&mut app.guardados.filtro.estado, e, e.rotulo());
                }
            });
        ui.add(
            egui::TextEdit::singleline(&mut app.guardados.filtro.tag)
                .hint_text("Tag")
                .desired_width(110.0),
        );
    });
}

/// Tabela dos Guardados; devolve o id escolhido neste quadro.
fn lista(ui: &mut egui::Ui, app: &AppDag, altura: f32) -> Option<i64> {
    let l = app.guardados.lista.dado.as_ref()?;
    let indices = filtrar(&l.itens, &app.guardados.filtro);
    let sel = app.guardados.selecionado;
    let mut escolhido = None;
    tabela(
        ui,
        "guardados-lista",
        &COLUNAS,
        indices.len(),
        altura - 60.0,
        |c, i| {
            let g = &l.itens[indices[i]];
            match c {
                0 => Chave::texto(&titulo_ou_link(g.titulo.as_deref(), &g.url)),
                1 => Chave::opt_texto(g.autor.as_deref()),
                2 => Chave::texto(&g.plataforma),
                3 => Chave::opt_real(g.duracao_s),
                4 => Chave::texto(&rotulo_estado(g.estado, g.transcricao)),
                _ => Chave::texto(&linha_de_tags(&g.tags)),
            }
        },
        |linha, i| {
            let g = &l.itens[indices[i]];
            if linha
                .selecionavel(
                    sel == Some(g.id),
                    titulo_ou_link(g.titulo.as_deref(), &g.url),
                )
                .clicked()
            {
                escolhido = Some(g.id);
            }
            linha.texto(g.autor.clone().unwrap_or_else(|| "—".into()));
            linha.texto(rotulo_plataforma(&g.plataforma));
            linha.texto(minutagem(g.duracao_s));
            linha.texto(rotulo_estado(g.estado, g.transcricao));
            let tags = if g.tags_sugeridas.is_empty() {
                linha_de_tags(&g.tags)
            } else {
                format!(
                    "{} (+{} sugerida(s))",
                    linha_de_tags(&g.tags),
                    g.tags_sugeridas.len()
                )
            };
            linha.texto(tags);
        },
    );
    ui.weak(format!(
        "{} de {} Guardado(s)",
        indices.len(),
        l.itens.len()
    ));
    escolhido
}

/// Resultados da busca (trechos com o termo destacado e o minuto); devolve o achado clicado.
fn resultados(ui: &mut egui::Ui, app: &AppDag) -> Option<AchadoBusca> {
    ui.strong(format!("Busca por “{}”", app.guardados.termo));
    estado_da_carga(ui, &app.guardados.achados);
    let achados = app.guardados.achados.dado.as_ref()?;
    if achados.is_empty() && !app.guardados.achados.carregando() {
        ui.weak("Nada encontrado.");
        return None;
    }
    let mut clicado = None;
    egui::ScrollArea::vertical()
        .id_salt("guardados-achados")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for a in achados {
                let minuto = a.instante_s.map(|s| minutagem(Some(s)));
                let titulo = titulo_ou_link(a.titulo.as_deref(), &a.url);
                ui.horizontal_wrapped(|ui| {
                    ui.weak(match &minuto {
                        Some(m) => format!("{m} · {}", rotulo_origem(a.origem)),
                        None => rotulo_origem(a.origem).to_string(),
                    });
                    ui.strong(titulo);
                });
                let r = ui
                    .horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 0.0;
                        for (t, casou) in partes_do_trecho(&a.trecho) {
                            let rt = egui::RichText::new(t);
                            let rt = if casou {
                                rt.strong().color(ui.visuals().warn_fg_color)
                            } else {
                                rt
                            };
                            ui.label(rt);
                        }
                    })
                    .response
                    .interact(egui::Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(if a.instante_s.is_some() {
                        "Abre o vídeo neste instante no mpv"
                    } else {
                        "Mostra o Guardado"
                    });
                if r.clicked() {
                    clicado = Some(a.clone());
                }
                ui.separator();
            }
        });
    clicado
}

/// Painel de detalhe do Guardado escolhido.
fn detalhe(ui: &mut egui::Ui, app: &mut AppDag) {
    if app.guardados.selecionado.is_none() {
        ui.add_space(20.0);
        ui.weak("Escolha um Guardado para ver o texto, as Tags e a Transcrição.");
        return;
    }
    estado_da_carga(ui, &app.guardados.detalhe);
    let Some(d) = app.guardados.detalhe.dado.clone() else {
        return;
    };
    let mut acao = None;
    egui::ScrollArea::vertical()
        .id_salt("guardados-detalhe")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            acao = corpo_do_detalhe(ui, &d, &mut app.guardados.previa);
        });
    if let Some(a) = acao {
        tratar(app, &d, a);
    }
}

/// O que o usuário pediu no detalhe.
#[derive(Debug, Clone, PartialEq)]
enum PedidoDetalhe {
    AbrirLink,
    AbrirVideo(f64),
    AbrirImagem(std::path::PathBuf),
    Aceitar(Vec<String>),
    Recusar(Vec<String>),
}

fn corpo_do_detalhe(
    ui: &mut egui::Ui,
    d: &Detalhe,
    previa: &mut EstadoPrevia,
) -> Option<PedidoDetalhe> {
    let i = &d.info;
    let mut pedido = None;
    ui.heading(titulo_ou_link(i.titulo.as_deref(), &i.url));
    ui.weak(rotulo_estado(i.estado, i.transcricao));
    ui.horizontal_wrapped(|ui| {
        if ui
            .link(&i.url)
            .on_hover_text("Abre no navegador do sistema")
            .clicked()
        {
            pedido = Some(PedidoDetalhe::AbrirLink);
        }
    });
    if d.arquivo().is_some()
        && ui
            .button("Abrir no mpv")
            .on_hover_text("Abre o vídeo baixado, do começo")
            .clicked()
    {
        pedido = Some(PedidoDetalhe::AbrirVideo(0.0));
    }
    if let Some(e) = &i.ultimo_erro {
        ui.colored_label(ui.visuals().warn_fg_color, format!("Último erro: {e}"));
    }

    ui.add_space(6.0);
    match previa.desenhar(ui, d) {
        Some(CliquePrevia::Video) => pedido = Some(PedidoDetalhe::AbrirVideo(0.0)),
        Some(CliquePrevia::Imagem(c)) => pedido = Some(PedidoDetalhe::AbrirImagem(c)),
        None => {}
    }

    ui.add_space(6.0);
    ui.strong("Texto");
    if i.texto.trim().is_empty() {
        ui.weak("Sem texto do usuário.");
    } else {
        ui.label(i.texto.trim());
    }

    ui.add_space(6.0);
    ui.strong("Tags");
    ui.label(linha_de_tags(&i.tags));
    if !i.tags_sugeridas.is_empty() {
        ui.add_space(4.0);
        ui.strong("Tags Sugeridas");
        for t in &i.tags_sugeridas {
            ui.horizontal(|ui| {
                ui.label(format!("#{t}"));
                if ui.small_button("Aceitar").clicked() {
                    pedido = Some(PedidoDetalhe::Aceitar(vec![t.clone()]));
                }
                if ui.small_button("Recusar").clicked() {
                    pedido = Some(PedidoDetalhe::Recusar(vec![t.clone()]));
                }
            });
        }
        ui.horizontal(|ui| {
            if ui.button("Aceitar todas").clicked() {
                pedido = Some(PedidoDetalhe::Aceitar(Vec::new()));
            }
            if ui.button("Recusar todas").clicked() {
                pedido = Some(PedidoDetalhe::Recusar(Vec::new()));
            }
        });
    }

    ui.add_space(6.0);
    secao_de_metadados(ui, &metadados(d));

    ui.add_space(6.0);
    ui.strong("Transcrição");
    if d.segmentos.is_empty() {
        ui.weak(match i.transcricao {
            dag_core::EstadoTranscricao::Pendente => "A Transcrição ainda está pendente.",
            dag_core::EstadoTranscricao::Desistiu => "A Transcrição falhou e foi abandonada.",
            _ => "Sem Transcrição.",
        });
    } else {
        let pode_abrir = d.arquivo().is_some();
        for s in &d.segmentos {
            ui.horizontal_top(|ui| {
                ui.weak(minutagem(Some(s.inicio_s)));
                let r = ui.add(
                    egui::Label::new(&s.texto)
                        .sense(egui::Sense::click())
                        .wrap(),
                );
                if pode_abrir {
                    let r = r
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text("Abre o vídeo neste instante no mpv");
                    if r.clicked() {
                        pedido = Some(PedidoDetalhe::AbrirVideo(instante_do_segmento(s)));
                    }
                }
            });
        }
    }
    pedido
}

/// Seção genérica de metadados: uma grade rótulo/valor. Campos novos entram em
/// [`crate::guardados::metadados`], sem mudar o desenho.
fn secao_de_metadados(ui: &mut egui::Ui, campos: &[CampoMeta]) {
    egui::CollapsingHeader::new("Metadados")
        .id_salt("guardados-metadados")
        .default_open(true)
        .show(ui, |ui| {
            egui::Grid::new("guardados-metadados-grade")
                .num_columns(2)
                .spacing([12.0, 2.0])
                .show(ui, |ui| {
                    for c in campos {
                        ui.weak(&c.rotulo);
                        ui.label(&c.valor);
                        ui.end_row();
                    }
                });
        });
}

fn tratar(app: &mut AppDag, d: &Detalhe, pedido: PedidoDetalhe) {
    match pedido {
        PedidoDetalhe::AbrirLink => abrir_link(app, &d.info.url),
        PedidoDetalhe::AbrirVideo(s) => abrir_video(app, s),
        PedidoDetalhe::AbrirImagem(c) => {
            if let Some(m) = app.guardados.abrir_imagem(&c) {
                app.notificar("Guardados", Tom::Aviso, m);
            }
        }
        PedidoDetalhe::Aceitar(tags) => decidir_tags(app, d.info.id, tags, true),
        PedidoDetalhe::Recusar(tags) => decidir_tags(app, d.info.id, tags, false),
    }
}

/// Abre o link no navegador do sistema e avisa se falhou.
pub fn abrir_link(app: &mut AppDag, url: &str) {
    if let Some(e) = app.guardados.abrir_link(url) {
        app.notificar("Guardados", Tom::Aviso, e);
    }
}

/// Abre o vídeo do Guardado aberto no mpv, em `inicio_s`.
pub fn abrir_video(app: &mut AppDag, inicio_s: f64) {
    if let Some(m) = app.guardados.abrir_midia(inicio_s) {
        app.notificar("Guardados", Tom::Aviso, m);
    }
}

/// Aceita ou recusa Tags Sugeridas pelo agente (a escrita nunca é desta página).
pub fn decidir_tags(app: &mut AppDag, id: i64, tags: Vec<String>, aceitar: bool) {
    if let Some(m) = app.motivo_sem_escrita_config() {
        app.notificar("Guardados", Tom::Aviso, m);
        return;
    }
    let comando = if aceitar {
        comando_aceitar_tags(id, tags)
    } else {
        comando_recusar_tags(id, tags)
    };
    app.enviar(comando, Proposito::Guardados);
}
