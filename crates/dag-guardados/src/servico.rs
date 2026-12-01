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
    CausaFalha, EstadoGuardado, EstadoTranscricao, GuardadoInfo, ResumoProcessamentoGuardados,
};
use dag_store::guardados as db;
use db::SegmentoTranscricao;
use rusqlite::Connection;

use crate::baixador::{Baixador, PedidoDownload, YtDlp};
use crate::cifrador::Cifrador;
use crate::config::Config;
use crate::cookies::parece_netscape;
use crate::erro::{ErroGuardados, Resultado};
use crate::fonte::{Envio, FonteDeEnvios};
use crate::lixeira::Lixeira;
use crate::pasta::PastaDosGuardados;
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResultadoRecebimento {
    pub id: i64,
    /// O link ainda não era um Guardado.
    pub novo: bool,
    /// O envio já tinha sido gravado (reentrega): nada foi alterado.
    pub ja_recebido: bool,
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
        Ok(Self {
            conn,
            cfg,
            pasta,
            deps,
        })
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
            return Ok(ResultadoRecebimento {
                id,
                novo: false,
                ja_recebido: true,
            });
        }
        let a = self.adicionar_sem_metadados(
            &envio.url,
            &envio.texto,
            &envio.tags,
            Some(envio_id),
            agora,
        )?;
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
        Ok(ResultadoRecebimento {
            id: a.id,
            novo: a.novo,
            ja_recebido: false,
        })
    }

    /// Recolhe os envios da caixa de entrada e confirma os que foram gravados no Catálogo.
    ///
    /// # Errors
    /// Falha da própria fonte.
    pub fn ingerir(&self, fonte: &mut dyn FonteDeEnvios, agora: i64) -> Resultado<ResumoIngestao> {
        let mut r = ResumoIngestao::default();
        let mut confirmar = Vec::new();
        for e in fonte.proximos(500)? {
            match self.receber(&e, agora) {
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
        let cookies = self.cookies_de(&info.plataforma)?;
        let pedido = PedidoDownload {
            url: &info.url,
            destino: &dir,
            cookies: cookies.as_deref(),
            altura_maxima: self.cfg.altura_maxima,
        };
        match self.deps.baixador.baixar(&pedido) {
            Ok(m) => {
                db::registrar_download(self.conn, id, &m.arquivo, &m.meta, agora)?;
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
                            "Cookies de {} ausentes, inválidos ou vencidos: renove-os para baixar os Guardados dessa plataforma",
                            info.plataforma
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

    // ----------------------------------------------------------------- retentar e remover

    /// Zera as tentativas e agenda um novo download agora (também reabre a Transcrição que
    /// desistiu).
    ///
    /// # Errors
    /// Guardado inexistente; falha de Catálogo.
    pub fn retentar(&self, id: i64, agora: i64) -> Resultado<()> {
        self.obter(id)?;
        db::reagendar_download(self.conn, id, agora)?;
        db::reagendar_transcricao(self.conn, id, agora)?;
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
            "estado": info.estado,
            "transcricao": info.transcricao,
            "ultimo_erro": info.ultimo_erro,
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
        let segs = db::segmentos(self.conn, id)?;
        self.pasta.gravar(
            sub,
            "transcricao.json",
            serde_json::to_string_pretty(&segs)?.as_bytes(),
        )?;
        let txt: String = segs
            .iter()
            .map(|s: &SegmentoTranscricao| format!("[{}] {}\n", hms(s.inicio_s), s.texto))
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
