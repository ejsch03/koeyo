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
pub const VERSION: &[u8] = b"koeyo/6";

/// The same, and what came later besides: the newest first. Both sides offer all that they know,
/// and speak the newest that they have in common (see [`crate::net::minor`]).
pub const NEWER: [&[u8]; 2] = [b"koeyo/6.2", b"koeyo/6.1"];

/// From this one of them on, there are [`crate::datagram::Kind::Tight`] and [`ToClient::Room`]...
pub const TIGHT: usize = 1;

/// ...and from this one on, [`ToServer::Seen`], [`ToClient::Missed`] and [`ToClient::Seen`].
pub const MISSED: usize = 2;

/// The most messages in one [`ToClient::Missed`].
pub const MOST_MISSED: usize = 100;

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

/// The longest name of a server, in characters.
pub const MAX_SERVER_NAME: usize = 40;

/// The longest name of a channel or a category, in characters.
pub const MAX_CHANNEL_NAME: usize = 32;

/// The longest search for music, in characters.
pub const MAX_SEARCH: usize = 200;

/// The largest file that can be sent, in bytes.
pub const MAX_FILE: u64 = 25 * 1024 * 1024;

/// The most files one message has.
pub const MAX_FILES: usize = 10;

/// The longest name of a file, in characters.
pub const MAX_FILE_NAME: usize = 120;

/// How much of a message a reply shows, in characters.
pub const SNIPPET: usize = 100;

/// The longest emoji a reaction can be, in bytes.
pub const MAX_EMOJI: usize = 40;

/// The most kinds of reactions one message has.
pub const MAX_REACTIONS: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct UserId(pub i64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ChannelId(pub i64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct CategoryId(pub i64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FileId(pub i64);

/// A client that's logged in: a user may have several. Others get it once it's gone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SessionId(pub u16);

/// Each time that someone lends a viewer control of what they share has another one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Loan(pub u32);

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
    pub role: Role,
}

/// What a user may do besides talking. Each may do what those before it may.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub enum Role {
    #[default]
    Member,
    /// Disconnects others from voice channels.
    Admin,
    /// Whoever runs the server: changes how it is, and who's an admin.
    Owner,
}

/// Someone with an account, and whether they're connected. The bot always is.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Person {
    pub user: User,
    pub online: bool,
}

/// What the owner decides of the server.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerInfo {
    /// If it has none, it goes by its address.
    pub name: Option<String>,
    pub icon: Option<PictureId>,
}

/// Channels show in the order they come, under the category they name, if they name one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Channel {
    pub id: ChannelId,
    pub name: String,
    pub kind: ChannelKind,
    pub category: Option<CategoryId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChannelKind {
    Text,
    Voice,
    /// The one text channel where the bot is shown what to play, which comes before all
    /// others. It can't be removed.
    Music,
}

/// What channels are put under, in the order they come.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Category {
    pub id: CategoryId,
    pub name: String,
}

/// Something on Spotify.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Music {
    /// Spotify's, such as spotify:album:…
    pub uri: String,
    pub kind: MusicKind,
    pub title: String,
    /// Who it's by, and such.
    pub about: String,
    /// Songs' only.
    pub length_ms: u64,
    pub picture: Option<PictureId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MusicKind {
    Song,
    Album,
    Playlist,
    /// Can't be queued, but has albums to show.
    Artist,
}

/// What the bot plays, and will.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Queue {
    /// The voice channel that it's in, if any.
    pub channel: Option<ChannelId>,
    pub playing: Option<Music>,
    pub paused: bool,
    /// How far it's played, when this was sent...
    pub played_ms: u64,
    /// ...and whether that stays put for now: what plays is loading, from its start or from where
    /// it was moved to.
    pub loading: bool,
    /// Who queued what plays, who may move about in it.
    pub by: Option<UserId>,
    pub next: Vec<Music>,
    /// How many more come after those.
    pub more: usize,
}

