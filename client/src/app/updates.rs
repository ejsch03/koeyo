//! Newer koeyos: how looking for them goes, and the user installs them.

use super::{App, with_app};
use crate::{
    AppWindow, Updates, log,
    update::{self, Ready, State},
};
use slint::ComponentHandle;
use std::{cell::RefCell, rc::Rc};

pub(super) fn wire(window: &AppWindow, app: &Rc<RefCell<App>>) {
    let updates = window.global::<Updates>();
    let looks = update::watch(|state| {
        let _ = slint::invoke_from_event_loop(move || with_app(|app| app.update_is(state)));
    });
    match looks {
        Ok(looks) => updates.on_look(move || looks.now()),
        Err(why) => updates.set_why_not(why.into()),
    }
    let on = app.clone();
    updates.on_install(move || on.borrow().install_update());
}

impl App {
    /// Shows what looking for a newer koeyo is at, or what came of it.
    fn update_is(&mut self, state: State) {
        let window = self.window();
        let updates = window.global::<Updates>();
        updates.set_looking(matches!(state, State::Looking | State::Fetching(_)));
        updates.set_failed(matches!(state, State::Failed(_)));
        let said = match state {
            State::Looking => "Looking for a newer one…".into(),
            State::Fetching(version) => format!("Getting koeyo {version}…"),
            State::Newest => {
                self.update = None;
                updates.set_ready(false);
                let long_clock = self.settings.preferences.long_clock;
                let now = log::clock(&jiff::ZonedDateTime::now(), long_clock);
                format!("This is the newest one. (Looked at {now}.)")
            }
            State::Ready(ready) => {
                self.update_ready(ready);
                "There's a newer one.".into()
            }
            State::Failed(why) => why,
        };
        updates.set_said(said.into());
    }

    /// A newer koeyo was fetched and checked.
    fn update_ready(&mut self, ready: Ready) {
        let window = self.window();
        let updates = window.global::<Updates>();
        let named = update::named(&ready.manifest.version, Some(ready.manifest.build));
        updates.set_ready_version(named.into());
        updates.set_by_hand(ready.by_hand());
        updates.set_ready(true);
        self.update = Some(ready);
    }

    /// It installs, which closes this koeyo; the new one starts. (Or the user is shown where to
    /// get it.)
    fn install_update(&self) {
        let Some(ready) = &self.update else { return };
        match ready.install() {
            Ok(true) => drop(slint::quit_event_loop()),
            Ok(false) => {}
            Err(e) => self
                .window()
                .set_notice(format!("The update can't be installed: {e:#}.").into()),
        }
    }
}
