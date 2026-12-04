//! The card's search box: opening it and its suggestions.

use super::*;
use crate::config::Shortcut;
use crate::ocr;
use crate::render::{Picker, Side, LANGUAGES_TOP, QUERY_SIZE};

/// The languages shown under the search box's field, and the list open
/// under one of them, kept to draw them again from.
pub(super) struct TypedLanguages {
    from: String,
    to: String,
    picker: Option<(Side, OwnedPicker)>,
}

/// A [`Picker`] of its own.
struct OwnedPicker {
    query: String,
    caret: u32,
    matches: Vec<&'static str>,
    highlight: Option<usize>,
    rows: usize,
}

impl TypedLanguages {
    fn new(from: &str, to: &str, picker: Option<(Side, &Picker)>) -> TypedLanguages {
        let picker = picker.map(|(side, p)| {
            let owned = OwnedPicker {
                query: p.query.to_owned(),
                caret: p.caret,
                matches: p.matches.to_vec(),
                highlight: p.highlight,
                rows: p.rows,
            };
            (side, owned)
        });
        let (from, to) = (from.to_owned(), to.to_owned());
        TypedLanguages { from, to, picker }
    }

    /// The codes of the languages translated from and into.
    pub(super) fn languages(&self) -> (&str, &str) {
        (&self.from, &self.to)
    }

    fn picker(&self) -> Option<(Side, Picker<'_>)> {
        self.picker.as_ref().map(|(side, p)| {
            let picker = Picker {
                query: &p.query,
                caret: p.caret,
                matches: &p.matches,
                highlight: p.highlight,
                rows: p.rows,
            };
            (*side, picker)
        })
    }
}

impl Popup {
    /// Shows the search box under `title`, for what the `purpose` shortcut
    /// does. An open card turns into it in place; otherwise a new one
    /// appears next to `anchor`.
    pub fn show_search(
        &mut self,
        anchor: RECT,
        theme: Theme,
        title: &str,
        purpose: Shortcut,
    ) -> Result<()> {
        if self.visible {
            return self.enter_search(title, purpose, true, false);
        }
        // Its top stays put, so the field doesn't move as suggestions come and go.
        self.prepare(anchor, theme, true)?;
        self.enter_search(title, purpose, false, false)?;
        self.appear()
    }

    /// Turns the card back into the search box what it shows was typed in,
    /// under `title`. With what was `typed` still in it, the heading sinks
    /// back into the field as what's typed, and the languages under it
    /// glide back under the field; otherwise what it showed fades out.
    pub fn return_to_search(&mut self, title: &str, purpose: Shortcut, typed: bool) -> Result<()> {
        self.enter_search(title, purpose, true, typed)
    }

    /// Shows `text` in the search box, the caret `at` UTF-16 units in, and
    /// what's `selected`, from where to where, likewise.
    pub fn set_query(&mut self, text: &str, at: u32, selected: Option<(u32, u32)>) -> Result<()> {
        // Typing, or moving the caret, is back in the field, off the scan
        // button and the languages' boxes.
        if self.scan.focused() || self.content.focused().is_some() {
            self.focus_link(None, 0)?;
        }
        self.search
            .set_query(&self.renderer, &self.anim, &self.theme, text, at, selected)
    }

    /// Where the caret goes in the search field when it's clicked at a
    /// point in window pixels, in UTF-16 units into `text`, what it holds.
    pub fn query_position(&self, text: &str, x: i32) -> Result<u32> {
        let (x, _) = self.card_point(x, 0);
        self.search.position(&self.renderer, text, x)
    }

    /// Changes the search box's heading.
    pub fn set_search_title(&mut self, title: &str) -> Result<()> {
        self.reader.show(title, Some(title.to_owned()));
        self.search
            .set_title(&self.renderer, &self.anim, &self.theme, title)
    }

    /// Shakes the search field: what's typed can't be looked up.
    pub fn shake_search(&self) -> Result<()> {
        self.search.shake(&self.anim)
    }