/// What the music channel's buttons do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Control {
    Pause,
    Resume,
    Skip,
    Shuffle,
    Clear,
    /// Takes that song off the queue: 1 is the next one.
    Remove(u32),
    Leave,
    /// Plays what plays from so far into it, in milliseconds: only for whoever queued it.
    Seek(u32),
    /// Moves a song in the queue from one place to another: 1 is the next one.
    Move {
        from: u32,
        to: u32,
    },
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
    /// Markdown. It may be empty if there are files.
    pub body: String,
    /// What it answers, if anything.
    pub reply: Option<Reply>,
    pub files: Vec<File>,
    pub reactions: Vec<Reaction>,
    /// What a bot shows of it, instead of the body.
    pub card: Option<Card>,
    /// Who used which of a bot's commands, which this answers.
    pub asked: Option<Asked>,
}

/// What a bot shows: a box with a colored edge.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Card {
    pub tone: Tone,
    /// Beside the title: a cover.
    pub picture: Option<PictureId>,
    pub title: String,
    /// Markdown, a line each.
    pub lines: Vec<String>,
    /// Small, at the bottom.
    pub footer: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tone {
    #[default]
    Plain,
    Good,
    Bad,
}

/// A command that a message answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Asked {
    pub by: User,
    /// Its name, such as "play".
    pub command: String,
}

/// What a message answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    pub id: MessageId,
    /// `None` once that message is removed.
    pub author: Option<User>,
    /// Its start, on one line.
    pub snippet: String,
}

/// Something sent with a message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct File {
    pub id: FileId,
    pub name: String,
    pub size: u64,
    /// For pictures, which show (and move, if they're animated): how big they are, in pixels.
    pub image: Option<(u32, u32)>,
}

/// An emoji under a message, and who put it there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reaction {
    pub emoji: String,
    /// The first first.
    pub by: Vec<UserId>,
}

/// A GIF that can be sent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gif {
    /// The server knows it by this, for a while.
    pub id: String,
    pub title: String,
    /// How big its preview is, in pixels.
    pub width: u32,
    pub height: u32,
}

/// What comes first on a stream that the client opens to send a file. The file's bytes
/// follow, then the stream ends. [`ToClient::Uploaded`] says what became of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Upload {
    /// The client's own number for it.
    pub tag: u32,
    pub name: String,
    pub size: u64,
}

/// What comes first on a stream, sent and read, that the client opens to get something big.
/// What's asked for comes back, then the stream ends; it ends at once if there's no such thing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Fetch {
    File(FileId),
    /// What a GIF that [`ToClient::Gifs`] showed looks like, small.
    GifPreview(String),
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

/// What logs someone in without their password.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Token(pub String);

impl Token {
    /// What the server keeps of it.
    pub fn hash(&self) -> [u8; 32] {
        Sha256::digest(self.0.as_bytes()).into()
    }
}

/// It has no place in a log.
impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Token(…)")
    }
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

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewPassword {
    /// The one that the user has had so far.
    pub old: String,
    pub new: String,
}

