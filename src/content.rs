//! What the capsule holds besides the waveform: a line of text, a line of work under way (see
//! [`crate::progress`]), a question card, or a reply card. Each is one view at its final size, so
//! the capsule can grow or shrink over it without anything inside moving.
//! Main thread only.

use crate::feed;
use crate::motion;
use crate::monitor::View;
use crate::motion::Track;
use crate::overlay::HEIGHT;
use crate::place::{self, BOTTOM};
use crate::progress::{self, Progress};
use crate::reply::{self, Block, Span, Style};
use crate::session::{AskPhase, QuestionView, ReplyView};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBorderType, NSColor, NSFont, NSFontAttributeName, NSFontWeight, NSFontWeightMedium,
    NSFontWeightRegular, NSFontWeightSemibold, NSForegroundColorAttributeName, NSLineBreakMode,
    NSScreen, NSScrollView, NSScrollerStyle, NSTextAlignment, NSTextField, NSView,
};
use objc2_foundation::{
    NSAttributedString, NSDictionary, NSMutableAttributedString, NSPoint, NSRect, NSSize, NSString,
    ns_string,
};
use objc2_quartz_core::{
    CALayer, CAMediaTimingFunction, CATransaction, kCAMediaTimingFunctionEaseOut,
};

/// Side padding around a line of text, the same in the pill, the cards and the box to type in.
pub const PADDING: f64 = 20.0;
pub const TEXT_SIZE: f64 = 13.0;

/// How much taller the pill is with a second row for the user's voice, below the line of work.
pub const ROW: f64 = 28.0;

/// The width of a question card, and of a reply card with no long line.
const CARD: f64 = place::PANEL;
/// From the card's edge to its text; the option rows reach further out, by `ROW_PAD`.
pub const CARD_PAD: f64 = PADDING;
const CARD_TOP: f64 = 18.0;
pub const CARD_BOTTOM: f64 = 14.0;
pub const ROW_PAD: f64 = 8.0;
pub const ROW_HEIGHT: f64 = 32.0;
pub const ROW_RADIUS: f64 = 10.0;
/// How bright the row is that is picked.
pub const ROW_LIGHT: f64 = 0.13;
/// Above and below an option's text: one line sits in `ROW_HEIGHT`, more lines grow the row.
pub const ROW_TEXT_PAD: f64 = 7.0;
const ROW_GAP: f64 = 2.0;
/// The number badge at the start of a row, and the gap after it.
pub const KEYCAP: f64 = 20.0;
pub const KEYCAP_GAP: f64 = 10.0;
const QUESTION_SIZE: f64 = 14.0;
const HINT_SIZE: f64 = 11.0;
/// The tallest a question card grows; a longer question scrolls in the room left above its
/// options, so the card never reaches the top of the screen.
const QUESTION_MAX: f64 = 420.0;
/// Clearance kept between the card and the top of the usable screen.
const QUESTION_MARGIN: f64 = 16.0;
/// Between the question, its options and the hint.
const SECTION_GAP: f64 = 12.0;
/// The least width of a live answer: the bars below it have room.
const ANSWER: f64 = 240.0;
/// The widest a reply card grows, and the tallest its text, before it scrolls.
const REPLY_MAX: f64 = 560.0;
const REPLY_HEIGHT: f64 = 420.0;
/// How many characters of a reply its collapsed pill shows.
const REPLY_PREVIEW: usize = 64;
/// Between two blocks of a reply, and between two items of a list.
const BLOCK_GAP: f64 = 10.0;
const ITEM_GAP: f64 = 5.0;
/// How far a list item's text stands from its mark, and each level from the last.
const ITEM_INDENT: f64 = 20.0;
/// Seconds the highlight takes to slide to another row.
const SLIDE: f64 = 0.16;
/// Seconds the hint takes to make way for the voice or the box to type in, or to come back.
const HINT_FADE: f64 = 0.14;

/// The question on show, its highlight, and each option row's frame, top to bottom.
struct Card {
    shown: QuestionView,
    highlight: Retained<CALayer>,
    frames: Vec<NSRect>,
}

/// The line at the foot of a card that says what the user can do. It makes way for the bars of a
/// spoken answer, and for the box to type in, which takes its room as well.
struct Hint {
    label: Retained<NSTextField>,
    /// The bars are not in its place.
    shown: bool,
    alpha: Track,
    /// How much lower the card is without it.
    room: f64,
}

/// Something shown inside the capsule, at its final size.
pub struct Content {
    pub view: Retained<NSView>,
    pub size: NSSize,
    /// The question on show, for a card.
    card: Option<Card>,
    /// The reply on show.
    reply: Option<ReplyView>,
    /// The line hidden while the microphone is open: the hint on a card, or the preview in a
    /// collapsed pill.
    hint: Option<Hint>,
    /// The box to type in is joined to this, below it.
    boxed: bool,
    /// How much of its foot is under that box.
    under: Track,
    /// There is more than fits, so it needs the pointer to scroll.
    pub scrolls: bool,
    /// What a full reply scrolls in.
    scroll: Option<Retained<NSScrollView>>,
    /// The line of work under way.
    progress: Option<Progress>,
    /// The row below that line for the user's voice, while there is one: whether the microphone is
    /// open.
    voice: Option<bool>,
    /// The rows of what the director does are below that line. The voice takes their place.
    feed: bool,
    /// The room for the messages that wait, below those rows.
    queue: f64,
    /// The line has made room for a row below it, and keeps to the pill's top edge.
    raised: bool,
    /// How far a typed message that was sent has risen; `None` for anything else.
    risen: Option<f64>,
    /// This is the live monitor's.
    pub monitor: bool,
    /// The live monitor's bars go on at the foot of this.
    hearing: bool,
}

