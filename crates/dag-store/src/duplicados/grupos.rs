//! Grupos de Duplicados: reconstrução incremental, Cópia Principal, listagem e detalhe.

use dag_core::regras::{Copia, escolher_copia_principal};
use dag_core::{
    ArquivoId, Autor, ClasseRecuperavel, CopiaGrupo, DetalheGrupo, DispositivoId, GrupoDuplicados,
    GrupoId, MarcacaoDaCopia, ModoPrincipal, OrdemDuplicados, ResumoDuplicados, VolumeId,
};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OptionalExtension, params};

use super::agregado;
use super::cobertura::cobertura_do_grupo;
use super::espaco::dividir;
use super::marcacoes::converter_marcas_de_grupo;
use super::resolver::{representante, resolver_arquivo, resolver_volume};
use super::{
    ErroDuplicados, GrupoCarregado, HASH_VALIDO, Resultado, carregar_grupo, percorrer_grupos,
    representante_sql, u,
};
use crate::Catalogo;
use crate::espera::com_retentativa_ate;

/// O que reconstruir.
#[derive(Debug, Clone, Copy)]
pub enum Escopo<'a> {
    /// Todos os Grupos (só as diferenças são gravadas).
    Tudo,
    /// Só os grupos destes `(tamanho, hash)`. Quem chama passa as chaves antigas **e** novas
    /// dos arquivos que mudaram: um arquivo que saiu de `K1` e entrou em `K2` exige as duas.
    Hashes(&'a [(u64, [u8; 32])]),
}

/// O que a reconstrução mudou.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ResumoReconstrucao {
    pub grupos_criados: u64,
    pub grupos_removidos: u64,
    pub membros_adicionados: u64,
    pub membros_removidos: u64,
    pub principais_alteradas: u64,
    /// Marcações de grupo que viraram Marcação de arquivo porque a cópia saiu do grupo.
    pub marcacoes_convertidas: u64,
    /// Transações curtas em que o trabalho foi dividido (ver [`reconstruir_grupos`]).
    pub lotes: u64,
}

/// Pausa entre dois lotes de [`reconstruir_grupos`]. O SQLite não diz, de forma barata, se outra
/// conexão espera o lock (o *busy handler* é dela), então a pausa é só um respiro curto: quem
/// espera recua no máximo 100 ms e pega o lock em algum desses respiros.
const PAUSA_MINIMA: Duration = Duration::from_millis(2);
const PAUSA_MAXIMA: Duration = Duration::from_millis(5);
/// Duração-alvo de um lote (o escritor fica preso por isso, no máximo, a cada vez).
const ALVO_LOTE: Duration = Duration::from_millis(500);
/// Intervalo entre duas linhas de progresso no log.
const INTERVALO_LOG: Duration = Duration::from_secs(30);
/// Nenhum lote espera mais que isto por um lock que não solta (a reconstrução falha e a próxima
/// Abertura a refaz; é idempotente).
const LIMITE_ESPERA_LOTE: Duration = Duration::from_secs(30 * 60);
/// Piso absoluto do limite de chaves sujas: abaixo dele a reconstrução é sempre por chave. A
/// reconstrução por chave é feita em lotes curtos pelos índices únicos (centenas de milhares de
/// chaves custam bem menos que a completa, que lê o Catálogo inteiro em acesso aleatório).
pub const PISO_CHAVES_SUJAS: i64 = 2_000_000;
/// Fração (em %) do número de grupos acima da qual a reconstrução é completa, se maior que o piso.
pub const FRACAO_CHAVES_SUJAS_PERCENT: i64 = 40;

/// Limite de chaves sujas acima do qual a reconstrução é completa: o maior entre
/// [`PISO_CHAVES_SUJAS`] e [`FRACAO_CHAVES_SUJAS_PERCENT`] % dos `grupos` existentes (contagem
/// simples de `grupos_duplicados`, feita uma vez por reconstrução).
#[must_use]
pub fn limite_chaves_sujas(grupos: i64) -> i64 {
    PISO_CHAVES_SUJAS.max(grupos.saturating_mul(FRACAO_CHAVES_SUJAS_PERCENT) / 100)
}

/// Aviso periódico (a cada [`INTERVALO_LOG`]) enquanto a fase de preparação roda: ela é feita de
/// poucas instruções SQL longas, sem lotes, e ficaria minutos sem dar sinal. Uma thread só
/// imprime; some quando o valor é descartado.
struct Preparacao {
    envio: Option<std::sync::mpsc::Sender<&'static str>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Preparacao {
    fn iniciar(fase: &'static str) -> Self {
        let (envio, recebe) = std::sync::mpsc::channel::<&'static str>();
        let inicio = Instant::now();
        let thread = std::thread::spawn(move || {
            let mut fase = fase;
            loop {
                match recebe.recv_timeout(INTERVALO_LOG) {
                    Ok(nova) => fase = nova,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => eprintln!(
                        "grupos: preparando ({fase}), {:.0} s",
                        inicio.elapsed().as_secs_f64()
                    ),
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                }
            }
        });
        Self {
            envio: Some(envio),
            thread: Some(thread),
        }
    }

    fn fase(&self, fase: &'static str) {
        if let Some(e) = &self.envio {
            let _ = e.send(fase);
        }
    }
}

