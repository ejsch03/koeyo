//! The settings that the user opens at the bottom left: what they choose there is done and kept.

use super::{
    App, choice,
    files::{self, Whose},
    look_for_devices,
};
use crate::{
    AppWindow, Prefs, Tab, autostart, backdrop,
    chime::Chime,
    settings::{LOUDEST, Preferences},
};
use koeyo_common::{
    proto::*,
    time::{Duration, Instant},
};
use slint::ComponentHandle;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    thread,
};
use tracing::warn;

/// How long the settings wait for a picture of what's watched, in milliseconds.
const PATIENCE: i64 = 150;

/// While the theme's intensity is pulled, its changes are no further apart than this.
const PULLED: Duration = Duration::from_millis(200);

/// What's behind the settings follows that all the while, unless drawing it takes longer.
const SMOOTH: Duration = Duration::from_millis(60);

pub fn wire(window: &AppWindow, app: &Rc<RefCell<App>>) {
    let prefs = window.global::<Prefs>();
    let on = app.clone();
    prefs.on_open(move || {
        let mut app = on.borrow_mut();
        let tab = app.window().global::<Prefs>().get_tab();
        app.open_settings(tab);
    });
    let on = app.clone();
    prefs.on_draw_backdrop(move || {
        let app = on.borrow();
        let (window, watched) = (app.window(), app.stage.looked());
        drop(app); // for what drawing the window calls
        backdrop::show(&window, watched.as_ref());
    });
    // At once, for the theme to change everywhere at the same time.
    let (weak, last) = (window.as_weak(), Cell::new(None::<(Instant, Duration)>));
    prefs.on_recolored(move || {
        let window = weak.unwrap();
        let prefs = window.global::<Prefs>();
        let began = Instant::now();
        let took = match last.get() {
            Some((at, took)) if took > SMOOTH && began.duration_since(at) < PULLED => {
                prefs.invoke_draw_later();
                took
            }
            _ => {
                prefs.invoke_draw_backdrop();
                began.elapsed()
            }
        };
        last.set(Some((Instant::now(), took)));
    });
    let on = app.clone();
    prefs.on_choose_picture(move || files::choose_picture(on.clone(), Whose::Mine));
    let on = app.clone();
    prefs.on_remove_picture(move || on.borrow().tell(ToServer::SetPicture(None)));
    let on = app.clone();
    prefs.on_change_password(move || on.borrow().change_password());

    let on = app.clone();
    prefs.on_look_for_devices(move || look_for_devices(on.clone()));
    let on = app.clone();
    prefs.on_choose_microphone(move |index| {
        let mut app = on.borrow_mut();
        app.settings.audio.microphone = choice(&app.microphones, index);
        app.set_audio();
    });
    let on = app.clone();
    prefs.on_choose_speakers(move |index| {
        let mut app = on.borrow_mut();
        app.settings.audio.speakers = choice(&app.speakers, index);
        app.set_audio();
    });
    let on = app.clone();
    prefs.on_set_keep_noise(move |keep| {
        let mut app = on.borrow_mut();
        app.settings.audio.keep_noise = keep;
        app.window().global::<Prefs>().set_keep_noise(keep);
        app.set_audio();
    });
    let on = app.clone();
    prefs.on_set_chimes(move |percent| {
        let mut app = on.borrow_mut();
        let percent = u32::try_from(percent).unwrap_or(0).min(LOUDEST);
        app.prefer(|prefs| prefs.chimes = percent);
        // To hear how loud that is.
        app.chime(Chime::Came);
    });

    let on = app.clone();
    prefs.on_set_long_clock(move |long| {
        let mut app = on.borrow_mut();
        app.prefer(|prefs| prefs.long_clock = long);
        app.refresh();
    });
    let on = app.clone();
    prefs.on_set_still(move |still| on.borrow_mut().prefer(|prefs| prefs.still = still));

    let on = app.clone();
    prefs.on_set_popups(move |pop| {
        on.borrow_mut().prefer(|prefs| prefs.popups = pop);
        // (Browsers ask the user first.)
        #[cfg(target_arch = "wasm32")]
        if pop {
            let on = on.clone();
            crate::popup::ask(move |trouble| {
                let app = on.borrow();
                let window = app.window();
                show(&window, &app.settings.preferences);
                let prefs = window.global::<Prefs>();
                prefs.set_call_wrong(trouble.is_some());
                prefs.set_call_note(trouble.unwrap_or_default().into());
            });
        }
    });
    let on = app.clone();
    prefs.on_set_call_chime(move |chime| {
        on.borrow_mut().prefer(|prefs| prefs.call_chime = chime);
    });
    let on = app.clone();
    prefs.on_try_call(move || on.borrow().try_call());

    let on = app.clone();
    prefs.on_set_opens_at_start(move |opens| on.borrow().open_at_start(opens));
    let on = app.clone();
    prefs.on_set_starts_hidden(move |hidden| {
        on.borrow_mut().prefer(|prefs| prefs.starts_hidden = hidden);
    });
    let on = app.clone();
    prefs.on_set_stays(move |stays| on.borrow_mut().prefer(|prefs| prefs.stays = stays));
    let on = app.clone();
    prefs.on_set_minimizes(move |minimizes| {
        on.borrow_mut().prefer(|prefs| prefs.minimizes = minimizes);
    });
}

