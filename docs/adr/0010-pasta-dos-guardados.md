# Pasta dos Guardados: a única pasta onde o DAG cria arquivos

Decidido em 01/12/2026, a pedido do usuário (grilling do plugin do Chico Hub). Abre uma segunda exceção, estreita, à regra "o DAG nunca apaga nem altera arquivos catalogados" (CLAUDE.md, ADR 0005).

**Problema.** Os **Guardados** exigem que o DAG baixe vídeos (yt-dlp) e grave a mídia, a **Transcrição** e os metadados. Até aqui o DAG só lia o acervo e movia cópias para a `DAG-Lixeira`.

**Decisão.** O DAG cria e mantém uma **Pasta dos Guardados** própria, num HD do cerebro com espaço (não o `/mnt/d`). É a única pasta onde o DAG cria arquivos. Dentro dela, cada **Guardado** tem uma subpasta com a mídia, a **Transcrição** e um arquivo de metadados (link, data do envio, autor, texto do usuário, **Tags**).

**Regras.**
- O DAG só cria arquivos novos dentro da **Pasta dos Guardados**; fora dela a regra da ADR 0005 continua igual.
- Dentro dela, o DAG pode reescrever os metadados de um **Guardado** (tags, texto), mas nunca apaga mídia; remover um **Guardado** segue o mesmo caminho da **Lixeira do Volume**.
- Só o agente, escritor único (ADR 0004), grava na pasta.
- A pasta é uma **Raiz** comum: recebe Hash Completo, entra em Grupos de Duplicados, alerta de Única Cópia e pode ter Marcação de Backup em outro Dispositivo Físico.

**Consequências.** Os testes de segurança de dados passam a aceitar escrita só sob a **Pasta dos Guardados** e a `DAG-Lixeira`. Alternativas rejeitadas: guardar na VPS (disco pequeno e caro para vídeo) e no Google Drive (depende de internet e de cota).
