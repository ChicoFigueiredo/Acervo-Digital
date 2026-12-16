//! Senha do modo servidor do Calibre (B-24): guardada cifrada pelo Cofre do sistema (a mesma
//! guarda das Senhas de Contêiner, ADR 0006), nunca em variável de ambiente nem em claro no
//! Catálogo. Entra por `BibliotecaConfigDefinir` (`homologacao.senha`) e nunca sai: nenhuma
//! resposta, nenhum erro e nenhum log a carrega (o MCP só fornece, jamais recebe).

use dag_scanner::Cofre;
use rusqlite::Connection;

use super::hex;
use crate::agente::Agente;
use crate::erro::ErroAgente;

/// Chave em `configuracoes` do blob cifrado (hexadecimal).
pub(super) const CHAVE_SENHA: &str = "biblioteca.homologacao.senha";
/// Chave do projeto `acervo-dag` no IA Hub (ADR 0018), cifrada do mesmo jeito.
pub(super) const CHAVE_HUB: &str = "biblioteca.ia.hub.chave";

fn de_hex(s: &str) -> Option<Vec<u8>> {
    if s.is_empty() || !s.len().is_multiple_of(2) || !s.is_ascii() {
        return None;
    }
    (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok())
        .collect()
}

/// Há senha do servidor guardada? (só olha o Catálogo; não toca o chaveiro).
pub(crate) fn tem_senha_servidor(conn: &Connection) -> bool {
    tem_segredo(conn, CHAVE_SENHA)
}

/// Há chave do IA Hub guardada?
pub(crate) fn tem_chave_hub(conn: &Connection) -> bool {
    tem_segredo(conn, CHAVE_HUB)
}

fn tem_segredo(conn: &Connection, chave: &str) -> bool {
    dag_store::configuracao::ler(conn, chave)
        .ok()
        .flatten()
        .is_some_and(|v| de_hex(&v).is_some())
}

/// Cifra e guarda a chave do IA Hub; vazia apaga. O texto nunca entra em mensagem de erro.
pub(crate) fn guardar_chave_hub(
    conn: &Connection,
    cofre: &dyn Cofre,
    chave: &str,
) -> Result<(), ErroAgente> {
    guardar_segredo(conn, cofre, CHAVE_HUB, chave, "a chave do IA Hub")
}

/// A chave do IA Hub em claro, só para o cliente HTTP; `None` se não houver ou o Cofre não decifra.
pub(crate) fn chave_hub(conn: &Connection, cofre: &dyn Cofre) -> Option<String> {
    let v = dag_store::configuracao::ler(conn, CHAVE_HUB)
        .ok()
        .flatten()?;
    cofre.decifrar(&de_hex(&v)?)
}

/// Cifra e guarda a senha em `conn`; vazia apaga. O texto da senha nunca entra em mensagem de
/// erro.
pub(crate) fn guardar_senha_servidor(
    conn: &Connection,
    cofre: &dyn Cofre,
    senha: &str,
) -> Result<(), ErroAgente> {
    guardar_segredo(conn, cofre, CHAVE_SENHA, senha, "a senha do servidor")
}

fn guardar_segredo(
    conn: &Connection,
    cofre: &dyn Cofre,
    chave: &str,
    segredo: &str,
    o_que: &str,
) -> Result<(), ErroAgente> {
    if segredo.is_empty() {
        dag_store::configuracao::gravar(conn, chave, "")?;
        return Ok(());
    }
    let blob = cofre.cifrar(segredo).ok_or_else(|| {
        ErroAgente::biblio(
            "cofre_indisponivel",
            format!(
                "o Cofre de Senhas está indisponível (chaveiro do sistema trancado ou ausente): \
                 {o_que} não foi guardada"
            ),
        )
    })?;
    dag_store::configuracao::gravar(conn, chave, &hex(&blob))?;
    Ok(())
}

impl Agente {
    /// A senha em claro, só para entregar ao `calibredb` (processo filho); `None` se não houver
    /// ou o Cofre não decifra.
    pub(super) fn senha_servidor(&self) -> Option<String> {
        let v = dag_store::configuracao::ler(self.conexao(), CHAVE_SENHA)
            .ok()
            .flatten()?;
        self.cofre.decifrar(&de_hex(&v)?)
    }
}

#[cfg(test)]
mod testes {
    use super::*;

    #[test]
    fn hex_ida_e_volta() {
        let b = vec![0u8, 1, 0xab, 0xff];
        assert_eq!(de_hex(&hex(&b)), Some(b));
        assert!(de_hex("").is_none());
        assert!(de_hex("abc").is_none());
        assert!(de_hex("zz").is_none());
    }
}
