//! Cópias catalogadas de um arquivo (aba "Cópias" da Revisão): todo arquivo com o mesmo
//! (tamanho, hash) em qualquer Volume, mais os Membros de Contêineres com o mesmo (tamanho,
//! hash). Só leitura: roda na conexão `query_only` da GUI, nunca na fila do agente.

use rusqlite::{Connection, params};

use crate::Resultado;

/// Teto de cópias de cada tipo devolvidas (a aba é um painel, não um relatório).
const LIMITE: i64 = 500;

/// Estado de uma cópia no Catálogo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EstadoDaCopia {
    Ativo,
    Ausente,
    NaLixeira,
    Removido,
    Indisponivel,
}

impl EstadoDaCopia {
    fn de(estado: &str, na_lixeira: bool) -> Self {
        if na_lixeira {
            return Self::NaLixeira;
        }
        match estado {
            "ativo" => Self::Ativo,
            "ausente" => Self::Ausente,
            "removido" => Self::Removido,
            _ => Self::Indisponivel,
        }
    }

    /// Texto para a tela.
    #[must_use]
    pub const fn rotulo(self) -> &'static str {
        match self {
            Self::Ativo => "ativo",
            Self::Ausente => "ausente",
            Self::NaLixeira => "na lixeira",
            Self::Removido => "removido",
            Self::Indisponivel => "indisponível",
        }
    }
}

/// Em qual Biblioteca Calibre a cópia está.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocalNaBiblioteca {
    Homologada,
    AClassificar,
}

impl LocalNaBiblioteca {
    fn de(papel: &str) -> Option<Self> {
        match papel {
            "homologada" => Some(Self::Homologada),
            "a_classificar" => Some(Self::AClassificar),
            _ => None,
        }
    }

    #[must_use]
    pub const fn rotulo(self) -> &'static str {
        match self {
            Self::Homologada => "Homologada",
            Self::AClassificar => "A Classificar",
        }
    }
}

/// Papel da cópia no Grupo de Duplicados.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PapelNoGrupo {
    Principal,
    Copia,
}

impl PapelNoGrupo {
    #[must_use]
    pub const fn rotulo(self) -> &'static str {
        match self {
            Self::Principal => "principal",
            Self::Copia => "cópia",
        }
    }
}

/// Uma cópia catalogada.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopiaCatalogada {
    /// Arquivo no Catálogo (para um Membro, o Contêiner que o guarda).
    pub file_id: i64,
    /// Caminho do arquivo (para um Membro, o caminho dentro do Contêiner).
    pub caminho: String,
    /// Caminho do Contêiner, quando a cópia é um Membro.
    pub conteiner: Option<String>,
    pub volume_id: i64,
    pub volume_rotulo: Option<String>,
    pub estado: EstadoDaCopia,
    pub biblioteca: Option<LocalNaBiblioteca>,
    pub grupo: Option<i64>,
    pub papel_no_grupo: Option<PapelNoGrupo>,
    /// É o arquivo (ou Membro) que está em revisão.
    pub e_este: bool,
}

const SQL_ARQUIVOS: &str = "
    SELECT f.id, f.volume_id, v.rotulo, f.path_display, f.state, f.na_lixeira,
           gm.grupo_id, g.copia_principal_file_id,
           COALESCE(
             (SELECT b.papel FROM formatos_homologados fh
                JOIN bibliotecas_calibre b ON b.id = fh.biblioteca_id
               WHERE fh.file_id = f.id AND b.estado <> 'arquivada' LIMIT 1),
             (SELECT b.papel FROM bibliotecas_calibre b
               WHERE b.estado <> 'arquivada'
                 AND substr(f.path_display, 1, length(b.caminho) + 1) = b.caminho || '/'
               ORDER BY length(b.caminho) DESC LIMIT 1)
           )
      FROM hashes h
      JOIN files f ON f.id = h.file_id
      JOIN volumes v ON v.id = f.volume_id
      LEFT JOIN grupo_membros gm ON gm.file_id = f.id
      LEFT JOIN grupos_duplicados g ON g.id = gm.grupo_id
     WHERE h.hash = ?1 AND h.size_bytes = ?2
     ORDER BY v.rotulo IS NULL, v.rotulo, f.volume_id, f.path_display, f.id
     LIMIT ?3";

const SQL_MEMBROS: &str = "
    SELECT c.id, c.volume_id, v.rotulo, c.path_display, c.state, c.na_lixeira,
           m.caminho_display, gmc.grupo_id
      FROM membros m
      JOIN files c ON c.id = m.conteiner_file_id
      JOIN volumes v ON v.id = c.volume_id
      LEFT JOIN grupo_membros_conteiner gmc ON gmc.membro_id = m.id
     WHERE m.hash = ?1 AND m.tamanho = ?2 AND m.tipo = 'arquivo'
     ORDER BY v.rotulo IS NULL, v.rotulo, c.volume_id, c.path_display, m.caminho_display, m.id
     LIMIT ?3";

