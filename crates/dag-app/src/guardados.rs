//! Guardados na GUI (ADR 0010): lista, busca, detalhe e abertura da mídia no instante de um
//! trecho. Tudo o que lê vai pelo leitor somente-leitura; tudo o que grava (aceitar ou recusar
//! Tag Sugerida) vai ao agente como `Comando::Guardados`, os mesmos pedidos que o Chico Hub usa.
//! Dado e estado puros (sem egui), para testar sem display.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use dag_core::{
    AcaoGuardados, AchadoBusca, Comando, EstadoGuardado, EstadoTranscricao, GuardadoInfo,
    OrigemAchado,
};
use dag_store::guardados::{self as db, SegmentoTranscricao};

use crate::leitor::{Carga, Leitor, erro};

pub mod previa;

/// Guardados por carga da lista.
const LIMITE_LISTA: u32 = 500;
/// Achados por busca.
const LIMITE_BUSCA: u32 = 100;
/// Chave da configuração dos Guardados no Catálogo (`dag-guardados/src/config.rs`).
const CHAVE_CONFIG: &str = "guardados.config";

// ----------------------------------------------------------------------------- formatação

/// `m:ss` (ou `h:mm:ss` a partir de uma hora); segundos fracionários arredondam para baixo.
/// Valor ausente, negativo ou não finito vira `—`.
#[must_use]
pub fn minutagem(s: Option<f64>) -> String {
    let Some(s) = s.filter(|s| s.is_finite() && *s >= 0.0) else {
        return "—".into();
    };
    // Truncamento intencional: `[00:59.9]` ainda é o minuto 0:59.
    let total = s as u64;
    let (h, m, seg) = (total / 3600, (total / 60) % 60, total % 60);
    if h > 0 {
        format!("{h}:{m:02}:{seg:02}")
    } else {
        format!("{m}:{seg:02}")
    }
}

/// Estado em uma frase curta: mídia e, havendo mídia, a Transcrição.
#[must_use]
pub fn rotulo_estado(e: EstadoGuardado, t: EstadoTranscricao) -> String {
    match e {
        EstadoGuardado::Pendente => "na fila".into(),
        EstadoGuardado::Baixando => "baixando".into(),
        EstadoGuardado::SemMidia => "sem mídia".into(),
        EstadoGuardado::Removido => "removido".into(),
        EstadoGuardado::ComMidia => match t {
            EstadoTranscricao::Pendente => "com mídia, transcrição pendente".into(),
            EstadoTranscricao::Pronta => "com mídia, transcrição pronta".into(),
            EstadoTranscricao::Desistiu => "com mídia, transcrição falhou".into(),
            EstadoTranscricao::SemMidia => "com mídia".into(),
        },
    }
}

/// Nome da plataforma com a inicial maiúscula (`youtube` vira `Youtube`); vazio vira `—`.
#[must_use]
pub fn rotulo_plataforma(p: &str) -> String {
    let mut c = p.trim().chars();
    match c.next() {
        None => "—".into(),
        Some(i) => i.to_uppercase().chain(c).collect(),
    }
}

/// Título para mostrar: o título, ou o link quando o download ainda não trouxe um.
#[must_use]
pub fn titulo_ou_link(titulo: Option<&str>, url: &str) -> String {
    titulo
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or(url)
        .to_string()
}

/// Tags em uma linha (`#a #b`); vazio vira `—`.
#[must_use]
pub fn linha_de_tags(tags: &[String]) -> String {
    if tags.is_empty() {
        "—".into()
    } else {
        tags.iter()
            .map(|t| format!("#{t}"))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// Parte de um trecho da busca: o texto e se ele casou com o termo.
pub type ParteTrecho = (String, bool);

/// Separa o trecho do FTS (`antes [casado] depois`) em partes, para destacar o que casou.
/// Colchete sem par fica como texto comum.
#[must_use]
pub fn partes_do_trecho(trecho: &str) -> Vec<ParteTrecho> {
    let mut partes: Vec<ParteTrecho> = Vec::new();
    let mut resto = trecho;
    while let Some(i) = resto.find('[') {
        let Some(j) = resto[i + 1..].find(']') else {
            break;
        };
        if i > 0 {
            partes.push((resto[..i].to_string(), false));
        }
        partes.push((resto[i + 1..i + 1 + j].to_string(), true));
        resto = &resto[i + j + 2..];
    }
    if !resto.is_empty() {
        partes.push((resto.to_string(), false));
    }
    partes
}

/// Onde o termo casou, em palavras.
#[must_use]
pub fn rotulo_origem(o: OrigemAchado) -> &'static str {
    match o {
        OrigemAchado::Transcricao => "transcrição",
        OrigemAchado::Titulo => "título",
        OrigemAchado::Texto => "texto",
        OrigemAchado::Tags => "tags",
        OrigemAchado::Autor => "autor",
        OrigemAchado::Descricao => "descrição",
        OrigemAchado::Hashtags => "hashtags",
        OrigemAchado::Documento => "documento",
        OrigemAchado::Ocr => "texto da foto",
        OrigemAchado::Pagina => "página capturada",
    }
}

// --------------------------------------------------------------------------------- filtros

/// Recorte da lista por estado.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FiltroEstado {
    #[default]
    Todos,
    Baixando,
    ComMidia,
    SemMidia,
    TranscricaoPendente,
    TranscricaoPronta,
}

impl FiltroEstado {
    pub const TODOS: [Self; 6] = [
        Self::Todos,
        Self::Baixando,
        Self::ComMidia,
        Self::SemMidia,
        Self::TranscricaoPendente,
        Self::TranscricaoPronta,
    ];

