//! The line shown while work is under way: what is being done, with a band of light sweeping
//! through it, and after it the count of tokens written so far. A new text sweeps up into the
//! place of the old one, and the count rolls like an odometer on every reading.
//! Positions are read from the clock, so [`Progress::tick`] can redraw at any moment and says
//! when there is nothing left to move.
//! Main thread only.

use crate::content::{EDGE, PADDING, TEXT_SIZE};
use crate::motion::{self, MORPH, reduce_motion};
use crate::overlay::HEIGHT;
use objc2::MainThreadMarker;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::{
    NSAttributedStringNSStringDrawing, NSColor, NSFont, NSFontAttributeName, NSFontWeightRegular,
    NSScreen, NSView,
};
use objc2_core_foundation::{CFType, CGPoint};
use objc2_foundation::{
    NSArray, NSAttributedString, NSDictionary, NSNumber, NSPoint, NSRect, NSSize, NSString,
    ns_string,
};
use objc2_quartz_core::{
    CABasicAnimation, CAGradientLayer, CALayer, CAMediaTiming, CATextLayer, CATransaction,
};
use std::time::Instant;

/// The grey a working label rests at, and the white that sweeps through it.
const SHIMMER_REST: f64 = 0.45;
/// Half the width of the band of light, as a share of the text's width.
const SHIMMER_BAND: f64 = 0.35;
/// Seconds from one sweep to the next.
const SHIMMER_PERIOD: f64 = 1.8;

/// The narrowest the pill is while a line of work is under way, and the width its rows below are
/// laid out in. A wider status still grows the pill; below this the text keeps its left edge and
/// the count its right edge while work moves on, and opening the rows below changes nothing.
pub const WIDTH: f64 = crate::place::WORK;
/// The space between the text and the count when the text leaves no more room for it.
const COUNT_GAP: f64 = 10.0;
/// The token count.
const COUNT_SIZE: f64 = 12.0;
/// The grey of the count.
const COUNT_GREY: f64 = 0.45;

/// The slit the text and the count are seen through: how high above the capsule's bottom edge it
/// starts, its height, close around the text, and how much of it fades out at each end.
const SLIT_BOTTOM: f64 = 9.0;
const SLIT: f64 = 20.0;
const SLIT_FADE: f64 = 2.5;
/// From one text or digit to the next below it: far enough that only one shows at rest.
const TEXT_PITCH: f64 = 22.0;
const DIGIT_PITCH: f64 = 18.0;
/// What a text layer keeps free below the baseline.
const DESCENT: f64 = 5.0;

/// A value on its way from one place to another since `start`.
#[derive(Clone, Copy)]
pub(crate) struct Glide {
    start: Instant,
    /// Seconds before it sets off, and seconds it then takes.
    delay: f64,
    seconds: f64,
    pub(crate) from: f64,
    pub(crate) to: f64,
}

impl Glide {
    /// At rest.
    pub(crate) fn still(at: f64) -> Glide {
        Glide {
            start: Instant::now(),
            delay: 0.0,
            seconds: 0.0,
            from: at,
            to: at,
        }
    }

    pub(crate) fn at(&self, now: Instant) -> f64 {
        let t = now.saturating_duration_since(self.start).as_secs_f64();
        motion::settle(t - self.delay, self.seconds, self.from, self.to)
    }

    pub(crate) fn moving(&self, now: Instant) -> bool {
        self.from != self.to
            && now.saturating_duration_since(self.start).as_secs_f64() < self.delay + self.seconds
    }

    /// The way to `to` from wherever it is now, in `seconds`.
    pub(crate) fn toward(&self, to: f64, now: Instant, seconds: f64) -> Glide {
        Glide {
            start: now,
            delay: 0.0,
            seconds,
            from: self.at(now),
            to,
        }
    }

