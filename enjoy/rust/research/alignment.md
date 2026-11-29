# Replacing echogarden word alignment in the Rust/Tauri port

Status: research only. Verified on this machine 2026-11-29: echogarden 2.3.5 (GPL-3.0) in `enjoy/node_modules/echogarden`, rapid-mlx on `localhost:15001`, espeak-ng 1.52.0 at `/opt/homebrew/bin/espeak-ng` (+ `libespeak-ng.dylib`).

## Recommendation

Port echogarden's `dtw` engine faithfully (option a): eSpeak-ng reference synthesis through `espeakng-sys` (raw FFI, because `espeak-rs` has no audio or event API), MFCC via `realfft`, windowed DTW, and the silence-trim step. About 600 lines of Rust, no model, no network, multilingual, deterministic. Hold it to the recorded echogarden output (section 5). Keep CTC alignment (option b) as a later English-only accuracy upgrade and as the replacement for the `whisper` fallback engine. Main risk: bundling a relocatable eSpeak-ng (dylib + `espeak-ng-data`) and matching the build echogarden ships (WASM `@echogarden/espeak-ng-emscripten` 0.3.3), because phoneme and pause differences move the reference timeline.

## 1. Inventory of echogarden use in `enjoy/src`

All main-process calls go through the wrapper `enjoy/src/main/echogarden.ts` (IPC `echogarden-*`, exposed in `src/preload.ts:558-595`). The wrapper also re-exports audio helpers.

| Echogarden function | Options actually used | Call site (file:line) | Feature |
|---|---|---|---|
| `align(audio, text, opts)` | `engine:"dtw"`, `language`, `crop:false`, `dtw.phoneAlignmentMethod:"dtw"` (inert: only read by `dtw-ra`, `Alignment.js:185`) | `src/main/learning-asr/alignment.ts:504` | Study-timeline word timings from ASR text. Primary path (per window, serialized by `enqueueAlignment`) |
| `align` | `engine:"whisper"`, `whisper.model: tiny.en or tiny` | `alignment.ts:527` | Fallback if DTW result is invalid |
| `align` | repair: `engine: dtw or whisper`, `crop:false`, on a padded sub-window | `alignment.ts:431` (`repairZeroDurationWords`) | Fix zero-duration words |
| `align` | `engine:"dtw"`, `crop:false`, `dtw.phoneAlignmentMethod:"dtw"` | `src/main/db/handlers/pronunciation-assessments-handler.ts:235` | Local pronunciation assessment; `align` injected into `assessLocally` (`src/main/pronunciation/local-assessment.ts:139,151`). Best effort: failure means empty timeline, only the pause penalty is lost |
| `align` | `engine:"dtw"`, `language`, `isolate` (crop defaults to **true**, so VAD `adaptive-gate` runs) | `src/renderer/hooks/use-transcribe.tsx:204` | Legacy renderer transcription: transcript without segments |
| `alignSegments(audio, segmentTimeline, opts)` | same as above | `use-transcribe.tsx:177` (IPC `echogarden-align-segments`, `echogarden.ts:263`) | Legacy: per-ASR-segment alignment, offsets added back (`Alignment.js:240`) |
| `wordTimelineToSegmentSentenceTimeline` | `language` short code | `echogarden.ts:285`, called from `use-transcribe.tsx:188` | Legacy: word to sentence timeline. Uses `cldr-segmentation` (`nlp/Segmentation.js:1`) |
| `recognize(file, opts)` | whisper / whisper.cpp engines, `executablePath` for macOS | `echogarden.ts:82`, `use-transcribe.tsx:461` | Legacy local STT. **Dead after the whisper.cpp drop**; replaced by the rapid-mlx provider (`src/main/learning-asr/providers.ts:725-775`) |
| `detectVoiceActivity` | `webrtc` (frame 30 ms) and `silero` (frame 90 ms), threshold 0.5 | `src/main/learning-asr/speech-coverage.ts:103-104` | "Has speech" and uncovered-speech gap checks (`hasDetectedSpeech`, `findUncoveredSpeech`; used from `ipc.ts:122`, `instrumental-coverage.ts`). **Needs a separate replacement** (silero ONNX via `ort`, webrtc via a VAD crate) |
| `ensureRawAudio`, `encodeRawAudioToWave`, `trimAudioStart/End`, `getRawAudioDuration` | 16 kHz mono; trim -50/-100 dB | `echogarden.ts:216-230`, `src/main/db/models/recording.ts:264-287`, `pronunciation-assessments-handler.ts:120` | Decode/transcode (shells out to ffmpeg, `codecs/FFMpegTranscoder.js:31`) and recording silence trim |
| `denoise` | none | exported at `echogarden.ts:146`, no caller found in `src` | Unused |
| `synthesize`, `detectLanguage` | none directly | no direct calls | `synthesize` is used **internally** by `dtw` (see section 2) |
| Types only | `TimelineEntry`, `AlignmentResult` | ~20 renderer files, `db/models/segment.ts:19`, `transcription.ts:17` | Data shape of stored timelines; keep it |