impl Drop for Preparacao {
    fn drop(&mut self) {
        self.envio = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Tamanho do próximo lote, ajustado pelo tempo do anterior: a transação mira [`ALVO_LOTE`] e
/// nunca fica muito acima disso, em Catálogos pequenos ou de dezenas de milhões de linhas.
struct Lote {
    tamanho: i64,
    numero: u64,
    linhas: u64,
    inicio: Instant,
    ultimo_log: Instant,
}

impl Lote {
    fn novo() -> Self {
        let agora = Instant::now();
        Self {
            tamanho: 1_000,
            numero: 0,
            linhas: 0,
            inicio: agora,
            ultimo_log: agora,
        }
    }

    /// Registra o tempo do lote que acabou (com `linhas` tratadas), ajusta o tamanho, avisa o
    /// progresso a cada [`INTERVALO_LOG`] e dá a pausa (omitida no último).
    fn depois(&mut self, gasto: Duration, ultimo: bool, linhas: u64) {
        self.numero += 1;
        self.linhas += linhas;
        if self.ultimo_log.elapsed() >= INTERVALO_LOG {
            self.ultimo_log = Instant::now();
            eprintln!(
                "grupos: lote {}, {} linhas, {:.0} s",
                self.numero,
                self.linhas,
                self.inicio.elapsed().as_secs_f64()
            );
        }
        if gasto < ALVO_LOTE / 3 {
            self.tamanho = (self.tamanho * 2).min(100_000);
        } else if gasto > ALVO_LOTE {
            self.tamanho = (self.tamanho / 2).max(50);
        }
        if !ultimo {
            std::thread::sleep(gasto.clamp(PAUSA_MINIMA, PAUSA_MAXIMA));
        }
    }
}

/// Uma transação curta do rebuild, repetida se outra conexão segurar o lock além da espera.
fn lote_tx<T>(
    cat: &mut Catalogo,
    mut corpo: impl FnMut(&rusqlite::Transaction<'_>) -> Resultado<T>,
) -> Resultado<(T, Duration)> {
    let t0 = Instant::now();
    let v = com_retentativa_ate("reconstruir grupos", LIMITE_ESPERA_LOTE, || {
        cat.armazem_mut().transacao_imediata(&mut corpo)
    })?;
    Ok((v, t0.elapsed()))
}

fn maior_seq(conn: &Connection, tabela: &str) -> Resultado<i64> {
    Ok(conn.query_row(
        &format!("SELECT COALESCE(MAX(seq), 0) FROM {tabela}"),
        [],
        |l| l.get(0),
    )?)
}

/// (Re)constrói os Grupos de Duplicados a partir de `hashes`: chave `(tamanho > 0, hash)`,
/// entre todos os Volumes (inclusive desconectados), um membro por Arquivo Físico. É
/// idempotente e só grava diferenças, então o id do grupo e a escolha manual de Cópia Principal
/// sobrevivem (CA-A21). Em seguida reescolhe a Cópia Principal pela Prioridade de Volume.
///
/// Marcações de grupo cuja cópia deixou de pertencer ao grupo viram Marcações de arquivo
/// (evento `alterada` no histórico), para não serem apagadas junto com o grupo.
///
/// # Lotes (ADR 0009, incremento 4)
///
/// Com milhões de hashes isto não pode ser uma transação só: o escritor ficaria preso por
/// minutos e a outra faixa (Leitura de Livros) esperaria ou falharia. O trabalho é dividido:
///
/// 1. **Sem lock de escrita**: o alvo (`_alvo`), as cópias que saem (`_saindo`), os grupos que
///    somem (`_somem`) e as chaves de grupo (`_chaves`) são calculados em tabelas temporárias
///    (só o banco temporário da conexão é gravado).
/// 2. **Lotes `BEGIN IMMEDIATE` de cerca de 300 ms**, com pausa entre eles: tirar cópias que
///    saem (convertendo antes as Marcações de grupo delas), apagar grupos que somem, criar
///    grupos com seus membros e a Cópia Principal (um grupo nunca aparece vazio), refazer os
///    Membros de Contêineres e reescolher a Cópia Principal.
/// 3. **Só no fim** o contador `grupos_em` iguala `hashes_mudancas` (o valor lido **antes** de
///    ler os hashes). Ele é o marcador de "reconstrução em andamento": enquanto não é gravado,
///    `grupos_desatualizados` continua verdadeiro, e uma reconstrução interrompida (falha,
///    queda) é refeita na próxima chance, sem perder nada, porque cada lote deixa um estado
///    válido e a operação é idempotente.
///
/// Escolhi lotes in-place a uma tabela de preparação com troca no fim porque os ids dos grupos,
/// a Cópia Principal manual e as Marcações (FK com `ON DELETE CASCADE`) precisam sobreviver, e
/// uma troca refaria milhões de linhas e quebraria os ids. Entre dois lotes quem lê vê um estado
/// parcial, mas consistente por grupo: todo grupo tem membros, e a Cópia Principal pode estar
/// defasada (ou nula) até o lote seguinte; os leitores já aceitam isso (é o estado de um grupo
/// cuja Cópia Principal foi removida, `ON DELETE SET NULL`).
///
/// # Errors
/// Falha do SQLite.
#[allow(clippy::too_many_lines)]
pub fn reconstruir_grupos(
    cat: &mut Catalogo,
    escopo: Escopo<'_>,
    autor: Autor,
    agora: i64,
) -> Resultado<ResumoReconstrucao> {
    let mut r = ResumoReconstrucao::default();
    // Reconstrução completa: liga o rastreio das chaves sujas e o marcador de "em andamento"
    // (só desfeito no fim) e abre uma nova geração; as chaves anteriores a ela ficam cobertas.
    let geracao_antiga = if matches!(escopo, Escopo::Tudo) {
        let (g, _) = lote_tx(cat, |tx| {
            tx.execute(
                "UPDATE contadores SET valor = 1 WHERE chave IN ('grupos_andamento', 'grupos_rastreio')",
                [],
            )?;
            nova_geracao(tx)
        })?;
        Some(g)
    } else {
        None
    };
    let mudancas_ao_ler: i64 = cat.armazem().conexao().query_row(
        "SELECT valor FROM contadores WHERE chave = 'hashes_mudancas'",
        [],
        |l| l.get(0),
    )?;
    {
        let preparacao = Preparacao::iniciar("início");
        preparar_alvo(cat.armazem().conexao(), escopo, &preparacao)?;
    }
    let mut lote = Lote::novo();

    // 2a. Cópias que saem (ou mudam de chave): Marcações de grupo viram de arquivo e o membro sai.
    let total = maior_seq(cat.armazem().conexao(), "_saindo")?;
    let mut desde = 0;
    while desde < total {
        let ate = desde + lote.tamanho;
        let ((conv, rem), gasto) = lote_tx(cat, |tx| {
            let conv = converter_marcas_de_grupo(
                tx,
                &format!(
                    "m.file_id IN (SELECT file_id FROM _saindo WHERE seq > {desde} AND seq <= {ate})"
                ),
                autor,
                agora,
            )?;
            let rem = tx.execute(
                "DELETE FROM grupo_membros WHERE file_id IN
                     (SELECT file_id FROM _saindo WHERE seq > ?1 AND seq <= ?2)",
                [desde, ate],
            )?;
            Ok((conv, rem as u64))
        })?;
        r.marcacoes_convertidas += conv;
        r.membros_removidos += rem;
        r.lotes += 1;
        lote.depois(gasto, ate >= total, conv + rem);
        desde = ate;
    }

    // 2b. Grupos que somem: Marcações de grupo viram de arquivo e o grupo sai.
    let total = maior_seq(cat.armazem().conexao(), "_somem")?;
    let mut desde = 0;
    while desde < total {
        let ate = desde + lote.tamanho;
        let ((conv, rem), gasto) = lote_tx(cat, |tx| {
            let conv = converter_marcas_de_grupo(
                tx,
                &format!(
                    "m.grupo_id IN (SELECT grupo_id FROM _somem WHERE seq > {desde} AND seq <= {ate})"
                ),
                autor,
                agora,
            )?;
            let rem = tx.execute(
                "DELETE FROM grupos_duplicados
                 WHERE id IN (SELECT grupo_id FROM _somem WHERE seq > ?1 AND seq <= ?2)
                   AND NOT EXISTS (SELECT 1 FROM grupo_membros gm WHERE gm.grupo_id = grupos_duplicados.id)",
                [desde, ate],
            )?;
            Ok((conv, rem as u64))
        })?;
        r.marcacoes_convertidas += conv;
        r.grupos_removidos += rem;
        r.lotes += 1;
        lote.depois(gasto, ate >= total, conv + rem);
        desde = ate;
    }

    // 3. Grupos novos com seus membros (e a Cópia Principal deles), por chave.
    let total = maior_seq(cat.armazem().conexao(), "_chaves")?;
    let mut desde = 0;
    while desde < total {
        let ate = desde + lote.tamanho;
        let ((criados, adicionados, principais), gasto) = lote_tx(cat, |tx| {
            let criados = tx.execute(
                "INSERT INTO grupos_duplicados (logical_bytes, hash, atualizado_em)
                 SELECT c.logical_bytes, c.hash, ?1 FROM _chaves c WHERE c.seq > ?2 AND c.seq <= ?3
                 ON CONFLICT (logical_bytes, hash) DO NOTHING",
                [agora, desde, ate],
            )?;
            let adicionados = tx.execute(
                "INSERT INTO grupo_membros (file_id, grupo_id)
                 SELECT a.file_id, g.id FROM _chaves c
                 JOIN _alvo a ON a.logical_bytes = c.logical_bytes AND a.hash = c.hash
                 JOIN grupos_duplicados g ON g.logical_bytes = c.logical_bytes AND g.hash = c.hash
                 WHERE c.seq > ?1 AND c.seq <= ?2
                 ON CONFLICT (file_id) DO UPDATE SET grupo_id = excluded.grupo_id
                 WHERE grupo_membros.grupo_id <> excluded.grupo_id",
                [desde, ate],
            )?;
            let ids: Vec<i64> = {
                let mut st = tx.prepare(
                    "SELECT g.id FROM _chaves c
                     JOIN grupos_duplicados g ON g.logical_bytes = c.logical_bytes AND g.hash = c.hash
                     WHERE c.seq > ?1 AND c.seq <= ?2",
                )?;
                st.query_map([desde, ate], |l| l.get(0))?
                    .collect::<Result<_, _>>()?
            };
            let principais = recalcular_principais_de(tx, &ids, agora)?;
            Ok((criados as u64, adicionados as u64, principais))
        })?;
        r.grupos_criados += criados;
        r.membros_adicionados += adicionados;
        r.principais_alteradas += principais;
        r.lotes += 1;
        lote.depois(gasto, ate >= total, criados + adicionados);
        desde = ate;
    }

    // 4. Membros de Contêineres (nunca criam grupo sozinhos).
    if let Escopo::Tudo = escopo {
        // Por faixa de id de grupo.
        let mut depois_de = i64::MIN;
        loop {
            let ate: Option<i64> = cat.armazem().conexao().query_row(
                "SELECT MAX(id) FROM (SELECT g.id AS id FROM grupos_duplicados g
                 WHERE g.id > ?1 ORDER BY g.id LIMIT ?2)",
                [depois_de, lote.tamanho],
                |l| l.get(0),
            )?;
            let Some(ate) = ate else { break };
            let (n, gasto) = lote_tx(cat, |tx| {
                membros_de_conteiner(tx, &format!("g.id > {depois_de} AND g.id <= {ate}"))
            })?;
            r.lotes += 1;
            depois_de = ate;
            lote.depois(gasto, false, n);
        }
    } else {
        // Só os grupos do escopo (existentes agora, inclusive os recém-criados).
        let conn = cat.armazem().conexao();
        conn.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS _gids (seq INTEGER PRIMARY KEY, grupo_id INTEGER NOT NULL);
             DELETE FROM _gids;
             INSERT INTO _gids (grupo_id)
                 SELECT g.id FROM _escopo e
                 CROSS JOIN grupos_duplicados g ON g.logical_bytes = e.logical_bytes AND g.hash = e.hash;",
        )?;
        let total = maior_seq(conn, "_gids")?;
        let mut desde = 0;
        while desde < total {
            let ate = desde + lote.tamanho;
            let (n, gasto) = lote_tx(cat, |tx| {
                membros_de_conteiner(
                    tx,
                    &format!(
                        "g.id IN (SELECT grupo_id FROM _gids WHERE seq > {desde} AND seq <= {ate})"
                    ),
                )
            })?;
            r.lotes += 1;
            desde = ate;
            lote.depois(gasto, ate >= total, n);
        }
    }

    // 5. Cópia Principal dos grupos que já existiam (os novos já saíram do passo 3).
    match escopo {
        Escopo::Tudo => {
            let mut depois_de = i64::MIN;
            loop {
                let ((ultimo, mudou), gasto) = lote_tx(cat, |tx| {
                    recalcular_pagina(tx, depois_de, lote.tamanho, agora)
                })?;
                r.principais_alteradas += mudou;
                r.lotes += 1;
                let Some(ultimo) = ultimo else { break };
                depois_de = ultimo;
                lote.depois(gasto, false, lote.tamanho.unsigned_abs());
            }
        }
        Escopo::Hashes(_) => {
            // Os mesmos grupos do passo 4 (`_gids`), em lotes de duração-alvo com pausa.
            let total = maior_seq(cat.armazem().conexao(), "_gids")?;
            let mut desde = 0;
            while desde < total {
                let ate = desde + lote.tamanho;
                let (mudou, gasto) = lote_tx(cat, |tx| {
                    let ids: Vec<i64> = {
                        let mut st =
                            tx.prepare("SELECT grupo_id FROM _gids WHERE seq > ?1 AND seq <= ?2")?;
                        st.query_map([desde, ate], |l| l.get(0))?
                            .collect::<Result<_, _>>()?
                    };
                    recalcular_principais_de(tx, &ids, agora)
                })?;
                r.principais_alteradas += mudou;
                r.lotes += 1;
                lote.depois(gasto, ate >= total, (ate.min(total) - desde).unsigned_abs());
                desde = ate;
            }
        }
    }

    // 6. Os grupos refletem os hashes lidos no início: só agora o marcador de "em andamento"
    // (`grupos_em` diferente de `hashes_mudancas`) é desfeito, e as chaves sujas anteriores à
    // geração aberta no início (todas cobertas por esta reconstrução) são descartadas.
    if let Some(geracao) = geracao_antiga {
        lote_tx(cat, |tx| {
            tx.execute(
                "UPDATE contadores SET valor = ?1 WHERE chave = 'grupos_em'",
                [mudancas_ao_ler],
            )?;
            tx.execute(
                "UPDATE contadores SET valor = 0 WHERE chave = 'grupos_andamento'",
                [],
            )?;
            Ok(())
        })?;
        r.lotes += 1;
        descartar_sujas(cat, geracao)?;
    }
    cat.armazem().conexao().execute_batch(
        "DELETE FROM _alvo; DELETE FROM _escopo; DELETE FROM _saindo; DELETE FROM _somem;
         DELETE FROM _chaves;
         DELETE FROM _cand; DROP TABLE IF EXISTS _gids;",
    )?;
    Ok(r)
}

/// Como [`reconstruir_grupos_pendentes`] decidiu refazer os grupos.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModoReconstrucao {
    /// Nada mudou desde a última reconstrução: nenhum grupo foi tocado.
    Nenhuma,
    /// Só os grupos destas chaves `(tamanho, hash)` (antigas e novas dos arquivos que mudaram).
    Alvo { chaves: u64 },
    /// Todos os grupos (`Escopo::Tudo`).
    Tudo,
}

