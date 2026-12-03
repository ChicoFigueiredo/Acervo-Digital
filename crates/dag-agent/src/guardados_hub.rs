//! Os Guardados ligados ao Chico Hub: três laços de saída (o agente nunca abre porta).
//!
//! * **Caixa de Entrada**: long-poll de Envios (`shares.consume`); cada link vira um Guardado no
//!   Catálogo (escritor único) e **só depois** é confirmado ao Gateway (`confirmed`; link inválido
//!   é `rejected` com mensagem). Reentrega (lease de 5 min) é idempotente por `shareId`. Publica a
//!   lista de Tags quando muda (`tags.publish`).
//! * **Ações** da Tela `guardados` (`actions.consume`): a busca responde com Tela efêmera de
//!   resultados; aceitar e recusar Tag Sugerida mexem no Catálogo.
//! * **Agenda**: chama `Processar` quando há fila pronta (respeitando a Chave `guardados` e os
//!   horários de retentativa) e mantém os Alertas de cookie do Hub em dia.
//!
//! Tudo só roda com o Hub configurado e os Guardados ligados; a Chave `guardados` pausada
//! congela a Caixa de Entrada e o `Processar` (a fila fica guardada no Gateway e no Catálogo).

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use dag_core::{AcaoGuardados, Comando, DadosGuardados, FilaGuardados, Resposta};
use dag_guardados::{ErroGuardados, PastaDosGuardados, gravar_arquivo_do_envio};
use dag_hub::alertas_guardados::{PREFIXO_COOKIE, alerta_de_cookie, chave_cookie};
use dag_hub::tela_guardados::{
    ACAO_BUSCAR, ACAO_FALANTE_ACEITAR, ACAO_FALANTE_NOMEAR, ACAO_FALANTE_RECUSAR, ACAO_TAG_ACEITAR,
    ACAO_TAG_RECUSAR, tela_busca,
};
use dag_hub::{AcaoHub, Efeito, EnvioHub, ErroHub, Hub};

use crate::hub::FonteHub;

/// Tempos dos laços. Em produção: espera longa de 20 s (o Gateway aceita até 30 s) e `Processar`
/// no máximo a cada minuto.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CadenciaGuardados {
    /// `waitMs` dos long-polls da Caixa de Entrada e das Ações.
    pub espera: Duration,
    /// Entre conferências da fila (e dos Alertas) quando o último `Processar` fez algo ou há
    /// fila.
    pub agenda: Duration,
    /// Depois de um `Processar` que não adiantou nada (IA fora do ar, por exemplo).
    pub agenda_ociosa: Duration,
    /// Primeira espera depois de uma falha (dobra a cada falha seguida, até 5 min).
    pub recuo_inicial: Duration,
}

impl Default for CadenciaGuardados {
    fn default() -> Self {
        Self {
            espera: Duration::from_secs(20),
            agenda: Duration::from_secs(60),
            agenda_ociosa: Duration::from_secs(300),
            recuo_inicial: Duration::from_secs(5),
        }
    }
}

/// Itens por etapa em cada `Processar` do laço: curto, para não prender o escritor por horas
/// (um envio ou uma Tag aceita espera atrás do `Processar` em curso).
const LIMITE_PROCESSAR: u32 = 5;

/// Teto do recuo depois de falhas seguidas.
const RECUO_MAXIMO: Duration = Duration::from_secs(300);

/// Sobe os três laços (desligados do `join`: acabam sozinhos quando o agente encerra, no máximo
/// uma espera longa depois).
pub(crate) fn iniciar(
    f: &Arc<dyn FonteHub>,
    hub: &Arc<Hub>,
    cad: CadenciaGuardados,
) -> std::io::Result<Vec<JoinHandle<()>>> {
    let sinal = Arc::new(AtomicBool::new(false));
    let mut v = Vec::new();
    {
        let (f, h, s) = (Arc::clone(f), Arc::clone(hub), Arc::clone(&sinal));
        v.push(
            std::thread::Builder::new()
                .name("dag-agente-caixa".into())
                .spawn(move || laco_caixa(&f, &h, cad, &s))?,
        );
    }
    {
        let (f, h) = (Arc::clone(f), Arc::clone(hub));
        v.push(
            std::thread::Builder::new()
                .name("dag-agente-acoes".into())
                .spawn(move || laco_acoes(&f, &h, cad))?,
        );
    }
    {
        let (f, h) = (Arc::clone(f), Arc::clone(hub));
        v.push(
            std::thread::Builder::new()
                .name("dag-agente-agenda".into())
                .spawn(move || laco_agenda(&f, &h, cad, &sinal))?,
        );
    }
    Ok(v)
}

