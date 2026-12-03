# Guardados: Captura da Página, Falantes e login pelo navegador da Bancada

Decidido em 03/12/2026, a pedido do usuário. Amplia os ADRs 0010 e 0011.

**Problema.** Hoje o Guardado guarda título, Autor, duração, data, a mídia e a Transcrição. O usuário quer o máximo de metadados para buscar: quem publicou, quem fala, descrição, hashtags. Posts sem vídeo (foto, texto, notícia) ficam só com o link, a página de origem pode sumir, e os cookies do Instagram e do Facebook vencem e precisam ser exportados à mão para o cofre.

**Decisão.**
- **Guardado de link ou de arquivo.** Além de link, o Guardado pode nascer de um arquivo enviado pelo Hub (foto, PDF ou vídeo). O arquivo é gravado na subpasta do Guardado, na Pasta dos Guardados, como a mídia baixada.
- **Captura da Página sempre.** Todo link é aberto pelo `bancada-navegador` (Chrome por CDP com perfil próprio no cerebro) e o DAG guarda imagem da tela, texto, comentários visíveis e fotos, na subpasta do Guardado.
- **Login no perfil do navegador.** O usuário entra uma vez no Instagram e no Facebook no perfil do navegador do DAG; o yt-dlp passa a usar esse login. O cofre de cookies exportados fica como reserva.
- **Metadados completos.** Tudo o que o `info.json` e a Captura trazem vai para o Catálogo e para o índice de texto: Autor (nome, @, canal), descrição, hashtags, datas, números, legendas.
- **Falantes.** A Transcrição passa por separação de vozes na GPU do cerebro; cada trecho pertence a um Falante que o usuário pode nomear. A impressão de voz de cada Falante nomeado gera **Falantes Sugeridos** em outros Guardados, que só valem depois de aceitos.

**Consequências.** Mais trabalho na GPU por Guardado (separação de vozes) e mais disco por Guardado (Captura). O navegador do DAG precisa de sessão gráfica no cerebro para o login inicial. Um alerta continua avisando quando o login vence.

**Alternativas rejeitadas.** Capturar só posts sem vídeo (perde o contexto do vídeo quando a página some); manter só cookies exportados (vencem e exigem trabalho manual); Falantes nomeados só por vídeo (não permite buscar o que uma pessoa falou em todo o acervo).
