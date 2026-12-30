//! Where the user is: the app and window in front, the page or document in it, the field with the
//! keyboard, what is selected and the text in view. A model gets this before it answers, so it
//! finds what the words are about first and does not guess at it.
//!
//! All of it is read on this Mac through Accessibility and the window list, within [`BUDGET`], and
//! stays in memory. Password fields and password apps are never read.

use crate::ffi::*;
use crate::hlog;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSPoint, NSRect, NSSize, NSString, NSURL};
use std::collections::HashSet;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// How long the reading of a window may take, and one question to its app, in seconds.
const BUDGET: Duration = Duration::from_millis(400);
const CALL: f32 = 0.15;
/// How long a browser gets to describe its page, the first time it is asked.
const FIRST: Duration = Duration::from_millis(1200);
/// The most elements read, how deep, and the most text kept, in characters.
const ELEMENTS: usize = 3000;
const DEPTH: usize = 60;
const TEXT: usize = 6000;
const SELECTED: usize = 2000;
const NAME: usize = 160;
/// How many other windows are named.
const OTHERS: usize = 5;
/// Windows smaller than this are palettes and the like.
const SMALL: f64 = 80.0;
/// Apps that hold passwords: only their name is given.
const SECRET: [&str; 6] = [
    "1Password",
    "Passwords",
    "Bitwarden",
    "Keychain Access",
    "KeePassXC",
    "Dashlane",
];
/// Browsers that describe their pages only after `AXEnhancedUserInterface`. Other apps are not
/// sent that, since it can disturb how their windows move.
const BROWSERS: [&str; 9] = [
    "Google Chrome",
    "Chromium",
    "Microsoft Edge",
    "Brave Browser",
    "Arc",
    "Vivaldi",
    "Opera",
    "Firefox",
    "Zen",
];

/// What is in front of the user. What could not be read is empty.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Place {
    pub app: String,
    pub window: String,
    /// The address of the page or document, without its query.
    pub address: String,
    /// The field with the keyboard: what it is called.
    pub field: String,
    pub selected: String,
    /// The text in view in the window.
    pub text: String,
    /// Other windows that can be seen.
    pub others: Vec<String>,
}

impl Place {
    /// The place in words, for a model.
    pub fn describe(&self) -> String {
        let mut said = String::new();
        for (name, value) in [
            ("App", &self.app),
            ("Window", &self.window),
            ("Address", &self.address),
            ("Keyboard in", &self.field),
        ] {
            if !value.is_empty() {
                said.push_str(&format!("{name}: {value}\n"));
            }
        }
        if !self.others.is_empty() {
            said.push_str(&format!("Also visible: {}\n", self.others.join("; ")));
        }
        for (name, value) in [("Selected", &self.selected), ("Text in view", &self.text)] {
            if !value.is_empty() {
                said.push_str(&format!("{name}:\n<<<\n{value}\n>>>\n"));
            }
        }
        said
    }
}

/// Finds where the user is now. Not for the main thread: the app in front may be slow to answer.
pub fn here() -> Result<Place, String> {
    let windows = windows();
    let own = std::process::id() as i32;
    let mut windows = windows.iter().filter(|window| window.pid != own);
    let front = windows.next().ok_or("there is no window")?;
    let mut place = Place {
        app: front.app.clone(),
        others: others(front, windows),
        ..Place::default()
    };
    if SECRET.contains(&front.app.as_str()) {
        return Ok(place);
    }
    place.window = front.title.clone();
    // SAFETY: documented Accessibility calls; every object they give is owned from then on.
    unsafe {
        if AXIsProcessTrusted() {
            read(front, &mut place);
        }
    }
    Ok(place)
}

/// How long a place read once is offered again before it is read anew.
const KEEP: Duration = Duration::from_secs(2);

/// The last place read, for a caller that cannot wait, and when a reading last began.
struct Recent {
    place: Option<Place>,
    at: Option<Instant>,
}

static RECENT: Mutex<Recent> = Mutex::new(Recent {
    place: None,
    at: None,
});
/// One reading at a time: a slow app holds up no other reading and no caller.
static READING: AtomicBool = AtomicBool::new(false);

