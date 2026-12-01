# DAG como plugin do Chico Hub

O agente do DAG (`dag agente`, escritor único, ADR 0004) é o **Backend** de um plugin
**declarativo** do Chico Hub. Ele só faz chamadas HTTP **de saída** ao Gateway (nunca abre porta) e
publica:

- a Tela `visao-geral` (tela inicial): números da Biblioteca, estado da última varredura e das
  Chaves, Fila de Serviço e trabalhos do agente;
- Alertas, só do que pede ação: varredura que terminou ou parou com erro, Pedido de Senha de
  Contêiner aberto e Chave em Autopausa. Cada ocorrência tem um `eventId` estável
  (`dag.varredura.<execução>`, `dag.pedido.<id>`, `dag.chave.<nome>.<desde>`) e é resolvida sozinha
  quando a causa some.

Sem configuração nada é publicado e nada quebra.

## 1. Registrar o plugin no admin do Gateway

Em **Plugins**, envie `docs/hub/manifesto-dag.json` (`id` `br.chico.dag`, `type` `declarative`,
`homeScreen` `visao-geral`). Enviar de novo o mesmo `id` substitui o manifesto.

## 2. Criar a credencial M2M

Ainda no admin, crie uma credencial para o plugin com os escopos `alerts.publish`, `alerts.resolve`,
`screens.publish` e `actions.consume` (o DAG hoje usa os três primeiros; `actions.consume` fica
reservado para ações da Tela). Anote o `client_id` e o `client_secret`; o segredo só aparece uma vez.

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
- A Tela não oferece Ações (botões) ainda.