    /// Heads for `to` from wherever it is, or is there at once unless `animate`.
    fn head(&mut self, to: f64, now: Instant, animate: bool) {
        *self = if animate {
            self.toward(to, now, MORPH)
        } else {
            Glide::still(to)
        };
    }
}

/// The content of a line of work under way.
pub struct Progress {
    text: String,
    /// The light sweeps through the text: the work goes on.
    lit: bool,
    /// The slit the texts sweep through, and its soft edges.
    slit: Retained<CALayer>,
    mask: Retained<CAGradientLayer>,
    /// The text on show, last, and those still on their way out above it.
    texts: Vec<Retained<CALayer>>,
    /// Which of `texts` is in place: it heads for the last.
    position: Glide,
    /// The room the text takes, and the width of the whole line.
    text_width: Glide,
    width: Glide,
    count: Option<Count>,
    /// The width of the box the line is joined to, or 0: the count keeps to its right edge.
    least: f64,
}

impl Progress {
    /// Puts a line that says `text` in `view`.
    pub fn new(text: &str, view: &NSView, mtm: MainThreadMarker) -> Progress {
        let slit = CALayer::new();
        let mask = soft_edges();
        slit.setMasksToBounds(true);
        // SAFETY: the mask is a layer of its own, in no other tree.
        unsafe { slit.setMask(Some(&mask)) };
        if let Some(layer) = view.layer() {
            layer.addSublayer(&slit);
        }
        let mut progress = Progress {
            text: String::new(),
            lit: true,
            slit,
            mask,
            texts: Vec::new(),
            position: Glide::still(0.0),
            text_width: Glide::still(0.0),
            width: Glide::still(0.0),
            count: None,
            least: 0.0,
        };
        progress.say(text, false, mtm);
        progress
    }

    /// The width of the whole line once it is still.
    pub fn width(&self) -> f64 {
        self.width.to
    }

    /// The width it would have with no box joined to it.
    pub fn natural_width(&self) -> f64 {
        pill_width(self.text_width.to, self.count.as_ref().map(|c| c.width()))
    }

    /// The width of the whole line now.
    pub fn width_now(&self) -> f64 {
        self.width.at(Instant::now())
    }

    /// Sweeps `text` up into the place of the one on show. Does nothing when it is the same.
    pub fn say(&mut self, text: &str, animate: bool, mtm: MainThreadMarker) {
        self.put(text, true, animate, mtm);
    }

    /// The same for a `text` that is no longer worked on: no light sweeps through it.
    pub fn rest(&mut self, text: &str, animate: bool, mtm: MainThreadMarker) {
        self.put(text, false, animate, mtm);
    }

    fn put(&mut self, text: &str, lit: bool, animate: bool, mtm: MainThreadMarker) {
        if self.text == text && self.lit == lit {
            return;
        }
        self.lit = lit;
        let animate = animate && !reduce_motion();
        let now = Instant::now();
        let font = NSFont::systemFontOfSize(TEXT_SIZE);
        let width = measure(text, &font).ceil();
        let layer = shimmer(text, &font, width, lit, mtm);
        without_animation(|| self.slit.addSublayer(&layer));
        self.texts.push(layer);
        let last = (self.texts.len() - 1) as f64;
        self.position = if animate {
            self.position.toward(last, now, motion::SWEEP)
        } else {
            Glide::still(last)
        };
        self.text = text.to_owned();
        self.text_width.head(width, now, animate);
        self.resize(now, animate);
        self.tick();
    }

    /// Rolls the count to `tokens`, or just shows it unless `animate`. An empty one goes.
    pub fn count(&mut self, tokens: &str, animate: bool, view: &NSView, mtm: MainThreadMarker) {
        let animate = animate && !reduce_motion();
        let now = Instant::now();
        if tokens.is_empty() {
            if let Some(count) = self.count.take() {
                count.layer.removeFromSuperlayer();
                self.resize(now, animate);
            }
            return;
        }
        let count = self.count.get_or_insert_with(|| {
            let count = Count::new(mtm);
            if let Some(layer) = view.layer() {
                layer.addSublayer(&count.layer);
            }
            count
        });
        if count.set(tokens, now, animate) {
            self.resize(now, animate);
            self.tick();
        }
    }

