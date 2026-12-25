//! The desktop's portal, which asks the user what to share, and keeps the screens on. All
//! desktops have the same one, and it's there for apps in a sandbox, too.
//!
//! Nobody but the desktop knows of other apps' windows on Wayland. So it's the desktop that shows
//! them, and all that koeyo gets is what the user chose: something in PipeWire (see
//! [`super::pipewire`]).

use crate::lock;
use anyhow::{Context as _, Result, bail, ensure};
use std::{
    collections::HashMap,
    os::fd::OwnedFd,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering},
    },
    thread,
};
use zbus::{
    blocking::{Connection, Proxy},
    zvariant::{self, ObjectPath, OwnedObjectPath, OwnedValue, Value},
};

const NAME: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const SCREEN_CAST: &str = "org.freedesktop.portal.ScreenCast";
const REQUEST: &str = "org.freedesktop.portal.Request";
const SESSION: &str = "org.freedesktop.portal.Session";
const INHIBIT: &str = "org.freedesktop.portal.Inhibit";

type Answers = HashMap<String, OwnedValue>;
type Options<'a> = HashMap<&'a str, Value<'a>>;

/// What the user may choose from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Screen,
    Window,
}

/// Something that the user chose to share. The desktop shows that it's shared until this is
/// dropped.
pub struct Session {
    /// It has one of its own: if koeyo ends, so does the session.
    connection: Connection,
    path: OwnedObjectPath,
    /// What it is in PipeWire.
    pub node: u32,
    /// Where it is among the screens, if it's one, and how large, as far as the desktop tells.
    pub position: Option<(i32, i32)>,
    pub size: Option<(i32, i32)>,
    closed: Arc<AtomicBool>,
}

impl Session {
    /// Asks the user what to share, and waits for that. `None` if they'd rather not.
    pub fn ask(kind: Kind) -> Result<Option<Self>> {
        let connection = Connection::session().context("there's no desktop to ask")?;
        let portal = portal(&connection, SCREEN_CAST)?;
        let version: u32 = portal
            .get_property("version")
            .context("this desktop has no way to share screens")?;
        let kinds: u32 = portal.get_property("AvailableSourceTypes")?;
        // What the portal calls them.
        let wanted = match kind {
            Kind::Screen => 1,
            Kind::Window => 2,
        };
        ensure!(kinds & wanted != 0, "this desktop doesn't share those");
        let pointers: u32 = match version {
            0 | 1 => 1,
            _ => portal.get_property("AvailableCursorModes")?,
        };

        let options = HashMap::from([("session_handle_token", Value::from(token()))]);
        let created = request(&connection, &portal, "CreateSession", None, options)?;
        let created = created.context("the desktop shares nothing")?;
        let path = text(&created, "session_handle").context("the desktop gave no session")?;
        let path = OwnedObjectPath::try_from(path)?;

        // From here on, it's to be closed again.
        let mut session = Self {
            closed: closes(&connection, &path)?,
            connection,
            path,
            node: 0,
            position: None,
            size: None,
        };
        let connection = &session.connection;
        let mut options = HashMap::from([
            ("types", Value::from(wanted)),
            ("multiple", Value::from(false)),
        ]);
        // The pointer is drawn into the picture, if the desktop does that.
        const DRAWN: u32 = 2;
        if pointers & DRAWN != 0 {
            options.insert("cursor_mode", Value::from(DRAWN));
        }
        let path = Some(&session.path);
        if request(connection, &portal, "SelectSources", path, options)?.is_none() {
            return Ok(None);
        }
        let Some(started) = request(connection, &portal, "Start", path, Options::new())? else {
            return Ok(None);
        };
        let streams = started
            .get("streams")
            .context("the desktop shares nothing")?;
        let streams: Vec<(u32, Answers)> = streams.try_clone()?.try_into()?;
        let (node, about) = streams.into_iter().next().context("nothing was chosen")?;
        let pair = |name| <(i32, i32)>::try_from(about.get(name)?.try_clone().ok()?).ok();
        (session.position, session.size) = (pair("position"), pair("size"));
        session.node = node;
        Ok(Some(session))
    }

