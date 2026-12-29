//! Messages on a QUIC stream: each is its length (32 bits, little-endian), then itself in
//! [postcard](https://postcard.jamesmunns.com/wire-format)'s encoding.

use crate::{
    net::{ReadError, RecvStream},
    proto::MAX_PICTURE,
};
use bytes::{Buf, Bytes, BytesMut};
use serde::{Serialize, de::DeserializeOwned};
use std::marker::PhantomData;

/// The longest message a client may send: one with a picture...
pub const MAX_TO_SERVER: usize = MAX_PICTURE + 1024;

/// ...and a server: a page of history with the longest messages fits.
pub const MAX_TO_CLIENT: usize = 4 * 1024 * 1024;

const LEN: usize = size_of::<u32>();

#[derive(Debug, thiserror::Error)]
pub enum WireError {
    #[error(transparent)]
    Read(#[from] ReadError),
    #[error("a message of {0} bytes is too long")]
    TooLong(usize),
    #[error("a message makes no sense")]
    Nonsense,
    #[error("the stream ended within a message")]
    CutShort,
}

/// The bytes to write to the stream for `message`.
pub fn encode(message: &impl Serialize) -> Bytes {
    let mut bytes = postcard::to_extend(message, vec![0; LEN])
        .expect("messages have nothing that can't be encoded");
    let len = u32::try_from(bytes.len() - LEN).expect("messages are far shorter than 4 GiB");
    bytes[..LEN].copy_from_slice(&len.to_le_bytes());
    bytes.into()
}

/// Takes the first message off `buf`, if all of it is there.
fn decode<T: DeserializeOwned>(buf: &mut BytesMut, max: usize) -> Result<Option<T>, WireError> {
    let Some(len) = buf.first_chunk::<LEN>() else {
        return Ok(None);
    };
    let len = u32::from_le_bytes(*len) as usize;
    if len > max {
        return Err(WireError::TooLong(len));
    }
    if buf.len() < LEN + len {
        return Ok(None);
    }
    buf.advance(LEN);
    match postcard::take_from_bytes(&buf.split_to(len)) {
        Ok((message, [])) => Ok(Some(message)),
        _ => Err(WireError::Nonsense),
    }
}

/// Reads messages of type `T` from a stream.
pub struct Reader<T> {
    stream: RecvStream,
    max: usize,
    buf: BytesMut,
    message: PhantomData<fn() -> T>,
}

impl<T: DeserializeOwned> Reader<T> {
    /// Takes messages of up to `max` bytes.
    pub fn new(stream: RecvStream, max: usize) -> Self {
        Self {
            stream,
            max,
            buf: BytesMut::new(),
            message: PhantomData,
        }
    }

    /// The next message, or `None` if the other side sends no more. Nothing is lost when
    /// this is dropped before it's done (as `select!` does).
    pub async fn next(&mut self) -> Result<Option<T>, WireError> {
        loop {
            if let Some(message) = decode(&mut self.buf, self.max)? {
                return Ok(Some(message));
            }
            match self.stream.read_chunk(usize::MAX, true).await? {
                Some(chunk) => self.buf.extend_from_slice(&chunk.bytes),
                None if self.buf.is_empty() => return Ok(None),
                None => return Err(WireError::CutShort),
            }
        }
    }