    /// Whether a point in window pixels is on the search field.
    pub fn search_at(&self, x: i32, y: i32) -> bool {
        let (x, y) = self.card_point(x, y);
        self.search.field_at(x, y)
    }

    /// Shows `items` (each a word, what it's a form of, how many of its
    /// first characters to bold as typed, and the code of its language when
    /// there are several) under the search field, or else `note`, resizing
    /// the card to fit.
    pub fn set_suggestions(
        &mut self,
        items: &[(&str, Option<&str>, usize, Option<&str>)],
        note: Option<&str>,
    ) -> Result<()> {
        let (renderer, anim, theme) = (&self.renderer, &self.anim, &self.theme);
        let h = self
            .search
            .set_suggestions(renderer, anim, theme, items, note)?;
        self.header_h = h;
        if (h - self.card_h).abs() > 0.5 {
            self.resize(h, true)?;
        }
        Ok(())
    }

    /// Shows the languages what's typed is to be translated between, in
    /// boxes under the field like the translation card's, with `picker`
    /// open under the box of the side it's paired with. The card grows or
    /// shrinks to fit them.
    pub fn set_search_languages(
        &mut self,
        from: &str,
        to: &str,
        picker: Option<(Side, &Picker)>,
    ) -> Result<()> {
        self.search_languages = Some(TypedLanguages::new(from, to, picker));
        let s = self.scale;
        let content_w = CARD_W - 2.0 * PAD_X;
        let layout = self
            .renderer
            .layout_languages(from, to, picker, content_w)?;
        let surface = self.renderer.draw(&layout, s, &self.theme)?;
        let first = self.search.room() == 0.0;
        let glide = std::mem::take(&mut self.body_glides);
        let size = v2(content_w * s, layout.height * s);
        self.content
            .show(&self.anim, &surface, size, layout.caret, false, s)?;
        let list = layout.list.as_deref();
        self.content
            .show_list(&self.anim, &self.renderer, &self.theme, list, s)?;
        self.content.set_links(layout.links);
        self.focus_link(None, 0)?;
        // They're the body, under the box's field, and never scroll.
        let top = self.search.below_field();
        (self.header_h, self.body_h) = (top, size.Y);
        self.scroller.stop_at(0.0);
        self.content.keep_place(0.0, s)?;
        if glide {
            // From where they were on the translation, a little lower.
            self.content.shift_host(LANGUAGES_TOP * s)?;
        }
        self.content.move_host(&self.anim, top, glide)?;
        if first && !glide {
            // They come in after the field.
            let anim = &self.anim;
            let visual = self.content.visual()?;
            visual.SetOpacity(0.0)?;
            anim.scalar(&visual, "Opacity", 1.0, 220, MAKE_WAY_MS, &anim.decelerate)?;
        }
        let h = self.search.make_room(&self.anim, size.Y.ceil())?;
        self.resize(h, true)?;
        self.update_scroll_chrome(false)?;
        self.sync_swap()
    }

    /// Draws the search box again as it is, at once, with what's typed in
    /// it, its suggestions and the languages under it: the colors changed,
    /// the GPU was lost, or the card is drawn at another scale.
    pub(super) fn redraw_search(&mut self) -> Result<()> {
        let s = self.scale;
        let (renderer, anim, theme) = (&self.renderer, &self.anim, &self.theme);
        let h = self.search.redraw(renderer, anim, theme, s)?;
        let top = ((PAD_TOP + (self.search.title_line() - BACK_SIZE) / 2.0) * s).round();
        self.scan.place(top, s)?;
        match self.search_languages.take() {
            Some(languages) => {
                let picker = languages.picker();
                let open = picker.as_ref().map(|(side, p)| (*side, p));
                self.set_search_languages(&languages.from, &languages.to, open)?;
                // Where they rest now, rather than gliding there.
                self.search.settle_footer()?;
                self.resize(self.card_h, false)?;
            }
            None => {
                (self.header_h, self.body_h) = (h, 0.0);
                self.resize(h, false)?;
            }
        }
        self.update_scroll_chrome(false)?;
        self.sync_tooltip();
        self.sync_swap()
    }

