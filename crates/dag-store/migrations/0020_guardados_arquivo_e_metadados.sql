-- Guardado de arquivo e metadados completos da plataforma (ADR 0017), aditiva.
--
-- Autor (CONTEXT.md): quem publicou o link de origem. É uma entidade própria, compartilhada entre
-- Guardados (a mesma pessoa ou canal em vários posts). `chave` é o que identifica o Autor na
-- plataforma (id do canal, senão o id de usuário, senão o nome em minúsculas): dois Guardados do
-- mesmo canal caem no mesmo Autor. `guardados.autor` (texto) continua sendo o nome de exibição.
CREATE TABLE guardados_autores (
    id            INTEGER PRIMARY KEY,
    plataforma    TEXT    NOT NULL,
    chave         TEXT    NOT NULL,
    nome          TEXT,
    usuario       TEXT,
    canal         TEXT,
    canal_url     TEXT,
    atualizado_em INTEGER NOT NULL,
    UNIQUE (plataforma, chave)
) STRICT;

ALTER TABLE guardados ADD COLUMN autor_id INTEGER REFERENCES guardados_autores(id);
ALTER TABLE guardados ADD COLUMN descricao TEXT;
ALTER TABLE guardados ADD COLUMN id_plataforma TEXT;
ALTER TABLE guardados ADD COLUMN visualizacoes INTEGER;
ALTER TABLE guardados ADD COLUMN curtidas INTEGER;
ALTER TABLE guardados ADD COLUMN comentarios INTEGER;
-- Instante (segundos Unix) em que o `midia.info.json` foi lido para o Catálogo. Nulo = ainda não
-- lido: a tarefa idempotente de reprocessamento pega esses Guardados.
ALTER TABLE guardados ADD COLUMN info_lido_em INTEGER;
CREATE INDEX idx_guardados_autor ON guardados(autor_id) WHERE autor_id IS NOT NULL;

-- Hashtags e tags da própria plataforma (não são as Tags do usuário). Normalizadas: minúsculas,
-- sem `#`.
CREATE TABLE guardado_hashtags (
    guardado_id INTEGER NOT NULL REFERENCES guardados(id) ON DELETE CASCADE,
    hashtag     TEXT    NOT NULL,
    PRIMARY KEY (guardado_id, hashtag)
) STRICT, WITHOUT ROWID;

-- Legendas que a plataforma oferece (o conteúdo não é baixado): idioma e se é automática.
CREATE TABLE guardado_legendas (
    guardado_id INTEGER NOT NULL REFERENCES guardados(id) ON DELETE CASCADE,
    idioma      TEXT    NOT NULL,
    automatica  INTEGER NOT NULL CHECK (automatica IN (0,1)),
    PRIMARY KEY (guardado_id, idioma, automatica)
) STRICT, WITHOUT ROWID;

-- Guardado de arquivo: foto, PDF ou vídeo enviado pelo Hub em vez de link. `tipo` = 'arquivo';
-- `url`/`url_canonica` guardam `arquivo:<nome>` e `arquivo:<sha256>` (o mesmo arquivo enviado duas
-- vezes é um só Guardado). O Hub entrega `ocrText` (texto lido na foto, no aparelho) e
-- `capturedAt` (EXIF) junto.
ALTER TABLE guardados ADD COLUMN tipo TEXT NOT NULL DEFAULT 'link' CHECK (tipo IN ('link','arquivo'));
ALTER TABLE guardados ADD COLUMN arquivo_nome TEXT;
ALTER TABLE guardados ADD COLUMN arquivo_mime TEXT;
ALTER TABLE guardados ADD COLUMN arquivo_tamanho INTEGER;
ALTER TABLE guardados ADD COLUMN arquivo_sha256 TEXT;
ALTER TABLE guardados ADD COLUMN ocr_texto TEXT;
ALTER TABLE guardados ADD COLUMN capturado_em INTEGER;
-- Extração do texto de um PDF: `nao_se_aplica` (link, foto, vídeo), `pendente`, `pronta`,
-- `desistiu` (ferramenta ausente ou PDF ilegível; `retentar` reabre).
ALTER TABLE guardados ADD COLUMN extracao_estado TEXT NOT NULL DEFAULT 'nao_se_aplica'
    CHECK (extracao_estado IN ('nao_se_aplica','pendente','pronta','desistiu'));
ALTER TABLE guardados ADD COLUMN extracao_erro TEXT;
CREATE INDEX idx_guardados_fila_extracao ON guardados(id) WHERE extracao_estado = 'pendente';

-- Texto extraído de um PDF (uma linha por Guardado), para reconstruir o índice sem reler o PDF.
CREATE TABLE guardado_documento (
    guardado_id INTEGER PRIMARY KEY REFERENCES guardados(id) ON DELETE CASCADE,
    texto       TEXT    NOT NULL
) STRICT;
