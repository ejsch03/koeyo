//! What goes in QUIC datagrams: what's said, and what's shared. What's lost isn't sent again by
//! itself, since it might come too late to be of use.
//!
//! Each starts with what [`Kind`] it is, and which client it's from. So the server can pass it
//! on as it is, once it has checked that.

use crate::proto::SessionId;
use bytes::{BufMut, Bytes, BytesMut};
use serde::{Serialize, de::DeserializeOwned};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A [`crate::voice::Packet`], for everyone in the channel.
    Voice,
    /// A part of a picture (see [`crate::video`]), for those who watch.
    Video,
    /// A [`crate::sound::Packet`], for those who watch.
    Sound,
    /// A [`crate::video::Clock`], for those who watch.
    Clock,
    /// A [`crate::video::Report`], for whom it names.
    Report,
    /// A [`crate::video::Missing`]: from a viewer to the server, or from that to the sharer.
    Missing,
    /// A [`crate::sound::Packet`] of the music that the server's bot plays, for everyone in the
    /// channel.
    Music,
    /// Goes back to whoever sent it, which tells how long that takes.
    Ping,
    /// What a viewer's mouse and keyboard do (see [`crate::input`]), for the sharer who lent them
    /// control.
    Input,
    /// A [`crate::input::Pointer`], for the viewer to whom control is lent.
    Pointer,
    /// The same as [`Kind::Video`], written in fewer bytes (see [`crate::video::Form`]). Only
    /// for those who speak [`crate::proto::TIGHT`] or newer.
    Tight,
}

/// A byte with this has seven bits that say something of a [`Kind::Tight`] packet, instead of
/// what kind it is.
pub(crate) const TIGHT: u8 = 0x80;

/// The bytes before what's in it.
pub const HEADER: usize = 3;

pub(crate) fn put_header(datagram: &mut BytesMut, kind: Kind, from: SessionId) {
    datagram.put_u8(kind as u8);
    datagram.put_u16_le(from.0);
}

/// A datagram with `content` in it.
pub fn encode(kind: Kind, from: SessionId, content: &impl Serialize) -> Bytes {
    let mut start = BytesMut::with_capacity(HEADER + 32);
    put_header(&mut start, kind, from);
    let datagram = postcard::to_extend(content, start);
    datagram
        .expect("there's nothing that can't be encoded")
        .freeze()
}

/// What [`encode`] put in, after [`open`].
pub fn decode<T: DeserializeOwned>(content: &[u8]) -> Option<T> {
    postcard::from_bytes(content).ok()
}

/// Whether a datagram is a [`Kind::Tight`] one.
pub fn is_tight(datagram: &[u8]) -> bool {
    datagram.first().is_some_and(|first| first & TIGHT != 0)
}

/// What kind a datagram is, who it's from, and what's in it: of [`Kind::Tight`], that's all of
/// it, since its header begins with the first byte. `None` if it makes no sense.
pub fn open(datagram: &Bytes) -> Option<(Kind, SessionId, Bytes)> {
    let &[kind, a, b, ..] = &datagram[..] else {
        return None;
    };
    let kind = match kind {
        0 => Kind::Voice,
        1 => Kind::Video,
        2 => Kind::Sound,
        3 => Kind::Clock,
        4 => Kind::Report,
        5 => Kind::Missing,
        6 => Kind::Music,
        7 => Kind::Ping,
        8 => Kind::Input,
        9 => Kind::Pointer,
        TIGHT.. => Kind::Tight,
        _ => return None,
    };
    let from = SessionId(u16::from_le_bytes([a, b]));
    let start = if kind == Kind::Tight { 0 } else { HEADER };
    Some((kind, from, datagram.slice(start..)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn datagrams_arrive_as_sent() {
        use Kind::*;
        let kinds = [
            Voice, Video, Sound, Clock, Report, Missing, Music, Ping, Input, Pointer,
        ];
        for (kind, from) in kinds.into_iter().zip((700..).map(SessionId)) {
            let datagram = encode(kind, from, &(7u32, "hi"));
            let (seen, who, content) = open(&datagram).unwrap();
            assert_eq!((seen, who), (kind, from));
            assert_eq!(decode(&content), Some((7u32, String::from("hi"))));
            assert_eq!(decode::<(u32, String)>(&content[..2]), None);
        }
        for nonsense in [&b""[..], b"\0\0", b"\x0a\0\0\0"] {
            assert_eq!(open(&Bytes::from_static(nonsense)), None);
        }
    }
}
