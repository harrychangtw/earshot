# earshot

Local system-wide dictation for macOS. Hold right Option, talk, let go: the text appears at the
cursor of whatever app has the keyboard. Plain dictation never leaves this Mac, and Enter is never
pressed. Hold right Shift to send a spoken command to DeepSeek on Roost (see Voice commands).

- **Hold right Option** to talk for as long as you like; longer holds are transcribed a minute at a
  time as they go. **Esc** cancels what is still being recorded.
- Right Option with another modifier or a click already held still works as a modifier and records
  nothing; right Shift is the command key below.
- **Hold right Shift** to give a voice command instead of dictating (right Option + right Shift also
  works in either order); see [Voice commands](#voice-commands).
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

English only. Needs an Apple silicon Mac with macOS 14 or later.

## Build and run

Needs Rust and CMake.

```sh
./bundle.sh                                                  # makes target/Earshot.app
rm -rf /Applications/Earshot.app && cp -R target/Earshot.app /Applications/
/Applications/Earshot.app/Contents/MacOS/earshot download    # the models, once, 1.83 GB
open /Applications/Earshot.app
```

macOS asks for two permissions, both under System Settings > Privacy & Security:

- **Microphone**, to hear you.
- **Accessibility**, to see the talk key and press Cmd+V.

Set `EARSHOT_SIGN_ID` to a code-signing certificate before `bundle.sh`, or macOS asks again after
every build. The menu-bar microphone has "Start at login", off by default, and Quit.

## Settings

`~/.config/earshot/config.toml`, read when Earshot opens. See
[config.example.toml](config.example.toml) for the vocabulary, the replacements, how long the model
stays in memory and the voice-command settings.

## Voice commands

This local build adds a second gesture. Hold **right Shift**, talk, let go: the transcript goes to
DeepSeek V4.1 Flash on Roost and comes back as tool calls that Earshot runs. Right Option + right
Shift also works in either order, and releasing either key ends the command. Right Shift is passed
to the app normally, so a quick Shift + letter still types its capital.

- Plain right Option dictation is unchanged and stays entirely on this Mac. Only command-mode
  speech is sent: the transcript and the folder and Raycast script indexes go to the
  OpenAI-style endpoint
  `https://roost-api.cerulean.works/v1`, with the key read at `~/.config/roost/key` for each command
  and never logged.
- **Start a Claude Roost session:** "start Claude Roost in earshot to fix the parser" opens a new
  Ghostty window in `~/Documents/05-dev/earshot` running `claude-roost "fix the parser"`.
- **Google AI Mode search:** "search AI Mode for …" opens a new tab in Zen at
  `https://www.google.com/search?udm=50&q=<query>`.
- **Open a URL:** opens a new tab in Zen.
- **Open an app:** opens a macOS application by name, such as Obsidian or Calculator.
- **Raycast script commands:** "run Word Count" or "sort inbox dry run" runs a Raycast script
  command found on this Mac: an executable file with a `@raycast.schemaVersion` and
  `@raycast.title` header. Earshot reads each script's title, description and declared arguments
  (`@raycast.argument1` to `3`), gives the list to the router, and starts the script in the
  background with the spoken arguments, in the script's own folder. Script output is not shown.
  Scripts run untimed; Earshot does not stop a script that keeps running.
- One utterance may produce several actions; they run in order.
- If the model returns no clear action, or the request fails (no network, timeout, missing key), the
  folder or script is not a unique match, or the arguments are unusable (including an argument or
  Claude task that starts with `-`), the transcript is pasted as ordinary dictation instead; on a
  failure the pill shows a short note.
- If another recording starts before a command finishes, the command is dropped rather than
  opening a window or app over the newer recording.
- The folder index is scanned from `~/Documents/05-dev` and `~/Documents/03-cerulean` (up to one
  level of nesting, skipping `*-wt` and hidden folders) for folders with `.git`, `CLAUDE.md`,
  `AGENTS.md` or `README.md`; the docs supply one-line descriptions, and a root that is itself a
  project is indexed too. Spoken aliases go in `[commands.folders]`. The same roots are scanned up
  to three levels deep for Raycast script commands; set `raycast_roots` to narrow or change that.
  Both indexes are scanned in the background when the command key goes down and refreshed once
  they are five minutes old.
- While a command is dictated the pill plays the same waveform animation as dictation; each bar
  stays white at its centre and fades to a light blue at its top and bottom tips. After release it
  shows the chain in plain words: `Transcribing…`, `Thinking…`, one line per action such as
  `Starting Claude in earshot…`, and the usual landing.
- **Esc** cancels; a third key or click while you talk interrupts and copies the transcript to the
  clipboard, without running a command.

## Model

Qwen3-ASR 1.7B, 5-bit, through llama.cpp on the GPU: 1.47 GB for the model and 0.36 GB for its
audio projector, 1.83 GB in all. `earshot download` fetches both from pinned revisions on Hugging
Face, checks their SHA-256 and puts them in `~/Library/Application Support/earshot`. `earshot
download` is the only network use of plain dictation; dictation, the CLI below and everything else
except voice commands run entirely on this Mac.

Once loaded the model transcribes a few seconds of speech in about 140 ms and takes about 2.3 GB of
memory. Loading it takes about a second: Earshot starts when you press the talk key and frees it
after the idle time set by `unload_after_minutes` (30 minutes by default).

## CLI

```sh
earshot transcribe FILE.wav...   # 16 kHz mono 16-bit: name, milliseconds, text
earshot bench FILE.wav [RUNS]    # release to inserted text, in a window of its own
```

## Licence

MIT. See [THIRD_PARTY.md](THIRD_PARTY.md) for what it is built on.