/// Refaz os Grupos de Duplicados **só do que mudou** desde a última reconstrução.
///
/// As chaves `(tamanho, hash)` afetadas, a antiga e a nova de cada arquivo que mudou, são
/// mantidas por gatilhos em `grupos_sujos` (migração 0015), então a Abertura, a passada de
/// verificação do Fast Scan, o hash de arquivos novos ou alterados e o monitor não precisam
/// repassar as chaves à mão. Com elas, chama [`reconstruir_grupos`] com `Escopo::Hashes`.
///
/// A reconstrução é **completa** (`Escopo::Tudo`) quando `completa` é verdadeiro (ação explícita
/// "Reconstruir"), quando os grupos nunca foram construídos, quando uma reconstrução completa
/// anterior foi interrompida (marcador `grupos_andamento`) ou quando há mais de
/// [`limite_chaves_sujas`] chaves sujas (o maior entre [`PISO_CHAVES_SUJAS`] e
/// [`FRACAO_CHAVES_SUJAS_PERCENT`] % dos grupos). Sem nenhuma chave suja não faz nada.
///
/// # Errors
/// Falha do SQLite.
pub fn reconstruir_grupos_pendentes(
    cat: &mut Catalogo,
    autor: Autor,
    agora: i64,
    completa: bool,
) -> Resultado<(ModoReconstrucao, ResumoReconstrucao)> {
    let contador = |conn: &Connection, chave: &str| -> Resultado<i64> {
        Ok(conn.query_row(
            "SELECT valor FROM contadores WHERE chave = ?1",
            [chave],
            |l| l.get(0),
        )?)
    };
    let tudo = |cat: &mut Catalogo| -> Resultado<(ModoReconstrucao, ResumoReconstrucao)> {
        Ok((
            ModoReconstrucao::Tudo,
            reconstruir_grupos(cat, Escopo::Tudo, autor, agora)?,
        ))
    };
    let conn = cat.armazem().conexao();
    let rastreio = contador(conn, "grupos_rastreio")?;
    let andamento = contador(conn, "grupos_andamento")?;
    let em = contador(conn, "grupos_em")?;
    let mudancas = contador(conn, "hashes_mudancas")?;
    if completa || rastreio != 1 || andamento != 0 || em < 0 {
        let sujas: i64 = conn.query_row("SELECT COUNT(*) FROM grupos_sujos", [], |l| l.get(0))?;
        eprintln!("grupos: modo Tudo, {sujas} chaves sujas");
        return tudo(cat);
    }
    let (geracao, _) = lote_tx(cat, nova_geracao)?;
    let conn = cat.armazem().conexao();
    let grupos: i64 = conn.query_row("SELECT COUNT(*) FROM grupos_duplicados", [], |l| l.get(0))?;
    let limite = limite_chaves_sujas(grupos);
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM (SELECT 1 FROM grupos_sujos WHERE gen <= ?1 LIMIT ?2)",
        [geracao, limite + 1],
        |l| l.get(0),
    )?;
    if n > limite {
        eprintln!(
            "grupos: modo Tudo, mais de {limite} chaves sujas (limite sobre {grupos} grupos)"
        );
        return tudo(cat);
    }
    eprintln!(
        "grupos: modo {}, {n} chaves sujas",
        if n == 0 { "Nenhuma" } else { "Alvo" }
    );
    let chaves: Vec<(u64, [u8; 32])> = {
        let mut st = conn.prepare(
            "SELECT logical_bytes, hash FROM grupos_sujos WHERE gen <= ?1 ORDER BY 1, 2",
        )?;
        st.query_map([geracao], |l| {
            Ok((l.get::<_, i64>(0)?, l.get::<_, Vec<u8>>(1)?))
        })?
        .filter_map(|x| match x {
            Ok((t, h)) => <[u8; 32]>::try_from(h)
                .ok()
                .map(|h| Ok((t.unsigned_abs(), h))),
            Err(e) => Some(Err(e)),
        })
        .collect::<Result<_, _>>()?
    };
    let modo = if chaves.is_empty() {
        ModoReconstrucao::Nenhuma
    } else {
        ModoReconstrucao::Alvo {
            chaves: chaves.len() as u64,
        }
    };
    let resumo = if chaves.is_empty() {
        ResumoReconstrucao::default()
    } else {
        reconstruir_grupos(cat, Escopo::Hashes(&chaves), autor, agora)?
    };
    // Os grupos refletem tudo até `mudancas`; o que mudou depois leva a geração nova.
    lote_tx(cat, |tx| {
        tx.execute(
            "UPDATE contadores SET valor = ?1 WHERE chave = 'grupos_em'",
            [mudancas],
        )?;
        Ok(())
    })?;
    descartar_sujas(cat, geracao)?;
    Ok((modo, resumo))
}