    #[must_use]
    pub fn rotulo(self) -> &'static str {
        match self {
            Self::Todos => "Todos",
            Self::Baixando => "Baixando",
            Self::ComMidia => "Com mídia",
            Self::SemMidia => "Sem mídia",
            Self::TranscricaoPendente => "Transcrição pendente",
            Self::TranscricaoPronta => "Transcrição pronta",
        }
    }

    /// O Guardado entra no recorte? "Baixando" inclui os da fila que ainda não começaram.
    #[must_use]
    pub fn aceita(self, g: &GuardadoInfo) -> bool {
        match self {
            Self::Todos => true,
            Self::Baixando => matches!(
                g.estado,
                EstadoGuardado::Baixando | EstadoGuardado::Pendente
            ),
            Self::ComMidia => g.estado == EstadoGuardado::ComMidia,
            Self::SemMidia => g.estado == EstadoGuardado::SemMidia,
            Self::TranscricaoPendente => g.transcricao == EstadoTranscricao::Pendente,
            Self::TranscricaoPronta => g.transcricao == EstadoTranscricao::Pronta,
        }
    }
}

/// Filtros da lista (feitos na GUI sobre o que foi carregado).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filtro {
    pub estado: FiltroEstado,
    /// Tag exigida (sem `#`; comparada sem diferenciar maiúsculas); vazio = qualquer.
    pub tag: String,
}

/// Índices dos Guardados que passam no filtro, na ordem recebida (mais recentes primeiro).
#[must_use]
pub fn filtrar(itens: &[GuardadoInfo], f: &Filtro) -> Vec<usize> {
    let tag = f.tag.trim().trim_start_matches('#').to_lowercase();
    itens
        .iter()
        .enumerate()
        .filter(|(_, g)| f.estado.aceita(g))
        .filter(|(_, g)| tag.is_empty() || g.tags.iter().any(|t| t.to_lowercase() == tag))
        .map(|(i, _)| i)
        .collect()
}

// ------------------------------------------------------------------------ mídia e abertura

/// Caminho da mídia: raiz da Pasta dos Guardados, subpasta e nome do arquivo. Recusa nomes que
/// saiam da pasta (`..`, caminho absoluto), por segurança com dado vindo do Catálogo.
#[must_use]
pub fn caminho_da_midia(raiz: &Path, pasta: Option<&str>, midia: Option<&str>) -> Option<PathBuf> {
    let (pasta, midia) = (pasta?, midia?);
    let relativo = Path::new(pasta).join(midia);
    relativo
        .components()
        .all(|c| matches!(c, Component::Normal(_)))
        .then(|| raiz.join(relativo))
}

/// Pasta dos Guardados na configuração gravada no Catálogo (JSON de `guardados.config`).
#[must_use]
pub fn pasta_da_config(json: &str) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(json)
        .ok()?
        .get("pasta")?
        .as_str()
        .map(str::to_string)
        .filter(|p| !p.is_empty())
}

/// Argumentos do mpv para tocar `arquivo` a partir de `inicio_s` (`--start=<s>`). O arquivo vai
/// depois de `--`, para um nome que comece com `-` nunca virar opção.
#[must_use]
pub fn argumentos_do_mpv(arquivo: &Path, inicio_s: f64) -> Vec<String> {
    let inicio = if inicio_s.is_finite() && inicio_s > 0.0 {
        inicio_s
    } else {
        0.0
    };
    let mut inicio = format!("{inicio:.2}");
    while inicio.ends_with('0') {
        inicio.pop();
    }
    if inicio.ends_with('.') {
        inicio.pop();
    }
    vec![
        format!("--start={inicio}"),
        "--".into(),
        arquivo.to_string_lossy().into_owned(),
    ]
}

/// Só links `http://` e `https://` vão para o navegador do sistema.
#[must_use]
pub fn link_abrivel(url: &str) -> bool {
    let u = url.trim().to_ascii_lowercase();
    (u.starts_with("http://") || u.starts_with("https://")) && !u.contains(char::is_whitespace)
}

/// Como a mídia foi aberta.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Abertura {
    /// No mpv, no instante pedido.
    Mpv,
    /// O mpv não está instalado: abriu no programa padrão (`xdg-open`), sem posicionar.
    Padrao,
}

/// Lança um programa sem esperar por ele e sem shell.
pub type Lancar<'a> = &'a dyn Fn(&str, &[String]) -> std::io::Result<()>;

/// Abre a mídia no mpv; sem mpv instalado cai para o `xdg-open`. O lançador é injetável.
///
/// # Errors
/// Mensagem clara quando nem o mpv nem o `xdg-open` puderam ser lançados, ou o mpv falhou.
pub fn abrir_midia_com(
    lancar: Lancar<'_>,
    arquivo: &Path,
    inicio_s: f64,
) -> Result<Abertura, String> {
    match lancar("mpv", &argumentos_do_mpv(arquivo, inicio_s)) {
        Ok(()) => Ok(Abertura::Mpv),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            lancar("xdg-open", &[arquivo.to_string_lossy().into_owned()])
                .map(|()| Abertura::Padrao)
                .map_err(|e| {
                    format!(
                        "O mpv não está instalado e o xdg-open falhou ({e}). Instale o mpv para \
                         abrir o vídeo no instante do trecho."
                    )
                })
        }
        Err(e) => Err(format!("Não foi possível lançar o mpv: {e}")),
    }
}

/// Abre o link no navegador do sistema (`xdg-open`).
///
/// # Errors
/// Link que não é `http(s)` ou falha ao lançar.
pub fn abrir_link_com(lancar: Lancar<'_>, url: &str) -> Result<(), String> {
    if !link_abrivel(url) {
        return Err("O link não é um endereço http(s) válido.".into());
    }
    lancar("xdg-open", &[url.trim().to_string()])
        .map_err(|e| format!("Não foi possível lançar o xdg-open: {e}"))
}

