//! `dag-hub`: o DAG como "Backend do plugin" declarativo do Chico Hub.
//!
//! Só chamadas HTTP **de saída** ao Gateway (o DAG nunca abre porta): token M2M
//! (`client_credentials`), a Tela `visao-geral` e Alertas idempotentes por `eventId`. Segredo e
//! token nunca vão a log, `Debug` ou mensagem de erro; o `client_secret` fica cifrado no Cofre do
//! DAG. Sem configuração, nada é publicado e nada quebra.

#![cfg_attr(test, allow(clippy::unwrap_used))]

pub mod alertas;
pub mod alertas_guardados;
pub mod caixa;
pub mod cliente;
pub mod config;
pub mod erro;
mod global;
mod http;
pub mod hub;
pub mod instantaneo;
pub mod tela;
pub mod tela_acervo;
pub mod tela_guardados;
pub mod token;
mod util;

pub use alertas::{Alerta, Severidade, alertas_do_instantaneo};
pub use caixa::{AcaoHub, EnvioHub, FonteGateway};
pub use cliente::{
    AlertaPublicado, ClienteHub, ESPERA_MAXIMA, MAX_BYTES_TELA, MAX_BYTES_TELA_EFEMERA,
    tags_publicaveis,
};
pub use config::{
    ConfigHub, ConfigSalva, Credencial, PLUGIN_ID_PADRAO, caminho_config, caminho_estado, carregar,
    salvar,
};
pub use erro::ErroHub;
pub use global::{desregistrar, desregistrar_se, publicar_alerta, registrar, resolver_alerta};
pub use hub::{Cadencia, Efeito, EstadoHub, Hub, ResultadoCiclo, ler_estado};
pub use instantaneo::{EstadoChave, GuardadosVistos, Instantaneo, SituacaoChave, jobs_trabalhando};
pub use tela::{TELA_VISAO_GERAL, montar as montar_tela};
pub use tela_acervo::ACAO_ACERVO_BUSCAR;
pub use tela_guardados::{
    ACAO_BUSCAR, ACAO_FALANTE_ACEITAR, ACAO_FALANTE_NOMEAR, ACAO_FALANTE_RECUSAR, ACAO_TAG_ACEITAR,
    ACAO_TAG_RECUSAR, TELA_GUARDADOS,
};
pub use util::{iso_utc, unix_de_iso};
