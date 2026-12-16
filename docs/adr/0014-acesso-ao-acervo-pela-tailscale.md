# Acesso ao acervo pelo app: leitura direta pela Tailscale, só para Aparelho Pareado

Decidido em 03/12/2026, a pedido do usuário. Revê a decisão de 01/12/2026 (ADR 0012) de que o vídeo local só se vê no dag-app e de que o DAG só faz chamadas de saída.

**Problema.** O usuário quer usar o DAG como porta de entrada do acervo pelo celular e pelo tablet: buscar nos **Guardados**, nos livros e no disco, e abrir vídeo, foto e PDF guardados no cerebro, em casa ou na rua. O Gateway na VPS tem 256 MiB de memória e não deve carregar arquivos do acervo; o cerebro não tem porta aberta na internet.

**Decisão.**
- O DAG serve um endpoint HTTP **só de leitura** escutando apenas na interface da Tailscale do cerebro. Nada de porta na internet pública, nem túnel.
- Só um **Aparelho Pareado** entra: além de estar na Tailscale, o aparelho apresenta uma chave própria, criada num pareamento feito uma vez e revogável no DAG sem mexer na Tailscale.
- O app abre qualquer **Arquivo** do Catálogo, inclusive dentro de Contêineres (lidos em fluxo e na memória, ADR 0006), menos os de **Raízes Privadas**. Arquivos de **Raiz Privada** também ficam fora da **Busca do Acervo**.
- A **Busca do Acervo** é um índice de texto livre (FTS5) sobre os **Guardados**, a **Biblioteca** e o nome e a pasta de todos os **Arquivos**. O app consulta o DAG direto pela Tailscale; com a Tailscale desligada no aparelho, a busca cai para a Ação do Gateway (mais lenta) e a abertura de arquivos fica indisponível.
- O vídeo é servido com `Range` para tocar em fluxo e abrir no minuto do trecho achado.

**Consequências.** O DAG passa a ter um servidor de entrada, mesmo que restrito à Tailscale; a regra de escrita (ADR 0005, 0010) não muda, porque o endpoint só lê. A Tailscale precisa estar instalada no cerebro e nos aparelhos. Descrever fotos por IA e reconhecer rostos fica para uma fase própria.

**Alternativas rejeitadas.** Cópia sob demanda pela VPS (lenta para vídeo, ocupa disco e banda da VPS e faz arquivo pessoal passar por terceiro); túnel público com login (superfície de ataque na internet); confiar só na Tailscale, sem chave por aparelho (perder um aparelho obrigaria a mexer na rede inteira).