impl Content {
    fn new(view: Retained<NSView>, size: NSSize) -> Content {
        view.setFrameSize(size);
        Content {
            view,
            size,
            card: None,
            reply: None,
            hint: None,
            boxed: false,
            under: Track::at(0.0),
            scrolls: false,
            scroll: None,
            progress: None,
            voice: None,
            feed: false,
            queue: 0.0,
            raised: false,
            risen: None,
            monitor: false,
            hearing: false,
        }
    }

    /// The box a message was typed in, `size` large, as it was when the message was sent.
    pub fn sent(view: Retained<NSView>, size: NSSize) -> Content {
        let mut content = Content::new(view, size);
        content.risen = Some(0.0);
        content
    }

    /// Lets a message that was sent rise out of the capsule as something else takes its place,
    /// `seconds` on. Returns how visible that leaves it, or `None` if this is no such message.
    pub fn rise(&mut self, seconds: f64) -> Option<f64> {
        let risen = self.risen.as_mut()?;
        if !motion::reduce_motion() {
            *risen = motion::sent_rise(seconds);
        }
        Some(motion::sent_alpha(seconds))
    }

    /// One line of text.
    pub fn text(text: &str, mtm: MainThreadMarker) -> Content {
        let label = label(text, TEXT_SIZE, regular(), 1.0, mtm);
        let fit = label.frame().size;
        let size = NSSize::new(place::step(fit.width + 2.0 * PADDING), HEIGHT);
        let view = layered(size, mtm);
        label.setFrameOrigin(middle(size, fit));
        view.addSubview(&label);
        Content::new(view, size)
    }

    /// What the live monitor has to say: that it listens, with a red dot, or an answer, on as many
    /// lines as it needs.
    pub fn monitor(shown: &View, mtm: MainThreadMarker) -> Content {
        let mut content = Content::heard(shown, mtm);
        content.monitor = true;
        content
    }

    fn heard(shown: &View, mtm: MainThreadMarker) -> Content {
        const DOT: f64 = 7.0;
        const GAP: f64 = 8.0;
        let text = match shown {
            View::Quiet(text) => {
                let label = label(text, TEXT_SIZE, regular(), 0.7, mtm);
                let fit = label.frame().size;
                let width = DOT + GAP + fit.width;
                let size = NSSize::new(place::step(width + 2.0 * PADDING), HEIGHT);
                let view = layered(size, mtm);
                let left = ((size.width - width) / 2.0).round();
                label.setFrameOrigin(NSPoint::new(
                    left + DOT + GAP,
                    (size.height - fit.height) / 2.0,
                ));
                view.addSubview(&label);
                let dot = CALayer::new();
                dot.setFrame(NSRect::new(
                    NSPoint::new(left, (HEIGHT - DOT) / 2.0),
                    NSSize::new(DOT, DOT),
                ));
                dot.setCornerRadius(DOT / 2.0);
                dot.setBackgroundColor(Some(&NSColor::systemRedColor().CGColor()));
                if let Some(layer) = view.layer() {
                    layer.addSublayer(&dot);
                }
                return Content::new(view, size);
            }
            View::Busy(text) => return Content::progress(text, None, mtm),
            // The bars show this one; it is the same in words.
            View::Listening => "Listening",
            View::Answer(text) => text,
        };
        // The bars go on below the answer: it is still listening.
        let one = label(text, TEXT_SIZE, regular(), 1.0, mtm);
        let natural = one.frame().size;
        let inner = CARD - 2.0 * CARD_PAD;
        let (field, fit, width) = if natural.width <= inner {
            let width = place::step((natural.width + 2.0 * CARD_PAD).max(ANSWER));
            (one, natural, width)
        } else {
            let field = wrapping(text, TEXT_SIZE, regular(), 1.0, inner, mtm);
            let height = fit(&field, inner).height;
            (field, NSSize::new(inner, height), CARD)
        };
        let size = NSSize::new(width, (HEIGHT + fit.height + CARD_BOTTOM).ceil());
        let view = layered(size, mtm);
        let left = ((width - fit.width) / 2.0).round();
        field.setFrame(NSRect::new(NSPoint::new(left, HEIGHT), fit));
        view.addSubview(&field);
        let mut content = Content::new(view, size);
        content.hearing = true;
        content
    }

    /// A line of work under way, with the count of `tokens` after it once there is one.
    pub fn progress(text: &str, tokens: Option<&str>, mtm: MainThreadMarker) -> Content {
        let view = layered(NSSize::new(0.0, HEIGHT), mtm);
        let mut progress = Progress::new(text, &view, mtm);
        if let Some(tokens) = tokens {
            progress.count(tokens, false, &view, mtm);
        }
        let mut content = Content::new(view, NSSize::new(progress.width(), HEIGHT));
        content.progress = Some(progress);
        content
    }

    /// Sweeps `text` into the line of work under way. Returns whether there is one.
    pub fn say(&mut self, text: &str, mtm: MainThreadMarker) -> bool {
        self.change_progress(|progress, _| progress.say(text, true, mtm))
    }

    /// Rolls the count after the line of work under way to `tokens`. Returns whether there is one.
    pub fn count(&mut self, tokens: &str, mtm: MainThreadMarker) -> bool {
        self.change_progress(|progress, view| progress.count(tokens, true, view, mtm))
    }

    fn change_progress(&mut self, change: impl FnOnce(&mut Progress, &NSView)) -> bool {
        let Some(progress) = self.progress.as_mut() else {
            return false;
        };
        change(progress, &self.view);
        self.fit_progress();
        true
    }