/// The last place read, at once, without waiting: `None` until the first reading is done. A
/// place older than [KEEP] starts a new reading in the background. Never blocks.
pub fn recent() -> Option<Place> {
    let recent = RECENT.lock().unwrap_or_else(|e| e.into_inner());
    if recent.at.is_none_or(|at| at.elapsed() >= KEEP) {
        refresh();
    }
    recent.place.clone()
}

/// Starts a reading in the background, so the next [recent] has a fresh place, without waiting.
pub fn prewarm() {
    let _ = recent();
}

fn refresh() {
    if READING.swap(true, Ordering::SeqCst) {
        return;
    }
    let started = std::thread::Builder::new()
        .name("huss-place".into())
        .spawn(|| {
            let place = here().ok();
            {
                let mut recent = RECENT.lock().unwrap_or_else(|e| e.into_inner());
                if place.is_some() {
                    recent.place = place;
                }
                recent.at = Some(Instant::now());
            }
            READING.store(false, Ordering::SeqCst);
        });
    if started.is_err() {
        READING.store(false, Ordering::SeqCst);
    }
}

/// A window on the screen, as the window server lists it.
#[derive(Clone, Debug, PartialEq)]
struct Window {
    pid: i32,
    app: String,
    /// Empty without the Screen Recording permission.
    title: String,
    frame: NSRect,
}

impl Window {
    fn name(&self) -> String {
        if self.title.is_empty() {
            self.app.clone()
        } else {
            format!("{} ({})", self.app, self.title)
        }
    }
}

/// The ordinary windows on the screen, the one in front first.
fn windows() -> Vec<Window> {
    // SAFETY: the list is an array of dictionaries with string keys, owned by us.
    let list = unsafe {
        let list = CGWindowListCopyWindowInfo(
            kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements,
            0,
        );
        Retained::from_raw(list as *mut NSArray<NSDictionary<NSString, AnyObject>>)
    };
    let Some(list) = list else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|entry| {
            let get = |key: &str| entry.objectForKey(&NSString::from_str(key));
            let number = |key: &str| Some(get(key)?.downcast::<NSNumber>().ok()?.as_f64());
            let text = |key: &str| Some(get(key)?.downcast::<NSString>().ok()?.to_string());
            let bounds = get("kCGWindowBounds")?.downcast::<NSDictionary>().ok()?;
            let side = |key: &str| {
                let value = bounds.objectForKey(&NSString::from_str(key))?;
                Some(value.downcast::<NSNumber>().ok()?.as_f64())
            };
            let frame = NSRect::new(
                NSPoint::new(side("X")?, side("Y")?),
                NSSize::new(side("Width")?, side("Height")?),
            );
            let shown = number("kCGWindowLayer")? == 0.0
                && number("kCGWindowAlpha")? > 0.0
                && frame.size.width >= SMALL
                && frame.size.height >= SMALL;
            shown.then(|| Window {
                pid: number("kCGWindowOwnerPID").unwrap_or_default() as i32,
                app: text("kCGWindowOwnerName").unwrap_or_default(),
                title: clip(&text("kCGWindowName").unwrap_or_default(), NAME),
                frame,
            })
        })
        .collect()
}

/// The names of the windows behind `front` that are not hidden behind another one.
fn others<'a>(front: &'a Window, behind: impl Iterator<Item = &'a Window>) -> Vec<String> {
    let mut above = vec![front];
    let mut names = Vec::new();
    for window in behind {
        let hidden = above.iter().any(|other| within(window.frame, other.frame));
        above.push(window);
        let name = if SECRET.contains(&window.app.as_str()) {
            window.app.clone()
        } else {
            window.name()
        };
        if !hidden && !names.contains(&name) && names.len() < OTHERS {
            names.push(name);
        }
    }
    names
}

fn within(a: NSRect, b: NSRect) -> bool {
    a.origin.x >= b.origin.x
        && a.origin.y >= b.origin.y
        && a.origin.x + a.size.width <= b.origin.x + b.size.width
        && a.origin.y + a.size.height <= b.origin.y + b.size.height
}

/// Whether `a` and `b` share some of the screen.
fn meet(a: NSRect, b: NSRect) -> bool {
    a.origin.x < b.origin.x + b.size.width
        && b.origin.x < a.origin.x + a.size.width
        && a.origin.y < b.origin.y + b.size.height
        && b.origin.y < a.origin.y + a.size.height
}

