//! Biblioteca > Revisão (B-12, WOW-08): lista de pendentes e painel lado a lado com o que foi
//! extraído do arquivo, a sugestão (com confiança, origem e evidências) e o livro homologado
//! parecido. Aceitar, corrigir e rejeitar por campo ou em lote, e desfazer o último lote.
//!
//! Todo texto que vem dos livros (metadados, trechos, evidências) é exibido como texto puro.

use bancada_casca::TamanhoAcao;
use std::collections::{BTreeSet, HashMap};
use std::time::{Duration, Instant};

use bancada_casca::egui;
use dag_core::{AcaoRevisao, AlvoRevisao, CampoLadoALado, ItemRevisaoInfo};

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
use crate::paginas::tabela::{
    CaixaDoCabecalho, Chave, Coluna, Marcacao, nota_ordem_local, tabela, tabela_com_caixa,
};
use crate::paginas::{DefGrupo, DefPagina, cabecalho, divisor, estado_vazio};
use dag_store::consulta_gui::{
    AlvoCorrecao, CadastroDoArquivo, CopiaCatalogada, CorrecaoAtiva, ResumoDeCopias,
    cadastro_do_arquivo, copias_do_arquivo, correcoes_ativas, resumo_de_copias,
};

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
    /// As três abas (janela estreita: a visualização volta a ser uma aba).
    pub const TODAS: [Self; 3] = [Self::Campos, Self::Copias, Self::Visualizacao];
    /// As abas quando a visualização tem painel próprio (ao lado) ou está escondida.
    pub const SEM_PREVIA: [Self; 2] = [Self::Campos, Self::Copias];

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

/// Item da lista: o arquivo e, para um Membro de Contêiner, o caminho interno dele.
pub type ChaveItem = (i64, Option<String>);

/// Qual leitura do Catálogo já foi pedida: versão da lista, geração do Catálogo e tamanho da lista.
type ChaveLeitura = (u64, u64, usize);

/// Cada quanto tempo o cadastro de um arquivo é relido enquanto está pendente ou em curso.
const RELER_CADASTRO: Duration = Duration::from_secs(3);
/// Depois deste tempo sem resposta, o pedido de cadastro é mostrado como "na fila do agente".
const ESPERA_ATE_FILA: Duration = Duration::from_secs(2);

/// Estado de tela da página.
#[derive(Debug, Default)]
pub struct Ui {
    /// Aba aberta no painel do meio.
    pub aba: AbaPainel,
    /// Cópias catalogadas do arquivo em revisão (aba Cópias), lidas pelo Leitor (sem fila).
    pub copias: Carga<Vec<CopiaCatalogada>>,
    pub copias_de: Option<ChaveCopias>,
    /// Prévia do arquivo (painel Visualização).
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
    /// Sobe a cada lista nova recebida do agente: as leituras do Catálogo que dependem da lista
    /// (cópias, espaço, correções) são refeitas quando ela muda.
    pub versao_lista: u64,
    /// Cópias e espaço de cada item da lista (colunas "Cópias" e "Espaço"), lidos de uma vez.
    pub resumos: Carga<Vec<ResumoDeCopias>>,
    resumos_de: Option<ChaveLeitura>,
    resumos_por_item: HashMap<ChaveItem, ResumoDeCopias>,
    /// Correções humanas ativas dos itens da lista que têm campo corrigido.
    pub correcoes: Carga<Vec<CorrecaoAtiva>>,
    correcoes_de: Option<ChaveLeitura>,
    /// A leitura de correções que `correcoes_por_campo` reflete.
    correcoes_validas: Option<ChaveLeitura>,
    correcoes_por_campo: HashMap<(AlvoCorrecao, String), String>,
    /// Cadastro do arquivo aberto na A Classificar (selo do cabeçalho).
    pub cadastro: Carga<Option<CadastroDoArquivo>>,
    cadastro_de: Option<(i64, u64)>,
    cadastro_lido_em: Option<Instant>,
    /// Pedido de cadastro enviado por esta tela: arquivo e quando.
    pub cadastro_envio: Option<(i64, Instant)>,
    /// Último aspecto conhecido do item aberto (para quando ele sai da lista por ter sido
    /// totalmente decidido).
    ultimo_visto: Option<(u64, ItemRevisaoInfo)>,
    /// O item aberto saiu da lista de pendentes: todos os campos foram decididos.
    pub concluido: Option<ItemRevisaoInfo>,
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
        self.concluido = None;
        self.cadastro.limpar();
        self.cadastro_de = None;
        self.cadastro_lido_em = None;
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

    /// Confirma a edição: a mesma decisão que "Corrigir" com esse valor, sobre o `alvo` do item
    /// (vazio não é correção e mantém o editor aberto).
    pub fn confirmar_edicao(&mut self, alvo: AlvoRevisao) -> Option<dag_core::ItemDecisao> {
        let (_, campo) = self.corrigindo.as_ref()?;
        let d = comandos::corrigir(alvo, campo, &self.texto)?;
        self.corrigindo = None;
        self.pedir_foco = false;
        Some(d)
    }

    /// Depois de uma nova lista: descarta o que não existe mais. O item aberto que saiu da lista
    /// (todos os campos decididos) continua aberto, como "concluído", para poder ser cadastrado.
    pub fn reconciliar(&mut self, itens: &[ItemRevisaoInfo]) {
        self.versao_lista += 1;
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
        let Some(sel) = self.selecionado else {
            self.concluido = None;
            return;
        };
        if itens.iter().any(|i| i.file_id == sel) {
            self.concluido = None;
        } else if self.concluido.as_ref().is_none_or(|c| c.file_id != sel) {
            self.concluido = self
                .ultimo_visto
                .take()
                .filter(|(_, i)| i.file_id == sel)
                .map(|(_, i)| marcar_como_decidido(i));
            if self.concluido.is_none() {
                self.selecionado = None;
            }
        }
    }

    /// Guarda o aspecto do item aberto desta versão da lista.
    fn lembrar_item(&mut self, it: &ItemRevisaoInfo) {
        let versao = self.versao_lista;
        if self
            .ultimo_visto
            .as_ref()
            .is_none_or(|(v, x)| *v != versao || x.file_id != it.file_id)
        {
            self.ultimo_visto = Some((versao, it.clone()));
        }
    }

    /// Cópias e espaço já lidos do item.
    #[must_use]
    pub fn resumo_do_item(&self, chave: &ChaveItem) -> Option<&ResumoDeCopias> {
        self.resumos_por_item.get(chave)
    }

    /// A correção ativa do campo, ou se ainda está sendo lida.
    #[must_use]
    pub fn busca_de_correcao(&self, alvo: AlvoRevisao, campo: &str) -> BuscaCorrecao<'_> {
        let Some(a) = alvo_da_correcao(alvo) else {
            return BuscaCorrecao::Nenhuma;
        };
        if let Some(v) = self.correcoes_por_campo.get(&(a, campo.to_owned()))
            && self.correcoes_validas.is_some()
        {
            return BuscaCorrecao::Valor(v);
        }
        if self.correcoes_validas != self.correcoes_de || self.correcoes.carregando() {
            BuscaCorrecao::Carregando
        } else {
            BuscaCorrecao::Nenhuma
        }
    }
}