    /// Opens the row for the user's voice below the line of work, or closes it with `None`.
    pub fn speak(&mut self, voice: Option<bool>) {
        if self.voice.is_none() {
            // What it was before is no measure for the rows.
            self.size.width = 0.0;
        }
        self.voice = voice;
        self.raised |= voice.is_some();
        self.fit_progress();
    }

    /// Opens or closes the room for the director's rows below the line of work, and gives the
    /// messages that wait `queue` of it below those.
    pub fn set_rows(&mut self, open: bool, queue: f64) {
        if self.progress.is_some() && (self.feed != open || self.queue != queue) {
            self.feed = open;
            self.queue = queue;
            self.raised |= open || queue > 0.0;
            self.fit_progress();
        }
    }

    /// Whether messages that wait are on show below the line of work.
    pub fn queueing(&self) -> bool {
        self.queue > 0.0 && self.voice.is_none()
    }

    /// Joins the box to type in to the foot of this, or lets go of it: the hint makes way for it,
    /// and a line of work reaches its edges, `width` apart.
    pub fn set_box(&mut self, width: Option<f64>, animate: bool) {
        self.boxed = width.is_some();
        if let Some(progress) = self.progress.as_mut() {
            progress.widen(width.unwrap_or(0.0), animate);
            self.fit_progress();
        }
        self.fit_hint(animate);
    }

    /// The width this has, or would have, with no box joined to it.
    pub fn natural_width(&self) -> f64 {
        self.progress
            .as_ref()
            .map_or(self.size.width, Progress::natural_width)
    }

    /// How much lower this is while the box is joined to it.
    pub fn trim(&self) -> f64 {
        self.hint
            .as_ref()
            .filter(|hint| self.boxed && hint.shown)
            .map_or(0.0, |hint| hint.room)
    }

    /// The number that an answer in the user's own words has on question `ask`, after its options.
    pub fn next_number(&self, ask: u64) -> Option<usize> {
        let ask = self
            .card
            .as_ref()
            .map(|c| &c.shown.ask)
            .filter(|a| a.id == ask)?;
        (!ask.options.is_empty()).then_some(ask.options.len() + 1)
    }

    fn set_hint(&mut self, label: Retained<NSTextField>, shown: bool, room: f64) {
        self.hint = Some(Hint {
            label,
            shown,
            alpha: Track::at(1.0),
            room,
        });
        self.fit_hint(false);
    }

    /// Fades the hint and the option's highlight in or out, as the voice and the box leave room.
    fn fit_hint(&mut self, animate: bool) {
        let time = if animate { HINT_FADE } else { 0.0 };
        if let Some(hint) = self.hint.as_mut() {
            let to = f64::from(hint.shown && !(self.boxed && hint.room > 0.0));
            hint.alpha.go(to, time);
            hint.label.setAlphaValue(hint.alpha.now());
        }
        let trim = self.trim();
        self.under
            .go(trim, if animate { motion::MORPH } else { 0.0 });
        if let Some(card) = &self.card {
            // With the box open, that is what is picked.
            let lit = card.shown.phase == AskPhase::Idle
                && !self.boxed
                && !card.shown.ask.options.is_empty();
            CATransaction::begin();
            CATransaction::setAnimationDuration(time);
            CATransaction::setDisableActions(!animate);
            card.highlight.setOpacity(f32::from(u8::from(lit)));
            CATransaction::commit();
        }
    }

    /// Whether the director's rows are on show below the line of work.
    pub fn feeding(&self) -> bool {
        self.feed && self.voice.is_none()
    }

    /// Whether the row for the user's voice is there, and the microphone open.
    pub fn voice(&self) -> Option<bool> {
        self.voice
    }

    /// Takes the size of the line of work, and of the voice below it. That row does not narrow
    /// under the bars.
    fn fit_progress(&mut self) {
        let Some(progress) = &self.progress else {
            return;
        };
        let own = progress.width();
        self.size = match self.voice {
            None if self.feed || self.queue > 0.0 => {
                let feed = if self.feed { feed::HEIGHT } else { 0.0 };
                NSSize::new(own.max(progress::WIDTH), HEIGHT + feed + self.queue)
            }
            voice => rows_size(own, voice.map(|_| self.size.width)),
        };
        self.view.setFrameSize(NSSize::new(own, HEIGHT));
    }

    /// Whether this is a line of work under way.
    pub fn working(&self) -> bool {
        self.progress.is_some()
    }

    /// Draws what moves inside the content. Returns whether something still does.
    pub fn tick(&mut self) -> bool {
        let mut moving = self.progress.as_mut().is_some_and(Progress::tick);
        if let Some(hint) = &self.hint {
            let alpha = hint.alpha.now();
            if hint.label.alphaValue() != alpha {
                hint.label.setAlphaValue(alpha);
            }
            moving |= hint.alpha.moving() || self.under.moving();
        }
        moving
    }

