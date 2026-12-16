# Serviço de diarização (Falantes)

Separa as vozes de um áudio para o DAG (ADR 0015). Roda na GPU do cerebro, ao lado do serviço
de Transcrição (speaches em `127.0.0.1:8000`), e fala só com o agente do DAG, por HTTP local.

## O que ele faz

`POST /diarizar` recebe o áudio (campo `file`, multipart) e devolve, por falante, os trechos em
que fala e a **impressão de voz** (embedding). O DAG junta isso à Transcrição: cada trecho
ganha "Falante 1", "Falante 2"..., e a voz de cada Falante nomeado serve para propor
**Falantes Sugeridos** em outros Guardados.

```json
{"trechos":  [{"inicio": 0.4, "fim": 3.1, "falante": "SPEAKER_00"}],
 "falantes": [{"id": "SPEAKER_00", "embedding": [0.01, -0.2]}]}
```

O áudio é decodificado na memória; nada é gravado em disco. `GET /saude` responde `{"ok": true}`.

## Subir

1. Crie um token no Hugging Face e aceite os termos de uso dos modelos
   `pyannote/speaker-diarization-3.1` e `pyannote/segmentation-3.0`.
2. Construa e rode (precisa do NVIDIA Container Toolkit):

   ```sh
   docker build -t dag-diarizacao deploy/diarizacao
   docker run -d --name dag-diarizacao --gpus all --restart unless-stopped \
       -e HF_TOKEN=hf_xxx -p 127.0.0.1:8001:8001 \
       -v dag-diarizacao-modelos:/raiz/.cache dag-diarizacao
   curl http://127.0.0.1:8001/saude
   ```

   A porta fica só em `127.0.0.1`: o serviço **não tem autenticação**. Sem Docker:
   `pip install -r requirements.txt && uvicorn servidor:app --host 127.0.0.1 --port 8001`.
3. Aponte o DAG para ele (e, de preferência, configure o ffmpeg para o DAG enviar só o áudio):

   ```sh
   dag guardados config --diarizacao-url http://127.0.0.1:8001 --ffmpeg ffmpeg
   ```

   Sem `diarizacao_url` o estágio dos Falantes fica parado, sem erro. O limiar de semelhança
   dos Falantes Sugeridos é `diarizacao_limiar` (padrão 0,70; suba para sugerir menos).

## Notas

- Uma requisição por vez; as outras esperam. A Autopausa Térmica e a Chave dos Guardados do DAG
  controlam *quando* o DAG chama o serviço, não o serviço em si.
- O primeiro pedido baixa os modelos (alguns centenas de MiB) para o volume `dag-diarizacao-modelos`.
- Para trocar o modelo: `-e DIARIZACAO_MODELO=...`. O embedding pode ter outra dimensão; o DAG
  compara só vetores do mesmo tamanho.