/// Abre uma nova geração de chaves sujas e devolve a anterior: tudo com `gen <=` ela é visto (e
/// coberto) por quem consome; o que sujar depois leva a geração nova e sobrevive.
fn nova_geracao(tx: &rusqlite::Transaction<'_>) -> Resultado<i64> {
    let g: i64 = tx.query_row(
        "SELECT valor FROM contadores WHERE chave = 'sujos_gen'",
        [],
        |l| l.get(0),
    )?;
    tx.execute(
        "UPDATE contadores SET valor = valor + 1 WHERE chave = 'sujos_gen'",
        [],
    )?;
    Ok(g)
}

/// Apaga as chaves sujas de geração `<= geracao`, em transações curtas.
fn descartar_sujas(cat: &mut Catalogo, geracao: i64) -> Resultado<()> {
    loop {
        let (n, _) = lote_tx(cat, |tx| {
            Ok(tx.execute(
                "DELETE FROM grupos_sujos WHERE (logical_bytes, hash) IN (
                     SELECT logical_bytes, hash FROM grupos_sujos WHERE gen <= ?1 LIMIT 20000)",
                [geracao],
            )?)
        })?;
        if n == 0 {
            return Ok(());
        }
    }
}

/// Refaz os Membros de Contêineres dos grupos que `cond` (um predicado sobre `g`) escolhe.
/// Devolve as linhas gravadas.
fn membros_de_conteiner(tx: &rusqlite::Transaction<'_>, cond: &str) -> Resultado<u64> {
    let a = tx.execute(
        &format!(
            "DELETE FROM grupo_membros_conteiner WHERE grupo_id IN (
                 SELECT g.id FROM grupos_duplicados g WHERE {cond})"
        ),
        [],
    )?;
    let b = tx.execute(
        &format!(
            "INSERT OR REPLACE INTO grupo_membros_conteiner (membro_id, grupo_id)
             SELECT m.id, g.id FROM grupos_duplicados g
             JOIN membros m ON m.hash = g.hash AND m.tamanho = g.logical_bytes
             JOIN files c2 ON c2.id = m.conteiner_file_id AND c2.na_lixeira = 0
             WHERE m.hash IS NOT NULL AND m.tipo = 'arquivo' AND m.estado = 'lido'
               AND {cond}"
        ),
        [],
    )?;
    Ok((a + b) as u64)
}