// ------------------------------------------------------------------------------- utilidades

/// Dorme até `total`, acordando para sair se o agente encerrar.
fn dormir(f: &dyn FonteHub, total: Duration) {
    let fim = Instant::now() + total;
    while !f.encerrando() {
        let resta = fim.saturating_duration_since(Instant::now());
        if resta.is_zero() {
            return;
        }
        std::thread::sleep(resta.min(Duration::from_millis(100)));
    }
}

/// Recuo exponencial: `inicial`, o dobro, o dobro... até 5 min.
fn recuo(inicial: Duration, falhas: u32) -> Duration {
    inicial
        .saturating_mul(1u32 << falhas.saturating_sub(1).min(10))
        .min(RECUO_MAXIMO)
}

/// Avisa uma vez por mensagem (o log não enche com a mesma falha a cada tentativa).
#[derive(Default)]
struct Aviso(Option<String>);

impl Aviso {
    fn falha(&mut self, laco: &str, msg: &str) {
        if self.0.as_deref() != Some(msg) {
            eprintln!("agente: Hub ({laco}): {msg}; nova tentativa com recuo");
            self.0 = Some(msg.to_string());
        }
    }
    fn ok(&mut self) {
        self.0 = None;
    }
}

fn fila_dos_guardados(f: &dyn FonteHub) -> Option<FilaGuardados> {
    match f.consultar(Comando::Guardados {
        acao: AcaoGuardados::Fila,
    })? {
        Resposta::Guardados {
            dados: DadosGuardados::Fila { fila },
        } => Some(fila),
        _ => None,
    }
}

/// O Hub está configurado e os Guardados ligados? (A Chave pausada é tratada por quem precisa.)
fn guardados_no_hub(f: &dyn FonteHub, hub: &Hub) -> Option<FilaGuardados> {
    if !hub.configurado() {
        return None;
    }
    fila_dos_guardados(f).filter(|fila| fila.ligado)
}

/// Depois de um long-poll vazio que voltou cedo demais (Gateway que não segura a conexão),
/// espera o resto do tempo para não martelar.
fn completar_espera(f: &dyn FonteHub, inicio: Instant, espera: Duration) {
    let gasto = inicio.elapsed();
    if gasto < espera {
        dormir(f, espera - gasto);
    }
}

fn resposta_de_guardados(r: Resposta) -> Result<DadosGuardados, String> {
    match r {
        Resposta::Guardados { dados } => Ok(dados),
        Resposta::Erro { codigo, mensagem } => Err(format!("{codigo}: {mensagem}")),
        outra => Err(format!("resposta inesperada: {outra:?}")),
    }
}

// ---------------------------------------------------------------------------- Caixa de Entrada

fn laco_caixa(f: &Arc<dyn FonteHub>, hub: &Arc<Hub>, cad: CadenciaGuardados, sinal: &AtomicBool) {
    let mut falhas = 0u32;
    let mut aviso = Aviso::default();
    let mut tags_publicadas: Option<Vec<String>> = None;
    while !f.encerrando() {
        let Some(fila) = guardados_no_hub(f.as_ref(), hub) else {
            tags_publicadas = None;
            dormir(f.as_ref(), Duration::from_secs(2).min(cad.espera));
            continue;
        };
        // A lista de Tags sobe logo que o Hub está configurado, mesmo vazia ou com a Chave pausada.
        let tags = publicar_tags_se_mudou(f.as_ref(), hub, &mut tags_publicadas);
        if fila.pausada && tags.is_ok() {
            dormir(f.as_ref(), Duration::from_secs(2).min(cad.espera));
            continue;
        }
        let r = tags.and_then(|()| uma_rodada_da_caixa(f.as_ref(), hub, cad, sinal));
        match r {
            Ok(()) => {
                falhas = 0;
                aviso.ok();
            }
            Err(e) => {
                falhas = falhas.saturating_add(1);
                aviso.falha("Caixa de Entrada", &e);
                dormir(f.as_ref(), recuo(cad.recuo_inicial, falhas));
            }
        }
    }
}

