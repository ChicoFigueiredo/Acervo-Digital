# DAG — Digital Asset Governance

Plataforma local que cataloga o acervo digital (volumes, pastas e arquivos), mede o espaço consumido, identifica conteúdo idêntico e registra quais cópias são preservação e quais são candidatas a descarte. Este arquivo é só o glossário; decisões ficam em `docs/adr/`.

## Language

### Inventário

**Catálogo**:
Banco local que guarda o retrato do acervo: volumes, pastas, arquivos, hashes, marcações e histórico.
_Avoid_: inventário (como substantivo do banco), snapshot, índice

**Volume**:
Sistema de arquivos identificado de forma estável, conectado ou desconectado.
_Avoid_: disco, HD, drive (quando se quer dizer o sistema de arquivos)

**Dispositivo Físico**:
Disco ou mídia física que hospeda um ou mais Volumes. Dois Volumes no mesmo Dispositivo Físico falham juntos.
_Avoid_: HD, disco (quando se quer dizer o Volume)

**Raiz**:
Volume ou pasta escolhido pelo usuário como escopo de uma varredura.
_Avoid_: root, ponto de partida

**Full Scan**:
Varredura que visita todo o escopo, registra metadados de cada entrada e calcula o Hash Completo de todos os arquivos.
_Avoid_: varredura completa, scan inicial

**Fast Scan**:
Varredura de reconciliação que revisita o escopo e reaproveita metadados e hash das entradas comprovadamente inalteradas, atualizando só o que foi adicionado, alterado, renomeado ou removido.
_Avoid_: quick scan, varredura incremental

**Verificação de Integridade**:
Releitura agendada do conteúdo de arquivos cujo hash foi reaproveitado, para detectar corrupção silenciosa que metadados inalterados não revelam.
_Avoid_: rehash, auditoria

**Execução Interrompida**:
Varredura ou etapa de hash que um processo morto deixou pela metade (queda de energia, travamento, encerramento do programa). Continua de onde parou, sem refazer o que já está gravado.
_Avoid_: varredura travada, scan órfão, execução cancelada (cancelar é decisão do usuário)

**Ponto de Confiança**:
Situação de uma Raiz em que o Catálogo foi conferido contra o disco sem achar nenhuma mudança e, a partir daí, só o monitoramento a mantém em dia. Qualquer falha do monitoramento ou queda do programa tira a Raiz dele.
_Avoid_: sincronizado, atualizado, sincronia

### Conteúdo

**Hash Completo**:
Impressão digital de 100% do conteúdo de um arquivo. Todo arquivo do escopo recebe um.
_Avoid_: full hash, checksum

**Mesmo Arquivo Físico**:
Dois ou mais caminhos que apontam para o mesmo conteúdo físico no mesmo sistema de arquivos (hard links). Não é duplicado e não gera espaço recuperável.
_Avoid_: duplicado, cópia

**Grupo de Duplicados**:
Conjunto de dois ou mais arquivos físicos distintos com o mesmo Hash Completo e o mesmo tamanho.
_Avoid_: duplicata, clone

**Cópia Principal**:
A cópia de um Grupo de Duplicados escolhida como referência, por Prioridade de Volume ou por escolha manual do usuário.
_Avoid_: original, master

**Prioridade de Volume**:
Ordem definida pelo usuário entre Volumes e pastas que decide automaticamente a Cópia Principal de cada Grupo de Duplicados.
_Avoid_: preferência, ranking

### Marcações

**Marcação de Backup**:
Decisão registrada no Catálogo de que uma cópia dentro de um Grupo de Duplicados é intencional e deve ser preservada. Tem dois efeitos: a cópia sai do espaço recuperável e o arquivo correspondente passa a ter Cobertura.
_Avoid_: backup (sozinho), cópia de segurança

**Cobertura**:
Condição de um arquivo que tem ao menos uma cópia com Marcação de Backup em outro Dispositivo Físico.
_Avoid_: protegido, redundante

**Marcação para Deleção**:
Primeiro nível da Lixeira: decisão registrada no Catálogo de que uma cópia é candidata a descarte. Não apaga nem move nada.
_Avoid_: excluir, lixo, lixeira lógica

**Lixeira do Volume**:
Pasta na raiz de cada Volume para onde o DAG move cópias com Marcação para Deleção. O DAG só move para ela e de volta; esvaziá-la é sempre ato do usuário, fora do DAG.
_Avoid_: lixeira do HD, lixeira do sistema, trash

