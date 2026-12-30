//! The director's activity while a command runs: a row for each tool call, the newest at the
//! bottom, in three columns: the tool, what it works on, and on the right how long it is taking.
//! Older rows move up and fade. Once a call is done its time stops and dims; a row whose call
//! failed turns red.
//! The layers are for the main thread only.

use crate::command::one_line;
use crate::content::{EDGE, PADDING};
use crate::motion::{self, reduce_motion};
use crate::progress::{
    Glide, WIDTH, measure, scale, soft_edges, text_height, text_layer, without_animation,
};
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2_app_kit::{NSColor, NSFont, NSFontWeightRegular};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use objc2_quartz_core::{CAGradientLayer, CALayer, CATextLayer};
use serde_json::Value;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// How long after its first tool call a command must still run for the rows to open.
pub const AFTER: Duration = Duration::from_millis(1200);
/// Rows on show.
const ROWS: usize = 3;
/// How much taller the pill is with the rows below the line of work.
pub const HEIGHT: f64 = 65.0;
/// From one row to the next, and from the pill's bottom edge to the lowest.
const PITCH: f64 = 18.0;
const BOTTOM: f64 = 10.0;
const SIZE: f64 = 11.0;
/// The width of the tools' column in characters, and the space after it.
const NAME_CHARS: usize = 8;
const NAME_GAP: usize = 2;
/// The room kept at a row's right end for how long its call has taken: four characters such as
/// `0.4s` or `12s`, and a space before them.
const TIME_CHARS: usize = 4;
const TIME_GAP: usize = 1;
/// How visible each row is, from the newest up.
const FADES: [f64; ROWS] = [1.0, 0.65, 0.35];
/// The grey of what a tool works on, and of the time of a call at work and of one that is done.
const DIM: f64 = 0.55;
const TIME_LIVE: f64 = 0.9;
const TIME_DONE: f64 = 0.35;

/// What a tool does, by which its name is coloured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Read,
    Edit,
    Shell,
    Web,
    /// One of Huss's own actions on the Mac, or cue driving the front window of an app.
    Act,
    Other,
}

/// One tool call of the director's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    /// Claude's id for the call.
    pub id: String,
    pub name: String,
    pub kind: Kind,
    /// What it works on: a path, a command, an address.
    pub target: String,
}

/// News of the director's tool calls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Activity {
    Began(Step),
    /// Call `id` is over; `ok` unless it failed.
    Ended {
        id: String,
        ok: bool,
    },
}

/// The row for call `id` of tool `tool`, or `None` for one that shows itself in another place.
pub fn step(id: &str, tool: &str, input: &Value) -> Option<Step> {
    let name = tool.rsplit("__").next().unwrap_or(tool);
    let own = tool.starts_with("mcp__huss__");
    if own && matches!(name, "report_status" | "ask_user") {
        return None;
    }
    let kind = match name {
        "Read" | "Grep" | "Glob" | "LS" => Kind::Read,
        "Edit" | "Write" | "NotebookEdit" => Kind::Edit,
        "Bash" => Kind::Shell,
        "WebFetch" | "WebSearch" | "open_url" | "search_ai_mode" => Kind::Web,
        _ if tool.starts_with("mcp__pageboy__") => Kind::Web,
        _ if tool.starts_with("mcp__cue__") => Kind::Act,
        _ if own => Kind::Act,
        _ => Kind::Other,
    };
    Some(Step {
        id: id.to_owned(),
        name: name.to_owned(),
        kind,
        target: target(input),
    })
}

/// What a call with `input` works on, in one line.
fn target(input: &Value) -> String {
    let field = |key: &str| input.get(key).and_then(Value::as_str);
    let keys = [
        "file_path",
        "notebook_path",
        "command",
        "url",
        "query",
        "pattern",
        "app",
        "script",
        "folder",
        "session",
        "description",
        "path",
    ];
    let Some((key, value)) = keys.iter().find_map(|key| Some((*key, field(key)?))) else {
        return String::new();
    };
    let value = one_line(value);
    match key {
        "url" => {
            let bare = value.split_once("://").map_or(&*value, |(_, rest)| rest);
            // What follows is for the site, not for reading.
            let bare = bare.split(['?', '#']).next().unwrap_or(bare);
            bare.trim_start_matches("www.").trim_end_matches('/').into()
        }
        "file_path" | "notebook_path" | "path" => {
            let home = std::env::home_dir().unwrap_or_default();
            match value.strip_prefix(&*home.to_string_lossy()) {
                Some(rest) if rest.starts_with('/') => format!("~{rest}"),
                _ => value,
            }
        }
        _ => value,
    }
}

/// `text` in at most `max` characters, cut at its start: the end tells more.
fn keep_end(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_owned();
    }
    let end = text.chars().skip(count + 1 - max.max(1));
    if max == 0 {
        String::new()
    } else {
        std::iter::once('…').chain(end).collect()
    }
}