/// Lançador real: processo destacado da GUI (grupo próprio, sem terminal), colhido por uma
/// thread para não deixar zumbi. Nunca bloqueia a interface.
pub fn lancar_destacado(programa: &str, args: &[String]) -> std::io::Result<()> {
    use std::os::unix::process::CommandExt;
    let mut filho = std::process::Command::new(programa)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()?;
    std::thread::spawn(move || {
        let _ = filho.wait();
    });
    Ok(())
}

/// Abre mídia e link (injetável nos testes das páginas).
pub trait Abridor: Send + Sync + std::fmt::Debug {
    /// # Errors
    /// Ver [`abrir_midia_com`].
    fn midia(&self, arquivo: &Path, inicio_s: f64) -> Result<Abertura, String>;
    /// # Errors
    /// Ver [`abrir_link_com`].
    fn link(&self, url: &str) -> Result<(), String>;
    /// Abre uma imagem (ou PDF) no visualizador do sistema (`xdg-open`).
    /// # Errors
    /// Falha ao lançar o `xdg-open`.
    fn imagem(&self, arquivo: &Path) -> Result<(), String>;
}

/// Abridor real (mpv, com `xdg-open` de reserva).
#[derive(Debug, Default)]
pub struct AbridorSistema;

impl Abridor for AbridorSistema {
    fn midia(&self, arquivo: &Path, inicio_s: f64) -> Result<Abertura, String> {
        abrir_midia_com(&lancar_destacado, arquivo, inicio_s)
    }

    fn link(&self, url: &str) -> Result<(), String> {
        abrir_link_com(&lancar_destacado, url)
    }

    fn imagem(&self, arquivo: &Path) -> Result<(), String> {
        lancar_destacado("xdg-open", &[arquivo.to_string_lossy().into_owned()])
            .map_err(|e| format!("Não foi possível lançar o xdg-open: {e}"))
    }
}

// ----------------------------------------------------------------------------- comandos

/// Aceita Tags Sugeridas de um Guardado (vazio = todas), como o Chico Hub.
#[must_use]
pub fn comando_aceitar_tags(id: i64, tags: Vec<String>) -> Comando {
    Comando::Guardados {
        acao: AcaoGuardados::TagsAceitar { id, tags },
    }
}

/// Recusa Tags Sugeridas de um Guardado (vazio = todas), como o Chico Hub.
#[must_use]
pub fn comando_recusar_tags(id: i64, tags: Vec<String>) -> Comando {
    Comando::Guardados {
        acao: AcaoGuardados::TagsRecusar { id, tags },
    }
}

// ---------------------------------------------------------------------------------- dados

/// A lista carregada.
#[derive(Debug, Clone, Default)]
pub struct ListaGuardados {
    /// Mais recentes primeiro.
    pub itens: Vec<GuardadoInfo>,
    /// Pasta dos Guardados (raiz das mídias), se configurada.
    pub raiz: Option<String>,
}

/// Um Guardado aberto no painel de detalhe.
#[derive(Debug, Clone)]
pub struct Detalhe {
    pub info: GuardadoInfo,
    pub segmentos: Vec<SegmentoTranscricao>,
    pub raiz: Option<String>,
    /// Falantes da Transcrição (vazio se as vozes ainda não foram separadas).
    pub falantes: Vec<dag_core::FalanteInfo>,
    /// A Captura da Página, se o Guardado tem ou já teve o estágio.
    pub captura: Option<dag_core::CapturaInfo>,
}

impl Detalhe {
    /// Arquivo da mídia, se o Guardado tem mídia e a Pasta dos Guardados está configurada.
    #[must_use]
    pub fn arquivo(&self) -> Option<PathBuf> {
        if self.info.estado != EstadoGuardado::ComMidia {
            return None;
        }
        caminho_da_midia(
            Path::new(self.raiz.as_deref()?),
            self.info.pasta.as_deref(),
            self.info.midia.as_deref(),
        )
    }
}

/// Uma linha rótulo/valor da seção de metadados do detalhe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CampoMeta {
    pub rotulo: String,
    pub valor: String,
}

impl CampoMeta {
    fn novo(rotulo: &str, valor: impl Into<String>) -> Self {
        Self {
            rotulo: rotulo.into(),
            valor: valor.into(),
        }
    }
}

