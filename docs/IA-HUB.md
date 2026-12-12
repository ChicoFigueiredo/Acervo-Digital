# IA pelo Hub: operação

Decisão, privacidade e inventário completo das chamadas de IA: `docs/adr/0010-ia-pelo-hub.md`. Este documento é o guia de uso.

O **IA Hub** é o gateway local de IA do cerebro (o mesmo computador do DAG), acessível só pela Tailscale. O DAG pode usá-lo no lugar do Ollama local. **O padrão continua sendo o modo direto**: nada muda até alguém ligar o Hub.

## Onde a IA é usada

Uma só porta de saída chama modelo, `ClienteLlm::chat` (`crates/dag-biblio-ia/src/cliente.rs`); tudo chega a ela pelo `Classificador`:

| Uso | Quem chama | Entrada sensível |
|---|---|---|
| Classificação de livros (texto, segundo parecer, visão da capa) | agente: `Processar` da curadoria, GUI, CLI e MCP (`ia: true`) | texto e capa dos livros |
| `dag modelos listar` e `dag modelos benchmark` | CLI, sem agente | texto dos casos do conjunto ouro |

A GUI e o MCP não chamam modelo: pedem ao agente. Tabela completa, com arquivo e linha fixados no commit, timeout, streaming, schema, mídia, fallback e fila: ADR 0010.

## Como ligar

Pré-requisitos no Hub (projeto `acervo-dag`, `permite_nuvem = false`): uma chave virtual do LiteLLM (`sk-...`) para o modo síncrono e/ou uma chave do miolo (`ihk_...`) para o modo jobs. O texto de cada chave aparece uma única vez, no momento em que o Hub a cria; guarde-a no gerenciador de senhas.

1. **Dê as chaves ao agente, por variável de ambiente** (nunca na configuração). O agente roda como serviço de usuário; crie `~/.config/dag/ia-hub.env` com permissão 0600:

   ```
   IA_HUB_CHAVE=sk-...
   IA_HUB_CHAVE_JOBS=ihk_...
   ```

   e, na unidade (`systemctl --user edit dag-agente`), `[Service]` + `EnvironmentFile=%h/.config/dag/ia-hub.env`. Reinicie: `dag servico reiniciar`. Os nomes das variáveis são configuráveis (`ia.hub.chave_env`, `ia.hub.chave_jobs_env`). Agente iniciado por outro caminho (GUI, `setsid`) herda o ambiente de quem o lançou.
2. **Configure e ligue** (a CLI aceita chaves aninhadas com ponto; a GUI tem o mesmo em Biblioteca > Modelos IA):

   ```
   dag biblioteca config definir ia.provedor=hub ia.ativa=true
   dag biblioteca config definir ia.hub.modo=sincrono        # ou: jobs (varredura e lotes)
   dag biblioteca config definir ia.hub.modelo_primario=llm-rapido ia.hub.modelo_secundario=llm-forte
   dag biblioteca config                                     # confira (nenhuma chave aparece)
   ```

   Padrões: `ia.hub.dominio_tailnet = tailaf0880.ts.net`, `ia.hub.url_sincrono = http://cerebro.tailaf0880.ts.net:4000/v1`, `ia.hub.url_jobs = http://cerebro.tailaf0880.ts.net:8010`, `modelo_primario = llm-rapido`, `modo = sincrono`, `chave_env = IA_HUB_CHAVE`, `chave_jobs_env = IA_HUB_CHAVE_JOBS`, `multimodal = false`, `contexto = 8192`, `max_tokens_saida = 4096`, `espera_jobs_s = 1800`. Dentro de um contêiner no cerebro, o nome MagicDNS pode não resolver: use o IP `100.82.105.82`.
3. O agente refaz a IA sozinho quando `ia.*` muda; não precisa reiniciar.

### Qual modo usar

- **síncrono**: um pedido, uma resposta, direto no LiteLLM. Simples; use para testar e para poucos livros. A primeira chamada depois de trocar de modelo espera o carregamento (poucos segundos no `llm-rapido`, até alguns minutos no `llm-forte`): ajuste `ia.timeout_s` (padrão 300).
- **jobs**: cada chamada vira um job na fila durável do Hub. Os pedidos de um lote (`ia.lote`, padrão 8) são enviados todos de uma vez e o Hub os enfileira; se o agente reiniciar, os jobs em voo são retomados (nada é pago duas vezes na GPU). Use para a varredura grande.

## Garantias de privacidade

