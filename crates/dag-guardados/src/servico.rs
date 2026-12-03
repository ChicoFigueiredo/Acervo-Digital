//! O serviço dos Guardados: cadastro, fila persistente e retomável (download com retentativas,
//! Transcrição, Tags Sugeridas), Tags, remoção para a Lixeira e cookies.
//!
//! O estado vive no Catálogo (tabela `guardados`); o disco só recebe o que [`PastaDosGuardados`]
//! deixa. Cada etapa grava o resultado na hora, então uma queda no meio recomeça do ponto certo
//! (`baixando` volta a `pendente`). A Chave `guardados` pausada congela o trabalho sem perder a
//! fila; adicionar continua valendo.

use std::sync::Arc;
use std::time::Duration;

use dag_core::{
    ArquivoGuardado, CapturaInfo, CausaFalha, EstadoGuardado, EstadoTranscricao, FalanteInfo,
    FalanteSugeridoPendente, GuardadoInfo, ResumoProcessamentoGuardados,
};
use dag_store::guardados as db;
use dag_store::guardados_arquivo as db_arq;
use dag_store::guardados_falantes as vozes;
use rusqlite::Connection;

use crate::baixador::{Baixador, PedidoDownload, YtDlp};
use crate::capturador::{Capturador, ErroCaptura, comentarios_legiveis, texto_legivel};
use crate::cifrador::Cifrador;
use crate::config::Config;
use crate::cookies::parece_netscape;
use crate::diarizador::{Diarizador, HttpDiarizador, atribuir};
use crate::erro::{ErroGuardados, Resultado};
use crate::extrator::{ExtratorDeTexto, PdfToText};
use crate::fonte::{Envio, FonteDeEnvios, gravar_arquivo_do_envio};
use crate::info;
use crate::lixeira::Lixeira;
use crate::navegador::{ChromeCapturador, OpcoesNavegador, localizar_chrome};
use crate::pasta::{PastaDosGuardados, nome_de_imagem, nome_do_arquivo_enviado};
use crate::sugestor::{EntradaSugestao, SugestorDeTags, SugestorIa};
use crate::transcritor::{HttpTranscritor, Transcritor};
use crate::url::analisar;

/// Nome das Chaves em `configuracoes` (`chave.<nome>`).
pub const CHAVE_GUARDADOS: &str = "guardados";
pub const CHAVE_IA: &str = "ia";

/// Tudo o que o serviço usa do mundo de fora.
pub struct Dependencias {
    pub baixador: Arc<dyn Baixador>,
    /// `None` = sem serviço de transcrição: a Transcrição fica pendente.
    pub transcritor: Option<Arc<dyn Transcritor>>,
    /// `None` = sem IA: nenhuma Tag Sugerida.
    pub sugestor: Option<Arc<dyn SugestorDeTags>>,
    /// `None` ou indisponível = sem cookies (e `definir_cookies` recusa).
    pub cifrador: Option<Arc<dyn Cifrador>>,
    /// `None` = `remover` recusa.
    pub lixeira: Option<Arc<dyn Lixeira>>,
}

impl std::fmt::Debug for Dependencias {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dependencias")
            .field("transcritor", &self.transcritor.is_some())
            .field("sugestor", &self.sugestor.is_some())
            .field("cifrador", &self.cifrador.is_some())
            .field("lixeira", &self.lixeira.is_some())
            .finish_non_exhaustive()
    }
}

impl Dependencias {
    /// As implementações reais, a partir da configuração.
    #[must_use]
    pub fn da_config(
        cfg: &Config,
        cifrador: Option<Arc<dyn Cifrador>>,
        lixeira: Option<Arc<dyn Lixeira>>,
    ) -> Self {
        let transcritor = cfg.transcricao_url.as_ref().map(|u| {
            Arc::new(HttpTranscritor::novo(
                u,
                &cfg.transcricao_modelo,
                cfg.idioma.clone(),
                cfg.ffmpeg.clone(),
                Duration::from_secs(cfg.timeout_transcricao_s),
            )) as Arc<dyn Transcritor>
        });
        let sugestor = cfg
            .ia_modelo
            .as_ref()
            .and_then(|m| SugestorIa::novo(&cfg.ia_endpoint, m).ok())
            .map(|s| Arc::new(s) as Arc<dyn SugestorDeTags>);
        Self {
            baixador: Arc::new(YtDlp::new_com(cfg)),
            transcritor,
            sugestor,
            cifrador,
            lixeira,
        }
    }
}

/// Plataformas cujo login vive no perfil do navegador do DAG (ADR 0015).
pub const PLATAFORMAS_COM_LOGIN_NO_PERFIL: [&str; 2] = ["instagram", "facebook"];

/// Os estágios novos da fila (ADR 0015), à parte de [`Dependencias`]: a separação de vozes e a
/// Captura da Página. Sem o serviço ou o navegador, o estágio fica parado, **sem erro**.
#[derive(Default)]
pub struct Estagios {
    /// `None` = sem serviço de diarização: os Falantes ficam parados.
    pub diarizador: Option<Arc<dyn Diarizador>>,
    /// `None` = sem navegador: a Captura da Página fica pendente.
    pub capturador: Option<Arc<dyn Capturador>>,
}

impl std::fmt::Debug for Estagios {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Estagios")
            .field("diarizador", &self.diarizador.is_some())
            .field("capturador", &self.capturador.is_some())
            .finish()
    }
}

impl Estagios {
    /// Opções do navegador do DAG a partir da configuração (`None` sem `HOME` para o perfil).
    #[must_use]
    pub fn opcoes_do_navegador(cfg: &Config) -> Option<OpcoesNavegador> {
        Some(OpcoesNavegador {
            perfil: cfg.perfil_do_navegador()?,
            chrome: cfg.chrome.clone(),
            sem_sandbox: cfg.chrome_sem_sandbox
                || std::env::var_os("DAG_CHROME_SEM_SANDBOX").is_some_and(|v| v == "1"),
            tempo_de_captura: Duration::from_secs(cfg.timeout_captura_s),
        })
    }

