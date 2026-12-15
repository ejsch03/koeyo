use crate::prelude::*;

#[derive(Debug, Default)]
pub struct Updater {
    inner: AtomicU8,
}

impl Updater {
    pub fn incr(&self) {
        let _ = self
            .inner
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |val| {
                Some(val.saturating_add(1))
            });
    }

    fn update(&self, rhs: &Fps) {
        let fps = self.inner.swap(0, Ordering::Relaxed);
        rhs.inner.store(fps, Ordering::Relaxed);
    }
}

#[derive(Debug, Default)]
pub struct Fps {
    inner: AtomicU8,
}

impl Fps {
    pub fn get(&self) -> u8 {
        self.inner.load(Ordering::Relaxed)
    }
}

#[derive(Debug, Default)]
pub struct Limit {
    nanos: AtomicU64,
}

impl Limit {
    pub fn get(&self) -> Duration {
        Duration::from_nanos(self.nanos.load(Ordering::Relaxed))
    }

    pub fn set(&self, fps: u8) {
        let dur = koeyo_common::util::tick_dur(fps as f32);
        let nanos = dur.as_nanos().min(u64::MAX as u128) as u64;
        self.nanos.store(nanos, Ordering::Relaxed);
    }
}

pub fn init_fps_display(fps: Arc<Fps>) -> JoinHandle<Result<()>> {
    tokio::spawn(async move {
        let spinner = spin_sleep::SpinSleeper::default();
        let mut out = std::io::stdout();
        loop {
            out.write_all(format!("\x1b[2J\x1b[H{}\n", fps.get()).as_bytes())
                .unwrap();
            out.flush().unwrap();
            spinner.sleep(Duration::from_secs(1));
        }
    })
}

pub fn set_fps_limit_fn(
    limit: Arc<AtomicU8>,
    limit_dur: Arc<Limit>,
    state: Arc<AtomicRenderStateKind>,
) -> impl Fn(u8) {
    move |target| {
        let old_state = limit_dur.get().is_zero();
        let new_state = target == 0;
        if old_state != new_state {
            state.store(RenderStateKind::Reload, Ordering::Relaxed);
        }
        limit.store(target, Ordering::Relaxed);
        limit_dur.set(target);
    }
}

pub fn init_fps_resetter(fps: Arc<Fps>, fps_upt: Arc<Updater>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let spin = spin_sleep::SpinSleeper::default();
        loop {
            spin.sleep(Duration::from_secs(1));
            fps_upt.update(&fps);
        }
    })
}

pub struct FpsHandles {
    pub current: Arc<Fps>,
    pub updater: Arc<Updater>,
    pub set_limit: Box<dyn Fn(u8) + Send + Sync>,
    pub limit: Arc<AtomicU8>,
    pub limit_dur: Arc<Limit>,
    pub fps_reset: JoinHandle<()>,
    pub fps_display: JoinHandle<Result<()>>,
}

impl FpsHandles {
    pub fn init() -> FpsHandles {
        let current: Arc<Fps> = Arc::default();
        let updater: Arc<Updater> = Arc::default();
        let limit: Arc<AtomicU8> = Arc::default();
        let limit_dur: Arc<Limit> = Arc::default();
        let state: Arc<AtomicRenderStateKind> =
            Arc::new(AtomicRenderStateKind::new(RenderStateKind::default()));

        let fps_reset = init_fps_resetter(current.clone(), updater.clone());
        let fps_display = init_fps_display(current.clone());

        let set_limit = set_fps_limit_fn(limit.clone(), limit_dur.clone(), state);
        set_limit(u8::MAX);

        FpsHandles {
            current,
            updater,
            set_limit: Box::new(set_limit),
            limit,
            limit_dur,
            fps_reset,
            fps_display,
        }
    }
}