Facts that shape the port:
- The local ASR server returns segments only. I confirmed it: `timestamp_granularities[]=word` returns HTTP 400 `invalid_model_for_word_timestamps` ("requires a Whisper engine"); `segment` works (response has `segments[].start/end/text`). `providers.ts:766` already comments this. Only the nemotron model is loaded.
- The segments from nemotron can overlap (my 3.5 s clip: 0.32-1.20 and 1.12-3.44), so forced alignment must not trust segment edges.
- Windowed use (study path) feeds short windows, so DTW uses `high` granularity (see below).

## 2. Algorithm echogarden actually runs for `engine:"dtw"`

Entry: `dist/api/Alignment.js` `align()` (line 13), `case 'dtw'` at line 164. Defaults at line 259.

1. Decode and resample input to 16 kHz mono (`ensureRawAudio(.., 16000, 1)`, line 28). `isolate` would run source separation first (off in all main-process calls). If `crop` is true (default; used by the legacy renderer path only), a `adaptive-gate` VAD crops the audio and the timeline is mapped back afterwards (`convertCroppedToUncroppedTimeline`, line 222). The learning-asr path passes `crop:false`.
2. Choose granularity from source duration (`getDtwWindowGranularitiesAndDurations`, lines 60-160): <60 s `high`; <5 min `medium`; <30 min `low`; else two passes `xx-low` then `low`. The window duration is the sequence-2 search band (default derived from the same function; read lines 89-158 before porting, it expands to the whole audio for short inputs).
3. Build the reference: `createAlignmentReferenceUsingEspeak` (`dist/alignment/SpeechAlignment.js:399`) calls `synthesize(transcript, {engine:'espeak', language, espeak:{useKlatt:false, insertSeparators:false}})`:
   - `api/Synthesis.js:34-117` splits the text into paragraphs and sentences (`splitToSentences`, cldr), synthesizes per sentence and concatenates with pauses.
   - Voice from language (`en` becomes `en-us`; `en-gb` becomes `en-gb-x-rp`), rate `speed*150` = **150 wpm** (`Synthesis.js:359`), pitch `1*50`, pitch range `1*50`.
   - `synthesis/EspeakTTS.js:16 preprocessAndSynthesize`: split to words (`splitToWords`), merge repeated non-words, normalize numbers/symbols (`getNormalizedFragmentsForSpeech`), optional lexicon substitutions as `[[kirshenbaum]]`, then `synthesizeFragments` (line 104) which feeds SSML `<mark name="s-i"/>word<mark name="e-i"/>` and builds the word/token/phoneme timeline from eSpeak events (`mark`, `word`, `phoneme`, `audio_position` in ms). Words ending in `.` get an extra ` ()`.
   - Back in `createAlignmentReferenceUsingEspeak`: flatten to word entries, **Speex-resample to 16 kHz** (`dsp/SpeexResampler.js`, quality 0), downmix and **normalize peak to -3 dB** (`downmixToMonoAndNormalize`).
4. MFCC (`dist/dsp/MFCC.js`), applied to both reference and source with options from `getMfccOptionsForGranularity` (`SpeechAlignment.js:448`) plus `zeroFirstCoefficient:true`:
   - 16 kHz, pre-emphasis 0.97, Hann window, 40 mel filters 133.3333-6855.4976 Hz (`dsp/MelSpectogram.js`), 13 coefficients, DCT-II orthonormal times 2 "to match librosa" (`melSpectrumToMFCC`), log via `powerToDecibels`, no liftering, no normalization, coefficient 0 zeroed.
   - `high`: window 25 ms, hop 10 ms, FFT 512. `medium`: 50/20 ms, 1024. `low`: 100/40 ms, 2048. `x-low`: 200/80, 4096. `xx-low`: 400/160, 8192.
