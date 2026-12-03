# Guardados no Chico Hub: Caixa de Entrada, busca, Tags e alerta de cookie

Decidido em 01/12/2026, a pedido do usuário. Liga o núcleo dos Guardados (ADR 0010 e 0011) ao plugin do DAG no Chico Hub (SDK 0.2.0: Envios, Tags, busca declarativa e Tela efêmera).

**Problema.** O usuário compartilha um link pelo Android e escolhe "Guardar no DAG". O Gateway guarda o Envio sem prazo; o DAG, no PC, fica fora do ar em queda de energia e só faz chamadas de saída. O usuário também quer buscar no que foi dito num vídeo e cair no instante certo, decidir as Tags Sugeridas e ser avisado quando um cookie vence.

**Decisão.**
- **Caixa de Entrada por long-poll, ack depois de gravar.** `FonteGateway` (em `dag-hub`) implementa `FonteDeEnvios` sobre `GET /v1/plugins/{id}/shares/next` e `POST .../ack`. O laço do agente (`dag-agent/src/guardados_hub.rs`) pede o envio fora do escritor, grava pelo escritor único (`AcaoGuardados::Receber`) e só então confirma; link inválido recebe `rejected` com mensagem. O Gateway entrega "pelo menos uma vez": o Catálogo guarda cada `shareId` (migração 0015, `guardados_envios`) e a reentrega devolve o mesmo Guardado sem alterar nada.
- **Origem do texto.** `noteSource` vai para `guardados.origem_texto` (`typed`, `voice_service`, `voice_device`) e `sharedAt` para `compartilhado_em`. O texto de um Guardado pode juntar vários envios do mesmo link; vale o **pior** selo (`voice_device` é o de qualidade menor).
- **Agenda.** Um laço chama `Processar` (5 itens por etapa) quando a fila tem item pronto, respeitando a Chave `guardados`, os horários de retentativa e a existência dos serviços de Transcrição e IA; um `Processar` sem efeito espera mais. Curto de propósito: o escritor é único e um envio ou uma Tag aceita esperam atrás do `Processar` em curso.
- **Tela `guardados`** com `search` (`guardados.buscar`, ditado) e, como resposta, **Tela efêmera** com o Componente `results`: faixas de destaque em UTF-16 calculadas a partir dos marcadores do FTS, subtítulo com o instante `mm:ss` e link https ao original (YouTube com `&t=<s>s`). Tags Sugeridas viram botões `action` com `params` (aceitar e recusar). O kit não tem navegação: a `visao-geral` só ganha uma seção com os números.
- **Tags** publicadas por substituição da lista inteira quando mudam, só as que o contrato aceita.
- **Alerta de cookie** por `dag_hub::publicar_alerta` com `eventId` `dag.guardados.cookie.<plataforma>.<id do registro>` e `resolver_alerta` quando o Catálogo fecha o registro. O id do registro faz cada recorrência ter `eventId` novo, como o Gateway exige.

**Consequências.** `dag-hub` passa a depender de `dag-guardados` (a fonte). O token pede seis escopos M2M (a interseção com os da credencial vale). O manifesto exige Hub 0.2.0 e a Concessão `share.receive`. Alternativas rejeitadas: ler o Gateway dentro do `Processar` (prenderia o escritor em rede), confirmar antes de gravar (perderia envios numa queda), publicar o resultado da busca como Tela guardada (ADR 0008 do SDK).
