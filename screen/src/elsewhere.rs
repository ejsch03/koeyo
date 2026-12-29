//! Where koeyo can't share screens yet (anywhere but Windows and Linux): what the app uses of this crate,
//! which only says so. Nothing that shares, shows or records can be made, so what they'd do
//! is never done. (The app looks at [`crate::SUPPORTED`] first, and doesn't even try.)

/// Why nothing here can be made.
const NOT_HERE: &str = "screens can't be shared or watched on this system yet";

pub mod capture {
    pub use crate::kinds::capture::Target;

    impl Target {
        pub const fn can_be_controlled(self) -> bool {
            false
        }
    }
}

pub mod sources {
    use super::capture::Target;
    pub use crate::kinds::sources::{Source, Thumbnail};

    /// All there is to share: nothing.
    pub fn list() -> Vec<Source> {
        Vec::new()
    }

    /// Takes pictures of what there is to share, of which there is nothing.
    pub fn thumbnails(
        _targets: &[Target],
        _most: (u32, u32),
        _each: impl FnMut(Target, Option<Thumbnail>) -> bool,
    ) {
    }
}

pub mod surface {
    use super::NOT_HERE;
    pub use crate::kinds::surface::Area;
    use anyhow::{Result, bail};
    use std::convert::Infallible;

    /// Where a shared picture would show.
    pub struct Surface(Infallible);

    /// The same, for the thread that would draw.
    #[derive(Clone)]
    pub struct Canvas(pub(crate) Infallible);

    impl Surface {
        pub fn new() -> Result<Self> {
            bail!(NOT_HERE)
        }

        pub fn place(&self, _seen: Area, _picture: Area, _scale: f32) -> bool {
            match self.0 {}
        }

        pub fn cut_out(&self, _seen: Area, _hole: Option<Area>, _corner: i32) -> bool {
            match self.0 {}
        }

        pub fn hide(&self) {
            match self.0 {}
        }

        pub fn is_seen(&self) -> bool {
            match self.0 {}
        }

        pub fn canvas(&self) -> Canvas {
            match self.0 {}
        }
    }
}

pub mod film {
    pub use crate::kinds::{film::State, surface::Area};
    use anyhow::{Result, bail};
    use std::{convert::Infallible, time::Duration};

    /// A video that would play.
    pub struct Film(Infallible);

    impl Film {
        pub fn start() -> Result<Self> {
            bail!("koeyo can't do that on this system yet")
        }

        pub fn place(&self, _area: Area) {
            match self.0 {}
        }

        pub fn play(&self) {
            match self.0 {}
        }

        pub fn pause(&self) {
            match self.0 {}
        }

        pub fn seek(&self, _to: Duration) {
            match self.0 {}
        }

        pub fn set_volume(&self, _volume: f32) {
            match self.0 {}
        }

        pub fn state(&self) -> Result<State> {
            match self.0 {}
        }
    }
}

pub mod share {
    use super::NOT_HERE;
    pub use crate::kinds::share::{Event, Settings, Stats};
    use crate::{Anywhere, Network};
    use anyhow::{Result, bail};
    use bytes::Bytes;
    use koeyo_common::{
        proto::{Loan, SessionId, Wishes},
        video::{Missing, Report},
    };
    use std::{convert::Infallible, sync::Arc};

    /// Something that would be shared.
    pub struct Share(Infallible);

    impl Share {
        pub fn start(
            _me: SessionId,
            _settings: Settings,
            _network: Arc<dyn Network>,
            _tell: impl Fn(Event) + Anywhere + 'static,
        ) -> Result<Self> {
            bail!(NOT_HERE)
        }

        pub fn set(&self, _settings: Settings) {
            match self.0 {}
        }

        pub fn watch(&self, _viewer: SessionId, _wishes: Wishes) {
            match self.0 {}
        }

        pub fn unwatch(&self, _viewer: SessionId) {
            match self.0 {}
        }

        pub fn lend(&self, _viewer: SessionId, _loan: Loan) -> Result<bool> {
            match self.0 {}
        }

        pub fn take_back(&self) {
            match self.0 {}
        }

        pub fn input(&self, _viewer: SessionId, _content: Bytes) {
            match self.0 {}
        }

        pub fn viewers(&self) -> Vec<SessionId> {
            match self.0 {}
        }

        pub fn set_room(&self, _room: usize) {
            match self.0 {}
        }

        pub fn is_heard(&self) -> bool {
            match self.0 {}
        }

        pub fn sound_loss(&self) -> f32 {
            match self.0 {}
        }

        pub fn report(&self, _viewer: SessionId, _report: &Report) {
            match self.0 {}
        }

        pub fn send_again(&self, _missing: &Missing) {
            match self.0 {}
        }
    }
}

pub mod watch {
    pub use crate::kinds::watch::{Event, Stats};
    use crate::{Anywhere, Network, surface::Canvas};
    use anyhow::Result;
    use bytes::Bytes;
    use koeyo_common::{
        datagram::Kind,
        proto::{Loan, SessionId},
    };
    use std::{convert::Infallible, sync::Arc};

    /// A stream that would be watched.
    pub struct Watch(Infallible);

    impl Watch {
        /// There's no canvas to show it on.
        pub fn start(
            _me: SessionId,
            _sharer: SessionId,
            canvas: Canvas,
            _network: Arc<dyn Network>,
            _tell: impl Fn(Event) + Anywhere + 'static,
        ) -> Result<Self> {
            match canvas.0 {}
        }

        pub fn lend(&mut self, _loan: Option<Loan>) -> Result<()> {
            match self.0 {}
        }

        pub fn hold(&self, _hold: bool) {
            match self.0 {}
        }

        pub fn typed(&self, _scan: u32, _up: bool) {
            match self.0 {}
        }

        pub fn datagram(&self, _kind: Kind, _content: Bytes) {
            match self.0 {}
        }

        pub fn repaint(&self) {
            match self.0 {}
        }

        pub fn look(&self) {
            match self.0 {}
        }
    }
}

pub mod sound {
    use super::{NOT_HERE, capture::Target};
    use anyhow::{Result, bail};
    use std::convert::Infallible;

    /// Recording what would be heard of something that's shared.
    pub struct Recording(Infallible);

    impl Recording {
        pub fn start(_target: Target, _hear: impl FnMut(&[f32]) + Send + 'static) -> Result<Self> {
            bail!(NOT_HERE)
        }
    }
}
