//! Biblioteca > Revisão (B-12, WOW-08): lista de pendentes e painel lado a lado com o que foi
//! extraído do arquivo, a sugestão (com confiança, origem e evidências) e o livro homologado
//! parecido. Aceitar, corrigir e rejeitar por campo ou em lote, e desfazer o último lote.
//!
//! Todo texto que vem dos livros (metadados, trechos, evidências) é exibido como texto puro.

use bancada_casca::TamanhoAcao;
use std::collections::BTreeSet;

use bancada_casca::egui;
use dag_core::{AcaoRevisao, CampoLadoALado, ItemRevisaoInfo};

use super::comandos::{self, ChaveCampo, campo_pendente};
use super::previa::{AlvoPrevia, FontePrevia, Previa, TipoPrevia, tipo_da_previa};
use super::texto::{
    faixa_de_confianca, formato_do_caminho, nome_do_arquivo, percentual_de_confianca, rotulo_campo,
    texto_de_sugestao, texto_inicial_de_correcao, texto_puro,
};
use super::{AcaoBib, Consulta, acao, erro_da_acao, estado_da_consulta, quadro};
use crate::app::AppDag;
use crate::formato::{bytes_humanos, hash_curto, inteiro_pt_br};
use crate::leitor::{Carga, erro};
use crate::paginas::tabela::{Chave, Coluna, nota_ordem_local, tabela};
use crate::paginas::{DefGrupo, DefPagina, cabecalho, estado_vazio};
use dag_store::consulta_gui::{CopiaCatalogada, copias_do_arquivo};

pub static PAGINA: DefPagina = DefPagina {
    id: "biblioteca-revisao",
    rotulo: "Revisão",
    keytip: "R",
    icone: "revisao",
    grupos: &[DefGrupo {
        id: "biblioteca.revisao",
        rotulo: "Revisão",
        icone: "revisao",
        prioridade: 4,
        acoes: &[
            acao(
                "biblioteca.revisao_aceitar_altas",
                "Aceitar confiança alta",
                "Aceita, em um lote, os campos pendentes de confiança alta da lista carregada",
                "aceitar",
                TamanhoAcao::Grande,
            ),
            acao(
                "biblioteca.revisao_desfazer",
                "Desfazer último lote",
                "Devolve a pendente as decisões do último lote desta sessão",
                "desfazer",
                TamanhoAcao::Medio,
            ),
            acao(
                "biblioteca.revisao_atualizar",
                "Atualizar revisão",
                "Relê a lista de pendentes",
                "atualizar",
                TamanhoAcao::Pequeno,
            ),
        ],
    }],
    resumo: "Compare o que o arquivo diz, o que o DAG sugere e o que você já tem; decida por campo ou em lote.",
    desenhar,
};

/// Abas do painel "Arquivo em revisão".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AbaPainel {
    /// A tabela de campos (extraído, sugestão, homologado, decisão).
    #[default]
    Campos,
    /// Todas as cópias catalogadas do arquivo.
    Copias,
    /// Prévia somente leitura do arquivo.
    Visualizacao,
}

impl AbaPainel {
    pub const TODAS: [Self; 3] = [Self::Campos, Self::Copias, Self::Visualizacao];

    #[must_use]
    pub const fn rotulo(self) -> &'static str {
        match self {
            Self::Campos => "Campos",
            Self::Copias => "Cópias",
            Self::Visualizacao => "Visualização",
        }
    }
}

/// Qual consulta de cópias a aba já pediu: arquivo, Membro e geração do Catálogo.
pub type ChaveCopias = (i64, Option<String>, u64);

/// O que uma tecla faz no editor de campo em linha.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AcaoEdicao {
    Nenhuma,
    Confirmar,
    Cancelar,
}

/// Teclas do editor em linha: Esc cancela; Enter confirma (campo de uma linha) ou Ctrl+Enter
/// (campo de várias linhas, onde Enter quebra a linha).
#[must_use]
pub fn acao_da_edicao(enter: bool, ctrl_enter: bool, esc: bool, multilinha: bool) -> AcaoEdicao {
    if esc {
        AcaoEdicao::Cancelar
    } else if ctrl_enter || (enter && !multilinha) {
        AcaoEdicao::Confirmar
    } else {
        AcaoEdicao::Nenhuma
    }
}

/// O campo pede edição de várias linhas (texto corrido)?
#[must_use]
pub fn campo_multilinha(campo: &str) -> bool {
    campo == "resumo"
}

/// Estado de tela da página.
#[derive(Debug, Default)]
pub struct Ui {
    /// Aba aberta no painel da direita.
    pub aba: AbaPainel,
    /// Cópias catalogadas do arquivo em revisão (aba Cópias), lidas pelo Leitor (sem fila).
    pub copias: Carga<Vec<CopiaCatalogada>>,
    pub copias_de: Option<ChaveCopias>,
    /// Prévia do arquivo (aba Visualização).
    pub previa: Previa,
    /// O editor em linha acabou de abrir e deve receber o foco.
    pub pedir_foco: bool,
    /// Arquivo (item) aberto no painel.
    pub selecionado: Option<i64>,
    /// Campos marcados para decidir em lote.
    pub escolhidos: BTreeSet<ChaveCampo>,
    /// Campo cujas evidências aparecem.
    pub foco: Option<ChaveCampo>,
    /// Campo em correção e o texto digitado.
    pub corrigindo: Option<ChaveCampo>,
    pub texto: String,
}

impl Ui {
    /// Troca de aba do painel.
    pub fn abrir_aba(&mut self, aba: AbaPainel) {
        self.aba = aba;
    }

    /// Abre outro arquivo no painel: esquece foco, edição, cópias e prévia (a aba continua).
    pub fn selecionar(&mut self, file_id: i64) {
        self.selecionado = Some(file_id);
        self.foco = None;
        self.corrigindo = None;
        self.pedir_foco = false;
        self.copias.limpar();
        self.copias_de = None;
        self.previa.limpar();
    }

