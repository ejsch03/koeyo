//! Waiting: by tokio's clock, or by the browser's where there is no tokio.

pub use web_time::{Duration, Instant};

#[cfg(not(target_arch = "wasm32"))]
pub use tokio::time::{sleep, timeout};

#[cfg(target_arch = "wasm32")]
pub use browser::{interval, sleep, timeout};

/// Something to do at once, and then again and again after so long. (What was missed isn't made up
/// for.)
#[cfg(not(target_arch = "wasm32"))]
pub fn interval(every: Duration) -> tokio::time::Interval {
    let mut interval = tokio::time::interval(every);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    interval
}

/// Waits until then, or for ever.
pub async fn sleep_until(then: Option<Instant>) {
    match then {
        Some(then) => sleep(then.saturating_duration_since(Instant::now())).await,
        None => std::future::pending().await,
    }
}

#[cfg(target_arch = "wasm32")]
mod browser {
    use super::{Duration, Instant};
    use std::{
        future::Future,
        pin::{Pin, pin},
        task::{Context, Poll},
    };
    use tokio::sync::oneshot;
    use wasm_bindgen::{closure::Closure, prelude::wasm_bindgen};

    #[wasm_bindgen]
    extern "C" {
        /// (Windows and workers both have them.)
        #[wasm_bindgen(js_name = setTimeout)]
        fn set_timeout(done: &Closure<dyn FnMut()>, ms: i32) -> i32;

        #[wasm_bindgen(js_name = clearTimeout)]
        fn clear_timeout(id: i32);
    }

    /// See [`sleep`].
    pub struct Sleep {
        id: i32,
        done: oneshot::Receiver<()>,
        _tell: Closure<dyn FnMut()>,
    }

    /// Waits for so long.
    pub fn sleep(time: Duration) -> Sleep {
        let (tell, done) = oneshot::channel();
        let mut tell = Some(tell);
        let tell = Closure::new(move || {
            if let Some(tell) = tell.take() {
                let _ = tell.send(());
            }
        });
        // (Rounded up: whoever waits for something is to find it done.)
        let ms = time.as_micros().div_ceil(1000).min(i32::MAX as u128);
        Sleep {
            id: set_timeout(&tell, ms as i32),
            done,
            _tell: tell,
        }
    }

    impl Future for Sleep {
        type Output = ();

        fn poll(mut self: Pin<&mut Self>, context: &mut Context) -> Poll<()> {
            pin!(&mut self.done).poll(context).map(|_| ())
        }
    }

    impl Drop for Sleep {
        fn drop(&mut self) {
            clear_timeout(self.id);
        }
    }

    /// It took too long.
    #[derive(Debug, thiserror::Error)]
    #[error("it took too long")]
    pub struct Elapsed;

    /// Waits for something, but not for longer than this.
    pub async fn timeout<F: Future>(time: Duration, wanted: F) -> Result<F::Output, Elapsed> {
        tokio::select! {
            biased;
            done = wanted => Ok(done),
            () = sleep(time) => Err(Elapsed),
        }
    }

    /// See [`interval`].
    pub struct Interval {
        next: Instant,
        every: Duration,
    }

    /// Something to do at once, and then again and again after so long.
    pub fn interval(every: Duration) -> Interval {
        Interval {
            next: Instant::now(),
            every,
        }
    }

    impl Interval {
        /// Waits until it's time again. (What was missed while the page slept isn't made up for.)
        pub async fn tick(&mut self) {
            super::sleep_until(Some(self.next)).await;
            let now = Instant::now();
            self.next += self.every;
            if self.next < now {
                self.next = now + self.every;
            }
        }
    }
}