**Na Lixeira**:
Segundo nível da Lixeira: cópia com Marcação para Deleção que já foi movida para a Lixeira do Volume em que estava. O Catálogo guarda o caminho de origem para restaurá-la.
_Avoid_: deletado, excluído, descartado

**Descartado**:
Registro histórico de uma cópia que estava Na Lixeira e deixou de existir porque o usuário esvaziou a Lixeira do Volume. Guarda o que era e quando sumiu; não faz mais parte do acervo.
_Avoid_: deletado, perdido, removido (remoção comum não é descarte)

**Única Cópia**:
Arquivo cujo conteúdo não existe em nenhum outro arquivo físico do Catálogo.
_Avoid_: original, exclusivo

**Marcação Pendente**:
Marcação de Backup ou para Deleção cujo arquivo mudou de conteúdo depois de marcado. Sai de todas as contas até o usuário confirmá-la de novo.
_Avoid_: marcação inválida, expirada

### Contêineres

**Contêiner**:
Arquivo do Catálogo cujo conteúdo o DAG lê por dentro, em fluxo e na memória, sem nunca extrair nada em disco: um Compactado ou uma Imagem de Disco.
_Avoid_: pacote, arquivo-mãe

**Compactado**:
Contêiner de formato de arquivamento ou compressão: zip, 7z, rar, tar e tar comprimido (gz, bz2, xz, zst).
_Avoid_: zipado, arquivo zip (para qualquer formato)

**Imagem de Disco**:
Contêiner que guarda um disco ou partição inteiros (VHDX, qcow2, img bruto, ISO). O DAG lê a tabela de partições e o sistema de arquivos com leitor próprio, sem montar.
_Avoid_: disco virtual, VM

**Membro**:
Entrada dentro de um Contêiner, identificada pelo Contêiner e pelo caminho interno. Recebe metadados e Hash Completo; um Membro que também é Contêiner é lido por dentro (aninhado).
_Avoid_: item, entrada interna, arquivo extraído

**Senha do Contêiner**:
Senha que abre um Contêiner cifrado, guardada cifrada no Catálogo e ligada ao Hash Completo do Contêiner, de modo que cópias idênticas abrem com ela.
_Avoid_: senha do arquivo, credencial

**Cofre de Senhas**:
Lista de senhas que o usuário mais usa, guardada cifrada, que o DAG tenta sozinho em todo Contêiner cifrado antes de pedir ajuda.
_Avoid_: dicionário, chaveiro (o chaveiro é o do sistema)

**Fila de Serviço**:
Lista de pendências que só o usuário resolve, mostrada na GUI sem popups e servida pelo agente a qualquer cliente. O trabalho nunca para esperando por ela.
_Avoid_: notificações, alertas, popup

**Pedido de Serviço**:
Um item da Fila de Serviço, com tipo, objeto, motivo e estado (aberto, resolvido, dispensado). Na primeira versão os tipos são Pedido de Senha e Falha de Leitura.
_Avoid_: tarefa, ticket

### Erros da varredura

**Erro Esperado**:
Problema registrado numa varredura que o DAG reconhece como benigno por regra embutida: arquivo vivo (log, cache, `-wal`) que mudou ou sumiu durante o hash e continuou assim no reteste, symlink de NTFS de alvo ilegível, limite de Volume. Não torna a execução `concluida_com_erros`.
_Avoid_: erro ignorado, falso positivo

**Erro Aceito**:
Problema que casa uma regra criada pelo usuário (glob de caminho, código de erro ou qualquer, motivo). Conta como aviso, nunca como erro real.
_Avoid_: erro silenciado, exceção

**Reteste**:
Releitura única, no fim da etapa de Hash Completo, dos arquivos que mudaram ou sumiram durante a leitura. Estável: ganha hash e o problema some. Ainda mudando ou ausente: vira Erro Esperado.
_Avoid_: segunda tentativa, rehash

### Biblioteca

**Biblioteca Homologada**:
Biblioteca Calibre oficial do usuário, já curada. É a referência de autores, tags, séries e estantes; o DAG só a lê, e qualquer mudança nela exige aprovação explícita do usuário.
_Avoid_: biblioteca oficial, biblioteca principal, Calibre (sozinho)

**A Classificar**:
Biblioteca Calibre separada, criada pelo DAG, onde entram os livros candidatos para revisão antes da homologação. É área de trabalho: estar nela não autoriza descartar nada.
_Avoid_: pré-catálogo, staging, caixa de entrada

