# Serviço de diarização do DAG (ADR 0015) para a GPU do cerebro.
#   docker build -t dag-diarizacao deploy/diarizacao
#   docker run -d --name dag-diarizacao --gpus all --restart unless-stopped \
#       -e HF_TOKEN=... -p 127.0.0.1:8001:8001 -v dag-diarizacao-modelos:/raiz/.cache dag-diarizacao
FROM pytorch/pytorch:2.5.1-cuda12.4-cudnn9-runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ffmpeg libsndfile1 \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /app
COPY requirements.txt .
# torch e torchaudio já vêm na imagem base.
RUN grep -v '^torch' requirements.txt > /tmp/req.txt && pip install --no-cache-dir -r /tmp/req.txt

COPY servidor.py .
ENV HF_HOME=/raiz/.cache/huggingface
EXPOSE 8001
# Só em 127.0.0.1 do host (a publicação da porta acima): o serviço não tem autenticação.
CMD ["uvicorn", "servidor:app", "--host", "0.0.0.0", "--port", "8001"]