/// How visible a row is that stands `rank` rows above the newest, between two of them on its way.
fn row_alpha(rank: f64) -> f64 {
    let at = |rank: f64| FADES.get(rank as usize).copied().unwrap_or(0.0);
    let rank = rank.max(0.0);
    let (low, share) = (rank.floor(), rank.fract());
    at(low) + (at(low + 1.0) - at(low)) * share
}

fn color(kind: Kind) -> (f64, f64, f64) {
    match kind {
        Kind::Read => (0.48, 0.74, 1.0),
        Kind::Edit => (0.96, 0.80, 0.42),
        Kind::Shell => (1.0, 0.62, 0.40),
        Kind::Web => (0.42, 0.86, 0.88),
        Kind::Act => (0.78, 0.65, 1.0),
        Kind::Other => (0.80, 0.80, 0.80),
    }
}

const WHITE: (f64, f64, f64) = (1.0, 1.0, 1.0);
const RED: (f64, f64, f64) = (1.0, 0.42, 0.40);

/// How many characters of what a tool works on a row has room for.
fn target_chars(advance: f64) -> usize {
    let inner = WIDTH - EDGE - PADDING;
    let room = (inner / advance).floor() as usize;
    room.saturating_sub(NAME_CHARS + NAME_GAP + TIME_GAP + TIME_CHARS)
}

/// What the tools' column calls tool `name`, in [`NAME_CHARS`] characters at most.
fn short_name(name: &str) -> String {
    let short = match name {
        "WebFetch" => "Fetch",
        "WebSearch" | "ToolSearch" | "search_ai_mode" => "Search",
        "NotebookEdit" => "Edit",
        "open_url" | "open_app" | "open_tmux_session" => "Open",
        "full_screen" => "Window",
        "find_context" => "Locate",
        "run_raycast_script" => "Raycast",
        "start_claude_session" => "Start",
        "list_sessions" => "Sessions",
        "read_session" => "Read",
        "message_session" => "Message",
        _ => name,
    };
    let mut chars = short.chars();
    let capital = chars.next().into_iter().flat_map(char::to_uppercase);
    let short: String = capital.chain(chars).collect();
    if short.chars().count() <= NAME_CHARS {
        return short;
    }
    short.chars().take(NAME_CHARS - 1).chain(['…']).collect()
}

/// How long a call has taken, in [`TIME_CHARS`] characters at most: tenths of a second under ten
/// seconds, whole seconds after.
fn seconds(secs: f64) -> String {
    let secs = secs.max(0.0);
    if secs < 9.95 {
        format!("{:.1}s", secs)
    } else {
        format!("{}s", (secs.round() as u64).min(999))
    }
}

struct Row {
    id: String,
    layer: Retained<CALayer>,
    name: Retained<CATextLayer>,
    target: Retained<CATextLayer>,
    /// How long the call has taken so far, at the row's right end.
    time: Retained<CATextLayer>,
    started: Instant,
    /// When the call ended, or `None` while it is still at work.
    ended: Option<Instant>,
    /// What the time layer says now.
    shown: String,
}

/// The rows, in a layer of their own at the foot of the pill.
pub struct Feed {
    pub layer: Retained<CALayer>,
    mask: Retained<CAGradientLayer>,
    font: Retained<NSFont>,
    advance: f64,
    /// Oldest first.
    rows: VecDeque<Row>,
    /// Which of `rows` is at the bottom: it heads for the last.
    position: Glide,
    alpha: Glide,
    /// When the first call of the command began.
    since: Option<Instant>,
}

impl Feed {
    pub fn new() -> Feed {
        // SAFETY: a constant of AppKit's.
        let weight = unsafe { NSFontWeightRegular };
        let font = NSFont::monospacedSystemFontOfSize_weight(SIZE, weight);
        let layer = CALayer::new();
        layer.setMasksToBounds(true);
        let mask = soft_edges();
        // SAFETY: the mask is a layer of its own, in no other tree.
        unsafe { layer.setMask(Some(&mask)) };
        layer.setOpacity(0.0);
        Feed {
            layer,
            mask,
            advance: measure("0", &font),
            font,
            rows: VecDeque::new(),
            position: Glide::still(0.0),
            alpha: Glide::still(0.0),
            since: None,
        }
    }

    /// Whether the command has worked for long enough to show its rows.
    pub fn due(&self) -> bool {
        self.since.is_some_and(|since| since.elapsed() >= AFTER)
    }

    /// Forgets the calls: another command begins.
    pub fn clear(&mut self) {
        for row in self.rows.drain(..) {
            row.layer.removeFromSuperlayer();
        }
        self.position = Glide::still(0.0);
        self.since = None;
    }