    /// Começa a editar o campo em linha, com o texto inicial dado.
    pub fn iniciar_edicao(&mut self, chave: ChaveCampo, texto: String) {
        self.corrigindo = Some(chave);
        self.texto = texto;
        self.pedir_foco = true;
    }

    /// Desiste da edição.
    pub fn cancelar_edicao(&mut self) {
        self.corrigindo = None;
        self.pedir_foco = false;
    }

    /// Confirma a edição: a mesma decisão que "Corrigir" com esse valor (vazio não é correção e
    /// mantém o editor aberto).
    pub fn confirmar_edicao(&mut self) -> Option<dag_core::ItemDecisao> {
        let (fid, campo) = self.corrigindo.as_ref()?;
        let d = comandos::corrigir(*fid, campo, &self.texto)?;
        self.corrigindo = None;
        self.pedir_foco = false;
        Some(d)
    }

    /// Depois de uma nova lista: descarta o que não existe mais.
    pub fn reconciliar(&mut self, itens: &[ItemRevisaoInfo]) {
        let existe = |k: &ChaveCampo| {
            itens
                .iter()
                .any(|i| i.file_id == k.0 && i.campos.iter().any(|c| c.campo == k.1))
        };
        self.escolhidos.retain(|k| existe(k));
        if self.foco.as_ref().is_some_and(|k| !existe(k)) {
            self.foco = None;
        }
        if self.corrigindo.as_ref().is_some_and(|k| !existe(k)) {
            self.corrigindo = None;
        }
        if self
            .selecionado
            .is_some_and(|s| !itens.iter().any(|i| i.file_id == s))
        {
            self.selecionado = None;
        }
    }
}

pub(super) fn aceitar_altas(app: &mut AppDag) {
    let Some(r) = &app.biblioteca.revisao else {
        return;
    };
    let itens = comandos::aceitar_confianca_alta(&r.itens);
    if itens.is_empty() {
        return;
    }
    app.bib_acao(AcaoBib::Decidir, comandos::decidir(itens));
}

pub(super) fn desfazer_ultimo(app: &mut AppDag) {
    if let Some(l) = app.biblioteca.ultimo_lote.clone() {
        app.bib_acao(AcaoBib::Desfazer, comandos::desfazer(&l));
    }
}

/// Fração padrão da largura para a lista de arquivos.
const FRACAO_PADRAO: f32 = 0.30;

const COLUNAS_ITENS: [Coluna; 3] = [
    Coluna::esq("Arquivo", 220.0),
    Coluna::esq("Formato", 65.0),
    Coluna::dir("Pendentes", 75.0),
];

const COLUNAS_COPIAS: [Coluna; 6] = [
    Coluna::esq("Caminho", 380.0),
    Coluna::esq("Volume", 120.0),
    Coluna::esq("Estado", 90.0),
    Coluna::esq("Biblioteca", 110.0),
    Coluna::esq("Grupo de Duplicados", 170.0),
    Coluna::esq("", 70.0).sem_ordem(),
];

const COLUNAS_CAMPOS: [Coluna; 8] = [
    Coluna::esq("", 26.0).sem_ordem(),
    Coluna::esq("Campo", 100.0),
    Coluna::esq("Extraído do arquivo", 190.0),
    Coluna::esq("Sugestão do DAG", 210.0),
    Coluna::esq("Confiança", 100.0),
    Coluna::esq("Homologado parecido", 190.0),
    Coluna::esq("Estado", 85.0),
    Coluna::esq("Decidir", 215.0).sem_ordem(),
];

fn desenhar(ui: &mut egui::Ui, app: &mut AppDag) {
    cabecalho(ui, &PAGINA);
    app.bib_quadro(ui.ctx());
    app.bib_carregar(&[Consulta::Revisao]);
    barra(ui, app);
    ui.separator();
    estado_da_consulta(ui, &app.biblioteca, Consulta::Revisao);
    let Some(dados) = app.biblioteca.revisao.as_ref() else {
        return;
    };
    if dados.itens.is_empty() {
        estado_vazio(
            ui,
            "Nada para revisar",
            PAGINA.resumo,
            "Processe a fila na Visão Geral: o que o DAG não tem certeza aparece aqui.",
        );
        return;
    }
    let altura = crate::paginas::altura_livre(ui).max(380.0);
    let mut escolhido = None;
    let mut mais = false;
    // `horizontal_top` reservaria só a altura de uma linha de controle: a tabela (rolagem
    // vertical limitada pelo espaço livre) ficaria sem altura e não desenharia linha alguma.
    // O contêiner lateral recebe a altura inteira explicitamente.
    let largura_total = ui.available_width();
    let fracao = crate::paginas::divisor::fracao(ui.ctx(), "revisao", FRACAO_PADRAO);
    let tamanho = egui::vec2(largura_total, altura);
    ui.allocate_ui_with_layout(
        tamanho,
        egui::Layout::left_to_right(egui::Align::Min),
        |ui| {
            ui.allocate_ui_with_layout(
                egui::vec2((largura_total * fracao).max(60.0), altura),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    let Some(d) = app.biblioteca.revisao.as_ref() else {
                        return;
                    };
                    let sel = app.biblioteca.rev.selecionado;
                    tabela(
                        ui,
                        "bib-rev-itens",
                        &COLUNAS_ITENS,
                        d.itens.len(),
                        altura - 60.0,
                        |c, i| {
                            let it = &d.itens[i];
                            match c {
                                0 => {
                                    Chave::texto(it.caminho.as_deref().map_or("", nome_do_arquivo))
                                }
                                1 => Chave::opt_texto(it.formato.as_deref()),
                                _ => Chave::num(it.pendentes),
                            }
                        },
                        |l, i| {
                            let it = &d.itens[i];
                            let nome = it.caminho.as_deref().map_or_else(
                                || format!("arquivo {}", it.file_id),
                                |c| texto_puro(nome_do_arquivo(c), 80),
                            );
                            if l.selecionavel(sel == Some(it.file_id), nome).clicked() {
                                escolhido = Some(it.file_id);
                            }
                            l.texto(it.formato.clone().unwrap_or_else(|| "—".into()));
                            l.texto(it.pendentes.to_string());
                        },
                    );
                    nota_ordem_local(ui, "bib-rev-itens");
                    ui.horizontal(|ui| {
                        ui.weak(format!(
                            "{} de {} pendente(s)",
                            inteiro_pt_br(d.itens.len() as u64),
                            inteiro_pt_br(u64::try_from(d.total_pendentes).unwrap_or(0))
                        ));
                        if d.proximo.is_some()
                            && ui
                                .add_enabled(
                                    !app.biblioteca.carregando(Consulta::Revisao),
                                    egui::Button::new("Carregar mais"),
                                )
                                .clicked()
                        {
                            mais = true;
                        }
                    });
                },
            );
            crate::paginas::divisor::alca(ui, "revisao", altura, largura_total, FRACAO_PADRAO);
            ui.vertical(|ui| painel(ui, app, altura));
        },
    );
    if let Some(f) = escolhido
        && app.biblioteca.rev.selecionado != Some(f)
    {
        app.biblioteca.rev.selecionar(f);
    }
    if mais {
        let cursor = app
            .biblioteca
            .revisao
            .as_ref()
            .and_then(|d| d.proximo.clone());
        app.bib_pedir(Consulta::Revisao, cursor);
    }
}

