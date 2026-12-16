# Inventário das chamadas de IA do DAG

Levantado para o piloto do IA Hub (issue #10 do IA Hub; ADR 0018 deste repositório). Os links apontam para o commit `59c8eb2`, a linha instalada no cerebro em 12/12/2026 (`claude/fila-fast-por-antiguidade`), antes de qualquer mudança do piloto.

Base dos links: `https://github.com/ChicoFigueiredo/Acervo-Digital/blob/59c8eb2f7fdcc401510015dc3c6034e11131edef/`

| # | Chamada | Onde | Motor e modelo hoje | Forma | Pelo Hub? |
|---|---|---|---|---|---|
| 1 | Classificação bibliográfica, texto (faixa Leitura do agente, em lote) | [processar.rs:205](https://github.com/ChicoFigueiredo/Acervo-Digital/blob/59c8eb2f7fdcc401510015dc3c6034e11131edef/crates/dag-agent/src/biblioteca/processar.rs#L205) → [extracao.rs:396](https://github.com/ChicoFigueiredo/Acervo-Digital/blob/59c8eb2f7fdcc401510015dc3c6034e11131edef/crates/dag-agent/src/biblioteca/extracao.rs#L396) → [classificador.rs:184](https://github.com/ChicoFigueiredo/Acervo-Digital/blob/59c8eb2f7fdcc401510015dc3c6034e11131edef/crates/dag-biblio-ia/src/classificador.rs#L184) → [cliente.rs:394](https://github.com/ChicoFigueiredo/Acervo-Digital/blob/59c8eb2f7fdcc401510015dc3c6034e11131edef/crates/dag-biblio-ia/src/cliente.rs#L394) | Ollama `127.0.0.1:11434`, `gemma3:12b` | `POST /api/chat`, `format` = JSON Schema, temperatura 0, seed 42, contexto 8192, até 2048 tokens, timeout 300 s, 3 tentativas, sem streaming, lote de 2 livros | **sim**, piloto: Capacidade `llm-visao` por `/v1/jobs` |
| 2 | Classificação bibliográfica, visão (capa/página 1 em imagem) | [classificador.rs:267](https://github.com/ChicoFigueiredo/Acervo-Digital/blob/59c8eb2f7fdcc401510015dc3c6034e11131edef/crates/dag-biblio-ia/src/classificador.rs#L267) | o mesmo `gemma3:12b` (multimodal) | igual ao 1, com a imagem em base64 | **sim**, mesma Capacidade (o Gemma 3 do Hub lê imagem) |
| 3 | Segundo parecer (modelo secundário) | `fase_secundaria` em `classificador.rs` | desligado no cerebro (`modelo_secundario: null`) | igual ao 1 | sim, quando ligado (`ia.hub.capacidade_secundaria`) |
| 4 | Sondagem e benchmark de modelos (`dag modelos listar/benchmark`) | [modelos.rs:99](https://github.com/ChicoFigueiredo/Acervo-Digital/blob/59c8eb2f7fdcc401510015dc3c6034e11131edef/crates/dag-cli/src/modelos.rs#L99), [modelos.rs:186](https://github.com/ChicoFigueiredo/Acervo-Digital/blob/59c8eb2f7fdcc401510015dc3c6034e11131edef/crates/dag-cli/src/modelos.rs#L186) | o servidor de cada perfil | `GET /health`, `/v1/models`, `/props`, `/api/*` e o chat do 1 | sim: um perfil com `"hub": {}` fala com o Hub (chave em `DAG_IA_HUB_CHAVE`) |
| 5 | Tags Sugeridas dos Guardados | [servico.rs:86](https://github.com/ChicoFigueiredo/Acervo-Digital/blob/59c8eb2f7fdcc401510015dc3c6034e11131edef/crates/dag-guardados/src/servico.rs#L86) → [sugestor.rs:135](https://github.com/ChicoFigueiredo/Acervo-Digital/blob/59c8eb2f7fdcc401510015dc3c6034e11131edef/crates/dag-guardados/src/sugestor.rs#L135) | Ollama, `gemma3:12b` (`guardados.config.ia_modelo`) | `POST /api/chat` com JSON Schema, poucos tokens | ainda não: fica no direto neste piloto |
| 6 | Transcrição dos Guardados (áudio e vídeo) | [servico.rs:74](https://github.com/ChicoFigueiredo/Acervo-Digital/blob/59c8eb2f7fdcc401510015dc3c6034e11131edef/crates/dag-guardados/src/servico.rs#L74) → [transcritor.rs:61](https://github.com/ChicoFigueiredo/Acervo-Digital/blob/59c8eb2f7fdcc401510015dc3c6034e11131edef/crates/dag-guardados/src/transcritor.rs#L61) | speaches em `127.0.0.1:8000`, `faster-whisper-large-v3-turbo` | `POST /v1/audio/transcriptions`, `verbose_json`, timeout 2 h | ainda não: depende da fase de voz do Hub (PR #14 do IA Hub) |
| 7 | Gerenciador de processo (`ServidorLlama`, `ServicoOllama`) | [servidor.rs](https://github.com/ChicoFigueiredo/Acervo-Digital/blob/59c8eb2f7fdcc401510015dc3c6034e11131edef/crates/dag-biblio-ia/src/servidor.rs) | sobe/derruba `llama-server` ou Ollama | só biblioteca e testes; nenhum binário usa | não se aplica: no modo Hub quem gerencia motores é o Hub |

Nenhum outro ponto do código fala com IA: a busca por `/api/chat`, `/v1/chat/completions`, `/v1/audio`, `11434`, `ClienteLlm::novo` e `ureq::` fora dos testes só encontra os itens acima. O app (`dag-app`) só edita a configuração; o MCP só lê e altera a configuração pelo agente.

## Fila e ritmo

A fila de negócio continua no DAG (`jobs_bibliograficos`, estado `aguardando_ia` quando a Chave IA está pausada). O Hub não substitui essa fila: ele só recebe, livro a livro, o pedido de classificação. O ritmo da Chave IA, a Autopausa térmica e o lote (`ia.lote`) valem nos dois modos.

## Próximos passos (fora deste piloto)

- Itens 5 e 6 pelo Hub, quando houver Capacidade de transcrição homologada.
- Retirar o Ollama do cerebro só depois que o modo Hub rodar a varredura sem regressão por um tempo (passo 7 do guia de migração do IA Hub). Nenhum modelo ou arquivo do usuário é apagado.