    /// Takes in what happened. Returns whether it is the first call of the command.
    pub fn add(&mut self, activity: &Activity, mtm: MainThreadMarker) -> bool {
        match activity {
            Activity::Began(step) => {
                let first = self.since.is_none();
                self.since.get_or_insert_with(Instant::now);
                self.push(step, mtm);
                first
            }
            Activity::Ended { id, ok } => {
                if let Some(row) = self.rows.iter_mut().find(|row| row.id == *id) {
                    let now = Instant::now();
                    without_animation(|| {
                        if *ok {
                            paint(&row.time, WHITE, TIME_DONE);
                        } else {
                            paint(&row.name, RED, 1.0);
                            paint(&row.target, RED, 0.8);
                            paint(&row.time, RED, 0.8);
                        }
                        row.ended = Some(now);
                    });
                }
                false
            }
        }
    }

    fn push(&mut self, step: &Step, mtm: MainThreadMarker) {
        let now = Instant::now();
        let layer = CALayer::new();
        let scale = scale(mtm);
        let target = keep_end(&step.target, target_chars(self.advance));
        let text = |text: &str, x: f64| {
            let layer = text_layer(text, &self.font, scale);
            let width = (text.chars().count() as f64 * self.advance).ceil() + 2.0;
            let height = text_height(self.font.ascender());
            let origin = NSPoint::new(x, 0.0);
            layer.setFrame(NSRect::new(origin, NSSize::new(width, height)));
            layer
        };
        let row = Row {
            id: step.id.clone(),
            layer,
            name: text(&short_name(&step.name), 0.0),
            target: text(&target, (NAME_CHARS + NAME_GAP) as f64 * self.advance),
            time: text("0.0s", 0.0),
            started: now,
            ended: None,
            shown: seconds(0.0),
        };
        without_animation(|| {
            paint(&row.name, color(step.kind), 1.0);
            paint(&row.target, WHITE, DIM);
            paint(&row.time, WHITE, TIME_LIVE);
            for part in [&row.name, &row.target, &row.time] {
                row.layer.addSublayer(part);
            }
            row.layer.setOpacity(0.0);
            self.layer.addSublayer(&row.layer);
        });
        self.rows.push_back(row);
        let last = (self.rows.len() - 1) as f64;
        self.position = if reduce_motion() || last == 0.0 {
            Glide::still(last)
        } else {
            self.position.toward(last, now, motion::SWEEP)
        };
    }

    /// Fades the rows in or out.
    pub fn show(&mut self, shown: bool) {
        let to = f64::from(u8::from(shown));
        if self.alpha.to != to {
            let now = Instant::now();
            self.alpha = self.alpha.toward(to, now, if shown { 0.2 } else { 0.1 });
        }
    }

    /// Draws the rows as they are now in a pill `width` wide, at `reveal` times their opacity.
    /// Returns whether something still moves.
    pub fn tick(&mut self, width: f64, reveal: f64) -> bool {
        let now = Instant::now();
        // Those that have left at the top, and one more that is still on its way out.
        while self.position.at(now) >= (ROWS + 1) as f64 {
            if let Some(row) = self.rows.pop_front() {
                row.layer.removeFromSuperlayer();
            }
            self.position.from -= 1.0;
            self.position.to -= 1.0;
        }
        let position = self.position.at(now);
        let advance = self.advance;
        let height = text_height(self.font.ascender());
        let inner = (width - EDGE - PADDING).max(0.0);
        without_animation(|| {
            let size = NSSize::new(width, BOTTOM + PITCH * ROWS as f64);
            self.layer.setFrame(NSRect::new(NSPoint::ZERO, size));
            self.mask.setFrame(NSRect::new(NSPoint::ZERO, size));
            self.layer.setOpacity((self.alpha.at(now) * reveal) as f32);
            for (index, row) in self.rows.iter_mut().enumerate() {
                let rank = position - index as f64;
                let y = BOTTOM + rank * PITCH;
                // The row's text starts where the status above it starts; its time ends where
                // the status's count ends.
                row.layer.setFrame(NSRect::new(
                    NSPoint::new(EDGE, y),
                    NSSize::new(inner, PITCH),
                ));
                // A new one comes up from below.
                let arriving = (1.0 + rank.min(0.0)).clamp(0.0, 1.0);
                row.layer.setOpacity((row_alpha(rank) * arriving) as f32);
                let elapsed = row
                    .ended
                    .unwrap_or(now)
                    .saturating_duration_since(row.started);
                let took = seconds(elapsed.as_secs_f64());
                if row.shown != took {
                    // SAFETY: a text layer takes an NSString.
                    unsafe { row.time.setString(Some(&NSString::from_str(&took))) };
                    row.shown = took;
                }
                let chars = row.shown.chars().count() as f64;
                let width = (chars * advance).ceil();
                row.time.setFrame(NSRect::new(
                    NSPoint::new(inner - width, 0.0),
                    NSSize::new(width + 2.0, height),
                ));
            }
        });
        // A call still at work keeps the clock running, so its time goes on ticking.
        let ticking = reveal > 0.0
            && self.alpha.at(now) > 0.0
            && self.rows.iter().any(|row| row.ended.is_none());
        self.position.moving(now) || self.alpha.moving(now) || ticking
    }
}