/// (hash, tamanho) do arquivo em revisão, ou do Membro `membro` do Contêiner `file_id`.
fn chave(
    conn: &Connection,
    file_id: i64,
    membro: Option<&str>,
) -> Resultado<Option<(Vec<u8>, i64)>> {
    let r = match membro {
        None => conn.query_row(
            "SELECT hash, size_bytes FROM hashes WHERE file_id = ?1",
            [file_id],
            |l| Ok((l.get::<_, Vec<u8>>(0)?, l.get::<_, i64>(1)?)),
        ),
        Some(m) => conn.query_row(
            "SELECT hash, tamanho FROM membros
              WHERE conteiner_file_id = ?1 AND caminho_display = ?2
                AND hash IS NOT NULL AND tamanho IS NOT NULL
              ORDER BY ordem LIMIT 1",
            params![file_id, m],
            |l| Ok((l.get::<_, Vec<u8>>(0)?, l.get::<_, i64>(1)?)),
        ),
    };
    match r {
        Ok(v) => Ok(Some(v)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Todas as cópias catalogadas do arquivo `file_id` (ou do Membro `membro` desse Contêiner):
/// os arquivos de mesmo (tamanho, hash) em todos os Volumes, ordenados por Volume e caminho, e
/// depois os Membros de Contêineres com o mesmo conteúdo. Arquivo sem hash devolve só ele mesmo.
///
/// # Errors
/// Falha do SQLite.
pub fn copias_do_arquivo(
    conn: &Connection,
    file_id: i64,
    membro: Option<&str>,
) -> Resultado<Vec<CopiaCatalogada>> {
    let Some((hash, tamanho)) = chave(conn, file_id, membro)? else {
        return arquivo_sem_hash(conn, file_id);
    };
    let mut saida = Vec::new();
    let mut st = conn.prepare_cached(SQL_ARQUIVOS)?;
    let linhas = st.query_map(params![hash, tamanho, LIMITE], |l| {
        let id: i64 = l.get(0)?;
        let principal: Option<i64> = l.get(7)?;
        let grupo: Option<i64> = l.get(6)?;
        let papel: Option<String> = l.get(8)?;
        Ok(CopiaCatalogada {
            file_id: id,
            caminho: l.get(3)?,
            conteiner: None,
            volume_id: l.get(1)?,
            volume_rotulo: l.get(2)?,
            estado: EstadoDaCopia::de(&l.get::<_, String>(4)?, l.get::<_, i64>(5)? != 0),
            biblioteca: papel.as_deref().and_then(LocalNaBiblioteca::de),
            grupo,
            papel_no_grupo: grupo.map(|_| {
                if principal == Some(id) {
                    PapelNoGrupo::Principal
                } else {
                    PapelNoGrupo::Copia
                }
            }),
            e_este: membro.is_none() && id == file_id,
        })
    })?;
    for c in linhas {
        saida.push(c?);
    }
    let mut st = conn.prepare_cached(SQL_MEMBROS)?;
    let linhas = st.query_map(params![hash, tamanho, LIMITE], |l| {
        let id: i64 = l.get(0)?;
        let interno: String = l.get(6)?;
        let conteiner: String = l.get(3)?;
        let grupo: Option<i64> = l.get(7)?;
        Ok(CopiaCatalogada {
            file_id: id,
            e_este: membro == Some(interno.as_str()) && id == file_id,
            caminho: interno,
            conteiner: Some(conteiner),
            volume_id: l.get(1)?,
            volume_rotulo: l.get(2)?,
            estado: EstadoDaCopia::de(&l.get::<_, String>(4)?, l.get::<_, i64>(5)? != 0),
            biblioteca: None,
            grupo,
            papel_no_grupo: grupo.map(|_| PapelNoGrupo::Copia),
        })
    })?;
    for c in linhas {
        saida.push(c?);
    }
    Ok(saida)
}

/// Arquivo ainda sem hash: só ele mesmo (as outras cópias dependem do hash).
fn arquivo_sem_hash(conn: &Connection, file_id: i64) -> Resultado<Vec<CopiaCatalogada>> {
    let r = conn.query_row(
        "SELECT f.volume_id, v.rotulo, f.path_display, f.state, f.na_lixeira
           FROM files f JOIN volumes v ON v.id = f.volume_id WHERE f.id = ?1",
        [file_id],
        |l| {
            Ok(CopiaCatalogada {
                file_id,
                caminho: l.get(2)?,
                conteiner: None,
                volume_id: l.get(0)?,
                volume_rotulo: l.get(1)?,
                estado: EstadoDaCopia::de(&l.get::<_, String>(3)?, l.get::<_, i64>(4)? != 0),
                biblioteca: None,
                grupo: None,
                papel_no_grupo: None,
                e_este: true,
            })
        },
    );
    match r {
        Ok(c) => Ok(vec![c]),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}
