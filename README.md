# Huss

[![Huss in use: dictating into a text editor, asking for the weather by voice, then typing to the director with inline suggestions](docs/media/huss-demo.gif)](docs/media/huss-demo.mov)

**Talk to your Mac. It types, answers and gets work done.**

Hold a key, speak, let go. Your words appear at the cursor in any app, about a tenth of a second
later. Hold another key and you are talking to a director: a Claude Code session that answers you,
opens things and runs other Claude sessions for you.

Speech is turned into text on your Mac, always. *The demo is one real take, without sound
([full quality](docs/media/huss-demo.mov)).*

## Fast enough to forget about

| You say | Text is ready after |
| --- | --- |
| "Let's move the meeting to Thursday." (2 seconds) | about 110 ms |
| Two sentences (5 seconds) | about 180 ms |

Measured from the end of the recording to the finished text, on an M5 Max with the model loaded.
Try your own Mac with `huss transcribe FILE.wav`.

This speed is what makes Huss feel smooth, so it comes first. The speech model, Qwen3-ASR 1.7B, runs
on the GPU inside the app: no server, no upload, no waiting for a network. It loads while you are
still talking. A change that makes dictation noticeably slower does not go in.

## Four gestures

| Do this | To |
| --- | --- |
| Hold **right Option** | dictate into whatever app you are in |
| Hold **right Shift** | give the director a command, or answer its question |
| Tap **right Shift** twice | type to the director instead |
| Tap **right Option** twice | start or finish the live monitor |
| Tap **right Shift** twice while it runs | give the monitor a folder, a file or a note as context |

**Esc** cancels.

## What it does

- **Dictation anywhere.** Text goes in at the cursor, your clipboard comes back afterwards, and Enter
  is never pressed. Teach it names and terms with a vocabulary list.
- **A director you can talk to.** Ask a question, open an app or a site, change a setting, run a
  script. Replies show on a small capsule near the bottom of the screen, not in another window.
- **Claude sessions by voice.** "Start Claude in shop and fix the failing test." Sessions run side by
  side in tmux. Each has a dot on the capsule, and the director tells you when one is done.
- **Questions come to you.** When a session needs a decision, it asks on the capsule. Answer with
  1–4, or by voice.
- **Live monitor.** Follows a call or a video, offers a short answer when one would help, and sums up
  at the end.
- **Suggestions while you type** to the director, if you turn them on.

[The guide](docs/guide.md) covers each of these in full.

## Install

You need an Apple silicon Mac with macOS 14 or later, about 2 GB of disk space, and English to
dictate in.

```sh
curl -fsSL https://raw.githubusercontent.com/harrychangtw/huss/main/install.sh | sh
```

This puts Huss in `/Applications`, downloads the speech model (1.83 GB, once) and opens the app. It
needs no sudo. Run it again to update.

Then:

1. **Allow Microphone and Accessibility** when macOS asks. Both are under System Settings > Privacy &
   Security. The first hears you, the second sees the talk key and types the text.
2. **Hold right Option and talk.** That is all dictation needs.
3. **For the director**, install [Claude Code](https://claude.com/claude-code) and sign in, then
   `brew install tmux` and `brew install --cask ghostty`. Huss finds them by itself.

Something not working? This lists what is set up and how to fix the rest:

```sh
/Applications/Huss.app/Contents/MacOS/huss doctor
```

**Installing with an AI agent?** Paste this into Claude Code or another agent:

> Install Huss on this Mac by following https://raw.githubusercontent.com/harrychangtw/huss/main/AGENTS.md

<details>
<summary>Download by hand, or build it yourself</summary>

**By hand:** get `Huss.zip` from the [latest release](https://github.com/harrychangtw/huss/releases/latest),
unzip it and move Huss to Applications. The app is signed but not notarized by Apple, so macOS blocks
it the first time: open System Settings > Privacy & Security and choose **Open Anyway**. Then run
`/Applications/Huss.app/Contents/MacOS/huss download` for the speech model and open Huss again.

**From source:** with Rust 1.88 or later and CMake,

```sh
git clone https://github.com/harrychangtw/huss
cd huss
./bundle.sh install
```

Without a signing certificate of your own, macOS asks for the permissions again after every build;
see [AGENTS.md](AGENTS.md#working-on-the-code).
</details>

## What leaves your Mac

| | Stays here | Goes out |
| --- | --- | --- |
| Dictation | everything | nothing |
| Director | the sound | the text of your command, and what Claude reads to carry it out, to the Claude service you use |
| Live monitor | the sound | the transcript, the context you attach, and a picture of the screen when an answer needs one, to the server you set; nothing until you set one |
| Suggestions | | what you are typing to the director, to the server you set; off by default |

There is no telemetry. Dictated sound and text are not saved to disk.

The director acts as you, with your permissions. It is told to ask before it deletes, sends, publishes
or buys anything, but that is an instruction, not a lock.

## How it works

Huss is one Rust program of about 12 MB. A keyboard tap sees the talk key, the microphone opens only while
you hold it, and llama.cpp runs the speech model on the GPU. Dictation is pasted at the cursor.
Commands go to a Claude Code session in tmux, which reaches back into Huss through a local MCP server
to show replies, ask you things and open apps.

Settings are in `~/.config/huss/config.toml`; [config.example.toml](config.example.toml) explains each
one.

Huss was called Earshot before 1.0. It takes over the settings and data of an older copy by itself.

## Licence

MIT. [THIRD_PARTY.md](THIRD_PARTY.md) lists what it is built on.