    /// Makes the line at least `width` wide.
    pub fn widen(&mut self, width: f64, animate: bool) {
        if self.least != width {
            self.least = width;
            self.resize(Instant::now(), animate && !reduce_motion());
        }
    }

    /// Heads for the width that the text and the count need, no less than [`WIDTH`]: an even one,
    /// like the capsule's.
    fn resize(&mut self, now: Instant, animate: bool) {
        let count = self.count.as_ref().map(|c| c.width());
        let width = pill_width(self.text_width.to, count).max(self.least);
        // Already on its way there, it keeps its pace.
        if width != self.width.to || !animate {
            self.width.head(width, now, animate);
        }
    }

    /// Draws the line as it is now. Returns whether something still moves.
    pub fn tick(&mut self) -> bool {
        let now = Instant::now();
        let position = self.position.at(now);
        let gone = (position.floor() as usize).min(self.texts.len() - 1);
        for old in self.texts.drain(..gone) {
            old.removeFromSuperlayer();
        }
        self.position.from -= gone as f64;
        self.position.to -= gone as f64;
        let position = position - gone as f64;
        let text_width = self.text_width.at(now);
        without_animation(|| {
            let size = NSSize::new(text_width, SLIT);
            let bottom = SLIT_BOTTOM;
            self.slit
                .setFrame(NSRect::new(NSPoint::new(EDGE, bottom), size));
            self.mask.setFrame(NSRect::new(NSPoint::ZERO, size));
            for (index, layer) in self.texts.iter().enumerate() {
                let y = text_bottom() + motion::rise(position, index, TEXT_PITCH);
                let mut frame = layer.frame();
                frame.origin.y = y;
                layer.setFrame(frame);
                layer.setOpacity(motion::leaving_text(position, index) as f32);
            }
        });
        let mut moving = [self.position, self.text_width, self.width]
            .iter()
            .any(|glide| glide.moving(now));
        if let Some(count) = &mut self.count {
            // The count keeps to the pill's right edge, whether it is one digit or five.
            let right = self.width.at(now) - PADDING;
            moving |= count.tick(right, now);
        }
        moving
    }
}

/// The width of the pill for a line whose text is `text_width` wide, with a count `count_width`
/// wide when there is one. It is never under [`WIDTH`], and grows a whole step at a time.
fn pill_width(text_width: f64, count_width: Option<f64>) -> f64 {
    let count = count_width.map_or(0.0, |width| COUNT_GAP + width);
    crate::place::step((2.0 * PADDING + text_width + count).max(WIDTH))
}

/// The count: a column for each character, all seen through one slit.
struct Count {
    text: String,
    /// Holds the slit.
    layer: Retained<CALayer>,
    slit: Retained<CALayer>,
    mask: Retained<CAGradientLayer>,
    columns: Vec<Column>,
    font: Retained<NSFont>,
    /// The width of every character.
    advance: f64,
    scale: f64,
}

impl Count {
    fn new(mtm: MainThreadMarker) -> Count {
        let font = NSFont::monospacedSystemFontOfSize_weight(COUNT_SIZE, regular());
        let layer = CALayer::new();
        layer.setOpacity(COUNT_GREY as f32);
        let slit = CALayer::new();
        let mask = soft_edges();
        slit.setMasksToBounds(true);
        // SAFETY: the mask is a layer of its own, in no other tree.
        unsafe { slit.setMask(Some(&mask)) };
        layer.addSublayer(&slit);
        Count {
            text: String::new(),
            layer,
            slit,
            mask,
            columns: Vec::new(),
            advance: measure("0", &font),
            font,
            scale: scale(mtm),
        }
    }

