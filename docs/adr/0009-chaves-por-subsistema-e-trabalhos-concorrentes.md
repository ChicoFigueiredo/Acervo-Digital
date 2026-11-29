# Chaves por subsistema e um trabalho por Chave ao mesmo tempo

Decidido em 28/11/2026, a pedido do usuário ("pausa na IA, pausa no scan, pausa na varredura de livros [...] sem precisar compilar toda hora").

**Problema.** A pausa era um único atômico (`ControleScan`) que valia para o trabalho em curso inteiro, e o worker do agente rodava um trabalho por vez (ADR 0004). Pausar a IA parava também a leitura dos livros. A curadoria, que leva meses, travava a fila: a Abertura (até 2 h) e o scan de um disco novo esperavam atrás dela. Parâmetros como threads e paralelismo eram lidos uma vez no início do trabalho, então mudar exigia reiniciar.

**Decisão.**
1. Três **Chaves** persistentes no Catálogo, independentes de trabalho: **Varredura**, **Leitura de Livros** e **IA**. Cada uma está rodando, **Pausada pelo Usuário**, em **Autopausa** ou com erro. Mudar uma Chave não entra na fila: o agente responde na hora, como `Pausar` hoje.
2. O agente roda ao mesmo tempo um trabalho por Chave de trabalho (Varredura e Curadoria). Ele continua o único escritor: as gravações de cada trabalho passam pela mesma conexão, e as transações são curtas. A Abertura é um trabalho de Varredura, então a curadoria roda durante ela.
3. Threads, paralelismo e lote passam a ser relidos a cada item, e a mudança vale a partir do próximo arquivo.
4. **Regras de Autopausa** com limites editáveis. A primeira é a da IA: abaixo de 20 tokens/s por 10 min, ela pausa; testa a cada 15 min e religa quando a VRAM livre comporta o modelo.
5. Pastas Voláteis entram como exclusões padrão editáveis, para que a Abertura convirja. Elas são semeadas uma única vez por Catálogo como exclusões comuns (`scan_exclusions`, motivo "pasta volátil (exclusão padrão)", marca `exclusoes_padrao.v1` em `configuracoes`): aparecem em `dag excluir` e na GUI e se removem como qualquer outra, sem ressemear. Uma Raiz pedida de propósito dentro de uma delas (`dag scan /tmp/x`) desliga só a exclusão que a cobre. Item ignorado de propósito (severidade `info`) continua impedindo a remoção do que já está catalogado abaixo dele, mas deixou de contar como bloqueio no critério de passada limpa; só o que a varredura não conseguiu ler impede o Ponto de Confiança.

**Consequências.** O "worker continua serial" do ADR 0004 deixa de valer entre Chaves; dentro de uma Chave a fila segue serial. O protocolo ganha comandos para ler e gravar Chaves e parâmetros vivos, e a GUI (Ribbon com quatro cores), a CLI (`dag controle`) e o MCP passam a usá-los. Um livro lido com a IA pausada fica **Aguardando IA**, em vez de esperar com a extração na memória.

**Alternativas rejeitadas.**
- Vários agentes, um por subsistema: quebraria o escritor único.
- Só uma chave de Curadoria: não separa a IA, que é o gargalo, da leitura e do OCR.
- Pausar só por trabalho, como era: a pausa se perde a cada reinício e não vale para trabalhos enfileirados.

**Regra de Autopausa da IA (incremento 3).** Limites em `controle.autopausa` (`dag controle autopausa`, MCP `controle_autopausa`): `min_tokens_por_seg` (20), `janela_min` (10), `verificar_retomada_min` (15), `ativa` (sim) e `vram_modelo_mib` (9216: o gemma3:12b com contexto de 8k ocupa cerca de 8,7 GB). Os tokens/s vêm de `eval_count`/`eval_duration` do Ollama, nos registros de inferência de cada chamada (sem eles, tamanho da resposta ÷ 4 sobre o tempo da chamada). Sequência de chamadas lentas que cobre a janela pausa a Chave IA; uma chamada boa, ou a IA parada por mais que a janela, zera a contagem. A retomada lê `nvidia-smi` (VRAM livre ≥ `vram_modelo_mib`); sem `nvidia-smi` não religa e o motivo diz isso. Pausa do usuário nunca é religada pela regra. A pausa vale a partir do próximo bloco de `ia.lote` livros.
