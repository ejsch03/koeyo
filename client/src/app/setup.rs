//! Giving the music bot the Spotify account that it plays with: an admin logs in on Spotify's own
//! page, in their browser, which then goes to their own computer, where koeyo waits for it. What
//! it brings goes to the server.

use super::{App, with_app};
use crate::{AppWindow, Hub, Setup};
use koeyo_common::{
    proto::{MusicSetup, Role, SPOTIFY_PAGES, SPOTIFY_RETURNS, SetUpMusic, ToServer},
    time::{Duration, Instant},
};
use slint::ComponentHandle;
use std::{
    cell::RefCell,
    io::{ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

/// How long the user has to log in.
const WAIT: Duration = Duration::from_secs(10 * 60);

/// How long a browser has to ask for something once it's connected. (Some connect early.)
const ASKING: Duration = Duration::from_secs(1);

/// The most that a browser sends before it gets an answer.
const MOST_ASKED: usize = 16 << 10;

/// What the bot's setup is at, as the window has it.
const NOTHING: i32 = 0;
const ASKED: i32 = 1;
const IN_BROWSER: i32 = 2;
const TRYING: i32 = 3;
const TRYING_APP: i32 = 4;

/// Waits for the browser, until this is dropped.
pub struct Waiting(Arc<AtomicBool>);

impl Drop for Waiting {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

pub fn wire(window: &AppWindow, app: &Rc<RefCell<App>>) {
    let setup = window.global::<Setup>();
    let on = app.clone();
    setup.on_begin(move || on.borrow_mut().begin_setup());
    let on = app.clone();
    setup.on_stop(move || on.borrow_mut().stop_setup());
    let on = app.clone();
    setup.on_set_app(move |id, secret| {
        let app = on.borrow();
        app.show_step(TRYING_APP);
        app.tell(ToServer::SetUpMusic(SetUpMusic::App {
            id: id.into(),
            secret: secret.into(),
        }));
    });
    let on = app.clone();
    setup.on_forget(move || {
        let app = on.borrow();
        app.show_step(TRYING);
        app.tell(ToServer::SetUpMusic(SetUpMusic::Forget));
    });
    let on = app.clone();
    setup.on_close(move || on.borrow_mut().close_setup());
}

impl App {
    /// Whether the user may set up the bot.
    pub(super) fn may_set_up(&self) -> bool {
        let chat = self.chat.as_ref();
        chat.is_some_and(|chat| chat.me.role >= Role::Admin && chat.music.is_some())
    }

    /// Whether there's a bot that can't play, for it has no account.
    pub(super) fn bot_is_mute(&self) -> bool {
        let music = self.chat.as_ref().and_then(|chat| chat.music);
        music.is_some_and(|music| !music.account)
    }

    /// What the bot has to play music with changed, or the user asked for more than it can.
    pub(super) fn music_setup(&mut self, has: MusicSetup, wanted: bool) {
        let Some(chat) = &mut self.chat else { return };
        chat.music = Some(has);
        self.show_music_setup();
        self.fill_person();
        if wanted && self.may_set_up() {
            self.open_setup();
        }
    }

    pub(super) fn show_music_setup(&self) {
        let Some(chat) = &self.chat else { return };
        let window = self.window();
        let has = chat.music.unwrap_or_default();
        let setup = window.global::<Setup>();
        setup.set_bot(
            chat.people
                .bot()
                .map_or("the bot", |bot| bot.name.as_str())
                .into(),
        );
        setup.set_connected(has.account);
        setup.set_app(has.app);
        window.global::<Hub>().set_bot_connected(has.account);
    }

    /// Shows what it takes for the bot to play.
    pub(super) fn open_setup(&mut self) {
        let window = self.window();
        let setup = window.global::<Setup>();
        if setup.get_shown() {
            return;
        }
        self.close_person();
        self.show_music_setup();
        window.global::<Hub>().set_shown(false);
        setup.set_trouble("".into());
        setup.set_done("".into());
        setup.set_shown(true);
    }

    pub(super) fn close_setup(&mut self) {
        self.waiting = None;
        let window = self.window();
        let setup = window.global::<Setup>();
        if setup.get_shown() {
            setup.set_step(NOTHING);
            setup.set_shown(false);
            window.invoke_focus_text();
        }
    }

    fn show_step(&self, step: i32) {
        let window = self.window();
        let setup = window.global::<Setup>();
        setup.set_trouble("".into());
        setup.set_done("".into());
        setup.set_step(step);
    }

    /// Asks the server for the page where the user logs in.
    fn begin_setup(&mut self) {
        self.waiting = None;
        self.show_step(ASKED);
        self.tell(ToServer::SetUpMusic(SetUpMusic::Begin));
    }

    fn stop_setup(&mut self) {
        self.waiting = None;
        self.show_step(NOTHING);
    }

    fn setup_failed(&mut self, why: &str) {
        self.stop_setup();
        self.window().global::<Setup>().set_trouble(why.into());
    }

    /// The server said where to log in: the browser goes there.
    pub(super) fn spotify_page(&mut self, page: &str) {
        let window = self.window();
        let setup = window.global::<Setup>();
        if !setup.get_shown() || setup.get_step() != ASKED {
            return;
        }
        // (No server has it open anything else.)
        if !page.starts_with(SPOTIFY_PAGES) {
            return self.setup_failed("The server didn't send one of Spotify's pages.");
        }
        let waiting = wait_for(page, |said| {
            let _ = slint::invoke_from_event_loop(move || with_app(|app| app.browser_said(said)));
        });
        match waiting {
            Ok(waiting) => {
                self.waiting = Some(waiting);
                self.show_step(IN_BROWSER);
                window.invoke_open_page(page.into());
            }
            Err(why) => self.setup_failed(&why),
        }
    }

    /// The user logged in, or not.
    fn browser_said(&mut self, said: Result<String, String>) {
        if self.waiting.take().is_none() {
            return;
        }
        match said {
            Ok(code) => {
                self.show_step(TRYING);
                self.tell(ToServer::SetUpMusic(SetUpMusic::Finish { code }));
            }
            Err(why) => self.setup_failed(&why),
        }
    }

    /// What became of it, as the server says.
    pub(super) fn music_set_up(&mut self, done: Result<(), String>) {
        let window = self.window();
        let setup = window.global::<Setup>();
        let step = setup.get_step();
        match done {
            Ok(()) => {
                self.show_step(NOTHING);
                let connected = self
                    .chat
                    .as_ref()
                    .and_then(|chat| chat.music)
                    .is_some_and(|has| has.account);
                setup.set_done(match (step, connected) {
                    (TRYING_APP, _) => "That works: it finds more now.".into(),
                    (_, true) => "That works. Try /play in any channel.".into(),
                    _ => "The server forgot the account.".into(),
                });
            }
            Err(why) => self.setup_failed(&why),
        }
        if !setup.get_shown() {
            let said = setup.get_trouble();
            self.toast(if said.is_empty() {
                "The bot can play music now."
            } else {
                &said
            });
        }
    }
}

/// Waits for the browser to come back from that page, then says which code it brought, or why it
/// didn't.
fn wait_for(
    page: &str,
    say: impl FnOnce(Result<String, String>) + Send + 'static,
) -> Result<Waiting, String> {
    let state = query(page, "state").ok_or("The server didn't send one of Spotify's pages.")?;
    if cfg!(target_arch = "wasm32") {
        let why = "Spotify's page comes back to this computer, where only an installed koeyo can \
                   wait for it: do this once with koeyo for Windows or Linux.";
        return Err(why.into());
    }
    let (host, path) = returns();
    let listener = TcpListener::bind(host).and_then(|listener| {
        listener.set_nonblocking(true)?;
        Ok(listener)
    });
    let listener =
        listener.map_err(|e| format!("koeyo can't wait for your browser at {host}: {e}."))?;
    let stopped = Arc::new(AtomicBool::new(false));
    let stop = stopped.clone();
    thread::spawn(move || {
        let until = Instant::now() + WAIT;
        while !stop.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((browser, _)) => {
                    if let Some(said) = serve(browser, path, &state) {
                        return say(said);
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(100))
                }
                Err(e) => return say(Err(format!("koeyo can't wait for your browser: {e}."))),
            }
            if Instant::now() > until {
                return say(Err("Nobody logged in. Try again.".into()));
            }
        }
    });
    Ok(Waiting(stopped))
}

/// Where Spotify's page goes: what to listen at, and what it asks for there.
fn returns() -> (&'static str, &'static str) {
    let at = SPOTIFY_RETURNS
        .strip_prefix("http://")
        .expect("it's on this computer");
    at.split_at(at.find('/').expect("it has a path"))
}

/// Answers a browser. What it came back with, if it's what's waited for.
fn serve(mut browser: TcpStream, path: &str, state: &str) -> Option<Result<String, String>> {
    browser.set_nonblocking(false).ok()?;
    browser.set_read_timeout(Some(ASKING)).ok()?;
    browser.set_write_timeout(Some(ASKING)).ok()?;
    let mut asked = Vec::new();
    while !asked.windows(4).any(|end| end == b"\r\n\r\n") {
        let mut part = [0; 2048];
        match browser.read(&mut part) {
            Ok(read @ 1..) if asked.len() < MOST_ASKED => asked.extend(&part[..read]),
            _ => return None,
        }
    }
    let asked = String::from_utf8_lossy(&asked);
    let said = came_back(asked.lines().next()?, path, state);
    let (status, title, text) = match &said {
        Some(Ok(_)) => (
            "200 OK",
            "You're logged in",
            "Go back to koeyo: the server tries the account now. You can close this page.",
        ),
        Some(Err(_)) => (
            "200 OK",
            "You didn't log in",
            "Go back to koeyo to try again. You can close this page.",
        ),
        None => (
            "404 Not Found",
            "There's nothing here",
            "koeyo waits for Spotify here.",
        ),
    };
    let page = format!(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\"><title>koeyo</title>\
         <style>body{{font:17px system-ui,sans-serif;background:#15161c;color:#e7e9f0;display:grid;\
         place-content:center;min-height:90vh;text-align:center}}p{{color:#a2a8ba}}</style>\
         <h1>{title}</h1><p>{text}</p></html>"
    );
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n",
        page.len()
    );
    let _ = browser
        .write_all(head.as_bytes())
        .and_then(|()| browser.write_all(page.as_bytes()));
    said
}

