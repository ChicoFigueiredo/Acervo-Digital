//! Contrato dos Guardados (ADR 0010) entre clientes (GUI, CLI, MCP) e o agente.
//!
//! Os pedidos vivem em [`Comando::Guardados`](crate::Comando) com uma [`AcaoGuardados`]; a
//! resposta é sempre `Resposta::Guardados { dados }` com um [`DadosGuardados`]. Nada aqui devolve
//! cookie: o conteúdo só entra (`CookiesDefinir`) e nunca sai, nem para o MCP (ADR 0006).

use serde::{Deserialize, Serialize};

/// Estado do Guardado quanto à mídia.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EstadoGuardado {
    /// Recebido, ainda sem tentativa de download.
    Pendente,
    /// Download em curso (volta a `Pendente` se o agente cair no meio).
    Baixando,
    ComMidia,
    /// O download falhou: o Guardado existe só com link e texto, e há retentativas agendadas.
    SemMidia,
    /// Movido para a Lixeira do Volume.
    Removido,
}

impl EstadoGuardado {
    #[must_use]
    pub fn como_texto(self) -> &'static str {
        match self {
            Self::Pendente => "pendente",
            Self::Baixando => "baixando",
            Self::ComMidia => "com_midia",
            Self::SemMidia => "sem_midia",
            Self::Removido => "removido",
        }
    }

    #[must_use]
    pub fn de_texto(t: &str) -> Option<Self> {
        Some(match t {
            "pendente" => Self::Pendente,
            "baixando" => Self::Baixando,
            "com_midia" => Self::ComMidia,
            "sem_midia" => Self::SemMidia,
            "removido" => Self::Removido,
            _ => return None,
        })
    }
}

/// Estado da Transcrição.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EstadoTranscricao {
    /// Sem mídia ainda: nada a transcrever.
    SemMidia,
    Pendente,
    Pronta,
    /// Esgotou as tentativas.
    Desistiu,
}

impl EstadoTranscricao {
    #[must_use]
    pub fn como_texto(self) -> &'static str {
        match self {
            Self::SemMidia => "sem_midia",
            Self::Pendente => "pendente",
            Self::Pronta => "pronta",
            Self::Desistiu => "desistiu",
        }
    }

    #[must_use]
    pub fn de_texto(t: &str) -> Option<Self> {
        Some(match t {
            "sem_midia" => Self::SemMidia,
            "pendente" => Self::Pendente,
            "pronta" => Self::Pronta,
            "desistiu" => Self::Desistiu,
            _ => return None,
        })
    }
}

/// Por que o download falhou.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CausaFalha {
    /// Login ou cookie ausente, inválido ou vencido: o Hub deve alertar.
    Login,
    Rede,
    /// Vídeo removido, privado ou inexistente.
    Indisponivel,
    Outra,
}

impl CausaFalha {
    #[must_use]
    pub fn como_texto(self) -> &'static str {
        match self {
            Self::Login => "login",
            Self::Rede => "rede",
            Self::Indisponivel => "indisponivel",
            Self::Outra => "outra",
        }
    }

    #[must_use]
    pub fn de_texto(t: &str) -> Option<Self> {
        Some(match t {
            "login" => Self::Login,
            "rede" => Self::Rede,
            "indisponivel" => Self::Indisponivel,
            "outra" => Self::Outra,
            _ => return None,
        })
    }
}

