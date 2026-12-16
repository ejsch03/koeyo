//! What's said in voice channels, which goes in QUIC datagrams: what's lost isn't sent again,
//! since it would come too late.
//!
//! A client sends a [`Packet`] for every [`FRAME_TIME`] that its user talks, and nothing
//! while they don't. The server passes it on to the others in the channel. It doesn't look
//! inside.

use crate::{
    datagram::{self, Kind},
    proto::SessionId,
};
use bytes::{BufMut, Bytes, BytesMut};
use std::time::Duration;

/// Samples per second. There's one channel.
pub const RATE: usize = 48_000;

/// How much a packet has. Shorter ones would cost more: each takes some 60 bytes besides
/// what's in it.
pub const FRAME_TIME: Duration = Duration::from_millis(20);

/// The samples in it.
pub const FRAME: usize = RATE / 50;

/// The longest [`Packet`], as a datagram: much more than speech takes.
pub const MAX_PACKET: usize = 512;

/// The longest [`Packet::opus`].
pub const MAX_OPUS: usize = MAX_PACKET - HEADER;

/// The bytes of a datagram before what was said.
const HEADER: usize = datagram::HEADER + 3;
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
    /// The datagram to send, `from` this client.
    pub fn encode(&self, from: SessionId) -> Bytes {
        let mut datagram = BytesMut::with_capacity(HEADER + self.opus.len());
        datagram::put_header(&mut datagram, Kind::Voice, from);
        datagram.put_u16_le(self.time);
        let (last, held) = (u8::from(self.last) * LAST, u8::from(self.held) * HELD);
        datagram.put_u8(last | held);
        datagram.put_slice(&self.opus);
        datagram.freeze()
    }

    /// Takes what's in a datagram (see [`datagram::open`]). `None` if it isn't one.
    pub fn decode(content: &Bytes) -> Option<Self> {
        let &[a, b, flags, ..] = &content[..] else {
            return None;
        };
        Some(Self {
            time: u16::from_le_bytes([a, b]),
            last: flags & LAST != 0,
            held: flags & HELD != 0,
            opus: content.slice(HEADER - datagram::HEADER..),
        })
    }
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
            let sent = packet.encode(SessionId(700));
            let (kind, from, content) = datagram::open(&sent).unwrap();
            assert_eq!((kind, from), (Kind::Voice, SessionId(700)));
            assert_eq!(Packet::decode(&content), Some(packet));
        }
        for len in 0..3 {
            assert_eq!(Packet::decode(&Bytes::from(vec![1; len])), None);
        }
    }
}