/// Passo 1 de [`reconstruir_grupos`]: preenche as tabelas temporárias (nenhum lock de escrita
/// do Catálogo). Com `Escopo::Hashes` nada varre o Catálogo: tudo parte das chaves pedidas.
fn preparar_alvo(conn: &Connection, escopo: Escopo<'_>, prep: &Preparacao) -> Resultado<()> {
    prep.fase("tabelas temporárias");
    conn.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS _alvo (
             file_id INTEGER PRIMARY KEY, logical_bytes INTEGER NOT NULL, hash BLOB NOT NULL);
         CREATE TEMP TABLE IF NOT EXISTS _escopo (
             logical_bytes INTEGER NOT NULL, hash BLOB NOT NULL,
             PRIMARY KEY (logical_bytes, hash));
         CREATE TEMP TABLE IF NOT EXISTS _saindo (
             seq INTEGER PRIMARY KEY, file_id INTEGER NOT NULL);
         CREATE TEMP TABLE IF NOT EXISTS _somem (
             seq INTEGER PRIMARY KEY, grupo_id INTEGER NOT NULL);
         CREATE TEMP TABLE IF NOT EXISTS _chaves (
             seq INTEGER PRIMARY KEY, logical_bytes INTEGER NOT NULL, hash BLOB NOT NULL);
         CREATE TEMP TABLE IF NOT EXISTS _cand (
             k INTEGER NOT NULL, x BLOB NOT NULL, PRIMARY KEY (k, x)) WITHOUT ROWID;
         CREATE INDEX IF NOT EXISTS temp._alvo_chave ON _alvo(logical_bytes, hash);
         DELETE FROM _cand; DELETE FROM _alvo; DELETE FROM _escopo; DELETE FROM _saindo; DELETE FROM _somem;
         DELETE FROM _chaves;",
    )?;
    let rep = representante_sql("f");
    match escopo {
        Escopo::Tudo => {
            // Alvo: um Arquivo Físico por linha, só chaves com 2+ cópias (a tabela temporária
            // guarda só candidatos a duplicado, não uma linha por arquivo hasheado: dezenas de
            // milhões). Três passos, todos em ordem de índice:
            //  1. chaves com 2+ hashes: varredura **coberta** de `idx_hashes_dup`
            //     (`size_bytes`, `hash`, `file_id`), em ordem, sem tocar na tabela `hashes`;
            //  2. chaves com 1 hash e ao menos 1 Membro de contêiner (o Membro conta como cópia);
            //  3. só então lê `hashes` e `files` dessas chaves, na ordem delas (`CROSS JOIN` fixa
            //     a ordem: o SQLite não troca a varredura de `files` por acessos aleatórios).
            prep.fase("chaves com 2+ hashes");
            conn.execute(
                "INSERT INTO _cand (k, x)
                 SELECT size_bytes, hash FROM hashes INDEXED BY idx_hashes_dup
                 GROUP BY size_bytes, hash HAVING COUNT(*) >= 2",
                [],
            )?;
            prep.fase("chaves com Membros de contêiner");
            conn.execute(
                "INSERT OR IGNORE INTO _cand (k, x)
                 SELECT DISTINCT m0.tamanho, m0.hash FROM membros m0
                 JOIN files c0 ON c0.id = m0.conteiner_file_id AND c0.na_lixeira = 0
                 WHERE m0.hash IS NOT NULL AND m0.tipo = 'arquivo' AND m0.estado = 'lido'
                   AND m0.tamanho > 0
                   AND EXISTS (SELECT 1 FROM hashes h2 INDEXED BY idx_hashes_dup
                               WHERE h2.size_bytes = m0.tamanho AND h2.hash = m0.hash)",
                [],
            )?;
            prep.fase("alvo");
            conn.execute(
                &format!(
                    "INSERT INTO _alvo (file_id, logical_bytes, hash)
                     SELECT f.id, f.logical_bytes, h.hash FROM _cand c
                     CROSS JOIN hashes h INDEXED BY idx_hashes_dup
                         ON h.size_bytes = c.k AND h.hash = c.x
                     CROSS JOIN files f ON f.id = h.file_id
                     WHERE f.state = 'ativo' AND f.kind = 'arquivo' AND f.logical_bytes > 0
                       AND f.na_lixeira = 0
                       AND {HASH_VALIDO}
                       AND (f.hardlink_group IS NULL OR f.id = {rep})"
                ),
                [],
            )?;
        }
        Escopo::Hashes(chaves) => {
            prep.fase("chaves do escopo");
            let mut ins = conn.prepare("INSERT OR IGNORE INTO _escopo VALUES (?1, ?2)")?;
            for (t, h) in chaves {
                ins.execute(params![*t as i64, h.as_slice()])?;
            }
            prep.fase("alvo");
            // Alvo só das chaves pedidas: parte de `_escopo` e entra em `hashes` pelo índice
            // `idx_hashes_dup`, sem varrer o Catálogo. Chaves com 1 só cópia saem logo abaixo.
            conn.execute(
                &format!(
                    "INSERT INTO _alvo (file_id, logical_bytes, hash)
                     SELECT f.id, f.logical_bytes, h.hash FROM _escopo e
                     CROSS JOIN hashes h ON h.size_bytes = e.logical_bytes AND h.hash = e.hash
                     CROSS JOIN files f ON f.id = h.file_id
                     WHERE f.state = 'ativo' AND f.kind = 'arquivo' AND f.logical_bytes > 0
                       AND f.na_lixeira = 0
                       AND {HASH_VALIDO}
                       AND (f.hardlink_group IS NULL OR f.id = {rep})"
                ),
                [],
            )?;
        }
    }
    prep.fase("filtro de grupos com 2+ cópias");
    // Grupo precisa de 2+ cópias, contando os Membros de Contêineres (e ao menos um arquivo
    // comum: a Cópia Principal é sempre um arquivo comum).
    conn.execute(
        "DELETE FROM _alvo WHERE (logical_bytes, hash) IN (
             SELECT a.logical_bytes, a.hash FROM _alvo a GROUP BY a.logical_bytes, a.hash
             HAVING COUNT(*) + (SELECT COUNT(*) FROM membros m
                                WHERE m.hash IS NOT NULL AND m.hash = a.hash
                                  AND m.tamanho = a.logical_bytes
                                  AND m.tipo = 'arquivo' AND m.estado = 'lido'
                                  AND NOT EXISTS (SELECT 1 FROM files c1
                                      WHERE c1.id = m.conteiner_file_id AND c1.na_lixeira = 1)) < 2)",
        [],
    )?;
    // Membros que saem: não estão no alvo, ou o alvo os põe em outra chave. Grupos cuja chave
    // não está mais no alvo somem.
    prep.fase("cópias que saem e grupos que somem");
    match escopo {
        Escopo::Tudo => {
            conn.execute(
                "INSERT INTO _saindo (file_id)
                 SELECT gm.file_id FROM grupo_membros gm JOIN grupos_duplicados g ON g.id = gm.grupo_id
                 LEFT JOIN _alvo a ON a.file_id = gm.file_id
                 WHERE (a.file_id IS NULL OR a.logical_bytes <> g.logical_bytes OR a.hash <> g.hash)",
                [],
            )?;
            conn.execute(
                "INSERT INTO _somem (grupo_id)
                 SELECT g.id FROM grupos_duplicados g
                 WHERE NOT EXISTS (SELECT 1 FROM _alvo a
                                   WHERE a.logical_bytes = g.logical_bytes AND a.hash = g.hash)",
                [],
            )?;
        }
        Escopo::Hashes(_) => {
            conn.execute(
                "INSERT INTO _saindo (file_id)
                 SELECT gm.file_id FROM _escopo e
                 CROSS JOIN grupos_duplicados g ON g.logical_bytes = e.logical_bytes AND g.hash = e.hash
                 CROSS JOIN grupo_membros gm ON gm.grupo_id = g.id
                 LEFT JOIN _alvo a ON a.file_id = gm.file_id
                 WHERE (a.file_id IS NULL OR a.logical_bytes <> g.logical_bytes OR a.hash <> g.hash)",
                [],
            )?;
            conn.execute(
                "INSERT INTO _somem (grupo_id)
                 SELECT g.id FROM _escopo e
                 CROSS JOIN grupos_duplicados g ON g.logical_bytes = e.logical_bytes AND g.hash = e.hash
                 WHERE NOT EXISTS (SELECT 1 FROM _alvo a
                                   WHERE a.logical_bytes = g.logical_bytes AND a.hash = g.hash)",
                [],
            )?;
        }
    }
    prep.fase("chaves de grupo");
    conn.execute(
        "INSERT INTO _chaves (logical_bytes, hash)
         SELECT DISTINCT logical_bytes, hash FROM _alvo",
        [],
    )?;
    Ok(())
}

