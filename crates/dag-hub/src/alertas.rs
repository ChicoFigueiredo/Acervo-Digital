//! Alertas: só o que pede ação. Cada ocorrência tem um `eventId` estável; resolve-se quando a
//! causa some. A reconciliação compara o que **deve** estar aberto com o que já foi publicado.

use std::collections::BTreeMap;

use dag_core::{EstadoExecucao, StatusExecucao};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::cliente::ClienteHub;
use crate::erro::{ErroHub, Resultado};
use crate::instantaneo::{Instantaneo, SituacaoChave};
use crate::util::{iso_utc, truncar};

/// Gravidade pedida ao Gateway (ele limita pela severidade máxima do plugin).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severidade {
    Info,
    Importante,
    Urgente,
}

impl Severidade {
    fn nome(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Importante => "important",
            Self::Urgente => "urgent",
        }
    }
}

/// Um Alerta que o DAG quer ver aberto no Hub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alerta {
    /// `eventId`: identifica a ocorrência (estável entre ciclos e reinícios).
    pub chave: String,
    pub severidade: Severidade,
    pub titulo: String,
    pub mensagem: String,
}

impl Alerta {
    /// # Errors
    /// [`ErroHub::Invalido`] se a chave não cabe no `eventId` do Gateway
    /// (`^[A-Za-z0-9._:-]+$`, até 160) ou se título e mensagem estão vazios.
    pub fn novo(
        chave: impl Into<String>,
        severidade: Severidade,
        titulo: &str,
        mensagem: &str,
    ) -> Resultado<Self> {
        let chave = chave.into();
        if chave.is_empty()
            || chave.len() > 160
            || !chave
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".:_-".contains(&b))
        {
            return Err(ErroHub::Invalido(
                "chave do alerta fora de ^[A-Za-z0-9._:-]{1,160}$".into(),
            ));
        }
        if titulo.trim().is_empty() || mensagem.trim().is_empty() {
            return Err(ErroHub::Invalido("alerta sem título ou mensagem".into()));
        }
        Ok(Self {
            chave,
            severidade,
            titulo: truncar(titulo.trim(), 140),
            mensagem: truncar(mensagem.trim(), 1000),
        })
    }

    /// Corpo de `POST .../alerts` (alert-event.schema.json).
    #[must_use]
    pub fn evento(&self) -> Value {
        json!({
            "eventId": self.chave,
            "severity": self.severidade.nome(),
            "title": self.titulo,
            "message": self.mensagem,
            "ackRequired": false,
            "requestedPresentation": ["inbox", "push"],
        })
    }
}

