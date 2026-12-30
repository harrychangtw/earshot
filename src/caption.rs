//! The small line at the foot of the capsule while the live monitor runs: what it has been given
//! as its context, a question it answers while an earlier answer is up, or, while the pointer is on
//! the capsule, how to give it a context. It stands in the
//! room that the box to type in takes when that opens, so the box closes down onto it, and it
//! keeps to its place while the capsule grows and shrinks above it.
//! Main thread only.

use crate::content::{EDGE, medium, regular};
use crate::monitor::{Attached, Kind};
use crate::motion;
use crate::place;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSColor, NSFont, NSFontAttributeName, NSForegroundColorAttributeName, NSImage,
    NSImageSymbolConfiguration, NSImageView, NSLineBreakMode,
    NSTextField, NSView,
};
use objc2_foundation::{
    NSAttributedString, NSDictionary, NSMutableAttributedString, NSPoint, NSRect, NSSize, NSString,
};
use std::time::Instant;

/// How much taller the capsule is with the line.
pub const ROOM: f64 = 21.0;
/// From the capsule's foot to the line.
const BASE: f64 = 11.0;
const SIZE: f64 = 11.0;
/// The icon before the name of a context, and from its left end to the name.
const ICON: f64 = 13.0;
const ICON_ROOM: f64 = 18.0;
/// What a label keeps free before its text.
const INSET: f64 = 2.0;
/// The greys of what the line is about, and of what it says.
const DIM: f64 = 0.42;
const LIT: f64 = 0.68;
/// Both of a question that is being answered: it is news.
const NEWS: (f64, f64) = (0.7, 1.0);
/// The widest the capsule gets for the line; a longer one is cut.
const MOST: f64 = place::WORK - 80.0;

/// What the line says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
    /// What is attached.
    Context(Attached),
    /// The question that is being answered while an earlier answer is up.
    Answering(String),
    /// How to attach something, or something else.
    Hint { change: bool },
}

impl Line {
    fn words(&self) -> (&str, &str) {
        match self {
            Line::Context(it) => ("", &it.name),
            Line::Answering(question) => ("Answering: ", question),
            Line::Hint { change: false } => ("⇧⇧ ", "add context"),
            Line::Hint { change: true } => ("⇧⇧ ", "change context"),
        }
    }

    /// The symbol before it.
    fn symbol(&self) -> Option<&'static str> {
        let Line::Context(it) = self else {
            return None;
        };
        Some(match it.kind {
            Kind::Folder => "folder.fill",
            Kind::File => "doc.text.fill",
            Kind::Note => "text.quote",
            Kind::Several => "square.stack.fill",
        })
    }
}

/// A line on show, or on its way out.
struct Shown {
    line: Line,
    label: Retained<NSTextField>,
    icon: Option<Retained<NSImageView>>,
    natural: NSSize,
}

impl Shown {
    fn remove(&self) {
        self.label.removeFromSuperview();
        if let Some(icon) = &self.icon {
            icon.removeFromSuperview();
        }
    }

    fn alpha(&self) -> f64 {
        self.label.alphaValue()
    }

    fn set_alpha(&self, alpha: f64) {
        self.label.setAlphaValue(alpha);
        if let Some(icon) = &self.icon {
            icon.setAlphaValue(alpha);
        }
    }

    /// Where its text begins, from the capsule's edge.
    fn left(&self) -> f64 {
        EDGE + if self.icon.is_some() { ICON_ROOM } else { 0.0 }
    }
}

pub struct Caption {
    pub view: Retained<NSView>,
    now: Option<Shown>,
    old: Option<Shown>,
    /// When the line last changed.
    since: Instant,
}

impl Caption {
    pub fn new(mtm: MainThreadMarker) -> Caption {
        let size = NSSize::new(0.0, BASE + ROOM);
        let view = NSView::initWithFrame(NSView::alloc(mtm), NSRect::new(NSPoint::ZERO, size));
        Caption {
            view,
            now: None,
            old: None,
            since: Instant::now(),
        }
    }

    /// Fades `line` into the place of the one on show, or that one out with `None`.
    pub fn say(&mut self, line: Option<Line>, animate: bool) {
        if self.now.as_ref().map(|shown| &shown.line) == line.as_ref() {
            return;
        }
        if let Some(old) = self.old.take() {
            old.remove();
        }
        self.old = self.now.take();
        self.now = line.map(|line| {
            let label = label(&line, self.view.mtm());
            let natural = label.frame().size;
            self.view.addSubview(&label);
            let icon = line.symbol().and_then(|name| icon(name, self.view.mtm()));
            if let Some(icon) = &icon {
                // In the middle of the small letters beside it.
                let y = BASE + (natural.height - ICON) / 2.0;
                icon.setFrame(NSRect::new(NSPoint::new(EDGE, y), NSSize::new(ICON, ICON)));
                self.view.addSubview(icon);
            }
            let shown = Shown {
                line,
                label,
                icon,
                natural,
            };
            shown.set_alpha(0.0);
            shown
        });
        self.since = Instant::now();
        if !animate {
            self.settle();
        }
    }