    /// Reads up to `most` bytes more, as they come after the messages read so far, to the
    /// end of the stream. `None` if there are more.
    pub async fn rest(mut self, most: usize) -> Result<Option<Vec<u8>>, ReadError> {
        let mut rest = self.buf.to_vec();
        while rest.len() <= most {
            match self.stream.read_chunk(most + 1 - rest.len(), true).await? {
                Some(chunk) => rest.extend_from_slice(&chunk.bytes),
                None => return Ok(Some(rest)),
            }
        }
        #[allow(clippy::useless_conversion, reason = "it isn't for quinn's")]
        let _ = self.stream.stop(0u32.into());
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::*;

    fn posted(body: &str) -> ToClient {
        ToClient::Posted(Message {
            id: MessageId(7),
            channel: ChannelId(1),
            author: User {
                id: UserId(3),
                name: "zoe".into(),
                picture: None,
                bot: false,
                role: Role::Member,
            },
            sent_ms: 1_765_843_200_000,
            body: body.into(),
            reply: None,
            files: Vec::new(),
            reactions: Vec::new(),
            card: None,
            asked: None,
        })
    }

    #[test]
    fn messages_come_whole_however_they_are_split() {
        let sent = [
            posted("hi"),
            ToClient::Refused(Refusal::WrongLogin),
            posted(""),
        ];
        let bytes: Vec<u8> = sent.iter().flat_map(encode).collect();
        let (mut buf, mut got) = (BytesMut::new(), Vec::<ToClient>::new());
        for byte in bytes {
            buf.extend_from_slice(&[byte]);
            got.extend(decode(&mut buf, MAX_TO_CLIENT).unwrap());
        }
        assert_eq!(got, sent);
        assert!(buf.is_empty());
    }

    #[test]
    fn nonsense_is_an_error() {
        let read = |bytes: &[u8]| decode::<ToClient>(&mut bytes.into(), 100);
        assert!(matches!(
            read(&[101, 0, 0, 0]),
            Err(WireError::TooLong(101))
        ));
        assert!(matches!(read(&[1, 0, 0, 0, 99]), Err(WireError::Nonsense)));
        // A whole message, and a byte more than it has.
        assert!(matches!(
            read(&[3, 0, 0, 0, 0, 0, 0]),
            Err(WireError::Nonsense)
        ));
        assert!(matches!(read(&[3, 0, 0, 0, 0]), Ok(None)));
    }

    #[test]
    fn the_longest_messages_fit() {
        let body = "\u{10FFFF}".repeat(MAX_BODY);
        let ToClient::Posted(mut message) = posted(&body) else {
            unreachable!()
        };
        message.author.name = "\u{10FFFF}".repeat(MAX_NAME);
        message.reply = Some(Reply {
            id: MessageId(i64::MIN),
            author: Some(message.author.clone()),
            snippet: "\u{10FFFF}".repeat(SNIPPET),
        });
        let file = File {
            id: FileId(i64::MIN),
            name: "\u{10FFFF}".repeat(MAX_FILE_NAME),
            size: u64::MAX,
            image: Some((u32::MAX, u32::MAX)),
        };
        message.files = vec![file; MAX_FILES];
        let reaction = Reaction {
            emoji: "\u{10FFFF}".repeat(MAX_EMOJI / 4),
            by: vec![UserId(i64::MIN); 50],
        };
        message.reactions = vec![reaction; MAX_REACTIONS];
        message.card = Some(Card {
            title: "\u{10FFFF}".repeat(200),
            lines: vec!["\u{10FFFF}".repeat(300); 12],
            footer: "\u{10FFFF}".repeat(100),
            ..Card::default()
        });
        let history = ToClient::History {
            channel: ChannelId(i64::MIN),
            messages: vec![message; HISTORY_PAGE],
            more: true,
        };
        assert!(encode(&history).len() - LEN <= MAX_TO_CLIENT);
        let call = Call {
            message: MessageId(i64::MIN),
            author: UserId(i64::MIN),
            body: body.clone(),
        };
        let missed = ToClient::Missed(vec![Missed {
            channel: ChannelId(i64::MIN),
            seen: MessageId(i64::MIN),
            calls: vec![call; MOST_MISSED],
        }]);
        assert!(encode(&missed).len() - LEN <= MAX_TO_CLIENT);
        let post = ToServer::Post {
            channel: ChannelId(i64::MIN),
            body,
            reply: Some(MessageId(i64::MIN)),
            files: vec![FileId(i64::MIN); MAX_FILES],
        };
        assert!(encode(&post).len() - LEN <= MAX_TO_SERVER);
    }
}
