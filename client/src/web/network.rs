//! The worker that has the connection, and what goes back and forth between it and the page.

use super::{Command, Event, run};
use crate::{
    voice,
    web::{
        fonts,
        sound::{self, Wanted},
        workers::{self, Letter, Worker},
    },
};
use koeyo_screen::{
    capture::{self, Handed, Target},
    surface::Canvas,
    watch,
};
use serde::{Deserialize, Serialize};
use std::{cell::OnceCell, io, rc::Rc};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use tracing::error;
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::spawn_local;

/// What it's called, which tells it what it is.
pub const NAME: &str = "network";

/// What the page tells it.
#[derive(Serialize, Deserialize)]
pub enum Order {
    Command(Command),
    /// The way to the speakers comes with this.
    Speakers,
    /// The way from the microphone comes with this. It has that many samples per second.
    Microphone {
        rate: u32,
    },
    /// What to draw what someone shares on comes with this.
    Canvas(Canvas),
    /// What the user chose to share comes with this: the pictures, and then the sound, if there's
    /// any.
    Chosen(Target),
}

/// What it tells the page.
#[expect(clippy::large_enum_variant, reason = "they're written down at once")]
#[derive(Serialize, Deserialize)]
pub enum News {
    /// With all characters in it that aren't on every keyboard: see [`fonts::see`]. A file that was
    /// fetched comes with this: written down with the rest, the page would have to read it byte
    /// by byte.
    Event(Event, String),
    /// What it needs of the microphone and the speakers now.
    Sound(Wanted),
}

thread_local! {
    static WORKER: OnceCell<Rc<Worker>> = const { OnceCell::new() };
}

/// Tells it something. (On the page.)
pub fn tell(order: Letter) {
    WORKER.with(|worker| {
        if let Some(worker) = worker.get() {
            worker.send(order);
        }
    });
}

pub struct Network {
    commands: UnboundedSender<Command>,
    events: Option<UnboundedReceiver<Event>>,
}

pub fn start() -> io::Result<Network> {
    let (commands, mut inbox) = mpsc::unbounded_channel();
    let (outbox, events) = mpsc::unbounded_channel();
    let says = outbox.clone();
    let worker = Worker::start(NAME, move |letter| match letter.read() {
        Some(News::Event(mut event, rare)) => {
            fonts::see(&rare);
            if let Event::Fetched(_, Some(content)) = &mut event {
                *content = letter.bytes();
            }
            let _ = says.send(event);
        }
        Some(News::Sound(wanted)) => sound::want(wanted),
        None => {}
    });
    WORKER.with(|kept| drop(kept.set(worker)));
    // (What's wrong with the microphone, the page finds out.)
    sound::start(move |trouble| drop(outbox.send(Event::Trouble(trouble))));
    spawn_local(async move {
        while let Some(command) = inbox.recv().await {
            tell(Letter::new(&Order::Command(command)));
        }
    });
    Ok(Network {
        commands,
        events: Some(events),
    })
}

impl Network {
    pub fn commands(&self) -> UnboundedSender<Command> {
        self.commands.clone()
    }

    /// What happens. There's only one to give.
    pub fn events(&mut self) -> UnboundedReceiver<Event> {
        self.events.take().expect("taken once")
    }
}

/// All texts in what happened that have characters that aren't on every keyboard.
fn rare(event: &Event) -> String {
    /// It hears of texts among all else that's written, and keeps those.
    struct Rare(String);
    impl io::Write for Rare {
        fn write(&mut self, written: &[u8]) -> io::Result<usize> {
            if !written.is_ascii() {
                self.0.push_str(&String::from_utf8_lossy(written));
                self.0.push(' ');
            }
            Ok(written.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut rare = Rare(String::new());
    // (There's no text of koeyo's in files.)
    if !matches!(event, Event::Fetched(..))
        && let Err(e) = serde_json::to_writer(&mut rare, event)
    {
        error!("not all that's written in what happened is known: {e}");
    }
    rare.0
}

/// What the worker itself does.
pub fn work() {
    let (commands, inbox) = mpsc::unbounded_channel();
    let (outbox, mut events) = mpsc::unbounded_channel();
    spawn_local(run(inbox, outbox));
    spawn_local(async move {
        while let Some(mut event) = events.recv().await {
            let rare = rare(&event);
            let content = match &mut event {
                Event::Fetched(_, Some(content)) => Some(std::mem::take(content)),
                _ => None,
            };
            let letter = Letter::new(&News::Event(event, rare));
            workers::answer(match content {
                Some(content) => letter.with_bytes(&content),
                None => letter,
            });
        }
    });
    workers::listen(move |letter| {
        let order = letter.read();
        let mut things = letter.things.into_iter();
        match (order, things.next()) {
            (Some(Order::Command(command)), _) => drop(commands.send(command)),
            (Some(Order::Speakers), Some(way)) => voice::hear_speakers(way.unchecked_into()),
            (Some(Order::Microphone { rate }), Some(way)) => {
                voice::hear_microphone(way.unchecked_into(), rate);
            }
            (Some(Order::Canvas(canvas)), Some(drawn)) => {
                watch::keep(canvas, drawn.unchecked_into());
            }
            (Some(Order::Chosen(target)), pictures @ Some(_)) => {
                let sound = things.next();
                capture::keep(target, Handed { pictures, sound });
            }
            _ => error!("something is missing in a letter"),
        }
    });
}