/// Metadados do detalhe, em linhas genéricas. É o ponto de extensão da página: um campo novo do
/// Guardado (Autor completo, Falantes, Captura da Página) entra aqui como mais uma linha, sem
/// mexer no desenho. Campos vazios não aparecem.
#[must_use]
pub fn metadados(d: &Detalhe) -> Vec<CampoMeta> {
    let i = &d.info;
    let mut v = Vec::new();
    let mut p = |rotulo: &str, valor: Option<String>| {
        if let Some(valor) = valor.filter(|x| !x.trim().is_empty()) {
            v.push(CampoMeta::novo(rotulo, valor));
        }
    };
    p("Plataforma", Some(rotulo_plataforma(&i.plataforma)));
    p("Autor", i.autor.clone());
    let det = i.detalhes.as_ref();
    let autor = det.and_then(|x| x.autor.as_ref());
    p("Usuário", autor.and_then(|a| a.usuario.clone()));
    p("Canal", autor.and_then(|a| a.canal.clone()));
    p("Endereço do canal", autor.and_then(|a| a.canal_url.clone()));
    p("Duração", i.duracao_s.map(|s| minutagem(Some(s))));
    p(
        "Publicado em",
        i.data_envio.map(|s| crate::formato::data_s(Some(s))),
    );
    p(
        "Recebido em",
        Some(crate::formato::data_s(Some(i.recebido_em))),
    );
    p(
        "Compartilhado em",
        i.compartilhado_em.map(|s| crate::formato::data_s(Some(s))),
    );
    p(
        "Origem do texto",
        i.origem_texto.as_deref().map(rotulo_origem_texto),
    );
    p("Descrição", det.and_then(|x| x.descricao.clone()));
    p(
        "Hashtags",
        det.filter(|x| !x.hashtags.is_empty()).map(|x| {
            x.hashtags
                .iter()
                .map(|h| format!("#{h}"))
                .collect::<Vec<_>>()
                .join(" ")
        }),
    );
    p(
        "Id na plataforma",
        det.and_then(|x| x.id_plataforma.clone()),
    );
    p(
        "Visualizações",
        det.and_then(|x| x.visualizacoes).map(|n| n.to_string()),
    );
    p(
        "Curtidas",
        det.and_then(|x| x.curtidas).map(|n| n.to_string()),
    );
    p(
        "Comentários",
        det.and_then(|x| x.comentarios).map(|n| n.to_string()),
    );
    p(
        "Legendas",
        det.filter(|x| !x.legendas.is_empty()).map(|x| {
            x.legendas
                .iter()
                .map(|l| {
                    if l.automatica {
                        format!("{} (automática)", l.idioma)
                    } else {
                        l.idioma.clone()
                    }
                })
                .collect::<Vec<_>>()
                .join(", ")
        }),
    );
    if let Some(a) = &i.arquivo {
        p("Nome original", Some(a.nome.clone()));
        p("Tipo do arquivo", Some(a.mime.clone()));
        p("Tamanho", Some(format!("{} bytes", a.tamanho)));
        p("SHA-256", Some(a.sha256.clone()));
    }
    p(
        "Foto tirada em",
        i.capturado_em.map(|s| crate::formato::data_s(Some(s))),
    );
    p("Texto da foto (OCR)", i.ocr_texto.clone());
    p(
        "Texto do PDF",
        match i.extracao {
            dag_core::guardados::EstadoExtracao::NaoSeAplica => None,
            e => Some(e.como_texto().replace('_', " ")),
        },
    );
    p(
        "Falantes",
        (!d.falantes.is_empty()).then(|| {
            d.falantes
                .iter()
                .map(|f| match &f.nome {
                    Some(n) => format!("{} ({n})", f.rotulo),
                    None => f.rotulo.clone(),
                })
                .collect::<Vec<_>>()
                .join(", ")
        }),
    );
    p(
        "Falantes sugeridos",
        d.falantes
            .iter()
            .any(|f| !f.sugeridos.is_empty())
            .then(|| "há nomes sugeridos por decidir".to_string()),
    );
    if let Some(c) = &d.captura {
        p(
            "Captura da página",
            Some(match c.estado.as_str() {
                "pronta" => format!(
                    "feita{} ({} imagens)",
                    c.capturado_em
                        .map(|s| format!(" em {}", crate::formato::data_s(Some(s))))
                        .unwrap_or_default(),
                    c.imagens
                ),
                "desistiu" => "desistiu (veja `retentar`)".to_string(),
                _ => "pendente".to_string(),
            }),
        );
        p("Título da página", c.titulo_da_pagina.clone());
    }
    p("Pasta", i.pasta.clone());
    p("Arquivo", i.midia.clone());
    p(
        "Tentativas de download",
        (i.tentativas > 0).then(|| i.tentativas.to_string()),
    );
    p("Último erro", i.ultimo_erro.clone());
    v
}

fn rotulo_origem_texto(o: &str) -> String {
    match o {
        "typed" => "digitado".into(),
        "voice_service" => "voz (serviço)".into(),
        "voice_device" => "voz (celular)".into(),
        outro => outro.into(),
    }
}

/// Instante em que o clique num segmento abre o vídeo: o início do segmento.
#[must_use]
pub fn instante_do_segmento(s: &SegmentoTranscricao) -> f64 {
    s.inicio_s.max(0.0)
}

// ------------------------------------------------------------------------------- estado

/// Estado da página Guardados.
#[derive(Debug)]
pub struct Estado {
    pub abridor: Arc<dyn Abridor>,
    pub lista: Carga<ListaGuardados>,
    pub filtro: Filtro,
    /// Texto digitado no campo de busca.
    pub busca: String,
    /// Termo da última busca disparada (vazio = mostrando a lista).
    pub termo: String,
    pub achados: Carga<Vec<AchadoBusca>>,
    pub selecionado: Option<i64>,
    pub detalhe: Carga<Detalhe>,
    /// Prévia visual do Guardado aberto (quadro do vídeo, foto, página do PDF, Captura).
    pub previa: previa::EstadoPrevia,
    /// Instante a abrir assim que o detalhe do Guardado escolhido chegar (clique num achado).
    abrir_ao_chegar: Option<(i64, f64)>,
    vista: u64,
    vista_detalhe: Option<(i64, u64)>,
}

impl Default for Estado {
    fn default() -> Self {
        Self {
            abridor: Arc::new(AbridorSistema),
            lista: Carga::default(),
            filtro: Filtro::default(),
            busca: String::new(),
            termo: String::new(),
            achados: Carga::default(),
            selecionado: None,
            detalhe: Carga::default(),
            previa: previa::EstadoPrevia::default(),
            abrir_ao_chegar: None,
            vista: u64::MAX,
            vista_detalhe: None,
        }
    }
}

impl Estado {
    /// Recarrega o que mudou: a lista, a busca e o detalhe, quando o Catálogo mudou. Devolve
    /// uma mensagem de erro de abertura pendente (ou `None`).
    pub fn atualizar(&mut self, leitor: &Leitor, geracao: u64) -> Option<String> {
        if self.vista != geracao {
            self.vista = geracao;
            self.lista.pedir(leitor.consultar(carregar_lista));
            if !self.termo.is_empty() {
                self.pedir_busca(leitor);
            }
        }
        self.lista.atualizar();
        self.achados.atualizar();
        if let Some(id) = self.selecionado
            && self.vista_detalhe != Some((id, geracao))
        {
            self.vista_detalhe = Some((id, geracao));
            self.detalhe
                .pedir(leitor.consultar(move |c| carregar_detalhe(c, id)));
        }
        let chegou = self.detalhe.atualizar();
        if chegou
            && let Some((id, s)) = self.abrir_ao_chegar
            && self.detalhe.dado.as_ref().is_some_and(|d| d.info.id == id)
        {
            self.abrir_ao_chegar = None;
            return self.abrir_midia(s);
        }
        None
    }

