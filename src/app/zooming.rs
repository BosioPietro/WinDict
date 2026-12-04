//! Zooming the card and the settings window: Ctrl+plus, Ctrl+minus and
//! Ctrl+0, Ctrl with the mouse wheel, and the setting they change.

use super::*;

impl App {
    /// Ctrl+plus or Ctrl+minus on the card: zooms `by` steps in or out;
    /// Ctrl+0, with `None`, back to the usual size.
    pub(super) fn zoom(&mut self, by: Option<isize>) {
        // The search box keeps its size until it turns into a card.
        let visible = self.visible_popup().is_some();
        if !visible || self.card.search.is_some() {
            return;
        }
        let zoom = match by {
            Some(by) => config::step_zoom(self.config.zoom, by),
            None => 100,
        };
        self.zoom_to(zoom);
    }

    /// Ctrl and the wheel on the card: a step of zoom a notch, however
    /// finely the wheel turns.
    pub(super) fn zoom_by_wheel(&mut self, delta: i32) {
        let steps = self.wheel_steps(delta);
        if steps != 0 {
            self.zoom(Some(steps));
        }
    }

    /// Ctrl and the wheel on the settings window, likewise.
    pub(super) fn zoom_settings_by_wheel(&mut self, delta: i32) {
        let steps = self.wheel_steps(delta);
        if steps != 0 {
            self.zoom_to(config::step_zoom(self.config.zoom, steps));
        }
    }

    /// The whole notches the wheel has turned by with `delta` more.
    fn wheel_steps(&mut self, delta: i32) -> isize {
        wheel_steps(&mut self.zoom_wheel, delta)
    }

    /// Zooms to `zoom` percent, and saves it.
    pub(super) fn zoom_to(&mut self, zoom: u32) {
        if zoom == self.config.zoom {
            return;
        }
        self.save_setting(|c| c.zoom = zoom);
        self.apply_zoom();
    }

    /// Draws every card open, and the settings window, at the zoom of the
    /// setting; the cards that aren't take it when they next open.
    pub(super) fn apply_zoom(&mut self) {
        if let Some(settings) = self.settings.as_mut().filter(|s| s.visible) {
            let _ = settings.set_zoom(self.config.zoom);
        }
        let zoom = self.config.zoom_factor();
        self.each_card(|app| {
            let Some(popup) = app.card.popup.as_mut() else {
                return;
            };
            let _ = popup.set_zoom(zoom);
            if popup.visible {
                app.on_resized();
                app.sync_link_keys();
            }
        });
    }
}

/// The whole notches the wheel has turned by with `delta` more, `turned`
/// being how far it had towards the next.
fn wheel_steps(turned: &mut i32, delta: i32) -> isize {
    // Turning back starts afresh.
    if turned.signum() == -delta.signum() {
        *turned = 0;
    }
    *turned += delta;
    let steps = *turned / 120;
    *turned -= steps * 120;
    steps as isize
}

#[cfg(test)]
mod tests {
    use super::wheel_steps;

    #[test]
    fn fine_turns_add_up_to_a_notch() {
        let mut turned = 0;
        assert_eq!(wheel_steps(&mut turned, 40), 0);
        assert_eq!(wheel_steps(&mut turned, 40), 0);
        assert_eq!(wheel_steps(&mut turned, 50), 1);
        // What's past the notch counts towards the next.
        assert_eq!(turned, 10);
        assert_eq!(wheel_steps(&mut turned, 110), 1);
        assert_eq!(turned, 0);
        // Likewise turning out.
        assert_eq!(wheel_steps(&mut turned, -60), 0);
        assert_eq!(wheel_steps(&mut turned, -60), -1);
        assert_eq!(turned, 0);
    }

    #[test]
    fn turning_back_starts_afresh() {
        let mut turned = 0;
        assert_eq!(wheel_steps(&mut turned, 100), 0);
        // Not 100 - 30 = 70 in: the turn in is forgotten.
        assert_eq!(wheel_steps(&mut turned, -30), 0);
        assert_eq!(turned, -30);
        assert_eq!(wheel_steps(&mut turned, -90), -1);
        assert_eq!(turned, 0);
        assert_eq!(wheel_steps(&mut turned, -100), 0);
        assert_eq!(wheel_steps(&mut turned, 120), 1);
        assert_eq!(turned, 0);
    }

    #[test]
    fn a_fast_turn_takes_several_notches() {
        let mut turned = 0;
        assert_eq!(wheel_steps(&mut turned, 360), 3);
        assert_eq!(turned, 0);
        assert_eq!(wheel_steps(&mut turned, -250), -2);
        assert_eq!(turned, -10);
        assert_eq!(wheel_steps(&mut turned, 3 * 120 + 5), 3);
        assert_eq!(turned, 5);
    }

    #[test]
    fn no_turn_changes_nothing() {
        let mut turned = 0;
        assert_eq!(wheel_steps(&mut turned, 0), 0);
        assert_eq!(turned, 0);
        assert_eq!(wheel_steps(&mut turned, 70), 0);
        assert_eq!(wheel_steps(&mut turned, 0), 0);
        assert_eq!(turned, 70);
        assert_eq!(wheel_steps(&mut turned, 50), 1);
    }
}