    /// The card for a question: who asks, unless it is Huss itself, the question, a row for
    /// each option, and what else the user can do.
    pub fn question(shown: &QuestionView, mtm: MainThreadMarker) -> Content {
        let ask = &shown.ask;
        let idle = shown.phase == AskPhase::Idle;
        let source = (ask.owner.is_none() && !ask.source.is_empty())
            .then(|| label(&ask.source, HINT_SIZE, regular(), 0.5, mtm));
        let hint = label(
            "right ⇧ hold to speak, double-tap to type  ·  esc dismiss",
            HINT_SIZE,
            regular(),
            0.45,
            mtm,
        );
        // How wide each option reads on one line.
        let natural: Vec<f64> = ask
            .options
            .iter()
            .map(|option| {
                label(option, TEXT_SIZE, regular(), 0.92, mtm)
                    .frame()
                    .size
                    .width
            })
            .collect();

        let width = CARD;
        let inner = width - 2.0 * CARD_PAD;
        let option_width = inner - KEYCAP - KEYCAP_GAP;

        // Short options keep their natural one-line size; long ones wrap to the row's width.
        let options: Vec<_> = ask
            .options
            .iter()
            .zip(&natural)
            .map(|(option, natural)| {
                let field = wrapping(option, TEXT_SIZE, regular(), 0.92, option_width, mtm);
                let fit = fit(&field, option_width);
                let size = NSSize::new(
                    if *natural > option_width {
                        option_width
                    } else {
                        *natural
                    },
                    fit.height,
                );
                (field, size)
            })
            .collect();

        // The whole question wraps onto as many lines as it needs, and scrolls when even the
        // tallest card cannot hold it. Give the field its wrapped frame now: a text field only
        // wraps and draws its text inside a frame that has been set.
        let question = wrapping(&ask.question, QUESTION_SIZE, medium(), 1.0, inner, mtm);
        let question_height = fit(&question, inner).height;
        question.setFrame(question_frame(inner, question_height));

        let source_height = source.as_ref().map_or(0.0, |s| s.frame().size.height + 4.0);
        let hint_height = hint.frame().size.height;
        let heights: Vec<f64> = options
            .iter()
            .map(|(_, size)| row_height(size.height))
            .collect();
        let rows_height = rows_block_height(&heights);
        let fixed =
            CARD_TOP + source_height + rows_height + SECTION_GAP + hint_height + CARD_BOTTOM;
        let room = question_room(fixed, question_limit(mtm));
        let (shown_height, scrolls) = question_area(question_height, room);
        let height = (fixed + shown_height).ceil();
        let size = NSSize::new(width, height);
        let view = layered(size, mtm);

        // Down from the top, where a view's y counts up from the bottom.
        let mut top = height - CARD_TOP;
        if let Some(source) = source {
            source.setFrameOrigin(NSPoint::new(CARD_PAD, top - source.frame().size.height));
            view.addSubview(&source);
            top -= source_height;
        }
        top -= shown_height;
        let scroll = if scrolls {
            let page = NSView::initWithFrame(
                NSView::alloc(mtm),
                NSRect::new(NSPoint::ZERO, NSSize::new(inner, question_height)),
            );
            question.setFrameOrigin(NSPoint::ZERO);
            page.addSubview(&question);
            let scroll = NSScrollView::initWithFrame(
                NSScrollView::alloc(mtm),
                NSRect::new(
                    NSPoint::new(CARD_PAD, top),
                    NSSize::new(inner, shown_height),
                ),
            );
            scroll.setDrawsBackground(false);
            scroll.setBorderType(NSBorderType::NoBorder);
            scroll.setScrollerStyle(NSScrollerStyle::Overlay);
            scroll.setHasVerticalScroller(true);
            scroll.setDocumentView(Some(&page));
            // A page's y counts up from its bottom: start at its top.
            page.scrollPoint(NSPoint::new(0.0, question_height - shown_height));
            view.addSubview(&scroll);
            Some(scroll)
        } else {
            question.setFrameOrigin(NSPoint::new(CARD_PAD, top));
            view.addSubview(&question);
            None
        };

        // Below the rows' text, whose views come after it.
        let highlight = CALayer::new();
        highlight.setBackgroundColor(Some(
            &NSColor::colorWithWhite_alpha(1.0, ROW_LIGHT).CGColor(),
        ));
        highlight.setCornerRadius(ROW_RADIUS);
        if let Some(layer) = view.layer() {
            layer.addSublayer(&highlight);
        }
        top -= SECTION_GAP - ROW_PAD / 2.0;
        let frames = row_frames(&heights, top, inner);
        for (index, ((option, size), &row)) in options.iter().zip(&frames).enumerate() {
            if index == shown.selected {
                without_animation(|| highlight.setFrame(row));
            }
            add_row(&view, index, option, *size, row, mtm);
        }
        // While the user answers aloud, the capsule's bars take the hint's place.
        hint.setFrameOrigin(NSPoint::new(CARD_PAD, CARD_BOTTOM));
        view.addSubview(&hint);
        // The box that takes its place is one more row after the options.
        let room = if options.is_empty() {
            SECTION_GAP + hint_height
        } else {
            SECTION_GAP + hint_height + CARD_BOTTOM - ROW_GAP
        };

        let mut content = Content::new(view, size);
        content.scrolls = scrolls;
        content.scroll = scroll;
        content.card = Some(Card {
            shown: shown.clone(),
            highlight,
            frames,
        });
        content.set_hint(hint, idle, room);
        content
    }

    /// Slides the highlight when `shown` is the question already on show with only another option
    /// selected. Returns whether that was all there was to do.
    pub fn reselect(&mut self, shown: &QuestionView) -> bool {
        let Some(card) = self.card.as_mut() else {
            return false;
        };
        if card.shown.ask != shown.ask || card.shown.phase != shown.phase {
            return false;
        }
        // Each row has its own frame, taller when its label wraps.
        if let Some(&frame) = card.frames.get(shown.selected) {
            // SAFETY: a constant string of QuartzCore's.
            let ease =
                CAMediaTimingFunction::functionWithName(unsafe { kCAMediaTimingFunctionEaseOut });
            CATransaction::begin();
            CATransaction::setAnimationDuration(SLIDE);
            CATransaction::setAnimationTimingFunction(Some(&ease));
            card.highlight.setFrame(frame);
            CATransaction::commit();
        }
        card.shown.selected = shown.selected;
        true
    }

    /// Takes in what the user's voice does when `shown` is the question already on show. Returns
    /// whether it is.
    pub fn rephase(&mut self, shown: &QuestionView) -> bool {
        let Some(card) = self
            .card
            .as_mut()
            .filter(|card| card.shown.ask == shown.ask)
        else {
            return false;
        };
        card.shown = shown.clone();
        if let Some(hint) = self.hint.as_mut() {
            hint.shown = shown.phase == AskPhase::Idle;
        }
        self.fit_hint(true);
        true
    }

