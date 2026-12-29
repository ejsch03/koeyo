//! What's typed. A phone only shows its keyboard for a real text field, and only says what it did
//! to the text in one, not which keys that took. So there is one, which nobody sees: it has the
//! text and the selection of whatever Slint's text field has them that's typed into, and what
//! changes in either, the other one hears of.
//!
//! Keys that have a name (Enter, the arrows, Backspace) go to Slint all the same, where they're
//! known: it's who knows how the text is laid out. So do shortcuts.

use super::{
    page,
    platform::{self, Page, Told},
};
use i_slint_core::{
    input::{InternalKeyEvent, KeyEvent, KeyEventType},
    item_tree::ItemRc,
    items::{InputType, TextInput},
    window::{InputMethodRequest, WindowAdapter, WindowInner},
};
use slint::{
    LogicalPosition, SharedString,
    platform::{Key, WindowEvent},
};
use std::{
    cell::{Cell, RefCell},
    ops::Range,
    rc::{Rc, Weak},
};
use web_sys::{
    ClipboardEvent, Event, HtmlElement, HtmlInputElement, HtmlTextAreaElement, InputEvent,
    KeyboardEvent,
};

thread_local! {
    /// What's in the clipboard, while the browser tells about it, or asks.
    static CLIPBOARD: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Puts text in the clipboard.
pub fn copy(text: &str) {
    let is_asked = CLIPBOARD.with_borrow_mut(|clipboard| {
        let is_asked = clipboard.is_some();
        if is_asked {
            *clipboard = Some(text.to_owned());
        }
        is_asked
    });
    if !is_asked && page::has(&page::window().navigator(), "clipboard") {
        // (Browsers let pages do that while they're clicked on.)
        let written = page::window().navigator().clipboard().write_text(text);
        wasm_bindgen_futures::spawn_local(async move {
            if let Err(e) = wasm_bindgen_futures::JsFuture::from(written).await {
                tracing::warn!("nothing was copied: {}", page::said(&e));
            }
        });
    }
}

/// What's in the clipboard, as far as the page may know. If the browser first has to ask the
/// user, it's typed in once they've agreed.
pub fn pasted() -> Option<String> {
    let there = CLIPBOARD.with_borrow(Clone::clone);
    if there.is_none() && page::has(&page::window().navigator(), "clipboard") {
        let read = page::window().navigator().clipboard().read_text();
        wasm_bindgen_futures::spawn_local(async move {
            let read = wasm_bindgen_futures::JsFuture::from(read).await;
            if let Some(text) = read.ok().and_then(|text| text.as_string()) {
                super::fonts::see(&text);
                with_clipboard(text, || super::platform::page().typing().paste());
            }
        });
    }
    there
}

/// Does something while that's what is in the clipboard. Returns what's in it after.
fn with_clipboard(text: String, act: impl FnOnce()) -> String {
    CLIPBOARD.with_borrow_mut(|clipboard| *clipboard = Some(text));
    act();
    CLIPBOARD.with_borrow_mut(Option::take).unwrap_or_default()
}

/// The field that nobody sees: one for text, and one for passwords, which the browser keeps, if
/// the user wants it to.
enum Field {
    Text(HtmlTextAreaElement),
    Password(HtmlInputElement),
}

impl Field {
    fn element(&self) -> &HtmlElement {
        match self {
            Field::Text(field) => field,
            Field::Password(field) => field,
        }
    }

    fn text(&self) -> String {
        match self {
            Field::Text(field) => field.value(),
            Field::Password(field) => field.value(),
        }
    }

    fn set_text(&self, text: &str) {
        match self {
            Field::Text(field) => field.set_value(text),
            Field::Password(field) => field.set_value(text),
        }
    }

    /// Where the selection starts and ends, in the browser's units.
    fn selection(&self) -> (u32, u32) {
        let (start, end) = match self {
            Field::Text(field) => (field.selection_start(), field.selection_end()),
            Field::Password(field) => (field.selection_start(), field.selection_end()),
        };
        let start = start.ok().flatten().unwrap_or(0);
        (start, end.ok().flatten().unwrap_or(start))
    }

    fn select(&self, start: u32, end: u32) {
        let _ = match self {
            Field::Text(field) => field.set_selection_range(start, end),
            Field::Password(field) => field.set_selection_range(start, end),
        };
    }
}

pub struct Typing {
    page: Weak<Page>,
    text: Field,
    password: Field,
    /// Whether Slint has a text field that's typed into, and what kind that is.
    is_on: Cell<bool>,
    is_secret: Cell<bool>,
    /// The browser puts characters together that take more than one key.
    composes: Cell<bool>,
    /// Which of the keys that change what others do are held.
    held: RefCell<Vec<SharedString>>,
    /// How tall the page was at most, when it was so wide.
    tallest: Cell<(f64, f64)>,
}

impl Typing {
    pub fn new(page: Weak<Page>) -> Self {
        Self {
            page,
            text: Field::Text(page::part("text")),
            password: Field::Password(page::part("password")),
            is_on: Cell::default(),
            is_secret: Cell::default(),
            composes: Cell::default(),
            held: RefCell::default(),
            tallest: Cell::default(),
        }
    }

    fn page(&self) -> Rc<Page> {
        self.page.upgrade().expect("it's a part of it")
    }

    fn field(&self) -> &Field {
        match self.is_secret.get() {
            true => &self.password,
            false => &self.text,
        }
    }

    /// Slint's text field that's typed into, and where it is.
    fn target(&self) -> Option<ItemRc> {
        let page = self.page();
        let item = WindowInner::from_pub(page.window())
            .focus_item
            .borrow()
            .upgrade()?;
        item.downcast::<TextInput>().is_some().then_some(item)
    }

    /// Slint's text field says what it needs.
    pub fn asked(&self, request: InputMethodRequest) {
        match request {
            InputMethodRequest::Enable(about) => {
                self.is_on.set(true);
                self.is_secret.set(about.input_type == InputType::Password);
                let element = self.field().element();
                let kind = match about.input_type {
                    InputType::Number => "numeric",
                    InputType::Decimal => "decimal",
                    InputType::Search => "search",
                    _ => "text",
                };
                let _ = element.set_attribute("inputmode", kind);
                let enter = match (about.input_type, about.single_line) {
                    (InputType::Search, _) => "search",
                    (_, true) => "go",
                    (_, false) => "enter",
                };
                let _ = element.set_attribute("enterkeyhint", enter);
                self.show();
                let _ = element.focus();
                // (Not at once, as Slint is still about it.)
                page::after(0, || platform::page().typing().reveal());
            }
            InputMethodRequest::Update(_) => self.show(),
            InputMethodRequest::Disable => {
                self.is_on.set(false);
                self.composes.set(false);
                for field in [&self.text, &self.password] {
                    field.set_text("");
                    let _ = field.element().blur();
                }
                // (Keys are still heard, by the page.)
                let _ = self.page().canvas().focus();
            }
            _ => {}
        }
    }

    /// The user is done pressing something there. Phones only show the keyboard now, and hide it
    /// again when the user wants that, without the field knowing: then it's brought back.
    pub fn pressed(&self, at: LogicalPosition) {
        if !self.is_on.get() {
            return;
        }
        let element = self.field().element();
        if self.page().is_touched() && !self.has_keyboard() {
            if !self.is_at(at) {
                return;
            }
            let _ = element.blur();
        }
        let _ = element.focus();
    }

    /// Whether the text field is there.
    fn is_at(&self, at: LogicalPosition) -> bool {
        let is_there = |item: ItemRc| {
            let area = item.geometry();
            let from = item.map_to_window(area.origin);
            let (x, y) = (at.x - from.x, at.y - from.y);
            (0.0..=area.size.width).contains(&x) && (0.0..=area.size.height).contains(&y)
        };
        self.target().is_some_and(is_there)
    }

    /// Whether a phone's keyboard shows, as far as that can be told: it takes much of the page.
    fn has_keyboard(&self) -> bool {
        let seen = page::window()
            .visual_viewport()
            .map(|seen| (seen.width(), seen.height()));
        let Some((width, height)) = seen else {
            return false;
        };
        let (of, tallest) = self.tallest.get();
        // (Turned around, it's another page.)
        let tallest = if of == width {
            tallest.max(height)
        } else {
            height
        };
        self.tallest.set((width, tallest));
        height < 0.8 * tallest
    }

    /// Has the browser's field have what Slint's does.
    fn show(&self) {
        let Some(item) = self.target() else { return };
        let Some(input) = item.downcast::<TextInput>() else {
            return;
        };
        let input = input.as_pin_ref();
        let (text, field) = (input.text(), self.field());
        if field.text() != text.as_str() {
            field.set_text(&text);
        }
        let (start, end) = input.selection_anchor_and_cursor();
        let wanted = (units(&text, start), units(&text, end));
        if field.selection() != wanted {
            field.select(wanted.0, wanted.1);
        }
    }

    /// Has the browser's field be where Slint's is: that's what a phone keeps in sight, and where
    /// it shows what the user may mean.
    pub fn follow(&self) {
        if !self.is_on.get() {
            return;
        }
        let Some(item) = self.target() else { return };
        let zoom = self.page().zoom();
        let area = item.geometry();
        let at = item.map_to_window(area.origin);
        let element = self.field().element();
        for (name, value) in [
            ("left", at.x),
            ("top", at.y),
            ("width", area.size.width.max(1.0)),
            ("height", area.size.height.max(1.0)),
        ] {
            page::style(element, name, &format!("{}px", (value * zoom).round()));
        }
    }

    /// Scrolls until the text field can be seen, like after a phone's keyboard came over it.
    pub fn reveal(&self) {
        // (Of what's typed into it, some is to be seen below as well.)
        const ROOM: f32 = 10.0;
        if !self.is_on.get() {
            return;
        }
        let Some(item) = self.target() else { return };
        // (What has many lines scrolls by itself.)
        let input = item.downcast::<TextInput>();
        if !input.is_some_and(|input| input.as_pin_ref().single_line()) {
            return;
        }
        let page = self.page();
        let window = page.window();
        let height = window.size().to_logical(window.scale_factor()).height;
        let area = item.geometry();
        let from = item.map_to_window(area.origin);
        let hidden = from.y + area.size.height + ROOM - height;
        if hidden > 0.0 {
            // (Whatever is there scrolls, as with the wheel.)
            let x = from.x + area.size.width / 2.0;
            let y = if from.y < height {
                from.y
            } else {
                height / 2.0
            };
            page.dispatch(WindowEvent::PointerScrolled {
                position: LogicalPosition::new(x, y),
                delta_x: 0.0,
                delta_y: -hidden,
            });
        }
    }

    pub fn listen(&self) {
        for field in [&self.text, &self.password] {
            let element = field.element();
            let page = self.page.clone();
            page::hear(element, "input", move |event: InputEvent| {
                if let Some(page) = page.upgrade() {
                    page.typing().changed();
                    page.turn();
                }
                event.stop_propagation();
            });
            let page = self.page.clone();
            page::hear(element, "beforeinput", move |event: InputEvent| {
                // (Some keyboards don't say that it's Enter.)
                let ends = ["insertLineBreak", "insertParagraph"];
                if ends.contains(&event.input_type().as_str())
                    && let Some(page) = page.upgrade()
                {
                    event.prevent_default();
                    page.typing().press(Key::Return.into(), false);
                    page.typing().release(Key::Return.into());
                }
            });
            for (name, composes) in [("compositionstart", true), ("compositionend", false)] {
                let page = self.page.clone();
                page::hear(element, name, move |_: Event| {
                    if let Some(page) = page.upgrade() {
                        page.typing().composes.set(composes);
                        page.typing().changed();
                        page.turn();
                    }
                });
            }
        }
        let page = self.page.clone();
        page::hear(&page::document(), "selectionchange", move |_: Event| {
            if let Some(page) = page.upgrade() {
                page.typing().selected();
                page.turn();
            }
        });
        let page = self.page.clone();
        page::hear(&page::window(), "keydown", move |event: KeyboardEvent| {
            if let Some(page) = page.upgrade() {
                page.typing().key_down(&event);
            }
        });
        let page = self.page.clone();
        page::hear(&page::window(), "keyup", move |event: KeyboardEvent| {
            if super::hold::hears_key(&event, true) {
                return event.prevent_default();
            }
            if let (Some(page), Some(text)) = (page.upgrade(), key(&event)) {
                page.typing().release(text);
            }
        });
        // What's held when the user leaves isn't anymore when they're back.
        let page = self.page.clone();
        page::hear(&page::window(), "blur", move |_: Event| {
            if let Some(page) = page.upgrade() {
                let held = page.typing().held.borrow().clone();
                for text in held {
                    page.typing().release(text);
                }
            }
        });
        for name in ["copy", "cut", "paste"] {
            let page = self.page.clone();
            page::hear(&page::document(), name, move |event: ClipboardEvent| {
                if let Some(page) = page.upgrade() {
                    page.typing().clipboard(name, &event);
                    page.turn();
                }
            });
        }
    }

    /// The text in the browser's field changed: so does Slint's.
    fn changed(&self) {
        let Some(item) = self.target().filter(|_| self.is_on.get()) else {
            return;
        };
        let input = item.downcast::<TextInput>();
        let Some(input) = input.as_ref().map(|input| input.as_pin_ref()) else {
            return;
        };
        let (before, now) = (input.text(), self.field().text());
        if let Some((range, text)) = change(&before, &now) {
            super::fonts::see(&now);
            // (It counts from the cursor.)
            let cursor = input.cursor_position_byte_offset();
            let from = |at: usize| at as i32 - cursor;
            let mut key_event = KeyEvent::default();
            key_event.text = text.into();
            self.page()
                .dispatch(WindowEvent::internal(InternalKeyEvent {
                    key_event,
                    event_type: KeyEventType::CommitComposition,
                    replacement_range: Some(from(range.start)..from(range.end)),
                    ..Default::default()
                }));
        }
        self.selected();
        // What Slint made of it may be something else: there may only be so much of it, say.
        self.show();
    }

    /// The selection in the browser's field changed: so does Slint's.
    fn selected(&self) {
        let Some(item) = self.target().filter(|_| self.is_on.get()) else {
            return;
        };
        let input = item.downcast::<TextInput>();
        let Some(input) = input.as_ref().map(|input| input.as_pin_ref()) else {
            return;
        };
        let (text, field) = (input.text(), self.field());
        // (While the text differs, there's more to come.)
        if field.text() != text.as_str() {
            return;
        }
        let (start, end) = field.selection();
        let wanted = (bytes(&text, start), bytes(&text, end));
        if input.selection_anchor_and_cursor() != wanted {
            let page: Rc<dyn WindowAdapter> = self.page();
            input.set_selection_offsets(&page, &item, wanted.0 as i32, wanted.1 as i32);
        }
    }

    fn press(&self, text: SharedString, repeats: bool) -> bool {
        self.page().dispatch(match repeats {
            true => WindowEvent::KeyPressRepeated { text },
            false => WindowEvent::KeyPressed { text },
        })
    }

    fn release(&self, text: SharedString) {
        self.held.borrow_mut().retain(|held| *held != text);
        self.page().dispatch(WindowEvent::KeyReleased { text });
    }

    /// Has Slint know of the keys that change what others do as the browser has them. It may not
    /// have heard of one that was held before the page was used, or let go of elsewhere.
    fn agree(&self, event: &KeyboardEvent) {
        let is_apple = page::is_apple();
        for (is_held, left, right) in [
            (event.shift_key(), Key::Shift, Some(Key::ShiftR)),
            (event.alt_key(), Key::Alt, None),
            // (See `key`.)
            (
                if is_apple {
                    event.meta_key()
                } else {
                    event.ctrl_key()
                },
                Key::Control,
                Some(Key::ControlR),
            ),
            (
                if is_apple {
                    event.ctrl_key()
                } else {
                    event.meta_key()
                },
                Key::Meta,
                None,
            ),
        ] {
            let either = [Some(left), right].map(|key| key.map(SharedString::from));
            let held = self.held.borrow().clone();
            let known = held
                .into_iter()
                .filter(|held| either.contains(&Some(held.clone())));
            let known: Vec<_> = known.collect();
            if is_held && known.is_empty() {
                let [Some(left), _] = either else { continue };
                self.held.borrow_mut().push(left.clone());
                self.press(left, false);
            } else if !is_held {
                for key in known {
                    self.release(key);
                }
            }
        }
    }

    fn key_down(&self, event: &KeyboardEvent) {
        if super::hold::hears_key(event, false) {
            return event.prevent_default();
        }
        // (What puts characters together keeps its keys. 229 is all that some say then.)
        if event.is_composing() || self.composes.get() || event.key_code() == 229 {
            return;
        }
        let Some(text) = key(event) else { return };
        let is_apple = page::is_apple();
        let control = match is_apple {
            true => event.meta_key(),
            false => event.ctrl_key(),
        };
        // (AltGr is both Ctrl and Alt on Windows, and it types.)
        let types = event.get_modifier_state("AltGraph");
        let is_shortcut = !types && (control || event.alt_key() && !is_apple || event.ctrl_key());
        let name = event.key();
        let is_character = name.chars().count() == 1;
        let is_modifier = ["Shift", "Control", "Alt", "AltGraph", "Meta"].contains(&name.as_str());
        if control && !event.alt_key() {
            let told = match name.as_str() {
                "+" | "=" => Some(Told::Zoom(1)),
                "-" | "_" => Some(Told::Zoom(-1)),
                "0" => Some(Told::AsItComes),
                _ => None,
            };
            if let Some(told) = told {
                event.prevent_default();
                return self.page().tell(told);
            }
            // (Those come as what they do: see `clipboard`.)
            if !event.shift_key() && ["c", "x", "v"].contains(&name.to_lowercase().as_str()) {
                return;
            }
        }
        if !is_modifier && !types {
            self.agree(event);
        }
        if is_character && !is_shortcut && self.is_on.get() {
            // It's typed into the browser's field, which says so.
            let _ = self.field().element().focus();
            return;
        }
        if is_modifier {
            let mut held = self.held.borrow_mut();
            if held.contains(&text) {
                return;
            }
            held.push(text.clone());
        }
        let is_taken = self.press(text, event.repeat());
        // The browser has a use of its own for most of these, but koeyo's goes first.
        let moves = [
            "Tab",
            "Backspace",
            "Delete",
            "Enter",
            "ArrowUp",
            "ArrowDown",
            "ArrowLeft",
            "ArrowRight",
            "Home",
            "End",
            "PageUp",
            "PageDown",
            " ",
        ];
        if !is_modifier && (is_taken || moves.contains(&name.as_str()) && !is_shortcut) {
            event.prevent_default();
        }
    }

    /// Puts what's in the clipboard into Slint's text field.
    fn paste(&self) {
        let page: Rc<dyn WindowAdapter> = self.page();
        if let Some(item) = self.target()
            && let Some(input) = item.downcast::<TextInput>()
        {
            input.as_pin_ref().paste(&page, &item);
        } else {
            // It goes into the message, wherever the keyboard is: `app.slint` hears this.
            let control: SharedString = Key::Control.into();
            self.press(control.clone(), false);
            self.press("v".into(), false);
            self.release("v".into());
            self.release(control);
        }
    }

    /// The user copies, cuts or pastes.
    fn clipboard(&self, what: &str, event: &ClipboardEvent) {
        let Some(data) = event.clipboard_data() else {
            return;
        };
        if what == "paste" {
            event.prevent_default();
            // Some programs copy text with a picture of it too.
            let text = data.get_data("text/plain").unwrap_or_default();
            if text.is_empty() && crate::app::take_pasted(&data) {
                return;
            }
            if !text.is_empty() {
                super::fonts::see(&text);
                with_clipboard(text, || self.paste());
            }
            return;
        }
        let page: Rc<dyn WindowAdapter> = self.page();
        let Some(item) = self.target() else { return };
        let input = item.downcast::<TextInput>();
        let Some(input) = input.as_ref().map(|input| input.as_pin_ref()) else {
            return;
        };
        event.prevent_default();
        let copied = with_clipboard(String::new(), || match what {
            "cut" => input.cut(&page, &item),
            _ => input.copy(&page),
        });
        if !copied.is_empty() {
            let _ = data.set_data("text/plain", &copied);
        }
    }
}

/// What Slint calls a key, if it's one that it knows.
fn key(event: &KeyboardEvent) -> Option<SharedString> {
    let name = event.key();
    let is_apple = page::is_apple();
    let key = match name.as_str() {
        "Tab" if event.shift_key() => Key::Backtab,
        "Tab" => Key::Tab,
        // (Shortcuts are with another key there. Slint takes that for Ctrl.)
        "Meta" if is_apple => Key::Control,
        "Control" if is_apple => Key::Meta,
        "Meta" => Key::Meta,
        "Control" => match event.location() {
            KeyboardEvent::DOM_KEY_LOCATION_RIGHT => Key::ControlR,
            _ => Key::Control,
        },
        "Shift" => match event.location() {
            KeyboardEvent::DOM_KEY_LOCATION_RIGHT => Key::ShiftR,
            _ => Key::Shift,
        },
        "Alt" => Key::Alt,
        "AltGraph" => Key::AltGr,
        "CapsLock" => Key::CapsLock,
        "Enter" => Key::Return,
        "Backspace" => Key::Backspace,
        "Delete" => Key::Delete,
        "Escape" => Key::Escape,
        "ArrowLeft" => Key::LeftArrow,
        "ArrowRight" => Key::RightArrow,
        "ArrowUp" => Key::UpArrow,
        "ArrowDown" => Key::DownArrow,
        "Home" => Key::Home,
        "End" => Key::End,
        "PageUp" => Key::PageUp,
        "PageDown" => Key::PageDown,
        "Insert" => Key::Insert,
        "ContextMenu" => Key::Menu,
        character => {
            let mut all = character.chars();
            return match (all.next(), all.next()) {
                (Some(only), None) => Some(only.into()),
                _ => None,
            };
        }
    };
    Some(key.into())
}

/// How many of the browser's units (UTF-16) there are in so many bytes of a text.
fn units(text: &str, bytes: usize) -> u32 {
    let before = text.get(..bytes).unwrap_or(text);
    before.encode_utf16().count() as u32
}

/// The other way around.
fn bytes(text: &str, units: u32) -> usize {
    let mut left = units as usize;
    for (at, character) in text.char_indices() {
        if left == 0 {
            return at;
        }
        left = left.saturating_sub(character.len_utf16());
    }
    text.len()
}

/// What of a text became something else, and what that is, if anything did.
fn change<'a>(before: &str, now: &'a str) -> Option<(Range<usize>, &'a str)> {
    if before == now {
        return None;
    }
    let same = |a: &mut dyn Iterator<Item = char>, b: &mut dyn Iterator<Item = char>| -> usize {
        a.zip(b)
            .take_while(|(a, b)| a == b)
            .map(|(a, _)| a.len_utf8())
            .sum()
    };
    let start = same(&mut before.chars(), &mut now.chars());
    let end = same(
        &mut before[start..].chars().rev(),
        &mut now[start..].chars().rev(),
    );
    Some((start..before.len() - end, &now[start..now.len() - end]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_changed_is_replaced() {
        assert_eq!(change("same", "same"), None);
        assert_eq!(change("", "h"), Some((0..0, "h")));
        assert_eq!(change("helo", "hello"), Some((3..3, "l")));
        assert_eq!(change("teh cat", "the cat"), Some((1..3, "he")));
        assert_eq!(change("gone", ""), Some((0..4, "")));
        assert_eq!(change("aaa", "aa"), Some((2..3, "")));
        assert_eq!(change("né", "nè"), Some((1..3, "è")));
        assert_eq!(change("🐱", "🐱🐱"), Some((4..4, "🐱")));
    }

    #[test]
    fn browsers_count_otherwise() {
        let text = "aé🐱z";
        for (at_byte, at_unit) in [(0, 0), (1, 1), (3, 2), (7, 4), (8, 5)] {
            assert_eq!(units(text, at_byte), at_unit);
            assert_eq!(bytes(text, at_unit), at_byte);
        }
        assert_eq!(bytes(text, 99), 8);
    }
}
