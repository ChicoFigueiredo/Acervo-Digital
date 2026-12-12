# Decisões de arquitetura (ADRs)

Uma decisão por arquivo, numerada, em ordem de data. O vocabulário está em `../../CONTEXT.md`. Migração
publicada nunca é editada; ADR publicado só ganha atualizações datadas.

| ADR | Decisão |
|---|---|
| [0001](0001-fase-a-absorve-hash-e-duplicados.md) | Fase A absorve hash, duplicados e marcações |
| [0002](0002-mcp-com-todas-as-operacoes.md) | MCP expõe todas as operações e é exceção à regra de não enviar o inventário à nuvem |
| [0003](0003-retomada-automatica-e-ponto-de-confianca.md) | Retomada automática, verificação ao abrir e Ponto de Confiança |
| [0004](0004-agente-escritor-unico-e-assinatura-de-eventos.md) | Agente como escritor único; clientes assinam eventos |
| [0005](0005-lixeira-em-dois-niveis.md) | Lixeira em dois níveis: o DAG passa a mover, mas nunca apaga |
| [0006](0006-conteudo-de-conteineres-senhas-e-fila-de-servico.md) | Conteúdo de compactados e imagens de disco, senhas cifradas e Fila de Serviço |
| [0007](0007-erros-esperados-e-aceitos.md) | Erros esperados e aceitos: a varredura só é "com erros" quando há erro real |
| [0008](0008-curadoria-bibliografica-calibre.md) | Curadoria Bibliográfica sobre o Calibre: Homologada só leitura, fila no Catálogo e A Classificar separada |
| [0009](0009-chaves-por-subsistema-e-trabalhos-concorrentes.md) | Chaves por subsistema e um trabalho por Chave ao mesmo tempo |
| [0010](0010-ia-pelo-hub.md) | IA pelo Hub: provedor atrás de configuração, modo direto preservado, inventário das chamadas de IA |
