-- Sessão de Curadoria: um período contínuo de trabalho da curadoria, do primeiro item à fila vazia
-- (ou ao cancelamento explícito). Sobrevive a pausas, reinícios do agente e trocas de binário.
--
-- No máximo uma sessão aberta (`fechada_em IS NULL`). Os contadores da sessão e os de cada hora
-- são somados na mesma transação que conclui cada item; `sessao_horas` guarda uma linha por hora
-- cheia (UTC, segundos Unix) para o gráfico de ritmo e a estimativa de término.
CREATE TABLE sessoes_curadoria (
    id                INTEGER PRIMARY KEY,
    aberta_em         INTEGER NOT NULL,
    fechada_em        INTEGER,
    desfecho          TEXT CHECK (desfecho IN ('fila_vazia', 'cancelada')),
    fila_inicial      INTEGER NOT NULL,
    concluidos        INTEGER NOT NULL DEFAULT 0,
    excecoes          INTEGER NOT NULL DEFAULT 0,
    falhas            INTEGER NOT NULL DEFAULT 0,
    duplicatas_exatas INTEGER NOT NULL DEFAULT 0,
    bytes_lidos       INTEGER NOT NULL DEFAULT 0,
    paginas           INTEGER NOT NULL DEFAULT 0,
    paginas_ocr       INTEGER NOT NULL DEFAULT 0,
    chamadas_ia       INTEGER NOT NULL DEFAULT 0,
    tokens_ia         INTEGER NOT NULL DEFAULT 0,
    ia_ms             INTEGER NOT NULL DEFAULT 0,
    CHECK ((fechada_em IS NULL) = (desfecho IS NULL))
) STRICT;

CREATE UNIQUE INDEX ux_sessao_curadoria_aberta
    ON sessoes_curadoria ((fechada_em IS NULL)) WHERE fechada_em IS NULL;

CREATE TABLE sessao_pausas (
    id        INTEGER PRIMARY KEY,
    sessao_id INTEGER NOT NULL REFERENCES sessoes_curadoria(id) ON DELETE CASCADE,
    motivo    TEXT NOT NULL CHECK (motivo IN
        ('manual', 'autopausa', 'reinicio_agente', 'chave_desligada', 'interrompida')),
    detalhe   TEXT,
    inicio    INTEGER NOT NULL,
    fim       INTEGER
) STRICT;

CREATE INDEX ix_sessao_pausas ON sessao_pausas (sessao_id, inicio);

CREATE TABLE sessao_horas (
    sessao_id         INTEGER NOT NULL REFERENCES sessoes_curadoria(id) ON DELETE CASCADE,
    hora              INTEGER NOT NULL,
    concluidos        INTEGER NOT NULL DEFAULT 0,
    excecoes          INTEGER NOT NULL DEFAULT 0,
    falhas            INTEGER NOT NULL DEFAULT 0,
    duplicatas_exatas INTEGER NOT NULL DEFAULT 0,
    bytes_lidos       INTEGER NOT NULL DEFAULT 0,
    paginas           INTEGER NOT NULL DEFAULT 0,
    paginas_ocr       INTEGER NOT NULL DEFAULT 0,
    chamadas_ia       INTEGER NOT NULL DEFAULT 0,
    tokens_ia         INTEGER NOT NULL DEFAULT 0,
    ia_ms             INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (sessao_id, hora)
) STRICT, WITHOUT ROWID;
