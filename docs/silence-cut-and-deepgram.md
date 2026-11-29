# Silence Cut and Deepgram captions — implementation note

Status: **source implemented, not compiled or tested in this environment**. This file records what
is implemented, what is deliberately not implemented, and exactly which verification was possible.
Nothing here claims a working Android build: no Rust toolchain, Android SDK/NDK, Gradle, or FFmpeg
was available in the session that wrote these files.

## Scope and constraints found in this checkout

- Workspace: Rust 2024, `rust-version = 1.95`, pinned toolchain 1.99.0; `unsafe_code = "forbid"`.
- Canonical media time: `filmcraft_time::Tick` (254,016,000,000 ticks/s). Speech samples use
  the exact `TICKS_PER_SAMPLE` conversion in `filmcraft-speech`.
- Speech: `Transcriber::transcribe(&[f32] mono 16 kHz, &Options, progress) -> Transcript`.
  The Android caption path loads Whisper directly in `apps/filmcraft-android/src/speech.rs`; it now
  asks a small `transcriber()` function which selects local Whisper or opt-in Deepgram.
- Edits: `Session::edit_sequence` groups the compound cut into one undo step; `filmcraft_edit`
  supplies `razor` and `extract`.
- No `AGENTS.md` exists in this checkout despite references to it.
- No FFmpeg/FFprobe is linked or shipped. `crates/testkit` describes FFmpeg as an external test
  oracle only. There is no Android NDK here, no vendored native FFmpeg build, and no reviewed
  LGPL/GPL build configuration to ship.

## Feature A — Silence Cut

### Backend decision (honest limitation)

FFmpeg's `silencedetect` is the requested primary backend, but a *compliant Android integration*
cannot be produced in this checkout: there is no NDK, no FFmpeg native build, no ABI packaging
pipeline for a new native library, and no verified licence/source-relinking bundle. Adding an
unreviewed prebuilt binary would violate the project's licence rules.

Therefore the detector is implemented as an explicitly named **`pcm-rms` fallback** behind the
`SilenceBackend` trait. The trait is the seam where a future, properly licensed
`ffmpeg-silencedetect` backend can be added. The UI displays the exact backend name returned by the
analysis (`pcm-rms` today). No code or documentation claims FFmpeg is used.

### Detection

- `crates/speech/src/silence.rs`: `SilenceConfig`, `SilenceRegion`, `SilenceBackend`,
  `PcmRmsBackend`, `detect_levels`, `detect_levels_at`, input validation and cancellation.
- 10 ms RMS frames in dBFS, configurable threshold, minimum silence length, retained padding on
  both sides, minimum kept total, and minimum audible segment. Bounds are converted from sample
  indices to `Tick`s with `Tick::from_units`, so the renderer's actual sample rate is handled
  without resampling.
