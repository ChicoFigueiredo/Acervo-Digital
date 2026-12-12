# Classificação pelo IA Hub

Como ligar, conferir e desligar o modo Hub da IA da Biblioteca (decisão na ADR 0018; o que fala com IA no DAG está em `INVENTARIO.md`). O lado do Hub (endereços, chaves, Capacidades) está em `docs/ACESSO.md` do repositório IA-Hub.

## Pré-requisitos no IA Hub

1. O projeto `acervo-dag` existe em `config/projetos.toml` do Hub, com `permite_nuvem = false`.
2. A Capacidade `llm-visao` (Gemma 3 12B, lê imagem) está **homologada**. Enquanto for experimental, o projeto não a vê e cada livro vai para revisão humana com o motivo "não está disponível para este projeto".
3. Uma chave do miolo para o projeto: no cerebro, `cd ~/dev/Chico/IA-Hub/deploy && docker compose exec miolo ia-hub chaves criar acervo-dag` (a chave aparece uma vez).

## Ligar

```sh
dag biblioteca config definir \
  ia.hub.url=http://100.82.105.82:8010 \
  ia.hub.capacidade=llm-visao \
  ia.hub.chave=ihk_...        # vai para o Cofre; não fica no histórico do JSON
dag biblioteca config obter    # ia.hub.chave_no_cofre = true
```

Use o IP da Tailscale (o agente roda no próprio cerebro e o Hub não escuta em `localhost`). O nome `cerebro.tailaf0880.ts.net` também é aceito (só nomes da própria tailnet passam: `DOMINIO_TAILNET` em `dag-biblio-ia`). Para chamadas síncronas em vez de jobs: `ia.hub.sincrono=true`.

Vale no próximo lote, sem reiniciar o agente. A Chave IA, a Autopausa e `ia.lote` continuam valendo.

## Conferir

- `cat ~/.local/share/dag/catalogo.sqlite.ia-hub-jobs.json`: jobs em andamento no Hub (vazio quando nada está pendente).
- No Hub: `GET /v1/jobs/{id}` com a mesma chave, ou o log do miolo.
- O registro de inferência de cada livro traz `versao_servidor = "ia-hub"`.

## Desligar (rollback)

```sh
dag biblioteca config definir ia.hub=null
```

Volta ao Ollama de `ia.endpoint` no próximo lote. A chave continua no Cofre; para apagá-la, `ia.hub.chave=` (vazio) antes de desligar.

## Comparar com o modo direto

`crates/dag-biblio-ia/examples/comparar_hub.rs` roda os mesmos casos nos dois modos e mostra campo a campo o que mudou:

```sh
dag biblioteca ouro exportar --n 8 --com-texto --saida /tmp/casos
DAG_IA_HUB_CHAVE=ihk_... cargo run --release -p dag-biblio-ia --example comparar_hub -- /tmp/casos
```
