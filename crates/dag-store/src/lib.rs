//! Catálogo SQLite do DAG: abertura, migrações versionadas, cópia segura e verificação de
//! integridade. A mecânica de SQLite vem de `bancada-armazem`; este crate só define o esquema
//! (veja `ESQUEMA.md`) e o tipo [`Catalogo`].
//!
//! O worker é o único escritor; a GUI e a CLI leem pela conexão de leitura (WAL).

pub mod acervo;
pub mod acesso;
pub mod biblioteca;
pub mod confianca;
pub mod configuracao;
pub mod consulta_gui;
pub mod conteineres;
pub mod duplicados;
pub mod erros;
pub mod espera;
pub mod guardados;
pub mod guardados_arquivo;
pub mod guardados_falantes;
pub mod hashes;
pub mod inventario;
pub mod lixeira;
pub mod reconciliacao;

use std::path::Path;
use std::time::Duration;

pub use bancada_armazem::{Armazem, Erro, Resultado};
use bancada_armazem::{Escada, Migracao, Pragmas, RelatorioMigracao};

/// Degraus do esquema. Migração já publicada nunca é editada: só se acrescenta uma nova.
pub const MIGRACOES: &[Migracao] = &[
    Migracao::sql(
        "esquema inicial do Catálogo (Fase A rev. 2)",
        include_str!("../migrations/0001_inicial.sql"),
    ),
    Migracao::sql(
        "inventário do Full Scan: tipo de entrada, totais por volume, índices",
        include_str!("../migrations/0002_inventario.sql"),
    ),
    Migracao::sql(
        "Fast Scan, monitor de eventos e volumes offline: first_run_id, eventos e saúde",
        include_str!("../migrations/0003_reconciliacao.sql"),
    ),
    Migracao::sql(
        "retomada automática de execuções interrompidas e Ponto de Confiança por Raiz",
        include_str!("../migrations/0004_retomada_e_confianca.sql"),
    ),
    Migracao::sql(
        "configurações do usuário (chave/valor), p. ex. paralelismo do Hash Completo",
        include_str!("../migrations/0005_configuracoes.sql"),
    ),
    Migracao::sql(
        "fila de hash com volume_id denormalizado e índice por volume",
        include_str!("../migrations/0006_fila_hash_volume.sql"),
    ),
    Migracao::sql(
        "contador mantido de arquivos com hash (evita COUNT(*) em dezenas de milhões de linhas)",
        include_str!("../migrations/0007_contador_hashes.sql"),
    ),
    Migracao::sql(
        "Lixeira em dois níveis: estado Na Lixeira por arquivo e histórico de Descartados",
        include_str!("../migrations/0008_lixeira.sql"),
    ),
    Migracao::sql(
        "contêineres: Membros, fila da etapa, senhas cifradas, Cofre e Fila de Serviço (ADR 0006)",
        include_str!("../migrations/0009_conteineres.sql"),
    ),
    Migracao::codigo(
        "erros esperados e aceitos: classe em scan_errors, regras do usuário e status concluida_com_avisos",
        migrar_erros_esperados,
    ),
    Migracao::sql(
        "Curadoria Bibliográfica (Fase B): bibliotecas Calibre, espelho homologado, obras/edições, jobs, sugestões, duplicidade, alertas, A Classificar",
        include_str!("../migrations/0011_biblioteca.sql"),
    ),
    Migracao::codigo(
        "Curadoria Bibliográfica: título principal normalizado do espelho (pré-filtro de identidade)",
        migrar_titulo_principal,
    ),
    Migracao::sql(
        "Curadoria Bibliográfica: impressão digital textual (MinHash/LSH) por item, evidência de mesma Edição",
        include_str!("../migrations/0013_impressao_textual.sql"),
    ),
    Migracao::codigo(
        "Chave IA: estado aguardando_ia dos jobs bibliográficos (lidos que esperam a IA)",
        migrar_aguardando_ia,
    ),
    Migracao::sql(
        "Grupos de Duplicados incrementais: chaves sujas mantidas por gatilhos",
        include_str!("../migrations/0015_grupos_sujos.sql"),
    ),
    Migracao::sql(
        "Sessão de Curadoria: sessões, pausas e uma linha por hora de ritmo",
        include_str!("../migrations/0016_sessao_curadoria.sql"),
    ),
    Migracao::sql(
        "Guardados (ADR 0010): fila, Tags, Tags Sugeridas, Transcrição, busca FTS5, cookies cifrados e alertas",
        include_str!("../migrations/0017_guardados.sql"),
    ),
    Migracao::sql(
        "Guardados do Chico Hub (ADR 0012): origem do texto, instante do envio e envios já gravados",
        include_str!("../migrations/0018_guardados_envios.sql"),
    ),
    Migracao::sql(
        "Acesso Direto (ADR 0014): Aparelhos Pareados, Raízes Privadas e índice da Busca do Acervo",
        include_str!("../migrations/0019_acesso.sql"),
    ),
    Migracao::sql(
        "Guardado de arquivo e metadados completos da plataforma (ADR 0017): Autores, hashtags, legendas, contagens, texto de PDF",
        include_str!("../migrations/0020_guardados_arquivo_e_metadados.sql"),
    ),
    Migracao::sql(
        "Falantes (diarização, nomes e embeddings) e Captura da Página dos Guardados (ADR 0015)",
        include_str!("../migrations/0021_falantes_e_captura.sql"),
    ),
    Migracao::sql(
        "Repara a colisão das duas 0019: índice em scan_queue(directory_id) e objetos do Acesso Direto, sem efeito onde já existem",
        include_str!("../migrations/0022_reparo_colisao_0019.sql"),
    ),
    Migracao::sql(
        "Índices nas colunas filhas das FKs para files(id) sem índice: DELETE em files deixa de varrer milhões de linhas",
        include_str!("../migrations/0023_indices_fk_files.sql"),
    ),
];