    /// The width the count takes once it is still.
    fn width(&self) -> f64 {
        (self.text.chars().count() as f64 * self.advance).ceil()
    }

    /// Heads for `text`. Returns whether it is a new one.
    fn set(&mut self, text: &str, now: Instant, animate: bool) -> bool {
        if self.text == text {
            return false;
        }
        self.text = text.to_owned();
        let chars: Vec<char> = text.chars().collect();
        while self.columns.len() < chars.len() {
            let column = Column::new(&self.font, self.advance, self.scale);
            for layer in &column.layers {
                self.slit.addSublayer(layer);
            }
            self.columns.push(column);
        }
        // The last digit goes first, as on a mechanical counter.
        for (index, column) in self.columns.iter_mut().enumerate() {
            let to = chars.get(index).copied().unwrap_or(' ');
            let place = chars.len().saturating_sub(index + 1);
            column.set(to, place as f64 * motion::ROLL_STAGGER, now, animate);
        }
        true
    }

    /// Draws the count as it is now, ending at `right`. Returns whether something still moves.
    fn tick(&mut self, right: f64, now: Instant) -> bool {
        let mut moving = false;
        without_animation(|| {
            for (index, column) in self.columns.iter_mut().enumerate() {
                let x = (index as f64 * self.advance * self.scale).round() / self.scale;
                moving |= column.tick(x, now);
            }
            // Columns that a shorter count left empty.
            while !moving && self.columns.last().is_some_and(Column::blank) {
                for layer in self.columns.pop().iter().flat_map(|c| &c.layers) {
                    layer.removeFromSuperlayer();
                }
            }
            let width = (self.columns.len() as f64 * self.advance).ceil();
            let size = NSSize::new(width, SLIT);
            let origin = NSPoint::new((right - width).round(), SLIT_BOTTOM);
            self.layer.setFrame(NSRect::new(origin, size));
            for layer in [&*self.slit, &**self.mask] {
                layer.setFrame(NSRect::new(NSPoint::ZERO, size));
            }
        });
        moving
    }
}

/// One place of the count: a strip of characters that rolls upward to its last.
struct Column {
    strip: Vec<char>,
    /// Which of `strip` is in place.
    position: Glide,
    /// The character in place and the one coming up below it, and what each says.
    layers: [Retained<CATextLayer>; 2],
    drawn: [char; 2],
}

impl Column {
    fn new(font: &NSFont, advance: f64, scale: f64) -> Column {
        let size = NSSize::new(advance.ceil(), text_height(font.ascender()));
        let layers = [(); 2].map(|()| {
            let layer = text_layer("", font, scale);
            layer.setBounds(NSRect::new(NSPoint::ZERO, size));
            layer.setAnchorPoint(CGPoint::ZERO);
            layer
        });
        Column {
            strip: vec![' '],
            position: Glide::still(0.0),
            layers,
            drawn: [' '; 2],
        }
    }

    /// Rolls on to `to`, `delay` seconds from now, or is there at once unless `animate`.
    fn set(&mut self, to: char, delay: f64, now: Instant, animate: bool) {
        if !animate {
            self.strip = vec![to];
            self.position = Glide::still(0.0);
            return;
        }
        let Some(&last) = self.strip.last() else {
            return;
        };
        if last == to {
            return;
        }
        let position = self.position.at(now);
        let passed = (position.floor() as usize).min(self.strip.len() - 1);
        self.strip.drain(..passed);
        self.strip.extend(roll(last, to));
        self.position = Glide {
            start: now,
            // One that already rolls does not stop to wait.
            delay: if self.position.moving(now) {
                0.0
            } else {
                delay
            },
            seconds: motion::ROLL,
            from: position - passed as f64,
            to: (self.strip.len() - 1) as f64,
        };
    }

    fn blank(&self) -> bool {
        self.strip == [' ']
    }

