-- IA pelo Hub (ADR 0010), aditiva: registro dos jobs enviados ao miolo do IA Hub.
--  * `chave` = Idempotency-Key enviada (`dag-<blake3>-t<n>`), única: é determinística, então o
--    mesmo pedido volta ao mesmo registro depois de um reinício do agente.
--  * `estado`: pendente (enviado, resultado ainda não recebido: retomável), concluido (resultado
--    recebido e confirmado) ou falhou (failed/expired/canceled: a chave não é reaproveitada).
--  * Só o agente (escritor único, ADR 0004) grava. Nenhum segredo: nem chave de API nem texto de
--    livro; só ids, a Capacidade e instantes (segundos Unix).
CREATE TABLE ia_hub_jobs (
    chave         TEXT    PRIMARY KEY,
    job_id        TEXT    NOT NULL,
    modelo        TEXT    NOT NULL,
    estado        TEXT    NOT NULL CHECK (estado IN ('pendente','concluido','falhou')),
    criado_em     INTEGER NOT NULL,
    atualizado_em INTEGER NOT NULL
) STRICT;
CREATE INDEX idx_ia_hub_jobs_estado ON ia_hub_jobs(estado, atualizado_em);