    fn pedir_busca(&mut self, leitor: &Leitor) {
        let termo = self.termo.clone();
        self.achados
            .pedir(leitor.consultar(move |c| db::buscar(c, &termo, LIMITE_BUSCA).map_err(erro)));
    }

    /// Dispara a busca do texto do campo; campo vazio volta à lista.
    pub fn buscar(&mut self, leitor: &Leitor) {
        self.termo = self.busca.trim().to_string();
        if self.termo.is_empty() {
            self.achados.limpar();
        } else {
            self.pedir_busca(leitor);
        }
    }

    pub fn limpar_busca(&mut self) {
        self.busca.clear();
        self.termo.clear();
        self.achados.limpar();
    }

    pub fn selecionar(&mut self, id: i64) {
        if self.selecionado != Some(id) {
            self.selecionado = Some(id);
            self.vista_detalhe = None;
            self.detalhe.limpar();
        }
    }

    /// Escolhe o Guardado de um achado e, se o trecho tem instante, abre o vídeo ali.
    pub fn escolher_achado(&mut self, a: &AchadoBusca) -> Option<String> {
        self.selecionar(a.guardado_id);
        let s = a.instante_s?;
        if self
            .detalhe
            .dado
            .as_ref()
            .is_some_and(|d| d.info.id == a.guardado_id)
        {
            return self.abrir_midia(s);
        }
        self.abrir_ao_chegar = Some((a.guardado_id, s));
        None
    }

    /// Abre a mídia do detalhe no instante `inicio_s`. Devolve o aviso a mostrar (sucesso com
    /// reserva ou erro), ou `None` quando abriu no mpv sem problema.
    pub fn abrir_midia(&self, inicio_s: f64) -> Option<String> {
        let Some(d) = self.detalhe.dado.as_ref() else {
            return Some("Escolha um Guardado primeiro.".into());
        };
        let Some(arquivo) = d.arquivo() else {
            return Some(if d.info.estado == EstadoGuardado::ComMidia {
                "A Pasta dos Guardados não está configurada: não sei onde está a mídia.".into()
            } else {
                "Este Guardado ainda não tem mídia baixada.".into()
            });
        };
        if !arquivo.is_file() {
            return Some(format!("A mídia não está em {}.", arquivo.display()));
        }
        match self.abridor.midia(&arquivo, inicio_s) {
            Ok(Abertura::Mpv) => None,
            Ok(Abertura::Padrao) => Some(
                "O mpv não está instalado: abri no programa padrão, sem posicionar no trecho. \
                 Instale o mpv para abrir no instante certo."
                    .into(),
            ),
            Err(e) => Some(e),
        }
    }

    /// Abre uma imagem da prévia no visualizador do sistema. Só abre arquivo que esteja dentro da
    /// Pasta dos Guardados. Devolve o aviso a mostrar, se algo falhou.
    pub fn abrir_imagem(&self, arquivo: &Path) -> Option<String> {
        let raiz = self
            .detalhe
            .dado
            .as_ref()
            .and_then(|d| d.raiz.as_deref())
            .map(Path::new);
        if !raiz.is_some_and(|r| arquivo.starts_with(r)) || !arquivo.is_file() {
            return Some(format!("A imagem não está em {}.", arquivo.display()));
        }
        self.abridor.imagem(arquivo).err()
    }

    /// Link do Guardado escolhido (da lista ou do detalhe já carregado).
    #[must_use]
    pub fn url_selecionada(&self) -> Option<String> {
        let id = self.selecionado?;
        if let Some(d) = self.detalhe.dado.as_ref().filter(|d| d.info.id == id) {
            return Some(d.info.url.clone());
        }
        self.lista
            .dado
            .as_ref()?
            .itens
            .iter()
            .find(|g| g.id == id)
            .map(|g| g.url.clone())
    }

    /// Por que "Abrir no mpv" está desabilitado agora; `None` = pode abrir.
    #[must_use]
    pub fn motivo_sem_video(&self) -> Option<String> {
        if self.selecionado.is_none() {
            return Some("Escolha um Guardado na lista".into());
        }
        let d = self
            .detalhe
            .dado
            .as_ref()
            .filter(|d| Some(d.info.id) == self.selecionado);
        match d {
            None => Some("Carregando o Guardado…".into()),
            Some(d) if d.arquivo().is_none() => {
                Some("Este Guardado não tem mídia baixada para abrir".into())
            }
            Some(_) => None,
        }
    }

    /// Abre o link original no navegador do sistema.
    pub fn abrir_link(&self, url: &str) -> Option<String> {
        self.abridor.link(url).err()
    }
}

fn carregar_lista(c: &rusqlite::Connection) -> Result<ListaGuardados, String> {
    let resumos = db::listar(c, None, None, LIMITE_LISTA).map_err(erro)?;
    let mut itens = Vec::with_capacity(resumos.len());
    for r in resumos {
        if let Some(g) = db::obter(c, r.id).map_err(erro)? {
            itens.push(g);
        }
    }
    Ok(ListaGuardados {
        itens,
        raiz: raiz_dos_guardados(c)?,
    })
}

fn carregar_detalhe(c: &rusqlite::Connection, id: i64) -> Result<Detalhe, String> {
    let info = db::obter(c, id)
        .map_err(erro)?
        .ok_or_else(|| format!("O Guardado {id} não existe mais."))?;
    Ok(Detalhe {
        segmentos: db::segmentos(c, id).map_err(erro)?,
        raiz: raiz_dos_guardados(c)?,
        falantes: dag_store::guardados_falantes::listar_falantes(c, id).map_err(erro)?,
        captura: dag_store::guardados_falantes::captura_info(c, id).map_err(erro)?,
        info,
    })
}

