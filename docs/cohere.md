# Cohere Transcribe 2

Meetily runs Cohere's open-weight **Cohere Transcribe 2** (2B) and **Cohere Transcribe 2 Nano** (450M) models locally with the native [CrispASR](https://github.com/CrispStrobe/CrispASR) runtime (`cohere_v2` backend). No Python is required.

## Models

Users choose one of three Apache-2.0 GGUF conversions pinned to fixed revisions:

| Model | Source | Download size | Memory |
|---|---|---|---|
| Cohere Transcribe 2 Nano · Q8_0 | [`cstr/cohere-transcribe-2.0-nano-GGUF`](https://huggingface.co/cstr/cohere-transcribe-2.0-nano-GGUF/tree/e6ea048e799a67d0d41085ccb48d72f34a6aaecb) | ~524 MB (with runtime) | ~1 GB |
| Cohere Transcribe 2 · Q5_K | [`cstr/cohere-transcribe-2.0-GGUF`](https://huggingface.co/cstr/cohere-transcribe-2.0-GGUF/tree/22225efed010d41d55c7b6e188111088fab07be4) | ~1.5 GB (with runtime) | ~2 GB |
| Cohere Transcribe 2 · Q8_0 | [`cstr/cohere-transcribe-2.0-GGUF`](https://huggingface.co/cstr/cohere-transcribe-2.0-GGUF/tree/22225efed010d41d55c7b6e188111088fab07be4) | ~2.3 GB (with runtime) | ~3 GB |

## Runtime

The runtime is CrispASR [v0.8.59](https://github.com/CrispStrobe/CrispASR/releases/tag/v0.8.59) (MIT), downloaded on demand for the current platform (macOS arm64/x86_64, Linux x86_64/arm64, Windows x86_64) and checked against its pinned size and SHA-256. Apple Silicon builds use Metal acceleration.

## Download

The Download button fetches the CrispASR runtime archive and the selected GGUF file into Meetily's owned model folder (`models/cohere`). Files are hashed as they download and are moved into place only when size and SHA-256 match. Interrupted downloads keep `.part` files and resume with HTTP range requests. Deleting one model keeps the shared runtime while another Cohere model remains installed; deleting the last model removes `models/cohere`.

## Transcription

Meetily starts `crispasr --server --backend cohere_v2` on a free loopback port (`127.0.0.1`) with a random API key in `CRISPASR_API_KEYS` and stops it when transcription finishes.

- Live recording and audio import request `response_format=json` so CrispASR skips the word-timestamp heads for faster decoding.
- Enhance requests `response_format=verbose_json` to receive Cohere Transcribe 2's native 10 ms word timestamps, which group into sentence rows and align with Meetily's speaker labels when enabled.
- Supported languages: Arabic (`ar`), Chinese (`zh`), Dutch (`nl`), English (`en`), French (`fr`), German (`de`), Greek (`el`), Italian (`it`), Japanese (`ja`), Korean (`ko`), Polish (`pl`), Portuguese (`pt`), Spanish (`es`), and Vietnamese (`vi`), plus native automatic language detection (`auto`).

The server log is written to `models/cohere/server.log`.