/// O alvo da decisão como o Catálogo o guarda (a Revisão não decide por Obra).
#[must_use]
pub fn alvo_da_correcao(alvo: AlvoRevisao) -> Option<AlvoCorrecao> {
    match alvo {
        AlvoRevisao::Arquivo(f) => Some(AlvoCorrecao::Arquivo(f)),
        AlvoRevisao::Edicao(e) => Some(AlvoCorrecao::Edicao(e)),
        AlvoRevisao::Obra(_) => None,
    }
}

/// O item como fica depois de todas as decisões: nenhum campo pendente.
fn marcar_como_decidido(mut it: ItemRevisaoInfo) -> ItemRevisaoInfo {
    it.pendentes = 0;
    for c in &mut it.campos {
        if campo_pendente(&c.estado) {
            c.estado = "decidida".into();
        }
    }
    it
}

/// Resultado da procura da correção humana de um campo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuscaCorrecao<'a> {
    Valor(&'a str),
    /// A leitura do Catálogo ainda não chegou.
    Carregando,
    Nenhuma,
}

/// O que a célula "Sugestão do DAG" mostra.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exibicao {
    pub texto: String,
    /// É o valor corrigido por uma pessoa, no lugar da sugestão.
    pub corrigido: bool,
    /// A sugestão original do DAG (para a dica de um campo corrigido).
    pub original: Option<String>,
    /// A correção ainda está sendo lida.
    pub carregando: bool,
}

/// Valor corrigido para mostrar: as listas (`|`) aparecem separadas por ` & `, como a sugestão.
#[must_use]
pub fn texto_da_correcao(valor: &str) -> String {
    valor
        .split('|')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" & ")
}

/// Na célula da sugestão, a correção humana (campo `corrigida`) vence a sugestão do DAG.
#[must_use]
pub fn exibicao_da_sugestao(
    estado: &str,
    sugestao: Option<String>,
    correcao: BuscaCorrecao<'_>,
) -> Exibicao {
    let sem_correcao = |texto: Option<String>| Exibicao {
        texto: texto.unwrap_or_else(|| "—".into()),
        corrigido: false,
        original: None,
        carregando: false,
    };
    if estado != "corrigida" {
        return sem_correcao(sugestao);
    }
    match correcao {
        BuscaCorrecao::Valor(v) => Exibicao {
            texto: texto_da_correcao(v),
            corrigido: true,
            original: sugestao,
            carregando: false,
        },
        BuscaCorrecao::Carregando => Exibicao {
            texto: "…".into(),
            corrigido: false,
            original: sugestao,
            carregando: true,
        },
        BuscaCorrecao::Nenhuma => sem_correcao(sugestao),
    }
}

/// Campos que ainda esperam decisão (os únicos que se marcam).
#[must_use]
pub fn campos_marcaveis(it: &ItemRevisaoInfo) -> Vec<ChaveCampo> {
    it.campos
        .iter()
        .filter(|c| campo_pendente(&c.estado))
        .map(|c| (it.file_id, c.campo.clone()))
        .collect()
}

/// Estado da caixa "selecionar todos os campos" do item.
#[must_use]
pub fn marcacao_do_item(it: &ItemRevisaoInfo, escolhidos: &BTreeSet<ChaveCampo>) -> Marcacao {
    let marcaveis = campos_marcaveis(it);
    let marcados = marcaveis.iter().filter(|k| escolhidos.contains(k)).count();
    Marcacao::de(marcados, marcaveis.len())
}

/// Clique na caixa do cabeçalho: marca todos os campos pendentes do item, ou, se já estão todos
/// marcados, desmarca-os. Só mexe nos campos deste item.
pub fn alternar_todos(it: &ItemRevisaoInfo, escolhidos: &mut BTreeSet<ChaveCampo>) {
    let marcar = marcacao_do_item(it, escolhidos).clique_marca_tudo();
    for k in campos_marcaveis(it) {
        if marcar {
            escolhidos.insert(k);
        } else {
            escolhidos.remove(&k);
        }
    }
}

/// Texto das colunas "Cópias" e "Espaço" de um item (`…` enquanto a leitura não chegou).
#[must_use]
pub fn texto_do_resumo(r: Option<&ResumoDeCopias>) -> (String, String) {
    let Some(r) = r else {
        return ("…".into(), "…".into());
    };
    let mais = if r.truncado { "+" } else { "" };
    (
        format!("{}{mais}", inteiro_pt_br(r.copias)),
        format!("{}{mais}", bytes_humanos(r.bytes)),
    )
}

/// Como está a espera de um pedido de cadastro feito por esta tela.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Envio {
    Nenhum,
    /// Enviado há pouco, a resposta deve chegar logo.
    Enviando,
    /// Sem resposta há um tempo: o agente está ocupado com outro trabalho e o pedido espera.
    NaFila,
}

/// Cor do selo do cadastro.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TomSelo {
    Neutro,
    Sucesso,
    Andamento,
    Falha,
}

/// O selo do cabeçalho: o estado do cadastro do arquivo na A Classificar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selo {
    pub texto: String,
    pub tom: TomSelo,
}

/// Estado do cadastro do arquivo, lido do Catálogo, ou o pedido em espera.
#[must_use]
pub fn selo_do_cadastro(cad: Option<&CadastroDoArquivo>, envio: Envio) -> Selo {
    let selo = |texto: String, tom| Selo { texto, tom };
    match envio {
        Envio::NaFila => {
            return selo(
                "Cadastro na fila do agente: começa quando o trabalho em andamento liberar a vez"
                    .into(),
                TomSelo::Andamento,
            );
        }
        Envio::Enviando => {
            return selo("Enviando o pedido de cadastro…".into(), TomSelo::Andamento);
        }
        Envio::Nenhum => {}
    }
    match cad.map(|c| (c, c.estado.as_str())) {
        Some((c, "cadastrado")) => selo(
            match c.calibre_id {
                Some(id) => format!("Cadastrado na A Classificar · livro {id} no Calibre"),
                None => "Cadastrado na A Classificar".into(),
            },
            TomSelo::Sucesso,
        ),
        Some((_, "pendente")) => selo("Cadastro pendente".into(), TomSelo::Andamento),
        Some((_, "cadastrando")) => selo("Cadastrando…".into(), TomSelo::Andamento),
        Some((c, "falhou")) => selo(
            format!(
                "Falhou: {}",
                texto_puro(c.erro.as_deref().unwrap_or("sem detalhe"), 160)
            ),
            TomSelo::Falha,
        ),
        _ => selo("Ainda não cadastrado".into(), TomSelo::Neutro),
    }
}

/// O que impede o cadastro agora (fora o que depende só do item).
#[derive(Debug, Clone, Copy, Default)]
pub struct Bloqueios<'a> {
    pub sem_escrita: Option<&'a str>,
    /// Não há biblioteca A Classificar registrada.
    pub sem_destino: bool,
    /// Já há um cadastro em voo nesta janela.
    pub em_voo: bool,
}