fn barra(ui: &mut egui::Ui, app: &mut AppDag) {
    let sem_escrita = app.motivo_sem_escrita_config();
    let altas = app
        .biblioteca
        .revisao
        .as_ref()
        .map_or(0, |r| comandos::aceitar_confianca_alta(&r.itens).len());
    let total = app.biblioteca.revisao.as_ref().map(|r| r.total_pendentes);
    let lote = app.biblioteca.ultimo_lote.clone();
    let mut aceitar_ = false;
    let mut desfazer_ = false;
    ui.horizontal_wrapped(|ui| {
        if let Some(t) = total {
            ui.strong(format!(
                "{} item(ns) pendente(s) de revisão",
                inteiro_pt_br(u64::try_from(t).unwrap_or(0))
            ));
        }
        let b = ui.add_enabled(
            sem_escrita.is_none() && altas > 0,
            egui::Button::new(format!("Aceitar confiança alta ({altas})")),
        );
        aceitar_ = match sem_escrita {
            Some(m) => b.on_disabled_hover_text(m),
            None => b.on_hover_text(
                "Um lote com todos os campos pendentes de confiança alta da lista carregada; dá para desfazer",
            ),
        }
        .clicked();
        let b = ui.add_enabled(
            sem_escrita.is_none() && lote.is_some(),
            egui::Button::new("Desfazer último lote"),
        );
        desfazer_ = b
            .on_disabled_hover_text("Nenhum lote nesta sessão")
            .on_hover_text("Devolve a pendente as decisões do último lote")
            .clicked();
    });
    if let Some(t) = &app.biblioteca.ultima_decisao {
        ui.weak(t);
    }
    erro_da_acao(ui, &app.biblioteca, &[AcaoBib::Decidir, AcaoBib::Desfazer]);
    if aceitar_ {
        aceitar_altas(app);
    }
    if desfazer_ {
        desfazer_ultimo(app);
    }
}

/// O que o painel quer fazer neste quadro (aplicado depois do desenho).
#[derive(Default)]
struct Pedido {
    lote: Vec<dag_core::ItemDecisao>,
    alternar: Option<ChaveCampo>,
    foco: Option<ChaveCampo>,
    /// "Corrigir…", duplo clique ou lápis: abre o editor em linha com este texto.
    iniciar_correcao: Option<(ChaveCampo, String)>,
    /// Enter (ou Ctrl+Enter nos campos de várias linhas) no editor em linha.
    confirmar_edicao: bool,
    cancelar_correcao: bool,
    /// O editor em linha já recebeu o foco pedido.
    foco_atendido: bool,
    /// Canto do editor flutuante dos campos de várias linhas (a célula na tabela).
    ancora_multilinha: Option<egui::Pos2>,
    aceitar_selecionados: bool,
    rejeitar_selecionados: bool,
}

fn painel(ui: &mut egui::Ui, app: &mut AppDag, altura: f32) {
    let item = app.biblioteca.revisao.as_ref().and_then(|d| {
        d.itens
            .iter()
            .find(|i| Some(i.file_id) == app.biblioteca.rev.selecionado)
            .cloned()
    });
    let Some(it) = item else {
        ui.add_space(20.0);
        ui.weak(
            "Selecione um arquivo da lista para comparar o extraído, a sugestão e o homologado.",
        );
        return;
    };
    cabecalho_do_item(ui, &it);
    let mut aba = app.biblioteca.rev.aba;
    ui.horizontal(|ui| {
        for a in AbaPainel::TODAS {
            ui.selectable_value(&mut aba, a, a.rotulo());
        }
    });
    app.biblioteca.rev.abrir_aba(aba);
    ui.separator();
    match aba {
        AbaPainel::Campos => aba_campos(ui, app, &it, altura),
        AbaPainel::Copias => aba_copias(ui, app, &it, altura),
        AbaPainel::Visualizacao => aba_visualizacao(ui, app, &it, altura),
    }
}

