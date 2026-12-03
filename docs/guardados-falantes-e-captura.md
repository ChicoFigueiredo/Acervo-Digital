# Falantes, Captura da Página e login no navegador: como funciona

Implementa o ADR 0015 (ver também 0010 e 0011). Vocabulário em `CONTEXT.md`: **Falante**,
**Falante Sugerido**, **Captura da Página**, **Autor**.

## Falantes

Depois da Transcrição, o estágio **Falantes** manda o áudio a um serviço local de diarização e
junta o resultado aos segmentos: cada trecho ganha "Falante 1", "Falante 2"... (na ordem em que
aparecem). O serviço é um programa à parte, na GPU do cerebro; um exemplo mínimo (pyannote,
FastAPI, Dockerfile) está em `deploy/diarizacao/`. O contrato HTTP e o cliente estão em
`crates/dag-guardados/src/diarizador.rs` (trait `Diarizador`, cliente `HttpDiarizador`).

* **Nomear.** `dag guardados falantes nomear <id> "Falante 2" Ana Souza` (CLI, MCP
  `guardados_falantes_nomear` e Ação `guardados.falante_nomear` do Hub). O nome entra no índice FTS
  junto com o trecho: buscar `ana ferrari` acha o que a Ana falou sobre a Ferrari, com o instante.
* **Falantes Sugeridos.** O DAG guarda a impressão de voz (embedding) de cada Falante. A voz de um
  Falante **nomeado** (a média das amostras de cada nome) é comparada, por cosseno, com a dos
  Falantes sem nome dos outros Guardados; o que passar de `diarizacao_limiar` (padrão 0,70) vira
  sugestão (até 3 nomes por Falante). Só vale depois de aceito (`falantes aceitar`, Ação
  `guardados.falante_aceitar`); o recusado fica registrado e **nunca volta** para o mesmo Falante,
  como a Tag Sugerida. Dar nome a uma voz reabre a proposta nos Guardados que já estavam prontos.
* **Fila.** A própria tabela `guardados` é a fila (`falantes_estado`: `sem_transcricao`,
  `pendente`, `pronta`, `desistiu`), persistente e retomável, com a mesma lista de esperas
  (`backoff_s`) e `max_tentativas_falantes`. Obedece à Chave `guardados` (e, por ela, à Autopausa
  Térmica). **Sem `diarizacao_url` o estágio fica parado, sem erro.** Uma Transcrição nova (refeita)
  descarta os Falantes e volta a fila.
* **Arquivos.** `transcricao.json` (campos `falante` e `nome` por segmento) e `transcricao.txt`
  (`[hh:mm:ss] Ana: texto`) acompanham os nomes.

## Captura da Página

Estágio próprio da fila para **todo link**, com ou sem vídeo. O Chrome (`bancada-navegador`, rev
`ae735f9`, por CDP) abre a página sem janela, num **perfil próprio do DAG** (padrão
`$XDG_DATA_HOME/dag/navegador`; fora da Pasta dos Guardados, porque guarda o login), e a Pasta dos
Guardados recebe, pela porta `pasta.rs`, na subpasta do Guardado:

| arquivo | conteúdo |
|---|---|
| `captura.png` | a página inteira (até 12 000 px de altura) |
| `captura.html` | o HTML, sem `<script>` |
| `captura.txt` | link, título e texto legível |
| `comentarios.txt` | comentários visíveis (melhor esforço, por seletores comuns) |
| `imagem-NN.jpg/png/webp/gif` | até 12 fotos grandes do post, já carregadas pela página |

O texto e os comentários vão ao índice (`origem = pagina`) e a `metadados.json` ganha o estado da
Captura. Política injetada no navegador: o DAG **só lê** (nenhum clique) e nenhuma requisição vai à
rede local ou a `localhost` (link compartilhado não faz o DAG ler o roteador). Tempo-limite
(`timeout_captura_s`, 120 s) e retentativas (`backoff_s`, `max_tentativas_captura`); passado o
limite o Guardado fica `desistiu` até `dag guardados retentar`. **Sem Chrome, ou com o perfil em
uso (o login aberto), o estágio fica pendente, sem erro e sem gastar tentativa.**
`dag guardados captura <id>` mostra o estado.

## Login no perfil do navegador

`dag guardados navegador login [instagram|facebook]` abre o Chrome **visível**, na sessão de quem
digitou, no perfil do DAG; o usuário entra uma vez e fecha a janela. O comando confere se o
cookie de sessão ficou no perfil.

**Como o yt-dlp usa o login (escolha).** Não se usa `--cookies-from-browser`: o yt-dlp copiaria o
banco de cookies do Chrome para um diretório temporário (o Chrome do perfil usa
`--password-store=basic`, cuja "cifra" é só ofuscação) e exigiria o Chrome fechado. Em vez disso, a
cada download de Instagram ou Facebook o DAG abre o Chrome sem janela no perfil, lê os cookies da
plataforma por CDP (`Network.getAllCookies`), formata em Netscape **só na memória** e os entrega ao
yt-dlp pelo mesmo arquivo `0600` em tmpfs (`XDG_RUNTIME_DIR`), apagado ao fim, dos cookies do cofre
(ADR 0011). Assim **o único segredo em disco é o próprio perfil** (`0700`). Sem login no perfil, ou
com o perfil em uso, o download cai no **cofre de cookies**, que continua como reserva
(`dag guardados cookies definir`). O alerta de login vencido continua: a mensagem agora aponta o
`dag guardados navegador login`.

## Configuração (`dag guardados config`)

`--diarizacao-url`, `--diarizacao-limiar`, `--captura true|false`, `--navegador-perfil`,
`--chrome`. Sem Chrome no sandbox do sistema, `chrome_sem_sandbox` (ou `DAG_CHROME_SEM_SANDBOX=1`)
abre sem o sandbox, só para ambientes sem *user namespaces*.

## Migração 0021

`falantes_*` e `captura_*` em `guardados`, `guardado_segmentos.falante`, e as tabelas
`guardado_falantes` (rótulo, nome, embedding), `guardado_falantes_sugeridos` e `guardado_capturas`
(texto e comentários, a fonte do índice). Quem já tinha Transcrição pronta entra na fila dos
Falantes; todo Guardado existente entra na fila da Captura.