/// Por que o botão "Cadastrar na A Classificar" está desativado, se está (`None` = pode).
#[must_use]
pub fn motivo_sem_cadastro(
    it: &ItemRevisaoInfo,
    cad: Option<&CadastroDoArquivo>,
    b: Bloqueios<'_>,
) -> Option<String> {
    if it.membro.is_some() {
        return Some(
            "Este item é um livro dentro de um contêiner (Membro): o agente só cadastra \
             arquivos inteiros do Catálogo e recusa Membros."
                .into(),
        );
    }
    let pendentes = it
        .campos
        .iter()
        .filter(|c| campo_pendente(&c.estado))
        .count();
    if pendentes > 0 || it.pendentes > 0 {
        let n = pendentes.max(usize::try_from(it.pendentes).unwrap_or(0));
        return Some(format!(
            "Ainda há {n} campo(s) pendente(s): decida todos antes de cadastrar."
        ));
    }
    if let Some(m) = b.sem_escrita {
        return Some(m.to_owned());
    }
    if b.sem_destino {
        return Some("Registre a biblioteca A Classificar na Visão Geral.".into());
    }
    if b.em_voo {
        return Some("Há um cadastro em andamento: espere terminar.".into());
    }
    match cad.map(|c| (c, c.estado.as_str())) {
        Some((c, "cadastrado")) => Some(format!(
            "Este arquivo já está cadastrado na A Classificar{}.",
            c.calibre_id
                .map(|id| format!(" (livro {id} no Calibre)"))
                .unwrap_or_default()
        )),
        Some((_, "pendente" | "cadastrando")) => {
            Some("O cadastro deste arquivo já está em andamento.".into())
        }
        _ => None,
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

/// Divisor da lista (fração da largura total) e o da visualização ao lado.
const ID_DIVISOR_LISTA: &str = "revisao";
const ID_DIVISOR_PREVIA: &str = "revisao-previa";
/// Se a visualização ao lado foi escondida pelo usuário.
const ID_PREVIA_ESCONDIDA: &str = "revisao-previa-escondida";
/// Fração padrão e limites da visualização ao lado.
const FRACAO_PADRAO_PREVIA: f32 = 0.28;
const FRACAO_MINIMA_PREVIA: f32 = 0.15;

const COLUNAS_ITENS: [Coluna; 5] = [
    Coluna::esq("Arquivo", 200.0),
    Coluna::esq("Formato", 60.0),
    Coluna::dir("Campos", 58.0),
    Coluna::dir("Cópias", 58.0),
    Coluna::dir("Espaço", 80.0),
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

/// Como o painel do arquivo em revisão se organiza, conforme a largura da janela.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModoPainel {
    /// Lista | Campos e Cópias (abas) | Visualização sempre visível ao lado.
    Lado,
    /// Janela larga, mas a visualização foi escondida: só as abas Campos e Cópias.
    Oculta,
    /// Janela estreita: Campos, Cópias e Visualização como abas do mesmo painel.
    Aba,
}

/// Escolhe o modo pela largura disponível e pela escolha do usuário de esconder a visualização.
#[must_use]
pub fn modo_do_painel(largura_total: f32, escondida: bool) -> ModoPainel {
    if divisor::previa_ao_lado(largura_total, escondida) {
        ModoPainel::Lado
    } else if escondida && largura_total >= divisor::LARGURA_PARA_PREVIA_AO_LADO {
        ModoPainel::Oculta
    } else {
        ModoPainel::Aba
    }
}

/// O item aberto: o da lista ou, se saiu dela por ter sido todo decidido, o "concluído".
fn item_do_painel(app: &AppDag) -> Option<ItemRevisaoInfo> {
    let sel = app.biblioteca.rev.selecionado?;
    app.biblioteca
        .revisao
        .as_ref()
        .and_then(|d| d.itens.iter().find(|i| i.file_id == sel))
        .cloned()
        .or_else(|| {
            app.biblioteca
                .rev
                .concluido
                .clone()
                .filter(|c| c.file_id == sel)
        })
}

/// Uma coluna da página: largura e altura fixas, sem deixar o conteúdo vazar para os lados.
fn coluna<R>(
    ui: &mut egui::Ui,
    largura: f32,
    altura: f32,
    f: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    ui.allocate_ui_with_layout(
        egui::vec2(largura, altura),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            let r = ui.max_rect();
            let mut clip = ui.clip_rect();
            clip.min.x = clip.min.x.max(r.min.x);
            clip.max.x = clip.max.x.min(r.max.x);
            ui.set_clip_rect(clip);
            f(ui)
        },
    )
    .inner
}

/// Relê do Catálogo (conexão somente leitura, fora da fila do agente) o que depende da lista
/// carregada: cópias e espaço de cada item, as correções ativas e o cadastro do arquivo aberto.
/// Cada leitura é uma só para a lista inteira e é refeita quando a lista é recarregada.
fn atualizar_leituras(ctx: &egui::Context, app: &mut AppDag) {
    let geracao = app.biblioteca.geracao_leitor.max(app.geracao);
    let versao = app.biblioteca.rev.versao_lista;
    let (itens, alvos, cadastravel) = {
        let Some(d) = app.biblioteca.revisao.as_ref() else {
            return;
        };
        let itens: Vec<ChaveItem> = d
            .itens
            .iter()
            .map(|i| (i.file_id, i.membro.clone()))
            .collect();
        let alvos: Vec<AlvoCorrecao> = d
            .itens
            .iter()
            .filter(|i| i.campos.iter().any(|c| c.estado == "corrigida"))
            .filter_map(|i| alvo_da_correcao(comandos::alvo_do_item(i)))
            .collect();
        let rev = &app.biblioteca.rev;
        let cadastravel = rev.selecionado.filter(|&s| {
            d.itens
                .iter()
                .find(|i| i.file_id == s)
                .or(rev.concluido.as_ref())
                .is_some_and(|i| i.file_id == s && i.membro.is_none())
        });
        (itens, alvos, cadastravel)
    };

    // Cópias e espaço (colunas da lista).
    let chave = (versao, geracao, itens.len());
    if app.biblioteca.rev.resumos_de != Some(chave) {
        app.biblioteca.rev.resumos_de = Some(chave);
        let p = app
            .leitor
            .consultar(move |c| resumo_de_copias(c, &itens).map_err(erro));
        app.biblioteca.rev.resumos.pedir(p);
    }
    if app.biblioteca.rev.resumos.atualizar()
        && let Some(v) = &app.biblioteca.rev.resumos.dado
    {
        app.biblioteca.rev.resumos_por_item = v
            .iter()
            .map(|r| ((r.file_id, r.membro.clone()), r.clone()))
            .collect();
    }

    // Correções humanas ativas (mostradas no lugar da sugestão).
    let chave = (versao, geracao, alvos.len());
    if app.biblioteca.rev.correcoes_de != Some(chave) {
        app.biblioteca.rev.correcoes_de = Some(chave);
        if alvos.is_empty() {
            app.biblioteca.rev.correcoes.limpar();
            app.biblioteca.rev.correcoes_por_campo.clear();
            app.biblioteca.rev.correcoes_validas = Some(chave);
        } else {
            let p = app
                .leitor
                .consultar(move |c| correcoes_ativas(c, &alvos).map_err(erro));
            app.biblioteca.rev.correcoes.pedir(p);
        }
    }
    if app.biblioteca.rev.correcoes.atualizar() {
        let rev = &mut app.biblioteca.rev;
        rev.correcoes_por_campo = rev
            .correcoes
            .dado
            .iter()
            .flatten()
            .map(|c| ((c.alvo, c.campo.clone()), c.valor.clone()))
            .collect();
        rev.correcoes_validas = rev.correcoes_de;
    }

    // Cadastro do arquivo aberto na A Classificar.
    let rev = &mut app.biblioteca.rev;
    let Some(alvo) = cadastravel else {
        rev.cadastro.limpar();
        rev.cadastro_de = None;
        return;
    };
    let em_andamento = rev
        .cadastro
        .dado
        .iter()
        .flatten()
        .any(|c| matches!(c.estado.as_str(), "pendente" | "cadastrando"))
        || rev.cadastro_envio.is_some_and(|(f, _)| f == alvo);
    let velho = rev
        .cadastro_lido_em
        .is_none_or(|t| t.elapsed() >= RELER_CADASTRO);
    if rev.cadastro_de != Some((alvo, geracao)) || (em_andamento && velho) {
        rev.cadastro_de = Some((alvo, geracao));
        rev.cadastro_lido_em = Some(Instant::now());
        let p = app
            .leitor
            .consultar(move |c| cadastro_do_arquivo(c, alvo).map_err(erro));
        app.biblioteca.rev.cadastro.pedir(p);
    }
    app.biblioteca.rev.cadastro.atualizar();
    if em_andamento {
        ctx.request_repaint_after(Duration::from_millis(1000));
    }
}

fn desenhar(ui: &mut egui::Ui, app: &mut AppDag) {
    cabecalho(ui, &PAGINA);
    app.bib_quadro(ui.ctx());
    app.bib_carregar(&[Consulta::Revisao]);
    barra(ui, app);
    ui.separator();
    estado_da_consulta(ui, &app.biblioteca, Consulta::Revisao);
    atualizar_leituras(ui.ctx(), app);
    let Some(dados) = app.biblioteca.revisao.as_ref() else {
        return;
    };
    if dados.itens.is_empty() && app.biblioteca.rev.concluido.is_none() {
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
    let espaco = ui.spacing().item_spacing.x;
    let escondida = divisor::previa_escondida(ui.ctx(), ID_PREVIA_ESCONDIDA);
    let modo = modo_do_painel(largura_total, escondida);
    let item = item_do_painel(app);
    let tamanho = egui::vec2(largura_total, altura);
    ui.allocate_ui_with_layout(
        tamanho,
        egui::Layout::left_to_right(egui::Align::Min),
        |ui| {
            if modo == ModoPainel::Lado {
                let util = divisor::largura_util(largura_total, espaco);
                let f_lista = divisor::fracao_entre(
                    ui.ctx(),
                    ID_DIVISOR_LISTA,
                    FRACAO_PADRAO,
                    divisor::FRACAO_MINIMA,
                    0.45,
                );
                let f_previa = divisor::fracao_entre(
                    ui.ctx(),
                    ID_DIVISOR_PREVIA,
                    FRACAO_PADRAO_PREVIA,
                    FRACAO_MINIMA_PREVIA,
                    0.5,
                );
                let t = divisor::dividir_em_tres(largura_total, util, f_lista, f_previa);
                coluna(ui, t.lista, altura, |ui| {
                    lista(ui, app, altura, &mut escolhido, &mut mais);
                });
                divisor::alca_entre(
                    ui,
                    ID_DIVISOR_LISTA,
                    altura,
                    largura_total,
                    (
                        FRACAO_PADRAO,
                        divisor::FRACAO_MINIMA,
                        divisor::maximo_da_lista(largura_total, util, t.previa),
                    ),
                    false,
                );
                coluna(ui, t.meio, altura, |ui| {
                    painel(ui, app, altura, modo, item.as_ref());
                });
                divisor::alca_entre(
                    ui,
                    ID_DIVISOR_PREVIA,
                    altura,
                    largura_total,
                    (
                        FRACAO_PADRAO_PREVIA,
                        FRACAO_MINIMA_PREVIA.max(divisor::PREVIA_MINIMA / largura_total),
                        divisor::maximo_da_previa(largura_total, util, t.lista),
                    ),
                    true,
                );
                coluna(ui, t.previa, altura, |ui| {
                    painel_previa(ui, app, altura, item.as_ref());
                });
            } else {
                let fracao = divisor::fracao(ui.ctx(), ID_DIVISOR_LISTA, FRACAO_PADRAO);
                coluna(ui, (largura_total * fracao).max(60.0), altura, |ui| {
                    lista(ui, app, altura, &mut escolhido, &mut mais);
                });
                divisor::alca(ui, ID_DIVISOR_LISTA, altura, largura_total, FRACAO_PADRAO);
                ui.vertical(|ui| painel(ui, app, altura, modo, item.as_ref()));
            }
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

/// A coluna da esquerda: arquivos com campos pendentes, cópias e espaço.
fn lista(
    ui: &mut egui::Ui,
    app: &mut AppDag,
    altura: f32,
    escolhido: &mut Option<i64>,
    mais: &mut bool,
) {
    let Some(d) = app.biblioteca.revisao.as_ref() else {
        return;
    };
    let rev = &app.biblioteca.rev;
    let sel = rev.selecionado;
    let resumo = |it: &ItemRevisaoInfo| rev.resumo_do_item(&(it.file_id, it.membro.clone()));
    tabela(
        ui,
        "bib-rev-itens",
        &COLUNAS_ITENS,
        d.itens.len(),
        altura - 60.0,
        |c, i| {
            let it = &d.itens[i];
            match c {
                0 => Chave::texto(it.caminho.as_deref().map_or("", nome_do_arquivo)),
                1 => Chave::opt_texto(it.formato.as_deref()),
                2 => Chave::num(it.pendentes),
                3 => Chave::opt_num(resumo(it).map(|r| r.copias)),
                _ => Chave::opt_num(resumo(it).map(|r| r.bytes)),
            }
        },
        |l, i| {
            let it = &d.itens[i];
            let nome = it.caminho.as_deref().map_or_else(
                || format!("arquivo {}", it.file_id),
                |c| texto_puro(nome_do_arquivo(c), 80),
            );
            if l.selecionavel(sel == Some(it.file_id), nome).clicked() {
                *escolhido = Some(it.file_id);
            }
            l.texto(it.formato.clone().unwrap_or_else(|| "—".into()));
            l.texto(it.pendentes.to_string());
            let (copias, espaco) = texto_do_resumo(resumo(it));
            l.texto(copias);
            l.texto(espaco);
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
            *mais = true;
        }
    });
    ui.weak(
        "Cópias: arquivos catalogados com o mesmo conteúdo (tamanho e hash), incluindo livros \
         dentro de contêineres. Espaço: o que todas elas somam.",
    );
}

/// O painel da direita fixo com a visualização (modo [`ModoPainel::Lado`]).
fn painel_previa(ui: &mut egui::Ui, app: &mut AppDag, altura: f32, item: Option<&ItemRevisaoInfo>) {
    let mut esconder = false;
    ui.horizontal(|ui| {
        ui.strong("Visualização");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            esconder = ui
                .small_button("Ocultar")
                .on_hover_text("Esconde a visualização e devolve o espaço aos campos")
                .clicked();
        });
    });
    ui.separator();
    match item {
        Some(it) => aba_visualizacao(ui, app, it, (altura - 40.0).max(200.0)),
        None => {
            ui.weak("Selecione um arquivo da lista para ver a prévia.");
        }
    }
    if esconder {
        divisor::esconder_previa(ui.ctx(), ID_PREVIA_ESCONDIDA, true);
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

fn painel(
    ui: &mut egui::Ui,
    app: &mut AppDag,
    altura: f32,
    modo: ModoPainel,
    item: Option<&ItemRevisaoInfo>,
) {
    let Some(it) = item else {
        ui.add_space(20.0);
        ui.weak(
            "Selecione um arquivo da lista para comparar o extraído, a sugestão e o homologado.",
        );
        return;
    };
    if app.biblioteca.rev.concluido.is_none() {
        app.biblioteca.rev.lembrar_item(it);
    }
    cabecalho_do_item(ui, app, it);
    let abas: &[AbaPainel] = if modo == ModoPainel::Aba {
        &AbaPainel::TODAS
    } else {
        &AbaPainel::SEM_PREVIA
    };
    let mut aba = app.biblioteca.rev.aba;
    if !abas.contains(&aba) {
        aba = AbaPainel::Campos;
    }
    let mut exibir_previa = false;
    ui.horizontal(|ui| {
        for a in abas {
            ui.selectable_value(&mut aba, *a, a.rotulo());
        }
        if modo == ModoPainel::Oculta {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                exibir_previa = ui
                    .small_button("Exibir visualização")
                    .on_hover_text("Mostra de novo a visualização ao lado dos campos")
                    .clicked();
            });
        }
    });
    app.biblioteca.rev.abrir_aba(aba);
    if exibir_previa {
        divisor::esconder_previa(ui.ctx(), ID_PREVIA_ESCONDIDA, false);
    }
    ui.separator();
    match aba {
        AbaPainel::Campos => aba_campos(ui, app, it, altura),
        AbaPainel::Copias => aba_copias(ui, app, it, altura),
        AbaPainel::Visualizacao => aba_visualizacao(ui, app, it, altura),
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
    let alvo = comandos::alvo_do_item(it);
    let caixa = CaixaDoCabecalho {
        estado: marcacao_do_item(it, &escolhidos),
        ativa: !campos_marcaveis(it).is_empty(),
        dica: "Selecionar todos os campos pendentes deste arquivo",
    };
    if let Some(e) = &app.biblioteca.rev.correcoes.erro {
        ui.colored_label(
            ui.visuals().warn_fg_color,
            format!(
                "Não foi possível ler as correções feitas: {}. A sugestão original aparece no lugar.",
                texto_puro(e, 200)
            ),
        );
    }
    let rev = &app.biblioteca.rev;
    // O que a célula "Sugestão do DAG" mostra: a correção humana vence a sugestão.
    let exibicao = |f: &CampoLadoALado| {
        exibicao_da_sugestao(
            &f.estado,
            texto_de_sugestao(f.sugerido.as_deref(), &f.sugerido_lista),
            rev.busca_de_correcao(alvo, &f.campo),
        )
    };
    let marcar_todos = tabela_com_caixa(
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
                3 => Chave::texto(&exibicao(f).texto),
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
                    let ex = exibicao(f);
                    let texto = texto_puro(&ex.texto, 120);
                    let largura = (ui.available_width() - 24.0).max(40.0);
                    // Valor corrigido por uma pessoa: marcado com ✎ e na cor de destaque.
                    let rotulo = if ex.corrigido {
                        egui::RichText::new(format!("✎ {texto}"))
                            .color(ui.visuals().hyperlink_color)
                    } else {
                        egui::RichText::new(texto.clone())
                    };
                    let r = ui
                        .allocate_ui_with_layout(
                            egui::vec2(largura, ui.spacing().interact_size.y),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.add(
                                    egui::Label::new(rotulo)
                                        .truncate()
                                        .sense(egui::Sense::click()),
                                )
                            },
                        )
                        .inner;
                    let dica = if ex.corrigido {
                        format!(
                            "{texto}\n\nCorrigido por uma pessoa; vale no lugar da sugestão.\n\
                             Sugestão original do DAG: {}",
                            ex.original
                                .as_deref()
                                .map_or_else(|| "—".into(), |o| texto_puro(o, 200))
                        )
                    } else {
                        texto
                    };
                    let r = r.on_hover_text(if pendente && ativo {
                        format!("{dica}\n\nDuplo clique para editar")
                    } else {
                        dica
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
                        p.lote.push(comandos::aceitar(alvo, &f.campo));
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
                        p.lote.push(comandos::rejeitar(alvo, &f.campo));
                    }
                }
            });
        },
        Some(caixa),
    );
    app.biblioteca.rev.texto = texto_edicao;
    if marcar_todos {
        alternar_todos(it, &mut app.biblioteca.rev.escolhidos);
    }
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
    let alvo = comandos::alvo_do_item(it);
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
                    let ok = comandos::corrigir(alvo, campo, &app.biblioteca.rev.texto).is_some();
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

