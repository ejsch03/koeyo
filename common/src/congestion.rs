//! Congestion control that leaves room for voice and video.

use crate::net::Connection;
use quinn::congestion::{Controller, ControllerFactory, ControllerMetrics, CubicConfig};
use quinn_proto::RttEstimator;
use std::{
    any::Any,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

/// Bytes that may always be on their way: what ten people say in a third of a second. After
/// packets get lost, QUIC would allow so few that what's said waits for its turn, although
/// sending less of it is no option.
const FLOOR: u64 = 32 * 1024;

/// The same for video. How much of that is sent isn't up to QUIC at all, but to whoever encodes
/// it (see [`crate::rate`]): all that's sent is to go out at once. This is what a fast
/// connection to the other end of the world has on its way.
const VIDEO_FLOOR: u64 = 8 * 1024 * 1024;

/// Whether video is sent on this connection, for which it makes room.
pub fn set_video(connection: &Connection, video: bool) {
    let controller = connection.quic().congestion_state().into_any();
    if let Ok(floored) = controller.downcast::<Floored>() {
        let floor = if video { VIDEO_FLOOR } else { FLOOR };
        floored.floor.store(floor, Ordering::Relaxed);
    }
}

/// Cubic, as QUIC has it, but never below [`FLOOR`], or what [`set_video`] makes of it.
#[derive(Default)]
pub struct WithFloor(Arc<CubicConfig>);

impl ControllerFactory for WithFloor {
    fn build(self: Arc<Self>, now: Instant, current_mtu: u16) -> Box<dyn Controller> {
        Box::new(Floored {
            controller: self.0.clone().build(now, current_mtu),
            floor: Arc::new(AtomicU64::new(FLOOR)),
        })
    }
}

struct Floored {
    controller: Box<dyn Controller>,
    /// Copies of this have it in common.
    floor: Arc<AtomicU64>,
}

impl Floored {
    fn floor(&self) -> u64 {
        self.floor.load(Ordering::Relaxed)
    }
}

impl Controller for Floored {
    fn window(&self) -> u64 {
        self.controller.window().max(self.floor())
    }

    fn initial_window(&self) -> u64 {
        self.controller.initial_window().max(self.floor())
    }

    fn on_sent(&mut self, now: Instant, bytes: u64, last_packet_number: u64) {
        self.controller.on_sent(now, bytes, last_packet_number);
    }

    fn on_ack(
        &mut self,
        now: Instant,
        sent: Instant,
        bytes: u64,
        app_limited: bool,
        rtt: &RttEstimator,
    ) {
        self.controller.on_ack(now, sent, bytes, app_limited, rtt);
    }

    fn on_end_acks(
        &mut self,
        now: Instant,
        in_flight: u64,
        app_limited: bool,
        largest_packet_num_acked: Option<u64>,
    ) {
        self.controller
            .on_end_acks(now, in_flight, app_limited, largest_packet_num_acked);
    }

    fn on_congestion_event(
        &mut self,
        now: Instant,
        sent: Instant,
        is_persistent_congestion: bool,
        lost_bytes: u64,
    ) {
        self.controller
            .on_congestion_event(now, sent, is_persistent_congestion, lost_bytes);
    }

    fn on_mtu_update(&mut self, new_mtu: u16) {
        self.controller.on_mtu_update(new_mtu);
    }

    fn metrics(&self) -> ControllerMetrics {
        let mut metrics = self.controller.metrics();
        metrics.congestion_window = self.window();
        metrics
    }

    fn clone_box(&self) -> Box<dyn Controller> {
        Box::new(Self {
            controller: self.controller.clone_box(),
            floor: self.floor.clone(),
        })
    }

    fn into_any(self: Box<Self>) -> Box<dyn Any> {
        self
    }
}
