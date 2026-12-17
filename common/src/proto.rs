//! What client and server say to each other.
//!
//! The client opens one bidirectional stream, and both sides send messages on it (see
//! [`crate::wire`]): the client [`ToServer`], the server [`ToClient`]. The client logs in
//! first; nothing else is answered before that. What's said in voice channels, and what's shared
//! there, goes in datagrams instead (see [`crate::datagram`]).
//!
//! Messages go by position, not by name: changing any type here in another way than adding a
//! variant at the end of an enum takes a new [`VERSION`].

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;

/// The version of the protocol, which client and server must have in common: TLS agrees on
/// it (ALPN) before anything else is said.
pub const VERSION: &[u8] = b"koeyo/4";

/// The server's UDP port, unless told otherwise.
pub const DEFAULT_PORT: u16 = 54288;

/// The most messages one [`ToClient::History`] has.
pub const HISTORY_PAGE: usize = 50;

/// The longest message, in characters.
pub const MAX_BODY: usize = 4000;

/// The longest name, in characters.
pub const MAX_NAME: usize = 32;

/// The shortest password, in characters, and the longest, in bytes.
pub const MIN_PASSWORD: usize = 8;
pub const MAX_PASSWORD: usize = 256;

/// The longest title of what's shared, in characters.
pub const MAX_TITLE: usize = 64;

/// The largest picture, in bytes.
pub const MAX_PICTURE: usize = 96 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct UserId(pub i64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ChannelId(pub i64);

/// A client that's logged in: a user may have several. Others get it once it's gone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SessionId(pub u16);

/// Later messages have greater ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct MessageId(pub i64);

/// A picture is known by what's in it: this is its SHA-256.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PictureId(pub [u8; 32]);

impl PictureId {
    pub fn of(content: &[u8]) -> Self {
        Self(Sha256::digest(content).into())
    }
}

impl fmt::Display for PictureId {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl fmt::Debug for PictureId {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "PictureId({self})")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct User {
    pub id: UserId,
    pub name: String,
    pub picture: Option<PictureId>,
    /// It's the server's own, which plays music.
    pub bot: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Channel {
    pub id: ChannelId,
    pub name: String,
    pub kind: ChannelKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChannelKind {
    Text,
    Voice,
}

/// Someone in a voice channel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub session: SessionId,
    pub user: User,
    pub channel: ChannelId,
    pub state: VoiceState,
    /// What they share, for others in the channel to watch.
    pub sharing: Option<Sharing>,
    /// The music that the bot plays.
    pub playing: Option<String>,
}

/// A window or a screen that's shared.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sharing {
    /// What it is: an app's name, say.
    pub title: String,
    /// Whether there's sound to it.
    pub sound: bool,
}

/// What a viewer wants of what's shared.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wishes {
    pub quality: Quality,
    /// To hear it.
    pub sound: bool,
}

/// The most that a viewer wants. 0 is for no limit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quality {
    /// The shorter side of the picture, in pixels.
    pub lines: u16,
    /// Pictures per second.
    pub fps: u16,
    /// Thousands of bits per second.
    pub kbps: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VoiceState {
    /// Nobody hears them.
    pub muted: bool,
    /// They hear nobody.
    pub deafened: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub id: MessageId,
    pub channel: ChannelId,
    pub author: User,
    /// When the server got it, in milliseconds since 1970 (UTC).
    pub sent_ms: i64,
    /// Markdown.
    pub body: String,
}

/// What the server does when a message is `/` or [`PREFIX`] and this.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Command {
    pub name: String,
    /// What comes after the name, if anything does.
    pub takes: Option<String>,
    pub about: String,
}

/// What commands may start with instead of `/`.
pub const PREFIX: &str = "s.";

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credentials {
    pub name: String,
    pub password: String,
}

/// Without the password, which has no place in a log.
impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewAccount {
    pub credentials: Credentials,
    /// The server's: whoever runs it gives it to those who may have an account.
    pub sign_up_password: String,
}

