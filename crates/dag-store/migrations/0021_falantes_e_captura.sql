-- Falantes e Captura da Página (ADR 0015), aditiva.
--
-- Falantes: depois da Transcrição, um serviço local separa as vozes (diarização). Cada segmento da
-- Transcrição ganha o rótulo do Falante ("Falante 1", ...); o usuário pode dar nome ao Falante.
-- O embedding (impressão de voz) de cada Falante fica guardado para propor Falantes Sugeridos em
-- outros Guardados. A própria tabela `guardados` é a fila (estado, tentativas, próxima).
-- Captura da Página: estágio próprio da fila, para todo link, com o texto capturado no índice.
ALTER TABLE guardados ADD COLUMN falantes_estado TEXT NOT NULL DEFAULT 'sem_transcricao'
    CHECK (falantes_estado IN ('sem_transcricao','pendente','pronta','desistiu'));
ALTER TABLE guardados ADD COLUMN falantes_tentativas INTEGER NOT NULL DEFAULT 0;
ALTER TABLE guardados ADD COLUMN falantes_proxima INTEGER;
ALTER TABLE guardados ADD COLUMN falantes_erro TEXT;
-- 1 = falta (re)calcular os Falantes Sugeridos (nasce com a diarização; um nome novo reabre).
ALTER TABLE guardados ADD COLUMN falantes_sugestao_pendente INTEGER NOT NULL DEFAULT 0
    CHECK (falantes_sugestao_pendente IN (0,1));
ALTER TABLE guardados ADD COLUMN captura_estado TEXT NOT NULL DEFAULT 'pendente'
    CHECK (captura_estado IN ('pendente','pronta','desistiu'));
ALTER TABLE guardados ADD COLUMN captura_tentativas INTEGER NOT NULL DEFAULT 0;
ALTER TABLE guardados ADD COLUMN captura_proxima INTEGER;
ALTER TABLE guardados ADD COLUMN captura_erro TEXT;

-- Cada segmento pertence a um Falante (rótulo "Falante N"); nulo = ainda sem diarização.
ALTER TABLE guardado_segmentos ADD COLUMN falante TEXT;

-- Os Falantes de um Guardado: rótulo, nome dado pelo usuário e a impressão de voz (vetor de f32
-- little-endian). Com `nome`, a linha também vale como amostra da voz daquele nome.
CREATE TABLE guardado_falantes (
    guardado_id INTEGER NOT NULL REFERENCES guardados(id) ON DELETE CASCADE,
    rotulo      TEXT    NOT NULL,
    nome        TEXT,
    nome_chave  TEXT,
    embedding   BLOB,
    PRIMARY KEY (guardado_id, rotulo)
) STRICT, WITHOUT ROWID;
CREATE INDEX idx_guardado_falantes_nome ON guardado_falantes(nome_chave)
    WHERE nome_chave IS NOT NULL;

-- Falantes Sugeridos: o nome de outro Guardado cuja voz parece a deste Falante. Só vale depois de
-- aceito; recusado fica registrado e nunca volta a ser proposto para o mesmo Falante.
CREATE TABLE guardado_falantes_sugeridos (
    guardado_id  INTEGER NOT NULL REFERENCES guardados(id) ON DELETE CASCADE,
    rotulo       TEXT    NOT NULL,
    nome         TEXT    NOT NULL,
    nome_chave   TEXT    NOT NULL,
    similaridade REAL    NOT NULL,
    estado       TEXT    NOT NULL DEFAULT 'sugerido' CHECK (estado IN ('sugerido','aceito','recusado')),
    sugerido_em  INTEGER NOT NULL,
    decidido_em  INTEGER,
    PRIMARY KEY (guardado_id, rotulo, nome_chave)
) STRICT, WITHOUT ROWID;

-- Captura da Página: o texto legível e os comentários visíveis (a fonte do índice); a imagem, o
-- HTML e as fotos ficam na subpasta do Guardado.
CREATE TABLE guardado_capturas (
    guardado_id  INTEGER PRIMARY KEY REFERENCES guardados(id) ON DELETE CASCADE,
    titulo       TEXT,
    texto        TEXT NOT NULL DEFAULT '',
    comentarios  TEXT NOT NULL DEFAULT '',
    imagens      INTEGER NOT NULL DEFAULT 0,
    capturado_em INTEGER NOT NULL
) STRICT;

-- Quem já tem Transcrição pronta entra na fila dos Falantes.
UPDATE guardados SET falantes_estado = 'pendente' WHERE transcricao_estado = 'pronta';
-- Guardado sem link de verdade (removido) não precisa de Captura.
UPDATE guardados SET captura_estado = 'desistiu' WHERE estado = 'removido';

CREATE INDEX idx_guardados_fila_falantes ON guardados(falantes_proxima)
    WHERE falantes_estado = 'pendente';
CREATE INDEX idx_guardados_fila_captura ON guardados(captura_proxima)
    WHERE captura_estado = 'pendente';