/// An element of an app's window, or a value of one.
type Element = Retained<AnyObject>;

/// The attribute `name` of `element`.
unsafe fn get(element: &AnyObject, name: &str) -> Option<Element> {
    let name = NSString::from_str(name);
    let mut value: CFTypeRef = std::ptr::null();
    let error = unsafe {
        AXUIElementCopyAttributeValue(
            std::ptr::from_ref(element).cast(),
            (&raw const *name).cast(),
            &mut value,
        )
    };
    // Owned even beside an error.
    let value = unsafe { Retained::from_raw(value as *mut AnyObject) };
    value.filter(|_| error == 0)
}

fn text(value: Option<Element>) -> String {
    value
        .and_then(|value| value.downcast::<NSString>().ok())
        .map(|text| text.to_string())
        .unwrap_or_default()
}

fn list(value: Option<Element>) -> Vec<Element> {
    value
        .and_then(|value| value.downcast::<NSArray>().ok())
        .map(|list| list.iter().collect())
        .unwrap_or_default()
}

/// An address attribute, which is a URL or a string.
fn address(value: Option<Element>) -> String {
    let Some(value) = value else {
        return String::new();
    };
    let whole = match value.downcast::<NSURL>() {
        Ok(url) => url.absoluteString().map(|url| url.to_string()).unwrap_or_default(),
        Err(value) => text(Some(value)),
    };
    plain_address(&whole)
}

/// `address` without what may be secret in it: its query, its fragment and a login.
fn plain_address(address: &str) -> String {
    let address = address.split(['?', '#']).next().unwrap_or_default();
    let address = match address.split_once("://") {
        Some((scheme, rest)) => {
            let host = rest.find('/').unwrap_or(rest.len());
            let from = rest[..host].rfind('@').map_or(0, |at| at + 1);
            format!("{scheme}://{}", &rest[from..])
        }
        // Such as data: and about:, which say nothing of where it is.
        None => String::new(),
    };
    clip(&address, 2 * NAME)
}

fn frame(value: Option<Element>) -> Option<NSRect> {
    let value = value?;
    let mut frame = NSRect::ZERO;
    // SAFETY: it checks that the value is a rectangle.
    let good = unsafe {
        CFGetTypeID((&raw const *value).cast()) == AXValueGetTypeID()
            && AXValueGetValue(
                (&raw const *value).cast(),
                kAXValueCGRectType,
                (&raw mut frame).cast(),
            )
    };
    good.then_some(frame)
}

/// Browsers and Electron apps describe their pages only once someone asks. Asks `app` that, the
/// first time, and says whether it may be building the description now.
unsafe fn wake(element: &AnyObject, window: &Window) -> bool {
    static AWAKE: Mutex<Option<HashSet<i32>>> = Mutex::new(None);
    let mut awake = AWAKE.lock().unwrap_or_else(|e| e.into_inner());
    if !awake.get_or_insert_default().insert(window.pid) {
        return false;
    }
    let set = |name: &str| {
        let (name, yes) = (NSString::from_str(name), NSNumber::new_bool(true));
        unsafe {
            AXUIElementSetAttributeValue(
                std::ptr::from_ref(element).cast(),
                (&raw const *name).cast(),
                (&raw const *yes).cast(),
            ) == 0
        }
    };
    if set("AXManualAccessibility") {
        return true;
    }
    let browser = BROWSERS.iter().any(|name| window.app.starts_with(name));
    if browser {
        // Chrome does as it is asked, and says that it does not.
        set("AXEnhancedUserInterface");
    }
    browser
}