/// Uma espera longa por um Envio e, se veio, grava e confirma.
fn uma_rodada_da_caixa(
    f: &dyn FonteHub,
    hub: &Hub,
    cad: CadenciaGuardados,
    sinal: &AtomicBool,
) -> Result<(), String> {
    let Some(cliente) = hub.cliente().map_err(|e| e.to_string())? else {
        return Ok(());
    };
    let inicio = Instant::now();
    let Some(envio) = cliente
        .proximo_envio(cad.espera)
        .map_err(|e| e.to_string())?
    else {
        completar_espera(f, inicio, cad.espera);
        return Ok(());
    };
    tratar_envio(f, hub, &envio, sinal)
}

/// Grava o Envio como Guardado e **depois** o confirma. Falha de gravação não confirma: o
/// Gateway entrega de novo em 5 min (`deliveryCount` > 1) e o Catálogo reconhece o `shareId`.
fn tratar_envio(
    f: &dyn FonteHub,
    hub: &Hub,
    envio: &EnvioHub,
    sinal: &AtomicBool,
) -> Result<(), String> {
    let e = envio.como_envio();
    let r = f.executar(Comando::Guardados {
        acao: AcaoGuardados::Receber {
            envio_id: e.id,
            url: e.url,
            texto: e.texto,
            tags: e.tags,
            origem_texto: e.origem_texto,
            compartilhado_em: e.compartilhado_em,
            arquivo: e.arquivo.map(|arquivo| {
                Box::new(dag_core::EnvioDeArquivo {
                    arquivo,
                    ocr_texto: e.ocr_texto,
                    capturado_em: e.capturado_em,
                })
            }),
        },
    });
    let cliente = hub
        .cliente()
        .map_err(|e| e.to_string())?
        .ok_or_else(|| ErroHub::NaoConfigurado.to_string())?;
    match r {
        Resposta::Guardados {
            dados:
                DadosGuardados::Recebido {
                    id,
                    arquivo_pendente,
                    subpasta,
                    pasta_raiz,
                    ..
                },
        } => {
            // Envio de arquivo: os bytes vêm do Gateway, em fluxo e fora do escritor, direto para
            // a subpasta do Guardado (pela porta `pasta.rs`), e só depois do SHA-256 conferido o
            // Catálogo registra o arquivo.
            if arquivo_pendente {
                baixar_e_registrar(f, &cliente, envio, id, subpasta, pasta_raiz)?;
            }
            // Gravado no Catálogo: agora sim.
            cliente
                .confirmar_envio(&envio.share_id)
                .map_err(|e| format!("confirmar o envio: {e}"))?;
            sinal.store(true, Ordering::SeqCst);
            hub.forcar_coleta();
            Ok(())
        }
        // Link que o Guardado não aceita: nunca será processado; o Hub mostra o motivo.
        Resposta::Erro { codigo, mensagem } if codigo == "invalido" => cliente
            .rejeitar_envio(&envio.share_id, &mensagem)
            .map_err(|e| format!("rejeitar o envio: {e}")),
        outra => Err(format!(
            "envio {} não gravado ({}); fica na Caixa para a próxima entrega",
            envio.share_id,
            resposta_de_guardados(outra).err().unwrap_or_default()
        )),
    }
}

/// Baixa o arquivo do Envio para a subpasta do Guardado e o registra no Catálogo. Falha deixa o
/// Envio sem ack: o que já foi gravado fica em `.arquivo.parcial` e a reentrega (lease de 5 min)
/// retoma de onde parou.
fn baixar_e_registrar(
    f: &dyn FonteHub,
    cliente: &dag_hub::ClienteHub,
    envio: &EnvioHub,
    id: i64,
    subpasta: Option<String>,
    pasta_raiz: Option<String>,
) -> Result<(), String> {
    let (Some(arq), Some(sub), Some(raiz)) = (&envio.arquivo, subpasta, pasta_raiz) else {
        return Err("o Guardado de arquivo voltou sem pasta ou sem arquivo".into());
    };
    let pasta = PastaDosGuardados::abrir(std::path::Path::new(&raiz))
        .map_err(|e| format!("abrir a Pasta dos Guardados: {e}"))?;
    let nome = gravar_arquivo_do_envio(&pasta, &sub, arq, |destino| {
        cliente
            .baixar_arquivo(&envio.share_id, destino)
            .map_err(|e| ErroGuardados::Fonte(e.to_string()))
    })
    .map_err(|e| format!("baixar o arquivo do envio {}: {e}", envio.share_id))?;
    match f.executar(Comando::Guardados {
        acao: AcaoGuardados::ArquivoRecebido {
            id,
            nome_gravado: nome,
        },
    }) {
        Resposta::Guardados { .. } => Ok(()),
        outra => Err(format!(
            "registrar o arquivo do envio {}: {}",
            envio.share_id,
            resposta_de_guardados(outra).err().unwrap_or_default()
        )),
    }
}

