# Push-to-talk dictation — Technical specification

**Greenfield Rust implementation targeting macOS and Windows.** Optimize for low latency, minimal idle resource consumption, reliability and native desktop integration.

## 1. Technology stack

| Component | Library / technology |
|---|---|
| Language | Rust, stable, edition 2024 |
| Build system | Cargo workspace |
| Audio capture | `cpal` |
| Resampling | `rubato` |
| Audio ring buffer | `rtrb` |
| Async runtime | `tokio` |
| WebSocket | `tokio-tungstenite` |
| TLS | `rustls` |
| Serialization | `serde`, `serde_json` |
| Base64 encoding | `base64` |
| Configuration | `toml`, `directories` |
| Credential storage | `keyring` with native backends |
| Logging | `tracing`, `tracing-subscriber` |
| Error handling | `thiserror`, `anyhow` |
| macOS bindings | `objc2`, `objc2-app-kit`, `objc2-foundation`, `core-graphics` |
| Windows bindings | `windows` (Microsoft's Rust bindings) |

I'd keep the entire application in Rust, including the native platform integrations where practical. Introduce Swift or Objective-C only where the native APIs genuinely warrant it.

## 2. Architecture

```text
dictation/
├── Cargo.toml
├── crates/
│   ├── core/            # Session state and orchestration
│   ├── audio/           # Capture, conversion, resampling
│   ├── transcription/   # WebSocket and MAI protocol
│   ├── platform/        # Platform-independent interfaces
│   ├── macos/           # AppKit, hotkeys, text insertion
│   ├── windows/         # Win32, hotkeys, text insertion
│   └── app/             # Entry point and initialization
└── tests/
```

Platform-specific functionality should sit behind Rust traits, with compile-time platform selection using `#[cfg(target_os = "...")]`.

## 3. Audio pipeline

| Parameter | Setting |
|---|---|
| Capture sample rate | Device-native |
| Capture format | Device-native |
| Capture buffer | Request 10 ms where supported, otherwise default |
| Internal processing | `f32` |
| Output sample rate | 16,000 Hz |
| Output channels | Mono |
| Output format | Signed PCM16 little-endian |
| Transmission interval | 20 ms |
| Samples per transmission | 320 |
| Raw bytes per transmission | 640 |
| Ring buffer capacity | 2 seconds |

Microsoft supports both 16 and 24 kHz PCM16 and recommends 10–20 ms chunks for low latency. [Microsoft Learn](https://learn.microsoft.com/en-us/azure/ai-services/speech-service/mai-transcribe-2-streaming-realtime?utm_source=chatgpt.com)

```mermaid
flowchart TD
    A[CPAL microphone callback] --> B[Lock-free ring buffer]
    B --> C[Downmix to mono]
    C --> D[Rubato resampling]
    D --> E[PCM16 conversion]
    E --> F[20 ms packetization]
    F --> G[Base64 + WebSocket]
```

### Implementation requirements

- Preallocate audio buffers.
- No heap allocations, mutexes, logging or network operations inside the audio callback.
- Use a persistent resampler throughout each recording.
- Bypass resampling when the source rate matches the destination.
- Flush remaining samples on hotkey release.
- Detect buffer overruns explicitly.
- Release microphone access when idle.
- No additional noise suppression, AGC or VAD initially.

## 4. Networking

Use Microsoft's **MAI-Transcribe-2-Streaming Realtime WebSocket API** directly.

- Establish the connection concurrently with microphone startup.
- Reuse established connections across utterances where supported.
- Enable TCP_NODELAY.
- Use bounded queues.
- Disable WebSocket compression.
- Never block audio capture on network activity.
- Store the endpoint and deployment name in configuration.

### Transcript handling

Microsoft's protocol makes an important distinction between finalized incremental text and provisional text. [Microsoft Learn](https://learn.microsoft.com/en-us/azure/ai-services/speech-service/mai-transcribe-2-streaming-realtime?utm_source=chatgpt.com)

| Event | Behavior |
|---|---|
| `delta` | Append to finalized prefix |
| `intermediate` | Replace provisional suffix |
| `committed` | Acknowledge commit, continue waiting |
| `completed` | Use authoritative final transcript |

On hotkey release, drain the remaining audio, send `input_audio_buffer.commit`, and wait for `completed`.

Never insert the same utterance twice.

## 5. Threading model

| Thread | Responsibility |
|---|---|
| Main thread | Native event loop, UI, hotkeys |
| CPAL callback | Microphone capture |
| Audio worker | Resampling, conversion, packetization |
| Tokio thread | WebSocket, protocol, timers |

Use Tokio's **current-thread runtime** on a dedicated background thread. This application doesn't need a large async thread pool.

## 6. Native integration

| Feature | macOS | Windows |
|---|---|---|
| Tray/menu bar | NSStatusItem | Shell_NotifyIconW |
| Overlay | NSPanel | Layered Win32 window |
| Rendering | AppKit/Core Animation | Direct2D/DirectWrite |
| Hotkeys | CGEventTap | WH_KEYBOARD_LL |
| Focus detection | Accessibility API | UI Automation |
| Default insertion | NSPasteboard + Cmd+V | Clipboard + Ctrl+V |
| Fallback insertion | CGEvent Unicode | SendInput Unicode |
| Future live insertion | InputMethodKit | Text Services Framework |
| Credentials | Keychain | Credential Manager |

Use a non-activating overlay that never steals keyboard focus.

Clipboard restoration should initially use a configurable 300 ms delay with clipboard ownership checks. Allow per-application insertion overrides.

## 7. Cargo configuration

```toml
[workspace]
resolver = "3"
members = ["crates/*"]

[workspace.package]
edition = "2024"

[profile.release]
opt-level = 3
lto = "thin"
codegen-units = 1
panic = "abort"
strip = "symbols"
incremental = false

[profile.dev]
opt-level = 1

[profile.dev.package."*"]
opt-level = 2
```

### Dependency features

| Crate | Features |
|---|---|
| `tokio` | `rt`, `net`, `time`, `sync`, `macros`, `io-util` |
| `tokio-tungstenite` | `connect`, `rustls-tls-webpki-roots` |
| `serde` | `derive` |
| `tracing-subscriber` | `fmt`, `env-filter` |
| `windows` | Only required Win32 API namespaces |
| `objc2-*` | Only required framework features |

Disable unnecessary default features where practical. Commit `Cargo.lock`.

For a personal build optimized specifically for your machine:

```bash
RUSTFLAGS="-C target-cpu=native" cargo build --release
```

For distribution:

```bash
cargo build --release --locked
```

Avoid `target-cpu=native` for portable binaries. Benchmark ThinLTO against fat LTO before changing the release profile.

## 8. Performance targets

These are engineering targets to validate, not predictions.

| Metric | Target |
|---|---:|
| Idle CPU | <0.1% |
| Idle memory footprint | <25 MB |
| Recording memory footprint | <50 MB |
| Recording CPU | <3% of one modern core |
| Audio processing latency | <2 ms per chunk |
| Capture-to-network queue latency | <30 ms steady-state |
| Final transcript received → paste dispatched | <10 ms |
| Idle microphone usage | None |
| Idle polling | None |

Measure with Instruments on macOS and Windows Performance Analyzer on Windows. Track median, p95 and p99 latency separately.

## 9. Implementation order

1. CPAL capture and audio conversion.
2. MAI WebSocket streaming and finalization.
3. Global push-to-talk hotkey.
4. Clipboard insertion and focus protection.
5. Live transcript overlay.
6. Menu bar, settings and credential storage.
7. Windows integration.
8. Performance profiling and optimization.
9. Experimental native marked-text composition.

**My overarching recommendation:** Keep the runtime small, use native operating-system facilities, and spend your optimization effort on microphone startup, buffering, network connection reuse and text insertion latency. Those are the areas most likely to produce perceptible improvements in a dictation tool.