/// Without either password.
impl fmt::Debug for NewPassword {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("NewPassword(…)")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToServer {
    /// Makes an account, and logs in to it.
    Register(NewAccount),
    LogIn(Credentials),
    /// Logs in with what [`ToClient::Welcome`] gave last time.
    Resume(Token),
    /// Forgets the token that this client logged in with, or was given.
    LogOut,
    /// Posts a message, with the files that were sent for it, maybe as an answer to another.
    Post {
        channel: ChannelId,
        body: String,
        reply: Option<MessageId>,
        files: Vec<FileId>,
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
    /// For the owner: names the server (see [`clean_server_name`]), or takes its name away.
    RenameServer(String),
    /// For the owner: changes the server's picture, or removes it.
    SetServerIcon(Option<Vec<u8>>),
    /// For the owner: changes the bot's picture, or removes it.
    SetBotPicture(Option<Vec<u8>>),
    /// For the owner: makes someone an admin, or not anymore.
    SetAdmin {
        user: UserId,
        admin: bool,
    },
    /// For admins: takes someone out of their voice channel, the bot too. Not the owner.
    Disconnect(SessionId),
    /// For admins: makes a category, last of them all.
    AddCategory(String),
    /// For admins: makes a text or voice channel, last in its category.
    AddChannel {
        name: String,
        kind: ChannelKind,
        category: Option<CategoryId>,
    },
    RenameCategory(CategoryId, String),
    RenameChannel(ChannelId, String),
    /// For admins: removes a category. Its channels stay, without one.
    RemoveCategory(CategoryId),
    /// For admins: removes a channel, with what was posted there. Not the music channel.
    RemoveChannel(ChannelId),
    /// For admins: puts all categories in this order.
    ArrangeCategories(Vec<CategoryId>),
    /// For admins: puts all channels in this order, each in that category. (The music channel
    /// stays first.)
    ArrangeChannels(Vec<(ChannelId, Option<CategoryId>)>),
    /// Looks for music on Spotify.
    Search(String),
    /// Asks what's in an album or a playlist, or an artist's albums.
    Browse(String),
    /// Has the bot play something, after what's queued or next.
    Enqueue {
        uri: String,
        next: bool,
    },
    Control(Control),
    /// Puts an emoji under a message, or takes it away.
    React {
        message: MessageId,
        emoji: String,
        on: bool,
    },
    /// Removes a message: one's own, or for admins, anyone's.
    Delete(MessageId),
    /// Looks for GIFs; or with no words, asks what's popular.
    FindGifs(String),
    /// Posts a GIF that [`ToClient::Gifs`] showed.
    PostGif {
        channel: ChannelId,
        gif: String,
        reply: Option<MessageId>,
    },
    /// For the owner: renames a bot.
    RenameBot {
        bot: UserId,
        name: String,
    },
    /// This client can control what others share, and understands what [`ToClient`] has from
    /// [`ToClient::Lent`] on. (Older ones don't say so, and aren't told any of it.)
    CanControl,
    /// Lets someone who watches what this client shares control it with their mouse and keyboard
    /// (see [`crate::input`]), instead of whom it let before. Or nobody anymore. That also ends
    /// with their watching, and when something else is shared.
    Lend(Option<(SessionId, Loan)>),
    /// Changes what one of the user's own messages says.
    Edit {
        message: MessageId,
        body: String,
    },
    /// Gives the user another name.
    Rename(String),
    /// For the owner: takes someone off the server. They have to sign up again to come back, with
    /// the name and password they had.
    Kick(UserId),
    /// For the owner: takes someone off the server for good. Or lets them sign up again.
    Ban {
        user: UserId,
        banned: bool,
    },
    /// For the owner: asks who's banned.
    GetBans,
    /// For admins: sets up what the bot plays music with.
    SetUpMusic(SetUpMusic),
    /// Gives the user another password, which [`ToClient::PasswordChanged`] answers. Their other
    /// clients are logged out, and have to log in with it.
    ChangePassword(NewPassword),
    /// The user has seen what's in a text channel, up to this message. (Only from [`MISSED`] on.)
    Seen {
        channel: ChannelId,
        message: MessageId,
    },
}

/// What an admin does for the bot to play music.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SetUpMusic {
    /// Asks for the page where they log in to Spotify: [`ToClient::SpotifyPage`].
    Begin,
    /// They did. That page then goes to [`SPOTIFY_RETURNS`] on their computer, with this.
    Finish { code: String },
    /// An app from Spotify's developer dashboard, to search for more than songs with.
    App { id: String, secret: String },
    /// Forgets the account and the app.
    Forget,
}

/// (Without the code or the secret, which no log should have.)
impl fmt::Debug for SetUpMusic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Begin => "Begin",
            Self::Finish { .. } => "Finish",
            Self::App { .. } => "App",
            Self::Forget => "Forget",
        })
    }
}

