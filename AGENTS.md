# Huss, for agents

Huss is a macOS menu-bar app: local dictation, and a voice director that runs on Claude Code. This file
is for an AI agent that installs Huss for someone, or works on its code.

## Installing it for someone

**Requirements:** Apple silicon, macOS 14 or later, 2 GB of free disk space, an account that can write
to `/Applications`. Check with `sysctl -n hw.optional.arm64` (must print 1) and `sw_vers`.

1. Tell the user what the script does and get their agreement if they have not asked for it: it
   downloads the release and a 1.83 GB speech model, puts `/Applications/Huss.app` in place and opens
   it. It asks no questions, needs no sudo and can be run again safely. The model can take minutes, so
   run it in the background or with a long timeout:

   ```sh
   curl -fsSL https://raw.githubusercontent.com/harrychangtw/huss/main/install.sh | sh
   ```

2. **The user has to allow the permissions; you cannot.** Ask them to turn on Huss in both of these,
   which you can open for them:

   ```sh
   open "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone"
   open "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
   ```

   Do not edit the TCC database or run `tccutil`.

3. Check. It exits with 0 once dictation is ready, and says how to fix each thing that is not:

   ```sh
   /Applications/Huss.app/Contents/MacOS/huss doctor
   ```

4. Only if the user wants the voice director: it needs Claude Code (installed and signed in), tmux and
   Ghostty. Ask before installing them.

   ```sh
   brew install tmux
   brew install --cask ghostty
   ```

   Huss runs `claude-roost` when it is installed and `claude` otherwise.

5. Optional settings go in `~/.config/huss/config.toml`. Start from
   [config.example.toml](config.example.toml); every key is optional and an unknown key is an error. The
   most useful are `vocabulary` (names the user says) and `roots` under `[commands]` (the folders their
   projects are in). Settings are read when Huss opens, so quit and reopen it afterwards:

   ```sh
   pkill -TERM -x huss; sleep 2; open /Applications/Huss.app
   ```

6. Tell the user: hold right Option and talk to dictate, hold right Shift to talk to the director.

**To remove it:** quit Huss, then delete `/Applications/Huss.app`,
`~/Library/Application Support/huss` (the model, the director's memory) and `~/.config/huss`.

## Working on the code

```sh
cargo test                       # all tests; no microphone, model or permissions needed
cargo clippy --all-targets
./bundle.sh                      # builds and signs target/Huss.app
./bundle.sh install              # and installs and opens it: this replaces the user's running app, ask first
```

- Building needs Rust 1.88 or later, CMake and the Xcode command line tools.
- With a code-signing certificate named `Huss Local Dev` in the login keychain, or one named in
  `HUSS_SIGN_ID`, macOS keeps the app's permissions from build to build.
- `huss preview question+type` shows a state of the capsule beside the running app, and
  `huss preview attach+trace` prints its size as it moves: it should go one way, without a jump. `huss transcribe
  FILE.wav` prints how many milliseconds a transcription took.
- **Dictation has to stay fast.** Nothing may be added between letting go of the key and the text that
  needs the network, a disk or another model. Time `huss transcribe` before and after a change to
  `src/model.rs`, `src/audio.rs`, `src/writer.rs` or `src/insert.rs`.
- Dictation never uses the network, and dictated sound and text are never written to disk or a log.
- Where things are: `src/tap.rs` and `src/hotkey.rs` keys, `src/audio.rs` microphone, `src/model.rs`
  speech model, `src/session.rs` what the app does when, `src/overlay.rs` the capsule, `src/director.rs`
  and `src/command.rs` the director, `src/mcp.rs` and `src/ipc.rs` its tools, `src/monitor/` the live
  monitor and what the user attaches to it, `src/caption.rs` the line that says so, `src/locate.rs` where the user is, `src/legacy.rs` the move from the old name, Earshot.
- [docs/guide.md](docs/guide.md) describes every behaviour. Keep it true when you change one.
- To release: set the version in `Cargo.toml` and `bundle/Info.plist`, run `./bundle.sh release`, and
  attach `target/Huss.zip` and `target/SHA256SUMS` to the GitHub release. `install.sh` expects those names.
