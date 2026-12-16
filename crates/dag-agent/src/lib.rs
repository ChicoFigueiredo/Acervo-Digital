//! `dag-agent`: o escritor único do Catálogo (spec §6).
//!
//! [`Agente`] abre o Catálogo, garante por trava exclusiva que nenhum outro processo escreve nele
//! ([`GuardaEscritor`]) e executa [`Comando`](dag_core::Comando)s em processo, devolvendo
//! [`Resposta`](dag_core::Resposta) (modo 1, agente de sessão). [`Servidor`] é o mesmo agente
//! como processo de longa duração (`dag agente`), servindo um socket Unix protegido
//! ([`protocolo`]); [`Cliente`] e [`Conexao`] são o lado de GUI, CLI e MCP, que usam o agente em
//! segundo plano se houver e, senão, uma sessão em processo.
//!
//! Somente leitura sobre o acervo: o agente só escreve no Catálogo, no arquivo de trava ao lado
//! dele e nos destinos de backup pedidos pelo usuário.

#![cfg_attr(test, allow(clippy::unwrap_used))]

mod abertura;
mod acesso;
mod agente;
pub mod autopausa;
mod biblioteca;
mod caminho;
pub mod chaves;
mod classificador;
pub mod cliente;
pub mod cofre;
mod conteineres;
mod erro;
mod exibir;
mod explorar;
mod finalidade;
mod guardados;
mod guardados_hub;
mod hub;
pub mod lancar;
pub mod lixeira;
pub mod observador;
pub mod parametros;
pub mod protocolo;
mod registro;
pub mod servico;
pub mod servidor;
pub mod termica;
mod trava;
pub mod versao;

pub use abertura::{
    PassadaAbertura, PoliticaAbertura, RelatorioAbertura, VerificarAoAbrir,
    registrar_reinicio_planejado,
};
pub use agente::{Agente, executar_comando, incremento_pendente, somente_leitura};
pub use autopausa::{Autopausa, NvidiaSmi, ReguladorIa, SondaVram, Vram};
pub use biblioteca::{
    ClassificadorIa, ExtratorIndisponivel, ExtratorLivro, ExtratorPadrao, IaIndisponivel, IaLocal,
    ResumoVigia, SaidaExtracao, SaidaMembro,
};
pub use caminho::{
    VAR_CATALOGO, caminho_catalogo_do_ambiente, caminho_do_lock, resolver_caminho_catalogo,
};
pub use chaves::Chaves;
pub use classificador::ClassificadorPorExtensao;
pub use cliente::{
    Assinatura, Cancelador, Cliente, Conexao, OpcoesConexao, VAR_SOCKET, caminho_socket_padrao,
    resolver_caminho_socket,
};
pub use erro::ErroAgente;
pub use exibir::ExibidorStderr;
pub use guardados_hub::CadenciaGuardados;
pub use lancar::{OpcoesLancamento, garantir_agente, localizar_dag, sem_agente_do_ambiente};
pub use observador::{EventoObservado, Observador, OpcoesObservador};
pub use parametros::Parametros;
pub use protocolo::InfoServidor;
pub use servidor::{CofreHub, ConfigServidor, ReinicioPedido, Servidor, uid_autorizado};
pub use termica::{SondaSistema, SondaTermica, Termica};
pub use trava::GuardaEscritor;
pub use versao::{
    DetectorTroca, IdentidadeBinario, PoliticaAtualizacao, SituacaoVersao, comparar,
    comparar_instalado,
};
