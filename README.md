# Whisperer

Push-to-talk dictation for macOS. Hold **F13** while you speak and release it to paste what you said at the cursor. On a MacBook keyboard, use **⌥Z** to start and **⌥X** to stop.

Whisperer streams audio to Microsoft's MAI-Transcribe-2-Streaming through your Azure account. It releases the microphone when you end dictation.

## Getting started

You'll need macOS 15 or later, Rust 1.89+, CMake, and the Xcode Command Line Tools.

```sh
./packaging/macos/bundle.sh
open target/Whisperer.app
```

Grant **Microphone** and **Accessibility** access when prompted. Open **Settings** from the menu bar and enter your Azure AI Foundry endpoint, deployment name, and API key. Whisperer saves the key in Keychain.

If you're coming from the Qt version, quit it first. The Rust rewrite picks up your existing settings and uses the same shortcuts.

## Shortcuts

| Key | Action |
| --- | --- |
| F13 | Hold to dictate |
| F17 | Hold to dictate, then send Enter on release |
| F16 | Toggle dictation |
| ⌥Z / ⌥X | Start / stop |
| ⌥C | Stop and send Enter |
| Esc | Cancel |

Choose **Open Config File** from the menu bar to change shortcuts or set up live typing for individual apps.