/// Grupos lidos por página em [`recalcular_principais`].
const PAGINA_GRUPOS: i64 = 5_000;

struct EntradaPrioridade {
    id: i64,
    volume: i64,
    pasta: Option<Vec<u8>>,
}

fn sob(caminho: &[u8], base: &[u8]) -> bool {
    caminho == base
        || base == b"/"
        || (caminho.starts_with(base) && caminho.get(base.len()) == Some(&b'/'))
}

/// A regra de escolha da Cópia Principal com as consultas já preparadas.
struct Recalculo<'c> {
    entradas: Vec<EntradaPrioridade>,
    prioridade: Vec<VolumeId>,
    membros: rusqlite::CachedStatement<'c>,
    atualiza: rusqlite::CachedStatement<'c>,
    agora: i64,
}

impl<'c> Recalculo<'c> {
    fn novo(conn: &'c Connection, agora: i64) -> Resultado<Self> {
        let mut entradas: Vec<EntradaPrioridade> = Vec::new();
        {
            let mut st = conn.prepare(
                "SELECT p.id, p.volume_id, f.path_raw FROM prioridades p
                 LEFT JOIN folders f ON f.id = p.folder_id ORDER BY p.ordem, p.id",
            )?;
            let linhas = st.query_map([], |l| {
                Ok(EntradaPrioridade {
                    id: l.get(0)?,
                    volume: l.get(1)?,
                    pasta: l.get(2)?,
                })
            })?;
            for e in linhas {
                entradas.push(e?);
            }
        }
        let prioridade = entradas.iter().map(|e| VolumeId(e.id)).collect();
        Ok(Self {
            entradas,
            prioridade,
            membros: conn.prepare_cached(
                "SELECT f.id, f.volume_id, v.device_id, f.path_raw FROM grupo_membros gm
                 JOIN files f ON f.id = gm.file_id JOIN volumes v ON v.id = f.volume_id
                 WHERE gm.grupo_id = ?1 ORDER BY f.id",
            )?,
            atualiza: conn.prepare_cached(
                "UPDATE grupos_duplicados SET copia_principal_file_id = ?2,
                        copia_principal_modo = 'auto', atualizado_em = ?3 WHERE id = ?1",
            )?,
            agora,
        })
    }

    /// Reescolhe a Cópia Principal de um grupo; devolve se mudou.
    fn grupo(&mut self, grupo: i64, atual: Option<i64>, modo: &str) -> Resultado<bool> {
        let copias: Vec<(Copia, Vec<u8>)> = self
            .membros
            .query_map([grupo], |l| {
                Ok((
                    Copia {
                        arquivo: ArquivoId(l.get(0)?),
                        volume: VolumeId(l.get(1)?),
                        dispositivo: DispositivoId(l.get::<_, Option<i64>>(2)?.unwrap_or(0)),
                    },
                    l.get::<_, Vec<u8>>(3)?,
                ))
            })?
            .collect::<Result<_, _>>()?;
        let eh_membro =
            |f: Option<i64>| f.is_some_and(|f| copias.iter().any(|c| c.0.arquivo.0 == f));
        if modo == "manual" && eh_membro(atual) {
            return Ok(false);
        }
        let com_slot: Vec<Copia> = copias
            .iter()
            .map(|(c, caminho)| {
                // Entrada mais específica: pasta mais profunda que cobre o caminho; senão o Volume.
                let pasta = self
                    .entradas
                    .iter()
                    .filter(|e| e.volume == c.volume.0)
                    .filter_map(|e| e.pasta.as_deref().map(|p| (e.id, p)))
                    .filter(|(_, p)| sob(caminho, p))
                    .max_by_key(|(_, p)| p.len())
                    .map(|(id, _)| id);
                let slot = pasta.or_else(|| {
                    self.entradas
                        .iter()
                        .find(|e| e.volume == c.volume.0 && e.pasta.is_none())
                        .map(|e| e.id)
                });
                Copia {
                    volume: VolumeId(slot.unwrap_or(-1)),
                    ..*c
                }
            })
            .collect();
        let novo = escolher_copia_principal(&com_slot, &self.prioridade, None).map(|a| a.0);
        if novo != atual || modo != "auto" {
            self.atualiza.execute(params![grupo, novo, self.agora])?;
            return Ok(true);
        }
        Ok(false)
    }
}

/// Reescolhe a Cópia Principal dos grupos em modo `auto` (todos, ou só `so_grupo`) e devolve
/// quantos mudaram. Cópia Principal manual que deixou de ser membro volta ao modo `auto`.
///
/// A regra de escolha é [`escolher_copia_principal`]: cada cópia é mapeada para a entrada de
/// prioridade mais específica que a cobre (pasta mais profunda, senão o Volume); essa entrada
/// faz o papel de "volume" na regra pura, e a ordem da lista é a coluna `ordem`.
pub(crate) fn recalcular_principais(
    conn: &Connection,
    so_grupo: Option<i64>,
    agora: i64,
) -> Resultado<u64> {
    if let Some(g) = so_grupo {
        return recalcular_principais_de(conn, &[g], agora);
    }
    // Lê os grupos em páginas por cursor (`id > ?`): milhões de grupos nunca ficam de uma vez
    // na memória, e o `UPDATE` da página não mexe na chave de leitura.
    let mut mudou = 0;
    let mut depois_de = i64::MIN;
    loop {
        let (ultimo, n) = recalcular_pagina(conn, depois_de, PAGINA_GRUPOS, agora)?;
        mudou += n;
        let Some(ultimo) = ultimo else { break };
        depois_de = ultimo;
    }
    Ok(mudou)
}

/// Como [`recalcular_principais`] para todos os grupos, mas em transações curtas (uma por página,
/// com pausa entre elas), para não prender o escritor em Catálogos grandes. Idempotente.
pub(crate) fn recalcular_principais_em_lotes(cat: &mut Catalogo, agora: i64) -> Resultado<u64> {
    let mut lote = Lote::novo();
    let mut mudou = 0;
    let mut depois_de = i64::MIN;
    loop {
        let ((ultimo, n), gasto) = lote_tx(cat, |tx| {
            recalcular_pagina(tx, depois_de, lote.tamanho, agora)
        })?;
        mudou += n;
        let Some(ultimo) = ultimo else { break };
        depois_de = ultimo;
        lote.depois(gasto, false, lote.tamanho.unsigned_abs());
    }
    Ok(mudou)
}

