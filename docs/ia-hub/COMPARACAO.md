# Comparação: modo direto × IA Hub (12/12/2026)

Oito livros da revisão (`dag biblioteca ouro exportar --n 8 --estratos pdf_textual,epub,matematica --com-texto`), classificados pelo mesmo modelo nos dois caminhos, com `examples/comparar_hub.rs`:

- **Direto**: Ollama local, `gemma3:12b`, `POST /api/chat` com `format` = JSON Schema.
- **Hub**: Capacidade `llm-visao` do IA Hub (Gemma 3 12B Q4_K_M no `llama-server`), por `/v1/jobs`, com `response_format` JSON Schema estrito.

| | Direto | Hub |
|---|---|---|
| Tempo por livro | 14,6 s | 12,1 s |
| Erros de esquema (JSON inválido) | 0 | 0 |
| Campos com valor | 51 | 42 |
| Rejeições do validador (evidência não encontrada) | 31 | 35 |
| Itens para revisão humana | 18 | 17 |

**Campos iguais: 92 de 112 (82 %).** O contrato não regrediu: todas as respostas do Hub passaram pelo mesmo esquema e pelo mesmo validador. As diferenças são de conteúdo, do tipo que o modo direto também tem entre duas rodadas: num mesmo livro (ouro-000360), duas execuções do direto deram `editora` "IMPA /OBMEP" e "IMPA" e um `resumo` presente e ausente. O Hub tende a abster-se mais (menos campos com valor e mais rejeições), o que o validador e a revisão humana já tratam.

## O que a comparação mostrou de operação

- **Ollama e Hub disputam a GPU.** Com o `gemma3:12b` ainda carregado no Ollama, o `llama-server` do Hub carregou quase todo na CPU (`--fit` decide na carga) e levou 3,5 min por livro. No sentido inverso, com o modelo do Hub carregado, um livro no Ollama levou 314 s. O Hub não sabe do Ollama: enquanto os dois existirem, só um deve estar em uso. É o motivo para, depois do piloto, desligar a IA direta (passo 7 do guia de migração).
- **Um job cortado ao meio virou "concluído".** Ao descarregar o modelo do Hub no meio de um job, o miolo gravou a resposta parcial como sucesso (`finish_reason: stop`, 0 tokens). O DAG viu JSON inválido e mandou o livro para revisão humana, como deve. A correção é do lado do Hub (relatado lá); aqui, para reprocessar, o pedido seguinte precisa de outra chave de idempotência, o que o Diário faz quando um job falha.
