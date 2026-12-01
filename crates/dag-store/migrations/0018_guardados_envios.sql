-- Guardados vindos da Caixa de Entrada do Chico Hub (ADR 0012), aditiva.
-- `origem_texto`: como o texto do usuário foi escrito (`typed`, `voice_service`, `voice_device`);
-- `voice_device` é o selo de qualidade menor. Com vários envios do mesmo link vale o pior selo.
-- `compartilhado_em`: instante (segundos Unix) em que o usuário tocou em Enviar no celular.
ALTER TABLE guardados ADD COLUMN origem_texto TEXT
    CHECK (origem_texto IN ('typed','voice_service','voice_device'));
ALTER TABLE guardados ADD COLUMN compartilhado_em INTEGER;

-- Envios já gravados, por `shareId`: a entrega do Gateway é "pelo menos uma vez" (reentrega após
-- 5 min sem confirmação), e receber o mesmo envio de novo não pode mudar nada.
CREATE TABLE guardados_envios (
    envio_id    TEXT    PRIMARY KEY,
    guardado_id INTEGER NOT NULL REFERENCES guardados(id) ON DELETE CASCADE,
    recebido_em INTEGER NOT NULL
) STRICT, WITHOUT ROWID;
