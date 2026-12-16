# DAG como plugin do Chico Hub

O agente do DAG (`dag agente`, escritor único, ADR 0004) é o **Backend** de um plugin
**declarativo** do Chico Hub. Ele só faz chamadas HTTP **de saída** ao Gateway (nunca abre porta) e
publica:

- a Tela `visao-geral` (tela inicial): números da Biblioteca, estado da última varredura e das
  Chaves, Fila de Serviço, trabalhos do agente e (com os Guardados ligados) uma seção dos
  Guardados;
- a Tela `guardados`: busca com ditado, a fila, os últimos Guardados com o estado (na fila,
  baixando, transcrevendo, pronto, sem mídia) e as Tags Sugeridas a decidir (botões aceitar e
  recusar);
- Alertas, só do que pede ação: varredura que terminou ou parou com erro, Pedido de Senha de
  Contêiner aberto e Chave em Autopausa. Cada ocorrência tem um `eventId` estável
  (`dag.varredura.<execução>`, `dag.pedido.<id>`, `dag.chave.<nome>.<desde>`,
  `dag.guardados.cookie.<plataforma>.<id>`) e é resolvida sozinha quando a causa some;
- a **Caixa de Entrada** dos Guardados: o destino "Guardar no DAG" do formulário de Envio do Hub
  (seção 4);
- respostas às Ações da Tela `guardados` (seção 5).

Sem configuração nada é publicado e nada quebra.

## 1. Registrar o plugin no admin do Gateway

Em **Plugins**, envie `docs/hub/manifesto-dag.json` (`id` `br.chico.dag`, `type` `declarative`,
`homeScreen` `visao-geral`, `minHubVersion` 0.13.0 e `minSdkVersion` 0.2.0). Enviar de novo o
mesmo `id` substitui o manifesto. Ele pede a Capacidade `share.receive` e declara o destino de
Envio `guardar` ("Guardar no DAG", aceita `url`, `image`, `pdf` e `video`, `tagsSource: true`):
a partir da 0.13.0 o Hub entrega também Envios de arquivo (foto, PDF e vídeo; ADR 0017 do DAG).

Ainda no admin, **conceda `share.receive`** ao plugin: sem a Concessão o destino não aparece no
formulário de Envio e o Gateway recusa (403) a Caixa de Entrada e as Tags do DAG.

## 2. Criar a credencial M2M

Ainda no admin, crie uma credencial para o plugin com os escopos `alerts.publish`,
`alerts.resolve`, `screens.publish`, `actions.consume`, `shares.consume` e `tags.publish`. Todos
são usados: Alertas e Telas (os três primeiros), Ações da Tela `guardados` (`actions.consume`),
Caixa de Entrada (`shares.consume`) e a lista de Tags (`tags.publish`). Anote o `client_id` e o
`client_secret`; o segredo só aparece uma vez. Uma credencial antiga, sem os três escopos novos,
continua publicando Telas e Alertas; só a Caixa de Entrada, as Ações e as Tags recebem 403 (o
agente registra o erro no log e tenta de novo com recuo).

## 3. Configurar o DAG

```sh
printf '%s' "$CLIENT_SECRET" | dag hub configurar \
  --url https://hub.seudominio.com --client-id dag-agent
dag hub estado
```

- O segredo vem **só do stdin** (não existe flag para ele). Fica cifrado no Cofre do DAG (o mesmo
  das senhas de Contêineres; exige o keyring do sistema) em `<catálogo>.hub.json` (0600).
- `--plugin-id` é opcional (padrão `br.chico.dag`).
- A URL deve ser `https://`; `http://` só vale em `localhost`/`127.0.0.1`.
- O agente em execução relê o arquivo sozinho: não precisa reiniciar. Para trocar o segredo,
  rode `configurar` de novo.
- `dag hub estado` mostra a configuração (sem segredo), a versão e a hora da última Tela, as
  falhas seguidas, o último erro e quantos alertas estão abertos. O estado fica em
  `<catálogo>.hub-estado.json`.

## 4. Guardados: Caixa de Entrada, Tags e agenda

Tudo isto só roda com o Hub configurado **e** a Pasta dos Guardados configurada
(`dag guardados config --pasta ...`); com a Chave `guardados` pausada a Caixa de Entrada e o
`Processar` ficam parados (os envios esperam no Gateway, sem prazo, e a fila no Catálogo).

- **Caixa de Entrada.** Um laço de saída faz long-poll em `GET /v1/plugins/{id}/shares/next`
  (20 s). Cada Envio (`url`, `tags`, `note`, `noteSource`, `sharedAt`) vira um Guardado pelo
  escritor único do agente e **só depois de gravado no Catálogo** recebe `confirmed`. Link que os
  Guardados não aceitam recebe `rejected` com a mensagem do motivo (o Hub a mostra). A entrega do
  Gateway é "pelo menos uma vez" (sem ack em 5 min, entrega de novo): o Catálogo guarda cada
  `shareId` (tabela `guardados_envios`), então a reentrega devolve o mesmo Guardado sem mudar
  nada. `noteSource` fica no Guardado (`origem_texto`; `voice_device`, o reconhecimento do celular,
  é o selo de qualidade menor; com vários envios do mesmo link vale o pior) e `sharedAt` em
  `compartilhado_em`; os dois também vão para `metadados.json`.