    /// A Captura da Página pode rodar? Ligada na configuração e com um Chrome instalado.
    #[must_use]
    pub fn captura_possivel(cfg: &Config) -> bool {
        cfg.captura
            && cfg.perfil_do_navegador().is_some()
            && localizar_chrome(cfg.chrome.as_deref()).is_some()
    }

    /// As implementações reais, a partir da configuração.
    #[must_use]
    pub fn da_config(cfg: &Config) -> Self {
        let diarizador = cfg.diarizacao_url.as_ref().map(|u| {
            Arc::new(HttpDiarizador::novo(
                u,
                cfg.ffmpeg.clone(),
                Duration::from_secs(cfg.timeout_diarizacao_s),
            )) as Arc<dyn Diarizador>
        });
        let capturador = Self::captura_possivel(cfg)
            .then(|| Self::opcoes_do_navegador(cfg))
            .flatten()
            .map(|o| Arc::new(ChromeCapturador::novo(o)) as Arc<dyn Capturador>);
        Self {
            diarizador,
            capturador,
        }
    }
}

impl YtDlp {
    fn new_com(cfg: &Config) -> Self {
        Self::novo(
            cfg.ytdlp.clone(),
            Duration::from_secs(cfg.timeout_download_s),
        )
    }
}

/// Resultado de [`Servico::adicionar`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResultadoAdicao {
    pub id: i64,
    /// `false` quando o link já era um Guardado (texto e Tags novos foram juntados).
    pub novo: bool,
}

/// Resultado de [`Servico::receber`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultadoRecebimento {
    pub id: i64,
    /// O link ainda não era um Guardado.
    pub novo: bool,
    /// O envio já tinha sido gravado (reentrega): nada foi alterado.
    pub ja_recebido: bool,
    /// Subpasta do Guardado na Pasta dos Guardados (onde o arquivo do Envio vai).
    pub subpasta: Option<String>,
    /// Envio de arquivo cujos bytes ainda não foram gravados na subpasta: quem recebeu baixa o
    /// arquivo, grava e chama [`Servico::arquivo_recebido`] antes de confirmar o Envio.
    pub arquivo_pendente: bool,
}

/// Resultado de [`Servico::ingerir`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResumoIngestao {
    pub novos: u32,
    pub repetidos: u32,
    /// Links inválidos: confirmados mesmo assim, para não travar a caixa de entrada.
    pub rejeitados: u32,
    /// Falhas que deixaram o envio na caixa para a próxima passada.
    pub adiados: u32,
}

/// O serviço, ligado a uma conexão de escrita do Catálogo (a do agente).
pub struct Servico<'c> {
    conn: &'c Connection,
    cfg: Config,
    pasta: PastaDosGuardados,
    deps: Dependencias,
    extrator: Arc<dyn ExtratorDeTexto>,
    estagios: Estagios,
}

impl std::fmt::Debug for Servico<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Servico")
            .field("pasta", &self.pasta)
            .finish_non_exhaustive()
    }
}

impl<'c> Servico<'c> {
    /// # Errors
    /// [`ErroGuardados::Desligado`] sem Pasta dos Guardados; [`ErroGuardados::Pasta`] se ela
    /// não puder ser usada.
    pub fn novo(conn: &'c Connection, cfg: Config, deps: Dependencias) -> Resultado<Self> {
        let raiz = cfg.pasta.clone().ok_or(ErroGuardados::Desligado)?;
        let pasta = PastaDosGuardados::abrir(std::path::Path::new(&raiz))?;
        let extrator = Arc::new(PdfToText::novo(
            cfg.pdftotext.clone(),
            Duration::from_secs(600),
        ));
        Ok(Self {
            conn,
            cfg,
            pasta,
            deps,
            extrator,
            estagios: Estagios::default(),
        })
    }

    /// Troca o extrator de texto dos PDFs (testes).
    #[must_use]
    pub fn com_extrator(mut self, extrator: Arc<dyn ExtratorDeTexto>) -> Self {
        self.extrator = extrator;
        self
    }

    /// Liga os estágios dos Falantes e da Captura da Página (ADR 0015).
    #[must_use]
    pub fn com_estagios(mut self, estagios: Estagios) -> Self {
        self.estagios = estagios;
        self
    }

    #[must_use]
    pub fn pasta(&self) -> &PastaDosGuardados {
        &self.pasta
    }

    // ----------------------------------------------------------------------------- cadastro

    /// Cria o Guardado (ou junta texto e Tags ao do mesmo link) e prepara a subpasta e os
    /// metadados. O download entra na fila para já.
    ///
    /// # Errors
    /// [`ErroGuardados::Invalido`] para link ruim; falhas de Catálogo e de pasta.
    pub fn adicionar(
        &self,
        url: &str,
        texto: &str,
        tags: &[String],
        origem_externa: Option<&str>,
        agora: i64,
    ) -> Resultado<ResultadoAdicao> {
        let r = self.adicionar_sem_metadados(url, texto, tags, origem_externa, agora)?;
        self.escrever_metadados(r.id)?;
        Ok(r)
    }

    fn adicionar_sem_metadados(
        &self,
        url: &str,
        texto: &str,
        tags: &[String],
        origem_externa: Option<&str>,
        agora: i64,
    ) -> Resultado<ResultadoAdicao> {
        let (canonica, plataforma) = analisar(url)?;
        let ins = db::inserir(
            self.conn,
            url.trim(),
            &canonica,
            &plataforma,
            origem_externa,
            agora,
        )?;
        db::acrescentar_texto(self.conn, ins.id, texto)?;
        db::adicionar_tags(self.conn, ins.id, tags)?;
        let info = self.obter(ins.id)?;
        let sub = self.subpasta_de(&info)?;
        self.pasta.garantir_subpasta(&sub)?;
        Ok(ResultadoAdicao {
            id: ins.id,
            novo: ins.novo,
        })
    }