/// Alertas que o retrato do DAG pede agora: varredura com erro, Pedido de Senha aberto, Chave em
/// Autopausa.
#[must_use]
pub fn alertas_do_instantaneo(inst: &Instantaneo) -> Vec<Alerta> {
    let mut v = Vec::new();
    for e in &inst.execucoes {
        if !varredura_com_erro(e) || foi_superada(e, &inst.execucoes) {
            continue;
        }
        let raizes = if e.raizes.is_empty() {
            "todas as Raízes".to_string()
        } else {
            e.raizes.join(", ")
        };
        let (titulo, motivo) = if e.estado == EstadoExecucao::Falhou {
            ("Varredura parou com erro", "parou com erro")
        } else {
            ("Varredura terminou com erros", "terminou com erros")
        };
        let msg = format!(
            "A varredura {} de {raizes} {motivo}: {} erro(s) em {} arquivo(s), encerrada em {}. \
             Veja os erros da varredura no DAG.",
            e.id.0,
            e.erros,
            e.arquivos,
            e.encerrada_em.map_or_else(|| "?".into(), iso_utc),
        );
        if let Ok(a) = Alerta::novo(
            format!("dag.varredura.{}", e.id.0),
            Severidade::Importante,
            titulo,
            &msg,
        ) {
            v.push(a);
        }
    }
    if let Some(a) = alerta_de_pedidos_de_senha(inst) {
        v.push(a);
    }
    for c in inst
        .chaves
        .iter()
        .filter(|c| c.situacao == SituacaoChave::Autopausa)
    {
        let nome: String = c
            .nome
            .chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() {
                    ch.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect();
        let msg = format!(
            "A Chave {} entrou em Autopausa{}. Ela volta sozinha quando a condição da regra for \
             satisfeita.",
            c.nome,
            c.motivo
                .as_deref()
                .map(|m| format!(": {m}"))
                .unwrap_or_default()
        );
        if let Ok(a) = Alerta::novo(
            format!("dag.chave.{nome}.{}", c.desde.unwrap_or(0)),
            Severidade::Importante,
            &format!("Chave {} em Autopausa", c.nome),
            &msg,
        ) {
            v.push(a);
        }
    }
    v
}

/// Um só Alerta para todos os Pedidos de Senha abertos (ADR 0013 do Hub: um por contêiner virava
/// rajada de push). A chave leva o id do pedido aberto mais antigo: o alerta fica o mesmo enquanto
/// ele estiver aberto, e o Gateway deduplica pelo `eventId`. A contagem do título é a da abertura;
/// a atual está na Tela.
fn alerta_de_pedidos_de_senha(inst: &Instantaneo) -> Option<Alerta> {
    let abertos: Vec<_> = inst
        .pedidos
        .iter()
        .filter(|p| p.estado == "aberto" && p.tipo == "pedido_senha")
        .collect();
    let mais_antigo = abertos.iter().min_by_key(|p| p.id)?;
    let n = abertos.len();
    let titulo = if n == 1 {
        "1 pedido de senha aguardando".to_string()
    } else {
        format!("{n} pedidos de senha aguardando")
    };
    let exemplo = mais_antigo.objeto.as_deref().unwrap_or("(sem caminho)");
    let msg = if n == 1 {
        format!(
            "O contêiner {exemplo} está cifrado e nenhuma senha conhecida abriu. Informe a senha \
             na Fila de Serviço do DAG; o trabalho segue sem ele."
        )
    } else {
        format!(
            "{n} contêineres estão cifrados e nenhuma senha conhecida abriu (o mais antigo: \
             {exemplo}). Informe as senhas na Fila de Serviço do DAG; o trabalho segue sem eles. \
             A contagem atual está na Tela do DAG."
        )
    };
    Alerta::novo(
        format!("dag.pedidos-senha.{}", mais_antigo.id),
        Severidade::Importante,
        &titulo,
        &msg,
    )
    .ok()
}

fn varredura_com_erro(e: &StatusExecucao) -> bool {
    e.estado == EstadoExecucao::Falhou || e.estado_detalhe == "concluida_com_erros"
}

/// A causa some quando uma execução posterior cobre as mesmas Raízes e terminou sem erro.
fn foi_superada(e: &StatusExecucao, todas: &[StatusExecucao]) -> bool {
    todas.iter().any(|o| {
        o.id.0 > e.id.0
            && matches!(
                o.estado_detalhe.as_str(),
                "concluida" | "concluida_com_avisos"
            )
            && (o.raizes.is_empty() || e.raizes.iter().all(|r| o.raizes.contains(r)))
    })
}

// ---------------------------------------------------------------------------------------------
// Reconciliação

/// Alerta já publicado no Gateway.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Publicado {
    /// `None`: o Gateway já o tem como resolvido (alguém resolveu à mão); não se republica.
    pub alert_id: Option<String>,
    /// Veio de outro módulo ([`crate::publicar_alerta`]): só some por [`crate::resolver_alerta`],
    /// nunca porque o retrato do DAG deixou de pedi-lo (outro módulo é dono da causa).
    #[serde(default)]
    pub externo: bool,
}

/// Alertas publicados, por chave (`eventId`). Persistido para sobreviver a reinícios do agente.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EstadoAlertas {
    pub publicados: BTreeMap<String, Publicado>,
}

