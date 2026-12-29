//! The thread that has the connection.

use super::{Command, Event, run};
use std::{
    io,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};

/// How long leaving the server may keep the app from quitting.
const QUIT_TIMEOUT: Duration = Duration::from_secs(1);

pub struct Network {
    commands: UnboundedSender<Command>,
    events: Option<UnboundedReceiver<Event>>,
    thread: JoinHandle<()>,
}

pub fn start() -> io::Result<Network> {
    let (commands, inbox) = mpsc::unbounded_channel();
    let (outbox, events) = mpsc::unbounded_channel();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let thread = thread::Builder::new()
        .name("network".into())
        .spawn(move || runtime.block_on(run(inbox, outbox)))?;
    Ok(Network {
        commands,
        events: Some(events),
        thread,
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

    /// Leaves the server, if there's a connection, and ends the thread (unless that takes
    /// too long).
    pub fn stop(self) {
        let _ = self.commands.send(Command::Leave);
        let _ = self.commands.send(Command::Quit);
        let deadline = Instant::now() + QUIT_TIMEOUT;
        while !self.thread.is_finished() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
    }
}
