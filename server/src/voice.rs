//! Who's in which voice channel, and passing on what they say.

use crate::Shared;
use bytes::Bytes;
use koeyo_common::{
    proto::*,
    voice::{self, MAX_PACKET},
};
use quinn::Connection;
use std::{
    collections::HashMap,
    convert::Infallible,
    future,
    sync::{Mutex, MutexGuard},
    time::Instant,
};
use tokio::sync::broadcast;

/// Packets a client may send per second: twice what talking takes.
const MOST_PER_SECOND: f32 = 100.0;

/// Those it may send at once, after it was held up.
const MOST_AT_ONCE: f32 = 50.0;

#[derive(Default)]
pub struct Voice(Mutex<Sessions>);

/// Every client that's logged in, and where it is if it's in a voice channel.
#[derive(Default)]
struct Sessions {
    all: HashMap<SessionId, Option<(Member, Connection)>>,
    latest: SessionId,
}

/// One client's place here, which it gives up when this is dropped.
pub struct Seat<'a> {
    pub id: SessionId,
    pub user: User,
    connection: &'a Connection,
    shared: &'a Shared,
}

impl Voice {
    fn sessions(&self) -> MutexGuard<'_, Sessions> {
        self.0.lock().unwrap()
    }
}

impl<'a> Seat<'a> {
    /// Takes a place. The others in voice channels are as they were just when what's live
    /// begins. `None` if there are no more places.
    pub fn take(
        shared: &'a Shared,
        connection: &'a Connection,
        user: User,
    ) -> Option<(Self, broadcast::Receiver<Bytes>, Vec<Member>)> {
        let mut sessions = shared.voice.sessions();
        // Not one that someone just had, who others may still hear.
        let after = |n| SessionId(sessions.latest.0.wrapping_add(n));
        let id = (1..=u16::MAX)
            .map(after)
            .find(|id| !sessions.all.contains_key(id))?;
        sessions.latest = id;
        sessions.all.insert(id, None);
        let in_voice = sessions.all.values().flatten();
        let members = in_voice.map(|(member, _)| member.clone()).collect();
        let seat = Self {
            id,
            user,
            connection,
            shared,
        };
        Some((seat, shared.live.subscribe(), members))
    }

    /// Enters a voice channel, from another one maybe.
    pub fn join(&self, channel: ChannelId, state: VoiceState) {
        let member = Member {
            session: self.id,
            user: self.user.clone(),
            channel,
            state,
        };
        self.put(Some(member));
    }

    pub fn set_state(&self, state: VoiceState) {
        let sessions = self.shared.voice.sessions();
        let Some(Some((member, _))) = sessions.all.get(&self.id) else {
            return; // it isn't in a voice channel
        };
        let member = Member {
            state,
            ..member.clone()
        };
        drop(sessions);
        self.put(Some(member));
    }

    pub fn leave(&self) {
        self.put(None);
    }

    /// Nothing else changes where this client is, and it does one thing at a time.
    fn put(&self, member: Option<Member>) {
        // Others hear of it in the same order as it happens.
        let mut sessions = self.shared.voice.sessions();
        let place = sessions
            .all
            .get_mut(&self.id)
            .expect("it's there until it's dropped");
        let now = match &member {
            Some(member) => ToClient::InVoice(member.clone()),
            None if place.is_some() => ToClient::OutOfVoice(self.id),
            None => return,
        };
        *place = member.map(|member| (member, self.connection.clone()));
        self.shared.tell_everyone(&now);
    }

    /// Passes on what the client says, as long as it's connected.
    pub async fn relay(&self) -> Infallible {
        let mut allowance = Allowance::new(Instant::now());
        while let Ok(packet) = self.connection.read_datagram().await {
            if packet.len() <= MAX_PACKET && allowance.take(Instant::now()) {
                self.say(&packet);
            }
        }
        future::pending().await
    }

    fn say(&self, packet: &[u8]) {
        let sessions = self.shared.voice.sessions();
        let Some(Some((me, _))) = sessions.all.get(&self.id) else {
            return;
        };
        if me.state.muted {
            return;
        }
        let datagram = voice::pass_on(self.id, packet);
        for (other, connection) in sessions.all.values().flatten() {
            let hears = other.channel == me.channel && !other.state.deafened;
            if hears && other.session != self.id {
                // If it doesn't work, the connection is about to end.
                let _ = connection.send_datagram(datagram.clone());
            }
        }
    }
}

impl Drop for Seat<'_> {
    fn drop(&mut self) {
        self.leave();
        self.shared.voice.sessions().all.remove(&self.id);
    }
}

/// What a client may still send.
struct Allowance {
    packets: f32,
    since: Instant,
}

impl Allowance {
    fn new(now: Instant) -> Self {
        Self {
            packets: MOST_AT_ONCE,
            since: now,
        }
    }

    fn take(&mut self, now: Instant) -> bool {
        let gained = (now - self.since).as_secs_f32() * MOST_PER_SECOND;
        self.packets = (self.packets + gained).min(MOST_AT_ONCE);
        self.since = now;
        let enough = self.packets >= 1.0;
        if enough {
            self.packets -= 1.0;
        }
        enough
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn talking_is_allowed_and_flooding_is_not() {
        let start = Instant::now();
        let sent = |every: Duration, count: u32| {
            let mut allowance = Allowance::new(start);
            let sent = (0..count).filter(|i| allowance.take(start + every * *i));
            sent.count()
        };
        assert_eq!(sent(Duration::from_millis(20), 5000), 5000);
        // Ten times as much for ten seconds.
        let passed = sent(Duration::from_millis(1), 10_000);
        assert!((1000..1100).contains(&passed), "{passed}");
    }
}
