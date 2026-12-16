-- Chave IA (ADR 0009): job lido cuja análise pela IA espera a Chave voltar. O estado novo entra
-- no CHECK (feito em código, ver `migrar_aguardando_ia`) e conta como job ativo: no máximo um
-- job ativo por arquivo continua valendo.
DROP INDEX idx_jobs_biblio_ativo;
CREATE UNIQUE INDEX idx_jobs_biblio_ativo ON jobs_bibliograficos(file_id)
    WHERE estado IN ('pendente','em_andamento','aguardando_ia');