fn raiz_dos_guardados(c: &rusqlite::Connection) -> Result<Option<String>, String> {
    Ok(dag_store::configuracao::ler(c, CHAVE_CONFIG)
        .map_err(erro)?
        .and_then(|j| pasta_da_config(&j)))
}

#[cfg(test)]
mod testes {
    use super::*;
    use std::cell::RefCell;
    use std::io::{Error, ErrorKind};

    fn info(id: i64, estado: EstadoGuardado, transc: EstadoTranscricao) -> GuardadoInfo {
        GuardadoInfo {
            id,
            url: format!("https://exemplo.com/v/{id}"),
            plataforma: "youtube".into(),
            texto: String::new(),
            titulo: Some(format!("Vídeo {id}")),
            autor: Some("Autora".into()),
            duracao_s: Some(125.0),
            data_envio: None,
            recebido_em: 1_700_000_000 + id,
            estado,
            transcricao: transc,
            pasta: Some("000001-youtube".into()),
            midia: Some("video.mp4".into()),
            tags: vec!["Rust".into(), "aula".into()],
            tags_sugeridas: vec![],
            segmentos: 0,
            tentativas: 0,
            proxima_tentativa: None,
            ultimo_erro: None,
            causa_erro: None,
            origem_texto: None,
            compartilhado_em: None,
            detalhes: None,
            arquivo: None,
            ocr_texto: None,
            capturado_em: None,
            extracao: dag_core::guardados::EstadoExtracao::NaoSeAplica,
        }
    }

    #[test]
    fn minutagem_formata_minutos_e_horas() {
        assert_eq!(minutagem(Some(0.0)), "0:00");
        assert_eq!(minutagem(Some(59.9)), "0:59");
        assert_eq!(minutagem(Some(125.0)), "2:05");
        assert_eq!(minutagem(Some(3600.0)), "1:00:00");
        assert_eq!(minutagem(Some(7325.4)), "2:02:05");
        assert_eq!(minutagem(None), "—");
        assert_eq!(minutagem(Some(-1.0)), "—");
        assert_eq!(minutagem(Some(f64::NAN)), "—");
    }

    #[test]
    fn estados_em_palavras() {
        use EstadoGuardado as E;
        use EstadoTranscricao as T;
        assert_eq!(rotulo_estado(E::Baixando, T::SemMidia), "baixando");
        assert_eq!(rotulo_estado(E::SemMidia, T::SemMidia), "sem mídia");
        assert_eq!(
            rotulo_estado(E::ComMidia, T::Pendente),
            "com mídia, transcrição pendente"
        );
        assert_eq!(
            rotulo_estado(E::ComMidia, T::Pronta),
            "com mídia, transcrição pronta"
        );
        assert_eq!(
            rotulo_estado(E::ComMidia, T::Desistiu),
            "com mídia, transcrição falhou"
        );
    }

    #[test]
    fn plataforma_titulo_e_tags() {
        assert_eq!(rotulo_plataforma("youtube"), "Youtube");
        assert_eq!(rotulo_plataforma(" "), "—");
        assert_eq!(titulo_ou_link(Some(" "), "https://x"), "https://x");
        assert_eq!(titulo_ou_link(Some("T"), "https://x"), "T");
        assert_eq!(titulo_ou_link(None, "https://x"), "https://x");
        assert_eq!(linha_de_tags(&["a".into(), "b".into()]), "#a #b");
        assert_eq!(linha_de_tags(&[]), "—");
    }

    #[test]
    fn trecho_separa_o_que_casou() {
        assert_eq!(
            partes_do_trecho("…falou de [rust] e mais…"),
            vec![
                ("…falou de ".into(), false),
                ("rust".into(), true),
                (" e mais…".into(), false)
            ]
        );
        assert_eq!(partes_do_trecho("[a] [b]").len(), 3);
        assert_eq!(
            partes_do_trecho("sem marca"),
            vec![("sem marca".into(), false)]
        );
        assert_eq!(
            partes_do_trecho("aberto [sem fim"),
            vec![("aberto [sem fim".into(), false)]
        );
        assert!(partes_do_trecho("").is_empty());
    }

    #[test]
    fn filtros_de_estado_e_tag() {
        use EstadoGuardado as E;
        use EstadoTranscricao as T;
        let itens = vec![
            info(1, E::ComMidia, T::Pronta),
            info(2, E::Baixando, T::SemMidia),
            info(3, E::SemMidia, T::SemMidia),
            info(4, E::ComMidia, T::Pendente),
            info(5, E::Pendente, T::SemMidia),
        ];
        let f = |estado, tag: &str| {
            filtrar(
                &itens,
                &Filtro {
                    estado,
                    tag: tag.into(),
                },
            )
        };
        assert_eq!(f(FiltroEstado::Todos, ""), vec![0, 1, 2, 3, 4]);
        assert_eq!(f(FiltroEstado::ComMidia, ""), vec![0, 3]);
        assert_eq!(f(FiltroEstado::Baixando, ""), vec![1, 4]);
        assert_eq!(f(FiltroEstado::SemMidia, ""), vec![2]);
        assert_eq!(f(FiltroEstado::TranscricaoPendente, ""), vec![3]);
        assert_eq!(f(FiltroEstado::TranscricaoPronta, ""), vec![0]);
        // Tag: sem `#`, sem diferenciar maiúsculas; combina com o estado.
        assert_eq!(f(FiltroEstado::Todos, "#RUST").len(), 5);
        assert_eq!(f(FiltroEstado::ComMidia, " aula "), vec![0, 3]);
        assert!(f(FiltroEstado::Todos, "outra").is_empty());
    }

