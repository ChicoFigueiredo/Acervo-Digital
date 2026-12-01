-- Guardados (ADR 0010), aditiva. Um Guardado é um vídeo ou post da internet compartilhado pelo
-- usuário. A própria tabela `guardados` é a fila persistente e retomável: `estado` e
-- `proxima_tentativa` (download), `transcricao_*` (Transcrição) e `sugestao_pendente` (Tags
-- Sugeridas). Nada aqui guarda caminho absoluto: `pasta` é só o nome da subpasta dentro da Pasta
-- dos Guardados (configurada em `configuracoes`, chave `guardados.config`).
CREATE TABLE guardados (
    id                   INTEGER PRIMARY KEY,
    url                  TEXT    NOT NULL,
    url_canonica         TEXT    NOT NULL UNIQUE,
    origem_externa       TEXT,
    plataforma           TEXT    NOT NULL DEFAULT 'outra',
    texto                TEXT    NOT NULL DEFAULT '',
    titulo               TEXT,
    autor                TEXT,
    duracao_s            REAL,
    data_envio           INTEGER,
    recebido_em          INTEGER NOT NULL,
    pasta                TEXT,
    midia                TEXT,
    estado               TEXT    NOT NULL DEFAULT 'pendente'
        CHECK (estado IN ('pendente','baixando','com_midia','sem_midia','removido')),
    tentativas           INTEGER NOT NULL DEFAULT 0,
    proxima_tentativa    INTEGER,
    ultimo_erro          TEXT,
    causa_erro           TEXT CHECK (causa_erro IN ('login','rede','indisponivel','outra')),
    transcricao_estado   TEXT    NOT NULL DEFAULT 'sem_midia'
        CHECK (transcricao_estado IN ('sem_midia','pendente','pronta','desistiu')),
    transcricao_idioma   TEXT,
    transcricao_tentativas INTEGER NOT NULL DEFAULT 0,
    transcricao_proxima  INTEGER,
    transcricao_erro     TEXT,
    sugestao_pendente    INTEGER NOT NULL DEFAULT 1 CHECK (sugestao_pendente IN (0,1))
) STRICT;
CREATE INDEX idx_guardados_fila_download ON guardados(proxima_tentativa)
    WHERE estado IN ('pendente','sem_midia') AND proxima_tentativa IS NOT NULL;
CREATE INDEX idx_guardados_fila_transcricao ON guardados(transcricao_proxima)
    WHERE transcricao_estado = 'pendente';
CREATE INDEX idx_guardados_sugestao ON guardados(id)
    WHERE sugestao_pendente = 1 AND transcricao_estado = 'pronta';
CREATE INDEX idx_guardados_estado ON guardados(estado, recebido_em DESC);

-- Tags do usuário (várias por Guardado).
CREATE TABLE guardado_tags (
    guardado_id INTEGER NOT NULL REFERENCES guardados(id) ON DELETE CASCADE,
    tag         TEXT    NOT NULL,
    PRIMARY KEY (guardado_id, tag)
) STRICT, WITHOUT ROWID;
CREATE INDEX idx_guardado_tags_tag ON guardado_tags(tag, guardado_id);

-- Tags Sugeridas pela IA: só viram Tag quando aceitas; recusada nunca volta a ser proposta.
CREATE TABLE guardado_tags_sugeridas (
    guardado_id INTEGER NOT NULL REFERENCES guardados(id) ON DELETE CASCADE,
    tag         TEXT    NOT NULL,
    estado      TEXT    NOT NULL DEFAULT 'sugerida' CHECK (estado IN ('sugerida','aceita','recusada')),
    sugerida_em INTEGER NOT NULL,
    decidida_em INTEGER,
    PRIMARY KEY (guardado_id, tag)
) STRICT, WITHOUT ROWID;

-- Transcrição: um segmento por trecho falado, com início e fim em segundos.
CREATE TABLE guardado_segmentos (
    guardado_id INTEGER NOT NULL REFERENCES guardados(id) ON DELETE CASCADE,
    ordem       INTEGER NOT NULL,
    inicio_s    REAL    NOT NULL,
    fim_s       REAL    NOT NULL,
    texto       TEXT    NOT NULL,
    PRIMARY KEY (guardado_id, ordem)
) STRICT, WITHOUT ROWID;

-- Busca de texto completo (FTS5), mantida pelo código: uma linha por segmento da Transcrição
-- (`inicio_s` preenchido) e uma por título, texto do usuário e Tags (`inicio_s` nulo).
-- `remove_diacritics 2`: "Villeneuve" acha "villeneuve" e "Sáo" acha "sao".
CREATE VIRTUAL TABLE guardados_fts USING fts5(
    texto,
    guardado_id UNINDEXED,
    origem UNINDEXED,
    inicio_s UNINDEXED,
    tokenize = 'unicode61 remove_diacritics 2'
);

-- Cookies de Instagram e Facebook, só cifrados (nonce + texto cifrado, como o Cofre de Senhas).
-- Nenhuma consulta devolve o conteúdo a clientes: ele só vai ao yt-dlp.
CREATE TABLE guardados_cookies (
    plataforma     TEXT    PRIMARY KEY,
    cifrado        BLOB    NOT NULL,
    atualizado_em  INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

-- Alertas para o Hub consultar (o envio é de outra frente). Um aberto por (plataforma, causa).
CREATE TABLE guardados_alertas (
    id           INTEGER PRIMARY KEY,
    plataforma   TEXT    NOT NULL,
    causa        TEXT    NOT NULL,
    mensagem     TEXT    NOT NULL,
    guardado_id  INTEGER REFERENCES guardados(id) ON DELETE SET NULL,
    criado_em    INTEGER NOT NULL,
    resolvido_em INTEGER
) STRICT;
CREATE UNIQUE INDEX idx_guardados_alertas_aberto
    ON guardados_alertas(plataforma, causa) WHERE resolvido_em IS NULL;