    /// The card for a reply: all of it, scrolling when it is long, and what the user can do.
    /// Once collapsed, it is a compact pill with the opening line cut short.
    pub fn reply(shown: &ReplyView, mtm: MainThreadMarker) -> Content {
        if shown.collapsed {
            return Content::collapsed_reply(shown, mtm);
        }
        let hint = label(
            "right ⇧ hold to speak, double-tap to type  ·  esc close",
            HINT_SIZE,
            regular(),
            0.45,
            mtm,
        );
        let blocks = reply::parse(&shown.text);
        let rows: Vec<_> = blocks.iter().map(|block| Row::new(block, mtm)).collect();
        let widest = rows
            .iter()
            .map(|row| row.indent + fit(&row.text, f64::MAX).width)
            .chain([hint.frame().size.width])
            .fold(0.0, f64::max);
        let width = place::step((widest + 2.0 * CARD_PAD).clamp(CARD, REPLY_MAX));
        let inner = width - 2.0 * CARD_PAD;

        let heights: Vec<_> = rows
            .iter()
            .map(|row| fit(&row.text, inner - row.indent).height)
            .collect();
        let gap = |index: usize| match (index, rows[index].mark.is_some()) {
            (0, _) => 0.0,
            (_, true) if rows[index - 1].mark.is_some() => ITEM_GAP,
            _ => BLOCK_GAP,
        };
        let whole: f64 = heights.iter().sum::<f64>() + (0..rows.len()).map(gap).sum::<f64>();
        let limit = NSScreen::mainScreen(mtm).map_or(REPLY_HEIGHT, |screen| {
            REPLY_HEIGHT.min(screen.visibleFrame().size.height / 2.0)
        });
        let visible = whole.min(limit);
        let hint_height = hint.frame().size.height;
        let foot = CARD_BOTTOM + hint_height + SECTION_GAP;
        let size = NSSize::new(width, (foot + visible + CARD_TOP).ceil());
        let view = layered(size, mtm);

        let page = NSView::initWithFrame(
            NSView::alloc(mtm),
            NSRect::new(NSPoint::ZERO, NSSize::new(width, whole)),
        );
        let mut top = whole;
        for (index, (row, height)) in rows.iter().zip(&heights).enumerate() {
            top -= gap(index) + height;
            let size = NSSize::new(inner - row.indent, *height);
            let origin = NSPoint::new(CARD_PAD + row.indent, top);
            row.text.setFrame(NSRect::new(origin, size));
            page.addSubview(&row.text);
            if let Some(mark) = &row.mark {
                let fit = mark.frame().size;
                let x = origin.x - ITEM_INDENT;
                mark.setFrameOrigin(NSPoint::new(x, top + height - fit.height));
                page.addSubview(mark);
            }
        }
        let frame = NSRect::new(NSPoint::new(0.0, foot), NSSize::new(width, visible));
        let scroll = NSScrollView::initWithFrame(NSScrollView::alloc(mtm), frame);
        scroll.setDrawsBackground(false);
        scroll.setBorderType(NSBorderType::NoBorder);
        scroll.setScrollerStyle(NSScrollerStyle::Overlay);
        scroll.setHasVerticalScroller(whole > visible);
        scroll.setDocumentView(Some(&page));
        // A page's y counts up from its bottom: start at its top.
        page.scrollPoint(NSPoint::new(0.0, whole - visible));
        view.addSubview(&scroll);

        hint.setFrameOrigin(NSPoint::new(CARD_PAD, CARD_BOTTOM));
        view.addSubview(&hint);
        let mut content = Content::new(view, size);
        content.scrolls = whole > visible;
        content.scroll = Some(scroll);
        content.reply = Some(shown.clone());
        content.set_hint(hint, !shown.listening, SECTION_GAP + hint_height);
        content
    }

    /// How far a reply is scrolled.
    pub fn scrolled(&self) -> f64 {
        self.scroll
            .as_ref()
            .map_or(0.0, |scroll| scroll.documentVisibleRect().origin.y)
    }

    /// Whether the reply card is scrolled all the way to its top, or does not scroll at all.
    pub fn at_top(&self) -> bool {
        let Some(scroll) = &self.scroll else {
            return true;
        };
        let visible = scroll.documentVisibleRect();
        let whole = scroll
            .documentView()
            .map_or(0.0, |view| view.frame().size.height);
        visible.origin.y + visible.size.height >= whole - 0.5
    }

    /// Whether this is expanded content that a downward scroll folds back: a full reply card, or
    /// the director's rows. A question card is never folded or dismissed by a gesture.
    pub fn collapsible(&self) -> bool {
        self.feeding() || self.reply.as_ref().is_some_and(|view| !view.collapsed)
    }

    /// Whether this is a reply folded into its compact line, which an upward scroll opens again.
    pub fn collapsed(&self) -> bool {
        self.reply.as_ref().is_some_and(|view| view.collapsed)
    }

    /// The reply folded into one line of the capsule, its opening words cut short.
    fn collapsed_reply(shown: &ReplyView, mtm: MainThreadMarker) -> Content {
        let text = reply_preview(&shown.text);
        let line = label(&text, TEXT_SIZE, regular(), 0.92, mtm);
        let fit = line.frame().size;
        let size = NSSize::new(place::step(fit.width + 2.0 * PADDING), HEIGHT);
        let view = layered(size, mtm);
        line.setFrameOrigin(middle(size, fit));
        view.addSubview(&line);
        let mut content = Content::new(view, size);
        content.reply = Some(shown.clone());
        // While the user speaks the next command the capsule's bars take its place.
        content.set_hint(line, !shown.listening, 0.0);
        content
    }