/// Uma página (`id > depois_de`, até `limite` grupos): devolve o último id lido (`None` se não
/// havia mais grupos) e quantos mudaram. Uma transação por página mantém o escritor livre.
pub(crate) fn recalcular_pagina(
    conn: &Connection,
    depois_de: i64,
    limite: i64,
    agora: i64,
) -> Resultado<(Option<i64>, u64)> {
    let ids: Vec<(i64, Option<i64>, String)> = conn
        .prepare_cached(
            "SELECT id, copia_principal_file_id, copia_principal_modo FROM grupos_duplicados
             WHERE id > ?1 ORDER BY id LIMIT ?2",
        )?
        .query_map(params![depois_de, limite], |l| {
            Ok((l.get(0)?, l.get(1)?, l.get(2)?))
        })?
        .collect::<Result<_, _>>()?;
    let Some(&(ultimo, _, _)) = ids.last() else {
        return Ok((None, 0));
    };
    let mut rec = Recalculo::novo(conn, agora)?;
    let mut mudou = 0;
    for (grupo, atual, modo) in ids {
        if rec.grupo(grupo, atual, &modo)? {
            mudou += 1;
        }
    }
    Ok((Some(ultimo), mudou))
}

/// Reescolhe a Cópia Principal só dos grupos `ids` (os que não existem são ignorados).
pub(crate) fn recalcular_principais_de(
    conn: &Connection,
    ids: &[i64],
    agora: i64,
) -> Resultado<u64> {
    if ids.is_empty() {
        return Ok(0);
    }
    let mut rec = Recalculo::novo(conn, agora)?;
    let mut le = conn.prepare_cached(
        "SELECT copia_principal_file_id, copia_principal_modo FROM grupos_duplicados WHERE id = ?1",
    )?;
    let mut mudou = 0;
    for &g in ids {
        let Some((atual, modo)) = le
            .query_row([g], |l| {
                Ok((l.get::<_, Option<i64>>(0)?, l.get::<_, String>(1)?))
            })
            .optional()?
        else {
            continue;
        };
        if rec.grupo(g, atual, &modo)? {
            mudou += 1;
        }
    }
    Ok(mudou)
}

/// Troca manual da Cópia Principal (`arquivo: Some`) ou volta à escolha automática (`None`).
///
/// # Errors
/// [`ErroDuplicados::NaoEncontrado`] se o grupo não existe; [`ErroDuplicados::Invalido`] se a
/// cópia não pertence ao grupo.
pub fn definir_copia_principal(
    cat: &mut Catalogo,
    grupo: GrupoId,
    arquivo: Option<&dag_core::Alvo>,
    agora: i64,
) -> Resultado<()> {
    cat.armazem_mut().transacao_imediata(|tx| {
        let existe: bool = tx
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM grupos_duplicados WHERE id = ?1)",
                [grupo.0],
                |l| l.get::<_, i64>(0),
            )
            .map(|n| n != 0)?;
        if !existe {
            return Err(ErroDuplicados::NaoEncontrado(format!(
                "grupo {grupo} não existe (os ids mudam quando o grupo se desfaz)"
            )));
        }
        match arquivo {
            Some(alvo) => {
                let f = resolver_arquivo(tx, alvo)?;
                let rep = representante(tx, f)?;
                let membro: bool = tx
                    .query_row(
                        "SELECT EXISTS (SELECT 1 FROM grupo_membros WHERE file_id = ?1 AND grupo_id = ?2)",
                        [rep, grupo.0],
                        |l| l.get::<_, i64>(0),
                    )
                    .map(|n| n != 0)?;
                if !membro {
                    return Err(ErroDuplicados::Invalido(format!(
                        "o arquivo {rep} não é cópia do grupo {grupo}"
                    )));
                }
                tx.execute(
                    "UPDATE grupos_duplicados SET copia_principal_file_id = ?2,
                            copia_principal_modo = 'manual', atualizado_em = ?3 WHERE id = ?1",
                    params![grupo.0, rep, agora],
                )?;
            }
            None => {
                tx.execute(
                    "UPDATE grupos_duplicados SET copia_principal_modo = 'auto' WHERE id = ?1",
                    [grupo.0],
                )?;
                recalcular_principais(tx, Some(grupo.0), agora)?;
            }
        }
        Ok(())
    })
}

// ---------------------------------------------------------------------- consultas

fn resumo(g: &GrupoCarregado) -> GrupoDuplicados {
    let d = dividir(g);
    let marcados = d.marcadas.len() as u64 * g.tamanho;
    let estimados = d.estimadas.len() as u64 * g.tamanho;
    GrupoDuplicados {
        id: GrupoId(g.id),
        hash: g.hash,
        tamanho: g.tamanho,
        copias: g.copias.len() as u32,
        copias_offline: g.copias.iter().filter(|c| !c.conectado).count() as u32,
        copias_em_conteineres: g.membros.len() as u32,
        copia_principal: g.principal.map(ArquivoId),
        modo_principal: if g.manual {
            ModoPrincipal::Manual
        } else {
            ModoPrincipal::Auto
        },
        bytes_marcados_delecao: marcados,
        bytes_redundantes_estimados: estimados,
        espaco_recuperavel_bytes: marcados + estimados,
    }
}

/// Filtros da listagem de grupos.
#[derive(Debug, Clone, Copy, Default)]
pub struct FiltroGrupos {
    /// Só grupos com ao menos uma cópia neste Volume.
    pub volume: Option<i64>,
    pub tamanho_minimo: u64,
    pub ordem: OrdemDuplicados,
}

/// Página de grupos.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaginaGrupos {
    pub grupos: Vec<GrupoDuplicados>,
    /// Grupos que casam com o filtro, em todas as páginas.
    pub total: u64,
    pub proximo_cursor: Option<String>,
}

fn cursor_de(chave: u64, id: i64) -> String {
    format!("{chave}:{id}")
}

pub(crate) fn ler_cursor(c: Option<&str>) -> Resultado<Option<(u64, i64)>> {
    let Some(c) = c else { return Ok(None) };
    let invalido = || ErroDuplicados::Invalido(format!("cursor inválido: `{c}`"));
    let (a, b) = c.split_once(':').ok_or_else(invalido)?;
    Ok(Some((
        a.parse().map_err(|_| invalido())?,
        b.parse().map_err(|_| invalido())?,
    )))
}

/// Lista Grupos de Duplicados paginados por cursor (keyset sobre `(chave desc, id)`), onde a
/// chave é o espaço recuperável ou o tamanho. O cursor é opaco.
///
/// # Errors
/// [`ErroDuplicados::Invalido`] para cursor mal formado; falha do SQLite.
pub fn listar_grupos(
    conn: &Connection,
    filtro: &FiltroGrupos,
    limite: u32,
    cursor: Option<&str>,
) -> Resultado<PaginaGrupos> {
    let depois = ler_cursor(cursor)?;
    let limite = limite.max(1) as usize;
    let f = agregado::Filtro {
        volume: filtro.volume,
        tamanho_minimo: filtro.tamanho_minimo,
    };
    let total = agregado::total(conn, &f)?;
    let mut pagina = agregado::pagina(conn, &f, filtro.ordem, depois, limite + 1)?;
    let proximo_cursor = if pagina.len() > limite {
        pagina.truncate(limite);
        pagina.last().map(|(k, g)| cursor_de(*k, g.id.0))
    } else {
        None
    };
    let mut grupos: Vec<GrupoDuplicados> = pagina.into_iter().map(|x| x.1).collect();
    agregado::preencher_membros(conn, &mut grupos)?;
    Ok(PaginaGrupos {
        grupos,
        total,
        proximo_cursor,
    })
}

