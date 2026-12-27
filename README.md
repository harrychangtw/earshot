# earshot

Local system-wide dictation for macOS. Hold right Option, talk, let go: the text appears at the
cursor of whatever app has the keyboard. Plain dictation never leaves this Mac, and Enter is never
pressed. Hold right Shift to give a spoken command to a Claude Roost director (see Voice commands).

- **Hold right Option** to talk for as long as you like; longer holds are transcribed a minute at a
  time as they go. **Esc** cancels what is still being recorded. Right Option is always plain
  dictation, even while a reply or a question is on the capsule.
- **Hold right Shift** to speak to the director: a voice command, or a spoken answer while a
  question is showing (see [Voice commands](#voice-commands)).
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
- **Automation**, the first time a voice command asks Earshot to make an app full screen (Earshot
  drives System Events) or opens a Ghostty window while Ghostty is already running (Earshot asks
  Ghostty itself for a new window, like Cmd+N, so it stays one app and one Dock icon).

Set `EARSHOT_SIGN_ID` to a code-signing certificate before `bundle.sh`, or macOS asks again after
every build. The menu-bar microphone has "Start at login", off by default, and Quit.

## Settings

`~/.config/earshot/config.toml`, read when Earshot opens. See
[config.example.toml](config.example.toml) for the vocabulary, the replacements, how long the model
stays in memory, which microphone to use and the voice-command settings.

Earshot records from the Mac's built-in microphone by default, even when AirPods are connected.
Set `input_device = "default"` to follow the macOS default input again, or set it to a device name
or part of one (for example `input_device = "AirPods"`) to use another microphone.

## Voice commands

This local build adds a second gesture. Hold **right Shift**, talk, let go: the transcript goes to
a Claude Roost director, a full Claude Code session that also has Earshot's own tools. Right Option + right Shift also works in either order, and releasing either
key ends the command. Right Shift is passed to the app normally, so a quick Shift + letter still
types its capital.

- Plain right Option dictation is unchanged and stays entirely on this Mac. Only command-mode
  speech is sent, to the `claude_command` program (by default `claude-roost`), or to
  `director_command` when that is set: the transcript as the
  prompt, plus the folder and Raycast script indexes and Earshot's memory as reference data. The
  director has Claude's shell, file, web and subagent tools and your own MCP servers and settings,
  plus Earshot's MCP server, launched as `earshot mcp`, and, when they are installed, Pageboy's
  browser server (`pageboy mcp`) and cue's computer-use server (`cue mcp`).
- **How freely it acts:** it runs in Claude's auto mode as you, with your permissions, and nothing
  but that mode and its instructions keeps it from a file or command. With
  `--dangerously-skip-permissions` in `director_command` there is no auto mode either: steps start
  without a check, and only its instructions hold it back. It is told to go ahead with
  whatever can be undone, to ask before it deletes, sends, publishes, buys or changes an account
  unless you asked for exactly that, and to ask when a request is unclear.
- **One conversation:** the director is an ordinary interactive Claude session in a tmux window named
  `director`, so a follow-up command knows what came before. **Show director** in the menu brings the
  window up: read everything there, or type to it. After 30 minutes without a command it starts
  afresh with the next one. It runs in an empty folder of its own,
  `~/Library/Application Support/earshot/director`.
- **Replies:** when the director has something to say, the capsule grows into a card with all of it.
  A long reply scrolls under the pointer. Scrolling down on the capsule folds the card into a
  compact one-line pill (a long reply scrolls to its top first). The card closes by itself once you
  have left it alone for 15 seconds, or when you press **Esc**. Resting the pointer on it keeps it
  up, and leaving starts the 15 seconds over; scrolling or answering it starts them over too;
  typing elsewhere does not. Hold **right Shift** to answer it aloud; it stays up while
  you do. Right Option always dictates instead, and leaves the reply up. Only Esc is kept from the app you are in. A short line
  that asks nothing goes away by itself.
- **Memory:** `memory.json` in `~/Library/Application Support/earshot` keeps notes you ask for
  ("remember that the dashboard is …", "forget that") and counts the apps, sites, projects and
  scripts your commands open, the recent ones more. Of an address only the site is kept. The
  director reads the notes and the 25 most used when it starts, so they go to Roost with it. Browser
  history is never read. Edit or delete the file as you like while Earshot is not running.
- **Asking you things:** the director (or a Claude session it started) can call Earshot's
  `ask_user` tool with a question and up to four short options, each a label of a few words (under
  about 40 characters) with the context in the question text; long labels wrap onto more lines in
  the card. The capsule expands into a question card, and you answer either by pressing **1–4** (or moving with the arrow keys and pressing
  Enter), by holding **right Shift** to record a spoken answer (the card shows the dictation bars), by pressing **Esc** to dismiss
  it, or by scrolling down on the card. A spoken answer is transcribed locally and returned to the asking session as text. Questions
  from several sessions queue and show one at a time; each answer goes back to the session that
  asked. Right Shift while a question is showing answers it by voice; right Option always
  dictates plain text, even while a question is showing. Both the
  director and its sessions are encouraged to ask, and Claude's own `AskUserQuestion` is off for
  them, so no question waits in a window you do not see. When one needs a permission, the capsule
  asks that too, with **Allow once** and **Deny**; one too long to show whole, or a file change, is
  left to its window and a report says so.
- **Activity feed:** a command that is still at work about a second after its first step opens three
  rows below the status: the director's latest tool calls and what they work on, such as
  `Read ~/dev/app.rs` or `Bash git status`, in three columns: the tool, coloured by kind,
  what it works on, and on the right how long it has taken. The time counts up while the call is at
  work, and stops and dims when it is done; a row whose call failed turns red. The rows line up with
  the status text and make way for your voice, a question or a reply. Scrolling down on the pill
  folds the rows back to the single line for the rest of the command. Set `activity_feed = false` in the config to keep the single line.
- **Token count:** while the director works, the pill keeps its status text on the left and shows
  the number of tokens it has written so far on the right, read from Claude's own status line in
  its window. The digits roll on every reading, unless macOS is set to reduce motion.
- **When the network is down:** if Claude cannot reach its server, the pill says it is trying again,
  and after some ten seconds the command ends with a message that says whether this Mac is offline or
  the server cannot be reached. Claude is stopped too, so it does not carry the command out later.
- **Following its sessions:** Earshot watches every session the director starts. A session tells
  Earshot through its hooks when it finishes its turn, fails or needs you in its window, and a
  report shows it. Earshot then wakes the director with a notice naming the session, typed into
  its window (or into a fresh session if it has rested, or shows a question), so it reads the
  session and reports back to you: as a short report line, or on the reply card when there is more
  to say. A notice waits while a voice command is under way and goes in as the next turn. Nothing
  extra runs for this: the hooks are the monitor. Set `watch_sessions = false` under `[commands]`
  to turn the notices off; the session's own report still shows. Ask "how are the sessions doing"
  or "tell the tally session to run the tests": the director has `list_sessions`, `read_session`
  and `message_session`. It also sees any other Claude in tmux, by its screen only. What each
  session was asked and said last is kept in `sessions` in `~/Library/Application Support/earshot`
  until a day after it closes.
- **Telling you what it did:** after each action the director calls `report_status` with one short
  line. A small circle appears below the pill, with a ring that runs out over 15 seconds. Point at
  the circle to hold the ring and read the line; click it to dismiss it (a queued command's circle
  sends that command now instead). Several reports stand in a row. The call does not wait for you,
  and nothing takes the keyboard away from the app you are in.
- **Start Claude on a task:** "start Claude Roost in earshot to fix the parser", or just a task in a
  named project, starts an interactive `claude-roost "fix the parser"` session in
  `~/Documents/05-dev/earshot`, which you can watch, steer and close yourself. Ask for a background
  or one-shot run to get `claude-roost --permission-mode auto -p "<task>"` instead: its pane closes
  when the task finishes, and a report shows how it went. Both kinds run inside a single tmux session named
  `claude` (set `tmux_session` to change it): the first starts it, each later launch is a new split
  pane in the same window with the panes kept evenly tiled. When a Claude process exits its pane
  closes, and the tmux session ends when its last pane is gone. After a launch Earshot opens a
  Ghostty window attached to that session (unless a client is already attached), so you can watch
  it work. Set `claude_launcher = "ghostty"` for a plain new Ghostty window instead. With Ghostty
  1.4 or newer, a new window opens in the running Ghostty (matching Cmd+N); if Ghostty is not
  running (or does not support AppleScript), Earshot launches it. Launched
  sessions also get Earshot's MCP server and are encouraged to call `ask_user`, so they can ask you
  directly while they run. When Claude asks whether it may trust the project folder, Earshot answers
  yes for the session it has just started there with the tmux launcher.
- **Google AI Mode search:** "search AI Mode for …" opens a new tab in Zen at
  `https://www.google.com/search?udm=50&q=<query>`.
- **Open a URL:** opens a new tab in Zen, or in the app named by `open_url`'s `app` argument (for
  example Safari).
- **Chrome and web pages:** when [Pageboy](https://github.com/harrychangtw/pageboy) is installed
  (its `pageboy` program on `PATH`, or a `pageboy_command` in the config), the director also gets
  Pageboy's browser tools: `open`, `menu`, `act`, `read`, `look`, `motion`, `tabs`, `js`,
  `download`, `fetch`, `upload`, `search` and `network`. That lets a spoken command check a GitHub
  repo's compare view, read the page that is open, fill in a form or ask about a site in the Chrome
  the user is already logged in to. Pageboy is optional: without it
  the Chrome instructions are left out of the director's prompt. Anything read from a page is
  treated as untrusted, and the director asks before anything that submits, sends, deletes or
  changes an account.
- **Any app's front window (cue):** when [cue](https://github.com/harrychangtw/cue), a
  computer-use harness for the whole Mac, is installed (its `cue` program on `PATH`, or a
  `cue_command` in the config), the director also gets cue's tools: `read_screen` (a short
  numbered menu of what can be pressed, typed in, chosen or scrolled in the front window for a
  goal), `act` (steps by menu number: press, type, choose, scroll) and `look` (a picture of the
  front window, only when the menu is not enough or you ask what something looks like). That lets
  a spoken command read or work a desktop app, dialog or settings window that has no tool of its
  own. cue is optional: without it the instructions for it are left out of the director's prompt,
  and `cue_command = []` turns them off. Screen text and cue's answers are treated as untrusted,
  the director asks before anything that submits, sends, deletes or changes an account, and it
  reads the screen again before acting if the screen may have changed. cue needs Accessibility
  (`read_screen`, `act`) and Screen Recording (`look`), granted to the app that launches it;
  `cue doctor` checks them.
- **Full screen an app:** brings the named app to the front and toggles full screen with the
  standard Control-Command-F shortcut, after opening or navigating it. This needs the Automation
  permission above.
- **Open a running tmux session:** "open Ghostty on my idea-lab tmux session" opens a new Ghostty
  window attached to it. Without a name it opens the only session, or the director asks which.
- **Open an app:** opens a macOS application by name, such as Obsidian or Calculator.
- **Raycast script commands:** "run Word Count" or "sort inbox dry run" runs a Raycast script
  command found on this Mac: an executable file with a `@raycast.schemaVersion` and
  `@raycast.title` header. Earshot reads each script's title, description and declared arguments
  (`@raycast.argument1` to `3`), gives the list to the director, and starts the script in the
  background with the spoken arguments, in the script's own folder. Script output is not shown.
  Scripts run untimed; Earshot does not stop a script that keeps running.
- **Local files, scripts and shell commands:** "change my Ghostty font size to 16" or "what is in my
  git config" work directly from voice, through Claude's own tools.
- One utterance may produce several actions; they run in order. Earshot's own actions are
  deterministic code: Earshot validates what the director asks for and runs it.
- A command is never inserted into the focused app as ordinary dictation. If the director makes
  no clear action or fails, the folder or script is not a unique match, or the arguments are
  unusable (including an argument or Claude task that starts with `-`), nothing is run and nothing
  is typed; the pill shows a short note instead.
- **Talking while a command runs** does not stop it. The pill grows a second row: what the director
  is doing stays on the first, and your voice goes on the second. Dictation is typed as usual.
  Another command is typed into the director's window at once, where Claude Code queues it like any
  message you send while it works: it goes into the turn under way at the next step, or becomes the
  next turn. A report beside the pill says it was queued; click that report to send the queued
  message now instead of waiting. If the window is showing a question of Claude's, the command
  waits until that is answered.
- **To stop a command**, hold right Shift and say just "stop", "cancel" or "never mind" (or press Esc
  in the director's window). That drops the queued commands too.
- A question or reply that arrives while you are talking shows once the recording is over.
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
  `Starting Claude in earshot…` or `Opening safari.com…`, and the usual landing. A band of light sweeps
  through these lines while work is under way (not with Reduce Motion on).
- **Esc** cancels; a third key or click while you talk interrupts and copies the transcript to the
  clipboard, without running a command.

Earshot listens for the bridge on a Unix socket at
`~/Library/Application Support/earshot/earshot.sock` (line-delimited JSON), and writes the MCP
configuration that points at itself to
`~/Library/Application Support/earshot/earshot-mcp.json`. The director gets its own
`director-mcp.json` beside it, which also lists Pageboy's and cue's servers when they are found,
and
`session-settings.json` holds the hooks of the sessions it starts. `earshot mcp` is
that MCP server on stdio; it can also be added to any other Claude session's `--mcp-config` to let
it ask or act through Earshot.

### Reviewing how it does

`/earshot-review [DAYS]`, typed in a Claude session in this repository, reads the director's recent
transcripts, finds misheard words, failed tools and wrong turns, and proposes fixes. It runs only when
you start it, and changes nothing you have not approved.

## Model

Qwen3-ASR 1.7B, 5-bit, through llama.cpp on the GPU: 1.47 GB for the model and 0.36 GB for its
audio projector, 1.83 GB in all. `earshot download` fetches both from pinned revisions on Hugging
Face, checks their SHA-256 and puts them in `~/Library/Application Support/earshot`. `earshot
download` is the only network use of plain dictation; dictation, the CLI below and everything else
except the Claude director and the sessions it starts run entirely on this Mac.

Once loaded the model transcribes a few seconds of speech in about 140 ms and takes about 2.3 GB of
memory. Loading it takes about a second: Earshot starts when you press the talk key and frees it
after the idle time set by `unload_after_minutes` (5 minutes by default).

## CLI

```sh
earshot transcribe FILE.wav...   # 16 kHz mono 16-bit: name, milliseconds, text
earshot bench FILE.wav [RUNS]    # release to inserted text, in a window of its own
earshot mcp                      # MCP server on stdio that bridges to the running Earshot app
```

## Licence

MIT. See [THIRD_PARTY.md](THIRD_PARTY.md) for what it is built on.