**Obra**:
O livro como criação intelectual, independente de idioma, tradução ou editora (por exemplo, *Dom Casmurro*).
_Avoid_: livro (quando se quer dizer a obra), título

**Edição**:
Uma publicação concreta de uma Obra: editora, edição, tradução, idioma e ano próprios, normalmente com ISBN próprio. Traduções, revisões e volumes são Edições distintas.
_Avoid_: versão, manifestação, exemplar

**Formato**:
O tipo de arquivo em que uma Edição existe (o EPUB da Edição X, o PDF da Edição X). A classe geral de um arquivo no Catálogo (Livro, Foto...) é a Categoria, não o Formato.
_Avoid_: extensão, tipo

**Arquivo**:
Um arquivo físico catalogado que contém um Formato de uma Edição. Vários Arquivos com o mesmo Hash Completo formam um Grupo de Duplicados.
_Avoid_: cópia (quando não se fala de duplicados), exemplar

### Operação

**Abertura**:
Rotina que o agente roda ao subir: retoma Execuções Interrompidas e passa Fast Scan nas Raízes até uma passada sem mudanças (no máximo três).
_Avoid_: inicialização, boot

**Chave**:
Interruptor persistente que libera ou pausa um subsistema inteiro do agente, independente de trabalho: **Varredura** (Full Scan, Fast Scan, hash, contêineres e monitor), **Leitura de Livros** (extração e OCR da curadoria), **IA** (análise dos livros pelo modelo local) e **Guardados** (consumo da **Caixa de Entrada** e a fila de download e **Transcrição**).
_Avoid_: flag, toggle, liga/desliga (como substantivo)

**Pausada pelo Usuário**:
Estado de uma Chave que alguém desligou à mão (GUI, CLI ou MCP). Só volta quando alguém religa.
_Avoid_: desativada, parada

**Autopausa**:
Estado de uma Chave que uma Regra de Autopausa desligou por lentidão. Volta sozinha quando a condição de retomada da regra é satisfeita; o motivo fica registrado e notificado.
_Avoid_: throttling, pausa automática

**Autopausa Térmica**:
Regra de Autopausa que desliga as Chaves IA e Leitura de Livros (e, por opção, Varredura) quando a média da temperatura da CPU ou da GPU numa janela (padrão 2 min) fica acima de um limite (padrão 85 °C), e só as religa depois de esfriar e ficar estável. Vem com um descanso entre os lotes enviados à IA. Nunca religa pausa do usuário nem a Autopausa por lentidão.

**Regra de Autopausa**:
Condição com limites editáveis que põe uma Chave em Autopausa e diz quando religar (ex.: IA abaixo de 20 tokens/s por 10 min; religa quando a VRAM livre comporta o modelo).
_Avoid_: watchdog, gatilho

**Aguardando IA**:
Livro já lido (extração e OCR prontos) cuja análise pela IA espera a Chave **IA** voltar.
_Avoid_: pendente (que é o estado de quem ainda não foi lido)

**Sessão de Curadoria**:
Período contínuo de trabalho da curadoria, do primeiro item processado até a fila ficar sem pendentes ou o usuário cancelar a curadoria. Pausa, Autopausa, reinício do agente e troca de binário não a encerram: ela continua quando o processamento volta. Guarda quando começou e terminou, quantos itens concluiu e o ritmo por hora.
_Avoid_: lote, rodada, execução (que é da varredura)

**Pasta Volátil**:
Pasta cujo conteúdo muda o tempo todo e não interessa ao acervo (caches, `/tmp`, `/var`, logs). Fica fora da varredura por exclusão padrão editável, para que a Abertura convirja.
_Avoid_: lixo, temporário (quando se quer dizer a pasta inteira)

### Guardados

**Guardado**:
Algo que o usuário compartilhou para guardar: um link (vídeo ou post da internet, com a mídia baixada) ou um arquivo enviado do aparelho (foto, PDF ou vídeo), com o texto dele, as **Tags** e, quando há fala, a **Transcrição**. Não é **Arquivo** do acervo nem livro da **Biblioteca**.
_Avoid_: utilidade, referência, asset, favorito

**Guardados**:
A coleção de todos os **Guardados**, pesquisável pela **Transcrição**, pelas **Tags** e pelo texto do usuário.
_Avoid_: biblioteca de utilidades, biblioteca de assets (o termo **Biblioteca** é dos livros)

**Pasta dos Guardados**:
A única pasta onde o DAG cria arquivos: uma subpasta por **Guardado**. É varrida como qualquer **Raiz**.
_Avoid_: downloads, pasta de vídeos