/// Where Spotify's log-in page goes once someone logged in: to their own computer, where koeyo
/// listens for it.
pub const SPOTIFY_RETURNS: &str = "http://127.0.0.1:8898/login";

/// How Spotify's log-in pages begin. The app opens no others.
pub const SPOTIFY_PAGES: &str = "https://accounts.spotify.com/authorize?";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToClient {
    /// The client isn't logged in, and may try again.
    Refused(Refusal),
    /// The client is logged in. [`ToClient::Posted`] comes for every message from now on.
    /// So does what happens in voice channels, where these are now.
    Welcome {
        you: User,
        session: SessionId,
        categories: Vec<Category>,
        channels: Vec<Channel>,
        in_voice: Vec<Member>,
        server: ServerInfo,
        commands: Vec<Command>,
        /// Everyone with an account.
        people: Vec<Person>,
        /// The voice channels that have had people in them since a while ago, in
        /// milliseconds. ([`ToClient::Active`] tells of others.)
        active: Vec<(ChannelId, u64)>,
        /// If there's a bot.
        queue: Option<Queue>,
        /// Logs in again, until [`ToServer::LogOut`], or 90 days without it.
        token: Token,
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
    /// Someone has another picture or role now, or has just made an account: this client's
    /// user too.
    Changed(User),
    /// This client's user doesn't get the picture.
    PictureRefused(Refusal),
    /// What [`ToServer::GetPicture`] asked for, if it's still there.
    Picture {
        id: PictureId,
        content: Option<Vec<u8>>,
    },
    /// The owner changed the server.
    Server(ServerInfo),
    /// Someone connected, or isn't connected anymore: their first or last client.
    Online { user: UserId, online: bool },
    /// People are in a voice channel since this many milliseconds, or none are anymore.
    Active {
        channel: ChannelId,
        for_ms: Option<u64>,
    },
    /// Someone took this client out of its voice channel.
    Disconnected { by: User },
    /// What this client asked for wasn't done.
    NotDone(Refusal),
    /// An admin changed the channels: this is how they are now.
    Channels {
        categories: Vec<Category>,
        channels: Vec<Channel>,
    },
    /// What [`ToServer::Search`] found: songs, albums, playlists and artists.
    Found {
        words: String,
        found: Result<Vec<Music>, String>,
    },
    /// What [`ToServer::Browse`] asked for: what it is, and what's in it.
    Browsed {
        uri: String,
        found: Result<(Music, Vec<Music>), String>,
    },
    /// What the bot plays changed.
    Queue(Queue),
    /// What became of a file this client sent.
    Uploaded {
        tag: u32,
        file: Result<File, Refusal>,
    },
    /// The emoji under a message changed.
    Reacted {
        channel: ChannelId,
        message: MessageId,
        reactions: Vec<Reaction>,
    },
    /// A message was removed.
    Deleted {
        channel: ChannelId,
        message: MessageId,
    },
    /// What [`ToServer::FindGifs`] found.
    Gifs {
        words: String,
        found: Result<Vec<Gif>, String>,
    },
    /// Someone lets this client control what they share, or not anymore. (When that ends because
    /// this client doesn't watch it anymore, it knows by itself.)
    Lent {
        sharer: SessionId,
        loan: Option<Loan>,
    },
    /// A message says something else now.
    Edited {
        channel: ChannelId,
        message: MessageId,
        body: String,
        /// Whether it shows that it was edited: not if that was right after it was posted.
        shows: bool,
    },
    /// Which messages show that they were edited, of those in the [`ToClient::History`] that
    /// comes next. (If there are any.)
    WereEdited(Vec<MessageId>),
    /// Someone isn't on the server anymore.
    Gone(UserId),
    /// Who's banned.
    Bans(Vec<User>),
    /// What the bot has to play music with, if there's a bot. Whenever that changes; and
    /// `wanted`, when this client's user asked for what it takes more for.
    MusicSetup { has: MusicSetup, wanted: bool },
    /// Where to log in to Spotify: it begins with [`SPOTIFY_PAGES`].
    SpotifyPage(String),
    /// What became of [`SetUpMusic::Finish`] or [`SetUpMusic::App`]: what went wrong, if it did.
    MusicSetUp(Result<(), String>),
    /// What became of [`ToServer::ChangePassword`].
    PasswordChanged(Result<(), Refusal>),
    /// For a client that shares: packets of up to so many bytes get to everyone who watches, as
    /// [`crate::datagram::Kind::Tight`]. With 0, someone doesn't take those. It comes before the
    /// first [`ToClient::Watched`], and whenever it changes. (Only from [`TIGHT`] on.)
    Room(u16),
    /// The text channels with messages that the user hasn't seen, right after
    /// [`ToClient::Welcome`], even if there are none. (Only from [`MISSED`] on.)
    Missed(Vec<Missed>),
    /// The user has seen what's in a text channel up to this message, with another client of
    /// theirs. (Only from [`MISSED`] on.)
    Seen {
        channel: ChannelId,
        message: MessageId,
    },
}

/// A text channel with messages that the user hasn't seen.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Missed {
    pub channel: ChannelId,
    /// The last one they've seen, or 0.
    pub seen: MessageId,
    /// Those that may call them: that have `@` and their name in them, oldest first. (Not all, if
    /// there are more than [`MOST_MISSED`] in all channels.)
    pub calls: Vec<Call>,
}

