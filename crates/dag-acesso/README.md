# dag-acesso

Servidor HTTP **só de leitura** do Acesso Direto (ADR 0014 e 0016): o app do Chico Hub busca e abre
o acervo do cerebro pela Tailscale. Roda dentro do agente (`dag agente`), ao lado dos outros laços,
em `127.0.0.1:8796`. O contrato é o `ACESSO-DIRETO-API.md` do Chico Hub.

## Ligar no cerebro

```sh
dag agente                                   # ou o serviço systemd (dag servico instalar)
tailscale serve --bg --https=443 http://127.0.0.1:8796
dag acesso config --base-url https://<maquina>.<tailnet>.ts.net   # opcional: aparece no pareamento
dag acesso parear                            # código de 8 caracteres, 10 min, uso único
```

No app: Conexão Direta do plugin DAG, `baseUrl` e o código. Depois:

```sh
dag acesso aparelhos                         # lista
dag acesso revogar ap_xxxxxxxxxxxxxxxx       # derruba a chave e os tokens na hora
dag acesso config --desligar | --ligar | --porta 8796   # vale na próxima partida do agente
dag acesso raiz-privada marcar /mnt/privado  # a Raiz nunca aparece na busca nem abre
dag acesso raiz-privada desmarcar|listar
dag acesso buscar vila velha                 # a mesma Busca do Acervo, no terminal
```

`DAG_SEM_ACESSO=1` impede o agente de subir o servidor.

## Rotas

`POST /v1/pareamento`; com `Authorization: Bearer <chave>`: `GET /v1/saude`, `GET /v1/busca`,
`GET /v1/itens/{id}`, `POST /v1/itens/{id}/abrir`; com o token da URL: `GET /v1/conteudo/{id}?t=`
(`Range` 206/416). Erros: `{"error":{"code","message"}}`.

Ids opacos: `a<id>` Arquivo, `l<id>` livro, `g<id>` Guardado, `f<id>` formato de livro (anexo),
`m<id>` Membro de Contêiner.

## Integração com os Guardados

* Falantes dos segmentos: `itens::falante_do_segmento` devolve o nome dado pelo usuário, senão
  "Falante N" (ADR 0015); sem as vozes separadas, "Falante 1".
* Anexos de Guardado: os arquivos da Captura da Página (`captura.png`, `captura.html`,
  `captura.txt`, `comentarios.txt`, `imagem-NN`) saem com ids de prefixo `c` (`guardado * 1000 + k`),
  válidos em `GET /v1/itens/{id}` e `POST .../abrir`. Só leitura, pela Pasta dos Guardados.

## Testes

`cargo test -p dag-acesso` sobe o servidor sobre um Catálogo real e cobre pareamento, bloqueio por
tentativas, autenticação, revogação, busca, Range, Raiz Privada e Membro de Contêiner.