    /// Makes room for the microphone's bars, or takes it back, when `shown` is the reply already
    /// on show. Returns whether it is.
    pub fn relisten(&mut self, shown: &ReplyView) -> bool {
        let Some(current) = self.reply.as_mut() else {
            return false;
        };
        if current.text != shown.text || current.collapsed != shown.collapsed {
            return false;
        }
        current.listening = shown.listening;
        if let Some(hint) = self.hint.as_mut() {
            hint.shown = !shown.listening;
        }
        self.fit_hint(true);
        true
    }

    /// Whether the microphone is open, with its bars at the foot of this.
    pub fn listening(&self) -> bool {
        if self.voice == Some(true) || self.hearing {
            return true;
        }
        if let Some(reply) = &self.reply {
            return reply.listening;
        }
        self.card
            .as_ref()
            .is_some_and(|card| card.shown.phase == AskPhase::Listening)
    }

    /// Centres the content in a capsule of `size`, standing `foot` above its bottom edge: that and
    /// the centre stay put on the screen while the capsule changes size. A line of work with
    /// something below it goes up and down with the top edge instead.
    pub fn centre(&self, size: NSSize, foot: f64) {
        // A line of work under way changes its width together with the capsule.
        let own = self
            .progress
            .as_ref()
            .map_or(self.size.width, Progress::width_now);
        let x = (size.width - own) / 2.0;
        let y = if self.raised {
            (size.height - HEIGHT).max(0.0)
        } else {
            self.risen.unwrap_or(0.0)
        };
        self.view
            .setFrameOrigin(NSPoint::new(x, foot + y - self.under.now()));
    }
}

/// Where something `fit` large goes to be in the middle of a pill of `size`.
fn middle(size: NSSize, fit: NSSize) -> NSPoint {
    NSPoint::new(
        ((size.width - fit.width) / 2.0).round(),
        (size.height - fit.height) / 2.0,
    )
}

/// The height of an option row whose text takes `text_height`: one line sits in `ROW_HEIGHT`,
/// and wrapped lines grow the row to hold them with `ROW_TEXT_PAD` above and below.
fn row_height(text_height: f64) -> f64 {
    ROW_HEIGHT.max((text_height + 2.0 * ROW_TEXT_PAD).ceil())
}

/// The room the option rows take under the question, with the gap above and between them.
fn rows_block_height(heights: &[f64]) -> f64 {
    if heights.is_empty() {
        return 0.0;
    }
    SECTION_GAP - ROW_PAD / 2.0
        + heights.iter().sum::<f64>()
        + (heights.len() as f64 - 1.0) * ROW_GAP
}

/// The tallest a question card may grow on this screen, keeping its place near the bottom and a
/// margin below the top of the usable screen.
fn question_limit(mtm: MainThreadMarker) -> f64 {
    NSScreen::mainScreen(mtm).map_or(QUESTION_MAX, |screen| {
        QUESTION_MAX.min(screen.visibleFrame().size.height - BOTTOM - QUESTION_MARGIN)
    })
}

/// The room left for a question's text in a card `fixed` tall besides it, at least one line.
fn question_room(fixed: f64, limit: f64) -> f64 {
    (limit - fixed).max((QUESTION_SIZE * 1.4).ceil()).floor()
}

/// The frame of a question's field: the card's inner width and the full height its text wraps
/// to. The field is drawn at this size, so it must never be left at a zero or one-line frame.
fn question_frame(inner: f64, wrapped_height: f64) -> NSRect {
    NSRect::new(NSPoint::ZERO, NSSize::new(inner, wrapped_height))
}

/// The height a question's text takes on the card, and whether it scrolls in its room.
fn question_area(text_height: f64, room: f64) -> (f64, bool) {
    if text_height > room {
        (room, true)
    } else {
        (text_height, false)
    }
}

/// The frames of rows `heights` tall, `inner` wide plus `ROW_PAD` on each side, stacked down
/// from `top` with `ROW_GAP` between them.
fn row_frames(heights: &[f64], top: f64, inner: f64) -> Vec<NSRect> {
    let mut y = top;
    heights
        .iter()
        .map(|&height| {
            let frame = NSRect::new(
                NSPoint::new(CARD_PAD - ROW_PAD, y - height),
                NSSize::new(inner + 2.0 * ROW_PAD, height),
            );
            y -= height + ROW_GAP;
            frame
        })
        .collect()
}

/// The size of the pill around a line of work `own` wide. With the user's voice below it, it is a
/// row taller, and no narrower than the waveform or than it has been, `voiced`.
fn rows_size(own: f64, voiced: Option<f64>) -> NSSize {
    match voiced {
        Some(been) => NSSize::new(own.max(been).max(motion::FULL), HEIGHT + ROW),
        None => NSSize::new(own, HEIGHT),
    }
}

/// The opening line of a reply in plain words, cut to [`REPLY_PREVIEW`] characters.
fn reply_preview(text: &str) -> String {
    let plain = |spans: &[Span]| {
        spans
            .iter()
            .map(|(text, _)| text.as_str())
            .collect::<String>()
    };
    let line = match reply::parse(text).first() {
        Some(Block::Heading(spans) | Block::Text(spans)) => plain(spans),
        Some(Block::Item { mark, text, .. }) => format!("{mark} {}", plain(text)),
        Some(Block::Code(code)) => code.lines().next().unwrap_or_default().to_owned(),
        None => text.to_owned(),
    };
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= REPLY_PREVIEW {
        line
    } else {
        let mut cut: String = line.chars().take(REPLY_PREVIEW - 1).collect();
        cut.push('…');
        cut
    }
}