    /// Grava um envio da caixa de entrada (Chico Hub). **Idempotente por `envio_id`**: a entrega
    /// do Gateway é "pelo menos uma vez" e uma reentrega (lease de 5 min vencido) devolve o mesmo
    /// Guardado sem mexer em nada. Guarda como o texto foi escrito e quando o usuário enviou.
    ///
    /// # Errors
    /// [`ErroGuardados::Invalido`] para link ruim; falhas de Catálogo e de pasta.
    pub fn receber(&self, envio: &Envio, agora: i64) -> Resultado<ResultadoRecebimento> {
        let envio_id = envio.id.as_str();
        if let Some(id) = db::envio_recebido(self.conn, envio_id)? {
            return self.resultado_do_recebimento(id, false, true);
        }
        let a = if let Some(arq) = &envio.arquivo {
            self.adicionar_arquivo_sem_metadados(envio, arq, agora)?
        } else {
            self.adicionar_sem_metadados(
                &envio.url,
                &envio.texto,
                &envio.tags,
                Some(envio_id),
                agora,
            )?
        };
        if !envio.texto.trim().is_empty()
            && let Some(o) = envio.origem_texto.as_deref()
        {
            db::definir_origem_texto(self.conn, a.id, o)?;
        }
        if let Some(c) = envio.compartilhado_em {
            db::definir_compartilhado_em(self.conn, a.id, c)?;
        }
        db::registrar_envio(self.conn, envio_id, a.id, agora)?;
        self.escrever_metadados(a.id)?;
        self.resultado_do_recebimento(a.id, a.novo, false)
    }

    fn resultado_do_recebimento(
        &self,
        id: i64,
        novo: bool,
        ja_recebido: bool,
    ) -> Resultado<ResultadoRecebimento> {
        let info = self.obter(id)?;
        Ok(ResultadoRecebimento {
            id,
            novo,
            ja_recebido,
            arquivo_pendente: info.arquivo.is_some()
                && info.midia.is_none()
                && info.estado != EstadoGuardado::Removido,
            subpasta: info.pasta,
        })
    }

