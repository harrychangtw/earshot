//! What the capsule holds besides the waveform: a line of text, plain or with a band of light
//! sweeping through it while work is under way, a question card, or a reply card. Each is one view at its final
//! size, so the capsule can grow or shrink over it without anything inside moving.
//! Main thread only.

use crate::overlay::HEIGHT;
use crate::reply::{self, Block, Span, Style};
use crate::session::{AskPhase, QuestionView, ReplyView};
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2::{MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSBorderType, NSColor, NSFont, NSFontAttributeName, NSFontWeight, NSFontWeightMedium,
    NSFontWeightRegular, NSFontWeightSemibold, NSForegroundColorAttributeName, NSLineBreakMode,
    NSScreen, NSScrollView, NSScrollerStyle, NSTextAlignment, NSTextField, NSView, NSWorkspace,
};
use objc2_core_foundation::{CFType, CGPoint};
use objc2_foundation::{
    NSArray, NSAttributedString, NSDictionary, NSMutableAttributedString, NSNumber, NSPoint,
    NSRect, NSSize, NSString, ns_string,
};
use objc2_quartz_core::{
    CABasicAnimation, CAGradientLayer, CALayer, CAMediaTiming, CAMediaTimingFunction, CATextLayer,
    CATransaction, kCAMediaTimingFunctionEaseOut,
};

/// Side padding around a line of text.
pub const PADDING: f64 = 22.0;
const TEXT_SIZE: f64 = 13.0;

/// The token count after a line of work under way, and the space before it.
const COUNT_SIZE: f64 = 12.0;
const COUNT_GAP: f64 = 6.0;

/// The grey a working label rests at, and the white that sweeps through it.
const SHIMMER_REST: f64 = 0.45;
/// Half the width of the band of light, as a share of the text's width.
const SHIMMER_BAND: f64 = 0.35;
/// Seconds from one sweep to the next.
const SHIMMER_PERIOD: f64 = 1.8;

/// The narrowest and widest a question card grows.
const CARD_MIN: f64 = 320.0;
const CARD_MAX: f64 = 480.0;
/// From the card's edge to its text; the option rows reach further out, by `ROW_PAD`.
const CARD_PAD: f64 = 20.0;
const CARD_TOP: f64 = 18.0;
const CARD_BOTTOM: f64 = 14.0;
const ROW_PAD: f64 = 8.0;
const ROW_HEIGHT: f64 = 32.0;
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

