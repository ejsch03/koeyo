//! Everyone who watches: what they want, and what they tell of how it goes.

use crate::{capture::Waker, lock};
use koeyo_common::{
    proto::{Quality, SessionId, Wishes},
    rate::Congestion,
    video::{LossEstimate, Lost, Report, is_newer, nearest_picture},
};
use std::{
    mem,
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant},
};

/// A keyframe sent this long ago, that the viewer still asks for, didn't get there.
const KEYFRAME_TIMEOUT: Duration = Duration::from_millis(500);

/// Everyone who watches, for the network and the thread that shares.
pub struct Audience {
    viewers: Mutex<Vec<Viewer>>,
    /// Wakes that thread.
    waker: Waker,
}

/// Someone who watches.
pub struct Viewer {
    pub id: SessionId,
    pub wishes: Wishes,
    /// What it's given, which its reports are to be about.
    pub given: Option<u8>,
    /// The number of the last picture that it was sent.
    pub sent: u32,
    /// What its reports tell of the packets that get lost.
    pub loss: LossEstimate,
    /// Reports that the bitrate doesn't follow yet.
    feedback: Feedback,
    pub needs: Needs,
}

/// The latest of each kind.
#[derive(Clone, Copy, Debug, Default)]
pub struct Feedback {
    pub loss: Option<f32>,
    pub congestion: Option<Congestion>,
}

/// What viewers need to recover from lost pictures.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Repair {
    None,
    /// One can't go on until it gets a keyframe.
    Keyframe,
    /// These were lost, and those predicted from them can't be shown.
    Lost(Lost),
}

impl Repair {
    /// One repair that does the work of both.
    pub fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::Keyframe, _) | (_, Self::Keyframe) => Self::Keyframe,
            (Self::None, repair) | (repair, Self::None) => repair,
            (Self::Lost(a), Self::Lost(b)) => Self::Lost(merge(a, b)),
        }
    }
}

/// What two losses damage together.
fn merge((first, last): Lost, (f, l): Lost) -> Lost {
    let first = if is_newer(first, f) { f } else { first };
    (first, if is_newer(l, last) { l } else { last })
}

/// What a viewer asks for. It keeps asking until it sees what it asked for, which takes a
/// round trip: until then, that it still asks says nothing new.
#[derive(Debug, Default)]
pub struct Needs {
    keyframe: bool,
    lost: Option<Lost>,
    /// The newest lost picture that was seen to.
    repaired: Option<u32>,
    /// The last keyframe sent, and when.
    last_keyframe: Option<(u32, Instant)>,
}

impl Needs {
    /// Takes what a report asks for; returns whether that's anything new.
    fn ask(&mut self, report: &Report, now: Instant) -> bool {
        let on_its_way = self.last_keyframe.is_some_and(|(id, sent)| {
            now - sent < KEYFRAME_TIMEOUT && report.newest.is_none_or(|n| !is_newer(n, id))
        });
        let keyframe = report.keyframe && !on_its_way && !self.keyframe;
        self.keyframe |= keyframe;

        let is_new = |(_, last): &Lost| self.repaired.is_none_or(|done| is_newer(*last, done));
        let lost = match (self.lost, report.lost.filter(is_new)) {
            (Some(a), Some(b)) => Some(merge(a, b)),
            (a, b) => a.or(b),
        };
        let more_lost = lost != self.lost;
        self.lost = lost;
        keyframe || more_lost
    }

    pub const fn pending(&self) -> Repair {
        match (self.keyframe, self.lost) {
            (true, _) => Repair::Keyframe,
            (false, Some(lost)) => Repair::Lost(lost),
            (false, None) => Repair::None,
        }
    }

    /// Takes what the next picture must repair: it does without all that were lost up to
    /// `newest`, the last one.
    pub fn take(&mut self, newest: u32) -> Repair {
        let repair = self.pending();
        if self.lost.take().is_some() {
            self.repaired = Some(newest);
        }
        self.keyframe = false;
        repair
    }

    /// This picture is a keyframe, which is all that's needed.
    pub const fn keyframe_sent(&mut self, id: u32, now: Instant) {
        self.keyframe = false;
        self.lost = None;
        self.repaired = Some(id);
        self.last_keyframe = Some((id, now));
    }
}

impl Audience {
    pub const fn new(waker: Waker) -> Self {
        Self {
            viewers: Mutex::new(Vec::new()),
            waker,
        }
    }

    pub const fn waker(&self) -> &Waker {
        &self.waker
    }