fn paint(layer: &CATextLayer, (r, g, b): (f64, f64, f64), alpha: f64) {
    let color = NSColor::colorWithSRGBRed_green_blue_alpha(r, g, b, alpha).CGColor();
    layer.setForegroundColor(Some(&color));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_step_names_the_tool_and_what_it_works_on() {
        let row = |tool: &str, input: Value| {
            step("1", tool, &input)
                .map(|step| (step.kind, format!("{} {}", step.name, step.target)))
        };
        let home = std::env::home_dir().unwrap();
        for (tool, input, kind, line) in [
            (
                "Read",
                json!({ "file_path": home.join("dev/app.rs") }),
                Kind::Read,
                "Read ~/dev/app.rs",
            ),
            (
                "Bash",
                json!({ "command": "git status\n  --short", "description": "Look" }),
                Kind::Shell,
                "Bash git status --short",
            ),
            (
                "mcp__huss__open_url",
                json!({ "url": "https://www.github.com/a/b/?token=x#y" }),
                Kind::Web,
                "open_url github.com/a/b",
            ),
            (
                "mcp__huss__open_app",
                json!({ "app": "Safari" }),
                Kind::Act,
                "open_app Safari",
            ),
            ("mcp__pageboy__act", json!({}), Kind::Web, "act "),
            ("mcp__cue__act", json!({}), Kind::Act, "act "),
            (
                "mcp__cue__read_screen",
                json!({}),
                Kind::Act,
                "read_screen ",
            ),
            ("mcp__other__thing", json!({}), Kind::Other, "thing "),
        ] {
            assert_eq!(row(tool, input), Some((kind, line.into())), "{tool}");
        }
        // These have a place of their own.
        assert_eq!(row("mcp__huss__report_status", json!({})), None);
        assert_eq!(row("mcp__huss__ask_user", json!({})), None);
    }

    #[test]
    fn a_long_target_keeps_its_end() {
        assert_eq!(keep_end("src/app.rs", 10), "src/app.rs");
        assert_eq!(keep_end("a/src/app.rs", 10), "…rc/app.rs");
        assert_eq!(keep_end("日本語のファイル", 4), "…ァイル");
        assert_eq!(keep_end("abc", 0), "");
    }

    #[test]
    fn older_rows_fade_until_they_are_gone() {
        assert_eq!(row_alpha(0.0), 1.0);
        assert_eq!(row_alpha(2.0), FADES[2]);
        assert_eq!(row_alpha(3.0), 0.0);
        assert_eq!(row_alpha(9.5), 0.0);
        assert!(row_alpha(0.5) < row_alpha(0.0) && row_alpha(0.5) > row_alpha(1.0));
        assert!(row_alpha(2.5) > 0.0);
    }

    #[test]
    fn the_rows_fit_below_the_line_of_work() {
        assert!(BOTTOM + PITCH * ROWS as f64 <= HEIGHT);
    }

    #[test]
    fn every_tool_fits_its_column() {
        for (name, short) in [
            ("Bash", "Bash"),
            ("WebFetch", "Fetch"),
            ("start_claude_session", "Start"),
            ("remember", "Remember"),
            ("menu", "Menu"),
            ("get_library_docs", "Get_lib…"),
            ("", ""),
        ] {
            assert_eq!(short_name(name), short);
            assert!(short.chars().count() <= NAME_CHARS);
        }
    }

    #[test]
    fn a_call_shows_its_time_in_four_characters_at_most() {
        assert_eq!(seconds(0.0), "0.0s");
        assert_eq!(seconds(0.44), "0.4s");
        assert_eq!(seconds(9.94), "9.9s");
        assert_eq!(seconds(9.95), "10s");
        assert_eq!(seconds(12.3), "12s");
        assert_eq!(seconds(10_000.0), "999s");
        for secs in [0.0, 0.44, 9.94, 9.95, 12.3, 10_000.0] {
            assert!(seconds(secs).chars().count() <= TIME_CHARS, "{secs}");
        }
    }

    #[test]
    fn a_row_keeps_room_for_its_time_on_the_right() {
        let advance = 6.6;
        let target = target_chars(advance);
        assert_eq!(target, 39);
        let columns = NAME_CHARS + NAME_GAP + target + TIME_GAP + TIME_CHARS;
        assert!(columns as f64 * advance <= WIDTH - EDGE - PADDING);
    }
}