/// O que uma reconciliação fez.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ResumoAlertas {
    pub publicados: usize,
    pub deduplicados: usize,
    pub resolvidos: usize,
    /// Primeiro erro: se transitório (rede, 5xx, credenciais) o resto fica para o próximo ciclo.
    pub erro: Option<String>,
}

/// Quantos alertas uma reconciliação publica, no máximo; o resto fica para o próximo ciclo. O
/// Gateway aceita 20 por plugin a cada 10 s (ADR 0013 do Hub).
pub const MAX_PUBLICACOES_POR_CICLO: usize = 10;

/// Quantos alertas obsoletos uma reconciliação resolve, no máximo (resolver não gera push, mas
/// cada um é um pedido ao Gateway).
pub const MAX_RESOLUCOES_POR_CICLO: usize = 10;

fn interrompe(e: &ErroHub) -> bool {
    e.transitorio() || matches!(e, ErroHub::Credenciais)
}

/// Publica o que falta (`auto` e `externos`) e resolve o que o retrato do DAG deixou de pedir,
/// até [`MAX_PUBLICACOES_POR_CICLO`] e [`MAX_RESOLUCOES_POR_CICLO`] por chamada. Para no primeiro
/// erro transitório (inclusive o 429 do Gateway).
pub fn reconciliar(
    cliente: &ClienteHub,
    estado: &mut EstadoAlertas,
    auto: &[Alerta],
    externos: &[Alerta],
) -> ResumoAlertas {
    let mut r = ResumoAlertas::default();
    let desejados = auto
        .iter()
        .map(|a| (a, false))
        .chain(externos.iter().map(|a| (a, true)));
    for (a, externo) in desejados {
        if let Some(p) = estado.publicados.get_mut(&a.chave) {
            p.externo |= externo;
            continue;
        }
        if r.publicados + r.deduplicados >= MAX_PUBLICACOES_POR_CICLO {
            continue;
        }
        match cliente.publicar_alerta(&a.evento()) {
            Ok(p) => {
                if p.deduplicado {
                    r.deduplicados += 1;
                } else {
                    r.publicados += 1;
                }
                estado.publicados.insert(
                    a.chave.clone(),
                    Publicado {
                        alert_id: Some(p.alert_id),
                        externo,
                    },
                );
            }
            Err(ErroHub::JaResolvido) => {
                estado.publicados.insert(
                    a.chave.clone(),
                    Publicado {
                        alert_id: None,
                        externo,
                    },
                );
            }
            Err(e) => {
                r.erro.get_or_insert_with(|| e.to_string());
                if interrompe(&e) {
                    return r;
                }
            }
        }
    }
    let obsoletos: Vec<String> = estado
        .publicados
        .iter()
        .filter(|(k, p)| !p.externo && !auto.iter().any(|a| &a.chave == *k))
        .map(|(k, _)| k.clone())
        .take(MAX_RESOLUCOES_POR_CICLO)
        .collect();
    for chave in obsoletos {
        match resolver_publicado(cliente, estado, &chave) {
            Ok(true) => r.resolvidos += 1,
            Ok(false) => {}
            Err(e) => {
                r.erro.get_or_insert_with(|| e.to_string());
                if interrompe(&e) {
                    return r;
                }
            }
        }
    }
    r
}

/// Resolve no Gateway o alerta publicado sob `chave` e o tira do estado. `Ok(false)` se a chave
/// não estava publicada.
///
/// # Errors
/// Falha ao resolver (o alerta continua no estado, para nova tentativa).
pub fn resolver_publicado(
    cliente: &ClienteHub,
    estado: &mut EstadoAlertas,
    chave: &str,
) -> Resultado<bool> {
    let Some(p) = estado.publicados.get(chave) else {
        return Ok(false);
    };
    if let Some(id) = &p.alert_id {
        match cliente.resolver_alerta(id) {
            Ok(()) | Err(ErroHub::NaoEncontrado) => {}
            Err(e) => return Err(e),
        }
    }
    estado.publicados.remove(chave);
    Ok(true)
}
