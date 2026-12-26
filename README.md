# earshot

Local system-wide dictation for macOS. Hold right Option, talk, let go: the text appears at the
cursor of whatever app has the keyboard. Nothing is sent anywhere, and Enter is never pressed.

- **Hold right Option** to talk, up to 60 seconds. **Esc** cancels.
- Right Option with another key or a click still works as a modifier and records nothing.
- The microphone is open only while the key is held. Sound stays in memory and is dropped after
  transcription; no file is written and nothing said is logged.
- The text goes in through the clipboard and Cmd+V, and your clipboard comes back 1.5 seconds
  later. Clipboard managers are told to skip it, and it is not shared with your other devices. If
  another app has come to the front in the meantime nothing is typed, and the menu-bar microphone
  offers "Copy last dictation".
- A copied password, if its app marked it as one, is cleared after a dictation instead of coming
  back. A crash within those 1.5 seconds leaves the dictated text on the clipboard.
- In a password field, or anywhere else macOS protects typing, nothing is inserted; "Copy last
  dictation" has the text.
- While you talk, a black shape with a live waveform grows out of the Dynamic Island of a MacBook
  Pro that has one, and shrinks back when the text is in. On any other screen it is a dark pill near
  the bottom. With Reduce Motion on it appears and disappears without growing.

English only. Needs an Apple silicon Mac with macOS 14 or later.

## Build and run

Needs Rust and CMake.

```sh
./bundle.sh                                              # makes target/Earshot.app
target/Earshot.app/Contents/MacOS/earshot download       # the model, once, 574 MB
open target/Earshot.app
```

macOS asks for two permissions, both under System Settings > Privacy & Security:

- **Microphone**, to hear you.
- **Accessibility**, to see the talk key and press Cmd+V.

Set `EARSHOT_SIGN_ID` to a code-signing certificate before `bundle.sh`, or macOS asks again after
every build. The menu-bar microphone has "Start at login", off by default, and Quit.

## Settings

`~/.config/earshot/config.toml`, read when Earshot opens. See
[config.example.toml](config.example.toml) for the vocabulary, the replacements and how long the
model stays in memory.

## Model

Whisper large-v3-turbo, 5-bit, through whisper.cpp on the GPU. `earshot download` fetches it from a
pinned address, checks its SHA-256 and puts it in `~/Library/Application Support/earshot`. That
command is the only one that uses the network.

## Commands

```sh
earshot transcribe FILE.wav...   # 16 kHz mono 16-bit: name, milliseconds, text
earshot bench FILE.wav [RUNS]    # release to inserted text, in a window of its own
```

## Licence

MIT. See [THIRD_PARTY.md](THIRD_PARTY.md) for what it is built on.