/// Aba "Campos": a tabela de campos com a decisão e a edição em linha da sugestão.
fn aba_campos(ui: &mut egui::Ui, app: &mut AppDag, it: &ItemRevisaoInfo, altura: f32) {
    let mut p = Pedido::default();
    let escolhidos = app.biblioteca.rev.escolhidos.clone();
    let corrigindo = app.biblioteca.rev.corrigindo.clone();
    let foco = app.biblioteca.rev.foco.clone();
    let pedir_foco = app.biblioteca.rev.pedir_foco;
    let mut texto_edicao = std::mem::take(&mut app.biblioteca.rev.texto);
    let sem_escrita = app.motivo_sem_escrita_config();
    tabela(
        ui,
        "bib-rev-campos",
        &COLUNAS_CAMPOS,
        it.campos.len(),
        (altura - 360.0).max(130.0),
        |c, i| {
            let f = &it.campos[i];
            match c {
                0 => Chave::num(i128::from(
                    escolhidos.contains(&(it.file_id, f.campo.clone())),
                )),
                1 => Chave::texto(&rotulo_campo(&f.campo)),
                2 => Chave::opt_texto(f.extraido.as_deref()),
                3 => Chave::opt_texto(
                    texto_de_sugestao(f.sugerido.as_deref(), &f.sugerido_lista).as_deref(),
                ),
                4 => Chave::opt_real(f.confianca.map(f64::from)),
                5 => Chave::opt_texto(f.homologado.as_deref()),
                _ => Chave::texto(&f.estado),
            }
        },
        |l, i| {
            let f = &it.campos[i];
            let chave: ChaveCampo = (it.file_id, f.campo.clone());
            let pendente = campo_pendente(&f.estado);
            let ativo = sem_escrita.is_none();
            let inicial = || {
                texto_inicial_de_correcao(
                    f.sugerido.as_deref(),
                    &f.sugerido_lista,
                    f.extraido.as_deref(),
                )
            };
            l.ui(|ui| {
                let mut m = escolhidos.contains(&chave);
                if ui
                    .add_enabled(pendente, egui::Checkbox::without_text(&mut m))
                    .on_hover_text("Marcar para decidir em lote")
                    .changed()
                {
                    p.alternar = Some(chave.clone());
                }
            });
            if l.selecionavel(foco.as_ref() == Some(&chave), rotulo_campo(&f.campo))
                .on_hover_text("Ver evidências e proveniência")
                .clicked()
            {
                p.foco = Some(chave.clone());
            }
            l.texto(texto_puro(f.extraido.as_deref().unwrap_or("—"), 120));
            // Sugestão do DAG: duplo clique ou lápis abrem a edição em linha.
            let editando = pendente && corrigindo.as_ref() == Some(&chave);
            let multilinha = campo_multilinha(&f.campo);
            l.ui(|ui| {
                if editando && multilinha {
                    ui.weak("editando…");
                    p.ancora_multilinha = Some(ui.min_rect().left_bottom());
                } else if editando {
                    editor_em_linha(ui, &mut texto_edicao, &chave, pedir_foco, &mut p);
                } else {
                    let texto = texto_puro(
                        &texto_de_sugestao(f.sugerido.as_deref(), &f.sugerido_lista)
                            .unwrap_or_else(|| "—".into()),
                        120,
                    );
                    let largura = (ui.available_width() - 24.0).max(40.0);
                    let r = ui
                        .allocate_ui_with_layout(
                            egui::vec2(largura, ui.spacing().interact_size.y),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.add(
                                    egui::Label::new(texto.clone())
                                        .truncate()
                                        .sense(egui::Sense::click()),
                                )
                            },
                        )
                        .inner;
                    let r = r.on_hover_text(if pendente && ativo {
                        format!("{texto}\n\nDuplo clique para editar")
                    } else {
                        texto
                    });
                    let lapis = ui
                        .add_enabled(
                            pendente && ativo,
                            egui::Button::new("✎").small().frame(false),
                        )
                        .on_hover_text("Editar a sugestão");
                    if pendente && ativo && (r.double_clicked() || lapis.clicked()) {
                        p.iniciar_correcao = Some((chave.clone(), inicial()));
                    }
                }
            });
            l.texto(format!(
                "{} {}{}",
                faixa_de_confianca(f.faixa.as_deref(), f.confianca),
                percentual_de_confianca(f.confianca),
                if f.precisa_revisao { " ⚠" } else { "" }
            ));
            l.texto(texto_puro(f.homologado.as_deref().unwrap_or("—"), 120));
            l.texto(f.estado.clone());
            l.ui(|ui| {
                if pendente {
                    if ui
                        .add_enabled(ativo, egui::Button::new("Aceitar").small())
                        .clicked()
                    {
                        p.lote.push(comandos::aceitar(it.file_id, &f.campo));
                    }
                    if ui
                        .add_enabled(ativo, egui::Button::new("Corrigir…").small())
                        .on_hover_text("Edita a sugestão na própria célula")
                        .clicked()
                    {
                        p.iniciar_correcao = Some((chave.clone(), inicial()));
                    }
                    if ui
                        .add_enabled(ativo, egui::Button::new("Rejeitar").small())
                        .clicked()
                    {
                        p.lote.push(comandos::rejeitar(it.file_id, &f.campo));
                    }
                }
            });
        },
    );
    app.biblioteca.rev.texto = texto_edicao;
    nota_ordem_local(ui, "bib-rev-campos");
    lote_do_item(ui, app, it, &mut p, sem_escrita.is_none());
    editor_multilinha(ui, app, it, corrigindo.as_ref(), pedir_foco, &mut p);
    if let Some(chave) = foco
        && let Some(f) = it
            .campos
            .iter()
            .find(|c| (it.file_id, c.campo.clone()) == chave)
    {
        proveniencia(ui, f);
    }
    capa(ui, it);
    aplicar(app, it, p);
}

/// Consome as teclas do editor (antes de ele ver o evento) e devolve a ação.
fn teclas_da_edicao(ui: &egui::Ui, id: egui::Id, multilinha: bool) -> AcaoEdicao {
    if !ui.memory(|m| m.has_focus(id)) {
        return AcaoEdicao::Nenhuma;
    }
    ui.input_mut(|i| {
        let ctrl_enter = i.consume_key(egui::Modifiers::COMMAND, egui::Key::Enter);
        let enter = !multilinha && i.consume_key(egui::Modifiers::NONE, egui::Key::Enter);
        let esc = i.consume_key(egui::Modifiers::NONE, egui::Key::Escape);
        acao_da_edicao(enter, ctrl_enter, esc, multilinha)
    })
}