5. DTW (`alignment/DTWMfccSequenceAlignment.js`, `DTWSequenceAlignmentWindowed.js`): sequence 1 = reference frames (columns), sequence 2 = source frames (rows, banded window of `windowMaxLength` rows centered at `floor(col/ncols*len2)` or at the previous pass's centers). Cost = Euclidean distance (13-dim specialization). Steps: up, left, up-left with **equal weight, no slope penalty**; ties prefer up, then left, then diagonal (`minimumOf3`/`argIndexOfMinimumOf3`). If a window jump leaves no finite neighbor, the cumulative cost restarts from 0 and traceback moves up, else left. Costs are `Float32`. Backtrace from the bottom-right to (0,0).
6. Path to times (`SpeechAlignment.js:420 compactPath`, `241 getMappedTimelineEntry`): compact the path to, per reference frame, the first/last matching source frame. For each reference word/token/phone: `startFrame=floor(t_start*fps)`, `endFrame=floor(t_end*fps)`, both mapped with the `first` entry; convert to samples with `floor(sr/fps)` per frame; then **trim silence** at both ends of that sample range using a -40 dB amplitude threshold (`getStartingSilentSampleCount`/`getEndingSilentSampleCount`, `audio/AudioUtilities.js:35-58`).
7. Post: `addWordTextOffsetsToTimeline`, then sentence/segment timeline (`wordTimelineToSegmentSentenceTimeline`). The app mostly consumes `wordTimeline` (`alignment.ts` uses `.wordTimeline`).

The `whisper` fallback engine (`recognition/WhisperSTT.js:54 align`) runs Whisper tiny(.en) on `onnxruntime-node` and derives word times from cross-attention DTW. It has no direct Rust twin, see option (d).

## 3. Rust options

Crate data from the crates.io API on 2026-11-29. docs.rs pages cited.

### (a) Faithful port of the DTW path (recommended)

| Piece | Crate | Notes |
|---|---|---|
| eSpeak-ng synthesis with events | `espeakng-sys` 0.3.0 (raw FFI; docs.rs/espeakng-sys/0.3.0/espeakng_sys/fn.espeak_SetSynthCallback.html) | Exposes `espeak_Synth`, `espeak_SetSynthCallback`, `espeak_EVENT` (mark/word/phoneme, `audio_position`). The callback is what the timeline needs. Last release 2025-05, ~20k downloads, thin bindgen layer |
| (rejected) | `espeak-rs` 0.2.0 (MIT wrapper) | Source inspection (`src/lib.rs`): only `text_to_phonemes`. No audio, no events, cannot build the reference |
| (rejected) | `espeakng` 0.2.0 (2023) | Safe wrapper over the same sys crate, unmaintained |
| Call the installed Homebrew lib | link `libespeak-ng` | Fine for dev; **not shippable**. Bundle the dylib + `espeak-ng-data` (or build static) in the Tauri app. A CLI fallback (`espeak-ng -w`, `--pho`, events not exposed) cannot give mark events, so use the library |
| FFT/mel/DCT | `realfft` 3.5.1 / `rustfft` 6.4.1 (MIT OR Apache-2.0) | Hand-write mel filterbank + DCT (30 lines) to copy echogarden exactly. The `mfcc` crate 0.1.0 (2019) and `aus` 0.1.8 use different filter definitions, would not match |
| Resample | `rubato` 5.1.0 | Echogarden uses Speex quality 0; differences are sub-sample and below the 10 ms frame grid, but see tolerance |
| DTW | write it (about 120 lines, the banded loop above) | The `dtw` crate 0.1.0 (2025, 1.3k downloads) has no band-center/tie-order control, do not use |
| Decode | `symphonia` 0.6.1 or ffmpeg | Replaces `ensureRawAudio` |

- Accuracy vs current: identical algorithm and inputs, so differences come only from the eSpeak build (WASM `espeak-ng-emscripten` 0.3.3 vs the native 1.52.x we link), the resampler, and float order. DTW against a synthetic voice is itself coarse (typically tens of ms, sometimes 100+ ms at pauses), but that is the baseline we must reproduce, not beat.
- Model size: none. eSpeak data about 20 MB for all languages (can ship only needed `*_dict`).
- Speed: the sample run took 536 ms wall for a 3.5 s clip including Node start-up. A Rust version should be well under 100 ms for 30 s windows (band-limited O(N*W) with W frames). On Apple Silicon this is CPU-trivial.
- License: eSpeak-ng GPL-3.0 (statically or dynamically linked into the binary), same as echogarden. The repo `LICENSE` is GPL-3.0 (`enjoy/package.json` says MIT, an existing inconsistency; resolve before shipping binaries).
- Maturity: algorithm proven in production here; the unproven bit is the eSpeak callback FFI (single-threaded global state, needs a mutex).

### (b) CTC forced alignment with wav2vec2/MMS ONNX via `ort`

- `ort` 2.0.0-rc.15 (2026-10-19, MIT OR Apache-2.0, 28M downloads; docs.rs/ort/2.0.0-rc.15). Supports the CoreML execution provider. Still a release candidate.
- Algorithm: run the CTC model, take log-softmax emissions, Viterbi/trellis over the transcript's character tokens (torchaudio `forced_align` style, ~100 lines; blank-aware), merge to words. Frame stride 20 ms.
- Models: torchaudio `MMS_FA` (wav2vec2 300M, ~1,200 MB fp32, ~300 MB int8, 1,100+ languages, **CC-BY-NC 4.0**, a licensing blocker for anything commercial) or `wav2vec2-base-960h` (95M, ~360 MB fp32, Apache-2.0, English only, 20 ms frames).
- Accuracy: usually better than eSpeak-DTW on clean and noisy speech (real acoustic model, text-aware), but boundaries are 20 ms-quantized and CTC word edges are "peaky" (starts/ends biased toward the emitting frame), so they will differ from echogarden by 50-150 ms per word on a systematic basis. This is a behavior change, not equivalence.
- Speed: 300M model on CoreML/CPU roughly 0.05-0.2x real time on M-series (estimate, not measured here).
- Needs a model download flow and text normalization/romanization (uroman) for non-Latin scripts.
- Maturity: well known method; no ready Rust crate found (`ctc-forced-aligner` and `fastdtw` not on crates.io), so we write it.

### (c) Word timestamps from the ASR server

Not available for the current model: measured HTTP 400 above. It only works with a Whisper engine in rapid-mlx (e.g. `whisper-large-v3(-turbo)`, per the server's own error message); none is loaded (`/v1/models` lists only nemotron). That would add a ~1.5-3 GB model and, more importantly, the transcript would come from Whisper, not nemotron, and Whisper's word times (cross-attention DTW) are typically ±100 ms or worse. It also adds a hard runtime dependency on a local server for something that should be offline. Reject as the primary path.

### (d) `whisper-rs` word timestamps

`whisper-rs` 0.16.0 (2026-03-12, Unlicense; bindings to whisper.cpp; docs.rs/whisper-rs/0.16.0/whisper_rs/struct.FullParams.html). `FullParams` has `set_token_timestamps`, `set_split_on_word`, `set_max_len`, `set_thold_pt` for token/word times. It **transcribes**; it cannot force-align a given transcript. Word times come from token-probability timestamps (coarse, often 100+ ms off, unstable on short windows). The user dropped whisper.cpp, and the repo's current fallback is echogarden-whisper (cross-attention DTW) which is a different algorithm. Not suitable to reproduce either engine.

### Comparison

| | Matches current output | Model | Speed (M-series) | License | Maturity / effort |
|---|---|---|---|---|---|
| a. DTW port | Yes, same algorithm | 0 (eSpeak data ~20 MB) | fast, CPU | GPL-3.0 (matches repo) | Medium effort, low algorithm risk, FFI + bundling risk |
| b. CTC | No, different bias | 95-300 MB (+ weights license: MMS is NC) | fast with CoreML | Apache-2.0 (w2v2-base) / CC-BY-NC (MMS) | Higher effort, better raw accuracy, behavior change |
| c. Server words | No | 1.5-3 GB Whisper | server-bound | n/a | Cheap but wrong transcript source and wrong accuracy |
| d. whisper-rs | No | 75-1500 MB | fast | Unlicense (+ whisper.cpp MIT) | Cannot align given text |

## 4. What the port must replace beyond `align`

1. `wordTimelineToSegmentSentenceTimeline` (`cldr-segmentation`): use `unicode-segmentation` (UAX #29 sentences) or ICU4X `icu_segmenter`; sentence boundaries may differ slightly from CLDR rules, so compare on the recorded transcripts. Only the legacy renderer path needs it (`media-*` features that read `Transcription.result.timeline`).
2. `detectVoiceActivity` (webrtc + silero) for speech-coverage checks: separate task. Silero ONNX through `ort` is the natural fit.
3. Decode/trim helpers: `symphonia` or the ffmpeg already in the app.
4. Drop: `recognize` (whisper), `denoise`, `isolate`, `crop` (VAD cropping), and the `whisper` alignment engine, after confirming the repair loop (`alignment.ts:374-445`) still copes without a second engine. If a second engine is wanted, use (b) for English.

## 5. How to prove equivalence

Baseline recorder (Node, run once per clip, JSON committed under `enjoy/rust/fixtures/alignment/`): call `Echogarden.align(wavPath, transcript, {language, crop:false, engine:"dtw", dtw:{phoneAlignmentMethod:"dtw"}})` exactly as `alignment.ts:504` does, storing `wordTimeline` (text, startTime, endTime) plus the 16 kHz mono WAV and the transcript. A working invocation (3.5 s clip, 536 ms) is a 6-line script using `echogarden/dist/api/API.js`. Example captured baseline for `~/Documents/EnjoyLibrary/local/speeches/e2b2937f...mp3` (transcript "Good morning. Let us practice speaking English together."):

```
Good 0.324-0.470, morning 0.470-0.880, Let 1.187-1.280, us 1.280-1.425,
practice 1.478-1.870, speaking 1.870-2.120, English 2.160-2.549, together 2.575-2.999
```

Clips available (read only): `local/speeches/*.mp3` (one 3.5 s TTS clip) and `local/videos/885cbbb1...compressed.mp4` (36 MB; cut several 10-30 s windows with different content: clean speech, music under speech, a long pause, numbers/abbreviations in the text). `audios/` and `recordings/` are currently empty. For the pronunciation path, record the user's own short clips later (and reuse the real ASR text from the rapid-mlx server, including its overlapping segments).

Minimum set: 8-10 windows, 5-30 s each, covering `high` granularity (the study path); add one 60-90 s window to exercise `medium` (20 ms hop); add one with digits ("2024", "$5") and one in a second language (e.g. `th` if Thai is a target, since eSpeak voices differ).

Tolerances:
- Port vs echogarden, same transcript and audio: per word `|start_rust - start_js|` and `|end_rust - end_js|` **<= 50 ms for every word**, **p95 <= 20 ms**, median <= 10 ms. With a 10 ms hop, differences of one frame (10 ms) are expected from the resampler/eSpeak build; two or more frames on many words signals a real bug (wrong rate, normalization, window, trim).
- Structure: same number of words, same word text/order, no zero-duration words that echogarden did not produce, monotonic non-overlapping times.
- Pronunciation path: recompute `local-assessment.ts` scores on the recorded timelines; require overall score within ±1 point and identical pause-penalty flags.
- Intermediate checks make failures diagnosable: dump and diff (1) the eSpeak reference WAV duration and per-word times (<= 5 ms, otherwise the eSpeak build/rate/preprocessing differs), (2) MFCC matrix (max abs diff < 1e-3 on a fixed WAV), (3) DTW path (identical for the same MFCC input), then (4) final times.
- Run once on the final Rust build as a regression test in CI (fixtures are small JSON + short WAVs).

Not verified here: eSpeak 1.52.0 native versus the emscripten 0.3.3 build's output on these clips (the key risk, test first by comparing reference word times), CoreML speed for the CTC models, and whether `espeakng-sys` builds cleanly against the Homebrew library on this machine.