/// Something shown inside the capsule, at its final size.
pub struct Content {
    pub view: Retained<NSView>,
    pub size: NSSize,
    /// The question on show and its highlight, for a card.
    card: Option<(QuestionView, Retained<CALayer>)>,
    /// The reply on show and the line hidden while the microphone is open: the hint on a full
    /// card, or the preview in a collapsed pill.
    reply: Option<(ReplyView, Retained<NSTextField>)>,
    /// There is more than fits, so it needs the pointer to scroll.
    pub scrolls: bool,
    /// For a line of work under way: the width of its text alone, and the count after it.
    counter: Option<(f64, Option<Retained<NSTextField>>)>,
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
            counter: None,
        }
    }

    /// Shows the count of `tokens` after a line of work under way. Returns whether the content
    /// changed size.
    pub fn count(&mut self, tokens: &str, mtm: MainThreadMarker) -> bool {
        let Some((text, field)) = self.counter.as_mut() else {
            return false;
        };
        let field = field.get_or_insert_with(|| {
            let field = label("", COUNT_SIZE, regular(), 0.45, mtm);
            // Digits of one width, so the count does not tremble as it rises.
            field.setFont(Some(&NSFont::monospacedDigitSystemFontOfSize_weight(
                COUNT_SIZE,
                regular(),
            )));
            self.view.addSubview(&field);
            field
        });
        field.setStringValue(&NSString::from_str(&format!("{tokens} tokens")));
        field.sizeToFit();
        let fit = field.frame().size;
        let x = PADDING + *text + COUNT_GAP;
        field.setFrameOrigin(NSPoint::new(x, (HEIGHT - fit.height) / 2.0));
        let width = (x + fit.width + PADDING).ceil();
        let changed = width != self.size.width;
        self.size.width = width;
        self.view.setFrameSize(self.size);
        changed
    }

    /// One line of text. While work is under way (`working`) a band of light sweeps through it.
    pub fn text(text: &str, working: bool, mtm: MainThreadMarker) -> Content {
        let label = label(text, TEXT_SIZE, regular(), 1.0, mtm);
        let fit = label.frame().size;
        let size = NSSize::new((fit.width + 2.0 * PADDING).ceil(), HEIGHT);
        let view = layered(size, mtm);
        let origin = NSPoint::new(PADDING, (HEIGHT - fit.height) / 2.0);
        put(&view, label, origin, TEXT_SIZE, working, mtm);
        let mut content = Content::new(view, size);
        content.counter = working.then_some((fit.width, None));
        content
    }

    /// The card for a question: who asks, unless it is Earshot itself, the question, a row for
    /// each option, and what else the user can do.
    pub fn question(shown: &QuestionView, mtm: MainThreadMarker) -> Content {
        let ask = &shown.ask;
        let idle = shown.phase == AskPhase::Idle;
        let source = (ask.owner.is_none() && !ask.source.is_empty())
            .then(|| label(&ask.source, HINT_SIZE, regular(), 0.5, mtm));
        let hint = label(
            "right ⌥ speak  ·  esc dismiss",
            HINT_SIZE,
            regular(),
            0.45,
            mtm,
        );
        let options: Vec<_> = ask
            .options
            .iter()
            .map(|option| label(option, TEXT_SIZE, regular(), 0.92, mtm))
            .collect();

        let one_line = label(&ask.question, QUESTION_SIZE, medium(), 1.0, mtm);
        let widest = options
            .iter()
            .map(|option| option.frame().size.width + KEYCAP + KEYCAP_GAP)
            .chain([one_line.frame().size.width, hint.frame().size.width])
            .fold(0.0, f64::max);
        let width = (widest + 2.0 * CARD_PAD).clamp(CARD_MIN, CARD_MAX).ceil();
        let inner = width - 2.0 * CARD_PAD;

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
        let rows = options.len() as f64;
        let rows_height = if options.is_empty() {
            0.0
        } else {
            SECTION_GAP - ROW_PAD / 2.0 + rows * ROW_HEIGHT + (rows - 1.0) * ROW_GAP
        };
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
        for (index, option) in options.iter().enumerate() {
            let row = NSRect::new(
                NSPoint::new(
                    CARD_PAD - ROW_PAD,
                    top - ROW_HEIGHT - index as f64 * (ROW_HEIGHT + ROW_GAP),
                ),
                NSSize::new(inner + 2.0 * ROW_PAD, ROW_HEIGHT),
            );
            if index == shown.selected {
                without_animation(|| highlight.setFrame(row));
            }
            add_row(&view, index, option, row, inner, mtm);
        }
        let origin = NSPoint::new(CARD_PAD, CARD_BOTTOM);
        if idle {
            // While the user answers aloud, the capsule's bars take the hint's place.
            hint.setFrameOrigin(origin);
            view.addSubview(&hint);
        }

        let mut content = Content::new(view, size);
        content.card = Some((shown.clone(), highlight));
        content
    }

    /// Slides the highlight when `shown` is the question already on show with only another option
    /// selected. Returns whether that was all there was to do.
    pub fn reselect(&mut self, shown: &QuestionView) -> bool {
        let Some((current, highlight)) = self.card.as_mut() else {
            return false;
        };
        if current.ask != shown.ask || current.phase != shown.phase {
            return false;
        }
        let rows = shown.selected as f64 - current.selected as f64;
        let mut frame = highlight.frame();
        frame.origin.y -= rows * (ROW_HEIGHT + ROW_GAP);
        // SAFETY: a constant string of QuartzCore's.
        let ease =
            CAMediaTimingFunction::functionWithName(unsafe { kCAMediaTimingFunctionEaseOut });
        CATransaction::begin();
        CATransaction::setAnimationDuration(SLIDE);
        CATransaction::setAnimationTimingFunction(Some(&ease));
        highlight.setFrame(frame);
        CATransaction::commit();
        current.selected = shown.selected;
        true
    }

    /// The card for a reply: all of it, scrolling when it is long, and what the user can do.
    /// Once collapsed, it is a compact pill with the opening line cut short.
    pub fn reply(shown: &ReplyView, mtm: MainThreadMarker) -> Content {
        if shown.collapsed {
            return Content::collapsed_reply(shown, mtm);
        }
        let hint = label(
            "hold right ⌥ to answer  ·  esc close",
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
        content.reply = Some((shown.clone(), hint));
        content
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

    /// Whether this is a card with the microphone open for its answer.
    pub fn listening(&self) -> bool {
        if let Some((reply, _)) = &self.reply {
            return reply.listening;
        }
        self.card
            .as_ref()
            .is_some_and(|(view, _)| view.phase == AskPhase::Listening)
    }

    /// The question this is the card for.
    pub fn asked(&self) -> Option<u64> {
        self.card.as_ref().map(|(view, _)| view.ask.id)
    }

    /// Centres the content in a capsule `width` wide, standing on its bottom edge: that edge and
    /// the centre stay put on the screen while the capsule changes size.
    pub fn centre(&self, width: f64) {
        let x = (width - self.size.width) / 2.0;
        self.view.setFrameOrigin(NSPoint::new(x, 0.0));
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

/// One option: its number on a keycap, and its label, cut short if it cannot fit.
fn add_row(
    view: &NSView,
    index: usize,
    option: &NSTextField,
    row: NSRect,
    inner: f64,
    mtm: MainThreadMarker,
) {
    let cap = NSView::initWithFrame(
        NSView::alloc(mtm),
        NSRect::new(
            NSPoint::new(CARD_PAD, row.origin.y + (ROW_HEIGHT - KEYCAP) / 2.0),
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
    let fit = option.frame().size;
    option.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    option.setFrame(NSRect::new(
        NSPoint::new(
            CARD_PAD + start,
            row.origin.y + (ROW_HEIGHT - fit.height) / 2.0,
        ),
        NSSize::new(fit.width.min(inner - start), fit.height),
    ));
    view.addSubview(option);
}

/// Puts `label` in `view` at `origin`, or its shimmering twin while work is under way.
fn put(
    view: &NSView,
    label: Retained<NSTextField>,
    origin: NSPoint,
    size: f64,
    working: bool,
    mtm: MainThreadMarker,
) {
    if working && let Some(layer) = view.layer() {
        let frame = NSRect::new(origin, label.frame().size);
        layer.addSublayer(&shimmer(&label.stringValue(), size, frame, mtm));
    } else {
        label.setFrameOrigin(origin);
        view.addSubview(&label);
    }
}

/// Grey text with a band of white sweeping through it from left to right, over and over. The
/// window server runs the sweep, so it costs this process nothing while it plays.
fn shimmer(text: &NSString, size: f64, frame: NSRect, mtm: MainThreadMarker) -> Retained<CALayer> {
    let mask = CATextLayer::new();
    let font = NSFont::systemFontOfSize(size);
    // SAFETY: a text layer takes an NSString, and an NSFont is a CTFont.
    unsafe {
        mask.setString(Some(text));
        mask.setFont(Some(&*(&*font as *const NSFont as *const CFType)));
    }
    mask.setFontSize(size);
    let scale = NSScreen::mainScreen(mtm).map_or(2.0, |screen| screen.backingScaleFactor());
    mask.setContentsScale(scale);
    // A label keeps 2 points free on each side of its text.
    mask.setFrame(NSRect::new(NSPoint::new(2.0, 0.0), frame.size));

    let gradient = CAGradientLayer::new();
    gradient.setFrame(frame);
    gradient.setStartPoint(CGPoint::new(0.0, 0.5));
    gradient.setEndPoint(CGPoint::new(1.0, 0.5));
    let colors = [SHIMMER_REST, 1.0, SHIMMER_REST]
        .map(|alpha| NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 1.0, 1.0, alpha).CGColor());
    let colors = colors.each_ref().map(|color| {
        // SAFETY: a CGColor is an object that an NSArray can hold.
        unsafe { &*(&**color as *const _ as *const AnyObject) }
    });
    // SAFETY: the array holds CGColors, which is what the gradient expects.
    unsafe {
        gradient.setColors(Some(&NSArray::from_slice(&colors)));
        gradient.setMask(Some(&mask));
    }
    let (from, to) = sweep();
    gradient.setLocations(Some(&numbers(from)));
    if !NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion() {
        let animation = CABasicAnimation::animationWithKeyPath(Some(ns_string!("locations")));
        // SAFETY: locations are arrays of numbers.
        unsafe {
            animation.setFromValue(Some(&numbers(from)));
            animation.setToValue(Some(&numbers(to)));
        }
        animation.setDuration(SHIMMER_PERIOD);
        animation.setRepeatCount(f32::INFINITY);
        animation.setRemovedOnCompletion(false);
        // Counted from one fixed moment, so a new status carries on the sweep of the last.
        animation.setBeginTime(1.0);
        gradient.addAnimation_forKey(&animation, Some(ns_string!("shimmer")));
    }
    gradient.into_super()
}

/// Where the band's edges and centre are at the start and the end of a sweep: just out of the
/// text on the left, then just out on the right, so the loop has no visible seam.
fn sweep() -> ([f64; 3], [f64; 3]) {
    let band = 2.0 * SHIMMER_BAND;
    (
        [-band, -SHIMMER_BAND, 0.0],
        [1.0, 1.0 + SHIMMER_BAND, 1.0 + band],
    )
}

fn numbers(values: [f64; 3]) -> Retained<NSArray<NSNumber>> {
    NSArray::from_retained_slice(&values.map(NSNumber::new_f64))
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
    fn a_sweep_starts_and_ends_outside_the_text() {
        let (from, to) = sweep();
        assert!(from.iter().all(|x| *x <= 0.0));
        assert!(to.iter().all(|x| *x >= 1.0));
        for band in [from, to] {
            assert!((band[1] - band[0] - SHIMMER_BAND).abs() < 1e-9);
            assert!((band[2] - band[1] - SHIMMER_BAND).abs() < 1e-9);
        }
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
}
