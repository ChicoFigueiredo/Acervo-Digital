-- Reconstrução incremental dos Grupos de Duplicados.
--
-- `grupos_sujos` guarda as chaves `(tamanho, hash)` cujo grupo pode ter mudado desde a última
-- reconstrução: tanto a chave antiga quanto a nova de cada arquivo que mudou. Os gatilhos abaixo
-- a mantêm em qualquer caminho de escrita (hash gravado, trocado ou apagado, arquivo ausente,
-- removido, na Lixeira, com mtime novo; Membro de contêiner que entra ou sai), inclusive
-- `ON DELETE CASCADE`. `gen` marca a "geração": quem consome sobe `sujos_gen`, lê as chaves com
-- `gen <= geração antiga` e só apaga essas, então uma chave suja de novo durante a reconstrução
-- sobrevive para a próxima.
--
-- Contadores:
--   grupos_rastreio  1 = os gatilhos estão gravando (os grupos já foram construídos uma vez).
--   grupos_andamento 1 = uma reconstrução completa começou e não terminou (interrompida): a
--                    tabela não basta, a próxima reconstrução é completa.
--   sujos_gen        geração corrente.
CREATE TABLE grupos_sujos (
    logical_bytes INTEGER NOT NULL,
    hash          BLOB    NOT NULL,
    gen           INTEGER NOT NULL,
    PRIMARY KEY (logical_bytes, hash)
) STRICT, WITHOUT ROWID;

INSERT INTO contadores (chave, valor) VALUES ('grupos_rastreio',
    CASE WHEN EXISTS (SELECT 1 FROM grupos_duplicados)
          AND (SELECT valor FROM contadores WHERE chave = 'grupos_em')
            = (SELECT valor FROM contadores WHERE chave = 'hashes_mudancas')
         THEN 1 ELSE 0 END);
INSERT INTO contadores (chave, valor) VALUES ('grupos_andamento', 0);
INSERT INTO contadores (chave, valor) VALUES ('sujos_gen', 0);

CREATE TRIGGER trg_sujos_hashes_ins AFTER INSERT ON hashes
WHEN (SELECT valor FROM contadores WHERE chave = 'grupos_rastreio') = 1
BEGIN
    INSERT INTO grupos_sujos VALUES (NEW.size_bytes, NEW.hash,
        (SELECT valor FROM contadores WHERE chave = 'sujos_gen'))
    ON CONFLICT (logical_bytes, hash) DO UPDATE SET gen = excluded.gen;
END;

CREATE TRIGGER trg_sujos_hashes_del AFTER DELETE ON hashes
WHEN (SELECT valor FROM contadores WHERE chave = 'grupos_rastreio') = 1
BEGIN
    INSERT INTO grupos_sujos VALUES (OLD.size_bytes, OLD.hash,
        (SELECT valor FROM contadores WHERE chave = 'sujos_gen'))
    ON CONFLICT (logical_bytes, hash) DO UPDATE SET gen = excluded.gen;
END;

CREATE TRIGGER trg_sujos_hashes_upd
AFTER UPDATE OF hash, size_bytes, mtime_ns, ctime_ns, native_file_id ON hashes
WHEN (SELECT valor FROM contadores WHERE chave = 'grupos_rastreio') = 1
 AND (OLD.hash IS NOT NEW.hash OR OLD.size_bytes IS NOT NEW.size_bytes
      OR OLD.mtime_ns IS NOT NEW.mtime_ns OR OLD.ctime_ns IS NOT NEW.ctime_ns
      OR OLD.native_file_id IS NOT NEW.native_file_id)
BEGIN
    INSERT INTO grupos_sujos VALUES (OLD.size_bytes, OLD.hash,
        (SELECT valor FROM contadores WHERE chave = 'sujos_gen'))
    ON CONFLICT (logical_bytes, hash) DO UPDATE SET gen = excluded.gen;
    INSERT INTO grupos_sujos VALUES (NEW.size_bytes, NEW.hash,
        (SELECT valor FROM contadores WHERE chave = 'sujos_gen'))
    ON CONFLICT (logical_bytes, hash) DO UPDATE SET gen = excluded.gen;