    fn viewers(&self) -> MutexGuard<'_, Vec<Viewer>> {
        lock(&self.viewers)
    }

    /// Someone watches, or wants something else now.
    pub fn watch(&self, id: SessionId, wishes: Wishes) {
        let mut viewers = self.viewers();
        match viewers.iter_mut().find(|viewer| viewer.id == id) {
            Some(viewer) => viewer.wishes = wishes,
            None => viewers.push(Viewer {
                id,
                wishes,
                given: None,
                sent: 0,
                loss: LossEstimate::default(),
                feedback: Feedback::default(),
                needs: Needs::default(),
            }),
        }
        self.waker.wake();
    }

    /// Someone doesn't watch anymore.
    pub fn unwatch(&self, id: SessionId) {
        self.viewers().retain(|viewer| viewer.id != id);
        self.waker.wake();
    }

    /// A viewer tells how it goes.
    pub fn report(&self, id: SessionId, report: &Report) {
        let now = Instant::now();
        let heard = self.with(id, |viewer| {
            if let Some(loss) = report.chance_of_loss() {
                viewer.loss.report(loss);
            }
            viewer.feedback.loss = report.loss.or(viewer.feedback.loss);
            if report.congestion.is_some() {
                viewer.feedback.congestion = report.congestion;
            }
            // Until it has something of what it's given, the rest is about what it had
            // before.
            let current = viewer.given == Some(report.rendition);
            // (It may count pictures from another number.)
            let known = |frame| nearest_picture(frame, viewer.sent);
            let report = Report {
                lost: (report.lost).map(|(first, last)| (known(first), known(last))),
                newest: report.newest.map(known),
                ..*report
            };
            (current || report.newest.is_none()) && viewer.needs.ask(&report, now)
        });
        if heard == Some(true) {
            self.waker.wake();
        }
    }

    /// What `f` does with a viewer, if it's there.
    pub fn with<T>(&self, id: SessionId, f: impl FnOnce(&mut Viewer) -> T) -> Option<T> {
        let mut viewers = self.viewers();
        viewers.iter_mut().find(|viewer| viewer.id == id).map(f)
    }

    /// Everyone, and the quality they want.
    pub fn watching(&self) -> Vec<(SessionId, Quality)> {
        let viewers = self.viewers();
        (viewers.iter())
            .map(|viewer| (viewer.id, viewer.wishes.quality))
            .collect()
    }

    /// Everyone.
    pub fn all(&self) -> Vec<SessionId> {
        self.viewers().iter().map(|viewer| viewer.id).collect()
    }

    pub fn len(&self) -> usize {
        self.viewers().len()
    }

    /// Whether someone watches.
    pub fn has(&self, id: SessionId) -> bool {
        self.viewers().iter().any(|viewer| viewer.id == id)
    }

    /// Whether anyone wants to hear something.
    pub fn is_heard(&self) -> bool {
        self.viewers().iter().any(|viewer| viewer.wishes.sound)
    }

    /// The largest share of packets that gets lost on the way to one that wants to hear
    /// something.
    pub fn sound_loss(&self) -> f32 {
        let viewers = self.viewers();
        let heard = viewers.iter().filter(|viewer| viewer.wishes.sound);
        let losses = heard.map(|viewer| viewer.loss.share());
        losses.fold(0.0, f64::max) as f32
    }
}

