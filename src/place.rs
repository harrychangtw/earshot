//! Where the capsule stands, and the widths it comes in. It stands near the bottom of the screen,
//! in the middle, until the user drags it by its tab; where they leave it is kept for the next
//! run. Everything that belongs to the capsule reads its place here, so it all moves together.
//! The place is for the main thread only.

use crate::hlog;
use crate::motion::{self, Track};
use objc2_foundation::{NSPoint, NSRect, NSSize};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::path::PathBuf;

/// Distance from the bottom of the usable screen.
pub const BOTTOM: f64 = 48.0;
/// Kept free between the capsule and the other edges of the screen.
const MARGIN: f64 = 8.0;
/// Let go this near to its own place, the capsule goes back there.
const HOME: f64 = 28.0;
/// How much the capsule's top edge rises to make room for its tab, and in how many seconds.
pub const CROWN: f64 = 12.0;
const RISE: f64 = 0.2;
/// Seconds it takes to go back.
const RETURN: f64 = 0.32;

/// The narrowest capsule after the waveform's, and from one width to the next. Fewer widths, well
/// apart, so a word more or less does not make the capsule twitch.
const STEP: f64 = 80.0;
const FIRST: f64 = 240.0;
/// The width of a card and of the box to type in: they join without either changing.
pub const PANEL: f64 = FIRST + 3.0 * STEP;
/// The width of a line of work.
pub const WORK: f64 = FIRST + 2.0 * STEP;

/// The width a capsule takes whose content needs `width`.
pub fn step(width: f64) -> f64 {
    FIRST + ((width - FIRST) / STEP).ceil().max(0.0) * STEP
}

/// How far the capsule is from its own place, in points to the right and up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Offset {
    x: f64,
    y: f64,
}

struct Place {
    x: Track,
    y: Track,
    /// Where it was when the drag began.
    held: Offset,
    /// How far its top edge has risen for the tab.
    crown: Track,
}

thread_local! {
    static PLACE: RefCell<Place> = RefCell::new(Place {
        x: Track::at(0.0),
        y: Track::at(0.0),
        held: Offset::default(),
        crown: Track::at(0.0),
    });
}

fn path() -> PathBuf {
    crate::config::data_dir().join("place.json")
}

/// Takes the capsule to where the user last left it.
pub fn restore() {
    let Some(offset) = std::fs::read(path())
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Offset>(&bytes).ok())
        .filter(|offset| offset.x.is_finite() && offset.y.is_finite())
    else {
        return;
    };
    set(offset);
}

fn set(offset: Offset) {
    PLACE.with_borrow_mut(|place| {
        place.x = Track::at(offset.x);
        place.y = Track::at(offset.y);
    });
}

fn offset() -> Offset {
    PLACE.with_borrow(|place| Offset {
        x: place.x.now(),
        y: place.y.now(),
    })
}

/// Where the capsule has been taken: to the right and up, on the usable screen `area`.
pub fn shift(area: NSRect) -> NSPoint {
    let offset = offset();
    let frame = frame_at(area, NSSize::ZERO, offset);
    NSPoint::new(
        frame.origin.x - area.origin.x - area.size.width / 2.0,
        frame.origin.y - area.origin.y - BOTTOM,
    )
}

/// Whether the capsule is on its way back to its own place, or makes room for its tab.
pub fn moving() -> bool {
    PLACE.with_borrow(|place| place.x.moving() || place.y.moving() || place.crown.moving())
}

/// The room for the tab above what the capsule holds.
pub fn crown() -> f64 {
    PLACE.with_borrow(|place| place.crown.now().round())
}

/// Makes room for the tab, or takes it back. Returns whether that is a change.
pub fn raise(up: bool) -> bool {
    let to = if up { CROWN } else { 0.0 };
    PLACE.with_borrow_mut(|place| {
        let change = place.crown.end() != to;
        place
            .crown
            .go(to, if motion::reduce_motion() { 0.0 } else { RISE });
        change
    })
}

/// The user took hold of the tab.
pub fn grab() {
    let now = offset();
    PLACE.with_borrow_mut(|place| place.held = now);
}

/// The user has dragged the tab by `(dx, dy)` since they took hold of it.
pub fn drag(dx: f64, dy: f64, area: NSRect) {
    let held = PLACE.with_borrow(|place| place.held);
    set(within(
        area,
        Offset {
            x: held.x + dx,
            y: held.y + dy,
        },
    ));
}