END;

-- Arquivo que muda o que o faz entrar ou sair do alvo (estado, Lixeira, tamanho, evidência do
-- hash, hard link): o grupo da chave dele, antes e depois de `logical_bytes`.
CREATE TRIGGER trg_sujos_files_upd
AFTER UPDATE OF state, kind, na_lixeira, logical_bytes, hardlink_group, mtime_ns, ctime_ns,
                native_file_id ON files
WHEN (SELECT valor FROM contadores WHERE chave = 'grupos_rastreio') = 1
 AND (OLD.state IS NOT NEW.state OR OLD.kind IS NOT NEW.kind
      OR OLD.na_lixeira IS NOT NEW.na_lixeira OR OLD.logical_bytes IS NOT NEW.logical_bytes
      OR OLD.hardlink_group IS NOT NEW.hardlink_group OR OLD.mtime_ns IS NOT NEW.mtime_ns
      OR OLD.ctime_ns IS NOT NEW.ctime_ns OR OLD.native_file_id IS NOT NEW.native_file_id)
BEGIN
    INSERT INTO grupos_sujos
    SELECT OLD.logical_bytes, h.hash, (SELECT valor FROM contadores WHERE chave = 'sujos_gen')
    FROM hashes h WHERE h.file_id = OLD.id
    ON CONFLICT (logical_bytes, hash) DO UPDATE SET gen = excluded.gen;
    INSERT INTO grupos_sujos
    SELECT NEW.logical_bytes, h.hash, (SELECT valor FROM contadores WHERE chave = 'sujos_gen')
    FROM hashes h WHERE h.file_id = OLD.id
    ON CONFLICT (logical_bytes, hash) DO UPDATE SET gen = excluded.gen;
END;

-- Contêiner que entra ou sai da Lixeira: os Membros dele deixam de contar (ou voltam a contar).
CREATE TRIGGER trg_sujos_conteiner_lixeira AFTER UPDATE OF na_lixeira ON files
WHEN (SELECT valor FROM contadores WHERE chave = 'grupos_rastreio') = 1
 AND OLD.na_lixeira IS NOT NEW.na_lixeira
BEGIN
    INSERT INTO grupos_sujos
    SELECT m.tamanho, m.hash, (SELECT valor FROM contadores WHERE chave = 'sujos_gen')
    FROM membros m WHERE m.conteiner_file_id = OLD.id AND m.hash IS NOT NULL AND m.tamanho > 0
    ON CONFLICT (logical_bytes, hash) DO UPDATE SET gen = excluded.gen;
END;

CREATE TRIGGER trg_sujos_membros_ins AFTER INSERT ON membros
WHEN NEW.hash IS NOT NULL AND NEW.tamanho > 0
 AND (SELECT valor FROM contadores WHERE chave = 'grupos_rastreio') = 1
BEGIN
    INSERT INTO grupos_sujos VALUES (NEW.tamanho, NEW.hash,
        (SELECT valor FROM contadores WHERE chave = 'sujos_gen'))
    ON CONFLICT (logical_bytes, hash) DO UPDATE SET gen = excluded.gen;
END;

CREATE TRIGGER trg_sujos_membros_del AFTER DELETE ON membros
WHEN OLD.hash IS NOT NULL AND OLD.tamanho > 0
 AND (SELECT valor FROM contadores WHERE chave = 'grupos_rastreio') = 1
BEGIN
    INSERT INTO grupos_sujos VALUES (OLD.tamanho, OLD.hash,
        (SELECT valor FROM contadores WHERE chave = 'sujos_gen'))
    ON CONFLICT (logical_bytes, hash) DO UPDATE SET gen = excluded.gen;
END;