/// Without either password.
impl fmt::Debug for NewAccount {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("NewAccount")
            .field("credentials", &self.credentials)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToServer {
    /// Makes an account, and logs in to it.
    Register(NewAccount),
    LogIn(Credentials),
    Post {
        channel: ChannelId,
        body: String,
    },
    /// Asks for the newest messages, or the newest of those before one.
    History {
        channel: ChannelId,
        before: Option<MessageId>,
    },
    /// Enters a voice channel, and leaves the one it's in.
    Join {
        channel: ChannelId,
        state: VoiceState,
    },
    SetVoiceState(VoiceState),
    /// Leaves the voice channel. That ends sharing and watching.
    Leave,
    /// Shares something with the voice channel, instead of what it shared so far.
    Share(Sharing),
    StopSharing,
    /// Watches what someone shares in the voice channel, instead of what it watched so far. Or
    /// wants something else of that now.
    Watch {
        sharer: SessionId,
        wishes: Wishes,
    },
    /// Watches nothing anymore.
    Unwatch,
    /// Who shares decides which of its encodings a viewer gets, from the next keyframe on (see
    /// [`crate::video`]).
    Give {
        viewer: SessionId,
        rendition: u8,
    },
    /// Changes the user's own picture (see [`check_picture`]), or removes it.
    SetPicture(Option<Vec<u8>>),
    /// Asks for a picture.
    GetPicture(PictureId),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToClient {
    /// The client isn't logged in, and may try again.
    Refused(Refusal),
    /// The client is logged in. [`ToClient::Posted`] comes for every message from now on.
    /// So does what happens in voice channels, where these are now.
    Welcome {
        you: User,
        session: SessionId,
        channels: Vec<Channel>,
        in_voice: Vec<Member>,
        /// The server's own picture.
        icon: Option<PictureId>,
        commands: Vec<Command>,
    },
    /// What [`ToServer::History`] asked for, oldest first.
    History {
        channel: ChannelId,
        messages: Vec<Message>,
        /// Whether there are older ones.
        more: bool,
    },
    /// Someone posted a message: this client too.
    Posted(Message),
    /// This client's message didn't make it.
    NotPosted {
        channel: ChannelId,
        body: String,
        why: Refusal,
    },
    /// Someone entered a voice channel, or changed there: this client too.
    InVoice(Member),
    /// Someone isn't in a voice channel anymore.
    OutOfVoice(SessionId),
    /// This client can't enter the voice channel.
    NotJoined(Refusal),
    /// Someone watches what this client shares, or wants something else of it now.
    Watched { viewer: SessionId, wishes: Wishes },
    /// Someone doesn't watch it anymore.
    Unwatched(SessionId),
    /// Someone has another picture now: this client's user too.
    Changed(User),
    /// This client's user doesn't get the picture.
    PictureRefused(Refusal),
    /// What [`ToServer::GetPicture`] asked for, if it's still there.
    Picture {
        id: PictureId,
        content: Option<Vec<u8>>,
    },
}

/// Why the server doesn't do what it's asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum Refusal {
    #[error("Names have 2 to {MAX_NAME} letters, digits, dots, dashes or underscores.")]
    BadName,
    #[error("Passwords have at least {MIN_PASSWORD} characters (and at most {MAX_PASSWORD}).")]
    BadPassword,
    #[error("The sign-up password is wrong. Ask whoever runs the server for it.")]
    WrongSignUpPassword,
    #[error("This server doesn't take new accounts.")]
    NoSignUps,
    #[error("That name is taken.")]
    NameTaken,
    #[error("The name or the password is wrong.")]
    WrongLogin,
    #[error("Too many attempts. Try again in a few minutes.")]
    TooManyAttempts,
    #[error("Messages have 1 to {MAX_BODY} characters.")]
    BadBody,
    #[error("That channel doesn't exist.")]
    NoSuchChannel,
    #[error("Pictures are JPEG, PNG or WebP, and have up to {} KB.", MAX_PICTURE / 1024)]
    BadPicture,
    #[error("The server is full.")]
    Full,
    #[error("Something went wrong on the server.")]
    ServerError,
}

pub fn check_name(name: &str) -> Result<(), Refusal> {
    let len = name.chars().count();
    let fine = |c: char| c.is_alphanumeric() || "._-".contains(c);
    match (2..=MAX_NAME).contains(&len) && name.chars().all(fine) {
        true => Ok(()),
        false => Err(Refusal::BadName),
    }
}

pub fn check_password(password: &str) -> Result<(), Refusal> {
    match password.chars().count() >= MIN_PASSWORD && password.len() <= MAX_PASSWORD {
        true => Ok(()),
        false => Err(Refusal::BadPassword),
    }
}

/// Whether this may be someone's picture. (Who shows it decides whether it really is one.)
pub fn check_picture(content: &[u8]) -> Result<(), Refusal> {
    let is_picture = content.starts_with(b"\xff\xd8\xff")
        || content.starts_with(b"\x89PNG\r\n\x1a\n")
        || content.starts_with(b"RIFF") && content.get(8..12) == Some(b"WEBP");
    match is_picture && content.len() <= MAX_PICTURE {
        true => Ok(()),
        false => Err(Refusal::BadPicture),
    }
}

/// The message to post for what was typed: without the blank space around it, nor control
/// characters (of which the database wouldn't take NUL).
pub fn clean_body(typed: &str) -> Result<String, Refusal> {
    let keep = |c: &char| !c.is_control() || matches!(c, '\n' | '\t');
    let body: String = typed.chars().filter(keep).collect();
    let body = body.trim();
    match (1..=MAX_BODY).contains(&body.chars().count()) {
        true => Ok(body.to_owned()),
        false => Err(Refusal::BadBody),
    }
}

/// The title to show for what's shared: one short line.
pub fn clean_title(title: &str) -> String {
    let words = title.split(|c: char| c.is_control() || c.is_whitespace());
    let words: Vec<_> = words.filter(|word| !word.is_empty()).collect();
    words.join(" ").chars().take(MAX_TITLE).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_are_one_short_line() {
        assert_eq!(clean_title(" a\n\0 b\u{a0}c\t"), "a b c");
        assert_eq!(clean_title(&"é".repeat(100)), "é".repeat(MAX_TITLE));
    }

    #[test]
    fn pictures() {
        for start in [&b"\xff\xd8\xff\xe0"[..], b"\x89PNG\r\n\x1a\n", b"RIFF\0\0\0\0WEBPVP8 "] {
            let mut picture = start.to_vec();
            assert_eq!(check_picture(&picture), Ok(()));
            picture.resize(MAX_PICTURE + 1, 0);
            assert_eq!(check_picture(&picture), Err(Refusal::BadPicture));
        }
        for other in [&b""[..], b"GIF89a", b"RIFF\0\0\0\0WAVE", b"<svg>"] {
            assert_eq!(check_picture(other), Err(Refusal::BadPicture));
        }
        let id = PictureId::of(b"abc").to_string();
        assert!(id.starts_with("ba7816bf8f01cfea") && id.len() == 64, "{id}");
    }

    #[test]
    fn names() {
        for name in ["Al", "zoë", "a.b-c_9", &"x".repeat(MAX_NAME)] {
            assert_eq!(check_name(name), Ok(()), "{name:?}");
        }
        for name in [
            "",
            "a",
            "a b",
            "a\0b",
            "a\nb",
            "<b>",
            &"x".repeat(MAX_NAME + 1),
        ] {
            assert_eq!(check_name(name), Err(Refusal::BadName), "{name:?}");
        }
    }

    #[test]
    fn bodies() {
        assert_eq!(clean_body(" a\r\n\tb\0 \n"), Ok("a\n\tb".into()));
        assert_eq!(clean_body(" \n\0 "), Err(Refusal::BadBody));
        assert!(clean_body(&"é".repeat(MAX_BODY)).is_ok());
        assert_eq!(clean_body(&"é".repeat(MAX_BODY + 1)), Err(Refusal::BadBody));
    }

    #[test]
    fn passwords_stay_out_of_logs() {
        let credentials = Credentials {
            name: "zoe".into(),
            password: "hunter22".into(),
        };
        let new = NewAccount {
            credentials: credentials.clone(),
            sign_up_password: "sesame".into(),
        };
        for message in [ToServer::LogIn(credentials), ToServer::Register(new)] {
            let shown = format!("{message:?}");
            let secret = ["hunter22", "sesame"].iter().any(|s| shown.contains(s));
            assert!(shown.contains("zoe") && !secret, "{shown}");
        }
    }
}