    #[test]
    fn argumentos_do_mpv_usam_start_em_segundos() {
        let a = |s| argumentos_do_mpv(Path::new("/g/v.mp4"), s);
        assert_eq!(a(75.0), ["--start=75", "--", "/g/v.mp4"]);
        assert_eq!(a(75.5)[0], "--start=75.5");
        assert_eq!(a(0.0)[0], "--start=0");
        assert_eq!(a(-3.0)[0], "--start=0");
        assert_eq!(a(f64::NAN)[0], "--start=0");
        assert_eq!(a(3661.25)[0], "--start=3661.25");
        // Nome que começa com `-` não vira opção.
        assert_eq!(
            argumentos_do_mpv(Path::new("-x.mp4"), 1.0),
            ["--start=1", "--", "-x.mp4"]
        );
    }

    #[test]
    fn caminho_da_midia_fica_dentro_da_pasta() {
        let raiz = Path::new("/g");
        assert_eq!(
            caminho_da_midia(raiz, Some("000001-youtube"), Some("v.mp4")),
            Some(PathBuf::from("/g/000001-youtube/v.mp4"))
        );
        assert_eq!(caminho_da_midia(raiz, None, Some("v.mp4")), None);
        assert_eq!(caminho_da_midia(raiz, Some("a"), None), None);
        assert_eq!(caminho_da_midia(raiz, Some("../fora"), Some("v.mp4")), None);
        assert_eq!(caminho_da_midia(raiz, Some("a"), Some("/etc/passwd")), None);
    }