/// What it takes of a message to tell whether it calls someone, and to say so.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Call {
    pub message: MessageId,
    pub author: UserId,
    pub body: String,
}

/// What the bot has to play music with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MusicSetup {
    /// A Spotify account, which it takes for anything.
    pub account: bool,
    /// An app, which it takes to search for albums, playlists and artists.
    pub app: bool,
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
    #[error("You aren't allowed to do that.")]
    NotAllowed,
    #[error("They aren't in a voice channel anymore.")]
    NotInVoice,
    #[error("Channels and categories have names of 1 to {MAX_CHANNEL_NAME} characters.")]
    BadChannelName,
    #[error("Files have up to {} MB.", MAX_FILE / 1024 / 1024)]
    TooBig,
    #[error("That message isn't there anymore.")]
    NoSuchMessage,
    #[error("GIFs aren't set up on this server.")]
    NoGifs,
    #[error("That couldn't be sent: try again.")]
    NotSent,
    #[error("A message has up to {MAX_REACTIONS} kinds of reactions.")]
    TooManyReactions,
    #[error("Their koeyo is too old to control yours: it takes an update.")]
    CannotControl,
    /// (Only for [`ToClient::PasswordChanged`]: older clients don't know it.)
    #[error("That isn't the password you have now.")]
    WrongPassword,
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
    let body = clean_body_or_none(typed);
    match (1..=MAX_BODY).contains(&body.chars().count()) {
        true => Ok(body),
        false => Err(Refusal::BadBody),
    }
}

/// The message to post with files, which may be empty.
pub fn clean_body_or_none(typed: &str) -> String {
    let keep = |c: &char| !c.is_control() || matches!(c, '\n' | '\t');
    let body: String = typed.chars().filter(keep).collect();
    body.trim().to_owned()
}

/// A file's name, without anything that would be a folder, nor control characters.
pub fn clean_file_name(typed: &str) -> String {
    let name = typed.rsplit(['/', '\\']).next().unwrap_or_default();
    let fine = |c: &char| !c.is_control() && !matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|');
    let name: String = name.chars().filter(fine).collect();
    let name = one_line(name.trim_matches(['.', ' ']), MAX_FILE_NAME);
    if name.is_empty() { "file".into() } else { name }
}

/// What a reply shows of a message.
pub fn snippet(body: &str) -> String {
    one_line(body, SNIPPET)
}

/// An emoji to react with: one short thing, without letters or digits that would make it a word.
pub fn check_emoji(emoji: &str) -> bool {
    let wordy = |c: char| c.is_alphanumeric() && !matches!(c, '©' | '®');
    !emoji.is_empty()
        && emoji.len() <= MAX_EMOJI
        && !emoji
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || (c.is_ascii() && wordy(c)))
}