/// One block of a reply: its text, how far in it stands, and the bullet or number before it.
struct Row {
    text: Retained<NSTextField>,
    indent: f64,
    mark: Option<Retained<NSTextField>>,
}

impl Row {
    fn new(block: &Block, mtm: MainThreadMarker) -> Row {
        let (text, indent, mark) = match block {
            Block::Heading(spans) => (styled(spans, QUESTION_SIZE, medium()), 0.0, None),
            Block::Text(spans) => (styled(spans, TEXT_SIZE, regular()), 0.0, None),
            Block::Item { depth, mark, text } => {
                let mark = label(mark, TEXT_SIZE, regular(), 0.6, mtm);
                let indent = ITEM_INDENT * (depth + 1) as f64;
                (styled(text, TEXT_SIZE, regular()), indent, Some(mark))
            }
            Block::Code(code) => {
                let spans = [(code.clone(), Style::Code)];
                (styled(&spans, TEXT_SIZE, regular()), 0.0, None)
            }
        };
        let field = NSTextField::wrappingLabelWithString(ns_string!(""), mtm);
        field.setSelectable(false);
        field.setAttributedStringValue(&text);
        Row {
            text: field,
            indent,
            mark,
        }
    }
}

/// The size `field` takes in a column `width` wide.
fn fit(field: &NSTextField, width: f64) -> NSSize {
    let size = field.sizeThatFits(NSSize::new(width, f64::MAX));
    NSSize::new(size.width.ceil(), size.height.ceil())
}

/// `spans` as white text of `size`: bold in medium weight, code in a fixed-width font.
fn styled(spans: &[Span], size: f64, weight: NSFontWeight) -> Retained<NSAttributedString> {
    let whole = NSMutableAttributedString::new();
    for (text, style) in spans {
        let (font, alpha) = match style {
            Style::Plain => (NSFont::systemFontOfSize_weight(size, weight), 0.92),
            Style::Bold => (NSFont::systemFontOfSize_weight(size, bold()), 1.0),
            Style::Code => {
                let font = NSFont::monospacedSystemFontOfSize_weight(size - 1.0, regular());
                (font, 0.8)
            }
        };
        let color = NSColor::colorWithWhite_alpha(1.0, alpha);
        let (font, color): (&AnyObject, &AnyObject) = (&font, &color);
        // SAFETY: AppKit's own keys, each with the kind of object it takes.
        let part = unsafe {
            let keys = [NSFontAttributeName, NSForegroundColorAttributeName];
            let attributes = NSDictionary::from_slices(&keys, &[font, color]);
            NSAttributedString::new_with_attributes(&NSString::from_str(text), &attributes)
        };
        whole.appendAttributedString(&part);
    }
    Retained::into_super(whole)
}

/// One option: its number on a keycap, and its label at `size`, wrapped onto as many lines as it
/// needs, both centred in `row`.
fn add_row(
    view: &NSView,
    index: usize,
    option: &NSTextField,
    size: NSSize,
    row: NSRect,
    mtm: MainThreadMarker,
) {
    let cap = keycap(index + 1, mtm);
    cap.setFrameOrigin(NSPoint::new(
        CARD_PAD,
        row.origin.y + (row.size.height - KEYCAP) / 2.0,
    ));
    view.addSubview(&cap);

    let start = KEYCAP + KEYCAP_GAP;
    option.setFrame(NSRect::new(
        NSPoint::new(
            CARD_PAD + start,
            row.origin.y + (row.size.height - size.height) / 2.0,
        ),
        size,
    ));
    view.addSubview(option);
}

/// The badge with the number of an option.
pub fn keycap(number: usize, mtm: MainThreadMarker) -> Retained<NSView> {
    let size = NSSize::new(KEYCAP, KEYCAP);
    let cap = NSView::initWithFrame(NSView::alloc(mtm), NSRect::new(NSPoint::ZERO, size));
    cap.setWantsLayer(true);
    if let Some(layer) = cap.layer() {
        layer.setCornerRadius(5.0);
        layer.setBackgroundColor(Some(&NSColor::colorWithWhite_alpha(1.0, 0.14).CGColor()));
    }
    let number = label(&number.to_string(), HINT_SIZE, medium(), 0.85, mtm);
    number.setAlignment(NSTextAlignment::Center);
    let height = number.frame().size.height;
    number.setFrame(NSRect::new(
        NSPoint::new(0.0, (KEYCAP - height) / 2.0),
        NSSize::new(KEYCAP, height),
    ));
    cap.addSubview(&number);
    cap
}

fn without_animation(change: impl FnOnce()) {
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    change();
    CATransaction::commit();
}

/// An empty view of `size` that draws in a layer.
fn layered(size: NSSize, mtm: MainThreadMarker) -> Retained<NSView> {
    let view = NSView::initWithFrame(NSView::alloc(mtm), NSRect::new(NSPoint::ZERO, size));
    view.setWantsLayer(true);
    view
}

pub fn regular() -> NSFontWeight {
    // SAFETY: a constant of AppKit's.
    unsafe { NSFontWeightRegular }
}

pub fn medium() -> NSFontWeight {
    // SAFETY: a constant of AppKit's.
    unsafe { NSFontWeightMedium }
}

fn bold() -> NSFontWeight {
    // SAFETY: a constant of AppKit's.
    unsafe { NSFontWeightSemibold }
}