- `vad::frame_db_at` measures frames at any sample rate; the phone reader collects these frames in
  bounded chunks (≤ `Renderer::mix`'s window), so a long timeline does not require holding all
  decoded audio in memory.

### Application

- `apps/filmcraft-android/src/silence.rs`: a background job analyses the mixed timeline sound and
  reports progress; the returned regions are shown for review.
- `apply_silence_cuts` snaps bounds to frames, splits and extracts every unlocked video and audio
  track inside one `edit_sequence("Silence Cut", …)`, so a single Undo restores the timeline.
  Cuts are applied from the end backwards so closing a gap cannot move an earlier range.
- Kotlin `SilencePanel` exposes the level, shortest silence and padding, shows progress, the
  proposed count/length, the backend name, then a separate **Remove silence** button. Nothing is
  removed until that button is pressed.

## Feature B — Deepgram auto captions

- New `crates/speech/src/deepgram.rs`, feature-gated by `cloud = ["download"]`, implements the
  existing `Transcriber` trait. Local Whisper remains the default.
- `POST https://api.deepgram.com/v1/listen` with `Authorization: Token <user credential>` and a
  **valid WAV** payload built from mono 16 kHz f32 samples (16-bit PCM). Raw PCM is never labelled
  as WAV. Audio is sent in ≤ 60 s chunks; offsets keep word times correct.
- Query: `model=nova-3`, `smart_format=true`, optional `language` (including `ar-IQ`),
  optional `diarize=true`. Verified against Deepgram's official pre-recorded-audio documentation
  on 2026-11-28.
- Response words (`word`, `punctuated_word`, `start`, `end`, `confidence`, `speaker`) map into
  `filmcraft_project::Word` with exact `sample_tick` conversions and chunk offsets.
- Cloud use is opt-in: the user selects **Deepgram (cloud)** in the Captions panel and then
  confirms a dialog for every job. The credential is a password-masked field kept only in the
  panel's in-memory state while it is open. It is **not** written to `SharedPreferences`, project
  files or source, and is not logged by this code. No hidden upload happens: constructing the
  transcriber only validates the key; the request occurs in `transcribe`.
- Local Whisper stays local; its language codes are lowercased, while Deepgram keeps regional tags
  such as `ar-IQ` verbatim.
- Automated tests use fixture JSON only. No live API call is part of the test suite.

## Files touched

- `crates/speech/src/silence.rs`, `crates/speech/src/deepgram.rs`, `crates/speech/src/lib.rs`,
  `crates/speech/src/vad.rs`, `crates/speech/Cargo.toml`.
- `apps/filmcraft-android/src/silence.rs`, `apps/filmcraft-android/src/speech.rs`,
  `apps/filmcraft-android/src/lib.rs`, `apps/filmcraft-android/src/render.rs`,
  `apps/filmcraft-android/src/tests.rs`, `apps/filmcraft-android/Cargo.toml`.
- Kotlin: `EditorController.kt`, `Toolbar.kt`, `Panels.kt`, `SpeechPanels.kt`, and the new
  `SilencePanel.kt`. No generated UniFFI binding was edited by hand.
- This file.

## Verification log

Commands that actually ran in this session:

- [x] `git clone https://github.com/artcraft-android/filmcraft-android.git …` — succeeded; target
  folder did not exist beforehand; no existing file was deleted or replaced.
- [x] `git status --short`, `git rev-parse HEAD`, `git fsck` — clean tree at `c41b584`; no object
  errors.
- [x] `git diff --check` — no whitespace errors in the current patch.
- [x] Read the supplied agent prompt and the official Deepgram/ureq documentation — done.
- [x] Independent source/API review of the uncommitted diff — no definite compile/API mismatches found.
- [x] Rust installation attempts in this session — the default mirror gave a GPG signature error;
  the clean mirror timed out after 600 s and again after 1,200 s while downloading 132 MB. The user
  then installed Rust locally; `cargo 1.100.0`, `rustc 1.100.0` and `clippy 0.1.100` are available.
- [x] `cargo fmt --all -- --check` — first reported formatting differences in the new/edited Rust
  files; `cargo fmt --all` was applied and the check now passes.
- [x] `cargo check -p filmcraft-speech --features whisper,cloud --offline` — passed after the pinned
  git dependency was cached locally. An early attempt was stopped while `storytold/craft-libs`
  transferred 0 bytes for 30 s; it was rerun successfully once the cache was warm.
- [ ] `cargo test -p filmcraft-speech --features whisper,cloud` and `cargo test -p filmcraft-android`
  — not run locally. CI compiled the release target instead; unit-test results are not claimed.
- [ ] `cargo clippy` on touched packages — not run locally.
- [x] Published to `https://github.com/worldnewsportal/filmcraft-android` on branch `main`; final
  code commit `ef59d7e`, with tag `v0.0.2-beta` corrected to point to it.
- [x] GitHub Actions release build succeeded at
  https://github.com/worldnewsportal/filmcraft-android/actions/runs/46186529353. Earlier runs
  exposed a Rust move-after-use error and Kotlin smart-cast errors; both were fixed and pushed.
- [x] The successful run uploaded an **unsigned** `release-apk` artifact (16,412,927 bytes). This was
  a manual `workflow_dispatch` dry run, so no GitHub Release was created. Android rejects this APK
  with `App not installed as package appears to be invalid.` — it is not the file to install.
- [x] Added `.github/workflows/debug-apk.yml` and ran it at
  https://github.com/worldnewsportal/filmcraft-android/actions/runs/46287666432. It succeeded and
  uploaded a **debug-signed, installable** `debug-apk` artifact (26,045,864 bytes). It uses the
  `.debug` application id, so it can be installed beside a release build.
- [ ] Signed release: the new repository has none of `FILMCRAFT_KEYSTORE_BASE64`,
  `FILMCRAFT_KEYSTORE_PASSWORD`, `FILMCRAFT_KEY_ALIAS` or `FILMCRAFT_KEY_PASSWORD`. The tagged run
  was canceled rather than left to fail at the release-key step. Add those four secrets, then rerun
  the `v0.0.2-beta` workflow to get a signed draft release.
- [x] No local Gradle/APK build was attempted; the APK was built by GitHub Actions.
- [ ] On-device playback/export and live Deepgram request — not runnable: no device/emulator, and
  no user-supplied key or explicit cloud consent.

API compatibility was verified by local `cargo check`, a successful CI release compile, an
independent diff review, and the published docs for the exact ureq 3.1 calls used (`post`, `header`,
`content_type`, `query`, `send`, `body_mut().read_to_string`, `Error::StatusCode`, `Error::Timeout`).
On-device behaviour and unit-test results are not claimed here.
