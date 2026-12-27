//! What the capsule holds besides the waveform: a line of text, a line of work under way (see
//! [`crate::progress`]), a question card, or a reply card. Each is one view at its final size, so
//! the capsule can grow or shrink over it without anything inside moving.
//! Main thread only.

use crate::feed;
use crate::motion;
use crate::overlay::HEIGHT;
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

/// Side padding around a line of text.
pub const PADDING: f64 = 22.0;
pub const TEXT_SIZE: f64 = 13.0;

/// How much taller the pill is with a second row for the user's voice, below the line of work.
pub const ROW: f64 = 28.0;

/// The narrowest and widest a question card grows.
const CARD_MIN: f64 = 320.0;
const CARD_MAX: f64 = 480.0;
/// From the card's edge to its text; the option rows reach further out, by `ROW_PAD`.
const CARD_PAD: f64 = 20.0;
const CARD_TOP: f64 = 18.0;
const CARD_BOTTOM: f64 = 14.0;
const ROW_PAD: f64 = 8.0;
const ROW_HEIGHT: f64 = 32.0;
/// Above and below an option's text: one line sits in `ROW_HEIGHT`, more lines grow the row.
const ROW_TEXT_PAD: f64 = 7.0;
const ROW_GAP: f64 = 2.0;
/// The number badge at the start of a row, and the gap after it.
const KEYCAP: f64 = 20.0;
const KEYCAP_GAP: f64 = 10.0;
const QUESTION_SIZE: f64 = 14.0;
const HINT_SIZE: f64 = 11.0;
/// Between the question, its options and the hint.
const SECTION_GAP: f64 = 12.0;
/// The widest a reply card grows, and the tallest its text, before it scrolls.
const REPLY_MAX: f64 = 520.0;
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

/// The question on show, its highlight, and each option row's frame, top to bottom.
struct Card {
    shown: QuestionView,
    highlight: Retained<CALayer>,
    frames: Vec<NSRect>,
}

/// Something shown inside the capsule, at its final size.
pub struct Content {
    pub view: Retained<NSView>,
    pub size: NSSize,
    /// The question on show, for a card.
    card: Option<Card>,
    /// The reply on show and the line hidden while the microphone is open: the hint on a full
    /// card, or the preview in a collapsed pill.
    reply: Option<(ReplyView, Retained<NSTextField>)>,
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
    /// The line has made room for a row below it, and keeps to the pill's top edge.
    raised: bool,
}

impl Content {
    fn new(view: Retained<NSView>, size: NSSize) -> Content {
        view.setFrameSize(size);
        Content {
            view,
            size,
            card: None,
            reply: None,
            scrolls: false,
            scroll: None,
            progress: None,
            voice: None,
            feed: false,
            raised: false,
        }
    }

