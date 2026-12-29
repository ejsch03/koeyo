//! What koeyo has to say of itself, for whoever looks: in the browser's console.

use std::{
    fmt::{Debug, Write},
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};
use tracing::{
    Event, Level, Metadata, Subscriber,
    field::{Field, Visit},
    span::{Attributes, Id, Record},
};
use web_sys::console;

/// Has everything that's worth knowing written there from now on, and crashes too.
pub fn start() {
    console_error_panic_hook::set_once();
    // (Only the first time does anything.)
    let _ = tracing::subscriber::set_global_default(Console);
}

struct Console;

impl Subscriber for Console {
    fn enabled(&self, about: &Metadata) -> bool {
        // (While koeyo is being worked on, it says more of itself.)
        let most = match cfg!(debug_assertions) && about.target().starts_with("koeyo") {
            true => Level::DEBUG,
            // (That's what's worth knowing of what others wrote, too.)
            false if about.target().starts_with("koeyo") => Level::INFO,
            false => Level::WARN,
        };
        about.is_event() && *about.level() <= most
    }

    fn new_span(&self, _: &Attributes) -> Id {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Id::from_u64(NEXT.fetch_add(1, Relaxed))
    }

    fn record(&self, _: &Id, _: &Record) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event) {
        let mut line = Line(format!("{}: ", event.metadata().target()));
        event.record(&mut line);
        let line = line.0.into();
        match *event.metadata().level() {
            Level::ERROR => console::error_1(&line),
            Level::WARN => console::warn_1(&line),
            _ => console::log_1(&line),
        }
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}

struct Line(String);

impl Visit for Line {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        let _ = match field.name() {
            "message" => write!(self.0, "{value:?} "),
            name => write!(self.0, "{name}={value:?} "),
        };
    }
}