/// The user let go of the tab.
pub fn drop() {
    let now = offset();
    if now.x.hypot(now.y) < HOME {
        reset();
    } else {
        save(now);
    }
}

/// Sends the capsule back to its own place.
pub fn reset() {
    PLACE.with_borrow_mut(|place| {
        let time = if motion::reduce_motion() { 0.0 } else { RETURN };
        place.x.go(0.0, time);
        place.y.go(0.0, time);
    });
    save(Offset::default());
}

fn save(offset: Offset) {
    let written = if offset == Offset::default() {
        std::fs::remove_file(path()).or_else(|e| match e.kind() {
            std::io::ErrorKind::NotFound => Ok(()),
            _ => Err(e),
        })
    } else {
        let body = serde_json::to_vec(&offset).unwrap_or_default();
        std::fs::write(path(), body)
    };
    if let Err(e) = written {
        hlog!("could not keep the capsule's place: {e}");
    }
}

/// `offset`, no farther than leaves half a panel and a line of text on the screen.
fn within(area: NSRect, offset: Offset) -> Offset {
    let side = ((area.size.width - PANEL) / 2.0 - MARGIN).max(0.0);
    let top = (area.size.height - BOTTOM - 40.0 - MARGIN).max(0.0);
    Offset {
        x: offset.x.clamp(-side, side),
        y: offset.y.clamp(0.0, top),
    }
}

/// The frame of a capsule `size` large on the usable screen `area`. It stands on its bottom edge
/// and grows up from there; one that would leave the screen moves in as far as it has to.
pub fn frame(area: NSRect, size: NSSize) -> NSRect {
    frame_at(area, size, offset())
}

fn frame_at(area: NSRect, size: NSSize, offset: Offset) -> NSRect {
    let offset = within(area, offset);
    let left = area.origin.x + MARGIN;
    let right = (area.origin.x + area.size.width - MARGIN - size.width).max(left);
    let x = area.origin.x + (area.size.width - size.width) / 2.0 + offset.x;
    let low = area.origin.y + MARGIN;
    let high = (area.origin.y + area.size.height - MARGIN - size.height).max(low);
    let y = area.origin.y + BOTTOM + offset.y;
    NSRect::new(
        NSPoint::new(x.clamp(left, right).round(), y.clamp(low, high).round()),
        size,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: NSRect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1600.0, 1000.0));

    #[test]
    fn widths_come_in_steps_well_apart() {
        assert_eq!(step(10.0), 240.0);
        assert_eq!(step(240.0), 240.0);
        assert_eq!(step(241.0), 320.0);
        assert_eq!(step(PANEL), PANEL);
        assert_eq!(step(481.0), 560.0);
        assert_eq!(step(WORK), WORK);
    }

    #[test]
    fn the_capsule_stands_in_the_middle_until_it_is_dragged() {
        let size = NSSize::new(480.0, 40.0);
        let home = frame_at(AREA, size, Offset::default());
        assert_eq!(home.origin, NSPoint::new(560.0, BOTTOM));
        let moved = frame_at(AREA, size, Offset { x: 100.0, y: 50.0 });
        assert_eq!(moved.origin, NSPoint::new(660.0, BOTTOM + 50.0));
        // Another width stays around the same middle.
        let small = frame_at(AREA, NSSize::new(164.0, 40.0), Offset { x: 100.0, y: 50.0 });
        assert_eq!(small.origin.x + 82.0, moved.origin.x + 240.0);
    }

    #[test]
    fn the_capsule_stays_on_the_screen() {
        let far = Offset { x: 9e9, y: 9e9 };
        for size in [NSSize::new(560.0, 500.0), NSSize::new(164.0, 40.0)] {
            let frame = frame_at(AREA, size, far);
            assert!(frame.origin.x + size.width <= 1600.0 - MARGIN);
            assert!(frame.origin.y + size.height <= 1000.0 - MARGIN);
            assert!(frame.origin.x >= MARGIN && frame.origin.y >= MARGIN);
        }
        // It goes no lower than its own place: its reports stand below it.
        let low = Offset { x: 0.0, y: -40.0 };
        assert_eq!(frame_at(AREA, NSSize::ZERO, low).origin.y, BOTTOM);
    }
}