/// Versão de referência de [`listar_grupos`]: carrega todos os grupos na memória. Só para
/// testes de equivalência; não use em produção (memória proporcional ao número de grupos).
///
/// # Errors
/// Como [`listar_grupos`].
#[doc(hidden)]
pub fn listar_grupos_referencia(
    conn: &Connection,
    filtro: &FiltroGrupos,
    limite: u32,
    cursor: Option<&str>,
) -> Resultado<PaginaGrupos> {
    let depois = ler_cursor(cursor)?;
    let mut todos: Vec<(u64, GrupoDuplicados)> = Vec::new();
    percorrer_grupos(conn, |g| {
        if g.tamanho < filtro.tamanho_minimo {
            return Ok(true);
        }
        if filtro
            .volume
            .is_some_and(|v| !g.copias.iter().any(|c| c.volume == v))
        {
            return Ok(true);
        }
        let r = resumo(&g);
        let chave = match filtro.ordem {
            OrdemDuplicados::Recuperavel => r.espaco_recuperavel_bytes,
            OrdemDuplicados::Tamanho => r.tamanho,
        };
        todos.push((chave, r));
        Ok(true)
    })?;
    todos.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.id.cmp(&b.1.id)));
    let total = todos.len() as u64;
    let limite = limite.max(1) as usize;
    let mut pagina: Vec<(u64, GrupoDuplicados)> = todos
        .into_iter()
        .filter(|(k, g)| match depois {
            None => true,
            Some((ck, ci)) => *k < ck || (*k == ck && g.id.0 > ci),
        })
        .take(limite + 1)
        .collect();
    let proximo_cursor = if pagina.len() > limite {
        pagina.truncate(limite);
        pagina.last().map(|(k, g)| cursor_de(*k, g.id.0))
    } else {
        None
    };
    Ok(PaginaGrupos {
        grupos: pagina.into_iter().map(|x| x.1).collect(),
        total,
        proximo_cursor,
    })
}

/// Converte a referência de Volume do usuário (id, rótulo, montagem) para o filtro.
///
/// # Errors
/// Como [`resolver_volume`].
pub fn filtro_por_volume(conn: &Connection, ref_: Option<&str>) -> Resultado<Option<i64>> {
    ref_.map(|r| resolver_volume(conn, r)).transpose()
}

/// Um grupo com todas as cópias, Marcações, Cobertura e a classe de espaço de cada cópia.
///
/// # Errors
/// [`ErroDuplicados::NaoEncontrado`] se o grupo não existe.
pub fn detalhar_grupo(conn: &Connection, grupo: GrupoId) -> Resultado<DetalheGrupo> {
    let g = carregar_grupo(conn, grupo.0)?.ok_or_else(|| {
        ErroDuplicados::NaoEncontrado(format!(
            "grupo {grupo} não existe (os ids mudam quando o grupo se desfaz)"
        ))
    })?;
    let d = dividir(&g);
    let cobs = cobertura_do_grupo(&g);
    let copias = g
        .copias
        .iter()
        .zip(cobs)
        .map(|(c, cob)| CopiaGrupo {
            arquivo: ArquivoId(c.arquivo),
            volume: VolumeId(c.volume),
            volume_rotulo: c.rotulo.clone(),
            dispositivo: c.dispositivo.map(DispositivoId),
            caminho: c.caminho.clone(),
            conectado: c.conectado,
            visto_em: if c.conectado { None } else { c.visto_em },
            principal: g.principal == Some(c.arquivo),
            outros_caminhos: c.outros_caminhos,
            marcacao: c.marca.map(|m| MarcacaoDaCopia {
                id: dag_core::MarcacaoId(m.id),
                tipo: m.tipo,
                estado: m.estado,
                escopo: m.escopo,
            }),
            cobertura: cob,
            recuperavel: if d.marcadas.contains(&ArquivoId(c.arquivo)) {
                ClasseRecuperavel::Marcada
            } else if d.estimadas.contains(&ArquivoId(c.arquivo)) {
                ClasseRecuperavel::Estimada
            } else {
                ClasseRecuperavel::Nao
            },
        })
        .collect();
    let copias_em_conteineres = g
        .membros
        .iter()
        .map(|m| dag_core::CopiaEmConteiner {
            conteiner: ArquivoId(m.conteiner),
            conteiner_caminho: m.conteiner_caminho.clone(),
            caminho_interno: m.caminho_interno.clone(),
            rotulo: format!("dentro de {}", m.conteiner_caminho),
            volume: VolumeId(m.volume),
            volume_rotulo: m.rotulo.clone(),
            conectado: m.conectado,
            marcacao: m.marca.map(|x| MarcacaoDaCopia {
                id: dag_core::MarcacaoId(x.id),
                tipo: x.tipo,
                estado: x.estado,
                escopo: x.escopo,
            }),
        })
        .collect();
    Ok(DetalheGrupo {
        grupo: resumo(&g),
        copias,
        copias_em_conteineres,
    })
}

/// Totais atuais de duplicados (para o resumo do fim da varredura).
///
/// # Errors
/// Falha do SQLite.
pub fn resumo_duplicados(conn: &Connection) -> Resultado<ResumoDuplicados> {
    let (grupos, copias, espaco) = agregado::totais(conn)?;
    let mut r = ResumoDuplicados {
        grupos,
        copias,
        espaco_recuperavel_bytes: espaco,
        ..ResumoDuplicados::default()
    };
    r.marcacoes_pendentes = u(conn.query_row(
        "SELECT COUNT(*) FROM marcacoes WHERE estado = 'pendente'",
        [],
        |l| l.get(0),
    )?);
    Ok(r)
}

/// Versão de referência de [`resumo_duplicados`] (carrega cada grupo na memória). Só testes.
///
/// # Errors
/// Falha do SQLite.
#[doc(hidden)]
pub fn resumo_duplicados_referencia(conn: &Connection) -> Resultado<ResumoDuplicados> {
    let mut r = ResumoDuplicados::default();
    percorrer_grupos(conn, |g| {
        let s = resumo(&g);
        r.grupos += 1;
        r.copias += u64::from(s.copias);
        r.espaco_recuperavel_bytes += s.espaco_recuperavel_bytes;
        Ok(true)
    })?;
    r.marcacoes_pendentes = u(conn.query_row(
        "SELECT COUNT(*) FROM marcacoes WHERE estado = 'pendente'",
        [],
        |l| l.get(0),
    )?);
    Ok(r)
}

/// Grupo do arquivo (pelo Arquivo Físico), se ele for cópia de algum.
///
/// # Errors
/// Falha do SQLite.
pub fn grupo_do_arquivo(conn: &Connection, file_id: i64) -> Resultado<Option<i64>> {
    let rep = representante(conn, file_id)?;
    Ok(conn
        .query_row(
            "SELECT grupo_id FROM grupo_membros WHERE file_id = ?1",
            [rep],
            |l| l.get(0),
        )
        .optional()?)
}