- Só loopback ou a **própria** tailnet: IP 100.64.0.0/10 ou nome `<máquina>.<ia.hub.dominio_tailnet>` (padrão `tailaf0880.ts.net`). Nomes `*.ts.net` de outras tailnets podem ser públicos (Tailscale Funnel) e são recusados, para um erro de configuração não mandar o texto dos livros à máquina de um terceiro. Qualquer outro endereço é recusado na configuração e de novo ao criar o cliente. Sem redirecionamento HTTP, sem `https` (o cliente não tem TLS; a tailnet já é cifrada).
- Todo pedido leva `X-IA-Hub-Transbordo: proibir`; o Hub também recusa nuvem para este projeto.
- **Sem fallback.** Hub fora do ar, chave errada ou fila cheia = IA indisponível ou revisão humana para aquele livro; o DAG não tenta o Ollama sozinho. Quem decide voltar ao Ollama é você (rollback abaixo).
- As chaves de API nunca vão ao Catálogo, à configuração, a respostas, a logs nem a mensagens de erro. O MCP não consegue mudar `ia.provedor` nem `ia.hub`.
- Sem chave, a IA fica indisponível e o motivo cita o nome da variável a definir; o processamento segue só com a extração (aviso "IA indisponível (...); seguindo só com a extração") e esses livros ficam sem sugestão de IA: depois de resolver, reprocesse-os (`dag biblioteca enfileirar PASTA --motivo reprocessar`).

## Rollback

```
dag biblioteca config definir ia.provedor=direto
```

(ou o seletor "Direto (Ollama local)" na GUI). Vale na hora; o modo direto nunca deixou de existir e mantém o endpoint `ia.endpoint` e os modelos de antes. Jobs que ficaram no Hub continuam no registro e são esquecidos pela poda (7 dias) se você não voltar.

## Operação diária

- **Reinício do agente em modo jobs.** Ao montar a IA, o agente reconcilia o registro (`ia_hub_jobs`) com o Hub e escreve uma linha de resumo no log do agente (`agente: IA Hub: N job(s) pendente(s) ...`). Jobs prontos são buscados quando o mesmo livro volta a ser processado (a chave idempotente bate, sem GPU nova).
- **Cancelar a fila do DAG** pede ao Hub o cancelamento dos jobs pendentes do registro. Um bloco que já está esperando no Hub termina antes de o cancelamento valer (a chamada é bloqueante); depois dele, nada novo é enviado.
- **Ver o registro:** `sqlite3 catalogo.sqlite "select chave, job_id, estado from ia_hub_jobs"` (somente leitura; só o agente escreve).
- **Proveniência.** Cada inferência grava a Capacidade como modelo, "ia-hub, síncrono|jobs" como servidor, onde rodou (`local`), o `model` devolvido e o id do job. Quantização e contexto reais do motor não existem no Hub.
- **Modelos com raciocínio** (`gpt-oss`): só `content` vale. Se vierem muitos `SaidaTruncada`, aumente `ia.hub.max_tokens_saida`.

## Como rodar a comparação direto x Hub

A mesma amostra (conjunto ouro, `docs/fase-b/GUIA-OPERACAO.md`) contra o Ollama e o Hub, com o benchmark que já existe. O exemplo `crates/dag-biblio-ia/exemplos/modelos-hub.json` tem um perfil direto (`gemma3:12b`) e dois perfis Hub (`llm-rapido` síncrono e `llm-forte` por jobs). Rode no cerebro, com as chaves no ambiente:

```
export IA_HUB_CHAVE=sk-... IA_HUB_CHAVE_JOBS=ihk_...
dag modelos listar --perfis crates/dag-biblio-ia/exemplos/modelos-hub.json
dag biblioteca ouro exportar --n 150 --saida /mnt/e2/ouro --com-texto        # se ainda não houver casos
dag modelos benchmark --casos /mnt/e2/ouro \
    --perfis crates/dag-biblio-ia/exemplos/modelos-hub.json \
    --modelo gemma3:12b llm-rapido llm-forte --saida hub-x-direto.md
```

O relatório traz, por modelo e por campo, corretos, errados, omitidos, inventados, precisão e cobertura, mais tempo e tokens. Critério de aceite: sem regressão de schema (nenhum caso com "saída inválida" a mais que no direto) e precisão por campo sem queda relevante. Nada é estimado: perfil que não responde sai como `NÃO EXECUTADO` com o motivo. Para comparar o `llm-rapido` por jobs, copie o JSON e troque `"modo": "jobs"` (o benchmark usa registro em memória). Cada nome de modelo aparece uma vez por execução.

## O que não é feito

- Visão: sem Capacidade homologada, a passada de visão fica desligada no Hub.
- Gerenciar motores (`ServidorLlama`, `ServicoOllama`): o DAG não os usa em produção e não os remove; desligar motores redundantes só depois de medir a paridade.
- Streaming e ferramentas (tool calls): o DAG nunca usou.