    /// Draws the column as it is now, at `x`. Returns whether it still rolls.
    fn tick(&mut self, x: f64, now: Instant) -> bool {
        let moving = self.position.moving(now);
        if !moving {
            self.strip.drain(..self.strip.len() - 1);
            self.position = Glide::still(0.0);
        }
        let position = self.position.at(now);
        let first = (position.floor() as usize).min(self.strip.len() - 1);
        for (slot, layer) in self.layers.iter().enumerate() {
            let index = first + slot;
            let char = self.strip.get(index).copied().unwrap_or(' ');
            if self.drawn[slot] != char {
                // SAFETY: a text layer takes an NSString.
                unsafe { layer.setString(Some(&NSString::from_str(&char.to_string()))) };
                self.drawn[slot] = char;
            }
            let y = text_bottom() + motion::rise(position, index, DIGIT_PITCH);
            layer.setPosition(NSPoint::new(x, y));
        }
        moving
    }
}

/// The characters a column passes on its way up from `from` to `to`: every digit between two
/// digits, going round from 9 to 0, and straight to anything else.
fn roll(from: char, to: char) -> Vec<char> {
    let (Some(start), Some(end)) = (from.to_digit(10), to.to_digit(10)) else {
        return vec![to];
    };
    let steps = (end + 10 - start) % 10;
    (1..=steps)
        .filter_map(|step| char::from_digit((start + step) % 10, 10))
        .collect()
}

/// How high above the capsule's bottom edge the text and the count both stand, whatever their
/// size: capitals and digits of the text's font are then in the capsule's middle.
fn baseline(cap_height: f64) -> f64 {
    ((HEIGHT - cap_height) / 2.0).round()
}

/// The height of a text layer whose font reaches `ascender` above the baseline. The layer hangs
/// its text from its top, so that leaves [`DESCENT`] below the baseline in every font.
pub(crate) fn text_height(ascender: f64) -> f64 {
    ascender + DESCENT
}

/// Where in its slit the bottom of a text layer is, once the text is in place.
fn text_bottom() -> f64 {
    let cap = NSFont::systemFontOfSize(TEXT_SIZE).capHeight();
    baseline(cap) - DESCENT - SLIT_BOTTOM
}

/// A mask as tall as the slit that fades out at its top and bottom.
pub(crate) fn soft_edges() -> Retained<CAGradientLayer> {
    let mask = gradient([0.0, 1.0, 1.0, 0.0]);
    let fade = SLIT_FADE / SLIT;
    // SAFETY: locations are an array of numbers.
    mask.setLocations(Some(&numbers([0.0, fade, 1.0 - fade, 1.0])));
    mask
}