    /// The way to PipeWire, where only this is to be found.
    pub fn open(&self) -> Result<OwnedFd> {
        let portal = portal(&self.connection, SCREEN_CAST)?;
        let fd: zvariant::OwnedFd = portal
            .call("OpenPipeWireRemote", &(&self.path, Options::new()))
            .context("opening what's shared")?;
        Ok(fd.into())
    }

    /// Whether the desktop ended it: the window is gone, or the user had it end.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let (connection, path) = (self.connection.clone(), self.path.clone());
        // (The desktop may take its time.)
        let _ = thread::Builder::new().spawn(move || {
            if let Ok(session) = Proxy::new(&connection, NAME, path, SESSION) {
                let _ = session.call_method("Close", &());
            }
            let _ = connection.close();
        });
    }
}

/// What the user chose, by the numbers that [`crate::capture::Target`] has for it.
static CHOSEN: Mutex<Vec<(isize, Arc<Session>)>> = Mutex::new(Vec::new());

/// Keeps it, until it's [let go](forget).
pub fn keep(session: Session) -> isize {
    static NEXT: AtomicIsize = AtomicIsize::new(1);
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    lock(&CHOSEN).push((number, Arc::new(session)));
    number
}

pub fn find(number: isize) -> Option<Arc<Session>> {
    let chosen = lock(&CHOSEN);
    let (_, session) = chosen.iter().find(|(kept, _)| *kept == number)?;
    Some(session.clone())
}

pub fn forget(number: isize) {
    lock(&CHOSEN).retain(|(kept, _)| *kept != number);
}

/// While there's one, the screens stay on.
pub struct Awake(Connection);

impl Awake {
    pub fn new() -> Result<Self> {
        /// The screens don't go dark, that is.
        const IDLE: u32 = 8;
        let connection = Connection::session()?;
        let options = Options::from([("reason", Value::from("A screen is shared"))]);
        portal(&connection, INHIBIT)?.call_method("Inhibit", &("", IDLE, options))?;
        Ok(Self(connection))
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        // That ends it.
        let _ = self.0.clone().close();
    }
}

fn portal<'a>(connection: &Connection, interface: &'a str) -> Result<Proxy<'a>> {
    Ok(Proxy::new(connection, NAME, PATH, interface)?)
}

fn text(answers: &Answers, name: &str) -> Option<String> {
    String::try_from(answers.get(name)?.try_clone().ok()?).ok()
}

/// A name for something that nothing else has.
fn token() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!("koeyo{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// Asks the portal for something, and waits until the user has answered. `None` if they'd rather
/// not.
fn request(
    connection: &Connection,
    portal: &Proxy<'_>,
    what: &str,
    session: Option<&OwnedObjectPath>,
    mut options: Options<'_>,
) -> Result<Option<Answers>> {
    let token = token();
    let name = connection
        .unique_name()
        .context("the desktop has no name for koeyo")?;
    let name = name.trim_start_matches(':').replace('.', "_");
    // It may be answered before the portal says where, but that's known.
    let path = format!("{PATH}/request/{name}/{token}");
    let answers = Proxy::new(connection, NAME, ObjectPath::try_from(path)?, REQUEST)?;
    let mut answers = answers.receive_signal("Response")?;
    options.insert("handle_token", Value::from(token));
    match (what, session) {
        ("Start", Some(session)) => portal.call_method(what, &(session, "", options)),
        (_, Some(session)) => portal.call_method(what, &(session, options)),
        (_, None) => portal.call_method(what, &(options,)),
    }
    .with_context(|| format!("asking the desktop to share something ({what})"))?;
    let answer = answers.next().context("the desktop didn't answer")?;
    match answer.body().deserialize::<(u32, Answers)>()? {
        (0, answers) => Ok(Some(answers)),
        (1, _) => Ok(None),
        (code, _) => bail!("the desktop couldn't share anything ({what}: {code})"),
    }
}

/// Whether a session was closed, as soon as that's told.
fn closes(connection: &Connection, session: &OwnedObjectPath) -> Result<Arc<AtomicBool>> {
    let closed = Arc::<AtomicBool>::default();
    let session = Proxy::new(connection, NAME, session.clone(), SESSION)?;
    let mut told = session.receive_signal("Closed")?;
    let tell = closed.clone();
    // It ends with the connection.
    thread::Builder::new()
        .name("shared session".into())
        .spawn(move || {
            told.next();
            tell.store(true, Ordering::Relaxed);
        })?;
    Ok(closed)
}