/// A label that wraps its text to `width`, in the system font, white with `alpha`.
fn wrapping(
    text: &str,
    size: f64,
    weight: NSFontWeight,
    alpha: f64,
    width: f64,
    mtm: MainThreadMarker,
) -> Retained<NSTextField> {
    let label = NSTextField::wrappingLabelWithString(&NSString::from_str(text), mtm);
    label.setFont(Some(&NSFont::systemFontOfSize_weight(size, weight)));
    label.setTextColor(Some(&NSColor::colorWithWhite_alpha(1.0, alpha)));
    label.setSelectable(false);
    label.setLineBreakMode(NSLineBreakMode::ByWordWrapping);
    label.setPreferredMaxLayoutWidth(width);
    label
}

/// A single-line label in the system font, white with `alpha`, at its natural size.
pub fn label(
    text: &str,
    size: f64,
    weight: NSFontWeight,
    alpha: f64,
    mtm: MainThreadMarker,
) -> Retained<NSTextField> {
    let label = NSTextField::labelWithString(&NSString::from_str(text), mtm);
    label.setFont(Some(&NSFont::systemFontOfSize_weight(size, weight)));
    label.setTextColor(Some(&NSColor::colorWithWhite_alpha(1.0, alpha)));
    label.sizeToFit();
    label
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_voice_below_the_work_makes_the_pill_a_row_taller() {
        assert_eq!(rows_size(120.0, None), NSSize::new(120.0, HEIGHT));
        let tall = HEIGHT + ROW;
        // The bars need their width, and the pill does not narrow under them.
        assert_eq!(rows_size(120.0, Some(0.0)), NSSize::new(motion::FULL, tall));
        assert_eq!(rows_size(200.0, Some(260.0)), NSSize::new(260.0, tall));
        assert_eq!(rows_size(300.0, Some(260.0)), NSSize::new(300.0, tall));
    }

    #[test]
    fn a_collapsed_reply_shows_its_opening_line_cut_short() {
        assert_eq!(reply_preview("Two ways:\n\n## First"), "Two ways:");
        assert_eq!(reply_preview("- **Local** index"), "• Local index");
        assert_eq!(reply_preview("It is *very* long"), "It is very long");
        assert_eq!(reply_preview(""), "");
        let long = "word ".repeat(30);
        let shown = reply_preview(&long);
        assert_eq!(shown.chars().count(), REPLY_PREVIEW);
        assert!(shown.ends_with('…'));
    }

    #[test]
    fn a_one_line_option_keeps_the_row_it_had() {
        // A 13pt line is about 16pt tall: it still sits in a 32pt row, centred as before.
        assert_eq!(row_height(16.0), ROW_HEIGHT);
        let frames = row_frames(&[ROW_HEIGHT, ROW_HEIGHT], 100.0, 400.0);
        assert_eq!(frames.len(), 2);
        assert_eq!(
            frames[0].origin,
            NSPoint::new(CARD_PAD - ROW_PAD, 100.0 - ROW_HEIGHT)
        );
        assert_eq!(
            frames[0].size,
            NSSize::new(400.0 + 2.0 * ROW_PAD, ROW_HEIGHT)
        );
        assert_eq!(
            frames[1].origin.y,
            100.0 - ROW_HEIGHT - ROW_GAP - ROW_HEIGHT
        );
    }

    #[test]
    fn a_wrapped_option_grows_its_row_to_fit_every_line() {
        let two = row_height(32.0);
        let three = row_height(48.0);
        assert_eq!(two, 32.0 + 2.0 * ROW_TEXT_PAD);
        assert!(two > ROW_HEIGHT);
        assert!(three > two);
        // Stacked top to bottom: no overlap, ROW_GAP between one row and the next.
        let frames = row_frames(&[ROW_HEIGHT, two, three], 200.0, 400.0);
        let bottom = |i: usize| frames[i].origin.y;
        let top = |i: usize| frames[i].origin.y + frames[i].size.height;
        assert_eq!(top(0), 200.0);
        assert_eq!(top(1), bottom(0) - ROW_GAP);
        assert_eq!(top(2), bottom(1) - ROW_GAP);
        assert_eq!(frames[1].size.height, two);
        assert_eq!(frames[2].size.height, three);
        assert_eq!(frames[1].size.width, 400.0 + 2.0 * ROW_PAD);
    }

    #[test]
    fn a_long_question_scrolls_instead_of_growing_off_the_screen() {
        // A short question shows whole with no scrolling.
        assert_eq!(question_area(40.0, 200.0), (40.0, false));
        // A tall one takes the room it has and scrolls the rest.
        assert_eq!(question_area(300.0, 200.0), (200.0, true));
        // The room leaves out the fixed parts of the card.
        assert_eq!(question_room(150.0, 420.0), 270.0);
        // Even on a screen too short for the fixed parts, the question keeps a line.
        assert_eq!(question_room(150.0, 100.0), (QUESTION_SIZE * 1.4).ceil());
    }

    #[test]
    fn a_wrapped_question_field_fills_the_card_width_and_its_whole_height() {
        // Each wrapped line grows the field's frame, never leaving it at a one-line height.
        let one = question_frame(440.0, 18.0);
        let many = question_frame(440.0, 5.0 * 18.0);
        assert_eq!(one.size.width, 440.0);
        assert_eq!(many.size.height, 90.0);
        assert!(many.size.height > one.size.height);
        assert_eq!(many.origin, NSPoint::ZERO);
    }

    #[test]
    fn the_question_card_grows_by_what_a_wrapped_row_adds() {
        let flat = rows_block_height(&[ROW_HEIGHT, ROW_HEIGHT]);
        let wrapped = rows_block_height(&[ROW_HEIGHT, row_height(32.0)]);
        assert_eq!(
            flat,
            SECTION_GAP - ROW_PAD / 2.0 + 2.0 * ROW_HEIGHT + ROW_GAP
        );
        assert_eq!(wrapped - flat, row_height(32.0) - ROW_HEIGHT);
        assert_eq!(rows_block_height(&[]), 0.0);
    }
}