    /// Takes the line away at once.
    pub fn clear(&mut self) {
        self.say(None, false);
    }

    /// Ends the change under way.
    fn settle(&mut self) {
        if let Some(old) = self.old.take() {
            old.remove();
        }
        if let Some(shown) = &self.now {
            shown.set_alpha(1.0);
        }
    }

    /// Fits the line in a capsule `width` wide.
    pub fn fit(&self, width: f64) {
        self.view.setFrameSize(NSSize::new(width, BASE + ROOM));
        for shown in self.now.iter().chain(&self.old) {
            let frame = frame(shown.natural, shown.left(), width);
            if shown.label.frame() != frame {
                shown.label.setFrame(frame);
            }
        }
    }

    /// One frame of the change from one line to another. Returns whether there is more of it.
    pub fn tick(&mut self) -> bool {
        let t = self.since.elapsed().as_secs_f64();
        if let Some(old) = &self.old {
            // One that had hardly come up does not flash on its way out.
            let alpha = motion::leaving_alpha(t).min(old.alpha());
            old.set_alpha(alpha);
        }
        if let Some(shown) = &self.now {
            let alpha = motion::arriving_alpha(t).max(shown.alpha());
            shown.set_alpha(alpha);
        }
        let moving = t < motion::MORPH;
        if !moving {
            self.settle();
        }
        moving
    }
}

/// Where a label of its `natural` size goes in a capsule `width` wide, for its text to begin at
/// `left` and end at the right margin.
fn frame(natural: NSSize, left: f64, width: f64) -> NSRect {
    let left = left - INSET;
    let wide = natural.width.min((width - left - EDGE + INSET).max(0.0));
    NSRect::new(
        NSPoint::new(left, BASE),
        NSSize::new(wide, natural.height),
    )
}

/// The width the capsule needs for the name of a context, when that is more than `least`, the width
/// it has anyway.
pub fn width(it: &Attached, least: f64, mtm: MainThreadMarker) -> f64 {
    let line = Line::Context(it.clone());
    let text = label(&line, mtm).frame().size.width - 2.0 * INSET;
    fitting(text + ICON_ROOM, least)
}

fn fitting(text: f64, least: f64) -> f64 {
    let wide = text + 2.0 * EDGE;
    if wide <= least {
        least
    } else {
        place::step(wide).min(MOST)
    }
}

/// A small grey symbol of the system's.
fn icon(name: &str, mtm: MainThreadMarker) -> Option<Retained<NSImageView>> {
    let name = NSString::from_str(name);
    let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(&name, None)?;
    let look = NSImageSymbolConfiguration::configurationWithPointSize_weight(SIZE - 1.0, medium());
    let image = image.imageWithSymbolConfiguration(&look)?;
    let view = NSImageView::imageViewWithImage(&image, mtm);
    view.setContentTintColor(Some(&NSColor::colorWithWhite_alpha(1.0, DIM)));
    Some(view)
}

fn label(line: &Line, mtm: MainThreadMarker) -> Retained<NSTextField> {
    let (about, says) = line.words();
    let text = NSMutableAttributedString::new();
    let (dim, lit) = match line {
        Line::Answering(_) => NEWS,
        _ => (DIM, LIT),
    };
    for (words, grey) in [(about, dim), (says, lit)] {
        let font = NSFont::systemFontOfSize_weight(SIZE, regular());
        let color = NSColor::colorWithWhite_alpha(1.0, grey);
        let (font, color): (&AnyObject, &AnyObject) = (&font, &color);
        // SAFETY: AppKit's own keys, each with the kind of object it takes.
        let words = unsafe {
            let keys = [NSFontAttributeName, NSForegroundColorAttributeName];
            NSAttributedString::new_with_attributes(
                &NSString::from_str(words),
                &NSDictionary::from_slices(&keys, &[font, color]),
            )
        };
        text.appendAttributedString(&words);
    }
    let label = NSTextField::labelWithAttributedString(&text, mtm);
    label.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    label.sizeToFit();
    label
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_keeps_the_capsules_width_when_it_fits_and_its_padding_when_it_does_not() {
        assert_eq!(fitting(100.0, 204.0), 204.0);
        assert_eq!(fitting(170.0, 204.0), 240.0);
        assert_eq!(fitting(2000.0, 204.0), MOST);
        let short = frame(NSSize::new(100.0, 14.0), EDGE, 204.0);
        assert_eq!((short.origin.x, short.size.width), (EDGE - INSET, 100.0));
        let long = frame(NSSize::new(2000.0, 14.0), EDGE, MOST);
        assert_eq!(long.origin.x + long.size.width, MOST - EDGE + INSET);
    }
}