- **Tags.** A lista de Tags do usuário (as mais usadas primeiro, até 500, só as que o contrato do
  Hub aceita: 40 caracteres, sem `, ; < >`) é publicada com `PUT /v1/plugins/{id}/tags` ao subir e
  sempre que muda (Tag nova de um Envio, Tag Sugerida aceita...). As Tags criadas no formulário do
  Hub chegam no Envio e entram na lista.
- **Agenda.** A cada minuto o agente olha a fila (`dag guardados` `Fila`): havendo item pronto
  (retentativa vencida, Transcrição pendente, IA livre) chama `Processar` com 5 itens por etapa
  (curto, para não segurar o escritor); um `Processar` sem efeito (IA fora do ar) espera 5 min. A
  chegada de um Envio acorda a agenda na hora.
- **Alerta de cookie.** Falha de login de uma plataforma (Instagram, Facebook) abre no Hub o
  alerta `dag.guardados.cookie.<plataforma>.<id do registro>` (importante) e o resolve quando o
  Catálogo o fecha (cookie renovado ou um download da plataforma deu certo). Uma recorrência é
  outro registro, logo outro `eventId`. Ao subir, o agente resolve o que ficou aberto no Hub e já
  fechou no Catálogo durante a queda.

## 5. A Tela `guardados` e as Ações

- Campo de busca (`search`, `guardados.buscar`, com ditado). A Ação chega com `query`; o agente
  busca no FTS (Transcrição, título, nota, Tags) e responde com **Tela efêmera**
  (`result.screen`, Componente `results`): título do Guardado, `snippet` com o trecho e
  `highlights` em faixas UTF-16, subtítulo com a origem e o instante (`Transcrição · 03:42`) e
  `link` https para o original (YouTube com `&t=<s>s`; outras plataformas sem instante). Link que
  não seja https, ou com credencial, sai sem `link`. Até 20 resultados.
- Tags Sugeridas: botões `guardados.tag_aceitar` e `guardados.tag_recusar` (`params`:
  `guardado`, `tag`; o "Aceitar todas" não leva `tag`). Mostram até 4 Guardados com até 6 Tags
  cada. A Ação vai à fila do escritor único e expira em 120 s no Gateway: se um `Processar` longo
  segurar a fila, o toque pode vencer e deve ser repetido.
- A Tela é publicada junto do ciclo da `visao-geral` (versão própria, mesma cadência); aceitar ou
  recusar uma Tag e receber um Envio pedem uma coleta na hora.
- O kit declarativo do Hub não tem Componente de navegação: a `visao-geral` traz a seção
  "Guardados" com os números e diz que a busca está na Tela "Guardados", sem link.

## Cadência

- Com trabalho rodando (varredura, curadoria, abertura...): coleta a cada 1 min e na hora em que o
  trabalho começa. Parado: a cada 15 min.
- A Tela só é publicada se o conteúdo mudou ou se passaram 15 min desde a última (sinal de vida).
  Cada publicação é a Tela inteira, com `version` sempre crescente (milissegundos Unix; se o
  Gateway guardar uma maior, o DAG sobe para a seguinte).
- Falha de rede ou 5xx não derruba o agente: fica no log do agente e em `dag hub estado`, e a
  próxima tentativa espera 30 s, 1 min, 2 min... até 15 min.
- O token (JWT de ~5 min) fica só em memória, é renovado 30 s antes de vencer e, num 401, é
  descartado e a chamada repetida uma vez.

## Para outros módulos do agente

```rust
use dag_hub::{Alerta, Severidade, publicar_alerta, resolver_alerta};

// Os Guardados, ao ver um cookie vencido:
let a = Alerta::novo(
    "dag.guardados.cookie.exemplo-com.2026-12-01", // eventId: uma ocorrência, estável
    Severidade::Importante,
    "Cookie vencido",
    "O cookie de exemplo.com venceu; renove-o para baixar os vídeos.",
)?;
publicar_alerta(a)?;                                       // idempotente
resolver_alerta("dag.guardados.cookie.exemplo-com.2026-12-01")?; // quando renovar
```

Sem Hub configurado as duas chamadas devolvem `Efeito::SemConfiguracao` e não fazem nada. Falha de
rede vira `Efeito::Pendente`: o alerta fica guardado e vai no próximo ciclo. Um alerta publicado por
outro módulo só some por `resolver_alerta`, nunca porque o retrato do DAG deixou de pedi-lo.

## Limites conhecidos

- **Chaves (ADR 0009).** O estado persistente das três Chaves (Varredura, Leitura de Livros, IA) e a
  Autopausa ainda não existem no Catálogo. A Tela mostra a Chave Varredura a partir do controle do
  agente; o alerta de Autopausa e "Aguardando IA" já estão ligados em `dag-hub` e acendem quando o
  agente passar a informá-los (`FonteHub::chaves` em `crates/dag-agent/src/hub.rs`, e
  `Instantaneo::aguardando_ia`).
- A Tela `visao-geral` não oferece Ações; só a `guardados` (busca e Tags Sugeridas).
- A Chave `guardados` aparece na lista de Chaves da `visao-geral` (rodando ou Pausada pelo
  Usuário); as demais Chaves seguem como acima.
- Um Envio de um link que já foi removido (Lixeira) não ressuscita o Guardado removido: o link
  continua conhecido. Compartilhe de novo só depois de decidir se quer o Guardado de volta.