    /// One line of text.
    pub fn text(text: &str, mtm: MainThreadMarker) -> Content {
        let label = label(text, TEXT_SIZE, regular(), 1.0, mtm);
        let fit = label.frame().size;
        let size = NSSize::new((fit.width + 2.0 * PADDING).ceil(), HEIGHT);
        let view = layered(size, mtm);
        label.setFrameOrigin(NSPoint::new(PADDING, (HEIGHT - fit.height) / 2.0));
        view.addSubview(&label);
        Content::new(view, size)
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

    /// Opens or closes the room for the director's rows below the line of work.
    pub fn set_feed(&mut self, open: bool) {
        if self.progress.is_some() && self.feed != open {
            self.feed = open;
            self.raised |= open;
            self.fit_progress();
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
            None if self.feed => NSSize::new(own.max(progress::WIDTH), HEIGHT + feed::HEIGHT),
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
        self.progress.as_mut().is_some_and(Progress::tick)
    }

    /// The card for a question: who asks, unless it is Earshot itself, the question, a row for
    /// each option, and what else the user can do.
    pub fn question(shown: &QuestionView, mtm: MainThreadMarker) -> Content {
        let ask = &shown.ask;
        let idle = shown.phase == AskPhase::Idle;
        let source = (ask.owner.is_none() && !ask.source.is_empty())
            .then(|| label(&ask.source, HINT_SIZE, regular(), 0.5, mtm));
        let hint = label(
            "right ⇧ speak  ·  esc dismiss",
            HINT_SIZE,
            regular(),
            0.45,
            mtm,
        );
        // How wide each option reads on one line: that sets the card's width.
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

        let one_line = label(&ask.question, QUESTION_SIZE, medium(), 1.0, mtm);
        let widest = natural
            .iter()
            .map(|width| width + KEYCAP + KEYCAP_GAP)
            .chain([one_line.frame().size.width, hint.frame().size.width])
            .fold(0.0, f64::max);
        let width = (widest + 2.0 * CARD_PAD).clamp(CARD_MIN, CARD_MAX).ceil();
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

        let question =
            NSTextField::wrappingLabelWithString(&NSString::from_str(&ask.question), mtm);
        question.setFont(Some(&NSFont::systemFontOfSize_weight(
            QUESTION_SIZE,
            medium(),
        )));
        question.setTextColor(Some(&NSColor::whiteColor()));
        question.setSelectable(false);
        question.setPreferredMaxLayoutWidth(inner);
        let question_height = question
            .sizeThatFits(NSSize::new(inner, f64::MAX))
            .height
            .ceil();
        question.setFrameSize(NSSize::new(inner, question_height));

        let source_height = source.as_ref().map_or(0.0, |s| s.frame().size.height + 4.0);
        let hint_height = hint.frame().size.height;
        let heights: Vec<f64> = options
            .iter()
            .map(|(_, size)| row_height(size.height))
            .collect();
        let rows_height = rows_block_height(&heights);
        let height = (CARD_TOP
            + source_height
            + question_height
            + rows_height
            + SECTION_GAP
            + hint_height
            + CARD_BOTTOM)
            .ceil();
        let size = NSSize::new(width, height);
        let view = layered(size, mtm);

        // Down from the top, where a view's y counts up from the bottom.
        let mut top = height - CARD_TOP;
        if let Some(source) = source {
            source.setFrameOrigin(NSPoint::new(CARD_PAD, top - source.frame().size.height));
            view.addSubview(&source);
            top -= source_height;
        }
        top -= question_height;
        question.setFrameOrigin(NSPoint::new(CARD_PAD, top));
        view.addSubview(&question);

        // Below the rows' text, whose views come after it.
        let highlight = CALayer::new();
        highlight.setBackgroundColor(Some(&NSColor::colorWithWhite_alpha(1.0, 0.13).CGColor()));
        highlight.setCornerRadius(10.0);
        highlight.setHidden(!idle || options.is_empty());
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
        let origin = NSPoint::new(CARD_PAD, CARD_BOTTOM);
        if idle {
            // While the user answers aloud, the capsule's bars take the hint's place.
            hint.setFrameOrigin(origin);
            view.addSubview(&hint);
        }

        let mut content = Content::new(view, size);
        content.card = Some(Card {
            shown: shown.clone(),
            highlight,
            frames,
        });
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

    /// The card for a reply: all of it, scrolling when it is long, and what the user can do.
    /// Once collapsed, it is a compact pill with the opening line cut short.
    pub fn reply(shown: &ReplyView, mtm: MainThreadMarker) -> Content {
        if shown.collapsed {
            return Content::collapsed_reply(shown, mtm);
        }
        let hint = label(
            "hold right ⇧ to answer  ·  esc close",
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
        let width = (widest + 2.0 * CARD_PAD).clamp(CARD_MIN, REPLY_MAX).ceil();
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
        let foot = CARD_BOTTOM + hint.frame().size.height + SECTION_GAP;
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
        hint.setHidden(shown.listening);
        view.addSubview(&hint);
        let mut content = Content::new(view, size);
        content.scrolls = whole > visible;
        content.scroll = Some(scroll);
        content.reply = Some((shown.clone(), hint));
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
        self.feeding() || self.reply.as_ref().is_some_and(|(view, _)| !view.collapsed)
    }

    /// Whether this is a reply folded into its compact line, which an upward scroll opens again.
    pub fn collapsed(&self) -> bool {
        self.reply.as_ref().is_some_and(|(view, _)| view.collapsed)
    }

    /// The reply folded into one line of the capsule, its opening words cut short.
    fn collapsed_reply(shown: &ReplyView, mtm: MainThreadMarker) -> Content {
        let text = reply_preview(&shown.text);
        let line = label(&text, TEXT_SIZE, regular(), 0.92, mtm);
        let fit = line.frame().size;
        let size = NSSize::new((fit.width + 2.0 * PADDING).ceil(), HEIGHT);
        let view = layered(size, mtm);
        line.setFrameOrigin(NSPoint::new(PADDING, (HEIGHT - fit.height) / 2.0));
        // While the user speaks the next command the capsule's bars take its place.
        line.setHidden(shown.listening);
        view.addSubview(&line);
        let mut content = Content::new(view, size);
        content.reply = Some((shown.clone(), line));
        content
    }

    /// Makes room for the microphone's bars, or takes it back, when `shown` is the reply already
    /// on show. Returns whether it is.
    pub fn relisten(&mut self, shown: &ReplyView) -> bool {
        let Some((current, toggle)) = self.reply.as_mut() else {
            return false;
        };
        if current.text != shown.text || current.collapsed != shown.collapsed {
            return false;
        }
        toggle.setHidden(shown.listening);
        current.listening = shown.listening;
        true
    }

    /// Whether the microphone is open, with its bars at the foot of this.
    pub fn listening(&self) -> bool {
        if self.voice == Some(true) {
            return true;
        }
        if let Some((reply, _)) = &self.reply {
            return reply.listening;
        }
        self.card
            .as_ref()
            .is_some_and(|card| card.shown.phase == AskPhase::Listening)
    }

    /// The question this is the card for.
    pub fn asked(&self) -> Option<u64> {
        self.card.as_ref().map(|card| card.shown.ask.id)
    }

    /// Centres the content in a capsule of `size`, standing on its bottom edge: that edge and
    /// the centre stay put on the screen while the capsule changes size. A line of work with
    /// something below it goes up and down with the top edge instead.
    pub fn centre(&self, size: NSSize) {
        // A line of work under way changes its width together with the capsule.
        let own = self
            .progress
            .as_ref()
            .map_or(self.size.width, Progress::width_now);
        let x = (size.width - own) / 2.0;
        let y = if self.raised {
            (size.height - HEIGHT).clamp(0.0, feed::HEIGHT.max(ROW))
        } else {
            0.0
        };
        self.view.setFrameOrigin(NSPoint::new(x, y));
    }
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
    let cap = NSView::initWithFrame(
        NSView::alloc(mtm),
        NSRect::new(
            NSPoint::new(CARD_PAD, row.origin.y + (row.size.height - KEYCAP) / 2.0),
            NSSize::new(KEYCAP, KEYCAP),
        ),
    );
    cap.setWantsLayer(true);
    if let Some(layer) = cap.layer() {
        layer.setCornerRadius(5.0);
        layer.setBackgroundColor(Some(&NSColor::colorWithWhite_alpha(1.0, 0.14).CGColor()));
    }
    let number = label(&(index + 1).to_string(), HINT_SIZE, medium(), 0.85, mtm);
    number.setAlignment(NSTextAlignment::Center);
    let height = number.frame().size.height;
    number.setFrame(NSRect::new(
        NSPoint::new(0.0, (KEYCAP - height) / 2.0),
        NSSize::new(KEYCAP, height),
    ));
    cap.addSubview(&number);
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

fn regular() -> NSFontWeight {
    // SAFETY: a constant of AppKit's.
    unsafe { NSFontWeightRegular }
}

fn medium() -> NSFontWeight {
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
fn label(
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