impl Viewer {
    /// Takes the reports that the bitrate doesn't follow yet.
    pub fn take_feedback(&mut self) -> Feedback {
        mem::take(&mut self.feedback)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repairs_combine() {
        let lost = |first, last| Repair::Lost((first, last));
        assert_eq!(Repair::None.and(Repair::None), Repair::None);
        assert_eq!(Repair::None.and(lost(3, 4)), lost(3, 4));
        assert_eq!(lost(3, 4).and(Repair::Keyframe), Repair::Keyframe);
        assert_eq!(lost(3, 4).and(lost(6, 9)), lost(3, 9));
        assert_eq!(lost(u32::MAX, 1).and(lost(0, 5)), lost(u32::MAX, 5));
    }

    #[test]
    fn asking_again_changes_nothing() {
        let (mut needs, now) = (Needs::default(), Instant::now());
        let lost = |first, last| Report {
            lost: Some((first, last)),
            ..Default::default()
        };
        assert!(needs.ask(&lost(5, 6), now));
        assert!(!needs.ask(&lost(5, 6), now), "nothing new");
        assert_eq!(needs.take(8), Repair::Lost((5, 6)));
        // The viewer keeps reporting it until the repair gets there.
        assert!(!needs.ask(&lost(5, 6), now));
        assert_eq!(needs.pending(), Repair::None);
        // So are those that were on their way, which can't be shown either.
        assert!(!needs.ask(&lost(5, 8), now));
        // The repair got lost too.
        assert!(needs.ask(&lost(5, 9), now));
        assert_eq!(needs.take(9), Repair::Lost((5, 9)));
        // A report of the first loss that comes late.
        assert!(!needs.ask(&lost(5, 6), now));
        // A loss that comes on top of one that's waiting.
        assert!(needs.ask(&lost(5, 10), now));
        assert!(needs.ask(&lost(5, 12), now));
        assert_eq!(needs.take(12), Repair::Lost((5, 12)));
        assert_eq!(needs.take(12), Repair::None);
        // Numbers wrap around.
        needs.repaired = Some(u32::MAX - 1);
        assert!(!needs.ask(&lost(u32::MAX - 3, u32::MAX - 1), now));
        assert!(needs.ask(&lost(u32::MAX - 3, 2), now));
    }

    #[test]
    fn keyframes_are_sent_once() {
        let (mut needs, now) = (Needs::default(), Instant::now());
        let blank = |newest| Report {
            keyframe: true,
            newest,
            lost: Some((2, 3)),
            ..Default::default()
        };
        // Nothing was sent yet.
        assert!(needs.ask(&blank(None), now));
        assert!(!needs.ask(&blank(None), now));
        assert_eq!(needs.take(6), Repair::Keyframe);
        needs.keyframe_sent(7, now);
        // It's on its way; the older losses don't matter anymore.
        assert!(!needs.ask(&blank(None), now));
        assert!(!needs.ask(&blank(Some(6)), now));
        assert!(!needs.ask(&blank(Some(7)), now));
        assert_eq!(needs.pending(), Repair::None);
        // It was overtaken, so it's lost...
        assert!(needs.ask(&blank(Some(8)), now));
        needs.keyframe_sent(9, now);
        // ...or it's taking too long.
        assert!(!needs.ask(&blank(Some(9)), now + KEYFRAME_TIMEOUT / 2));
        assert!(needs.ask(&blank(Some(9)), now + KEYFRAME_TIMEOUT));
        // One that comes for another reason will do.
        needs.keyframe_sent(10, now);
        assert_eq!(needs.take(9), Repair::None);
    }

    #[test]
    fn viewers_may_count_from_another_number() {
        let audience = Audience::new(Waker::new().unwrap());
        let id = SessionId(3);
        audience.watch(id, Wishes::default());
        audience.with(id, |viewer| {
            (viewer.given, viewer.sent) = (Some(2), 3 * 65_536 + 2);
            viewer.needs.repaired = Some(3 * 65_536 - 5);
        });
        let report = |first, last| Report {
            rendition: 2,
            newest: Some(last),
            lost: Some((first, last)),
            ..Default::default()
        };
        let pending = || audience.with(id, |viewer| viewer.needs.pending()).unwrap();
        // That was seen to.
        audience.report(id, &report(65_530, 65_531));
        assert_eq!(pending(), Repair::None);
        audience.report(id, &report(65_535, 65_537));
        let lost = (3 * 65_536 - 1, 3 * 65_536 + 1);
        assert_eq!(pending(), Repair::Lost(lost));
    }

    #[test]
    fn reports_of_what_was_given_before_ask_for_nothing() {
        let audience = Audience::new(Waker::new().unwrap());
        let id = SessionId(3);
        audience.watch(id, Wishes::default());
        audience.with(id, |viewer| viewer.given = Some(2));
        let pending = || audience.with(id, |viewer| viewer.needs.pending()).unwrap();
        let mut report = Report {
            rendition: 1,
            newest: Some(70),
            lost: Some((71, 72)),
            keyframe: true,
            loss: Some(0.02),
            ..Default::default()
        };
        audience.report(id, &report);
        assert_eq!(pending(), Repair::None);
        let feedback = audience.with(id, Viewer::take_feedback).unwrap();
        assert_eq!(feedback.loss, Some(0.02), "it's the same network");
        (report.newest, report.lost) = (None, None);
        audience.report(id, &report);
        assert_eq!(pending(), Repair::Keyframe, "it has nothing at all");
        audience.unwatch(id);
        assert_eq!(audience.len(), 0);
    }
}