/// The title to show for what's shared: one short line.
pub fn clean_title(title: &str) -> String {
    one_line(title, MAX_TITLE)
}

/// The server's name as typed, if there's anything to it.
pub fn clean_server_name(typed: &str) -> Option<String> {
    Some(one_line(typed, MAX_SERVER_NAME)).filter(|name| !name.is_empty())
}

/// A channel's or a category's name as typed.
pub fn clean_channel_name(typed: &str) -> Result<String, Refusal> {
    Some(one_line(typed, MAX_CHANNEL_NAME))
        .filter(|name| !name.is_empty())
        .ok_or(Refusal::BadChannelName)
}

/// What's searched for, as typed.
pub fn clean_search(typed: &str) -> Option<String> {
    Some(one_line(typed, MAX_SEARCH)).filter(|words| !words.is_empty())
}

/// Words, with one space between them, up to so many characters.
pub fn one_line(text: &str, most: usize) -> String {
    let words = text.split(|c: char| c.is_control() || c.is_whitespace());
    let words: Vec<_> = words.filter(|word| !word.is_empty()).collect();
    let line: String = words.join(" ").chars().take(most).collect();
    line.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_are_one_short_line() {
        assert_eq!(clean_title(" a\n\0 b\u{a0}c\t"), "a b c");
        assert_eq!(clean_title(&"é".repeat(100)), "é".repeat(MAX_TITLE));
        assert_eq!(clean_server_name("  The\n Den "), Some("The Den".into()));
        assert_eq!(clean_server_name(" \t\0"), None);
        let long = format!("{} b", "a".repeat(MAX_SERVER_NAME - 1));
        assert_eq!(
            clean_server_name(&long),
            Some("a".repeat(MAX_SERVER_NAME - 1))
        );
    }

    #[test]
    fn file_names_stay_names() {
        assert_eq!(
            clean_file_name("C:\\Users\\zoe\\Desktop\\cat.png"),
            "cat.png"
        );
        assert_eq!(clean_file_name("../../etc/passwd"), "passwd");
        assert_eq!(clean_file_name("  .hidden. "), "hidden");
        assert_eq!(clean_file_name("a<b>:c?.txt"), "abc.txt");
        assert_eq!(clean_file_name(""), "file");
        assert_eq!(clean_file_name("..."), "file");
        assert_eq!(
            clean_file_name(&"x".repeat(500)).chars().count(),
            MAX_FILE_NAME
        );
    }

    #[test]
    fn emoji_are_not_words() {
        for emoji in ["👍", "❤️", "😂", "🏳️‍🌈", "👍🏽", "©", "#️⃣", "🇫🇷"]
        {
            assert!(check_emoji(emoji), "{emoji}");
        }
        for not in ["", "lol", "a", "1", "👍 👍", "\n", &"😂".repeat(11)] {
            assert!(!check_emoji(not), "{not:?}");
        }
    }

    #[test]
    fn bodies_with_files_may_be_empty() {
        assert_eq!(clean_body_or_none("  \u{0} "), "");
        assert_eq!(clean_body(" "), Err(Refusal::BadBody));
        assert_eq!(snippet("one\ntwo   three"), "one two three");
    }

    #[test]
    fn roles_go_up() {
        assert!(Role::Member < Role::Admin && Role::Admin < Role::Owner);
        assert_eq!(Role::default(), Role::Member);
    }

    #[test]
    fn pictures() {
        for start in [
            &b"\xff\xd8\xff\xe0"[..],
            b"\x89PNG\r\n\x1a\n",
            b"RIFF\0\0\0\0WEBPVP8 ",
        ] {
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
        let change = ToServer::ChangePassword(NewPassword {
            old: "hunter22".into(),
            new: "hunter23".into(),
        });
        assert_eq!(format!("{change:?}"), "ChangePassword(NewPassword(…))");
    }
}