/// Reads what the app of `front` tells about its window into `place`.
unsafe fn read(front: &Window, place: &mut Place) {
    unsafe {
        let Some(app) = Retained::from_raw(AXUIElementCreateApplication(front.pid) as *mut AnyObject)
        else {
            return;
        };
        // For the whole process: nothing else in Huss asks other apps anything this way.
        if let Some(all) = Retained::from_raw(AXUIElementCreateSystemWide() as *mut AnyObject) {
            AXUIElementSetMessagingTimeout((&raw const *all).cast(), CALL);
        }
        let woken = wake(&app, front);
        let Some(window) = get(&app, "AXFocusedWindow").or_else(|| get(&app, "AXMainWindow")) else {
            return;
        };
        let title = clip(&text(get(&window, "AXTitle")), NAME);
        if !title.is_empty() {
            place.window = title;
        }
        place.address = address(get(&window, "AXDocument"));
        // A password is being typed somewhere: leave all of the text alone.
        if IsSecureEventInputEnabled() {
            return;
        }
        if let Some(focus) = get(&app, "AXFocusedUIElement")
            && !secret(&focus)
        {
            place.field = field(&focus);
            place.selected = clip(text(get(&focus, "AXSelectedText")).trim(), SELECTED);
        }
        let bounds = frame(get(&window, "AXFrame")).unwrap_or(front.frame);
        let first = Instant::now();
        loop {
            let mut walk = Walk::new(bounds);
            walk.visit(&window, 0);
            if walk.page || !woken || first.elapsed() >= FIRST {
                if !walk.address.is_empty() {
                    place.address = walk.address;
                }
                place.text = walk.text.finish();
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Whether `element` holds a password.
unsafe fn secret(element: &AnyObject) -> bool {
    unsafe {
        text(get(element, "AXRole")) == "AXSecureTextField"
            || text(get(element, "AXSubrole")) == "AXSecureTextField"
    }
}

/// What the field `element` is called, such as "text field \"Search\"". Empty for one that is not
/// typed in.
unsafe fn field(element: &AnyObject) -> String {
    let kind = match text(unsafe { get(element, "AXRole") }).as_str() {
        "AXTextField" | "AXSearchField" => "text field",
        "AXTextArea" => "text area",
        "AXComboBox" => "combo box",
        _ => return String::new(),
    };
    let name = ["AXTitle", "AXDescription", "AXPlaceholderValue"]
        .into_iter()
        .map(|name| text(unsafe { get(element, name) }))
        .map(|name| name.split_whitespace().collect::<Vec<_>>().join(" "))
        .find(|name| !name.is_empty());
    match name {
        Some(name) => format!("{kind} \"{}\"", clip(&name, NAME)),
        None => kind.into(),
    }
}

/// Text put together from pieces of a window, line by line.
#[derive(Default)]
struct Lines {
    text: String,
    size: usize,
    last: String,
    /// The middle of the last piece's line on the screen.
    middle: Option<f64>,
}

impl Lines {
    fn full(&self) -> bool {
        self.size >= TEXT
    }

    /// Adds `piece`, on the line of the one before when it stands beside it.
    fn add(&mut self, piece: &str, at: Option<NSRect>) {
        let piece = tidy(piece);
        let piece = piece.as_str();
        // A label and the text in it often say the same.
        if piece.is_empty() || piece == self.last || self.full() {
            return;
        }
        let middle = at.map(|at| at.origin.y + at.size.height / 2.0);
        if !self.text.is_empty() {
            let beside = self
                .middle
                .zip(middle)
                .is_some_and(|(a, b)| (a - b).abs() < 4.0);
            self.text.push(if beside { ' ' } else { '\n' });
        }
        let piece = clip(piece, TEXT - self.size);
        self.size += piece.chars().count() + 1;
        self.text.push_str(&piece);
        self.last = piece;
        self.middle = middle;
    }

    fn finish(self) -> String {
        self.text
    }
}

/// `text` without empty lines, the lines that terminals draw and the spaces they fill up with.
/// What stands at the start of a line stays, since code is read by it.
fn tidy(text: &str) -> String {
    let drawn = |c: char| c.is_whitespace() || ('\u{2500}'..='\u{259f}').contains(&c);
    let mut lines = Vec::new();
    for line in text.lines() {
        let line = line.trim_matches(|c| ('\u{2500}'..='\u{259f}').contains(&c)).trim_end();
        if line.chars().all(drawn) {
            continue;
        }
        let words = line.trim_start();
        let mut kept = line[..line.len() - words.len()].to_owned();
        let mut gap = 0;
        for c in words.chars() {
            gap = if c == ' ' { gap + 1 } else { 0 };
            if gap <= 2 {
                kept.push(c);
            }
        }
        lines.push(kept);
    }
    lines.join("\n").trim().to_owned()
}

/// Goes through the elements of a window for the text in view.
struct Walk {
    bounds: NSRect,
    until: Instant,
    seen: usize,
    text: Lines,
    /// The address of the page in the window.
    address: String,
    /// A page was found and read: the buttons and tabs around it are not worth the room.
    page: bool,
}

impl Walk {
    fn new(bounds: NSRect) -> Walk {
        Walk {
            bounds,
            until: Instant::now() + BUDGET,
            seen: 0,
            text: Lines::default(),
            address: String::new(),
            page: false,
        }
    }

    fn done(&self) -> bool {
        self.page || self.text.full() || self.seen >= ELEMENTS || Instant::now() >= self.until
    }

    unsafe fn visit(&mut self, element: &AnyObject, depth: usize) {
        if depth > DEPTH || self.done() {
            return;
        }
        self.seen += 1;
        let names = [
            "AXRole", "AXSubrole", "AXFrame", "AXTitle", "AXDescription", "AXVisibleRows",
            "AXVisibleChildren", "AXChildren",
        ]
        .map(NSString::from_str);
        let names = NSArray::from_retained_slice(&names);
        let mut values: CFTypeRef = std::ptr::null();
        // SAFETY: the values come as an array, one for each name; a missing one is an error value,
        // which is neither text nor a list.
        let values = unsafe {
            AXUIElementCopyMultipleAttributeValues(
                std::ptr::from_ref(element).cast(),
                (&raw const *names).cast(),
                0,
                &mut values,
            );
            list(Retained::from_raw(values as *mut AnyObject))
        };
        let value = |at: usize| values.get(at).cloned();
        let role = text(value(0));
        if role == "AXSecureTextField" || text(value(1)) == "AXSecureTextField" {
            return;
        }
        let at = frame(value(2));
        // What is scrolled out of view goes with all that is in it.
        if at.is_some_and(|at| {
            at.size.width > 0.0 && at.size.height > 0.0 && !meet(at, self.bounds)
        }) {
            return;
        }
        let named = || {
            let title = text(value(3));
            if title.trim().is_empty() { text(value(4)) } else { title }
        };
        match role.as_str() {
            "AXMenuBar" | "AXScrollBar" | "AXSplitter" => return,
            "AXStaticText" | "AXTextField" | "AXSearchField" | "AXComboBox" => {
                self.text.add(&text(unsafe { get(element, "AXValue") }), at);
                return;
            }
            "AXTextArea" => {
                self.text.add(&unsafe { in_view(element) }, at);
                return;
            }
            "AXButton" | "AXImage" | "AXCheckBox" | "AXRadioButton" | "AXPopUpButton" => {
                self.text.add(&named(), at);
                return;
            }
            _ => {}
        }
        let page = role == "AXWebArea";
        let around = page.then(|| std::mem::take(&mut self.text));
        if page && self.address.is_empty() {
            self.address = address(unsafe { get(element, "AXURL") });
        }
        let inside = (5..8)
            .map(|at| list(value(at)))
            .find(|list| !list.is_empty())
            .unwrap_or_default();
        for child in inside {
            unsafe { self.visit(&child, depth + 1) };
        }
        if let Some(around) = around {
            if self.text.text.is_empty() {
                self.text = around;
            } else {
                self.page = true;
            }
        }
    }
}

/// The part of a text area that is in view. The whole of it may be megabytes, as in a terminal.
unsafe fn in_view(element: &AnyObject) -> String {
    unsafe {
        if let Some(range) = get(element, "AXVisibleCharacterRange") {
            let name = NSString::from_str("AXStringForRange");
            let mut value: CFTypeRef = std::ptr::null();
            let error = AXUIElementCopyParameterizedAttributeValue(
                std::ptr::from_ref(element).cast(),
                (&raw const *name).cast(),
                (&raw const *range).cast(),
                &mut value,
            );
            let value = Retained::from_raw(value as *mut AnyObject);
            let shown = text(value.filter(|_| error == 0));
            if !shown.trim().is_empty() {
                return shown;
            }
        }
        // The end is where a terminal or a chat is.
        end_of(&text(get(element, "AXValue")), TEXT / 2)
    }
}

fn end_of(text: &str, most: usize) -> String {
    let size = text.chars().count();
    text.chars().skip(size.saturating_sub(most)).collect()
}

/// `text` cut to `most` characters, the last of which then is an ellipsis.
fn clip(text: &str, most: usize) -> String {
    if text.chars().count() <= most {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(most.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// `huss where [SECONDS]`: prints where the user is, `seconds` from now, to try it out.
pub fn show(seconds: u64) -> Result<(), String> {
    std::thread::sleep(Duration::from_secs(seconds));
    let start = Instant::now();
    let place = here()?;
    let took = start.elapsed().as_millis();
    if !unsafe { AXIsProcessTrusted() } {
        hlog!("only the names of windows: this terminal has no Accessibility permission");
    }
    println!("{}\n({took} ms, {} characters)", place.describe(), place.text.chars().count());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, w: f64, h: f64) -> NSRect {
        NSRect::new(NSPoint::new(x, y), NSSize::new(w, h))
    }

    fn window(app: &str, title: &str, frame: NSRect) -> Window {
        Window {
            pid: 1,
            app: app.into(),
            title: title.into(),
            frame,
        }
    }

    #[test]
    fn a_place_is_described_by_what_is_known_of_it() {
        let place = Place {
            app: "Safari".into(),
            window: "Pricing".into(),
            address: "https://example.com/pricing".into(),
            selected: "Pro".into(),
            text: "Pro is $20".into(),
            others: vec!["Zoom (Standup)".into()],
            ..Place::default()
        };
        assert_eq!(
            place.describe(),
            "App: Safari\nWindow: Pricing\nAddress: https://example.com/pricing\n\
             Also visible: Zoom (Standup)\nSelected:\n<<<\nPro\n>>>\n\
             Text in view:\n<<<\nPro is $20\n>>>\n"
        );
        assert_eq!(Place::default().describe(), "");
    }

    #[test]
    fn windows_that_are_covered_are_not_named() {
        let front = window("Notes", "Plan", rect(0.0, 0.0, 500.0, 500.0));
        let behind = [
            window("Mail", "Inbox", rect(10.0, 10.0, 400.0, 400.0)),
            window("Zoom", "Standup", rect(400.0, 0.0, 500.0, 500.0)),
            window("Zoom", "Standup", rect(900.0, 0.0, 500.0, 500.0)),
            window("1Password", "My bank", rect(0.0, 600.0, 500.0, 500.0)),
        ];
        assert_eq!(others(&front, behind.iter()), ["Zoom (Standup)", "1Password"]);
    }

    #[test]
    fn an_address_leaves_out_what_may_be_secret() {
        assert_eq!(
            plain_address("https://me:pw@example.com/a@b?token=x#y"),
            "https://example.com/a@b"
        );
        assert_eq!(plain_address("file:///Users/me/a.txt"), "file:///Users/me/a.txt");
        assert_eq!(plain_address("data:text/html,hello"), "");
        assert_eq!(plain_address(""), "");
    }

    #[test]
    fn pieces_beside_each_other_make_a_line() {
        let mut lines = Lines::default();
        lines.add("Total", Some(rect(0.0, 10.0, 50.0, 20.0)));
        lines.add("$42", Some(rect(60.0, 11.0, 50.0, 20.0)));
        lines.add(" $42 ", Some(rect(60.0, 11.0, 50.0, 20.0)));
        lines.add("Pay", Some(rect(0.0, 40.0, 50.0, 20.0)));
        lines.add("  ", None);
        assert_eq!(lines.finish(), "Total $42\nPay");
    }

    #[test]
    fn what_a_terminal_draws_takes_no_room() {
        assert_eq!(
            tidy("╭──────╮\n│ ok          12 ms   │\n\n   \n    let a = 1;   \n╰──╯"),
            "ok  12 ms\n    let a = 1;"
        );
        assert_eq!(tidy(" \n "), "");
    }

    #[test]
    fn long_text_is_cut_between_characters() {
        let mut lines = Lines::default();
        lines.add(&"好".repeat(TEXT + 10), None);
        assert!(lines.full());
        assert_eq!(lines.finish().chars().count(), TEXT);
        assert_eq!(clip("好好好", 2), "好…");
        assert_eq!(end_of("一二三", 2), "二三");
    }
}