fn aplicar_acao_da_edicao(acao: AcaoEdicao, p: &mut Pedido) {
    match acao {
        AcaoEdicao::Confirmar => p.confirmar_edicao = true,
        AcaoEdicao::Cancelar => p.cancelar_correcao = true,
        AcaoEdicao::Nenhuma => {}
    }
}

/// Editor de uma linha dentro da célula da sugestão: Enter aceita o valor, Esc cancela.
fn editor_em_linha(
    ui: &mut egui::Ui,
    texto: &mut String,
    chave: &ChaveCampo,
    pedir_foco: bool,
    p: &mut Pedido,
) {
    let id = egui::Id::new(("bib-rev-edicao", chave.0, &chave.1));
    let acao = teclas_da_edicao(ui, id, false);
    let r = ui.add(
        egui::TextEdit::singleline(texto)
            .id(id)
            .desired_width(f32::INFINITY)
            .hint_text("Enter aceita · Esc cancela"),
    );
    if pedir_foco {
        r.request_focus();
        p.foco_atendido = true;
    }
    aplicar_acao_da_edicao(acao, p);
}

/// Editor flutuante dos campos de várias linhas (Resumo), preso à célula da sugestão.
fn editor_multilinha(
    ui: &mut egui::Ui,
    app: &mut AppDag,
    it: &ItemRevisaoInfo,
    corrigindo: Option<&ChaveCampo>,
    pedir_foco: bool,
    p: &mut Pedido,
) {
    let (Some(pos), Some((fid, campo))) = (p.ancora_multilinha, corrigindo) else {
        return;
    };
    if *fid != it.file_id || !campo_multilinha(campo) {
        return;
    }
    let id = egui::Id::new(("bib-rev-edicao", *fid, campo));
    let acao = teclas_da_edicao(ui, id, true);
    let mut confirmar = false;
    let mut cancelar = false;
    let mut foco_atendido = false;
    egui::Area::new(egui::Id::new("bib-rev-edicao-multilinha"))
        .order(egui::Order::Foreground)
        .fixed_pos(pos)
        .show(ui.ctx(), |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_width(460.0);
                ui.strong(format!("Editar: {}", rotulo_campo(campo)));
                let r = ui.add(
                    egui::TextEdit::multiline(&mut app.biblioteca.rev.texto)
                        .id(id)
                        .desired_rows(6)
                        .desired_width(f32::INFINITY),
                );
                if pedir_foco {
                    r.request_focus();
                    foco_atendido = true;
                }
                ui.horizontal(|ui| {
                    let ok = comandos::corrigir(*fid, campo, &app.biblioteca.rev.texto).is_some();
                    confirmar = ui
                        .add_enabled(ok, egui::Button::new("Aplicar (Ctrl+Enter)"))
                        .clicked();
                    cancelar = ui.button("Cancelar (Esc)").clicked();
                });
            });
        });
    p.foco_atendido |= foco_atendido;
    p.confirmar_edicao |= confirmar;
    p.cancelar_correcao |= cancelar;
    aplicar_acao_da_edicao(acao, p);
}

/// Aba "Cópias": todas as cópias catalogadas do arquivo (mesmo tamanho e hash, em qualquer
/// Volume) e os Membros de Contêineres com o mesmo conteúdo. Lida pelo Leitor somente-leitura do
/// Catálogo, fora da fila do agente: responde na hora, mesmo com a curadoria rodando há horas.
fn aba_copias(ui: &mut egui::Ui, app: &mut AppDag, it: &ItemRevisaoInfo, altura: f32) {
    let geracao = app.biblioteca.geracao_leitor.max(app.geracao);
    let chave: ChaveCopias = (it.file_id, it.membro.clone(), geracao);
    if app.biblioteca.rev.copias_de.as_ref() != Some(&chave) {
        let (id, membro) = (it.file_id, it.membro.clone());
        app.biblioteca.rev.copias_de = Some(chave);
        let p = app
            .leitor
            .consultar(move |c| copias_do_arquivo(c, id, membro.as_deref()).map_err(erro));
        app.biblioteca.rev.copias.pedir(p);
    }
    app.biblioteca.rev.copias.atualizar();
    let c = &app.biblioteca.rev.copias;
    if let Some(e) = &c.erro {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            format!("Não foi possível ler as cópias: {}", texto_puro(e, 300)),
        );
    }
    let Some(copias) = c.dado.as_ref() else {
        if c.carregando() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak("Procurando as cópias no Catálogo…");
            });
        }
        return;
    };
    ui.weak(format!(
        "{} cópia(s) catalogada(s) com o mesmo conteúdo (tamanho e hash).{}",
        copias.len(),
        if c.carregando() {
            " Atualizando…"
        } else {
            ""
        }
    ));
    let mut copiar = None;
    tabela(
        ui,
        "bib-rev-copias",
        &COLUNAS_COPIAS,
        copias.len(),
        (altura - 120.0).max(140.0),
        |col, i| {
            let k = &copias[i];
            match col {
                0 => Chave::texto(&caminho_da_copia(k)),
                1 => Chave::opt_texto(k.volume_rotulo.as_deref()),
                2 => Chave::texto(k.estado.rotulo()),
                3 => Chave::opt_texto(k.biblioteca.map(|b| b.rotulo())),
                _ => Chave::opt_texto(k.papel_no_grupo.map(|r| r.rotulo())),
            }
        },
        |l, i| {
            let k = &copias[i];
            let caminho = caminho_da_copia(k);
            l.texto(format!(
                "{}{}",
                if k.e_este { "● " } else { "" },
                texto_puro(&caminho, 300)
            ));
            l.texto(texto_puro(
                &k.volume_rotulo
                    .clone()
                    .unwrap_or_else(|| format!("volume {}", k.volume_id)),
                60,
            ));
            l.texto(k.estado.rotulo());
            l.texto(k.biblioteca.map_or("—", |b| b.rotulo()));
            l.texto(match (k.grupo, k.papel_no_grupo) {
                (Some(g), Some(r)) => format!("{} (grupo {g})", r.rotulo()),
                _ => "—".into(),
            });
            l.ui(|ui| {
                if ui
                    .small_button("Copiar")
                    .on_hover_text("Copia o caminho para a área de transferência")
                    .clicked()
                {
                    copiar = Some(caminho.clone());
                }
            });
        },
    );
    if let Some(t) = copiar {
        ui.ctx().copy_text(t);
    }
}

