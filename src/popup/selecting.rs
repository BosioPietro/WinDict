//! Selecting the body's text with the mouse, to copy it.

use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;

use super::*;

/// The timer, on the card's window, that scrolls the body on while the
/// text is selected past its top or bottom edge.
pub const TIMER_DRAG_SCROLL: usize = 15;
/// How often it scrolls on, in ms: about as often as a frame.
const DRAG_SCROLL_MS: u32 = 16;
/// How far it scrolls each time, in DIPs, the pointer just past the edge,
/// and the most, however far past it is.
const DRAG_SCROLL_MIN: f32 = 2.0;
const DRAG_SCROLL_MAX: f32 = 24.0;

/// The left button, down on the body's text.
pub(super) struct Selecting {
    /// Where the selection begins.
    anchor: TextPoint,
    /// The word a double click selected, which the selection keeps as it's
    /// dragged on from it.
    word: Option<(TextPoint, TextPoint)>,
    /// Where the button went down, in window pixels.
    from: (i32, i32),
    /// Whether the pointer has moved far enough to select, rather than
    /// click: a click still follows a link.
    dragged: bool,
}

/// When and where the left button last went down on the body, to tell a
/// double click.
#[derive(Clone, Copy)]
pub(super) struct Press {
    time: u32,
    at: (i32, i32),
}

impl Popup {
    /// The left button went down at a point in window pixels: on the body,
    /// it starts selecting from the text nearest it, and a second time in
    /// a row selects the word there. What was selected goes. Returns
    /// whether it was on the body's text.
    pub(super) fn press_text(&mut self, x: i32, y: i32) -> Result<bool> {
        let time = unsafe { GetMessageTime() } as u32;
        let last = self.last_press.replace(Press { time, at: (x, y) });
        let double = last.is_some_and(|p| {
            let near = |d: i32, metric| d.abs() <= unsafe { GetSystemMetrics(metric) } / 2;
            time.wrapping_sub(p.time) <= unsafe { GetDoubleClickTime() }
                && near(x - p.at.0, SM_CXDOUBLECLK)
                && near(y - p.at.1, SM_CYDOUBLECLK)
        });
        let point = self.body_point(x, y).and_then(|(bx, by)| {
            let s = self.scale;
            self.shown.as_ref()?.body.text_point(bx / s, by / s)
        });
        let Some(point) = point else {
            self.select(None)?;
            return Ok(false);
        };
        let word = if double {
            // A third press starts afresh.
            self.last_press = None;
            let word = self.shown.as_ref().map(|s| s.body.word_at(point));
            Some(word.unwrap_or((point, point)))
        } else {
            None
        };
        self.selecting = Some(Selecting {
            anchor: word.map_or(point, |(from, _)| from),
            word,
            from: (x, y),
            dragged: false,
        });
        self.select(word)?;
        Ok(true)
    }

    /// The pointer at a point in window pixels with the button down on the
    /// text: selects from where it went down to the text nearest the
    /// pointer, once it's moved far enough not to be a click. Past the top
    /// or bottom of the body, the body scrolls on, to select what's there.
    pub(super) fn drag_text(&mut self, x: i32, y: i32) -> Result<()> {
        let Some(selecting) = self.selecting.as_mut() else {
            return Ok(());
        };
        if !selecting.dragged {
            let far = |d: i32, metric| d.abs() > unsafe { GetSystemMetrics(metric) };
            let (dx, dy) = (x - selecting.from.0, y - selecting.from.1);
            if !far(dx, SM_CXDRAG) && !far(dy, SM_CYDRAG) {
                return Ok(());
            }
            selecting.dragged = true;
        }
        let (anchor, word) = (selecting.anchor, selecting.word);
        // Off the body, it's the text at its top or bottom edge.
        let s = self.scale;
        let (cx, cy) = self.card_point(x, y);
        let past = drag_past(cy, self.header_h, self.card_h);
        if past != 0.0 && self.scrolls() {
            win::set_timer(self.hwnd, TIMER_DRAG_SCROLL, DRAG_SCROLL_MS);
        }
        let y = cy.clamp(self.header_h, (self.card_h - 1.0).max(self.header_h));
        let (bx, by) = (cx - PAD_X * s, y - self.header_h + self.scroller.at);
        let point = (self.shown.as_ref()).and_then(|shown| shown.body.text_point(bx / s, by / s));
        match point {
            Some(point) => self.select(Some(extend(anchor, word, point))),
            None => Ok(()),
        }
    }

