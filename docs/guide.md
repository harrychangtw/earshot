# Huss guide

Everything Huss does, in detail. To install it, see the [README](../README.md).

## Dictation

- **Hold right Option** to talk for as long as you like; longer holds are transcribed a minute at a
  time as they go. **Esc** cancels what is still being recorded. Right Option is always plain
  dictation, even while a reply or a question is on the capsule.
- **Hold right Shift** to speak to the director: a voice command, or a spoken answer while a
  question is showing (see [Voice commands](#voice-commands)).
- **Tap right Shift twice** to type to the director instead (see [Typing to the director](#typing-to-the-director)). While the
  live monitor runs, this gives it a context instead.
- **Tap right Option twice** to start the live monitor, and twice again to finish it (see
  [Live monitor](#live-monitor)).
- Right Option with another modifier or a click already held still works as a modifier and records
  nothing.
- The microphone is open only while the key is held, or while the live monitor is on. Sound stays in memory and is dropped after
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

## Environment

When the app opens it removes any `HUSS_*` (except `HUSS_SIGN_ID`), `CLAUDECODE`, `CLAUDE_*`
and `ANTHROPIC_*` variables it inherited, and every Claude it starts in tmux clears the same ones
with `env -u` before setting its own `HUSS_SESSION` or `HUSS_DIRECTOR`. Starting Huss from
inside a Claude session, or with a tmux server started from one, therefore does not leak the
director's marker or Claude's routing settings into the sessions it starts; `huss mcp` and
`huss hook` keep theirs.

## Settings

`~/.config/huss/config.toml`, read when Huss opens. See
[config.example.toml](../config.example.toml) for the vocabulary, the replacements, how long the model
stays in memory, which microphone to use and the voice-command settings.

Huss records from the Mac's built-in microphone by default, even when AirPods are connected.
Set `input_device = "default"` to follow the macOS default input again, or set it to a device name
or part of one (for example `input_device = "AirPods"`) to use another microphone.

Huss shares the microphone: it records alongside a call or another app that has the microphone
open, without muting it or taking exclusive control. If another app has taken a microphone
exclusively, Huss says so instead of recording silence.

## Typing to the director

Tap **right Shift** twice, or choose **Message director** in the menu, and the capsule unfolds into a
box with the keyboard in it. The app you were in stays in front.

- **Return** sends, and the box turns into the line of work. **Shift + Return** starts a new line.
- **Esc**, another double tap or a click elsewhere closes the box and keeps what you typed for the
  next time, until Huss quits.
- It goes the same way as a spoken command: it carries on from a reply, and waits its turn while
  another command is under way. What the director is doing, or its reply, and the box are one panel.
- With a question showing, the box is one more numbered row after its options, for an answer in your
  own words. A question that arrives while you type to the director waits until you are done.
- Hold **right Option** to dictate into the box: the waveform shows in it, where the words will land.
  Right Shift is an ordinary Shift key in it.
- With `[autocomplete] enabled = true` in the settings, a short pause in typing brings a grey
  suggestion for the next few words, from the quick model in `[autocomplete]`. The suggestion also
  sees where you are (the app and window in front, the field with the keyboard, what is selected
  and the text in view), from the last reading Huss made, cut short; password fields and password
  apps are never read. **Tab** or **Right
  arrow** takes it, and **Esc**, typing on or moving the caret clears it. Nothing shows if the
  request fails or takes longer than 2 seconds.

## Moving the capsule

Point at the capsule and its top edge rises a little, with a tab in it. Drag anywhere on the
capsule — its text, a card, or the box to type in — to put it elsewhere; it stays there, also after
a restart. Double-click it, or let go near the old place, to put it back.

## Live monitor

Tap **right Option** twice, or choose **Start live monitor** in the menu, and Huss listens along to
a call, a meeting or a video. The capsule shows the moving bars of a recording with a red dot on
their left, which follow both what the Mac plays and the microphone. The menu-bar icon turns
into a waveform. Tap twice again to finish.

- **While it runs** it hears what this Mac plays (`them`) and the microphone (`me`). After each thing
  that is said, the model in `[monitor]` is asked whether there is something you could use right now: the answer to a
  question, a fact, or what a term means. If so it shows on the capsule in one or two sentences, above
  the bars, which go on, and goes away by itself. Mostly it stays quiet. An answer comes about a second and a half after the
  question.
- **You can see that it has fired.** When a question is heard, also a request such as "tell us about it", the
  capsule opens a row above the bars at once that says **Answering:** and the question. About a second later the
  answer unfolds below the question, which stays above it in grey. If an earlier answer is still up, that stays, and the small line below
  the bars says it instead. When the model has nothing to say to the question, the row closes again. What is
  not a question is sent to the model as well, without a sign: it may still bring up an answer.
- **It finds the context first.** Before each question to the model, Huss reads where you are: the app in
  front, its window's title, the address of the page or document, the field with the keyboard, what is
  selected, the text in view and the names of other windows you can see. The model has to say which of
  these the words are about (or that it is none of them) before it answers, so "what does this
  error mean" or "how much is the second one" is about what is in front of you. If the words are about
  something that is not in that text, such as a chart, it asks for a picture. Reading a window
  takes about a tenth of a second, and at most about a second the first time in a browser or an
  Electron app, which is asked then to describe its pages to assistive apps and goes on doing so until
  it quits. `read_window = false` under `[monitor]` turns this off.
- **Give it a context.** While it runs, tap **right Shift** twice: the box to type in opens on the capsule for
  the monitor instead of the director. Type a folder, a file or a note, one to a line (Shift + Return
  starts a new line), and press Return. It goes with every question from then on, and with the summary.
  - A **folder** is a path, the name or alias of a project as in a [voice command](#voice-commands), or
    a folder right under one of the `roots`. Huss reads its `CONTEXT.md`, `README.md` and `AGENTS.md`
    (`CLAUDE.md` if there is no `AGENTS.md`), or its first four `.md` and `.txt` files if it has none of these, and
    the names of what is in it.
  - A **file** is a path, also from a project's name on (`huss/docs/guide.md`). Plain text, PDF,
    Word, RTF, OpenDocument and HTML can be read; a scanned PDF has no text.
  - **Anything else is a note**, such as "this meeting is about the final report", and is taken as your
    own words. A path where nothing is, or a file without text, is reported and left out.
  - The box always holds the whole context. Tap twice again to change it: what is there is selected, so
    typing replaces it and Right arrow goes on from it. Sent empty, it takes the context away. Esc
    closes the box and changes nothing.
  - Everything together is cut to 16,000 bytes, about four thousand tokens. Files are read once, when
    you press Return: send the same again to read them anew.
  - The capsule names what is attached in a small line below the bars, with an icon for a folder, a file, a
    note or several of them, until you finish the monitor.
    With the pointer on the capsule it says how to add or change it.
  - Holding right Shift still talks to the director, and **Message director** in the menu still
    types to it. With a question or a reply on show, two taps answer that.
- **When you finish**, the reply card shows a short summary: the points, decisions, things for you to
  do and questions left open.
- **What leaves this Mac:** speech is transcribed here. The transcript and the
  text of the window in front go to the model and server you set in `[monitor]`, and so does the text of
  what you attach as context. A picture of the
  screen goes along only when the model says that it cannot answer without one, and never has Huss in it.
  The sound is never sent. Left out of the text: password fields, everything while a password is being typed, the
  windows of password apps (1Password, Passwords, Bitwarden, Keychain Access, KeePassXC, Dashlane), and
  the query of an address.
- **What is kept:** nothing. Sound, transcript, context and pictures stay in memory and go when the monitor is
  done.
- **Screen shares:** while the monitor runs, and until its summary is closed, everything of
  Huss's but the menu-bar icon is left out of screen shares and recordings. This asks macOS to
  leave its windows out, which macOS 27.3 does for `screencapture` and ScreenCaptureKit. Try it with
  the app you share from before you rely on it. The people you listen to are not told: whether they
  have to be, and agree, is up to you.
- Dictation, commands, questions and replies work as usual meanwhile, and take the capsule while they
  need it. What you say with a talk key held is not part of the conversation.
- Without headphones the microphone hears the speakers as well. Huss leaves out what it has just
  heard the Mac play, going by the words.
- Speech is best understood in English. Hearing what the Mac plays needs macOS 14.2.
- `huss listen SECONDS` runs the monitor in a terminal and prints what it hears and answers, and where
  it found the context. `huss where [SECONDS]` prints what it would read of the window in front.

## Voice commands

Hold **right Shift**, talk, let go: the transcript goes to
the director, a full Claude Code session that also has Huss's own tools. Right Option + right Shift also works in either order, and releasing either
key ends the command. Right Shift is passed to the app normally, so a quick Shift + letter still
types its capital.

- Plain right Option dictation is unchanged and stays entirely on this Mac. Only command-mode
  speech is sent, to the `claude_command` program (by default `claude-roost`, or plain `claude`
  without it), or to
  `director_command` when that is set: the transcript as the
  prompt, plus the folder and Raycast script indexes and Huss's memory as reference data. The
  director has Claude's shell, file, web and subagent tools and your own MCP servers and settings,
  plus Huss's MCP server, launched as `huss mcp`, and, when they are installed, Pageboy's
  browser server (`pageboy mcp`) and cue's computer-use server (`caddy mcp`, or `cue mcp` when
  caddy is not installed; the server is named `cue` either way). When `caddy` is installed the
  director can also hand a computer-use goal to the Mac operator with `operate_mac`.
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
  `~/Library/Application Support/huss/director`. Huss sets
  `autoCompactWindow = 131072` in the director's settings so Claude Code compacts the director
  earlier than its 262144-token context. The director is told to answer within a few seconds:
  quick answers, opening things and questions stay with it, while anything that takes more than
  about three quick calls is handed off in the same turn to a parallel tmux Claude session started
  with `start_claude_session`, along with what you said and what is known. It never starts a
  session without a task unless you ask for an empty one.
- **Replies:** when the director has something to say, the capsule grows into a card with all of it.
  A long reply scrolls under the pointer. Scrolling down on the capsule folds the card into a
  compact one-line pill (a long reply scrolls to its top first). The card closes by itself once you
  have left it alone for 15 seconds, or when you press **Esc**. Resting the pointer on it keeps it
  up, and leaving starts the 15 seconds over; scrolling or answering it starts them over too;
  typing elsewhere does not. Hold **right Shift** to answer it aloud; it stays up while
  you do. Right Option always dictates instead, and leaves the reply up. Only Esc is kept from the app you are in. A short line
  that asks nothing goes away by itself. Text on the card can be selected with the mouse: letting go
  copies what you selected. Links in a reply (an address written out, or a Markdown link) are
  underlined and open in the default browser when clicked.
- **Memory:** `memory.json` in `~/Library/Application Support/huss` keeps notes you ask for
  ("remember that the dashboard is …", "forget that") and counts the apps, sites, projects and
  scripts your commands open, the recent ones more. Of an address only the site is kept. The
  director reads the notes and the 25 most used when it starts, so they go to its model with it. Browser
  history is never read. Edit or delete the file as you like while Huss is not running.
- **Asking you things:** the director (or a Claude session it started) can call Huss's
  `ask_user` tool with a question and up to four short options, each a label of a few words (under
  about 40 characters) with the context in the question text; the card always shows the whole
  question, wrapping it onto more lines and scrolling if it is very long, and long labels wrap onto
  more lines too. The capsule expands into a question card, and you answer either by pressing **1–4** (or moving the highlight with **Up/Down** and pressing
  Enter), by holding **right Shift** to record a spoken answer (the card shows the dictation bars), by pressing **Esc** to dismiss
  it, or by opening the box to type in. A spoken answer is transcribed locally and returned to the asking session as text. For several questions, `ask_user` takes a `questions` batch: one card per question, its place shown like **2 of 5** at the top right, and a final **Submit** step that lists every answer. Choosing an option moves on to the next card. **Left/Right** arrow keys, or a two-finger **swipe left/right** over the card, go back to the previous question and forward again, restoring the answer already given so it can be revised; the submit step stays reachable after revising. Nothing is sent back until **Submit** is chosen (or **1**/Enter); submitting while a question is unanswered goes back to it. **Esc** dismisses the whole batch. Questions
  from several sessions queue and show one at a time; each answer goes back to the session that
  asked. Right Shift while a question is showing answers it by voice; right Option always
  dictates plain text, even while a question is showing. Both the
  director and its sessions are encouraged to ask, and Claude's own `AskUserQuestion` is off for
  them, so no question waits in a window you do not see. When one needs a permission, the capsule
  asks that too, with **Allow once** and **Deny**; one too long to show whole, or a file change, is
  left to its window and a report says so. The number keys, Return and Left/Right go to the app in front while
  you are in the middle of typing there, and answer once you pause. A session whose question was up
  when Huss quit, for an update say, asks it again when Huss is back; a question whose session
  has gone leaves the capsule.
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
- **Following its sessions:** Huss watches every session the director starts. Each one gets a
  lasting dot below the pill: working from the moment it is launched, then needing you, done or
  failed from its record. Clicking a working dot brings the session's tmux window to the
  front; if the session is over, the dot says that it is no longer running and leaves. Clicking any
  other dot dismisses it. A dot whose session was stopped, or whose record is gone, also ends by
  itself within about half a minute, or a minute and a half if nothing said it stopped. A session tells
  Huss through its hooks when it finishes its turn, fails or needs you in its window; the dot
  changes instead of a second report circle. Huss then wakes the director with a notice naming the session, typed into
  its window (or into a fresh session if it has rested, or shows a question), so it reads the
  session and reports back to you: as a short report line, or on the reply card when there is more
  to say. A notice waits while a voice command is under way and goes in as the next turn. Huss
  keeps a group for each spoken request: a session joins the newest group, each notice names the
  ones still outstanding in its session's group, and when all have reported the director is told
  to give one combined final report for that group. A later command does not drop an earlier
  request's group. Apart from the safety net below, nothing extra runs for this: the hooks are the
  monitor. Set `watch_sessions = false` under `[commands]`
  to turn the notices off; the session's own report still shows. As a safety net, if the pane of
  a session marked starting or working goes away without its hooks reporting, Huss marks the
  session ended, ends its dot as failed, and wakes the director once with a notice that it closed
  without reporting; this
  is checked whenever sessions are listed and every 30 seconds while one is open. A one-shot task
  whose pane is gone or lingers after its process ends, and whose hooks did not report its stop,
  is finished from the final answer in its transcript instead. Records from an
  earlier run of Huss are marked ended silently. Ask "how are the sessions doing"
  or "tell the tally session to run the tests": the director has `list_sessions`, `read_session`
  and `message_session`. It also sees any other Claude in tmux, by its screen only. Claude Code's
  stderr diagnostics, such as `[claude-code:unrecognized_model]`, are left out of what a session
  is read to have shown or said. What each
  session was asked and said last is kept in `sessions` in `~/Library/Application Support/huss`
  until a day after it closes. Diagnostic messages (errors, timings, microphone changes) go to
  `huss.log` in the same folder; dictated sound and text are never written there.
- **Finding what you mean:** for a command about what is in front of you ("fix this", "reply to that"),
  the director calls `find_context` first. It returns what the live monitor reads of the window in front
  (see [Live monitor](#live-monitor)), and the director settles which app, page, selection or project
  you mean from that, looks closer or asks if it is not there, and passes it on to a session it starts.
- **Telling you what it did:** after each action the director calls `report_status` with one short
  line. A small circle appears below the pill, with a ring that runs out over 15 seconds. Point at
  the circle to hold the ring and read the line; click it to dismiss it. Several reports stand in a row. A dot that lasts stands under
  its key with a state: while waiting or working it has no countdown and shows quiet activity in
  place of the ring; when done or failed its line changes and the 15 second ring starts, and a
  needs-you dot stays until clicked. Lasting dots are not pushed out by the six-circle limit while
  they are live; finished ones make way first. All motion respects Reduce Motion. The call does not
  wait for you, and nothing takes the keyboard away from the app you are in.
- **Start Claude on a task:** "start Claude in shop to fix the parser", or just a task in a
  named project, starts an interactive `claude "fix the parser"` session in
  that folder, which you can watch, steer and close yourself. Ask for a background
  or one-shot run to get `claude --permission-mode auto -p "<task>"` instead: its pane closes
  when the task finishes, and a report shows how it went. Both kinds run inside a single tmux session named
  `claude` (set `tmux_session` to change it): the first starts it, each later launch is a new split
  pane in the same window with the panes kept evenly tiled. When a Claude process exits its pane
  closes, and the tmux session ends when its last pane is gone. After a launch Huss opens a
  Ghostty window attached to that session (unless a client is already attached), so you can watch
  it work. Set `claude_launcher = "ghostty"` for a plain new Ghostty window instead. With Ghostty
  1.4 or newer, a new window opens in the running Ghostty (matching Cmd+N); if Ghostty is not
  running (or does not support AppleScript), Huss launches it. Launched
  sessions also get Huss's MCP server and are encouraged to call `ask_user`, so they can ask you
  directly while they run. A session can also choose its model: `start_claude_session` takes an
  optional `model` argument, which replaces any `--model` in `claude_command` for that session.
  On Claude Roost, `kimi-k3.1-pro` (and its `-low`, `-high` and `-max` variants) is available,
  and the director is told it is notably stronger at web work so it picks it for web-heavy tasks.
  When Claude asks whether it may trust the project folder, Huss answers
  yes for the session it has just started there with the tmux launcher.
- **Google AI Mode search:** "search AI Mode for …" opens a new tab at
  `https://www.google.com/search?udm=50&q=<query>`.
- **Open a URL:** opens a new tab in Zen when it is installed, else in the default browser, or in the app named by `open_url`'s `app` argument (for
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
  `cue_command` in the config; the default `caddy mcp` prefers caddy when it is installed and
  falls back to `cue mcp`), the director also gets cue's tools: `read_screen` (a short
  numbered menu of what can be pressed, typed in, chosen or scrolled in the front window for a
  goal), `act` (steps by menu number: press, type, choose, scroll) and `look` (a picture of the
  front window, only when the menu is not enough or you ask what something looks like). The
  step-by-step tools stay for a single quick look or press; for anything on screen that takes
  more, the director calls `operate_mac` once instead. cue is optional: without it the
  instructions for it are left out of the director's prompt, and `cue_command = []` turns them
  off. Screen text and cue's answers are treated as untrusted, the director asks before anything
  that submits, sends, deletes or changes an account, and it reads the screen again before acting
  if the screen may have changed. cue needs Accessibility (`read_screen`, `act`) and Screen
  Recording (`look`), granted to the app that launches it; `cue doctor` checks them.
- **Mac operator (`operate_mac`):** when caddy is installed (its `caddy` program on `PATH`, or an
  `operator_command` in the config; the default is `caddy operate --json`), the director also gets
  `operate_mac`. Instead of a long series of cue calls it calls `operate_mac` once with a rough
  goal in plain words, including what you said and how to tell it is done, and ends its turn
  straight away. The operator runs in the background as `operator_command` with `--goal <goal>`
  appended. Its `step` lines show as activity and as the line of a lasting dot below the pill,
  which works while it runs and ends done or failed. Its questions (`ask`) come to the capsule through
  the same path as `ask_user` and its answers go back to it, and its `done` line wakes the
  director with the summary so it can tell you how it went. A process that dies without `done`
  counts as failed. Only one operator runs at a time; a second request is refused with a message
  saying so. Without caddy the tool and its instructions are left out of the director's prompt,
  and `operator_command = []` turns it off.
- **Full screen an app:** brings the named app to the front and toggles full screen with the
  standard Control-Command-F shortcut, after opening or navigating it. This needs the Automation
  permission above.
- **Open a running tmux session:** "open Ghostty on my idea-lab tmux session" opens a new Ghostty
  window attached to it. Without a name it opens the only session, or the director asks which.
- **Open an app:** opens a macOS application by name, such as Obsidian or Calculator.
- **Raycast script commands:** "run Word Count" or "sort inbox dry run" runs a Raycast script
  command found on this Mac: an executable file with a `@raycast.schemaVersion` and
  `@raycast.title` header. Huss reads each script's title, description and declared arguments
  (`@raycast.argument1` to `3`), gives the list to the director, and starts the script in the
  background with the spoken arguments, in the script's own folder. Script output is not shown.
  Scripts run untimed; Huss does not stop a script that keeps running.
- **Local files, scripts and shell commands:** "change my Ghostty font size to 16" or "what is in my
  git config" work directly from voice, through Claude's own tools.
- One utterance may produce several actions; they run in order. Huss's own actions are
  deterministic code: Huss validates what the director asks for and runs it.
- A command is never inserted into the focused app as ordinary dictation. If the director makes
  no clear action or fails, the folder or script is not a unique match, or the arguments are
  unusable (including an argument or Claude task that starts with `-`), nothing is run and nothing
  is typed; the pill shows a short note instead.
- **Talking while a command runs** does not stop it. The pill grows a second row: what the director
  is doing stays on the first, and your voice goes on the second. Dictation is typed as usual.
  Another command is typed into the director's window at once, where Claude Code queues it like any
  message you send while it works: it goes into the turn under way at the next step, or becomes the
  next turn. The typed message carries a short tag such as `[command 7]`, and the director calls
  `answer_command` for it once dealt with; until Claude takes it from its queue, a command is a row
  with a dashed outline below the director's latest steps. Click the row to send what waits now. One
  that got lost on the way is sent again after the turn, and one that Claude never took, because you
  took it back in the window or the window closed, ends as a failed circle that says so. Its own
  answer (or the turn's reply if the director did not answer it) comes as a circle below the pill. A
  long answer opens the reply card once the capsule is free. If the window is showing a
  question of Claude's, the command waits until that is answered.
- **To stop a command**, hold right Shift and say just "stop", "cancel" or "never mind" (or press Esc
  in the director's window). That drops the queued commands too and ends the Mac operator, which
  also works when only the operator is running. Quitting Huss ends the operator as well.
- A question or reply that arrives while you are talking shows once the recording is over.
- The folder index is scanned from `roots`, by default `~/Developer`, `~/Projects`, `~/Code`, `~/dev`
  and `~/src` (up to one level of nesting, skipping `*-wt` and hidden folders) for folders with `.git`, `CLAUDE.md`,
  `AGENTS.md` or `README.md`; the docs supply one-line descriptions, and a root that is itself a
  project is indexed too. Spoken aliases go in `[commands.folders]`. The same roots are scanned up
  to three levels deep for Raycast script commands; set `raycast_roots` to narrow or change that.
  Both indexes are scanned in the background when the command key goes down and refreshed once
  they are five minutes old.
- While a command is dictated the pill plays the same waveform animation as dictation; each bar
  stays white at its centre and fades to a light blue at its top and bottom tips. After release it
  shows the chain in plain words: `Transcribing…`, `Thinking…`, one line per action such as
  `Starting Claude in shop…` or `Opening safari.com…`, and the usual landing. A band of light sweeps
  through these lines while work is under way (not with Reduce Motion on).
- **Esc** cancels; a third key or click while you talk interrupts and copies the transcript to the
  clipboard, without running a command.

Huss listens for the bridge on a Unix socket at
`~/Library/Application Support/huss/huss.sock` (line-delimited JSON), and writes the MCP
configuration that points at itself to
`~/Library/Application Support/huss/huss-mcp.json`. The director gets its own
`director-mcp.json` beside it, which also lists Pageboy's and cue's servers when they are found,
and
`session-settings.json` holds the hooks of the sessions it starts. `huss mcp` is
that MCP server on stdio; it can also be added to any other Claude session's `--mcp-config` to let
it ask or act through Huss.

### Reviewing how it does

`/huss-review [DAYS]`, typed in a Claude session in this repository, reads the director's recent
transcripts, finds misheard words, failed tools and wrong turns, and proposes fixes. It runs only when
you start it, and changes nothing you have not approved.

## Coming from Earshot

Huss was called Earshot before 1.0. The first time it opens it moves
`~/Library/Application Support/earshot` and `~/.config/earshot` to `huss`, and leaves links with the
old names. macOS asks for the permissions again, and "Start at login" has to be turned on again.
Claude sessions that Earshot started go on reaching Huss until they end.

## Model

Qwen3-ASR 1.7B, 5-bit, through llama.cpp on the GPU: 1.47 GB for the model and 0.36 GB for its
audio projector, 1.83 GB in all. `huss download` fetches both from pinned revisions on Hugging
Face, checks their SHA-256 and puts them in `~/Library/Application Support/huss`. `huss
download` is the only network use of plain dictation; dictation, the CLI below (but for `listen`)
and everything else except the live monitor's answers, the Claude director and the sessions it starts
run entirely on this Mac.

Once loaded the model transcribes a two-second sentence in about 110 ms and a five-second one in
about 180 ms on an M5 Max, and takes about 2.3 GB of
memory. Loading it takes about a second: Huss starts when you press the talk key and frees it
after the idle time set by `unload_after_minutes` (5 minutes by default). On nearly silent audio
the model can return the glossary prompt it was given; a transcript that is that prompt, or a long
run of it, is dropped as no speech, for dictation and commands alike. A real sentence that names
a few glossary words is kept.

## CLI

```sh
huss doctor                   # what is set up and what is missing
huss download                 # the speech model, once, 1.83 GB
huss transcribe FILE.wav...   # 16 kHz mono 16-bit: name, milliseconds, text
huss bench FILE.wav [RUNS]    # release to inserted text, in a window of its own
huss listen SECONDS           # the live monitor, with its transcript, in the terminal
huss where [SECONDS]          # what Huss reads of the window in front, that many seconds from now
huss mcp                      # MCP server on stdio that bridges to the running Huss app
huss preview question+type    # shows one state of the capsule, beside the running app
```
