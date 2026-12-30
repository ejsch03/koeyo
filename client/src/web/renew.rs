//! The page gives way to a newer one (see [`crate::update`]), but never while it's in use.

use super::{App, with_app};
use crate::{
    AppWindow, Ask, Hub, Prefs,
    places::Layout,
    update::{self, Place},
    web::page,
};
use koeyo_common::proto::{ChannelId, ChannelKind};
use slint::ComponentHandle;
use std::{cell::RefCell, collections::HashSet, rc::Rc};

pub(super) fn wire(_window: &AppWindow, app: &Rc<RefCell<App>>) {
    if let Some(place) = update::place() {
        let mut app = app.borrow_mut();
        app.showed = place.channel.map(ChannelId);
        (app.muted, app.deafened) = (place.muted, place.deafened);
        app.set_voice_state();
        // (The server may just be starting again, which is why that page looked for this one: it's
        // tried again, as if the connection had been lost here.)
        app.reconnects = 1;
    }
    update::keep_new(|| {
        let mut place = None;
        with_app(|app| place = app.may_go());
        place
    });
}

impl App {
    /// Where the user is, if they'd lose nothing by the page being loaded anew: neither what they
    /// see, nor what they do, wrote, or haven't seen yet.
    fn may_go(&self) -> Option<Place> {
        let window = self.window();
        let place = Place {
            channel: None,
            muted: self.muted,
            deafened: self.deafened,
        };
        let Some(chat) = &self.chat else {
            let is_empty = window.get_password().is_empty()
                && window.get_sign_up_password().is_empty()
                && window.get_address() == self.settings.address.as_str()
                && window.get_name() == self.settings.name.as_str();
            return (self.entry.is_none() && is_empty).then_some(place);
        };
        // (Else they'd have to log in again.)
        let comes_back = self.path.is_some() && self.settings.token(&chat.address).is_some();
        let is_out = chat.rooms.here().is_none() && chat.joining.is_none();
        let wrote = !window.get_draft().is_empty()
            || !chat.attachments.is_empty()
            || chat.reply.is_some()
            || chat.editing.is_some();
        let is_busy = self.film.is_some()
            || self.asked.is_some()
            || self.waiting.is_some()
            || !self.opening.is_empty()
            || !self.saving.is_empty()
            || window.global::<Ask>().get_shown()
            || window.global::<Prefs>().get_shown()
            || window.global::<Hub>().get_shown();
        // (What called them would pop up again.)
        let was_called = !self.calls.values().all(HashSet::is_empty);
        let may = page::document().hidden() && comes_back && is_out;
        (may && !wrote && !is_busy && !was_called).then(|| Place {
            channel: chat.current.map(|channel| channel.0),
            ..place
        })
    }

    /// The channel that showed on the page before this one, if it's still there.
    pub(super) fn showed_before(&mut self, layout: &Layout) -> Option<ChannelId> {
        let channel = layout.channel(self.showed.take()?)?;
        (channel.kind != ChannelKind::Voice).then_some(channel.id)
    }
}
