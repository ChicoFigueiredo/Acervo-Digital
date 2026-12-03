"""Serviço de diarização do DAG (ADR 0015): separa as vozes de um áudio e devolve, por falante,
os trechos em que ele fala e a impressão de voz (embedding).

Contrato (o que `crates/dag-guardados/src/diarizador.rs` espera):

    POST /diarizar        multipart/form-data, campo `file` (áudio; mono 16 kHz em mp3 serve)
    -> 200 {"trechos":  [{"inicio": 0.4, "fim": 3.1, "falante": "SPEAKER_00"}, ...],
            "falantes": [{"id": "SPEAKER_00", "embedding": [0.01, -0.2, ...]}, ...]}
    GET  /saude           -> 200 {"ok": true}

O áudio é lido e decodificado na memória; nada é gravado em disco. Uma requisição por vez
(a GPU é compartilhada com a transcrição): as demais esperam na fila.

Variáveis de ambiente:
    HF_TOKEN          token do Hugging Face com o aceite dos termos dos modelos pyannote
    DIARIZACAO_MODELO modelo (padrão: pyannote/speaker-diarization-3.1)
    DIARIZACAO_DEVICE `cuda` (padrão se houver GPU) ou `cpu`
"""

from __future__ import annotations

import io
import os
import threading

import torch
import torchaudio
from fastapi import FastAPI, File, HTTPException, UploadFile
from pyannote.audio import Pipeline

MODELO = os.environ.get("DIARIZACAO_MODELO", "pyannote/speaker-diarization-3.1")
DEVICE = os.environ.get("DIARIZACAO_DEVICE", "cuda" if torch.cuda.is_available() else "cpu")
# Áudio acima disto (bytes) é recusado: o DAG já extrai mono 16 kHz, então 1 h ≈ 22 MiB em mp3 48k.
LIMITE_BYTES = 512 * 1024 * 1024

app = FastAPI(title="Diarização do DAG")
_pipeline: Pipeline | None = None
_trava = threading.Lock()


def pipeline() -> Pipeline:
    global _pipeline
    if _pipeline is None:
        p = Pipeline.from_pretrained(MODELO, use_auth_token=os.environ.get("HF_TOKEN"))
        if p is None:
            raise RuntimeError(
                f"não consegui carregar {MODELO}: confira o HF_TOKEN e o aceite dos termos do modelo"
            )
        _pipeline = p.to(torch.device(DEVICE))
    return _pipeline


@app.get("/saude")
def saude() -> dict:
    return {"ok": True, "modelo": MODELO, "device": DEVICE}


@app.post("/diarizar")
async def diarizar(file: UploadFile = File(...)) -> dict:
    dados = await file.read()
    if not dados:
        raise HTTPException(status_code=400, detail="áudio vazio")
    if len(dados) > LIMITE_BYTES:
        raise HTTPException(status_code=413, detail="áudio grande demais")
    try:
        forma_de_onda, taxa = torchaudio.load(io.BytesIO(dados))
    except Exception as e:  # formato que o torchaudio não abre
        raise HTTPException(status_code=415, detail=f"não consegui abrir o áudio: {e}") from e
    if forma_de_onda.shape[0] > 1:
        forma_de_onda = forma_de_onda.mean(dim=0, keepdim=True)

    with _trava:  # uma por vez: a GPU é dividida com a transcrição
        diarizacao, embeddings = pipeline()(
            {"waveform": forma_de_onda, "sample_rate": taxa}, return_embeddings=True
        )

    trechos = [
        {"inicio": round(t.start, 3), "fim": round(t.end, 3), "falante": falante}
        for t, _, falante in diarizacao.itertracks(yield_label=True)
    ]
    falantes = []
    for i, falante in enumerate(diarizacao.labels()):
        item: dict = {"id": falante}
        if embeddings is not None and i < len(embeddings):
            item["embedding"] = [float(x) for x in embeddings[i]]
        falantes.append(item)
    return {"trechos": trechos, "falantes": falantes}
