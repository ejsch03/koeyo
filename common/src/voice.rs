//! What's said in voice channels, which goes in QUIC datagrams: what's lost isn't sent again,
//! since it would come too late.
//!
//! A client sends a [`Packet`] for every [`FRAME_TIME`] that its user talks, and nothing
//! while they don't. The server passes it on to the others in the channel, with who it's
//! from in front. It doesn't look inside.

use crate::proto::SessionId;
use bytes::{BufMut, Bytes, BytesMut};
use std::time::Duration;

/// Samples per second. There's one channel.
pub const RATE: usize = 48_000;

/// How much a packet has. Shorter ones would cost more: each takes some 60 bytes besides
/// what's in it.
pub const FRAME_TIME: Duration = Duration::from_millis(20);

/// The samples in it.
pub const FRAME: usize = RATE / 50;

/// The longest [`Packet`], in bytes: much more than speech takes.
pub const MAX_PACKET: usize = 512;

/// The longest [`Packet::opus`].
pub const MAX_OPUS: usize = MAX_PACKET - HEADER;

const HEADER: usize = 3;
const LAST: u8 = 1;
const HELD: u8 = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Packet {
    /// The time it was said, in [`FRAME_TIME`]s, going on from 65535 at 0. Silence counts
    /// too, though it isn't sent.
    pub time: u16,
    /// Whether silence follows.
    pub last: bool,
    /// Whether it was sent later than it could have been: only once it was clear that the user
    /// talks. So when it arrives tells nothing about the connection.
    pub held: bool,
    /// What was said: Opus. Empty if it's nothing anymore.
    pub opus: Bytes,
}

impl Packet {
    pub fn encode(&self) -> Bytes {
        let mut datagram = BytesMut::with_capacity(HEADER + self.opus.len());
        datagram.put_u16_le(self.time);
        let (last, held) = (u8::from(self.last) * LAST, u8::from(self.held) * HELD);
        datagram.put_u8(last | held);
        datagram.put_slice(&self.opus);
        datagram.freeze()
    }

    /// `None` if it isn't one.
    pub fn decode(datagram: Bytes) -> Option<Self> {
        let &[a, b, flags, ..] = &datagram[..] else {
            return None;
        };
        Some(Self {
            time: u16::from_le_bytes([a, b]),
            last: flags & LAST != 0,
            held: flags & HELD != 0,
            opus: datagram.slice(HEADER..),
        })
    }
}

/// What the server passes on: a client's packet, and who it's from.
pub fn pass_on(from: SessionId, packet: &[u8]) -> Bytes {
    let mut datagram = BytesMut::with_capacity(2 + packet.len());
    datagram.put_u16_le(from.0);
    datagram.put_slice(packet);
    datagram.freeze()
}

/// What [`pass_on`] made. `None` if it isn't that.
pub fn passed_on(mut datagram: Bytes) -> Option<(SessionId, Packet)> {
    if datagram.len() < 2 {
        return None;
    }
    let packet = datagram.split_off(2);
    let from = SessionId(u16::from_le_bytes([datagram[0], datagram[1]]));
    Some((from, Packet::decode(packet)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_arrive_as_sent() {
        for (time, last, held) in [(0, false, true), (65535, true, false)] {
            let opus = Bytes::from_static(if held { b"hello" } else { b"" });
            let packet = Packet {
                time,
                last,
                held,
                opus,
            };
            let passed = pass_on(SessionId(700), &packet.encode());
            assert_eq!(passed_on(passed), Some((SessionId(700), packet)));
        }
        for len in 0..5 {
            assert_eq!(passed_on(Bytes::from(vec![1; len])), None);
        }
    }
}