fn publicar_tags_se_mudou(
    f: &dyn FonteHub,
    hub: &Hub,
    publicadas: &mut Option<Vec<String>>,
) -> Result<(), String> {
    let Some(Resposta::Guardados {
        dados: DadosGuardados::Tags { tags },
    }) = f.consultar(Comando::Guardados {
        acao: AcaoGuardados::TagsConhecidas,
    })
    else {
        return Ok(());
    };
    let validas = dag_hub::tags_publicaveis(&tags);
    if publicadas.as_ref() == Some(&validas) {
        return Ok(());
    }
    let Some(cliente) = hub.cliente().map_err(|e| e.to_string())? else {
        return Ok(());
    };
    cliente
        .publicar_tags(&validas)
        .map_err(|e| format!("publicar as Tags: {e}"))?;
    *publicadas = Some(validas);
    Ok(())
}

// --------------------------------------------------------------------------------------- Ações

fn laco_acoes(f: &Arc<dyn FonteHub>, hub: &Arc<Hub>, cad: CadenciaGuardados) {
    let mut falhas = 0u32;
    let mut aviso = Aviso::default();
    while !f.encerrando() {
        if !hub.configurado() {
            dormir(f.as_ref(), Duration::from_secs(2).min(cad.espera));
            continue;
        }
        match uma_rodada_das_acoes(f.as_ref(), hub, cad) {
            Ok(()) => {
                falhas = 0;
                aviso.ok();
            }
            Err(e) => {
                falhas = falhas.saturating_add(1);
                aviso.falha("Ações", &e);
                dormir(f.as_ref(), recuo(cad.recuo_inicial, falhas));
            }
        }
    }
}

fn uma_rodada_das_acoes(f: &dyn FonteHub, hub: &Hub, cad: CadenciaGuardados) -> Result<(), String> {
    let Some(cliente) = hub.cliente().map_err(|e| e.to_string())? else {
        return Ok(());
    };
    let inicio = Instant::now();
    let Some(acao) = cliente
        .proxima_acao(cad.espera)
        .map_err(|e| e.to_string())?
    else {
        completar_espera(f, inicio, cad.espera);
        return Ok(());
    };
    let resposta = atender_acao(f, hub, &acao);
    cliente
        .responder_acao(
            &acao.id,
            resposta.ok,
            Some(&resposta.mensagem),
            resposta.tela.as_ref(),
        )
        .map_err(|e| format!("responder a ação {}: {e}", acao.acao))
}

/// O que se responde ao Hub.
struct RespostaAcao {
    ok: bool,
    mensagem: String,
    tela: Option<serde_json::Value>,
}

impl RespostaAcao {
    fn ok(mensagem: impl Into<String>) -> Self {
        Self {
            ok: true,
            mensagem: mensagem.into(),
            tela: None,
        }
    }
    fn erro(mensagem: impl Into<String>) -> Self {
        Self {
            ok: false,
            mensagem: mensagem.into(),
            tela: None,
        }
    }
}

fn atender_acao(f: &dyn FonteHub, hub: &Hub, a: &AcaoHub) -> RespostaAcao {
    match a.acao.as_str() {
        ACAO_BUSCAR => buscar(f, a),
        dag_hub::ACAO_ACERVO_BUSCAR => buscar_acervo(f, a),
        ACAO_TAG_ACEITAR | ACAO_TAG_RECUSAR => decidir_tag(f, hub, a),
        ACAO_FALANTE_NOMEAR | ACAO_FALANTE_ACEITAR | ACAO_FALANTE_RECUSAR => {
            decidir_falante(f, hub, a)
        }
        outra => RespostaAcao::erro(format!("Ação desconhecida: {outra}")),
    }
}

