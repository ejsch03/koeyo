//! What Windows has to be told while something is shared or watched, and Linux doesn't, or can't
//! be.

pub mod clocks {
    use crate::gpu::Gpu;
    pub use crate::kinds::work::Work;
    use std::time::Duration;

    /// The drivers of AMD's and Intel's GPUs choose their speed by what those encode and decode,
    /// too: nobody has to ask for more.
    pub struct Clocks;

    impl Clocks {
        pub const fn new(_gpu: &Gpu) -> Self {
            Self
        }

        pub const fn follow(&mut self, _work: Work, _time: Duration) {}
    }
}

pub mod timer {
    use crate::linux::portal;
    use std::{sync::mpsc, thread};

    /// Waiting always takes as long as it's meant to.
    pub struct FineTimer;

    impl FineTimer {
        pub const fn start() -> Self {
            Self
        }
    }

    /// While there's one, the screens stay on, though nobody may touch anything: whoever watches
    /// doesn't, and neither may the one whose screen is watched.
    pub struct Awake {
        _over: mpsc::Sender<()>,
    }

    impl Awake {
        pub fn start() -> Self {
            let (over, waits) = mpsc::channel();
            // (Nobody waits for the desktop to answer.)
            let _ = thread::Builder::new().name("awake".into()).spawn(move || {
                let _awake = portal::Awake::new()
                    .inspect_err(|e| tracing::debug!("the screens may go dark: {e:#}"));
                let _ = waits.recv();
            });
            Self { _over: over }
        }
    }
}

pub mod head_start {
    /// Only the system's administrator can put a program's work before a game's.
    pub struct HeadStart;

    impl HeadStart {
        pub const fn take() -> Self {
            Self
        }
    }
}

/// Letting a viewer control what's shared, which can't be done here yet.
pub mod control {
    use anyhow::{Result, bail};

    const NOT_HERE: &str = "that isn't possible on Linux yet";

    pub mod act {
        use super::{NOT_HERE, Result, bail};
        use crate::{Network, capture::Target};
        use bytes::Bytes;
        use koeyo_common::proto::{Loan, SessionId};
        use std::{convert::Infallible, sync::Arc};

        #[allow(dead_code)]
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Event {
            Held(bool),
            TakenBack,
            Pictured(bool),
        }

        #[allow(dead_code)]
        pub struct Terms {
            pub me: SessionId,
            pub loan: Loan,
            pub target: Target,
        }

        pub struct Controlled(Infallible);

        impl Controlled {
            pub fn start(
                _terms: Terms,
                _network: Arc<dyn Network>,
                _alone: impl Fn() -> bool + Send + 'static,
                _heard: impl Fn(Event) + Send + 'static,
            ) -> Result<Self> {
                bail!(NOT_HERE)
            }

            pub fn input(&self, _content: Bytes) {
                match self.0 {}
            }
        }
    }

    pub mod take {
        use super::{NOT_HERE, Result, bail};
        use crate::{Network, surface::Canvas};
        use bytes::Bytes;
        use koeyo_common::proto::{Loan, SessionId};
        use std::{convert::Infallible, sync::Arc};

        pub struct Controller(Infallible);

        impl Controller {
            pub fn start(
                _me: SessionId,
                _loan: Loan,
                _canvas: Canvas,
                _network: Arc<dyn Network>,
                _holds: impl Fn(bool) + Send + 'static,
            ) -> Result<Self> {
                bail!(NOT_HERE)
            }

            pub fn hold(&self, _hold: bool) {
                match self.0 {}
            }

            pub fn typed(&self, _scan: u32, _up: bool) {
                match self.0 {}
            }

            pub fn pointer(&self, _content: Bytes) {
                match self.0 {}
            }
        }
    }
}
