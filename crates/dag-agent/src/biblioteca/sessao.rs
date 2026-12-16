//! Sessão de Curadoria no agente: abre ou continua no início do `processar`, soma o que cada
//! item conclui, registra as pausas e fecha com a fila vazia ou com o cancelamento explícito.
//!
//! Pausa, interrupção, reinício do agente e troca de binário (o `processar` termina com
//! "PAUSADO") nunca fecham a sessão: ela continua quando o processamento volta.

use dag_core::Chave;
use dag_core::EstadoChave;
use dag_core::Resposta;
use dag_core::biblioteca::{ContadoresSessao, DesfechoSessao, MotivoPausaSessao};
use dag_store::biblioteca as store;

use super::dados;
use crate::agente::Agente;
use crate::erro::ErroAgente;

/// Horas de ritmo devolvidas quando o pedido não diz.
const HORAS_PADRAO: u32 = 24;
/// Teto de horas devolvidas (duas semanas).
const HORAS_MAXIMO: u32 = 24 * 14;

/// Como o `processar` terminou, para decidir o destino da sessão.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FimDoProcessamento {
    /// Terminou sem ser interrompido.
    Normal,
    /// Parou por pedido de cancelamento (do usuário ou encerramento do agente).
    Interrompido,
    /// Terminou com erro.
    Erro,
}

impl Agente {
    /// Sessão aberta (ou a última fechada) com as últimas horas de ritmo.
    pub(super) fn sessao_biblioteca(&self, horas: Option<u32>) -> Result<Resposta, ErroAgente> {
        let horas = horas.unwrap_or(HORAS_PADRAO).clamp(1, HORAS_MAXIMO);
        let sessao = store::ler_sessao(self.conexao(), self.agora_biblio(), horas)?;
        Ok(dados(dag_core::biblioteca::DadosBiblioteca::Sessao {
            sessao,
        }))
    }

    /// Início do `processar`: abre ou continua a sessão (a pausa em curso termina).
    pub(super) fn sessao_iniciar(&mut self) -> Result<(), ErroAgente> {
        let aberta = store::abrir_ou_continuar_sessao(self.conexao(), self.agora_biblio())?;
        self.biblio.sessao_ativa = aberta.is_some();
        Ok(())
    }

    /// Começa uma pausa na sessão, se o `processar` a mantém. Falha de gravação não interrompe o
    /// trabalho.
    pub(crate) fn sessao_pausada(&self, motivo: MotivoPausaSessao, detalhe: Option<&str>) {
        if self.biblio.sessao_ativa {
            let _ = store::abrir_pausa_sessao(self.conexao(), self.agora_biblio(), motivo, detalhe);
        }
    }

    /// O trabalho voltou: a pausa em curso termina.
    pub(crate) fn sessao_retomada(&self) {
        if self.biblio.sessao_ativa {
            let _ = store::fechar_pausa_sessao(self.conexao(), self.agora_biblio());
        }
    }

    /// Chave desligada: motivo e detalhe da pausa conforme o estado dela.
    pub(super) fn motivo_da_chave(&self, chave: Chave) -> (MotivoPausaSessao, Option<String>) {
        match self.chaves.estado(chave) {
            EstadoChave::Autopausa { motivo } => (MotivoPausaSessao::Autopausa, Some(motivo)),
            EstadoChave::Erro { motivo } => (MotivoPausaSessao::ChaveDesligada, Some(motivo)),
            _ => (MotivoPausaSessao::ChaveDesligada, None),
        }
    }

    /// Soma à sessão o que o item acabou de concluir e o que a IA gastou desde o item anterior.
    /// Roda dentro da transação da conclusão do item.
    pub(super) fn sessao_somar(
        &self,
        conn: &rusqlite::Connection,
        agora: i64,
        mut d: ContadoresSessao,
    ) -> Result<(), ErroAgente> {
        if !self.biblio.sessao_ativa {
            return Ok(());
        }
        let (chamadas, tokens, ms) = self.biblio.ia_contador.tomar();
        d.chamadas_ia += i64::try_from(chamadas).unwrap_or(i64::MAX);
        d.tokens_ia += i64::try_from(tokens).unwrap_or(i64::MAX);
        d.ia_ms += i64::try_from(ms).unwrap_or(i64::MAX);
        store::somar_sessao(conn, agora, &d)?;
        Ok(())
    }

    /// Fim do `processar`: fecha a sessão (fila vazia ou cancelamento explícito) ou deixa a
    /// pausa que explica por que ela parou.
    pub(super) fn sessao_encerrar(&mut self, fim: FimDoProcessamento) {
        if !self.biblio.sessao_ativa {
            return;
        }
        self.biblio.sessao_ativa = false;
        let conn = self.conexao();
        let agora = self.agora_biblio();
        let encerrando = self.controle.encerrando();
        let cancelou = self.controle.cancelado() && !encerrando;
        if fim == FimDoProcessamento::Interrompido && cancelou {
            let _ = store::fechar_sessao(conn, agora, DesfechoSessao::Cancelada);
            return;
        }
        if encerrando {
            let _ = store::abrir_pausa_sessao(
                conn,
                agora,
                MotivoPausaSessao::ReinicioAgente,
                Some("troca de binário ou reinício do agente"),
            );
            return;
        }
        if fim == FimDoProcessamento::Normal {
            let Ok(fila) = store::fila_atual(conn) else {
                return;
            };
            if store::fila_de_trabalho(&fila) == 0 {
                let _ = store::fechar_sessao(conn, agora, DesfechoSessao::FilaVazia);
                return;
            }
            if fila.aguardando_ia > 0 && fila.pendentes == 0 && self.chaves.pausada(Chave::Ia) {
                let (motivo, detalhe) = self.motivo_da_chave(Chave::Ia);
                let texto = format!(
                    "{} item(ns) aguardam a IA{}",
                    fila.aguardando_ia,
                    detalhe.map(|d| format!(": {d}")).unwrap_or_default()
                );
                let _ = store::abrir_pausa_sessao(conn, agora, motivo, Some(&texto));
                return;
            }
        }
        let _ = store::abrir_pausa_sessao(conn, agora, MotivoPausaSessao::Interrompida, None);
    }

    /// Partida do agente: uma sessão aberta sem `processar` rodando fica em pausa por
    /// "reinício do agente" até o processamento voltar.
    pub fn sessao_marcar_reinicio(&self) {
        let _ = store::abrir_pausa_sessao(
            self.conexao(),
            self.agora_biblio(),
            MotivoPausaSessao::ReinicioAgente,
            None,
        );
    }
}