/// Um Guardado por inteiro (sem os segmentos da Transcrição).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GuardadoInfo {
    pub id: i64,
    pub url: String,
    pub plataforma: String,
    pub texto: String,
    pub titulo: Option<String>,
    pub autor: Option<String>,
    pub duracao_s: Option<f64>,
    /// Data de envio (publicação) do vídeo ou post, em segundos Unix, se a plataforma disse.
    pub data_envio: Option<i64>,
    pub recebido_em: i64,
    pub estado: EstadoGuardado,
    pub transcricao: EstadoTranscricao,
    /// Subpasta dentro da Pasta dos Guardados.
    pub pasta: Option<String>,
    /// Nome do arquivo de mídia dentro da subpasta.
    pub midia: Option<String>,
    pub tags: Vec<String>,
    pub tags_sugeridas: Vec<String>,
    pub segmentos: u32,
    pub tentativas: u32,
    pub proxima_tentativa: Option<i64>,
    pub ultimo_erro: Option<String>,
    pub causa_erro: Option<CausaFalha>,
    /// Como o texto do usuário foi escrito, quando veio do Chico Hub (`typed`, `voice_service`,
    /// `voice_device`). `voice_device` (reconhecimento do celular) é o selo de qualidade menor.
    #[serde(default)]
    pub origem_texto: Option<String>,
    /// Instante (segundos Unix) em que o usuário tocou em Enviar no celular, se veio do Hub.
    #[serde(default)]
    pub compartilhado_em: Option<i64>,
}

/// Item de listagem.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GuardadoResumo {
    pub id: i64,
    pub url: String,
    pub plataforma: String,
    pub titulo: Option<String>,
    pub estado: EstadoGuardado,
    pub transcricao: EstadoTranscricao,
    pub tags: Vec<String>,
    pub tags_sugeridas: Vec<String>,
    pub recebido_em: i64,
}

/// Onde o termo casou.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrigemAchado {
    Transcricao,
    Titulo,
    Texto,
    Tags,
    /// Texto e comentários da Captura da Página (ADR 0015).
    Pagina,
}

impl OrigemAchado {
    #[must_use]
    pub fn como_texto(self) -> &'static str {
        match self {
            Self::Transcricao => "transcricao",
            Self::Titulo => "titulo",
            Self::Texto => "texto",
            Self::Tags => "tags",
            Self::Pagina => "pagina",
        }
    }

    #[must_use]
    pub fn de_texto(t: &str) -> Option<Self> {
        Some(match t {
            "transcricao" => Self::Transcricao,
            "titulo" => Self::Titulo,
            "texto" => Self::Texto,
            "tags" => Self::Tags,
            "pagina" => Self::Pagina,
            _ => return None,
        })
    }
}

/// Um trecho que casou com a busca. `instante_s` só existe para a Transcrição.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AchadoBusca {
    pub guardado_id: i64,
    pub titulo: Option<String>,
    pub url: String,
    pub origem: OrigemAchado,
    /// Trecho com o termo entre `[` e `]`.
    pub trecho: String,
    pub instante_s: Option<f64>,
}

/// Alerta consultável pelo Hub (o envio é de outra frente).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AlertaGuardados {
    pub id: i64,
    pub plataforma: String,
    pub causa: CausaFalha,
    pub mensagem: String,
    pub guardado_id: Option<i64>,
    pub criado_em: i64,
}

/// O que um `Processar` fez.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumoProcessamentoGuardados {
    /// A Chave `guardados` estava pausada: nada foi feito.
    pub pausado: bool,
    pub baixados: u32,
    pub falhas_download: u32,
    pub transcritos: u32,
    pub falhas_transcricao: u32,
    pub tags_sugeridas: u32,
    /// Retomados de uma execução interrompida.
    pub recuperados: u32,
    /// Transcrições em que as vozes foram separadas (Falantes).
    #[serde(default)]
    pub falantes_separados: u32,
    #[serde(default)]
    pub falhas_falantes: u32,
    /// Falantes Sugeridos propostos (por similaridade de voz) nesta passada.
    #[serde(default)]
    pub falantes_sugeridos: u32,
    /// Capturas da Página feitas.
    #[serde(default)]
    pub capturas: u32,
    #[serde(default)]
    pub falhas_captura: u32,
}

