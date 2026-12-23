"""ASR playback check for the ZONOS real-model CLI e2e (no network access).

Usage:
    python scripts/zonos-asr.py --cases cases.json --whisper-dir PATH --out report.json

`cases.json` is a list of `{label, lang, audio, expected_text}` entries. The local
faster-whisper `small` model is loaded with `local_files_only=True` so a missing cache
fails instead of downloading. Chinese cases report CER (character edit rate), English
cases report WER (word edit rate), matching `zonos3-mini-test/scripts/analyze_audio.py`.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
import time
import wave
from pathlib import Path

import numpy as np


def levenshtein(a: list[str], b: list[str]) -> int:
    if len(a) < len(b):
        a, b = b, a
    prev = list(range(len(b) + 1))
    for i, x in enumerate(a, 1):
        cur = [i]
        for j, y in enumerate(b, 1):
            cur.append(min(prev[j] + 1, cur[-1] + 1, prev[j - 1] + (x != y)))
        prev = cur
    return prev[-1]


def norm_words(text: str) -> list[str]:
    text = text.lower()
    text = re.sub(r"[^\w\u4e00-\u9fff']+", " ", text)
    return text.split()


def norm_chars(text: str) -> list[str]:
    text = text.lower()
    return [c for c in re.sub(r"[^\w\u4e00-\u9fff]+", "", text)]


def read_wav(path: Path) -> tuple[np.ndarray, int, int, int, dict]:
    with wave.open(str(path), "rb") as w:
        sr = w.getframerate()
        channels = w.getnchannels()
        width = w.getsampwidth()
        frames = w.getnframes()
        raw = w.readframes(frames)
    if width != 2:
        raise ValueError(f"{path}: expected 16-bit PCM WAV, got {width * 8}-bit")
    pcm = np.frombuffer(raw, dtype="<i2").astype(np.float32) / 32768.0
    if channels > 1:
        pcm = pcm.reshape(-1, channels).mean(axis=1)
    dur = len(pcm) / sr if sr else 0.0
    peak = float(np.max(np.abs(pcm))) if pcm.size else 0.0
    rms = float(np.sqrt(np.mean(pcm**2))) if pcm.size else 0.0
    frame_len = max(1, int(sr * 0.02))
    n = len(pcm) // frame_len
    if n:
        frms = np.sqrt(np.mean(pcm[: n * frame_len].reshape(n, frame_len) ** 2, axis=1))
        silence_ratio = float(np.mean(frms < 10 ** (-50 / 20)))
    else:
        silence_ratio = 1.0
    clipping = float(np.mean(np.abs(pcm) >= 0.999)) if pcm.size else 0.0
    metrics = {
        "sample_rate": int(sr),
        "channels": int(channels),
        "bits_per_sample": int(width * 8),
        "duration_s": round(dur, 3),
        "peak_dbfs": round(20 * np.log10(max(peak, 1e-9)), 2),
        "rms_dbfs": round(20 * np.log10(max(rms, 1e-9)), 2),
        "silence_ratio": round(silence_ratio, 3),
        "clipping_ratio": round(clipping, 5),
        "non_empty": bool(peak > 0.01 and dur > 0.2),
    }
    return pcm, sr, channels, width * 8, metrics


def resample_16k(audio: np.ndarray, sr: int) -> np.ndarray:
    if sr == 16000 or len(audio) == 0:
        return audio.astype(np.float32)
    n_out = int(round(len(audio) * 16000 / sr))
    return np.interp(
        np.linspace(0, len(audio) - 1, n_out), np.arange(len(audio)), audio
    ).astype(np.float32)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--cases", required=True)
    ap.add_argument("--whisper-dir", required=True)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    cases = json.loads(Path(args.cases).read_text(encoding="utf-8"))
    from faster_whisper import WhisperModel

    t0 = time.time()
    model = WhisperModel(
        "small",
        device="cpu",
        compute_type="int8",
        download_root=args.whisper_dir,
        local_files_only=True,
    )
    load_seconds = time.time() - t0
    print(f"[asr] loaded faster-whisper small in {load_seconds:.1f}s", flush=True)

    results = []
    for case in cases:
        wav_path = Path(case["audio"])
        pcm, sr, channels, bits, metrics = read_wav(wav_path)
        audio16 = resample_16k(pcm, sr)
        t0 = time.time()
        segments, info = model.transcribe(
            audio16, beam_size=5, language=case["lang"], vad_filter=False
        )
        hyp = "".join(seg.text for seg in segments).strip()
        asr_seconds = time.time() - t0

        expected = case["expected_text"]
        if case["lang"] == "zh":
            ref, h = norm_chars(expected), norm_chars(hyp)
            metric = "CER"
        else:
            ref, h = norm_words(expected), norm_words(hyp)
            metric = "WER"
        ed = levenshtein(ref, h)
        entry = {
            "label": case["label"],
            "path": str(wav_path),
            **metrics,
            "asr_seconds": round(asr_seconds, 2),
            "asr_language": info.language,
            "asr_text": hyp,
            "metric": metric,
            "edit_distance": ed,
            "ref_len": len(ref),
            "hyp_len": len(h),
            "error_rate": round(ed / max(1, len(ref)), 4),
        }
        results.append(entry)
        print(
            f"[asr] {case['label']}: {metric}={entry['error_rate']:.2%} "
            f"({ed}/{len(ref)}) audio={metrics['sample_rate']}Hz/{channels}ch "
            f"dur={metrics['duration_s']}s asr={asr_seconds:.1f}s",
            flush=True,
        )

    report = {
        "model": {
            "name": "faster-whisper small",
            "device": "cpu",
            "compute_type": "int8",
            "download_root": args.whisper_dir,
            "local_files_only": True,
            "load_seconds": round(load_seconds, 2),
        },
        "cases": results,
    }
    Path(args.out).write_text(
        json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
