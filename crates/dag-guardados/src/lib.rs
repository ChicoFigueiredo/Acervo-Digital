//! Guardados do DAG (ADR 0010, 0011): vídeos e posts que o usuário compartilhou, com download
//! (yt-dlp), Transcrição com instante de cada trecho, busca de texto completo, Tags e Tags
//! Sugeridas.
//!
//! * [`servico::Servico`] orquestra a fila persistente (a tabela `guardados` do Catálogo): cadastro,
//!   download com retentativas, Transcrição, Tags Sugeridas, remoção para a Lixeira do Volume.
//! * [`pasta::PastaDosGuardados`] é a **única** porta de escrita em disco deste crate (e a única
//!   pasta onde o DAG cria arquivos). Os testes de segurança de dados vigiam as duas coisas.
//! * Tudo que fala com o mundo é trait injetável: [`baixador::Baixador`] (yt-dlp),
//!   [`transcritor::Transcritor`] (API de transcrição compatível com a da OpenAI),
//!   [`diarizador::Diarizador`] (serviço de separação de vozes, Falantes, ADR 0015),
//!   [`capturador::Capturador`] (Captura da Página pelo navegador do DAG, ADR 0015),
//!   [`sugestor::SugestorDeTags`] (Ollama), [`fonte::FonteDeEnvios`] (caixa de entrada),
//!   [`lixeira::Lixeira`], [`cifrador::Cifrador`] (Cofre).
//!
//! Só o agente grava (ADR 0004): este crate nunca abre o Catálogo por conta própria.

#![cfg_attr(test, allow(clippy::unwrap_used))]

pub mod baixador;
pub mod capturador;
pub mod cifrador;
pub mod config;
pub mod cookies;
pub mod diarizador;
pub mod erro;
pub mod executar;
pub mod extrator;
pub mod fonte;
pub mod info;
pub mod lixeira;
pub mod navegador;
pub mod pasta;
pub mod servico;
pub mod sugestor;
pub mod transcritor;
pub mod url;

pub use baixador::{Baixador, ErroDownload, MidiaBaixada, PedidoDownload, YtDlp};
pub use capturador::{Captura, Capturador, ErroCaptura, ImagemCapturada};
pub use cifrador::Cifrador;
pub use config::Config;
pub use diarizador::{Diarizacao, Diarizador, ErroDiarizacao, HttpDiarizador};
pub use erro::ErroGuardados;
pub use extrator::{ExtratorDeTexto, PdfToText};
pub use fonte::{Envio, FonteDeEnvios, FonteEmMemoria, gravar_arquivo_do_envio};
pub use lixeira::Lixeira;
pub use navegador::{ChromeCapturador, OpcoesNavegador};
pub use pasta::{ArquivoEmGravacao, PastaDosGuardados, nome_do_arquivo_enviado};
pub use servico::{
    Dependencias, Estagios, ResultadoAdicao, ResultadoRecebimento, ResumoIngestao, Servico,
};
pub use sugestor::{EntradaSugestao, ErroSugestao, SugestorDeTags, SugestorIa};
pub use transcritor::{ErroTranscricao, HttpTranscritor, Transcricao, Transcritor};
