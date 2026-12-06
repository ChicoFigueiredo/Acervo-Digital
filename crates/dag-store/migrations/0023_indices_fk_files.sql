-- Índices nas colunas filhas das FKs para files(id) que não tinham nenhum.
-- Sem eles, cada DELETE em files (reconciliação de renomeação, remoção de apagados) varre a
-- tabela filha inteira para aplicar ON DELETE SET NULL/CASCADE: com milhões de linhas em
-- grupos_duplicados e scan_events, uma transação de escrita levava horas.
-- conteineres.file_id, hashes.file_id e grupo_membros.file_id são PRIMARY KEY (já indexadas).
-- Parciais (WHERE ... IS NOT NULL): as FKs são anuláveis e a maioria das linhas é NULL.
CREATE INDEX IF NOT EXISTS idx_grupos_duplicados_copia_principal
    ON grupos_duplicados(copia_principal_file_id) WHERE copia_principal_file_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_scan_events_file
    ON scan_events(file_id) WHERE file_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_alertas_biblio_file
    ON alertas_biblio(file_id) WHERE file_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_pedidos_servico_file
    ON pedidos_servico(file_id) WHERE file_id IS NOT NULL;
