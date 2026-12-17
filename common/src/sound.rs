//! The sound of what's shared, and the music that the server's bot plays, which go in QUIC
//! datagrams as what's said does. It's music or a game, so there's more of it than of a voice, and two channels.

use crate::{
    datagram::{self, Kind},
    proto::SessionId,
    voice::RATE,
};
use bytes::{BufMut, Bytes, BytesMut};
use ropus::{Application, Bitrate, Channels, Encoder};
use std::{mem, time::Duration};

/// Left and right.
pub const CHANNELS: usize = 2;

/// How much a packet has: half of what one of a voice has, since pictures don't wait for it.
pub const FRAME_TIME: Duration = Duration::from_millis(10);

/// The samples in it, of each channel.
pub const FRAME: usize = RATE / 100;

/// The longest [`Packet::opus`]: two fit in a datagram.
pub const MAX_OPUS: usize = 500;

/// What's shared is sent at this bitrate. (The bot's music has more.)
pub const BITRATE: u32 = 128_000;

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
    /// The datagram to send, `from` this client: [`Kind::Sound`] or [`Kind::Music`].
    pub fn encode(&self, kind: Kind, from: SessionId) -> Bytes {
        let len = HEADER + self.opus.len() + self.before.len();
        let mut datagram = BytesMut::with_capacity(len);
        datagram::put_header(&mut datagram, kind, from);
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

/// With more than this share of packets lost, each has the one before it too.
const LOSSY: f32 = 0.002;

/// After so many silent frames, nothing is sent.
pub const SILENT_FRAMES: u32 = 20;

/// Nobody hears what's not louder than this.
const SILENT: f32 = 1e-5;

/// Turns what's recorded into packets.
pub struct Recorder {
    encoder: Encoder,
    /// Left and right in turn.
    frame: Vec<f32>,
    time: u16,
    before: Bytes,
    /// How many silent ones there were in a row.
    silent: u32,
}

impl Recorder {
    /// With that many bits per second, less while there's less to hear.
    pub fn new(bitrate: u32) -> Self {
        let encoder = Encoder::builder(RATE as u32, Channels::Stereo, Application::Audio)
            .bitrate(Bitrate::try_bits(bitrate).expect("Opus has this bitrate"))
            .build()
            .expect("these settings go together");
        Self {
            encoder,
            frame: Vec::with_capacity(FRAME * CHANNELS),
            time: 0,
            before: Bytes::new(),
            silent: SILENT_FRAMES,
        }
    }

    /// Takes samples, left and right in turn, and passes the packets that they fill to `send`.
    /// This share of packets gets `lost`.
    pub fn hear(&mut self, mut samples: &[f32], lost: f32, mut send: impl FnMut(Packet)) {
        while !samples.is_empty() {
            let room = FRAME * CHANNELS - self.frame.len();
            let (some, rest) = samples.split_at(room.min(samples.len()));
            self.frame.extend(some);
            samples = rest;
            if self.frame.len() < FRAME * CHANNELS {
                return;
            }
            let packet = self.encode(lost);
            self.frame.clear();
            packet.map(&mut send);
        }
    }

    /// Encodes the frame, unless it has been silent for a while.
    fn encode(&mut self, lost: f32) -> Option<Packet> {
        let time = self.time;
        self.time = time.wrapping_add(1);
        let is_silent = self.frame.iter().all(|sample| sample.abs() <= SILENT);
        self.silent = if is_silent { self.silent + 1 } else { 0 };
        if self.silent > SILENT_FRAMES {
            self.before = Bytes::new();
            return None;
        }
        let mut opus = [0; MAX_OPUS];
        let length = self.encoder.encode_float(&self.frame, &mut opus);
        debug_assert!(length.is_ok(), "{length:?}");
        let opus = Bytes::copy_from_slice(&opus[..length.unwrap_or(0)]);
        let before = mem::replace(&mut self.before, opus.clone());
        Some(Packet {
            time,
            opus,
            before: if lost > LOSSY { before } else { Bytes::new() },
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
            let sent = packet.encode(Kind::Sound, SessionId(700));
            let (kind, from, content) = datagram::open(&sent).unwrap();
            assert_eq!((kind, from), (Kind::Sound, SessionId(700)));
            assert_eq!(Packet::decode(&content), Some(packet));
        }
        for nonsense in [&b""[..], b"\0\0\0", b"\0\0\x04\0hey"] {
            assert_eq!(Packet::decode(&Bytes::from_static(nonsense)), None);
        }
    }
}