/// Contagens da fila dos Guardados.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilaGuardados {
    /// Pasta dos Guardados configurada.
    pub ligado: bool,
    /// Chave `guardados` pausada.
    pub pausada: bool,
    /// Guardados que não foram removidos.
    pub total: u32,
    pub pendentes: u32,
    pub baixando: u32,
    pub com_midia: u32,
    pub sem_midia: u32,
    /// Com mídia e Transcrição ainda por fazer.
    pub transcricao_pendente: u32,
    /// Guardados com Tags Sugeridas esperando o usuário aceitar ou recusar.
    pub com_tags_sugeridas: u32,
    /// Com Transcrição pronta e as vozes ainda por separar.
    #[serde(default)]
    pub falantes_pendentes: u32,
    /// Guardados com Falantes Sugeridos esperando o usuário aceitar ou recusar.
    #[serde(default)]
    pub com_falantes_sugeridos: u32,
    /// Capturas da Página por fazer (pendentes, vencidas ou não).
    #[serde(default)]
    pub captura_pendente: u32,
    /// Itens que `Processar` trabalharia agora (já venceu a espera da retentativa, o serviço
    /// da etapa existe e a Chave deixa). Zero = nada a fazer até o próximo horário.
    pub prontos_agora: u32,
    /// Próximo horário de retentativa (segundos Unix), se algo espera.
    pub proxima_em: Option<i64>,
}

/// Configuração publicada (sem segredo algum).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigGuardadosInfo {
    pub ligado: bool,
    pub pasta: Option<String>,
    pub ytdlp: String,
    pub ffmpeg: Option<String>,
    pub transcricao_url: Option<String>,
    pub transcricao_modelo: String,
    pub idioma: Option<String>,
    pub ia_modelo: Option<String>,
    pub ia_endpoint: String,
    pub altura_maxima: u32,
    pub backoff_s: Vec<u64>,
    pub pausada: bool,
    /// Serviço de diarização (separação de vozes); `None` = Falantes parados.
    #[serde(default)]
    pub diarizacao_url: Option<String>,
    /// Similaridade mínima (cosseno, 0 a 1) para propor um Falante Sugerido.
    #[serde(default)]
    pub diarizacao_limiar: f64,
    /// Captura da Página ligada.
    #[serde(default)]
    pub captura: bool,
    /// Perfil do navegador do DAG (o login do Instagram e do Facebook vive aqui).
    #[serde(default)]
    pub navegador_perfil: Option<String>,
    /// Chrome (nome ou caminho); `None` = procura nos lugares de sempre.
    #[serde(default)]
    pub chrome: Option<String>,
    /// Chrome sem o sandbox (só para máquina sem *user namespaces*).
    #[serde(default)]
    pub chrome_sem_sandbox: bool,
}

/// Um Falante da Transcrição de um Guardado.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FalanteInfo {
    /// "Falante 1", "Falante 2"...
    pub rotulo: String,
    /// O nome que o usuário deu (ou aceitou).
    pub nome: Option<String>,
    /// Quantos trechos da Transcrição são dele.
    pub trechos: u32,
    pub duracao_s: f64,
    /// Falantes Sugeridos ainda por decidir, do mais parecido ao menos.
    pub sugeridos: Vec<SugestaoDeFalante>,
}

/// Um nome proposto por semelhança de voz.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SugestaoDeFalante {
    pub nome: String,
    /// Cosseno entre as impressões de voz, de 0 a 1.
    pub similaridade: f64,
}

/// Um Falante Sugerido esperando decisão, com o Guardado a que pertence (para o Hub).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FalanteSugeridoPendente {
    pub guardado_id: i64,
    pub titulo: Option<String>,
    pub rotulo: String,
    pub nome: String,
    pub similaridade: f64,
}

/// A Captura da Página de um Guardado.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CapturaInfo {
    pub guardado_id: i64,
    /// `pendente`, `pronta` ou `desistiu`.
    pub estado: String,
    pub tentativas: u32,
    pub proxima_tentativa: Option<i64>,
    pub ultimo_erro: Option<String>,
    pub titulo_da_pagina: Option<String>,
    /// Tamanho do texto e dos comentários capturados, em caracteres.
    pub texto_caracteres: u32,
    pub comentarios_caracteres: u32,
    /// Quantas imagens do post foram guardadas.
    pub imagens: u32,
    pub capturado_em: Option<i64>,
}

