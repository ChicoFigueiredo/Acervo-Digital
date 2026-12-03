-- scan_queue.directory_id é FK (ON DELETE CASCADE) para folders(id) e não tinha índice:
-- a renomeação de pasta (UPDATE ... WHERE directory_id = ?) e a checagem de FK ao apagar
-- uma pasta varriam a fila inteira. Índice simples (não parcial) para que a FK o use.
CREATE INDEX IF NOT EXISTS idx_scan_queue_directory ON scan_queue(directory_id);
