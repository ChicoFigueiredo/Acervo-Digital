# Autopausa Térmica e descanso entre lotes

Decidido em 01/12/2026, a pedido do usuário. Estende a Autopausa (ADR 0009) para proteger o hardware.

**Problema.** A curadoria roda por horas: a CPU chegou a 84–90 °C e a GPU a 72 °C com 93% de uso e 255 W contínuos, com o Ollama recebendo um pedido atrás do outro. A Autopausa por tokens/s e por VRAM não olha temperatura.

**Decisão.**
- **Regra independente.** Uma segunda Regra de Autopausa lê a temperatura da CPU (hwmon do Linux: `k10temp` Tctl, senão `coretemp` Package id 0, senão `thermal_zone` `x86_pkg_temp`/`acpitz`) e da GPU (`nvidia-smi`), no máximo a cada 20 s. Pausa quando a MÉDIA das leituras dos últimos 2 minutos (`janela_media_s`, padrão 120, de 20 a 1800) da CPU ou da GPU, cada uma por si, fica ACIMA (estritamente maior) do limite (padrão 85 °C). As Chaves IA e Leitura de Livros (e a Varredura, por padrão, pois o hash também esquenta a CPU) entram em Autopausa com motivo "autopausa térmica: CPU média 2 min 86 °C". A janela precisa estar preenchida (a leitura mais velha com idade de pelo menos a janela menos um intervalo de leitura), para que uma partida a frio não pause com uma leitura só; leitura desconhecida não entra na janela e nunca pausa.
- **Por que média (emenda de 01/12/2026).** A primeira versão pausava na leitura instantânea a partir de 80 °C. Em produção a CPU sobe a 81–82 °C em picos a cada ~3 min e a regra ligava e desligava o tempo todo. Por decisão do usuário, só a média de 2 min acima de 85 °C pausa; um pico isolado não pausa.
- **Histerese e estabilidade.** Só religa com as duas temperaturas em 70 °C ou menos por 120 s seguidos (a retomada continua usando as leituras instantâneas, não a média). Leitura desconhecida (sem sensor) nunca pausa e não impede a retomada; o aviso sai uma vez.
- **Cada regra solta só a sua pausa.** A térmica só pausa Chave que está rodando e só religa as que ela mesma pausou (o motivo a identifica); nunca toca pausa do usuário nem Autopausa por tokens/s, e a retomada por VRAM não religa uma pausa térmica.
- **Descanso entre lotes.** Depois de cada lote enviado à IA o agente espera `descanso_entre_lotes_ms` (padrão 2000; 0 desliga), em fatias curtas, saindo na hora se o trabalho for cancelado ou a Chave IA pausada. Limita o ritmo de pedidos ao Ollama sem fila nova: o envio já é um por vez.
- **O monitor obedece a Chave Varredura.** Os Fast Scans, lotes de diretórios sujos e hash do monitor não rodam com a Chave pausada (pelo usuário ou por Autopausa); eventos e lacunas seguem sendo coletados e a saúde segue com heartbeat e backlog (estado `ativo`), retomando ao religar.
- **Configuração** no Catálogo (`controle.autopausa_termica`, sem migração), editável por CLI (`dag controle termica`), MCP (`controle_autopausa_termica`) e visível no `dag status` (temperaturas atuais e médias da janela).

**Consequências.** A leitura é só de sysfs e `nvidia-smi`: nada no Catálogo ou nos arquivos catalogados muda. Em máquina sem sensores a regra fica inerte. Alternativa rejeitada: reduzir a concorrência em vez de pausar (não protege de um pico sustentado).