fn buscar(f: &dyn FonteHub, a: &AcaoHub) -> RespostaAcao {
    let Some(termo) = a.texto("query").map(str::trim).filter(|t| !t.is_empty()) else {
        return RespostaAcao::erro("Digite ou dite o que buscar.");
    };
    let r = f.consultar(Comando::Guardados {
        acao: AcaoGuardados::Buscar {
            termo: termo.to_string(),
            limite: Some(dag_hub::tela_guardados::MAX_RESULTADOS as u32),
        },
    });
    match r.map(resposta_de_guardados) {
        Some(Ok(DadosGuardados::Busca { achados })) => {
            let n = achados.len();
            RespostaAcao {
                ok: true,
                mensagem: match n {
                    0 => "Nada encontrado.".into(),
                    1 => "1 resultado.".into(),
                    n => format!("{n} resultados."),
                },
                tela: Some(tela_busca(termo, &achados)),
            }
        }
        Some(Err(e)) => RespostaAcao::erro(format!("Busca falhou: {e}")),
        _ => RespostaAcao::erro("Busca indisponível agora."),
    }
}

/// `acervo.buscar`: a Busca do Acervo pelo Gateway (reserva de quem está sem Tailscale).
fn buscar_acervo(f: &dyn FonteHub, a: &AcaoHub) -> RespostaAcao {
    let Some(termo) = a.texto("query").map(str::trim).filter(|t| !t.is_empty()) else {
        return RespostaAcao::erro("Digite ou dite o que buscar.");
    };
    let r = f.consultar(Comando::Acesso {
        acao: dag_core::AcaoAcesso::Buscar {
            termo: termo.to_string(),
            limite: Some(dag_hub::tela_guardados::MAX_RESULTADOS as u32),
        },
    });
    match r {
        Some(Resposta::Acesso {
            dados: dag_core::DadosAcesso::Busca { achados },
        }) => RespostaAcao {
            ok: true,
            mensagem: match achados.len() {
                0 => "Nada encontrado.".into(),
                1 => "1 resultado.".into(),
                n => format!("{n} resultados."),
            },
            tela: Some(dag_hub::tela_acervo::tela_busca(termo, &achados)),
        },
        Some(Resposta::Erro { mensagem, .. }) => {
            RespostaAcao::erro(format!("Busca falhou: {mensagem}"))
        }
        _ => RespostaAcao::erro("Busca indisponível agora."),
    }
}

fn decidir_tag(f: &dyn FonteHub, hub: &Hub, a: &AcaoHub) -> RespostaAcao {
    let Some(id) = a.inteiro("guardado") else {
        return RespostaAcao::erro("Falta o Guardado.");
    };
    let tags: Vec<String> = a
        .texto("tag")
        .map(|t| vec![t.to_string()])
        .unwrap_or_default();
    let aceitar = a.acao == ACAO_TAG_ACEITAR;
    let acao = if aceitar {
        AcaoGuardados::TagsAceitar { id, tags }
    } else {
        AcaoGuardados::TagsRecusar { id, tags }
    };
    match resposta_de_guardados(f.executar(Comando::Guardados { acao })) {
        Ok(DadosGuardados::Ok { mensagem }) => {
            hub.forcar_coleta();
            RespostaAcao::ok(mensagem)
        }
        Ok(_) => RespostaAcao::ok(if aceitar { "Aceita." } else { "Recusada." }),
        Err(e) => RespostaAcao::erro(e),
    }
}

/// Nomear, aceitar ou recusar um Falante (ADR 0015). O nome de `nomear` vem do campo de texto da
/// Ação (`nome`, ou `query` quando é o campo de busca/ditado).
fn decidir_falante(f: &dyn FonteHub, hub: &Hub, a: &AcaoHub) -> RespostaAcao {
    let Some(id) = a.inteiro("guardado") else {
        return RespostaAcao::erro("Falta o Guardado.");
    };
    let rotulo = a.texto("falante").map(str::trim).filter(|t| !t.is_empty());
    let nome = a
        .texto("nome")
        .or_else(|| a.texto("query"))
        .map(str::trim)
        .filter(|t| !t.is_empty());
    let rotulos: Vec<String> = rotulo.map(|r| vec![r.to_string()]).unwrap_or_default();
    let acao = match a.acao.as_str() {
        ACAO_FALANTE_NOMEAR => {
            let (Some(rotulo), Some(nome)) = (rotulo, nome) else {
                return RespostaAcao::erro("Diga qual Falante e o nome dele.");
            };
            AcaoGuardados::FalantesNomear {
                id,
                rotulo: rotulo.to_string(),
                nome: nome.to_string(),
            }
        }
        ACAO_FALANTE_ACEITAR => AcaoGuardados::FalantesAceitar {
            id,
            rotulos,
            nome: nome.map(str::to_string),
        },
        _ => AcaoGuardados::FalantesRecusar {
            id,
            rotulos,
            nome: nome.map(str::to_string),
        },
    };
    match resposta_de_guardados(f.executar(Comando::Guardados { acao })) {
        Ok(DadosGuardados::Ok { mensagem }) => {
            hub.forcar_coleta();
            RespostaAcao::ok(mensagem)
        }
        Ok(_) => RespostaAcao::ok("Feito."),
        Err(e) => RespostaAcao::erro(e),
    }
}