/// Shows what the user chose.
pub fn show(window: &AppWindow, chosen: &Preferences) {
    let prefs = window.global::<Prefs>();
    prefs.set_chimes(chosen.chimes.min(LOUDEST) as f32);
    prefs.set_long_clock(chosen.long_clock);
    prefs.set_still(chosen.still);
    #[cfg(not(target_arch = "wasm32"))]
    prefs.set_popups(chosen.popups);
    #[cfg(target_arch = "wasm32")]
    prefs.set_popups(chosen.popups && crate::popup::is_allowed());
    prefs.set_call_chime(chosen.call_chime);
    prefs.set_starts_hidden(chosen.starts_hidden);
    prefs.set_stays(chosen.stays);
    prefs.set_minimizes(chosen.minimizes);
}

/// Shows what's as the system has it.
pub fn show_system(window: &AppWindow) {
    let prefs = window.global::<Prefs>();
    prefs.set_can_share(koeyo_screen::SUPPORTED);
    prefs.set_can_control(koeyo_screen::CONTROLLED);
    prefs.set_can_open_at_start(autostart::is_possible());
    prefs.set_opens_at_start(autostart::is_on());
    // (Wayland doesn't tell apps. With X11, that's known once there's a window.)
    prefs.set_can_tell_minimized(cfg!(windows));
}

impl App {
    /// Changes what the user chose, which is kept.
    fn prefer(&mut self, change: impl FnOnce(&mut Preferences)) {
        change(&mut self.settings.preferences);
        self.save();
        show(&self.window(), &self.settings.preferences);
    }

    /// Opens the settings, once what's behind them is drawn.
    pub(super) fn open_settings(&mut self, tab: Tab) {
        let window = self.window();
        let prefs = window.global::<Prefs>();
        prefs.set_tab(tab);
        if prefs.get_shown() || prefs.get_opening() {
            return;
        }
        prefs.set_opening(true);
        match self.stage.ask_look() {
            true => prefs.invoke_draw_in(PATIENCE),
            false => prefs.invoke_draw_soon(),
        }
    }

    fn open_at_start(&self, opens: bool) {
        let window = self.window.clone();
        // (Linux' desktops may ask the user first.)
        thread::spawn(move || {
            let done = autostart::set(opens);
            let is_on = autostart::is_on();
            let told = window.upgrade_in_event_loop(move |window| {
                if let Err(e) = done {
                    warn!("can't change what's opened at the start: {e:#}");
                    window.set_notice(format!("That can't be changed: {e:#}.").into());
                }
                window.global::<Prefs>().set_opens_at_start(is_on);
            });
            if let Err(e) = told {
                warn!("can't say whether koeyo opens at the start: {e}");
            }
        });
    }

    /// The user wants another password, which they typed twice.
    fn change_password(&self) {
        let window = self.window();
        let prefs = window.global::<Prefs>();
        if self.chat.is_none() || prefs.get_password_busy() {
            return;
        }
        let [old, new, again] = [
            prefs.get_old_password(),
            prefs.get_new_password(),
            prefs.get_new_again(),
        ];
        match check_change(&old, &new, &again) {
            Ok(()) => {
                prefs.set_password_note("".into());
                prefs.set_password_busy(true);
                self.tell(ToServer::ChangePassword(NewPassword {
                    old: old.into(),
                    new: new.into(),
                }));
            }
            Err(why) => self.password_note(&why, true),
        }
    }

    /// What the server says to that.
    pub(super) fn password_changed(&self, done: Result<(), Refusal>) {
        let window = self.window();
        let prefs = window.global::<Prefs>();
        prefs.set_password_busy(false);
        match done {
            Ok(()) => {
                prefs.invoke_forget_passwords();
                self.password_note("Your password is changed.", false);
            }
            Err(why) => self.password_note(&why.to_string(), true),
        }
    }

    fn password_note(&self, note: &str, wrong: bool) {
        let window = self.window();
        let prefs = window.global::<Prefs>();
        prefs.set_password_note(note.into());
        prefs.set_password_wrong(wrong);
    }
}

/// Whether what's typed may change the password, or what's wrong with it. (Whether the old one is
/// right, the server knows.)
fn check_change(old: &str, new: &str, again: &str) -> Result<(), String> {
    if old.is_empty() {
        return Err("Type the password you have now, too.".into());
    }
    check_password(new).map_err(|why| why.to_string())?;
    if new != again {
        return Err("The new password isn't the same both times.".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_password_is_typed_twice() {
        let wrong = |old, new, again| check_change(old, new, again).unwrap_err();
        assert!(wrong("", "battery staple", "battery staple").contains("have now"));
        assert!(wrong("correct horse", "short", "short").contains("at least"));
        assert!(wrong("correct horse", "battery staple", "battery stable").contains("both times"));
        assert_eq!(
            check_change("correct horse", "battery staple", "battery staple"),
            Ok(())
        );
    }
}