/// Caminho exibido de uma cópia: o do arquivo, ou "contêiner › interno" para um Membro.
fn caminho_da_copia(k: &CopiaCatalogada) -> String {
    match &k.conteiner {
        Some(c) => format!("{c} › {}", k.caminho),
        None => k.caminho.clone(),
    }
}

/// Aba "Visualização": prévia somente leitura (PDF, EPUB, DjVu).
fn aba_visualizacao(ui: &mut egui::Ui, app: &mut AppDag, it: &ItemRevisaoInfo, altura: f32) {
    let referencia = it.membro.as_deref().or(it.caminho.as_deref());
    let tipo = tipo_da_previa(it.formato.as_deref(), referencia);
    let fonte = match (&it.caminho, &it.membro) {
        (Some(c), Some(m)) => Some(FontePrevia::Membro {
            conteiner: c.into(),
            interno: m.clone(),
        }),
        (Some(c), None) => Some(FontePrevia::Arquivo(c.into())),
        _ => None,
    };
    if tipo == TipoPrevia::Outro || fonte.is_none() {
        ui.weak(if fonte.is_none() {
            "O arquivo não tem caminho no Catálogo: nada para visualizar."
        } else {
            "Este formato não tem visualização (só PDF, EPUB e DjVu)."
        });
        metadados_do_item(ui, it);
        return;
    }
    let alvo = AlvoPrevia {
        file_id: it.file_id,
        membro: it.membro.clone(),
        tipo,
        fonte,
    };
    app.biblioteca.rev.previa.desenhar(ui, &alvo, altura);
}

fn metadados_do_item(ui: &mut egui::Ui, it: &ItemRevisaoInfo) {
    quadro(ui, "Metadados", |ui| {
        ui.label(format!(
            "Formato: {}",
            it.formato
                .clone()
                .unwrap_or_else(|| formato_do_caminho(it.caminho.as_deref().unwrap_or("")))
        ));
        if let Some(c) = &it.caminho {
            ui.label(format!("Caminho: {}", texto_puro(c, 300)));
        }
        if let Some(m) = &it.membro {
            ui.label(format!("Dentro do contêiner: {}", texto_puro(m, 300)));
        }
        if let Some(t) = it.tamanho {
            ui.label(format!("Tamanho: {}", bytes_humanos(t)));
        }
        if let Some(h) = &it.hash {
            ui.label(format!("Hash: {}", hash_curto(h)));
        }
        if it.paginas_ocr > 0 {
            ui.label(format!("Páginas com OCR: {}", it.paginas_ocr));
        }
    });
}

fn cabecalho_do_item(ui: &mut egui::Ui, it: &ItemRevisaoInfo) {
    quadro(ui, "Arquivo em revisão", |ui| {
        ui.label(texto_puro(
            it.caminho.as_deref().unwrap_or("(sem caminho)"),
            300,
        ));
        ui.weak(format!(
            "{} · {} · hash {} · {} campo(s) pendente(s){}",
            it.formato
                .clone()
                .unwrap_or_else(|| formato_do_caminho(it.caminho.as_deref().unwrap_or(""))),
            it.tamanho.map_or_else(|| "—".into(), bytes_humanos),
            it.hash.as_deref().map_or_else(|| "—".into(), hash_curto),
            it.pendentes,
            match (it.obra_id, it.edicao_id) {
                (Some(o), Some(e)) => format!(" · obra {o}, edição {e}"),
                _ => String::new(),
            }
        ));
        for a in &it.avisos {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!("Atenção: {}", texto_puro(a, 300)),
            );
        }
        if !it.homologados_parecidos.is_empty() {
            ui.separator();
            ui.weak("Livros homologados parecidos:");
            for h in &it.homologados_parecidos {
                ui.label(format!(
                    "• {} — {} ({}{})",
                    texto_puro(&h.livro.titulo, 120),
                    texto_puro(&h.livro.autores.join(" & "), 80),
                    texto_puro(&h.motivo, 80),
                    h.relacao
                        .as_deref()
                        .map(|r| format!(", {}", texto_puro(r, 40)))
                        .unwrap_or_default()
                ));
            }
        }
    });
}

fn lote_do_item(ui: &mut egui::Ui, app: &AppDag, it: &ItemRevisaoInfo, p: &mut Pedido, pode: bool) {
    let n = app.biblioteca.rev.escolhidos.len();
    let pendentes = it
        .campos
        .iter()
        .filter(|c| campo_pendente(&c.estado))
        .count();
    ui.horizontal_wrapped(|ui| {
        let b = ui.add_enabled(
            pode && n > 0,
            egui::Button::new(format!("Aceitar selecionados ({n})")),
        );
        p.aceitar_selecionados = b.clicked();
        let b = ui.add_enabled(
            pode && n > 0,
            egui::Button::new(format!("Rejeitar selecionados ({n})")),
        );
        p.rejeitar_selecionados = b.clicked();
        if ui
            .add_enabled(
                pode && pendentes > 0,
                egui::Button::new(format!("Aceitar todos deste arquivo ({pendentes})")),
            )
            .clicked()
        {
            p.lote
                .extend(comandos::pendentes_do_item(it, AcaoRevisao::Aceitar));
        }
        if ui
            .add_enabled(
                pode && pendentes > 0,
                egui::Button::new(format!("Rejeitar todos deste arquivo ({pendentes})")),
            )
            .clicked()
        {
            p.lote
                .extend(comandos::pendentes_do_item(it, AcaoRevisao::Rejeitar));
        }
    });
}