    #[test]
    fn pasta_da_config_le_o_json_gravado() {
        assert_eq!(
            pasta_da_config(r#"{"pasta":"/mnt/g","ytdlp":"yt-dlp"}"#),
            Some("/mnt/g".into())
        );
        assert_eq!(pasta_da_config(r#"{"pasta":null}"#), None);
        assert_eq!(pasta_da_config(r#"{"pasta":""}"#), None);
        assert_eq!(pasta_da_config("não é json"), None);
    }

    #[test]
    fn links_abriveis_sao_so_http() {
        assert!(link_abrivel("https://youtu.be/x"));
        assert!(link_abrivel(" HTTP://x.com/a?b=1 "));
        assert!(!link_abrivel("file:///etc/passwd"));
        assert!(!link_abrivel("javascript:alert(1)"));
        assert!(!link_abrivel("https://a b"));
        assert!(!link_abrivel("--help"));
    }

    type Chamadas = RefCell<Vec<(String, Vec<String>)>>;

    #[test]
    fn midia_abre_no_mpv_quando_instalado() {
        let chamadas: Chamadas = RefCell::default();
        let lancar = |p: &str, a: &[String]| {
            chamadas.borrow_mut().push((p.into(), a.to_vec()));
            Ok(())
        };
        let r = abrir_midia_com(&lancar, Path::new("/g/v.mp4"), 12.0);
        assert_eq!(r, Ok(Abertura::Mpv));
        let c = chamadas.borrow();
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].0, "mpv");
        assert_eq!(c[0].1[0], "--start=12");
    }

    #[test]
    fn sem_mpv_cai_para_o_xdg_open() {
        let chamadas: Chamadas = RefCell::default();
        let lancar = |p: &str, a: &[String]| {
            chamadas.borrow_mut().push((p.into(), a.to_vec()));
            if p == "mpv" {
                Err(Error::from(ErrorKind::NotFound))
            } else {
                Ok(())
            }
        };
        let r = abrir_midia_com(&lancar, Path::new("/g/v.mp4"), 12.0);
        assert_eq!(r, Ok(Abertura::Padrao));
        let c = chamadas.borrow();
        assert_eq!(c[1], ("xdg-open".to_string(), vec!["/g/v.mp4".to_string()]));
    }

    #[test]
    fn sem_mpv_nem_xdg_open_a_mensagem_e_clara() {
        let lancar = |_: &str, _: &[String]| Err(Error::from(ErrorKind::NotFound));
        let e = abrir_midia_com(&lancar, Path::new("/g/v.mp4"), 0.0).unwrap_err();
        assert!(e.contains("mpv não está instalado"), "{e}");
    }

    #[test]
    fn falha_do_mpv_que_nao_e_ausencia_nao_cai_para_o_xdg_open() {
        let chamadas: Chamadas = RefCell::default();
        let lancar = |p: &str, a: &[String]| {
            chamadas.borrow_mut().push((p.into(), a.to_vec()));
            Err(Error::from(ErrorKind::PermissionDenied))
        };
        let e = abrir_midia_com(&lancar, Path::new("/g/v.mp4"), 0.0).unwrap_err();
        assert!(e.contains("lançar o mpv"), "{e}");
        assert_eq!(chamadas.borrow().len(), 1);
    }

    #[test]
    fn link_abre_pelo_xdg_open_e_recusa_o_que_nao_e_http() {
        let chamadas: Chamadas = RefCell::default();
        let lancar = |p: &str, a: &[String]| {
            chamadas.borrow_mut().push((p.into(), a.to_vec()));
            Ok(())
        };
        assert!(abrir_link_com(&lancar, " https://youtu.be/x ").is_ok());
        assert_eq!(
            chamadas.borrow()[0],
            (
                "xdg-open".to_string(),
                vec!["https://youtu.be/x".to_string()]
            )
        );
        assert!(abrir_link_com(&lancar, "file:///x").is_err());
        assert_eq!(chamadas.borrow().len(), 1);
    }

    #[test]
    fn comandos_de_tags_sao_os_do_hub() {
        assert_eq!(
            comando_aceitar_tags(7, vec!["a".into()]),
            Comando::Guardados {
                acao: AcaoGuardados::TagsAceitar {
                    id: 7,
                    tags: vec!["a".into()]
                }
            }
        );
        assert_eq!(
            comando_recusar_tags(7, vec![]),
            Comando::Guardados {
                acao: AcaoGuardados::TagsRecusar {
                    id: 7,
                    tags: vec![]
                }
            }
        );
    }

    #[test]
    fn detalhe_so_tem_arquivo_com_midia_e_pasta_configurada() {
        let mut d = Detalhe {
            info: info(1, EstadoGuardado::ComMidia, EstadoTranscricao::Pronta),
            segmentos: vec![],
            raiz: Some("/g".into()),
            falantes: vec![],
            captura: None,
        };
        assert_eq!(
            d.arquivo(),
            Some(PathBuf::from("/g/000001-youtube/video.mp4"))
        );
        d.raiz = None;
        assert_eq!(d.arquivo(), None);
        d.raiz = Some("/g".into());
        d.info.estado = EstadoGuardado::SemMidia;
        assert_eq!(d.arquivo(), None);
    }

    #[test]
    fn metadados_omitem_campos_vazios_e_traduzem_a_origem_do_texto() {
        let mut i = info(1, EstadoGuardado::ComMidia, EstadoTranscricao::Pronta);
        i.autor = None;
        i.origem_texto = Some("voice_device".into());
        let d = Detalhe {
            info: i,
            segmentos: vec![],
            raiz: None,
            falantes: vec![],
            captura: None,
        };
        let m = metadados(&d);
        let tem = |r: &str| m.iter().find(|c| c.rotulo == r).map(|c| c.valor.as_str());
        assert_eq!(tem("Plataforma"), Some("Youtube"));
        assert_eq!(tem("Duração"), Some("2:05"));
        assert_eq!(tem("Origem do texto"), Some("voz (celular)"));
        assert_eq!(tem("Autor"), None);
        assert_eq!(tem("Último erro"), None);
    }

    #[test]
    fn metadados_incluem_autor_detalhes_arquivo_e_extracao() {
        use dag_core::guardados::{
            ArquivoGuardado, AutorInfo, DetalhesPlataforma, EstadoExtracao, LegendaInfo,
        };
        let mut i = info(1, EstadoGuardado::ComMidia, EstadoTranscricao::Pronta);
        i.detalhes = Some(DetalhesPlataforma {
            autor: Some(AutorInfo {
                id: 1,
                nome: Some("Autora".into()),
                usuario: Some("@autora".into()),
                canal: Some("Canal A".into()),
                canal_url: Some("https://exemplo.com/c".into()),
            }),
            descricao: Some("uma descrição".into()),
            hashtags: vec!["rust".into(), "aula".into()],
            id_plataforma: Some("abc".into()),
            visualizacoes: Some(10),
            curtidas: Some(2),
            comentarios: Some(1),
            legendas: vec![
                LegendaInfo {
                    idioma: "pt".into(),
                    automatica: false,
                },
                LegendaInfo {
                    idioma: "en".into(),
                    automatica: true,
                },
            ],
        });
        i.arquivo = Some(ArquivoGuardado {
            nome: "a.pdf".into(),
            mime: "application/pdf".into(),
            tamanho: 42,
            sha256: "ff".into(),
        });
        i.extracao = EstadoExtracao::Pronta;
        let d = Detalhe {
            info: i,
            segmentos: vec![],
            raiz: None,
            falantes: vec![],
            captura: None,
        };
        let m = metadados(&d);
        let tem = |r: &str| m.iter().find(|c| c.rotulo == r).map(|c| c.valor.as_str());
        assert_eq!(tem("Usuário"), Some("@autora"));
        assert_eq!(tem("Canal"), Some("Canal A"));
        assert_eq!(tem("Hashtags"), Some("#rust #aula"));
        assert_eq!(tem("Visualizações"), Some("10"));
        assert_eq!(tem("Legendas"), Some("pt, en (automática)"));
        assert_eq!(tem("Nome original"), Some("a.pdf"));
        assert_eq!(tem("Texto do PDF"), Some("pronta"));
    }

    #[test]
    fn segmento_abre_no_inicio() {
        let s = SegmentoTranscricao {
            inicio_s: 61.5,
            fim_s: 70.0,
            texto: "x".into(),
        };
        assert!((instante_do_segmento(&s) - 61.5).abs() < f64::EPSILON);
    }

    // ------------------------------------------------------------ leitura do Catálogo

    fn catalogo() -> (tempfile::TempDir, Leitor) {
        let tmp = tempfile::tempdir().unwrap();
        let caminho = tmp.path().join("c.sqlite");
        let cat = dag_store::Catalogo::abrir(&caminho).unwrap();
        {
            let c = cat.armazem().conexao();
            let a =
                db::inserir(c, "https://youtu.be/a", "youtu.be/a", "youtube", None, 100).unwrap();
            db::acrescentar_texto(c, a.id, "falou de rust").unwrap();
            db::adicionar_tags(c, a.id, &["aula".into()]).unwrap();
            db::inserir(c, "https://youtu.be/b", "youtu.be/b", "youtube", None, 200).unwrap();
        }
        let leitor = Leitor::novo(&caminho, crate::leitor::Acordador::default());
        (tmp, leitor)
    }

    #[test]
    fn lista_chega_com_os_mais_recentes_primeiro_e_a_busca_acha_o_texto() {
        let (_t, leitor) = catalogo();
        let t = std::time::Duration::from_secs(10);
        let lista = leitor.consultar(carregar_lista).esperar(t).unwrap();
        assert_eq!(lista.itens.len(), 2);
        assert!(lista.itens[0].recebido_em >= lista.itens[1].recebido_em);
        assert_eq!(lista.raiz, None);
        let achados = leitor
            .consultar(|c| db::buscar(c, "rust", 10).map_err(erro))
            .esperar(t)
            .unwrap();
        assert!(!achados.is_empty());
        let id = lista.itens[0].id;
        let d = leitor
            .consultar(move |c| carregar_detalhe(c, id))
            .esperar(t)
            .unwrap();
        assert_eq!(d.info.id, id);
        assert!(
            leitor
                .consultar(|c| carregar_detalhe(c, 999))
                .esperar(t)
                .is_err()
        );
    }
}
