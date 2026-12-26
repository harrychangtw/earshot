# earshot

Local system-wide dictation for macOS. Hold right Option, talk, let go: the text appears at the
cursor of whatever app has the keyboard. Nothing is sent anywhere, and Enter is never pressed.

- **Hold right Option** to talk, up to 60 seconds. **Esc** cancels and discards the recording.
- Pressing another key or clicking while you talk stops the recording and copies what you said to
  the clipboard without typing it.
- Right Option with another key or a click already held still works as a modifier and records
  nothing.
- The microphone is open only while the key is held. Sound stays in memory and is dropped after
  transcription; no file is written and nothing said is logged.
- The text goes in through the clipboard and Cmd+V, and your clipboard comes back 1.5 seconds
  later. Clipboard managers are told to skip it, and it is not shared with your other devices. If
  another app has come to the front in the meantime, or typing is protected, nothing is typed: the
  text is copied to the clipboard instead, and the menu-bar microphone offers "Copy last dictation"
  to copy it again.
- A copied password, if its app marked it as one, is cleared after a dictation instead of coming
  back. A crash within those 1.5 seconds leaves the dictated text on the clipboard.
- In a password field, or anywhere else macOS protects typing, nothing is inserted; the text is
  copied to the clipboard instead.

English only. Needs an Apple silicon Mac with macOS 14 or later.

## Build and install

Needs Rust 1.88 or later, CMake and Xcode Command Line Tools.

```sh
./bundle.sh                                                  # makes target/Earshot.app
rm -rf /Applications/Earshot.app && cp -R target/Earshot.app /Applications/
/Applications/Earshot.app/Contents/MacOS/earshot download    # the models, once, 1.83 GB
open /Applications/Earshot.app
```

`bundle.sh` builds a release binary and signs the app ad hoc unless `EARSHOT_SIGN_ID` names a
code-signing certificate in your login keychain, such as one made in Keychain Access or an Apple
Development certificate:

```sh
EARSHOT_SIGN_ID="Earshot Local Dev" ./bundle.sh
```

With a certificate macOS keeps the app's permissions across rebuilds; without one it asks for them
again after every build.

macOS asks for two permissions, both under System Settings > Privacy & Security:

- **Microphone**, to hear you.
- **Accessibility**, to see the talk key and press Cmd+V.

The menu-bar microphone has "Copy last dictation" after a transcript went to the clipboard without
being typed, "Start at login", off by default, and "Quit Earshot". Turn "Start at login" on once
the app is in the place you will keep it.

## Update

Quit Earshot from the menu-bar microphone, check out or pull the new version, run `./bundle.sh`,
then replace the installed copy and open it:

```sh
rm -rf /Applications/Earshot.app && cp -R target/Earshot.app /Applications/
open /Applications/Earshot.app
```

The model and your settings live outside the app and stay. Run `earshot download` again only if
the model is missing or has changed; it skips a file that already matches its SHA-256. With the
same `EARSHOT_SIGN_ID` certificate as the last build, the Microphone and Accessibility grants
carry over to the new build.

## Remove

1. In the menu-bar microphone, turn "Start at login" off, then choose "Quit Earshot".
2. Delete `/Applications/Earshot.app`.
3. Delete `~/Library/Application Support/earshot` (the model) and, if you made one,
   `~/.config/earshot/config.toml`.
4. Remove Earshot from Microphone and Accessibility under System Settings > Privacy & Security.

## Settings

`~/.config/earshot/config.toml`, read when Earshot opens. See
[config.example.toml](config.example.toml) for the vocabulary, the replacements and how long the
model stays in memory.

## Model

Qwen3-ASR 1.7B, 5-bit, through llama.cpp on the GPU: 1.47 GB for the model and 0.36 GB for its
audio projector, 1.83 GB in all. `earshot download` fetches both from pinned revisions on Hugging
Face, checks their SHA-256 and puts them in `~/Library/Application Support/earshot`. That command
is the only one that uses the network; dictation and the commands below run entirely on this Mac.

Once loaded the model transcribes a few seconds of speech in about 140 ms and takes about 2.3 GB of
memory. Loading it takes about a second: Earshot starts when you press the talk key and frees it
after the idle time set by `unload_after_minutes` (30 minutes by default).

## Commands

```sh
earshot transcribe FILE.wav...   # 16 kHz mono 16-bit: name, milliseconds, text
earshot bench FILE.wav [RUNS]    # release to inserted text, in a window of its own
```

Both need the model downloaded; `bench` pastes into its window, so the terminal app you run it
from needs Accessibility too.

## Licence

MIT. See [THIRD_PARTY.md](THIRD_PARTY.md) for what it is built on.