fn proveniencia(ui: &mut egui::Ui, f: &CampoLadoALado) {
    quadro(
        ui,
        &format!("Por que sugeriu isto? — {}", rotulo_campo(&f.campo)),
        |ui| {
            ui.label(format!(
                "Confiança {} ({}) · origem {} · modelo {}",
                percentual_de_confianca(f.confianca),
                faixa_de_confianca(f.faixa.as_deref(), f.confianca),
                texto_puro(f.origem.as_deref().unwrap_or("—"), 40),
                texto_puro(f.modelo.as_deref().unwrap_or("regras (sem IA)"), 60),
            ));
            for m in &f.motivos {
                ui.colored_label(
                    ui.visuals().warn_fg_color,
                    format!("Atenção: {}", texto_puro(m, 300)),
                );
            }
            if f.evidencias.is_empty() {
                ui.weak("Sem evidências registradas para este campo.");
            }
            egui::ScrollArea::vertical()
                .id_salt("bib-rev-evid")
                .max_height(140.0)
                .show(ui, |ui| {
                    for e in &f.evidencias {
                        // Trecho do livro: sempre texto puro.
                        ui.label(
                            egui::RichText::new(format!("“{}”", texto_puro(e, 400))).monospace(),
                        );
                    }
                });
        },
    );
}

/// A capa só aparece quando a resposta do agente a traz (campo `capa`); o contrato atual não
/// carrega imagens.
fn capa(ui: &mut egui::Ui, it: &ItemRevisaoInfo) {
    if let Some(c) = it.campos.iter().find(|c| c.campo == "capa") {
        ui.weak(format!(
            "Capa: {}",
            texto_puro(c.sugerido.as_deref().unwrap_or("sem valor"), 120)
        ));
    }
}

fn aplicar(app: &mut AppDag, it: &ItemRevisaoInfo, p: Pedido) {
    if let Some(k) = p.alternar
        && !app.biblioteca.rev.escolhidos.remove(&k)
    {
        app.biblioteca.rev.escolhidos.insert(k);
    }
    if let Some(k) = p.foco {
        app.biblioteca.rev.foco = Some(k);
    }
    if p.foco_atendido {
        app.biblioteca.rev.pedir_foco = false;
    }
    if let Some((k, t)) = p.iniciar_correcao {
        app.biblioteca.rev.iniciar_edicao(k, t);
    }
    if p.cancelar_correcao {
        app.biblioteca.rev.cancelar_edicao();
    }
    let mut lote = p.lote;
    if p.aceitar_selecionados || p.rejeitar_selecionados {
        let acao = if p.aceitar_selecionados {
            AcaoRevisao::Aceitar
        } else {
            AcaoRevisao::Rejeitar
        };
        lote.extend(comandos::lote_dos_escolhidos(
            std::slice::from_ref(it),
            &app.biblioteca.rev.escolhidos,
            acao,
        ));
    }
    if p.confirmar_edicao
        && let Some(d) = app.biblioteca.rev.confirmar_edicao()
    {
        lote.push(d);
    }
    if !lote.is_empty() {
        app.bib_acao(AcaoBib::Decidir, comandos::decidir(lote));
    }
}

#[cfg(test)]
mod testes {
    use super::*;
    use dag_core::CampoLadoALado;

    fn campo(nome: &str) -> CampoLadoALado {
        CampoLadoALado {
            campo: nome.into(),
            extraido: None,
            sugerido: Some("x".into()),
            sugerido_lista: vec![],
            confianca: Some(0.9),
            faixa: Some("alta".into()),
            origem: None,
            modelo: None,
            evidencias: vec![],
            precisa_revisao: false,
            motivos: vec![],
            homologado: None,
            estado: "pendente".into(),
            sugestao_id: Some(1),
        }
    }

    fn item(id: i64, campos: &[&str]) -> ItemRevisaoInfo {
        ItemRevisaoInfo {
            membro: None,
            proposta_homologada: None,
            paginas: vec![],
            paginas_ocr: 0,
            file_id: id,
            caminho: None,
            tamanho: None,
            hash: None,
            formato: None,
            pendentes: 0,
            campos: campos.iter().map(|c| campo(c)).collect(),
            homologados_parecidos: vec![],
            obra_id: None,
            edicao_id: None,
            avisos: vec![],
        }
    }

    #[test]
    fn reconciliar_descarta_o_que_sumiu_da_lista() {
        let mut ui = Ui {
            selecionado: Some(2),
            foco: Some((2, "titulo".into())),
            corrigindo: Some((1, "autores".into())),
            ..Ui::default()
        };
        ui.escolhidos.insert((1, "titulo".into()));
        ui.escolhidos.insert((2, "titulo".into()));
        ui.reconciliar(&[item(1, &["titulo"])]);
        assert_eq!(ui.selecionado, None);
        assert_eq!(ui.foco, None);
        assert_eq!(ui.corrigindo, None);
        assert_eq!(ui.escolhidos.len(), 1);
    }