**Tag**:
Rótulo livre que agrupa **Guardados**; um **Guardado** pode ter várias.
_Avoid_: pasta, categoria

**Tag Sugerida**:
**Tag** que a IA propôs a partir da **Transcrição** e que só vale como **Tag** depois que o usuário aceita.
_Avoid_: tag automática

**Transcrição**:
O texto falado de um **Guardado**, com o instante de cada trecho, para achar o momento em que um assunto aparece.
_Avoid_: legenda, resumo

**Envio**:
O link ou arquivo que o usuário compartilha pelo Chico Hub para virar **Guardado**, com **Tags** e texto. Fica na **Caixa de Entrada** do Hub, sem prazo, até o DAG gravá-lo e confirmar (ou recusá-lo com um motivo).
_Avoid_: share, post

**Captura da Página**:
O retrato da página de origem de um **Guardado** feito pelo navegador do DAG no momento do arquivamento: imagem da tela, texto, comentários visíveis e fotos. Feita para todo link, com ou sem vídeo.
_Avoid_: scraping, print, snapshot

**Falante**:
Uma voz distinta dentro da **Transcrição** de um **Guardado** ("Falante 1", "Falante 2"), que o usuário pode nomear. Cada trecho da **Transcrição** pertence a um **Falante**.
_Avoid_: locutor, speaker, usuário (o autor do post é o **Autor**, não um **Falante**)

**Falante Sugerido**:
Nome que o DAG propõe para um **Falante** porque a mesma voz já foi nomeada em outro **Guardado**. Só vale depois que o usuário aceita, como a **Tag Sugerida**.
_Avoid_: reconhecimento automático

**Autor**:
Quem publicou o link de origem de um **Guardado** (canal, perfil, @). Pode não ser nenhum dos **Falantes**. O mesmo canal em vários **Guardados** é um só **Autor**.
_Avoid_: usuário, dono, uploader

**Hashtag**:
Palavra marcada pela própria plataforma num post (`#f1`, ou a tag do vídeo). Vira texto buscável do **Guardado**, mas não é **Tag**: a **Tag** é do usuário.
_Avoid_: tag da plataforma

**Caixa de Entrada**:
A fila durável de **Envios** no Gateway do Chico Hub. O DAG a consome por conta própria e só confirma um **Envio** depois de gravar o **Guardado**; a entrega é "pelo menos uma vez", e reentregar o mesmo **Envio** não duplica nada.
_Avoid_: inbox, fila de compartilhamento

## Relationships

- Um **Grupo de Duplicados** contém dois ou mais arquivos físicos; caminhos do **Mesmo Arquivo Físico** contam como um só.
- Qualquer arquivo pode ter **Marcação para Deleção**; se não houver outra cópia, ele recebe alerta de **Única Cópia**.
- Só uma cópia com **Marcação para Deleção** pode ir para a **Lixeira do Volume**, e sempre para a do próprio **Volume**, nunca de outro.
- Uma **Única Cópia** pode ir para a **Lixeira do Volume**, mas só com confirmação extra que diga que é a última cópia.
- Uma cópia **Na Lixeira** não conta como outra cópia: não evita o alerta de **Única Cópia** nem dá **Cobertura**.
- O usuário também pode mover à mão: o que ele põe na **Lixeira do Volume** passa a ter **Marcação para Deleção** e ficar **Na Lixeira**; o que ele tira volta a ser cópia comum, sem marcação.
- Só vira **Descartado** o que estava **Na Lixeira** e sumiu; arquivo que some de outro lugar é remoção comum.
- Uma cópia pode ter **Marcação de Backup** ou **Marcação para Deleção**, nunca as duas.
- **Cobertura** só existe quando a cópia marcada está em outro **Dispositivo Físico**; outra partição do mesmo disco não conta.
- Um **Dispositivo Físico** hospeda um ou mais **Volumes**.
- Uma **Execução Interrompida** continua sozinha ao abrir o programa; depois dela, o **Fast Scan** é repetido na **Raiz** até uma passada sem mudanças, e só então a **Raiz** entra no **Ponto de Confiança**.
- Ao abrir, toda **Raiz** passa por um **Fast Scan** (a menos que o usuário escolha o contrário); só arquivos novos ou alterados recebem **Hash Completo**. Um **Full Scan** com hash de tudo só acontece por pedido explícito.
- Um **Membro** pertence a um **Contêiner** e conta como cópia: entra em **Grupo de Duplicados**, evita o alerta de **Única Cópia** e dá **Cobertura** quando o **Contêiner** tem **Marcação de Backup** em outro **Dispositivo Físico**. Um **Membro** nunca soma espaço recuperável.
- Um **Membro** não recebe marcação própria; marcações valem para o **Contêiner** inteiro.
- Uma execução termina `concluida` (nenhum problema), `concluida_com_avisos` (só avisos, **Erros Esperados** ou **Erros Aceitos**) ou `concluida_com_erros` (algum erro real).
- Um **Contêiner** cifrado é tentado primeiro com a **Senha do Contêiner** já guardada, depois com o **Cofre de Senhas**; só se tudo falhar vira **Pedido de Serviço** de senha, e os **Membros** ficam não lidos até a resposta.
- Um livro só é sugerido para a **Lixeira do Volume** se tiver **Cobertura** com hash conferido; o fluxo bibliográfico não cria outro conceito de backup.
- A **Biblioteca Homologada** e **A Classificar** são bibliotecas Calibre independentes; nada da **A Classificar** entra na **Biblioteca Homologada** sem aprovação do usuário.
- Uma **Obra** tem uma ou mais **Edições**; uma **Edição** tem um ou mais **Formatos**; um **Formato** existe em um ou mais **Arquivos**.
- Só **Arquivos** do mesmo **Formato** com o mesmo Hash Completo são duplicados de verdade e geram espaço recuperável; PDF e EPUB da mesma **Edição** são dois **Formatos** preservados.