    /// Picks the next suggestion down, or up.
    pub fn step_suggestion(&mut self, down: bool) -> Result<()> {
        if self.search.count() == 0 {
            return Ok(());
        }
        self.focus_link(None, 0)?;
        self.search.step(&self.anim, down)?;
        self.announce_search_stop();
        Ok(())
    }

    /// Tab, or Shift+Tab with `forward` false: from the field through the
    /// suggestions, or the languages' boxes under it, to the scan button,
    /// if it's there, and back to the field.
    pub fn tab_search(&mut self, forward: bool) -> Result<()> {
        let links = self.content.stops();
        let stops = search_stops(self.search.count(), &links, self.scan.shown());
        let at = if self.scan.focused() {
            SearchStop::Scan
        } else if let Some(start) = self.content.focused() {
            SearchStop::Link(start)
        } else {
            self.search
                .selected()
                .map_or(SearchStop::Field, SearchStop::Row)
        };
        let next = step_ring(&stops, at, forward);
        match next {
            SearchStop::Row(row) => {
                self.focus_link(None, 0)?;
                self.search.pick(&self.anim, Some(row))?;
            }
            SearchStop::Link(start) => {
                self.search.pick(&self.anim, None)?;
                self.focus_link(Some(start), 0)?;
            }
            SearchStop::Scan => {
                self.search.pick(&self.anim, None)?;
                self.focus_button(CardButton::Scan, 0)?;
            }
            SearchStop::Field => {
                self.search.pick(&self.anim, None)?;
                self.focus_link(None, 0)?;
            }
        }
        self.announce_search_stop();
        Ok(())
    }

    /// Tells a screen reader where the arrows or Tab went in the search
    /// box: the suggestion, the button or the box, or back to the field.
    fn announce_search_stop(&self) {
        if self.focused_link().is_some() {
            return self.announce_focus();
        }
        let spoken = match self.search.selected() {
            Some(row) => self.search.suggestion(row).map(str::to_owned),
            None => Some(self.search.spoken_field()),
        };
        if let Some(text) = spoken {
            self.reader.announce(&text);
        }
    }

    /// Picks suggestion `row`, or none, as the one to look up.
    pub fn pick_suggestion(&mut self, row: Option<usize>) -> Result<()> {
        self.search.pick(&self.anim, row)
    }

    /// The picked suggestion, if any.
    pub fn suggestion(&self) -> Option<usize> {
        self.search.selected()
    }

    /// The suggestion under a point in window pixels.
    pub fn suggestion_at(&self, x: i32, y: i32) -> Option<usize> {
        let (x, y) = self.card_point(x, y);
        self.search.row_at(x, y)
    }