/// Migração 0014: amplia o `CHECK` de `jobs_bibliograficos.estado` com `aguardando_ia` (mesmo
/// procedimento da 0010: só se acrescenta um valor à lista `IN`, o formato em disco não muda) e
/// recria o índice de job ativo.
fn migrar_aguardando_ia(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    let versao: i64 = tx.query_row("PRAGMA schema_version", [], |l| l.get(0))?;
    tx.execute_batch("PRAGMA writable_schema = ON;")?;
    tx.execute(
        "UPDATE sqlite_master
         SET sql = replace(sql, '''falhou'',''excecao''', '''falhou'',''excecao'',''aguardando_ia''')
         WHERE type = 'table' AND name = 'jobs_bibliograficos' AND sql NOT LIKE '%aguardando_ia%'",
        [],
    )?;
    tx.execute_batch(&format!(
        "PRAGMA schema_version = {}; PRAGMA writable_schema = OFF;",
        versao + 1
    ))?;
    tx.execute_batch(include_str!("../migrations/0014_aguardando_ia.sql"))?;
    Ok(())
}

/// Migração 0012: coluna aditiva `titulo_principal` e preenchimento do que já está no espelho.
fn migrar_titulo_principal(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(include_str!(
        "../migrations/0012_biblioteca_titulo_principal.sql"
    ))?;
    let linhas = {
        let mut st = tx.prepare("SELECT id, titulo FROM livros_homologados")?;
        st.query_map([], |l| Ok((l.get::<_, i64>(0)?, l.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    let mut up = tx.prepare("UPDATE livros_homologados SET titulo_principal = ?2 WHERE id = ?1")?;
    for (id, titulo) in linhas {
        up.execute(rusqlite::params![id, biblioteca::titulo_principal(&titulo)])?;
    }
    Ok(())
}

/// Migração 0010: SQL aditivo mais a ampliação do `CHECK` de `scan_runs.status`.
///
/// O SQLite não altera `CHECK` por `ALTER`, e recriar `scan_runs` apagaria (por `ON DELETE`) o que
/// aponta para ela. Como só se acrescenta um valor à lista `IN`, o formato em disco não muda e
/// o procedimento documentado do SQLite (`writable_schema`) é seguro.
fn migrar_erros_esperados(tx: &rusqlite::Transaction<'_>) -> rusqlite::Result<()> {
    tx.execute_batch(include_str!("../migrations/0010_erros_esperados.sql"))?;
    let versao: i64 = tx.query_row("PRAGMA schema_version", [], |l| l.get(0))?;
    tx.execute_batch("PRAGMA writable_schema = ON;")?;
    tx.execute(
        "UPDATE sqlite_master
         SET sql = replace(sql, 'concluida_com_erros', 'concluida_com_erros'',''concluida_com_avisos')
         WHERE type = 'table' AND name = 'scan_runs' AND sql NOT LIKE '%concluida_com_avisos%'",
        [],
    )?;
    tx.execute_batch(&format!(
        "PRAGMA schema_version = {}; PRAGMA writable_schema = OFF;",
        versao + 1
    ))?;
    Ok(())
}

/// Versão do esquema desta build (`PRAGMA user_version` esperado).
#[must_use]
pub const fn versao_do_esquema() -> u32 {
    MIGRACOES.len() as u32
}

/// Teto do arquivo `-wal` depois de um checkpoint completo (`journal_size_limit`).
pub const LIMITE_WAL_BYTES: i64 = 256 * 1024 * 1024;

fn pragmas() -> Pragmas {
    Pragmas {
        // 5 min: com duas faixas gravando, a Leitura de Livros espera em vez de falhar enquanto a
        // Varredura reconstrói os Grupos de Duplicados (uma transação longa; ADR 0009, inc. 4).
        espera_ocupado: Duration::from_secs(300),
        ..Pragmas::default()
    }
}

/// O Catálogo aberto e migrado até a última versão.
#[derive(Debug)]
pub struct Catalogo {
    armazem: Armazem,
}

impl Catalogo {
    /// Abre (criando, se preciso) o Catálogo em `caminho` e aplica as migrações pendentes.
    ///
    /// # Errors
    /// Falha do SQLite, ou [`Erro::BancoMaisNovo`] se o arquivo vem de uma versão futura.
    pub fn abrir(caminho: impl AsRef<Path>) -> Resultado<Self> {
        Self::migrado(Armazem::abrir(caminho, &pragmas())?)
    }

    /// Catálogo em memória (testes).
    ///
    /// # Errors
    /// Falha do SQLite.
    pub fn em_memoria() -> Resultado<Self> {
        Self::migrado(Armazem::em_memoria(&pragmas())?)
    }

    fn migrado(mut armazem: Armazem) -> Resultado<Self> {
        let _: RelatorioMigracao = armazem.migrar(&Escada::nova(MIGRACOES))?;
        // Sem teto, o WAL nunca encolhe depois de um checkpoint: em 27/11/2026 ele chegou a
        // 3 GB no cerebro durante a curadoria, e o agente morreu com SIGBUS ao estender o
        // índice do WAL. Com o teto, cada checkpoint completo devolve o arquivo a este tamanho.
        armazem.conexao().query_row(
            &format!("PRAGMA journal_size_limit = {LIMITE_WAL_BYTES}"),
            [],
            |_| Ok(()),
        )?;
        Ok(Self { armazem })
    }

    /// `PRAGMA user_version` do banco.
    ///
    /// # Errors
    /// Falha do SQLite.
    pub fn versao(&self) -> Resultado<u32> {
        self.armazem.versao()
    }

    /// Copia o Catálogo para `destino` pela API de backup do SQLite (consistente em WAL).
    /// Nunca sobrescreve.
    ///
    /// # Errors
    /// [`Erro::DestinoJaExiste`], SQLite ou E/S.
    pub fn copiar_para(&self, destino: impl AsRef<Path>) -> Resultado<()> {
        self.armazem.copiar_para(destino)
    }

    /// `PRAGMA integrity_check`.
    ///
    /// # Errors
    /// [`Erro::IntegridadeComFalhas`] ou falha do SQLite.
    pub fn verificar_integridade(&self) -> Resultado<()> {
        self.armazem.verificar_integridade()
    }

    /// O armazém subjacente (conexões, transações curtas).
    #[must_use]
    pub fn armazem(&self) -> &Armazem {
        &self.armazem
    }

    /// O armazém subjacente, mutável (para `transacao_imediata`).
    pub fn armazem_mut(&mut self) -> &mut Armazem {
        &mut self.armazem
    }
}