    /// Cria o Guardado de arquivo (ou junta ao que tem o mesmo conteúdo, pelo SHA-256).
    fn adicionar_arquivo_sem_metadados(
        &self,
        envio: &Envio,
        arq: &ArquivoGuardado,
        agora: i64,
    ) -> Resultado<ResultadoAdicao> {
        if nome_do_arquivo_enviado(&arq.mime).is_none() {
            return Err(ErroGuardados::Invalido(format!(
                "tipo de arquivo não aceito: {}",
                arq.mime.chars().take(60).collect::<String>()
            )));
        }
        if arq.tamanho == 0
            || arq.sha256.len() != 64
            || !arq
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(ErroGuardados::Invalido(
                "o Envio de arquivo traz tamanho ou SHA-256 inválidos".into(),
            ));
        }
        let ins = db_arq::inserir_arquivo(
            self.conn,
            arq,
            envio.ocr_texto.as_deref(),
            envio.capturado_em,
            Some(envio.id.as_str()),
            agora,
        )?;
        db::acrescentar_texto(self.conn, ins.id, &envio.texto)?;
        db::adicionar_tags(self.conn, ins.id, &envio.tags)?;
        let info = self.obter(ins.id)?;
        let sub = self.subpasta_de(&info)?;
        self.pasta.garantir_subpasta(&sub)?;
        Ok(ResultadoAdicao {
            id: ins.id,
            novo: ins.novo,
        })
    }

    /// O arquivo do Envio terminou de ser gravado (e conferido por tamanho e SHA-256 por quem o
    /// gravou, [`crate::ArquivoEmGravacao`]). Registra o arquivo como a mídia do Guardado:
    /// vídeo e áudio entram na fila da Transcrição, PDF na da extração de texto. Idempotente.
    ///
    /// # Errors
    /// [`ErroGuardados::Invalido`] se o Guardado não é de arquivo ou o arquivo não está na
    /// subpasta com o tamanho do Envio; falhas de Catálogo e de pasta.
    pub fn arquivo_recebido(&self, id: i64, nome_gravado: &str, agora: i64) -> Resultado<()> {
        let info = self.obter(id)?;
        let Some(arq) = &info.arquivo else {
            return Err(ErroGuardados::Invalido(format!(
                "o Guardado {id} não é um Guardado de arquivo"
            )));
        };
        let esperado = nome_do_arquivo_enviado(&arq.mime);
        let sub = self.subpasta_de(&info)?;
        if esperado.as_deref() != Some(nome_gravado)
            || self.pasta.tamanho_do_arquivo(&sub, nome_gravado)? != Some(arq.tamanho)
        {
            return Err(ErroGuardados::Invalido(format!(
                "o arquivo {nome_gravado} não está completo na subpasta do Guardado {id}"
            )));
        }
        db_arq::registrar_arquivo_gravado(self.conn, id, nome_gravado, agora)?;
        self.escrever_metadados(id)
    }

    /// Recolhe os envios da caixa de entrada e confirma os que foram gravados no Catálogo.
    ///
    /// # Errors
    /// Falha da própria fonte.
    pub fn ingerir(&self, fonte: &mut dyn FonteDeEnvios, agora: i64) -> Resultado<ResumoIngestao> {
        let mut r = ResumoIngestao::default();
        let mut confirmar = Vec::new();
        for e in fonte.proximos(500)? {
            match self.receber_e_baixar(fonte, &e, agora) {
                Ok(a) => {
                    if a.novo {
                        r.novos += 1;
                    } else {
                        r.repetidos += 1;
                    }
                    confirmar.push(e.id);
                }
                Err(ErroGuardados::Invalido(m)) => {
                    r.rejeitados += 1;
                    fonte.rejeitar(&e.id, &m)?;
                }
                Err(_) => r.adiados += 1,
            }
        }
        if !confirmar.is_empty() {
            fonte.confirmar(&confirmar)?;
        }
        Ok(r)
    }

    /// Grava o Envio e, sendo de arquivo, baixa os bytes da `fonte` para a subpasta do Guardado
    /// (conferindo o SHA-256) antes de devolver: quem chama só confirma o Envio depois disso.
    fn receber_e_baixar(
        &self,
        fonte: &mut dyn FonteDeEnvios,
        envio: &Envio,
        agora: i64,
    ) -> Resultado<ResultadoRecebimento> {
        let r = self.receber(envio, agora)?;
        if let (true, Some(arq), Some(sub)) = (r.arquivo_pendente, &envio.arquivo, &r.subpasta) {
            let nome = gravar_arquivo_do_envio(&self.pasta, sub, arq, |d| {
                fonte.baixar_arquivo(&envio.id, d)
            })?;
            self.arquivo_recebido(r.id, &nome, agora)?;
        }
        Ok(r)
    }

    /// Um Guardado por inteiro.
    ///
    /// # Errors
    /// [`ErroGuardados::NaoEncontrado`] ou falha de Catálogo.
    pub fn detalhar(&self, id: i64) -> Resultado<GuardadoInfo> {
        self.obter(id)
    }

    fn obter(&self, id: i64) -> Resultado<GuardadoInfo> {
        db::obter(self.conn, id)?.ok_or(ErroGuardados::NaoEncontrado(id))
    }

    /// Subpasta do Guardado; se ainda não tem nome, dá e grava (`000012-youtube`).
    fn subpasta_de(&self, info: &GuardadoInfo) -> Resultado<String> {
        if let Some(p) = &info.pasta {
            return Ok(p.clone());
        }
        let nome = format!("{:06}-{}", info.id, info.plataforma);
        db::definir_pasta(self.conn, info.id, &nome)?;
        Ok(nome)
    }

    // ------------------------------------------------------------------------------- Tags

    /// Acrescenta Tags do usuário e atualiza os metadados.
    ///
    /// # Errors
    /// Guardado inexistente; falhas de Catálogo e de pasta.
    pub fn adicionar_tags(&self, id: i64, tags: &[String]) -> Resultado<usize> {
        self.obter(id)?;
        let n = db::adicionar_tags(self.conn, id, tags)?;
        self.escrever_metadados(id)?;
        Ok(n)
    }

    /// Aceita Tags Sugeridas (vazio = todas). Devolve as aceitas.
    ///
    /// # Errors
    /// Guardado inexistente; falhas de Catálogo e de pasta.
    pub fn aceitar_tags(&self, id: i64, tags: &[String], agora: i64) -> Resultado<Vec<String>> {
        self.obter(id)?;
        let aceitas = db::aceitar_sugeridas(self.conn, id, tags, agora)?;
        self.escrever_metadados(id)?;
        Ok(aceitas)
    }

    /// Recusa Tags Sugeridas (vazio = todas); nunca mais são propostas. Devolve as recusadas.
    ///
    /// # Errors
    /// Guardado inexistente; falha de Catálogo.
    pub fn recusar_tags(&self, id: i64, tags: &[String], agora: i64) -> Resultado<Vec<String>> {
        self.obter(id)?;
        Ok(db::recusar_sugeridas(self.conn, id, tags, agora)?)
    }

    // --------------------------------------------------------------------------- processar

    /// Trabalha a fila uma vez: retoma interrompidos, baixa o que venceu, transcreve, sugere
    /// Tags. Cada etapa grava ao terminar. `limite` = itens por etapa.
    ///
    /// # Errors
    /// Falha de Catálogo. Falhas de download, Transcrição ou IA não são erros: ficam registradas.
    pub fn processar(&self, agora: i64, limite: u32) -> Resultado<ResumoProcessamentoGuardados> {
        let mut r = ResumoProcessamentoGuardados::default();
        if !db::chave_liberada(self.conn, CHAVE_GUARDADOS)? {
            r.pausado = true;
            return Ok(r);
        }
        r.recuperados = db::recuperar_interrompidos(self.conn, agora)?
            .try_into()
            .unwrap_or(u32::MAX);
        r.metadados_lidos = self.reprocessar_metadados(limite.saturating_mul(20), false, agora)?;
        for id in db::proximos_downloads(self.conn, agora, limite)? {
            if self.baixar_um(id, agora)? {
                r.baixados += 1;
            } else {
                r.falhas_download += 1;
            }
        }
        if let Some(t) = &self.deps.transcritor {
            for id in db::proximas_transcricoes(self.conn, agora, limite)? {
                if self.transcrever_um(t.as_ref(), id, agora)? {
                    r.transcritos += 1;
                } else {
                    r.falhas_transcricao += 1;
                }
            }
        }
        for id in db_arq::proximas_extracoes(self.conn, limite)? {
            if self.extrair_um(id)? {
                r.textos_extraidos += 1;
            } else {
                r.falhas_extracao += 1;
            }
        }
        if let Some(c) = &self.estagios.capturador {
            for id in vozes::proximas_capturas(self.conn, agora, limite)? {
                if !db::chave_liberada(self.conn, CHAVE_GUARDADOS)? {
                    break;
                }
                match self.capturar_um(c.as_ref(), id, agora)? {
                    Some(true) => r.capturas += 1,
                    Some(false) => r.falhas_captura += 1,
                    // Sem navegador agora (Chrome fora, perfil em uso): o resto espera também.
                    None => break,
                }
            }
        }
        if let Some(d) = &self.estagios.diarizador {
            for id in vozes::proximos_falantes(self.conn, agora, limite)? {
                if !db::chave_liberada(self.conn, CHAVE_GUARDADOS)? {
                    break;
                }
                if self.separar_vozes_um(d.as_ref(), id, agora)? {
                    r.falantes_separados += 1;
                } else {
                    r.falhas_falantes += 1;
                }
            }
        }
        for id in vozes::proximos_a_sugerir_falantes(self.conn, limite)? {
            let novas = vozes::calcular_sugestoes_de_falantes(
                self.conn,
                id,
                self.cfg.diarizacao_limiar,
                agora,
            )?;
            r.falantes_sugeridos += novas;
            if novas > 0 {
                self.escrever_metadados(id)?;
            }
        }
        if let Some(s) = &self.deps.sugestor
            && db::chave_liberada(self.conn, CHAVE_IA)?
        {
            for id in db::proximos_a_sugerir(self.conn, limite)? {
                if self.sugerir_um(s.as_ref(), id, agora)? {
                    r.tags_sugeridas += 1;
                }
            }
        }
        Ok(r)
    }

    fn espera_do_backoff(&self, tentativa: usize) -> Option<i64> {
        self.cfg
            .backoff_s
            .get(tentativa.saturating_sub(1))
            .map(|s| i64::try_from(*s).unwrap_or(i64::MAX))
    }

    /// Baixa um Guardado. `true` = com mídia.
    fn baixar_um(&self, id: i64, agora: i64) -> Resultado<bool> {
        let info = self.obter(id)?;
        let sub = self.subpasta_de(&info)?;
        let dir = self.pasta.garantir_subpasta(&sub)?;
        db::marcar_baixando(self.conn, id)?;
        let cookies = self.cookies_para(&info.plataforma)?;
        let pedido = PedidoDownload {
            url: &info.url,
            destino: &dir,
            cookies: cookies.as_deref(),
            altura_maxima: self.cfg.altura_maxima,
        };
        match self.deps.baixador.baixar(&pedido) {
            Ok(m) => {
                db::registrar_download(self.conn, id, &m.arquivo, &m.meta, agora)?;
                self.ler_info_da_subpasta(id, &sub, agora)?;
                let plataforma = self.obter(id)?.plataforma;
                db::resolver_alertas(self.conn, &plataforma, CausaFalha::Login, agora)?;
                self.escrever_metadados(id)?;
                Ok(true)
            }
            Err(e) => {
                let tentativa = usize::try_from(info.tentativas)
                    .unwrap_or(usize::MAX)
                    .saturating_add(1);
                let proxima = self
                    .espera_do_backoff(tentativa)
                    .map(|s| agora.saturating_add(s));
                db::registrar_falha_download(self.conn, id, e.causa, &e.mensagem, proxima)?;
                if e.causa == CausaFalha::Login {
                    db::abrir_alerta(
                        self.conn,
                        &info.plataforma,
                        CausaFalha::Login,
                        &format!(
                            "Login de {} ausente, inválido ou vencido: entre de novo (`dag guardados navegador login {}`) ou renove os cookies do cofre para baixar os Guardados dessa plataforma",
                            info.plataforma, info.plataforma
                        ),
                        Some(id),
                        agora,
                    )?;
                }
                self.escrever_metadados(id)?;
                Ok(false)
            }
        }
    }

    /// Lê o `midia.info.json` da subpasta e grava os metadados completos (Autor, descrição,
    /// hashtags, contagens, legendas). Sem o arquivo, só marca o Guardado como visto.
    fn ler_info_da_subpasta(&self, id: i64, sub: &str, agora: i64) -> Resultado<bool> {
        let lido = self.pasta.subpasta(sub)?.and_then(|dir| info::ler(&dir));
        match lido {
            Some(i) => {
                db_arq::gravar_info_plataforma(self.conn, id, &i, agora)?;
                Ok(true)
            }
            None => {
                db_arq::marcar_info_lido(self.conn, id, agora)?;
                Ok(false)
            }
        }
    }

    /// Tarefa **idempotente** que preenche os metadados completos dos Guardados já baixados, a
    /// partir do `midia.info.json` que o yt-dlp deixou na subpasta (sem baixar nada de novo).
    /// Por padrão só toca nos ainda não lidos; `todos` refaz todos. Devolve quantos Guardados
    /// tiveram metadados gravados.
    ///
    /// # Errors
    /// Falha de Catálogo.
    pub fn reprocessar_metadados(&self, limite: u32, todos: bool, agora: i64) -> Resultado<u32> {
        let mut lidos = 0;
        let mut depois_de = 0;
        let mut falta = limite;
        while falta > 0 {
            let ids = db_arq::proximos_a_reprocessar(self.conn, todos, depois_de, falta.min(200))?;
            let Some(ultimo) = ids.last().copied() else {
                break;
            };
            for id in &ids {
                let info = self.obter(*id)?;
                let Some(sub) = &info.pasta else { continue };
                if self.ler_info_da_subpasta(*id, sub, agora)? {
                    lidos += 1;
                    self.escrever_metadados(*id)?;
                }
            }
            falta = falta.saturating_sub(u32::try_from(ids.len()).unwrap_or(u32::MAX));
            depois_de = ultimo;
        }
        Ok(lidos)
    }

    /// Extrai o texto de um PDF e o põe no índice. `true` = texto extraído.
    fn extrair_um(&self, id: i64) -> Resultado<bool> {
        let info = self.obter(id)?;
        let (Some(sub), Some(midia)) = (&info.pasta, &info.midia) else {
            return Ok(false);
        };
        let caminho = self.pasta.raiz().join(sub).join(midia);
        match self.extrator.extrair(&caminho) {
            Ok(texto) => {
                db_arq::gravar_documento(self.conn, id, &texto)?;
                self.escrever_metadados(id)?;
                Ok(true)
            }
            Err(e) => {
                db_arq::registrar_falha_extracao(self.conn, id, &e)?;
                self.escrever_metadados(id)?;
                Ok(false)
            }
        }
    }

    /// Cookies para o yt-dlp: primeiro o login do **perfil do navegador do DAG** (Instagram e
    /// Facebook; exportado por CDP, só em memória), depois o cofre de cookies, como reserva.
    fn cookies_para(&self, plataforma: &str) -> Resultado<Option<String>> {
        if let Some(c) = &self.estagios.capturador
            && PLATAFORMAS_COM_LOGIN_NO_PERFIL.contains(&plataforma)
            && let Ok(Some(do_perfil)) = c.cookies_do_perfil(plataforma)
        {
            return Ok(Some(do_perfil));
        }
        self.cookies_de(plataforma)
    }

    /// Cookies em claro da plataforma, se houver e o Cofre os abrir.
    fn cookies_de(&self, plataforma: &str) -> Resultado<Option<String>> {
        let Some(blob) = db::ler_cookies_cifrados(self.conn, plataforma)? else {
            return Ok(None);
        };
        Ok(self
            .deps
            .cifrador
            .as_ref()
            .filter(|c| c.disponivel())
            .and_then(|c| c.decifrar(&blob)))
    }

    /// Transcreve um Guardado. `true` = Transcrição pronta.
    fn transcrever_um(&self, t: &dyn Transcritor, id: i64, agora: i64) -> Resultado<bool> {
        let info = self.obter(id)?;
        let (Some(sub), Some(midia)) = (&info.pasta, &info.midia) else {
            return Ok(false);
        };
        let caminho = self.pasta.raiz().join(sub).join(midia);
        match t.transcrever(&caminho) {
            Ok(tr) => {
                db::gravar_transcricao(self.conn, id, tr.idioma.as_deref(), &tr.segmentos)?;
                self.escrever_transcricao(id)?;
                self.escrever_metadados(id)?;
                Ok(true)
            }
            Err(e) => {
                let n = db::tentativas_transcricao(self.conn, id)? + 1;
                let proxima = (n < self.cfg.max_tentativas_transcricao)
                    .then(|| {
                        self.espera_do_backoff(n as usize).or_else(|| {
                            self.cfg
                                .backoff_s
                                .last()
                                .map(|s| i64::try_from(*s).unwrap_or(i64::MAX))
                        })
                    })
                    .flatten()
                    .map(|s| agora.saturating_add(s));
                db::registrar_falha_transcricao(self.conn, id, &e.0, proxima)?;
                Ok(false)
            }
        }
    }

    /// Pede Tags Sugeridas à IA. `true` = a IA respondeu (mesmo sem nenhuma Tag nova).
    fn sugerir_um(&self, s: &dyn SugestorDeTags, id: i64, agora: i64) -> Resultado<bool> {
        let info = self.obter(id)?;
        let transcricao = db::segmentos(self.conn, id)?
            .iter()
            .map(|g| g.texto.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        let entrada = EntradaSugestao {
            titulo: info.titulo.clone(),
            texto_do_usuario: info.texto.clone(),
            transcricao,
            tags_atuais: info.tags.clone(),
            tags_recusadas: db::tags_recusadas(self.conn, id)?,
        };
        match s.sugerir(&entrada) {
            Ok(tags) => {
                db::propor_tags_sugeridas(self.conn, id, &tags, agora)?;
                db::sugestao_feita(self.conn, id)?;
                self.escrever_metadados(id)?;
                Ok(true)
            }
            // IA fora do ar: a etapa continua pendente para a próxima passada.
            Err(_) => Ok(false),
        }
    }

    // ------------------------------------------------------------ Falantes (ADR 0015)

    /// Espera da próxima tentativa de um estágio (lista `backoff_s`, repetindo a última).
    fn espera_de(&self, tentativa: u32, max: u32, agora: i64) -> Option<i64> {
        (tentativa < max)
            .then(|| {
                self.espera_do_backoff(tentativa as usize).or_else(|| {
                    self.cfg
                        .backoff_s
                        .last()
                        .map(|s| i64::try_from(*s).unwrap_or(i64::MAX))
                })
            })
            .flatten()
            .map(|s| agora.saturating_add(s))
    }

    /// Separa as vozes da Transcrição de um Guardado. `true` = Falantes prontos.
    fn separar_vozes_um(&self, d: &dyn Diarizador, id: i64, agora: i64) -> Resultado<bool> {
        let info = self.obter(id)?;
        let (Some(sub), Some(midia)) = (&info.pasta, &info.midia) else {
            return Ok(false);
        };
        let caminho = self.pasta.raiz().join(sub).join(midia);
        match d.diarizar(&caminho) {
            Ok(dia) => {
                let segs = db::segmentos(self.conn, id)?;
                let (rotulos, falantes) = atribuir(&segs, &dia);
                vozes::gravar_falantes(self.conn, id, &rotulos, &falantes)?;
                self.escrever_transcricao(id)?;
                self.escrever_metadados(id)?;
                Ok(true)
            }
            Err(e) => {
                let n = vozes::tentativas_falantes(self.conn, id)? + 1;
                let proxima = self.espera_de(n, self.cfg.max_tentativas_falantes, agora);
                vozes::registrar_falha_falantes(self.conn, id, &e.0, proxima)?;
                Ok(false)
            }
        }
    }

    /// Os Falantes da Transcrição: rótulo, nome, trechos e nomes sugeridos por decidir.
    ///
    /// # Errors
    /// Guardado inexistente; falha de Catálogo.
    pub fn falantes(&self, id: i64) -> Resultado<(String, Vec<FalanteInfo>)> {
        self.obter(id)?;
        let estado = vozes::estado_falantes(self.conn, id)?.unwrap_or_default();
        Ok((estado, vozes::listar_falantes(self.conn, id)?))
    }

    /// Dá nome a um Falante (`nome` vazio tira o nome). A voz nomeada passa a gerar Falantes
    /// Sugeridos nos outros Guardados; o nome entra na busca junto com o que o Falante disse.
    ///
    /// # Errors
    /// [`ErroGuardados::Invalido`] se o Falante não existe; Guardado inexistente; falhas de
    /// Catálogo e de pasta.
    pub fn nomear_falante(&self, id: i64, rotulo: &str, nome: &str, agora: i64) -> Resultado<()> {
        self.obter(id)?;
        if !vozes::nomear_falante(self.conn, id, rotulo.trim(), Some(nome), agora)? {
            return Err(ErroGuardados::Invalido(format!(
                "o Guardado {id} não tem o Falante {rotulo:?}"
            )));
        }
        self.escrever_transcricao(id)?;
        self.escrever_metadados(id)
    }

    /// Aceita Falantes Sugeridos (`rotulos` vazio = todos; `nome` = só essa sugestão). Devolve
    /// `(rótulo, nome)` dos aceitos.
    ///
    /// # Errors
    /// Guardado inexistente; falhas de Catálogo e de pasta.
    pub fn aceitar_falantes(
        &self,
        id: i64,
        rotulos: &[String],
        nome: Option<&str>,
        agora: i64,
    ) -> Resultado<Vec<(String, String)>> {
        self.obter(id)?;
        let v = vozes::aceitar_falantes_sugeridos(self.conn, id, rotulos, nome, agora)?;
        self.escrever_transcricao(id)?;
        self.escrever_metadados(id)?;
        Ok(v)
    }

    /// Recusa Falantes Sugeridos; nunca voltam a ser propostos para o mesmo Falante. Devolve
    /// `(rótulo, nome)` dos recusados.
    ///
    /// # Errors
    /// Guardado inexistente; falhas de Catálogo e de pasta.
    pub fn recusar_falantes(
        &self,
        id: i64,
        rotulos: &[String],
        nome: Option<&str>,
        agora: i64,
    ) -> Resultado<Vec<(String, String)>> {
        self.obter(id)?;
        let v = vozes::recusar_falantes_sugeridos(self.conn, id, rotulos, nome, agora)?;
        self.escrever_metadados(id)?;
        Ok(v)
    }

    /// Falantes Sugeridos esperando decisão, em todos os Guardados.
    ///
    /// # Errors
    /// Falha de Catálogo.
    pub fn falantes_sugeridos(&self, limite: u32) -> Resultado<Vec<FalanteSugeridoPendente>> {
        Ok(vozes::sugestoes_pendentes(self.conn, limite)?)
    }

    // ------------------------------------------------- Captura da Página (ADR 0015)

    /// Captura a página de um Guardado e grava os arquivos na subpasta dele (pela porta
    /// `pasta.rs`). `Some(true)` = capturada; `Some(false)` = falhou (nova tentativa agendada);
    /// `None` = sem navegador agora (nada é registrado, o Guardado segue pendente).
    fn capturar_um(&self, c: &dyn Capturador, id: i64, agora: i64) -> Resultado<Option<bool>> {
        let info = self.obter(id)?;
        match c.capturar(&info.url) {
            Ok(cap) => {
                let sub = self.subpasta_de(&info)?;
                if let Some(png) = &cap.imagem_da_pagina {
                    self.pasta.gravar(&sub, "captura.png", png)?;
                }
                if !cap.html.is_empty() {
                    self.pasta
                        .gravar(&sub, "captura.html", cap.html.as_bytes())?;
                }
                self.pasta.gravar(
                    &sub,
                    "captura.txt",
                    texto_legivel(&cap, &info.url).as_bytes(),
                )?;
                if !cap.comentarios.is_empty() {
                    self.pasta.gravar(
                        &sub,
                        "comentarios.txt",
                        comentarios_legiveis(&cap).as_bytes(),
                    )?;
                }
                let mut fotos = 0u32;
                for (i, img) in cap.imagens.iter().enumerate() {
                    let Some(nome) = u32::try_from(i + 1)
                        .ok()
                        .and_then(|n| nome_de_imagem(n, &img.extensao))
                    else {
                        continue;
                    };
                    self.pasta.gravar(&sub, &nome, &img.bytes)?;
                    fotos += 1;
                }
                vozes::gravar_captura(
                    self.conn,
                    id,
                    cap.titulo.as_deref(),
                    &cap.texto,
                    &cap.comentarios.join("\n\n"),
                    fotos,
                    agora,
                )?;
                self.escrever_metadados(id)?;
                Ok(Some(true))
            }
            Err(ErroCaptura::Indisponivel(_)) => Ok(None),
            Err(ErroCaptura::Falhou(m)) => {
                let n = vozes::tentativas_captura(self.conn, id)? + 1;
                let proxima = self.espera_de(n, self.cfg.max_tentativas_captura, agora);
                vozes::registrar_falha_captura(self.conn, id, &m, proxima)?;
                self.escrever_metadados(id)?;
                Ok(Some(false))
            }
        }
    }

    /// O estado da Captura da Página do Guardado.
    ///
    /// # Errors
    /// Guardado inexistente; falha de Catálogo.
    pub fn captura(&self, id: i64) -> Resultado<CapturaInfo> {
        vozes::captura_info(self.conn, id)?.ok_or(ErroGuardados::NaoEncontrado(id))
    }

    // ----------------------------------------------------------------- retentar e remover

    /// Zera as tentativas e agenda um novo download agora (também reabre a Transcrição, os
    /// Falantes e a Captura da Página que desistiram).
    ///
    /// # Errors
    /// Guardado inexistente; falha de Catálogo.
    pub fn retentar(&self, id: i64, agora: i64) -> Resultado<()> {
        self.obter(id)?;
        db::reagendar_download(self.conn, id, agora)?;
        db::reagendar_transcricao(self.conn, id, agora)?;
        db_arq::reagendar_extracao(self.conn, id)?;
        vozes::reagendar_falantes(self.conn, id, agora)?;
        vozes::reagendar_captura(self.conn, id, agora)?;
        Ok(())
    }

    /// Remove o Guardado: **move** cada arquivo da subpasta dele para a Lixeira do Volume
    /// (ADR 0005; nunca apaga) e o tira da busca. Devolve quantos arquivos foram movidos. Se um
    /// arquivo falhar, o Guardado continua como estava e pode-se tentar de novo (o que já foi
    /// movido não volta a ser listado).
    ///
    /// # Errors
    /// [`ErroGuardados::SemLixeira`], [`ErroGuardados::Lixeira`], falhas de Catálogo.
    pub fn remover(&self, id: i64) -> Resultado<usize> {
        let info = self.obter(id)?;
        if info.estado == EstadoGuardado::Removido {
            return Ok(0);
        }
        let lixeira = self
            .deps
            .lixeira
            .as_ref()
            .ok_or(ErroGuardados::SemLixeira)?;
        let mut movidos = 0;
        if let Some(sub) = &info.pasta {
            for arq in self.pasta.arquivos(sub)? {
                lixeira
                    .mover(&arq)
                    .map_err(|e| ErroGuardados::Lixeira(format!("{}: {e}", arq.display())))?;
                movidos += 1;
            }
        }
        db::marcar_removido(self.conn, id)?;
        Ok(movidos)
    }

    // ----------------------------------------------------------------------------- cookies

    /// Guarda os cookies (formato Netscape) da plataforma, cifrados no Cofre; renova o login:
    /// encerra o alerta e reagenda os Guardados que falharam por login. Devolve quantos.
    ///
    /// # Errors
    /// [`ErroGuardados::SemCofre`] se o Cofre não abrir; [`ErroGuardados::Invalido`] se o texto
    /// não parecer um arquivo de cookies.
    pub fn definir_cookies(
        &self,
        plataforma: &str,
        conteudo: &str,
        agora: i64,
    ) -> Resultado<usize> {
        let plataforma = plataforma.trim().to_lowercase();
        if plataforma.is_empty()
            || plataforma.len() > 30
            || !plataforma
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(ErroGuardados::Invalido(
                "a plataforma deve ter só letras, números, `-` e `_` (ex.: instagram)".into(),
            ));
        }
        if !parece_netscape(conteudo) {
            return Err(ErroGuardados::Invalido(
                "o conteúdo não parece um arquivo de cookies no formato Netscape (cookies.txt)"
                    .into(),
            ));
        }
        let cif = self
            .deps
            .cifrador
            .as_ref()
            .filter(|c| c.disponivel())
            .ok_or(ErroGuardados::SemCofre)?;
        let blob = cif.cifrar(conteudo).ok_or(ErroGuardados::SemCofre)?;
        db::gravar_cookies(self.conn, &plataforma, &blob, agora)?;
        db::resolver_alertas(self.conn, &plataforma, CausaFalha::Login, agora)?;
        Ok(db::reagendar_por_login(self.conn, &plataforma, agora)?)
    }

    // ------------------------------------------------------------------- arquivos da pasta

    /// Reescreve `metadados.json` do Guardado (link, data de envio, autor, texto, Tags...).
    /// Guardado removido não tem mais pasta para escrever.
    fn escrever_metadados(&self, id: i64) -> Resultado<()> {
        let info = self.obter(id)?;
        let Some(sub) = &info.pasta else {
            return Ok(());
        };
        if info.estado == EstadoGuardado::Removido {
            return Ok(());
        }
        let doc = serde_json::json!({
            "versao": 1,
            "id": info.id,
            "url": info.url,
            "plataforma": info.plataforma,
            "titulo": info.titulo,
            "autor": info.autor,
            "duracao_s": info.duracao_s,
            "data_envio": info.data_envio,
            "recebido_em": info.recebido_em,
            "texto": info.texto,
            "tags": info.tags,
            "tags_sugeridas": info.tags_sugeridas,
            "origem_texto": info.origem_texto,
            "compartilhado_em": info.compartilhado_em,
            "midia": info.midia,
            "detalhes": info.detalhes,
            "arquivo": info.arquivo,
            "ocr_texto": info.ocr_texto,
            "capturado_em": info.capturado_em,
            "extracao": info.extracao,
            "estado": info.estado,
            "transcricao": info.transcricao,
            "ultimo_erro": info.ultimo_erro,
            "falantes": vozes::listar_falantes(self.conn, id)?
                .iter()
                .map(|f| {
                    serde_json::json!({
                        "rotulo": f.rotulo,
                        "nome": f.nome,
                        "trechos": f.trechos,
                        "sugeridos": f.sugeridos.iter().map(|s| &s.nome).collect::<Vec<_>>(),
                    })
                })
                .collect::<Vec<_>>(),
            "captura": vozes::captura_info(self.conn, id)?.map(|c| serde_json::json!({
                "estado": c.estado,
                "titulo_da_pagina": c.titulo_da_pagina,
                "imagens": c.imagens,
                "capturado_em": c.capturado_em,
                "ultimo_erro": c.ultimo_erro,
            })),
        });
        self.pasta.gravar(
            sub,
            "metadados.json",
            serde_json::to_string_pretty(&doc)?.as_bytes(),
        )
    }

    /// `transcricao.json` (segmentos) e `transcricao.txt` (legível, com `[hh:mm:ss]`).
    fn escrever_transcricao(&self, id: i64) -> Resultado<()> {
        let info = self.obter(id)?;
        let Some(sub) = &info.pasta else {
            return Ok(());
        };
        if info.transcricao != EstadoTranscricao::Pronta {
            return Ok(());
        }
        let segs = vozes::segmentos_com_falantes(self.conn, id)?;
        let json: Vec<serde_json::Value> = segs
            .iter()
            .map(|s| {
                let mut v = serde_json::json!({
                    "inicio_s": s.inicio_s,
                    "fim_s": s.fim_s,
                    "texto": s.texto,
                });
                if let Some(r) = &s.rotulo {
                    v["falante"] = serde_json::json!(r);
                }
                if let Some(n) = &s.nome {
                    v["nome"] = serde_json::json!(n);
                }
                v
            })
            .collect();
        self.pasta.gravar(
            sub,
            "transcricao.json",
            serde_json::to_string_pretty(&json)?.as_bytes(),
        )?;
        let txt: String = segs
            .iter()
            .map(|s| match s.nome.as_ref().or(s.rotulo.as_ref()) {
                Some(quem) => format!("[{}] {quem}: {}\n", hms(s.inicio_s), s.texto),
                None => format!("[{}] {}\n", hms(s.inicio_s), s.texto),
            })
            .collect();
        self.pasta.gravar(sub, "transcricao.txt", txt.as_bytes())
    }
}

/// `3725.4` para `01:02:05`.
#[must_use]
pub fn hms(segundos: f64) -> String {
    let t = segundos.max(0.0) as u64;
    format!("{:02}:{:02}:{:02}", t / 3600, (t % 3600) / 60, t % 60)
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn hms_formata() {
        assert_eq!(hms(0.0), "00:00:00");
        assert_eq!(hms(3725.4), "01:02:05");
        assert_eq!(hms(-3.0), "00:00:00");
    }
}