/// Pedidos dos Guardados.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "acao", rename_all = "snake_case")]
pub enum AcaoGuardados {
    /// Cria o Guardado (ou junta texto e Tags ao que já existe para o mesmo link).
    Adicionar {
        url: String,
        #[serde(default)]
        texto: String,
        #[serde(default)]
        tags: Vec<String>,
    },
    /// Grava um Envio da Caixa de Entrada do Chico Hub como Guardado. Idempotente por
    /// `envio_id` (o `shareId`): receber de novo o mesmo envio não duplica nem muda nada. O
    /// agente só confirma o envio ao Hub depois desta resposta.
    Receber {
        envio_id: String,
        url: String,
        #[serde(default)]
        texto: String,
        #[serde(default)]
        tags: Vec<String>,
        /// `typed`, `voice_service` ou `voice_device`.
        #[serde(default)]
        origem_texto: Option<String>,
        #[serde(default)]
        compartilhado_em: Option<i64>,
    },
    /// Contagens da fila (e quantos itens já estão prontos para `Processar`).
    Fila,
    /// Todas as Tags conhecidas (as do usuário), as mais usadas primeiro.
    TagsConhecidas,
    Listar {
        #[serde(default)]
        estado: Option<EstadoGuardado>,
        #[serde(default)]
        tag: Option<String>,
        #[serde(default)]
        limite: Option<u32>,
    },
    Buscar {
        termo: String,
        #[serde(default)]
        limite: Option<u32>,
    },
    Detalhar {
        id: i64,
    },
    /// Acrescenta Tags (as que o usuário digitou).
    TagsAdicionar {
        id: i64,
        tags: Vec<String>,
    },
    /// Aceita Tags Sugeridas; vazio = todas as sugeridas.
    TagsAceitar {
        id: i64,
        #[serde(default)]
        tags: Vec<String>,
    },
    /// Recusa Tags Sugeridas (não voltam a ser propostas); vazio = todas.
    TagsRecusar {
        id: i64,
        #[serde(default)]
        tags: Vec<String>,
    },
    /// Trabalha a fila (download, Transcrição, Tags Sugeridas) uma vez.
    Processar {
        #[serde(default)]
        limite: Option<u32>,
    },
    /// Zera as tentativas e agenda um novo download agora.
    Retentar {
        id: i64,
    },
    /// Move a mídia do Guardado para a Lixeira do Volume (nunca apaga).
    Remover {
        id: i64,
    },
    ConfigObter,
    /// Altera campos da configuração (objeto JSON; só as chaves presentes mudam).
    ConfigDefinir {
        alteracoes: serde_json::Value,
    },
    /// Guarda cookies (formato Netscape) da plataforma, cifrados no Cofre. Sem comando de leitura.
    CookiesDefinir {
        plataforma: String,
        conteudo: String,
    },
    CookiesRemover {
        plataforma: String,
    },
    /// Plataformas que têm cookie guardado (nunca o conteúdo).
    CookiesListar,
    /// Alertas abertos, para o Hub (cookie vencido, por exemplo).
    Alertas,
    /// Pausa ou religa a Chave `guardados` (persistente).
    Chave {
        pausada: bool,
    },
    /// Os Falantes da Transcrição do Guardado, com os nomes e os Falantes Sugeridos.
    FalantesListar {
        id: i64,
    },
    /// Dá nome a um Falante (`nome` vazio tira o nome). A voz nomeada passa a gerar Falantes
    /// Sugeridos nos outros Guardados.
    FalantesNomear {
        id: i64,
        rotulo: String,
        nome: String,
    },
    /// Aceita Falantes Sugeridos (vazio = todos os rótulos com sugestão). Com `nome`, aceita só
    /// essa sugestão.
    FalantesAceitar {
        id: i64,
        #[serde(default)]
        rotulos: Vec<String>,
        #[serde(default)]
        nome: Option<String>,
    },
    /// Recusa Falantes Sugeridos (não voltam). Mesmos parâmetros de `FalantesAceitar`.
    FalantesRecusar {
        id: i64,
        #[serde(default)]
        rotulos: Vec<String>,
        #[serde(default)]
        nome: Option<String>,
    },
    /// Falantes Sugeridos esperando decisão em todos os Guardados (para o Hub).
    FalantesSugeridos {
        #[serde(default)]
        limite: Option<u32>,
    },
    /// O estado da Captura da Página do Guardado.
    Captura {
        id: i64,
    },
}

