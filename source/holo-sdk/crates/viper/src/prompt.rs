//! Asking the player for a line of text, in the game's own menu UI.
//!
//! ```ignore
//! m.action("rename", Key::F9, |g| {
//!     g.ask_text("Name this spot", "home", |g, text| match text {
//!         Some(name) => g.store().set("spot.name", name),
//!         None => Ok(()), // cancelled
//!     })
//! });
//! ```
//!
//! The prompt is a menu page with a text field: the player types (letters, digits, space, `-`,
//! `.`, `,`; Shift for capitals), Backspace erases, Enter (or selecting "OK") accepts, and Escape
//! (or "Cancel") cancels. The answer comes to the closure on a later call, on VIper's home thread,
//! like a timer. Any mod can ask, with or without a menu of its own; while the prompt is open the
//! keyboard goes to it and the mod's hotkeys don't run.

use alloc::boxed::Box;
use alloc::string::{String, ToString};

use crate::menu::{Event, Menu, Page, Row, MAX_SEARCH};
use crate::{Error, Game, Result};

pub(crate) type DoneFn = Box<dyn FnOnce(&Game<'_>, Option<String>) -> Result<()>>;

/// A prompt asked for, not yet shown.
pub(crate) struct Request {
    pub(crate) title: String,
    pub(crate) initial: String,
    pub(crate) done: DoneFn,
}

const PAGE: u32 = 0xA5;
const OK_ROW: usize = 0;

/// A prompt on screen.
pub(crate) struct Prompt {
    text: String,
    done: Option<DoneFn>,
}

impl Prompt {
    /// The prompt and its page.
    pub(crate) fn open(r: Request) -> (Self, Page) {
        let text: String = r.initial.chars().take(MAX_SEARCH).collect();
        let mut page = Page::new(PAGE, r.title, rows(&text));
        page.search = Some(text.clone());
        (Self { text, done: Some(r.done) }, page)
    }

    /// Applies a menu event; returns the answer when the prompt is over (`Some(None)`: cancelled).
    pub(crate) fn event(&mut self, menu: &mut Menu, event: Event) -> Option<Option<String>> {
        match event {
            Event::Search { text, .. } => {
                self.text = text;
                if let Some(p) = menu.page_mut() {
                    p.set_rows(rows(&self.text));
                }
                None
            }
            Event::Selected { row, .. } => {
                menu.close();
                Some((row == OK_ROW).then(|| self.text.clone()))
            }
            Event::Closed => Some(None),
            Event::Toggled { .. } | Event::Moved { .. } | Event::Side { .. } | Event::Left { .. } => None,
        }
    }

    /// Hands the answer to the mod (once).
    pub(crate) fn finish(&mut self, g: &Game<'_>, answer: Option<String>) {
        if let Some(done) = self.done.take() {
            if let Err(e) = done(g, answer) {
                crate::log!("text prompt: the answer's handler failed: {e}");
            }
        }
    }
}

fn rows(text: &str) -> alloc::vec::Vec<Row> {
    use crate::i18n::FRAMEWORK as T;
    alloc::vec![
        Row::action(T.t("prompt.ok")).detail(text.to_string()).description(T.t("prompt.enter_accepts")),
        Row::action(T.t("prompt.cancel")).description(T.t("prompt.escape_cancels")),
    ]
}

impl Game<'_> {
    /// Opens the mod's menu, as its key does. Does nothing while it is open.
    pub fn open_menu(&self) {
        self.state.borrow_mut().menu_request = true;
    }

    /// Asks the player for a line of text (at most 40 characters), shown as a menu page titled
    /// `title` with `initial` typed in. `done` gets the text (`None` if cancelled) on a later call.
    /// Fails with [`Error::Busy`] while another prompt of this mod is waiting or open.
    pub fn ask_text<F>(&self, title: &str, initial: &str, done: F) -> Result<()>
    where
        F: FnOnce(&Game<'_>, Option<String>) -> Result<()> + 'static,
    {
        let mut s = self.state.borrow_mut();
        if s.prompt_request.is_some() || s.prompt_open {
            return Err(Error::Busy);
        }
        s.prompt_request = Some(Request {
            title: title.to_string(),
            initial: initial.to_string(),
            done: Box::new(done),
        });
        Ok(())
    }
}

impl Game<'_> {
    /// Whether this mod's text prompt is waiting or on screen.
    pub fn text_prompt_open(&self) -> bool {
        let s = self.state.borrow();
        s.prompt_request.is_some() || s.prompt_open
    }

    /// Closes this mod's text prompt as if the player cancelled it (its closure gets `None` on the
    /// next call). Returns whether there was one.
    pub fn cancel_text_prompt(&self) -> bool {
        let mut s = self.state.borrow_mut();
        if let Some(r) = s.prompt_request.take() {
            drop(s);
            if let Err(e) = (r.done)(self, None) {
                crate::log!("text prompt: the answer's handler failed: {e}");
            }
            return true;
        }
        if s.prompt_open {
            s.prompt_cancel = true;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::menu::Input;

    fn req() -> Request {
        Request {
            title: "Name".into(),
            initial: "ho".into(),
            done: Box::new(|_, _| Ok(())),
        }
    }

    #[test]
    fn typing_and_accepting() {
        let (mut p, page) = Prompt::open(req());
        assert_eq!(page.search.as_deref(), Some("ho"));
        let mut m = Menu::new();
        m.open(page);
        let e = m.input(Input::Char('m')).unwrap();
        assert_eq!(p.event(&mut m, e), None);
        let e = m.input(Input::Char('e')).unwrap();
        assert_eq!(p.event(&mut m, e), None);
        assert_eq!(m.page().unwrap().rows[0].detail, "home");
        let e = m.input(Input::Select).unwrap();
        assert_eq!(p.event(&mut m, e), Some(Some("home".into())));
        assert!(!m.is_open());
    }

    #[test]
    fn cancelling() {
        let (mut p, page) = Prompt::open(req());
        let mut m = Menu::new();
        m.open(page);
        m.input(Input::Down);
        let e = m.input(Input::Select).unwrap();
        assert_eq!(p.event(&mut m, e), Some(None));
        let (mut p, page) = Prompt::open(req());
        let mut m = Menu::new();
        m.open(page);
        assert_eq!(p.event(&mut m, Event::Closed), Some(None));
    }
}