fn cabecalho_do_item(ui: &mut egui::Ui, app: &mut AppDag, it: &ItemRevisaoInfo) {
    let concluido = app.biblioteca.rev.concluido.is_some();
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
        if concluido {
            ui.label(
                "Todos os campos deste arquivo foram decididos; ele saiu da lista de pendentes.",
            );
        }
        cadastro_do_item(ui, app, it);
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

/// Cor do texto do selo de cadastro.
fn cor_do_selo(ui: &egui::Ui, tom: TomSelo) -> egui::Color32 {
    let escuro = ui.visuals().dark_mode;
    match tom {
        TomSelo::Sucesso if escuro => egui::Color32::from_rgb(110, 200, 120),
        TomSelo::Sucesso => egui::Color32::from_rgb(25, 120, 50),
        TomSelo::Andamento => ui.visuals().hyperlink_color,
        TomSelo::Falha => ui.visuals().error_fg_color,
        TomSelo::Neutro => ui.visuals().weak_text_color(),
    }
}

/// O selo do cadastro na A Classificar e o botão "Cadastrar na A Classificar". O estado vem do
/// Catálogo (leitura somente leitura, fora da fila do agente); o cadastro em si é um
/// `BibliotecaCadastrar` com este arquivo, e o resultado (inclusive `calibre_ocupado`) chega
/// pelas notificações da seção.
fn cadastro_do_item(ui: &mut egui::Ui, app: &mut AppDag, it: &ItemRevisaoInfo) {
    let sem_escrita = app.motivo_sem_escrita_config();
    let em_voo = app.biblioteca.acao_em_voo(AcaoBib::Cadastrar);
    let envio = match app.biblioteca.rev.cadastro_envio {
        Some((f, desde)) if f == it.file_id && em_voo => {
            if desde.elapsed() >= ESPERA_ATE_FILA {
                Envio::NaFila
            } else {
                ui.ctx().request_repaint_after(ESPERA_ATE_FILA);
                Envio::Enviando
            }
        }
        _ => Envio::Nenhum,
    };
    if !em_voo {
        app.biblioteca.rev.cadastro_envio = None;
    }
    let cad = app.biblioteca.rev.cadastro.dado.clone().flatten();
    let selo = if it.membro.is_some() {
        Selo {
            texto: "Livro dentro de contêiner: não se cadastra pelo Membro".into(),
            tom: TomSelo::Neutro,
        }
    } else {
        selo_do_cadastro(cad.as_ref(), envio)
    };
    let motivo = motivo_sem_cadastro(
        it,
        cad.as_ref(),
        Bloqueios {
            sem_escrita,
            sem_destino: app.biblioteca.a_classificar().is_none(),
            em_voo,
        },
    );
    let mut cadastrar = false;
    ui.horizontal_wrapped(|ui| {
        let cor = cor_do_selo(ui, selo.tom);
        ui.label(egui::RichText::new(format!("● {}", selo.texto)).color(cor))
            .on_hover_text(
                "Estado do cadastro deste arquivo na biblioteca A Classificar (lido do Catálogo)",
            );
        if matches!(envio, Envio::Enviando | Envio::NaFila) {
            ui.spinner();
        }
        let b = ui.add_enabled(
            motivo.is_none(),
            egui::Button::new("Cadastrar na A Classificar"),
        );
        cadastrar = match &motivo {
            Some(m) => b.on_disabled_hover_text(m.as_str()).clicked(),
            None => b
                .on_hover_text(
                    "Copia o arquivo para a biblioteca A Classificar (calibredb; o Calibre precisa \
                     estar fechado). O arquivo original não é alterado.",
                )
                .clicked(),
        };
    });
    if let Some(m) = app.biblioteca.bloqueio_calibre.clone() {
        let mut dispensar = false;
        ui.horizontal_wrapped(|ui| {
            ui.colored_label(
                ui.visuals().warn_fg_color,
                format!(
                    "Atenção: o Calibre está ocupado ({}). Feche o Calibre e cadastre de novo; \
                     nada foi gravado.",
                    texto_puro(&m, 160)
                ),
            );
            dispensar = ui.small_button("Entendi").clicked();
        });
        if dispensar {
            app.biblioteca.bloqueio_calibre = None;
        }
    }
    erro_da_acao(ui, &app.biblioteca, &[AcaoBib::Cadastrar]);
    if cadastrar && app.bib_acao(AcaoBib::Cadastrar, comandos::cadastrar(vec![it.file_id])) {
        app.biblioteca.rev.cadastro_envio = Some((it.file_id, Instant::now()));
    }
}

fn lote_do_item(ui: &mut egui::Ui, app: &AppDag, it: &ItemRevisaoInfo, p: &mut Pedido, pode: bool) {
    // Só os campos marcados deste arquivo (os de outros itens não entram no lote).
    let n = app
        .biblioteca
        .rev
        .escolhidos
        .iter()
        .filter(|k| k.0 == it.file_id)
        .count();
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
        && let Some(d) = app
            .biblioteca
            .rev
            .confirmar_edicao(comandos::alvo_do_item(it))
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

    fn texto_do_quadro_com(ctx: &egui::Context, app: &mut AppDag, largura: f32) -> String {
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
                egui::vec2(largura, 800.0),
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

    fn texto_do_quadro(ctx: &egui::Context, app: &mut AppDag) -> String {
        texto_do_quadro_com(ctx, app, 1280.0)
    }

    fn app_de_teste() -> (tempfile::TempDir, AppDag) {
        let tmp = tempfile::tempdir().unwrap();
        let app = AppDag::novo(
            crate::app::ConfigApp::com_caminho(tmp.path().join("dados/c.sqlite")).em_processo(),
        );
        (tmp, app)
    }

    fn com_itens(app: &mut AppDag, itens: Vec<ItemRevisaoInfo>) {
        app.biblioteca.pendentes.clear();
        app.biblioteca.revisao = Some(super::super::DadosRevisao {
            total_pendentes: itens.len() as i64,
            itens,
            proximo: None,
        });
    }

    fn quadros(ctx: &egui::Context, app: &mut AppDag, largura: f32) -> String {
        let mut t = String::new();
        // Dá tempo às leituras do Catálogo (thread leitora) de chegarem entre um quadro e outro.
        for _ in 0..20 {
            t = texto_do_quadro_com(ctx, app, largura);
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        t
    }

    #[test]
    fn lista_tem_as_colunas_campos_copias_e_espaco_e_nao_tem_pendentes() {
        let (_tmp, mut app) = app_de_teste();
        let mut i = item(1, &["titulo"]);
        i.caminho = Some("/livros/a.pdf".into());
        i.formato = Some("pdf".into());
        i.pendentes = 1;
        com_itens(&mut app, vec![i]);
        let ctx = egui::Context::default();
        let t = quadros(&ctx, &mut app, 1280.0);
        for rotulo in ["Campos", "Cópias", "Espaço"] {
            assert!(t.contains(rotulo), "falta {rotulo}:\n{t}");
        }
        assert!(!t.contains("Pendentes"), "{t}");
    }

    #[test]
    fn largura_decide_entre_visualizacao_ao_lado_e_como_aba() {
        let (_tmp, mut app) = app_de_teste();
        let mut i = item(1, &["titulo"]);
        i.caminho = Some("/livros/a.txt".into());
        i.formato = Some("txt".into());
        i.pendentes = 1;
        com_itens(&mut app, vec![i]);
        app.biblioteca.rev.selecionar(1);
        // Larga: a visualização tem painel próprio e continua visível na aba Campos.
        let ctx = egui::Context::default();
        let larga = quadros(&ctx, &mut app, 1500.0);
        assert!(larga.contains("não tem visualização"), "{larga}");
        assert!(larga.contains("Sugestão do DAG"), "{larga}");
        assert!(larga.contains("Ocultar"), "{larga}");
        // Estreita: volta a ser a aba "Visualização" (a aba aberta é a de Campos).
        let ctx = egui::Context::default();
        let estreita = quadros(&ctx, &mut app, 900.0);
        assert!(estreita.contains("Visualização"), "{estreita}");
        assert!(!estreita.contains("não tem visualização"), "{estreita}");
        assert!(!estreita.contains("Ocultar"), "{estreita}");
        app.biblioteca.rev.abrir_aba(AbaPainel::Visualizacao);
        let aba = quadros(&ctx, &mut app, 900.0);
        assert!(aba.contains("não tem visualização"), "{aba}");
        // Escondida pelo usuário numa janela larga: só as abas Campos e Cópias e o botão de
        // exibir de novo; a aba "Visualização" some e a aba aberta cai em Campos.
        let ctx = egui::Context::default();
        divisor::esconder_previa(&ctx, ID_PREVIA_ESCONDIDA, true);
        let oculta = quadros(&ctx, &mut app, 1500.0);
        assert!(oculta.contains("Exibir visualização"), "{oculta}");
        assert!(!oculta.contains("não tem visualização"), "{oculta}");
        assert!(oculta.contains("Sugestão do DAG"), "{oculta}");
    }

    #[test]
    fn modo_do_painel_pela_largura_e_pela_escolha() {
        assert_eq!(modo_do_painel(1600.0, false), ModoPainel::Lado);
        assert_eq!(modo_do_painel(1600.0, true), ModoPainel::Oculta);
        // Janela estreita ignora o "esconder": a visualização é a aba.
        assert_eq!(modo_do_painel(800.0, false), ModoPainel::Aba);
        assert_eq!(modo_do_painel(800.0, true), ModoPainel::Aba);
    }

    #[test]
    fn campo_corrigido_mostra_o_valor_corrigido_e_guarda_a_sugestao_original() {
        use BuscaCorrecao::{Carregando, Nenhuma, Valor};
        let orig = || Some("Scanned Document".to_string());
        // Pendente: a sugestão do DAG.
        let e = exibicao_da_sugestao("pendente", orig(), Valor("ignorado"));
        assert_eq!((e.texto.as_str(), e.corrigido), ("Scanned Document", false));
        // Corrigida: o valor corrigido no lugar, com a original para a dica.
        let e = exibicao_da_sugestao("corrigida", orig(), Valor("Dom Casmurro"));
        assert_eq!((e.texto.as_str(), e.corrigido), ("Dom Casmurro", true));
        assert_eq!(e.original.as_deref(), Some("Scanned Document"));
        // Lista corrigida (separada por `|`) aparece como as sugestões: ` & `.
        let e = exibicao_da_sugestao("corrigida", orig(), Valor("Machado de Assis| Outro"));
        assert_eq!(e.texto, "Machado de Assis & Outro");
        // Enquanto a correção é lida não se mostra a sugestão velha como se fosse o valor.
        let e = exibicao_da_sugestao("corrigida", orig(), Carregando);
        assert!(e.carregando && !e.corrigido && e.texto == "…");
        // Sem correção achada, volta à sugestão (sem fingir que é correção).
        let e = exibicao_da_sugestao("corrigida", orig(), Nenhuma);
        assert_eq!((e.texto.as_str(), e.corrigido), ("Scanned Document", false));
        let e = exibicao_da_sugestao("aceita", None, Nenhuma);
        assert_eq!(e.texto, "—");
    }

    #[test]
    fn tela_mostra_o_valor_corrigido_lido_do_catalogo_no_lugar_da_sugestao() {
        let tmp = tempfile::tempdir().unwrap();
        let caminho = tmp.path().join("dados/c.sqlite");
        std::fs::create_dir_all(caminho.parent().unwrap()).unwrap();
        {
            let c = dag_store::Catalogo::abrir(&caminho).unwrap();
            let con = c.armazem().conexao();
            for (alvo, id, valor) in [("arquivo", 1, "Dom Casmurro"), ("edicao", 40, "Do Membro")] {
                con.execute(
                    "INSERT INTO decisoes_humanas (alvo_tipo, alvo_id, campo, acao, valor_novo,
                                                   autor, quando)
                     VALUES (?1, ?2, 'titulo', 'corrigir', ?3, 'gui', 1)",
                    rusqlite::params![alvo, id, valor],
                )
                .unwrap();
            }
        }
        let mut app = AppDag::novo(crate::app::ConfigApp::com_caminho(caminho).em_processo());
        let mut a = item(1, &["titulo", "autores"]);
        a.caminho = Some("/livros/a.txt".into());
        a.pendentes = 1;
        a.campos[0].estado = "corrigida".into();
        a.campos[0].sugerido = Some("Scanned Document".into());
        let mut m = item(1, &["titulo"]);
        m.membro = Some("in/livro.pdf".into());
        m.edicao_id = Some(40);
        m.campos[0].estado = "corrigida".into();
        m.campos[0].sugerido = Some("Scanned Document".into());
        m.pendentes = 1;
        com_itens(&mut app, vec![a]);
        app.biblioteca.rev.selecionar(1);
        let ctx = egui::Context::default();
        let t = quadros(&ctx, &mut app, 1500.0);
        assert!(t.contains("Dom Casmurro"), "{t}");
        assert!(
            !t.contains("Scanned Document\n"),
            "ainda mostra a sugestão velha:\n{t}"
        );
        // O Membro de um contêiner se decide (e se lê) pela Edição, não pelo arquivo do contêiner.
        com_itens(&mut app, vec![m]);
        app.biblioteca.rev.reconciliar(&[]);
        app.biblioteca.rev.selecionar(1);
        let t = quadros(&ctx, &mut app, 1500.0);
        assert!(t.contains("Do Membro"), "{t}");
        assert!(!t.contains("Dom Casmurro"), "{t}");
    }

    #[test]
    fn selecionar_todos_marca_so_os_pendentes_deste_item_e_alterna() {
        let mut it = item(1, &["titulo", "autores", "tags"]);
        it.campos[2].estado = "aceita".into();
        let mut esc = BTreeSet::new();
        esc.insert((2, "titulo".to_string()));
        assert_eq!(marcacao_do_item(&it, &esc), Marcacao::Nenhuma);
        esc.insert((1, "titulo".to_string()));
        assert_eq!(marcacao_do_item(&it, &esc), Marcacao::Parcial);
        // Clique com marcação parcial: marca todos os pendentes (nunca o decidido).
        alternar_todos(&it, &mut esc);
        assert_eq!(marcacao_do_item(&it, &esc), Marcacao::Todas);
        assert!(esc.contains(&(1, "autores".into())) && !esc.contains(&(1, "tags".into())));
        // Outro item não é afetado.
        assert!(esc.contains(&(2, "titulo".into())));
        // Clique com tudo marcado: desmarca só os deste item.
        alternar_todos(&it, &mut esc);
        assert_eq!(marcacao_do_item(&it, &esc), Marcacao::Nenhuma);
        assert!(esc.contains(&(2, "titulo".into())));
        // Item sem campo pendente: nada a marcar.
        let mut vazio = item(3, &["titulo"]);
        vazio.campos[0].estado = "aceita".into();
        assert_eq!(marcacao_do_item(&vazio, &esc), Marcacao::Nenhuma);
        assert!(campos_marcaveis(&vazio).is_empty());
    }

    #[test]
    fn item_todo_decidido_sai_da_lista_mas_continua_aberto_como_concluido() {
        let mut ui = Ui::default();
        let it = item(1, &["titulo", "autores"]);
        ui.selecionar(1);
        ui.lembrar_item(&it);
        // A lista nova não tem mais o item: ele fica aberto, sem campo pendente.
        ui.reconciliar(&[item(2, &["titulo"])]);
        assert_eq!(ui.selecionado, Some(1));
        let c = ui.concluido.clone().unwrap();
        assert_eq!(c.pendentes, 0);
        assert!(c.campos.iter().all(|f| !campo_pendente(&f.estado)));
        // Continua assim em listas seguintes; escolher outro arquivo o descarta.
        ui.reconciliar(&[item(2, &["titulo"])]);
        assert!(ui.concluido.is_some());
        ui.selecionar(2);
        assert!(ui.concluido.is_none());
        // Se o item volta à lista (nova sugestão pendente), deixa de ser "concluído".
        ui.selecionar(1);
        ui.lembrar_item(&it);
        ui.reconciliar(&[]);
        assert!(ui.concluido.is_some());
        ui.reconciliar(&[item(1, &["titulo"])]);
        assert!(ui.concluido.is_none() && ui.selecionado == Some(1));
    }

    #[test]
    fn selo_e_botao_de_cadastro_pelo_estado() {
        let cad = |estado: &str, calibre: Option<i64>, erro: Option<&str>| CadastroDoArquivo {
            cadastro_id: 1,
            file_id: 1,
            estado: estado.into(),
            calibre_id: calibre,
            erro: erro.map(Into::into),
            atualizado_em: 1,
        };
        let sel = |c: Option<&CadastroDoArquivo>, e| selo_do_cadastro(c, e);
        let s = sel(None, Envio::Nenhum);
        assert_eq!(
            (s.texto.as_str(), s.tom),
            ("Ainda não cadastrado", TomSelo::Neutro)
        );
        let s = sel(Some(&cad("cadastrado", Some(42), None)), Envio::Nenhum);
        assert_eq!(s.tom, TomSelo::Sucesso);
        assert!(s.texto.contains("Cadastrado na A Classificar") && s.texto.contains("42"));
        let s = sel(Some(&cad("pendente", None, None)), Envio::Nenhum);
        assert_eq!(s.texto, "Cadastro pendente");
        let s = sel(Some(&cad("cadastrando", None, None)), Envio::Nenhum);
        assert_eq!(
            (s.texto.as_str(), s.tom),
            ("Cadastrando…", TomSelo::Andamento)
        );
        let s = sel(
            Some(&cad("falhou", None, Some("calibredb saiu 1"))),
            Envio::Nenhum,
        );
        assert_eq!(
            (s.texto.as_str(), s.tom),
            ("Falhou: calibredb saiu 1", TomSelo::Falha)
        );
        // Removido (do Calibre) conta como não cadastrado.
        let s = sel(Some(&cad("removido", Some(7), None)), Envio::Nenhum);
        assert_eq!(s.texto, "Ainda não cadastrado");
        // Um pedido em espera vence o estado lido; passada a espera, "na fila".
        let s = sel(None, Envio::Enviando);
        assert_eq!(s.tom, TomSelo::Andamento);
        let s = sel(None, Envio::NaFila);
        assert!(s.texto.contains("fila"), "{}", s.texto);
    }

    #[test]
    fn cadastrar_so_com_zero_pendentes_e_fora_de_conteiner() {
        let livre = Bloqueios::default();
        let mut it = item(1, &["titulo", "autores"]);
        it.pendentes = 2;
        let m = motivo_sem_cadastro(&it, None, livre).unwrap();
        assert!(m.contains("2 campo(s) pendente(s)"), "{m}");
        // Tudo decidido: pode.
        it.pendentes = 0;
        for c in &mut it.campos {
            c.estado = "aceita".into();
        }
        assert_eq!(motivo_sem_cadastro(&it, None, livre), None);
        // Um campo ainda pendente (contador defasado) também bloqueia.
        it.campos[1].estado = "pendente".into();
        assert!(motivo_sem_cadastro(&it, None, livre).is_some());
        it.campos[1].estado = "rejeitada".into();
        // Membro de contêiner: o agente recusa.
        let mut membro = it.clone();
        membro.membro = Some("in/livro.pdf".into());
        let m = motivo_sem_cadastro(&membro, None, livre).unwrap();
        assert!(m.contains("Membro") && m.contains("recusa"), "{m}");
        // Bloqueios de ambiente.
        let sem = Bloqueios {
            sem_escrita: Some("A janela está somente leitura."),
            ..livre
        };
        assert_eq!(
            motivo_sem_cadastro(&it, None, sem).as_deref(),
            Some("A janela está somente leitura.")
        );
        let sem_destino = Bloqueios {
            sem_destino: true,
            ..livre
        };
        assert!(
            motivo_sem_cadastro(&it, None, sem_destino)
                .unwrap()
                .contains("A Classificar")
        );
        let em_voo = Bloqueios {
            em_voo: true,
            ..livre
        };
        assert!(motivo_sem_cadastro(&it, None, em_voo).is_some());
        // Já cadastrado ou em andamento: não duplica; falhou pode tentar de novo.
        let cad = |e: &str| CadastroDoArquivo {
            cadastro_id: 1,
            file_id: 1,
            estado: e.into(),
            calibre_id: Some(9),
            erro: None,
            atualizado_em: 1,
        };
        assert!(motivo_sem_cadastro(&it, Some(&cad("cadastrado")), livre).is_some());
        assert!(motivo_sem_cadastro(&it, Some(&cad("cadastrando")), livre).is_some());
        assert_eq!(motivo_sem_cadastro(&it, Some(&cad("falhou")), livre), None);
    }

    #[test]
    fn texto_do_resumo_mostra_reticencias_ate_chegar_e_marca_o_teto() {
        assert_eq!(texto_do_resumo(None), ("…".to_string(), "…".to_string()));
        let r = ResumoDeCopias {
            file_id: 1,
            membro: None,
            copias: 3,
            bytes: 3 * 1024 * 1024,
            truncado: false,
        };
        let (c, e) = texto_do_resumo(Some(&r));
        assert_eq!(c, "3");
        assert!(e.contains("MiB") && !e.ends_with('+'), "{e}");
        let r = ResumoDeCopias {
            truncado: true,
            copias: 10_000,
            ..r
        };
        let (c, e) = texto_do_resumo(Some(&r));
        assert!(c.ends_with('+') && e.ends_with('+'), "{c} {e}");
    }

    #[test]
    fn alvo_da_correcao_segue_o_alvo_da_decisao() {
        assert_eq!(
            alvo_da_correcao(AlvoRevisao::Arquivo(3)),
            Some(AlvoCorrecao::Arquivo(3))
        );
        assert_eq!(
            alvo_da_correcao(AlvoRevisao::Edicao(4)),
            Some(AlvoCorrecao::Edicao(4))
        );
        assert_eq!(alvo_da_correcao(AlvoRevisao::Obra(5)), None);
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
        let alvo = AlvoRevisao::Arquivo(7);
        let d = ui.confirmar_edicao(alvo);
        assert_eq!(d, comandos::corrigir(alvo, "titulo", "  Dom Casmurro "));
        assert!(d.is_some());
        assert_eq!(ui.corrigindo, None);
        // Valor vazio não é correção: o editor continua aberto.
        ui.iniciar_edicao((7, "titulo".into()), "   ".into());
        assert_eq!(ui.confirmar_edicao(alvo), None);
        assert!(ui.corrigindo.is_some());
        // Esc cancela sem gerar comando.
        ui.cancelar_edicao();
        assert_eq!(ui.corrigindo, None);
        assert_eq!(ui.confirmar_edicao(alvo), None);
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