    /// The timer that scrolls the body on, while text is selected past its
    /// edge, went off: it scrolls a little further, the further past the
    /// edge the pointer is, and comes again while it's still past it.
    pub fn drag_scroll(&mut self) -> Result<()> {
        let dragging = self.selecting.as_ref().is_some_and(|s| s.dragged);
        let Some((x, y)) = self.pointer.filter(|_| dragging) else {
            return Ok(());
        };
        let (_, cy) = self.card_point(x, y);
        let past = drag_past(cy, self.header_h, self.card_h);
        let (max, at, s) = (self.max_scroll(), self.scroller.at, self.scale);
        let to = (at + drag_step(past, s)).clamp(0.0, max);
        if past == 0.0 || to == at {
            return Ok(());
        }
        self.scroll_to(to, Push::None, 0)?;
        // What's selected follows the text that's come into view.
        self.drag_text(x, y)?;
        win::set_timer(self.hwnd, TIMER_DRAG_SCROLL, DRAG_SCROLL_MS);
        Ok(())
    }

    /// The left button came up. Returns whether it had gone down on the
    /// text, and if so whether that was a click rather than a selection:
    /// a double click selected a word, and isn't one.
    pub(super) fn release_text(&mut self) -> Option<bool> {
        win::kill_timer(self.hwnd, TIMER_DRAG_SCROLL);
        self.selecting
            .take()
            .map(|s| !s.dragged && s.word.is_none())
    }

    /// Selects the text between two places in the body, or nothing.
    pub(super) fn select(&mut self, selection: Option<(TextPoint, TextPoint)>) -> Result<()> {
        let body = self.shown.as_ref().map(|s| &s.body);
        (self.content).select(&self.anim.compositor, selection, body, self.scale)
    }

    /// What's selected of the body's text, if anything is.
    pub fn selected_text(&self) -> Option<String> {
        let (a, b) = self.content.selection()?;
        let text = self.shown.as_ref()?.body.selected_text(a, b);
        (!text.trim().is_empty()).then_some(text)
    }

    /// Whether a point in window pixels is on text that can be selected.
    pub fn text_at(&self, x: i32, y: i32) -> bool {
        let Some((bx, by)) = self.body_point(x, y) else {
            return false;
        };
        let s = self.scale;
        (self.shown.as_ref()).is_some_and(|shown| shown.body.over_text(bx / s, by / s))
    }
}

/// What's selected dragging from `anchor` to `point`: from a `word` a
/// double click selected, the whole of it stays selected, whichever way.
fn extend(
    anchor: TextPoint,
    word: Option<(TextPoint, TextPoint)>,
    point: TextPoint,
) -> (TextPoint, TextPoint) {
    match word {
        Some((from, to)) if point < from => (to, point),
        Some((from, to)) => (from, point.max(to)),
        None => (anchor, point),
    }
}

/// How far a point `y` card pixels down is past the body, which runs from
/// `top` to `bottom`: negative above it, positive below, nothing in it.
fn drag_past(y: f32, top: f32, bottom: f32) -> f32 {
    if y < top {
        y - top
    } else if y >= bottom {
        y - bottom + 1.0
    } else {
        0.0
    }
}

/// How far to scroll on, in pixels at `s` per DIP, the pointer `past`
/// pixels past the body: further the further past it, up to a limit, and
/// the way it's past.
fn drag_step(past: f32, s: f32) -> f32 {
    if past == 0.0 {
        return 0.0;
    }
    let step = (past.abs() / 4.0).clamp(DRAG_SCROLL_MIN * s, DRAG_SCROLL_MAX * s);
    step.copysign(past)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrolls_on_past_either_edge() {
        let (top, bottom) = (100.0, 400.0);
        assert_eq!(drag_past(250.0, top, bottom), 0.0);
        assert_eq!(drag_past(100.0, top, bottom), 0.0);
        assert!(drag_past(90.0, top, bottom) < 0.0);
        assert!(drag_past(400.0, top, bottom) > 0.0);
        // A little past it, a little; far past it, no more than the most.
        assert_eq!(drag_step(0.0, 1.0), 0.0);
        assert_eq!(drag_step(1.0, 1.0), DRAG_SCROLL_MIN);
        assert_eq!(drag_step(-1.0, 2.0), -DRAG_SCROLL_MIN * 2.0);
        assert_eq!(drag_step(40.0, 1.0), 10.0);
        assert_eq!(drag_step(-1000.0, 1.0), -DRAG_SCROLL_MAX);
    }
}
