//! Who finds out what the parts of codes are: a thread.

use super::{Code, Found, IDLE, Looker};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};

pub struct Looks(Sender<Code>);

impl Looks {
    pub fn start(found: Found) -> Self {
        let (looks, codes) = mpsc::channel();
        std::thread::spawn(move || look(&codes, &found));
        Self(looks)
    }

    pub fn at(&self, code: Code) {
        let _ = self.0.send(code);
    }
}

/// Looks at one code after another.
fn look(codes: &Receiver<Code>, found: &Found) {
    let mut looker = Looker::new();
    loop {
        let code = match codes.recv_timeout(IDLE) {
            Ok(code) => code,
            Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {
                looker.rest();
                match codes.recv() {
                    Ok(code) => code,
                    Err(_) => return,
                }
            }
        };
        let parts = looker.look(&code);
        found(code, parts);
    }
}
