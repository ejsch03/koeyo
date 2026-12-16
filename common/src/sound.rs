//! The sound of what's shared, which goes in QUIC datagrams as what's said does. It's music or
//! a game, so there's more of it than of a voice, and two channels.

use crate::{
    datagram::{self, Kind},
    proto::SessionId,
    voice::RATE,
};
use bytes::{BufMut, Bytes, BytesMut};
use std::time::Duration;

/// Left and right.
pub const CHANNELS: usize = 2;

/// How much a packet has: half of what one of a voice has, since pictures don't wait for it.
pub const FRAME_TIME: Duration = Duration::from_millis(10);

/// The samples in it, of each channel.
pub const FRAME: usize = RATE / 100;

/// The longest [`Packet::opus`]: two fit in a datagram.
pub const MAX_OPUS: usize = 500;

/// The bytes of a datagram before the sound.
const HEADER: usize = datagram::HEADER + 4;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Packet {
    /// When it was heard, in [`FRAME_TIME`]s, going on from 65535 at 0.
    pub time: u16,
    /// Opus.
    pub opus: Bytes,
    /// What's in the packet before, in case that got lost. Empty if that's unlikely.
    pub before: Bytes,
}

impl Packet {
    /// The datagram to send, `from` this client.
    pub fn encode(&self, from: SessionId) -> Bytes {
        let len = HEADER + self.opus.len() + self.before.len();
        let mut datagram = BytesMut::with_capacity(len);
        datagram::put_header(&mut datagram, Kind::Sound, from);
        datagram.put_u16_le(self.time);
        datagram.put_u16_le(self.opus.len() as u16);
        datagram.put_slice(&self.opus);
        datagram.put_slice(&self.before);
        datagram.freeze()
    }

    /// Takes what's in a datagram (see [`datagram::open`]). `None` if it isn't one.
    pub fn decode(content: &Bytes) -> Option<Self> {
        let &[a, b, c, d, ..] = &content[..] else {
            return None;
        };
        let sound = content.slice(HEADER - datagram::HEADER..);
        let len = usize::from(u16::from_le_bytes([c, d]));
        (len <= sound.len()).then(|| Self {
            time: u16::from_le_bytes([a, b]),
            opus: sound.slice(..len),
            before: sound.slice(len..),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_arrive_as_sent() {
        for before in [&b""[..], b"before"] {
            let packet = Packet {
                time: 65535,
                opus: Bytes::from_static(b"now"),
                before: Bytes::from_static(before),
            };
            let sent = packet.encode(SessionId(700));
            let (kind, from, content) = datagram::open(&sent).unwrap();
            assert_eq!((kind, from), (Kind::Sound, SessionId(700)));
            assert_eq!(Packet::decode(&content), Some(packet));
        }
        for nonsense in [&b""[..], b"\0\0\0", b"\0\0\x04\0hey"] {
            assert_eq!(Packet::decode(&Bytes::from_static(nonsense)), None);
        }
    }
}