/// What the first line of a request brings: only from the page that the user was sent to, as its
/// state shows.
fn came_back(line: &str, path: &str, state: &str) -> Option<Result<String, String>> {
    let asked = line.strip_prefix("GET ")?.split(' ').next()?;
    if asked.split('?').next() != Some(path) || query(asked, "state").as_deref() != Some(state) {
        return None;
    }
    Some(match (query(asked, "code"), query(asked, "error")) {
        (Some(code), None) => Ok(code),
        _ => Err("You didn't let the bot use your account.".into()),
    })
}

/// What a page's address has by that name.
fn query(page: &str, name: &str) -> Option<String> {
    let (_, asked) = page.split_once('?')?;
    let mut each = asked.split('&').filter_map(|part| part.split_once('='));
    let (_, value) = each.find(|(key, _)| *key == name)?;
    let mut bytes = value.bytes();
    let mut plain = Vec::with_capacity(value.len());
    while let Some(byte) = bytes.next() {
        plain.push(match byte {
            b'%' => {
                let digit = |b: Option<u8>| char::from(b?).to_digit(16).map(|d| d as u8);
                digit(bytes.next())? << 4 | digit(bytes.next())?
            }
            byte => byte,
        });
    }
    String::from_utf8(plain)
        .ok()
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn only_the_right_page_comes_back() {
        let back = |line: &str| came_back(line, "/login", "a-b_c");
        assert_eq!(
            back("GET /login?code=x%2Fy&state=a-b_c HTTP/1.1"),
            Some(Ok("x/y".into()))
        );
        assert!(matches!(
            back("GET /login?error=access_denied&state=a-b_c HTTP/1.1"),
            Some(Err(_))
        ));
        for other in [
            "GET /login?code=x&state=else HTTP/1.1",
            "GET /login?code=x HTTP/1.1",
            "GET /logins?code=x&state=a-b_c HTTP/1.1",
            "GET /favicon.ico HTTP/1.1",
            "POST /login?code=x&state=a-b_c HTTP/1.1",
            "",
        ] {
            assert_eq!(back(other), None, "{other}");
        }
    }

    #[test]
    fn addresses_are_read() {
        assert_eq!(
            query("https://x.y/z?a=1&state=q%20r&b=", "state").as_deref(),
            Some("q r")
        );
        for nothing in [
            "https://x.y/z",
            "https://x.y/z?state=",
            "https://x.y/z?state=%2",
            "https://x.y/z?b=1",
        ] {
            assert_eq!(query(nothing, "state"), None, "{nothing}");
        }
        assert_eq!(returns(), ("127.0.0.1:8898", "/login"));
    }

    #[test]
    fn a_browser_gets_an_answer() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let at = listener.local_addr().unwrap();
        let (say, said) = mpsc::channel();
        let serving = thread::spawn(move || {
            for browser in listener.incoming().take(2) {
                say.send(serve(browser.unwrap(), "/login", "s")).unwrap();
            }
        });
        let ask = |line: &str| {
            let mut browser = TcpStream::connect(at).unwrap();
            write!(browser, "{line}\r\nHost: {at}\r\n\r\n").unwrap();
            let mut answer = String::new();
            browser.read_to_string(&mut answer).unwrap();
            answer
        };
        assert!(ask("GET /favicon.ico HTTP/1.1").starts_with("HTTP/1.1 404 "));
        assert_eq!(said.recv().unwrap(), None);
        let answer = ask("GET /login?code=c&state=s HTTP/1.1");
        assert!(
            answer.starts_with("HTTP/1.1 200 OK\r\n") && answer.contains("You're logged in"),
            "{answer}"
        );
        assert_eq!(said.recv().unwrap(), Some(Ok("c".into())));
        serving.join().unwrap();
    }
}