    /// Turns the card into the search box. `in_place` fades out what it
    /// showed first and resizes it smoothly; otherwise it's about to appear.
    /// `returning` to it from what was typed in it, the heading sinks back
    /// into the field, and the body stays for the languages to glide from.
    pub(super) fn enter_search(
        &mut self,
        title: &str,
        purpose: Shortcut,
        in_place: bool,
        returning: bool,
    ) -> Result<()> {
        self.set_buttons(&[
            (CardButton::Back, false),
            (CardButton::Translate, false),
            (CardButton::Wikipedia, false),
            (CardButton::Speak, false),
        ])?;
        self.pin.set_shown(&self.anim, false, self.scale)?;
        self.focus_link(None, 0)?;
        self.select(None)?;
        self.header_indent = 0.0;
        let anim = &self.anim;
        let [word, old_word] = self.header.visuals()?;
        let mut shown: Vec<Visual> = vec![old_word, self.loader.visual().cast()?];
        // Returning, the heading and the body move rather than fade.
        if !returning {
            shown.extend([word, self.content.visual()?]);
        }
        for v in &shown {
            if in_place {
                anim.scalar(v, "Opacity", 0.0, MAKE_WAY_MS, 0, &anim.accelerate)?;
            } else {
                Animator::stop(v, &["Opacity"]);
                v.SetOpacity(0.0)?;
            }
        }
        self.loader.forget();
        self.content.set_links(Vec::new());
        self.selecting = None;
        self.shown = None;
        self.search_languages = None;
        // The box is the card now: a screen reader hears what it's for.
        self.reader.show(title, Some(title.to_owned()));
        let delay = if in_place { MAKE_WAY_MS } else { 0 };
        let (renderer, theme, s) = (&self.renderer, &self.theme, self.scale);
        let h = self
            .search
            .open(renderer, anim, theme, s, title, purpose, delay)?;
        if returning {
            let to = self.search.query_at()?;
            self.header.sink(anim, to, QUERY_SIZE / WORD_SIZE)?;
            // What's typed takes over from the heading once it's there.
            let fade = parts::SINK_FADE_MS;
            self.search.await_heading(anim, RESIZE_MS - fade, fade)?;
            self.body_glides = true;
        }
        // The scan button sits level with the heading, where the pin button
        // was; a pinned card stays put, so it can't be read from behind, and
        // without a language to read in, Windows can't read it at all.
        let top = ((PAD_TOP + (self.search.title_line() - BACK_SIZE) / 2.0) * s).round();
        self.scan.place(top, s)?;
        let scannable = !self.pinned && ocr::available();
        self.scan.set_shown(&self.anim, scannable, s)?;
        // Nothing below the box: no body to scroll or click.
        (self.header_h, self.body_h) = (h, 0.0);
        self.scroller.stop_at(0.0);
        self.resize(h, in_place)?;
        self.update_scroll_chrome(false)?;
        self.sync_tooltip();
        self.sync_swap()
    }
}

/// Somewhere Tab stops in the search box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SearchStop {
    /// The suggestion in this row.
    Row(usize),
    /// The language's box, or the swap button, whose link starts at this
    /// index in the body's links.
    Link(usize),
    Scan,
    Field,
}

/// Where Tab stops in the search box, in order: its `rows` of suggestions,
/// the boxes under the field (`links`, as they start in the body's links),
/// the scan button, if it's `scan`nable, and the field last, which Tab
/// starts from.
fn search_stops(rows: usize, links: &[usize], scan: bool) -> Vec<SearchStop> {
    let mut stops: Vec<SearchStop> = (0..rows).map(SearchStop::Row).collect();
    stops.extend(links.iter().copied().map(SearchStop::Link));
    if scan {
        stops.push(SearchStop::Scan);
    }
    stops.push(SearchStop::Field);
    stops
}

/// The stop after `at` among `stops`, or before it, going round. From
/// somewhere that's gone, it's as if from the field.
fn step_ring(stops: &[SearchStop], at: SearchStop, forward: bool) -> SearchStop {
    let n = stops.len();
    let i = stops.iter().position(|&s| s == at).unwrap_or(n - 1);
    let next = if forward {
        (i + 1) % n
    } else {
        (i + n - 1) % n
    };
    stops[next]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabs_through_suggestions_and_back_to_the_field() {
        use SearchStop::*;
        let stops = search_stops(2, &[], true);
        assert_eq!(stops, [Row(0), Row(1), Scan, Field]);
        assert_eq!(step_ring(&stops, Field, true), Row(0));
        assert_eq!(step_ring(&stops, Row(1), true), Scan);
        assert_eq!(step_ring(&stops, Scan, true), Field);
        assert_eq!(step_ring(&stops, Field, false), Scan);
        // A row that's gone is as if Tab started from the field.
        assert_eq!(step_ring(&stops, Row(4), true), Row(0));
    }

    #[test]
    fn tabs_through_the_languages_to_translate_between() {
        use SearchStop::*;
        // From, Swap and To, as the links start.
        let stops = search_stops(0, &[0, 2, 3], false);
        assert_eq!(stops, [Link(0), Link(2), Link(3), Field]);
        assert_eq!(step_ring(&stops, Field, true), Link(0));
        assert_eq!(step_ring(&stops, Link(0), true), Link(2));
        assert_eq!(step_ring(&stops, Link(3), true), Field);
        assert_eq!(step_ring(&stops, Link(0), false), Field);
    }
}