/// Grey text with a band of white sweeping through it from left to right, over and over. The
/// window server runs the sweep, so it costs this process nothing while it plays. Without `lit` it
/// stays grey.
fn shimmer(
    text: &str,
    font: &NSFont,
    width: f64,
    lit: bool,
    mtm: MainThreadMarker,
) -> Retained<CALayer> {
    let size = NSSize::new(width, text_height(font.ascender()));
    let frame = NSRect::new(NSPoint::ZERO, size);
    let mask = text_layer(text, font, scale(mtm));
    mask.setFrame(frame);

    let gradient = gradient([SHIMMER_REST, 1.0, SHIMMER_REST]);
    gradient.setFrame(frame);
    gradient.setStartPoint(CGPoint::new(0.0, 0.5));
    gradient.setEndPoint(CGPoint::new(1.0, 0.5));
    // SAFETY: the mask is a layer of its own, in no other tree.
    unsafe { gradient.setMask(Some(&mask)) };
    let (from, to) = sweep();
    gradient.setLocations(Some(&numbers(from)));
    if lit && !reduce_motion() {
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

/// A gradient through white at each of `alphas`.
fn gradient<const N: usize>(alphas: [f64; N]) -> Retained<CAGradientLayer> {
    let gradient = CAGradientLayer::new();
    let colors = alphas
        .map(|alpha| NSColor::colorWithSRGBRed_green_blue_alpha(1.0, 1.0, 1.0, alpha).CGColor());
    let colors = colors.each_ref().map(|color| {
        // SAFETY: a CGColor is an object that an NSArray can hold.
        unsafe { &*(&**color as *const _ as *const AnyObject) }
    });
    // SAFETY: the array holds CGColors, which is what the gradient expects.
    unsafe { gradient.setColors(Some(&NSArray::from_slice(&colors))) };
    gradient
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

fn numbers<const N: usize>(values: [f64; N]) -> Retained<NSArray<NSNumber>> {
    NSArray::from_retained_slice(&values.map(NSNumber::new_f64))
}

/// White text in `font`.
pub(crate) fn text_layer(text: &str, font: &NSFont, scale: f64) -> Retained<CATextLayer> {
    let layer = CATextLayer::new();
    // SAFETY: a text layer takes an NSString, and an NSFont is a CTFont.
    unsafe {
        layer.setString(Some(&NSString::from_str(text)));
        layer.setFont(Some(&*(font as *const NSFont as *const CFType)));
    }
    layer.setFontSize(font.pointSize());
    layer.setContentsScale(scale);
    layer
}

/// The width of `text` in `font`.
pub(crate) fn measure(text: &str, font: &NSFont) -> f64 {
    // SAFETY: AppKit's own key, with the font it takes.
    unsafe {
        let font: &AnyObject = font;
        let attributes = NSDictionary::from_slices(&[NSFontAttributeName], &[font]);
        NSAttributedString::new_with_attributes(&NSString::from_str(text), &attributes)
            .size()
            .width
    }
}

/// Pixels to a point on the main screen.
pub(crate) fn scale(mtm: MainThreadMarker) -> f64 {
    NSScreen::mainScreen(mtm).map_or(2.0, |screen| screen.backingScaleFactor())
}

fn regular() -> objc2_app_kit::NSFontWeight {
    // SAFETY: a constant of AppKit's.
    unsafe { NSFontWeightRegular }
}

pub(crate) fn without_animation(change: impl FnOnce()) {
    CATransaction::begin();
    CATransaction::setDisableActions(true);
    change();
    CATransaction::commit();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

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
    fn a_digit_rolls_upward_through_every_digit_between() {
        assert_eq!(roll('3', '6'), ['4', '5', '6']);
        // Round from 9 to 0, never backward.
        assert_eq!(roll('8', '1'), ['9', '0', '1']);
        assert_eq!(roll('9', '0'), ['0']);
        assert_eq!(roll('5', '5'), []);
        // A new place, and a point or a letter where a digit was, take one step.
        assert_eq!(roll(' ', '7'), ['7']);
        assert_eq!(roll('3', '.'), ['.']);
        assert_eq!(roll('.', '0'), ['0']);
        assert_eq!(roll('k', ' '), [' ']);
    }

    /// A count at rest at `text`, without its layers on a screen.
    fn count(text: &str, now: Instant) -> Vec<Column> {
        let font = NSFont::monospacedSystemFontOfSize_weight(COUNT_SIZE, regular());
        let column = |char| {
            let mut column = Column::new(&font, 8.0, 2.0);
            column.set(char, 0.0, now, false);
            column
        };
        text.chars().map(column).collect()
    }

    #[test]
    fn a_column_settles_on_its_last_character_and_then_rests() {
        let now = Instant::now();
        for (from, to) in [("139 ", "1.2k"), ("9.9k ", "10.0k"), ("16.0k", "42   ")] {
            let mut columns = count(from, now);
            for (column, to) in columns.iter_mut().zip(to.chars()) {
                column.set(to, 0.1, now, true);
                let changes = column.strip.len() > 1;
                assert_eq!(column.tick(0.0, now), changes);
                assert!(!column.tick(0.0, now + Duration::from_secs(2)));
                assert_eq!(column.strip, [to]);
                assert_eq!(column.drawn, [to, ' ']);
            }
        }
    }

    #[test]
    fn a_reading_in_the_middle_of_a_roll_carries_on_without_a_jump() {
        let now = Instant::now();
        let mut column = count("1", now).remove(0);
        column.set('4', 0.0, now, true);
        let later = now + Duration::from_millis(60);
        let shown = |column: &Column| {
            let position = column.position.at(later);
            (column.strip[position as usize], position.fract())
        };
        let before = shown(&column);
        column.set('6', 0.2, later, true);
        let after = shown(&column);
        assert_eq!(before.0, after.0);
        assert!((before.1 - after.1).abs() < 1e-9);
        assert_eq!(column.strip.last(), Some(&'6'));
    }

    #[test]
    fn the_text_and_the_count_stand_on_one_baseline() {
        let text = NSFont::systemFontOfSize(TEXT_SIZE);
        let count = NSFont::monospacedSystemFontOfSize_weight(COUNT_SIZE, regular());
        // The baseline is the ascender down from the top of each layer.
        for font in [&text, &count] {
            let top = text_height(font.ascender());
            assert!((top - font.ascender() - DESCENT).abs() < 1e-9);
        }
        // Capitals are in the middle of the capsule, to the point the baseline is rounded to.
        let cap = text.capHeight();
        let middle = baseline(cap) + cap / 2.0;
        assert!((middle - HEIGHT / 2.0).abs() <= 0.5);
        // The slit holds the text, descenders and all, well inside the capsule.
        assert!(baseline(cap) + text.capHeight() + 1.0 <= SLIT_BOTTOM + SLIT);
        assert!(baseline(cap) + text.descender() >= SLIT_BOTTOM + 1.0);
        const { assert!(HEIGHT - (SLIT_BOTTOM + SLIT) >= 10.0) };
        // At rest nothing of the next digit or text shows below.
        for (font, pitch) in [(&text, TEXT_PITCH), (&count, DIGIT_PITCH)] {
            assert!(baseline(cap) + font.capHeight() - pitch <= SLIT_BOTTOM);
        }
    }

    #[test]
    fn every_character_of_the_count_is_as_wide() {
        let font = NSFont::monospacedSystemFontOfSize_weight(COUNT_SIZE, regular());
        let width = measure("0", &font);
        for char in "123456789.km".chars() {
            assert!((measure(&char.to_string(), &font) - width).abs() < 1e-9);
        }
    }

    #[test]
    fn the_pill_holds_its_width_while_the_text_and_the_count_grow() {
        // A short line, with and without a count, is as wide as the rows below it.
        assert_eq!(pill_width(80.0, None), WIDTH);
        assert_eq!(pill_width(80.0, Some(30.0)), WIDTH);
        assert_eq!(pill_width(200.0, Some(40.0)), WIDTH);
        // Only a line longer than the pill holds grows it, and then by a whole step.
        let text = WIDTH - 2.0 * PADDING - COUNT_GAP - 32.0;
        let grown = pill_width(text + 1.0, Some(32.0));
        assert!(grown > WIDTH);
        assert_eq!(grown, crate::place::PANEL);
        assert_eq!(pill_width(text + 40.0, Some(32.0)), grown);
    }

    #[test]
    fn a_glide_starts_after_its_delay_and_stops_when_it_is_there() {
        let now = Instant::now();
        let glide = Glide {
            start: now,
            delay: 0.1,
            seconds: 0.2,
            from: 1.0,
            to: 3.0,
        };
        let at = |ms| glide.at(now + Duration::from_millis(ms));
        assert_eq!((at(0), at(100), at(301)), (1.0, 1.0, 3.0));
        assert!(glide.moving(now) && !glide.moving(now + Duration::from_millis(301)));
        assert!(!Glide::still(4.0).moving(now));
        assert_eq!(Glide::still(4.0).at(now), 4.0);
    }
}