- Cada **Chave** tem um estado: rodando, **Pausada pelo Usuário**, **Autopausa** ou com erro; o estado fica no **Catálogo** e sobrevive a reinícios.
- Com a **Chave** **IA** pausada, a **Leitura de Livros** continua: duplicatas exatas e exceções se resolvem, e os livros que precisam de IA ficam **Aguardando IA**.
- Há no máximo uma **Sessão de Curadoria** aberta; ao processar a fila, o agente continua a aberta ou abre uma nova, e só a fila vazia ou o cancelamento explícito a fecham.
- O agente roda ao mesmo tempo um trabalho por **Chave**: a curadoria não espera a **Abertura** nem uma varredura longa.

- Um **Guardado** nasce de um link compartilhado pelo Chico Hub e fica com link e texto mesmo quando a mídia não pôde ser baixada.
- Um **Guardado** tem zero ou mais **Tags** e no máximo uma **Transcrição**.
- Um **Envio** só sai da **Caixa de Entrada** depois que o **Guardado** está gravado; o mesmo link enviado de novo junta texto e **Tags** ao **Guardado** que já existe.
- Quando o texto do **Envio** foi ditado e reconhecido pelo próprio celular, o **Guardado** guarda esse selo de qualidade menor.

## Flagged ambiguities

- "backup" foi usado para a cópia preservada e para a Fase C (backup gerenciado). Aqui, a cópia preservada é **Marcação de Backup**; a Fase C não está neste escopo.
- "compactado" às vezes quer dizer qualquer coisa que se abre por dentro, inclusive imagens de disco. Aqui, o termo geral é **Contêiner**; **Compactado** e **Imagem de Disco** são os dois tipos.
- "backup verificado" na spec da Fase B é a **Cobertura**; "lixeira" é a **Lixeira do Volume**.
- "text-to-speech" foi dito para falar e ver o texto escrito; isso é ditado (fala vira texto). Leitura em voz alta não está no escopo.
- "biblioteca de utilidades/assets" foi usado para os vídeos guardados; o termo é **Guardados**, porque **Biblioteca** já é a dos livros.

### Acesso pelo app

**Aparelho Pareado**:
Celular ou tablet que o usuário autorizou uma vez no DAG para buscar e abrir arquivos do acervo; tem chave própria e pode ser revogado sozinho.
_Avoid_: dispositivo (o termo **Dispositivo Físico** é dos discos), cliente

**Raiz Privada**:
**Raiz** marcada pelo usuário para nunca ser aberta fora do computador: seus **Arquivos** não aparecem na busca do app nem podem ser abertos por um **Aparelho Pareado**.
_Avoid_: pasta oculta, pasta secreta

**Busca do Acervo**:
A pesquisa de texto livre do app que cobre, de uma vez, os **Guardados**, os livros da **Biblioteca** e o nome e a pasta de todos os **Arquivos** fora de **Raízes Privadas**.
_Avoid_: pesquisa global, search