/// Respostas dos Guardados.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "tipo", rename_all = "snake_case")]
pub enum DadosGuardados {
    Guardado {
        guardado: Box<GuardadoInfo>,
    },
    Lista {
        itens: Vec<GuardadoResumo>,
    },
    Busca {
        achados: Vec<AchadoBusca>,
    },
    Processado {
        resumo: ResumoProcessamentoGuardados,
    },
    Alertas {
        alertas: Vec<AlertaGuardados>,
    },
    Config {
        config: ConfigGuardadosInfo,
    },
    Cookies {
        plataformas: Vec<String>,
    },
    Recebido {
        id: i64,
        /// O link ainda não era um Guardado.
        novo: bool,
        /// O envio já tinha sido gravado antes (reentrega): nada mudou.
        ja_recebido: bool,
    },
    Fila {
        fila: FilaGuardados,
    },
    Tags {
        tags: Vec<String>,
    },
    Falantes {
        guardado_id: i64,
        /// `sem_transcricao`, `pendente`, `pronta` ou `desistiu`.
        estado: String,
        falantes: Vec<FalanteInfo>,
    },
    FalantesSugeridos {
        itens: Vec<FalanteSugeridoPendente>,
    },
    Captura {
        captura: CapturaInfo,
    },
    Ok {
        mensagem: String,
    },
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn acoes_serializam_e_voltam() {
        for a in [
            AcaoGuardados::Adicionar {
                url: "https://youtu.be/x".into(),
                texto: "t".into(),
                tags: vec!["f1".into()],
            },
            AcaoGuardados::Buscar {
                termo: "Gilles Villeneuve".into(),
                limite: Some(5),
            },
            AcaoGuardados::TagsAceitar {
                id: 3,
                tags: vec![],
            },
            AcaoGuardados::CookiesDefinir {
                plataforma: "instagram".into(),
                conteudo: "x".into(),
            },
            AcaoGuardados::Chave { pausada: true },
            AcaoGuardados::Receber {
                envio_id: "abcdefghijklmnop".into(),
                url: "https://youtu.be/x".into(),
                texto: String::new(),
                tags: vec![],
                origem_texto: Some("voice_device".into()),
                compartilhado_em: Some(1),
            },
            AcaoGuardados::Fila,
            AcaoGuardados::TagsConhecidas,
            AcaoGuardados::FalantesNomear {
                id: 1,
                rotulo: "Falante 1".into(),
                nome: "Fulano".into(),
            },
            AcaoGuardados::FalantesAceitar {
                id: 1,
                rotulos: vec![],
                nome: None,
            },
            AcaoGuardados::Captura { id: 2 },
        ] {
            let j = serde_json::to_string(&a).unwrap();
            assert_eq!(serde_json::from_str::<AcaoGuardados>(&j).unwrap(), a);
        }
    }

    #[test]
    fn estados_ida_e_volta_no_texto() {
        for e in [
            EstadoGuardado::Pendente,
            EstadoGuardado::Baixando,
            EstadoGuardado::ComMidia,
            EstadoGuardado::SemMidia,
            EstadoGuardado::Removido,
        ] {
            assert_eq!(EstadoGuardado::de_texto(e.como_texto()), Some(e));
        }
    }
}