// --------------------------------------------------------------------------------------- Agenda

fn laco_agenda(f: &Arc<dyn FonteHub>, hub: &Arc<Hub>, cad: CadenciaGuardados, sinal: &AtomicBool) {
    let mut espera = cad.agenda;
    let mut publicados: BTreeSet<String> = hub
        .alertas_externos_publicados(PREFIXO_COOKIE)
        .into_iter()
        .collect();
    let mut aviso = Aviso::default();
    while !f.encerrando() {
        // Acorda cedo se chegou um envio novo.
        let fim = Instant::now() + espera;
        while !f.encerrando() && Instant::now() < fim && !sinal.swap(false, Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(50));
        }
        if f.encerrando() {
            return;
        }
        let Some(fila) = guardados_no_hub(f.as_ref(), hub) else {
            espera = cad.agenda;
            continue;
        };
        espera = cad.agenda;
        if !fila.pausada && fila.prontos_agora > 0 {
            match processar(f.as_ref()) {
                Ok(fez_algo) => {
                    aviso.ok();
                    if fez_algo {
                        hub.forcar_coleta();
                    } else {
                        espera = cad.agenda_ociosa;
                    }
                }
                Err(e) => {
                    aviso.falha("Processar", &e);
                    espera = cad.agenda_ociosa;
                }
            }
        }
        sincronizar_alertas(f.as_ref(), &mut publicados);
    }
}

/// Um `Processar` curto. `true` = andou alguma coisa.
fn processar(f: &dyn FonteHub) -> Result<bool, String> {
    let r = f.executar(Comando::Guardados {
        acao: AcaoGuardados::Processar {
            limite: Some(LIMITE_PROCESSAR),
        },
    });
    match resposta_de_guardados(r)? {
        DadosGuardados::Processado { resumo: r } => Ok(!r.pausado
            && r.baixados
                + r.falhas_download
                + r.transcritos
                + r.falhas_transcricao
                + r.tags_sugeridas
                + r.recuperados
                + r.falantes_separados
                + r.falhas_falantes
                + r.falantes_sugeridos
                + r.capturas
                + r.falhas_captura
                > 0),
        _ => Ok(false),
    }
}

/// Alerta de cookie: abre no Hub o que os Guardados têm aberto por login e resolve o que fechou
/// (cookie renovado, ou um download da plataforma deu certo). `publicados` é o que já está no
/// Hub; falha de rede deixa tudo como está para a próxima passada.
fn sincronizar_alertas(f: &dyn FonteHub, publicados: &mut BTreeSet<String>) {
    let Some(Resposta::Guardados {
        dados: DadosGuardados::Alertas { alertas },
    }) = f.consultar(Comando::Guardados {
        acao: AcaoGuardados::Alertas,
    })
    else {
        return;
    };
    let mut desejados: BTreeSet<String> = BTreeSet::new();
    for a in &alertas {
        let Ok(Some(alerta)) = alerta_de_cookie(a) else {
            continue;
        };
        desejados.insert(chave_cookie(a));
        if publicados.contains(&alerta.chave) {
            continue;
        }
        let chave = alerta.chave.clone();
        match dag_hub::publicar_alerta(alerta) {
            Ok(Efeito::Feito) => {
                publicados.insert(chave);
            }
            Ok(Efeito::SemConfiguracao | Efeito::Pendente(_)) => {}
            Err(e) => eprintln!("agente: Hub (alerta de cookie): {e}"),
        }
    }
    let fechados: Vec<String> = publicados.difference(&desejados).cloned().collect();
    for chave in fechados {
        match dag_hub::resolver_alerta(&chave) {
            Ok(Efeito::Feito) => {
                publicados.remove(&chave);
            }
            Ok(Efeito::SemConfiguracao | Efeito::Pendente(_)) => {}
            Err(e) => eprintln!("agente: Hub (resolver alerta de cookie): {e}"),
        }
    }
}
