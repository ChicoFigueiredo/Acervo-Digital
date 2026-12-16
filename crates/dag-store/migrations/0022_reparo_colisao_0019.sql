-- Reparo da colisão de numeração da 0019. Dois ramos criaram, cada um, uma migração 0019:
-- um com só o índice `idx_scan_queue_directory`, outro com o Acesso Direto (`0019_acesso.sql`).
-- O Catálogo de produção rodou a primeira (user_version 19) e depois só a 0020 e a 0021 do
-- outro ramo, de modo que os objetos do Acesso Direto nunca foram criados. Esta migração cria o
-- que faltar e nada faz onde já existe (tudo com IF NOT EXISTS). O preenchimento do índice FTS
-- não precisa de semente: sem `acervo_indice_estado`, `acervo::indexar_lote` parte do cursor 0 e
-- indexa todos os Arquivos e livros, exatamente como num Catálogo que rodou a 0019_acesso.

CREATE INDEX IF NOT EXISTS idx_scan_queue_directory ON scan_queue(directory_id);

-- Aparelho Pareado. Só o SHA-256 da chave (32 bytes aleatórios) é guardado; revogar = carimbar
-- `revogado_em` (a linha fica, para a lista e a auditoria).
CREATE TABLE IF NOT EXISTS aparelhos_pareados (
    id          TEXT    PRIMARY KEY,
    nome        TEXT    NOT NULL,
    chave_hash  BLOB    NOT NULL UNIQUE CHECK (length(chave_hash) = 32),
    criado_em   INTEGER NOT NULL,
    revogado_em INTEGER
) STRICT, WITHOUT ROWID;

-- Código de pareamento: só o SHA-256 do código (8 caracteres) vai ao Catálogo. Uso único.
CREATE TABLE IF NOT EXISTS codigos_pareamento (
    codigo_hash BLOB    PRIMARY KEY CHECK (length(codigo_hash) = 32),
    criado_em   INTEGER NOT NULL,
    expira_em   INTEGER NOT NULL,
    usado_em    INTEGER
) STRICT, WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS idx_codigos_pareamento_expira ON codigos_pareamento(expira_em);

-- Raiz Privada: a Raiz (volume + caminho) nunca aparece na Busca do Acervo nem abre por um
-- Aparelho Pareado. Vale por prefixo de caminho (a própria Raiz e tudo abaixo dela).
CREATE TABLE IF NOT EXISTS raizes_privadas (
    volume_id    INTEGER NOT NULL REFERENCES volumes(id) ON DELETE CASCADE,
    path_raw     BLOB    NOT NULL,
    path_display TEXT    NOT NULL,
    marcada_em   INTEGER NOT NULL,
    PRIMARY KEY (volume_id, path_raw)
) STRICT, WITHOUT ROWID;

-- Índice de texto dos Arquivos: `rowid` = `files.id`. `caminho` é a pasta (sem o nome). As Raízes
-- Privadas são filtradas na consulta (marcar ou desmarcar não reindexa nada).
CREATE VIRTUAL TABLE IF NOT EXISTS acervo_arquivos_fts USING fts5(
    nome,
    caminho,
    tokenize = 'unicode61 remove_diacritics 2',
    prefix = '2 3'
);

-- Índice de texto dos livros da Biblioteca: `rowid` = `livros_homologados.id`.
CREATE VIRTUAL TABLE IF NOT EXISTS acervo_livros_fts USING fts5(
    titulo,
    autores,
    detalhes,
    tokenize = 'unicode61 remove_diacritics 2',
    prefix = '2 3'
);

-- Fila de mudanças a refletir no índice (mantida por gatilhos; o agente a drena em lotes) e o
-- cursor do preenchimento inicial (`files.id` / `livros_homologados.id` já indexados).
CREATE TABLE IF NOT EXISTS acervo_pendentes (
    tipo TEXT    NOT NULL CHECK (tipo IN ('arquivo','livro')),
    ref  INTEGER NOT NULL,
    PRIMARY KEY (tipo, ref)
) STRICT, WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS acervo_indice_estado (
    chave TEXT    PRIMARY KEY,
    valor INTEGER NOT NULL
) STRICT, WITHOUT ROWID;

-- Só mudanças que alteram o que o índice guarda (o upsert da varredura reescreve a linha sem
-- mudar caminho nem estado, e isso não entra na fila).
CREATE TRIGGER IF NOT EXISTS trg_acervo_files_ins AFTER INSERT ON files
BEGIN
    INSERT INTO acervo_pendentes (tipo, ref) VALUES ('arquivo', NEW.id) ON CONFLICT DO NOTHING;
END;
CREATE TRIGGER IF NOT EXISTS trg_acervo_files_upd AFTER UPDATE OF path_raw, name_display, state, kind, na_lixeira ON files
WHEN OLD.path_raw IS NOT NEW.path_raw OR OLD.name_display IS NOT NEW.name_display
  OR OLD.state IS NOT NEW.state OR OLD.kind IS NOT NEW.kind OR OLD.na_lixeira IS NOT NEW.na_lixeira
BEGIN
    INSERT INTO acervo_pendentes (tipo, ref) VALUES ('arquivo', NEW.id) ON CONFLICT DO NOTHING;
END;
CREATE TRIGGER IF NOT EXISTS trg_acervo_files_del AFTER DELETE ON files
BEGIN
    INSERT INTO acervo_pendentes (tipo, ref) VALUES ('arquivo', OLD.id) ON CONFLICT DO NOTHING;
END;

CREATE TRIGGER IF NOT EXISTS trg_acervo_livros_ins AFTER INSERT ON livros_homologados
BEGIN
    INSERT INTO acervo_pendentes (tipo, ref) VALUES ('livro', NEW.id) ON CONFLICT DO NOTHING;
END;
CREATE TRIGGER IF NOT EXISTS trg_acervo_livros_upd AFTER UPDATE OF titulo, autores_json, serie, editora, tags_json, isbn13 ON livros_homologados
BEGIN
    INSERT INTO acervo_pendentes (tipo, ref) VALUES ('livro', NEW.id) ON CONFLICT DO NOTHING;
END;
CREATE TRIGGER IF NOT EXISTS trg_acervo_livros_del AFTER DELETE ON livros_homologados
BEGIN
    INSERT INTO acervo_pendentes (tipo, ref) VALUES ('livro', OLD.id) ON CONFLICT DO NOTHING;
END;

-- Consulta nova: Guardados com mídia abrível (os formatos dos livros já têm UNIQUE(livro_id, formato)).
CREATE INDEX IF NOT EXISTS idx_guardados_com_midia ON guardados(id) WHERE estado = 'com_midia';