    fn texto_do_quadro(ctx: &egui::Context, app: &mut AppDag) -> String {
        fn coletar(f: &egui::Shape, t: &mut String) {
            match f {
                egui::Shape::Text(x) => {
                    t.push_str(x.galley.text());
                    t.push('\n');
                }
                egui::Shape::Vec(v) => v.iter().for_each(|x| coletar(x, t)),
                _ => {}
            }
        }
        let entrada = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::pos2(0.0, 0.0),
                egui::vec2(1280.0, 800.0),
            )),
            ..Default::default()
        };
        let mut texto = String::new();
        let saida = ctx.run_ui(entrada, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                crate::paginas::com_rolagem(ui, "rev", |ui| desenhar(ui, app));
            });
        });
        for c in &saida.shapes {
            coletar(&c.shape, &mut texto);
        }
        saida.drop_without_applying_deltas();
        texto
    }

    #[test]
    fn lista_de_pendentes_desenha_as_linhas() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = AppDag::novo(
            crate::app::ConfigApp::com_caminho(tmp.path().join("dados/c.sqlite")).em_processo(),
        );
        let itens: Vec<ItemRevisaoInfo> = (1..=75)
            .map(|n| {
                let mut i = item(n, &["titulo"]);
                i.caminho = Some(format!("/livros/arquivo-{n:03}.pdf"));
                i.formato = Some("pdf".into());
                i.pendentes = 1;
                i
            })
            .collect();
        app.biblioteca.pendentes.clear();
        app.biblioteca.revisao = Some(super::super::DadosRevisao {
            itens,
            total_pendentes: 95_748,
            proximo: Some("p2".into()),
        });
        let ctx = egui::Context::default();
        let mut t = String::new();
        for _ in 0..3 {
            t = texto_do_quadro(&ctx, &mut app);
        }
        assert!(t.contains("arquivo-001.pdf"), "sem linhas:\n{t}");
    }

    #[test]
    fn abas_do_painel_alternam_e_selecionar_outro_arquivo_mantem_a_aba() {
        let mut ui = Ui::default();
        assert_eq!(ui.aba, AbaPainel::Campos);
        let rotulos: Vec<_> = AbaPainel::TODAS.iter().map(|a| a.rotulo()).collect();
        assert_eq!(rotulos, ["Campos", "Cópias", "Visualização"]);
        ui.abrir_aba(AbaPainel::Copias);
        assert_eq!(ui.aba, AbaPainel::Copias);
        ui.copias_de = Some((1, None, 3));
        ui.previa.pagina = 9;
        ui.iniciar_edicao((1, "titulo".into()), "x".into());
        ui.selecionar(2);
        // A aba continua; o que era do arquivo anterior some.
        assert_eq!(ui.aba, AbaPainel::Copias);
        assert_eq!(ui.selecionado, Some(2));
        assert_eq!(ui.copias_de, None);
        assert_eq!(ui.previa.pagina, 0);
        assert_eq!(ui.corrigindo, None);
        ui.abrir_aba(AbaPainel::Visualizacao);
        assert_eq!(ui.aba, AbaPainel::Visualizacao);
    }

    #[test]
    fn edicao_em_linha_gera_o_mesmo_comando_que_corrigir() {
        let mut ui = Ui::default();
        ui.iniciar_edicao((7, "titulo".into()), "  Dom Casmurro ".into());
        assert!(ui.pedir_foco);
        let d = ui.confirmar_edicao();
        assert_eq!(d, comandos::corrigir(7, "titulo", "  Dom Casmurro "));
        assert!(d.is_some());
        assert_eq!(ui.corrigindo, None);
        // Valor vazio não é correção: o editor continua aberto.
        ui.iniciar_edicao((7, "titulo".into()), "   ".into());
        assert_eq!(ui.confirmar_edicao(), None);
        assert!(ui.corrigindo.is_some());
        // Esc cancela sem gerar comando.
        ui.cancelar_edicao();
        assert_eq!(ui.corrigindo, None);
        assert_eq!(ui.confirmar_edicao(), None);
    }

    #[test]
    fn teclas_do_editor_em_linha() {
        use AcaoEdicao::{Cancelar, Confirmar, Nenhuma};
        assert_eq!(acao_da_edicao(true, false, false, false), Confirmar);
        assert_eq!(acao_da_edicao(false, true, false, false), Confirmar);
        assert_eq!(acao_da_edicao(false, false, true, false), Cancelar);
        // Esc vence Enter.
        assert_eq!(acao_da_edicao(true, false, true, false), Cancelar);
        // Em campo de várias linhas, Enter quebra a linha; só Ctrl+Enter confirma.
        assert_eq!(acao_da_edicao(true, false, false, true), Nenhuma);
        assert_eq!(acao_da_edicao(false, true, false, true), Confirmar);
        assert!(campo_multilinha("resumo"));
        assert!(!campo_multilinha("titulo"));
    }

    #[test]
    fn as_tres_abas_desenham_sem_quebrar_e_a_de_campos_tem_a_sugestao() {
        let tmp = tempfile::tempdir().unwrap();
        let mut app = AppDag::novo(
            crate::app::ConfigApp::com_caminho(tmp.path().join("dados/c.sqlite")).em_processo(),
        );
        let mut i = item(1, &["titulo", "resumo"]);
        i.caminho = Some("/livros/a.txt".into());
        i.formato = Some("txt".into());
        i.pendentes = 2;
        app.biblioteca.pendentes.clear();
        app.biblioteca.revisao = Some(super::super::DadosRevisao {
            itens: vec![i],
            total_pendentes: 1,
            proximo: None,
        });
        app.biblioteca.rev.selecionar(1);
        let ctx = egui::Context::default();
        let quadro = |app: &mut AppDag| {
            let mut t = String::new();
            for _ in 0..3 {
                t = texto_do_quadro(&ctx, app);
            }
            t
        };
        let campos = quadro(&mut app);
        for rotulo in ["Campos", "Cópias", "Visualização", "Sugestão do DAG"] {
            assert!(campos.contains(rotulo), "falta {rotulo}:\n{campos}");
        }
        app.biblioteca.rev.abrir_aba(AbaPainel::Copias);
        let copias = quadro(&mut app);
        assert!(!copias.contains("Sugestão do DAG"), "{copias}");
        app.biblioteca.rev.abrir_aba(AbaPainel::Visualizacao);
        let previa = quadro(&mut app);
        assert!(previa.contains("não tem visualização"), "{previa}");
        // Editando em linha: o editor aparece no lugar da sugestão.
        app.biblioteca.rev.abrir_aba(AbaPainel::Campos);
        app.biblioteca
            .rev
            .iniciar_edicao((1, "titulo".into()), "Novo título".into());
        let editando = quadro(&mut app);
        assert!(editando.contains("Novo título"), "{editando}");
    }
}
