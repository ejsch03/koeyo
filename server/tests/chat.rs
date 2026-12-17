//! Clients against a server, over QUIC. Each test gets a database of its own, made on the
//! PostgreSQL server that `DATABASE_URL` tells:
//! `DATABASE_URL=postgres://... cargo test -p koeyo-server`

use bytes::Bytes;
use koeyo_common::{
    datagram::{self, Kind},
    net::{self, Identity},
    proto::*,
    video::{Header, Missing, Packetizer, Report},
    voice::Packet,
    wire::{self, MAX_TO_CLIENT, Reader},
};
use koeyo_server::{
    Bot, Db, Options, Server,
    music::{Finding, Found, Library, RATE, Sample, Song, Sorry, Tape},
};
use quinn::{Connection, ConnectionError, Endpoint, SendStream};
use sqlx::PgPool;
use std::{
    net::{Ipv4Addr, SocketAddr},
    time::Duration,
};
use tokio::time::timeout;

const PASSWORD: &str = "correct horse";
const SIGN_UP_PASSWORD: &str = "open sesame";

async fn start(pool: PgPool) -> SocketAddr {
    start_with(pool, Some(SIGN_UP_PASSWORD)).await
}

async fn start_with(pool: PgPool, sign_up_password: Option<&str>) -> SocketAddr {
    let identity = Identity::generate().unwrap();
    let endpoint = net::listen((Ipv4Addr::LOCALHOST, 0).into(), identity).unwrap();
    let addr = endpoint.local_addr().unwrap();
    let options = Options {
        sign_up_password: sign_up_password.map(Into::into),
        ..Options::default()
    };
    let server = Server::new(endpoint, Db::from(pool), options).await.unwrap();
    tokio::spawn(async move { server.run().await });
    addr
}

struct Client {
    /// Who it is in voice channels, once it's welcome.
    session: SessionId,
    connection: Connection,
    outbox: SendStream,
    inbox: Reader<ToClient>,
    _endpoint: Endpoint,
}

impl Client {
    async fn connect(addr: SocketAddr) -> Self {
        let endpoint = net::client().unwrap();
        let (connection, _) = net::connect(&endpoint, addr).await.unwrap();
        let (outbox, inbox) = connection.open_bi().await.unwrap();
        Self {
            session: SessionId::default(),
            connection,
            outbox,
            inbox: Reader::new(inbox, MAX_TO_CLIENT),
            _endpoint: endpoint,
        }
    }

    /// With a new account.
    async fn join(addr: SocketAddr, name: &str) -> (Self, User, Vec<Channel>) {
        let mut client = Self::connect(addr).await;
        match client.ask(register(name, PASSWORD)).await {
            ToClient::Welcome {
                you,
                session,
                channels,
                ..
            } => {
                client.session = session;
                (client, you, channels)
            }
            other => panic!("{other:?}"),
        }
    }

    async fn tell(&mut self, message: ToServer) {
        self.outbox
            .write_chunk(wire::encode(&message))
            .await
            .unwrap();
    }

    async fn hear(&mut self) -> ToClient {
        let heard = timeout(Duration::from_secs(10), self.inbox.next()).await;
        heard.expect("nothing came").unwrap().expect("it ended")
    }

    async fn ask(&mut self, message: ToServer) -> ToClient {
        self.tell(message).await;
        self.hear().await
    }

    async fn history(
        &mut self,
        channel: ChannelId,
        before: Option<MessageId>,
    ) -> (Vec<Message>, bool) {
        match self.ask(ToServer::History { channel, before }).await {
            ToClient::History { messages, more, .. } => (messages, more),
            other => panic!("{other:?}"),
        }
    }

    /// Enters a voice channel.
    async fn enter(&mut self, channel: ChannelId, state: VoiceState) {
        let session = self.session;
        self.tell(ToServer::Join { channel, state }).await;
        self.sees(session, Some((channel, state))).await;
    }

    /// Waits until a client is there, or isn't in a voice channel anymore.
    async fn sees(&mut self, session: SessionId, there: Option<(ChannelId, VoiceState)>) {
        loop {
            let now = match self.hear().await {
                ToClient::InVoice(m) if m.session == session => Some((m.channel, m.state)),
                ToClient::OutOfVoice(left) if left == session => None,
                _ => continue,
            };
            if now == there {
                return;
            }
        }
    }

    /// What someone in a voice channel shares, once there's news of them.
    async fn sees_shared(&mut self, session: SessionId) -> Option<Sharing> {
        loop {
            if let ToClient::InVoice(member) = self.hear().await
                && member.session == session
            {
                return member.sharing;
            }
        }
    }

    fn say(&self, words: &'static str) {
        let opus = words.into();
        let packet = Packet {
            time: 7,
            last: false,
            held: false,
            opus,
        };
        self.send(packet.encode(self.session));
    }

    fn send(&self, datagram: Bytes) {
        self.connection.send_datagram(datagram).unwrap();
    }

    /// The next datagram that comes.
    async fn datagram(&self) -> (Kind, SessionId, Bytes) {
        let came = timeout(Duration::from_secs(10), self.connection.read_datagram()).await;
        datagram::open(&came.expect("nothing came").unwrap()).unwrap()
    }

    /// What someone says.
    async fn hears(&self) -> (SessionId, String) {
        let (kind, from, content) = self.datagram().await;
        assert_eq!(kind, Kind::Voice);
        let packet = Packet::decode(&content).unwrap();
        (from, String::from_utf8(packet.opus.to_vec()).unwrap())
    }

    /// Why the server ends the connection.
    async fn end(&self) -> String {
        let ended = timeout(Duration::from_secs(10), self.connection.closed()).await;
        match ended.expect("it goes on") {
            ConnectionError::ApplicationClosed(close) => {
                String::from_utf8_lossy(&close.reason).into_owned()
            }
            other => panic!("{other}"),
        }
    }
}

fn login(name: &str, password: &str) -> Credentials {
    Credentials {
        name: name.into(),
        password: password.into(),
    }
}

fn register(name: &str, password: &str) -> ToServer {
    register_with(name, password, SIGN_UP_PASSWORD)
}

fn register_with(name: &str, password: &str, sign_up_password: &str) -> ToServer {
    ToServer::Register(NewAccount {
        credentials: login(name, password),
        sign_up_password: sign_up_password.into(),
    })
}

fn post(channel: ChannelId, body: &str) -> ToServer {
    let body = body.to_owned();
    ToServer::Post { channel, body }
}

#[sqlx::test]
async fn everyone_gets_what_is_posted(pool: PgPool) {
    let addr = start(pool).await;
    let (mut zoe, zoe_user, channels) = Client::join(addr, "zoe").await;
    let (mut max, _, _) = Client::join(addr, "max").await;
    let names: Vec<_> = channels.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["general", "random", "Lounge", "Games"]);

    let general = channels[0].id;
    let ToClient::Posted(message) = zoe.ask(post(general, "  *hi* \n")).await else {
        panic!("not posted")
    };
    assert_eq!(
        (&message.author, message.body.as_str()),
        (&zoe_user, "*hi*")
    );
    assert_eq!(max.hear().await, ToClient::Posted(message.clone()));

    // It's there later, and only where it was posted.
    assert_eq!(max.history(general, None).await, (vec![message], false));
    assert_eq!(max.history(channels[1].id, None).await, (vec![], false));
}

#[sqlx::test]
async fn logging_in_takes_the_right_password(pool: PgPool) {
    let addr = start(pool).await;
    let (_, zoe, _) = Client::join(addr, "Zoe").await;

    let mut client = Client::connect(addr).await;
    for (message, why) in [
        (
            ToServer::LogIn(login("zoe", "wrong horse")),
            Refusal::WrongLogin,
        ),
        (
            ToServer::LogIn(login("nobody", PASSWORD)),
            Refusal::WrongLogin,
        ),
        (ToServer::LogIn(login("", "")), Refusal::WrongLogin),
        (register("zOE", PASSWORD), Refusal::NameTaken),
        (register("max", "short"), Refusal::BadPassword),
        (register("m x", PASSWORD), Refusal::BadName),
    ] {
        assert_eq!(
            client.ask(message.clone()).await,
            ToClient::Refused(why),
            "{message:?}"
        );
    }
    match client.ask(ToServer::LogIn(login("zoe", PASSWORD))).await {
        ToClient::Welcome { you, .. } => assert_eq!(you, zoe),
        other => panic!("{other:?}"),
    }
}

#[sqlx::test]
async fn accounts_take_the_sign_up_password(pool: PgPool) {
    let addr = start(pool).await;
    Client::join(addr, "zoe").await;
    let mut client = Client::connect(addr).await;
    let wrong = ToClient::Refused(Refusal::WrongSignUpPassword);
    for guess in ["", "open", "Open Sesame", "open sesame!"] {
        let message = register_with("max", PASSWORD, guess);
        assert_eq!(client.ask(message).await, wrong, "{guess:?}");
    }
    // It doesn't tell who has an account, and guessing runs out.
    let message = register_with("zoe", PASSWORD, "sesame");
    assert_eq!(client.ask(message.clone()).await, wrong);
    for _ in 0..4 {
        client.ask(message.clone()).await;
    }
    let refused = ToClient::Refused(Refusal::TooManyAttempts);
    assert_eq!(client.ask(register("max", PASSWORD)).await, refused);
}

#[sqlx::test]
async fn without_a_sign_up_password_nobody_signs_up(pool: PgPool) {
    Client::join(start(pool.clone()).await, "zoe").await;
    for none in [None, Some(""), Some("  ")] {
        let mut client = Client::connect(start_with(pool.clone(), none).await).await;
        let refused = ToClient::Refused(Refusal::NoSignUps);
        for guess in ["", "  ", SIGN_UP_PASSWORD] {
            let message = register_with("max", PASSWORD, guess);
            assert_eq!(client.ask(message).await, refused, "{none:?}, {guess:?}");
        }
        // Those who have an account still get in.
        let welcome = client.ask(ToServer::LogIn(login("zoe", PASSWORD))).await;
        assert!(matches!(welcome, ToClient::Welcome { .. }), "{welcome:?}");
    }
}

#[sqlx::test]
async fn guessing_passwords_runs_out(pool: PgPool) {
    let addr = start(pool).await;
    Client::join(addr, "zoe").await;
    let mut client = Client::connect(addr).await;
    let mut wrong = 0;
    while client
        .ask(ToServer::LogIn(login("zoe", "wrong horse")))
        .await
        == ToClient::Refused(Refusal::WrongLogin)
    {
        wrong += 1;
    }
    assert_eq!(wrong, 9, "ten attempts, one of which made the account");
    // Nor does a new connection help, or the right password.
    let mut again = Client::connect(addr).await;
    let refused = ToClient::Refused(Refusal::TooManyAttempts);
    assert_eq!(
        again.ask(ToServer::LogIn(login("zoe", PASSWORD))).await,
        refused
    );
}

#[sqlx::test]
async fn history_comes_in_pages(pool: PgPool) {
    let addr = start(pool).await;
    let (mut zoe, _, channels) = Client::join(addr, "zoe").await;
    let general = channels[0].id;
    for i in 0..120 {
        zoe.ask(post(general, &i.to_string())).await;
    }
    let (mut before, mut got) = (None, Vec::new());
    for (expected, expected_more) in [(50, true), (50, true), (20, false)] {
        let (page, more) = zoe.history(general, before).await;
        assert_eq!((page.len(), more), (expected, expected_more));
        before = Some(page[0].id);
        got.splice(0..0, page.into_iter().map(|m| m.body));
    }
    let all: Vec<_> = (0..120).map(|i| i.to_string()).collect();
    assert_eq!(got, all);
}

#[sqlx::test]
async fn what_cannot_be_posted_comes_back(pool: PgPool) {
    let addr = start(pool).await;
    let (mut zoe, _, channels) = Client::join(addr, "zoe").await;
    let long = "x".repeat(MAX_BODY + 1);
    for (channel, body, why) in [
        (ChannelId(99), "hi", Refusal::NoSuchChannel),
        (channels[0].id, " \0 ", Refusal::BadBody),
        (channels[0].id, &long, Refusal::BadBody),
    ] {
        let body = body.to_owned();
        let expected = ToClient::NotPosted {
            channel,
            body: body.clone(),
            why,
        };
        assert_eq!(zoe.ask(ToServer::Post { channel, body }).await, expected);
    }
}

#[sqlx::test]
async fn nonsense_ends_only_its_own_connection(pool: PgPool) {
    let addr = start(pool).await;
    let (mut zoe, _, channels) = Client::join(addr, "zoe").await;

    let mut early = Client::connect(addr).await;
    early.tell(post(channels[0].id, "hi")).await;
    assert_eq!(early.end().await, "log in first");

    for bytes in [&[0xff; 64][..], &[1, 0, 0, 0, 99], &[2, 0, 0, 0, 0, 0xff]] {
        let mut client = Client::connect(addr).await;
        client.outbox.write_all(bytes).await.unwrap();
        assert!(client.end().await.starts_with("a message "));
    }

    let posted = zoe.ask(post(channels[0].id, "still here")).await;
    assert!(matches!(posted, ToClient::Posted(_)), "{posted:?}");
}

#[sqlx::test]
async fn those_in_a_voice_channel_hear_each_other(pool: PgPool) {
    let open = VoiceState::default();
    let deaf = VoiceState {
        muted: true,
        deafened: true,
    };
    let addr = start(pool).await;
    let (mut zoe, zoe_user, channels) = Client::join(addr, "zoe").await;
    let voice = channels.iter().filter(|c| c.kind == ChannelKind::Voice);
    let voice: Vec<_> = voice.map(|c| c.id).collect();
    let (lounge, games) = (voice[0], voice[1]);
    zoe.enter(lounge, open).await;

    // Those who come later see who's there.
    let mut max = Client::connect(addr).await;
    match max.ask(register("max", PASSWORD)).await {
        ToClient::Welcome {
            session, in_voice, ..
        } => {
            max.session = session;
            let expected = Member {
                session: zoe.session,
                user: zoe_user,
                channel: lounge,
                state: open,
                sharing: None,
                playing: None,
            };
            assert_eq!(in_voice, [expected]);
        }
        other => panic!("{other:?}"),
    }

    // Max only hears what's said in the same channel.
    zoe.say("one");
    max.enter(games, open).await;
    zoe.sees(max.session, Some((games, open))).await;
    zoe.say("two");
    max.enter(lounge, open).await;
    zoe.sees(max.session, Some((lounge, open))).await;
    zoe.say("three");
    assert_eq!(max.hears().await, (zoe.session, "three".into()));
    max.say("four");
    assert_eq!(zoe.hears().await, (max.session, "four".into()));

    // Ada neither hears anyone nor is heard, until she wants to.
    let (mut ada, _, _) = Client::join(addr, "ada").await;
    ada.enter(lounge, deaf).await;
    max.say("five");
    assert_eq!(zoe.hears().await, (max.session, "five".into()));
    ada.say("six");
    // (It's on its way while this may overtake it.)
    tokio::time::sleep(Duration::from_millis(100)).await;
    ada.tell(ToServer::SetVoiceState(open)).await;
    ada.sees(ada.session, Some((lounge, open))).await;
    ada.say("seven");
    assert_eq!(max.hears().await, (ada.session, "seven".into()));
    max.say("eight");
    assert_eq!(ada.hears().await, (max.session, "eight".into()));

    // Leaving, and losing the connection.
    max.tell(ToServer::Leave).await;
    ada.sees(max.session, None).await;
    let gone = zoe.session;
    drop(zoe);
    ada.sees(gone, None).await;
}

/// A small picture, as the packet it fits in.
fn picture(from: SessionId, rendition: u8, frame: u32, depth: u8) -> Bytes {
    let mut packetizer = Packetizer::new(from);
    packetizer.start(Header {
        rendition,
        frame,
        depth,
        ..Default::default()
    });
    let mut packet = None;
    let mut send = |made| packet = Some(made);
    packetizer.finish(b"picture", |_| 0, &mut send).unwrap();
    packet.unwrap()
}

#[sqlx::test]
async fn others_in_the_channel_watch_what_is_shared(pool: PgPool) {
    let state = VoiceState::default();
    let addr = start(pool).await;
    let (mut zoe, _, channels) = Client::join(addr, "zoe").await;
    let (mut max, _, _) = Client::join(addr, "max").await;
    let (mut ada, _, _) = Client::join(addr, "ada").await;
    let (lounge, games) = (channels[2].id, channels[3].id);
    // Nothing is shared outside of voice channels.
    let sharing = |title: &str| Sharing {
        title: title.into(),
        sound: true,
    };
    zoe.tell(ToServer::Share(sharing("too early"))).await;
    for (client, channel) in [(&mut zoe, lounge), (&mut max, lounge), (&mut ada, games)] {
        client.enter(channel, state).await;
    }
    zoe.sees(ada.session, Some((games, state))).await;

    zoe.tell(ToServer::Share(sharing(" a\ngame "))).await;
    let sharer = zoe.session;
    for client in [&mut zoe, &mut max, &mut ada] {
        while client.sees_shared(sharer).await != Some(sharing("a game")) {}
    }

    // Who isn't in the channel can't watch it.
    let mut wishes = Wishes::default();
    ada.tell(ToServer::Watch { sharer, wishes }).await;
    ada.tell(ToServer::Post {
        channel: channels[0].id,
        body: "done".into(),
    })
    .await;
    let done = zoe.hear().await;
    assert!(matches!(done, ToClient::Posted(_)), "{done:?}");
    for sound in [false, true] {
        wishes.sound = sound;
        max.tell(ToServer::Watch { sharer, wishes }).await;
        let viewer = max.session;
        assert_eq!(zoe.hear().await, ToClient::Watched { viewer, wishes });
    }

    // Max gets what Zoe gives, from a keyframe on, and Ada gets nothing.
    let give = |rendition| ToServer::Give {
        viewer: max.session,
        rendition,
    };
    zoe.tell(give(3)).await;
    zoe.send(picture(sharer, 3, 0, 1));
    zoe.send(picture(max.session, 3, 1, 0)); // which isn't who she is
    zoe.send(picture(sharer, 3, 2, 0));
    let (kind, from, mut content) = max.datagram().await;
    assert_eq!((kind, from), (Kind::Video, sharer));
    let header = Header::take(&mut content).unwrap();
    assert_eq!((header.rendition, header.frame), (3, 2));
    let sound = datagram::encode(Kind::Sound, sharer, &1u8);
    zoe.send(sound.clone());
    assert_eq!(max.datagram().await.0, Kind::Sound);

    // What Max tells of it gets to Zoe, and what's missing is sent again.
    let missing = |frame| Missing {
        of: sharer,
        rendition: 3,
        frame,
        gaps: vec![(0, 0)],
    };
    for frame in [2, 7] {
        max.send(datagram::encode(
            Kind::Missing,
            max.session,
            &missing(frame),
        ));
    }
    let (_, _, mut content) = max.datagram().await;
    let header = Header::take(&mut content).unwrap();
    assert!(header.resent && header.frame == 2);
    loop {
        // (She's asked for the first ones, which the server never got, too.)
        let (kind, _, content) = zoe.datagram().await;
        assert_eq!(kind, Kind::Missing);
        if datagram::decode(&content) == Some(missing(7)) {
            break;
        }
    }
    let report = Report {
        to: sharer,
        keyframe: true,
        ..Default::default()
    };
    ada.send(datagram::encode(Kind::Report, ada.session, &report));
    max.send(datagram::encode(Kind::Report, max.session, &report));
    let (kind, from, content) = zoe.datagram().await;
    assert_eq!((kind, from), (Kind::Report, max.session));
    assert_eq!(datagram::decode(&content), Some(report));

    // Max goes on with something else that Zoe shares, until he leaves the channel.
    zoe.tell(ToServer::Share(sharing("a film"))).await;
    while zoe.sees_shared(sharer).await != Some(sharing("a film")) {}
    zoe.send(sound.clone());
    assert_eq!(max.datagram().await.0, Kind::Sound);
    max.enter(games, state).await;
    while zoe.hear().await != ToClient::Unwatched(max.session) {}

    // It ends for whoever watches, and later ones don't hear of it.
    max.enter(lounge, state).await;
    max.tell(ToServer::Watch { sharer, wishes }).await;
    while !matches!(zoe.hear().await, ToClient::Watched { .. }) {}
    zoe.tell(ToServer::StopSharing).await;
    while max.sees_shared(sharer).await.is_some() {}
    zoe.send(sound);
    zoe.say("over");
    assert_eq!(max.hears().await, (zoe.session, "over".into()));
    let mut eve = Client::connect(addr).await;
    match eve.ask(register("eve", PASSWORD)).await {
        ToClient::Welcome { in_voice, .. } => {
            assert!(in_voice.iter().all(|member| member.sharing.is_none()));
        }
        other => panic!("{other:?}"),
    }
}

#[sqlx::test]
async fn channels_are_for_text_or_for_voice(pool: PgPool) {
    let addr = start(pool).await;
    let (mut zoe, _, channels) = Client::join(addr, "zoe").await;
    let (text, voice) = (channels[0].id, channels[2].id);
    let state = VoiceState::default();
    for channel in [text, ChannelId(99)] {
        assert_eq!(
            zoe.ask(ToServer::Join { channel, state }).await,
            ToClient::NotJoined(Refusal::NoSuchChannel)
        );
    }
    match zoe.ask(post(voice, "hi")).await {
        ToClient::NotPosted { why, .. } => assert_eq!(why, Refusal::NoSuchChannel),
        other => panic!("{other:?}"),
    }
}

/// A picture as far as the server can tell: it starts like a PNG.
fn png(fill: u8, len: usize) -> Vec<u8> {
    let mut picture = b"\x89PNG\r\n\x1a\n".to_vec();
    picture.resize(len, fill);
    picture
}

#[sqlx::test]
async fn everyone_sees_who_has_which_picture(pool: PgPool) {
    let identity = Identity::generate().unwrap();
    let endpoint = net::listen((Ipv4Addr::LOCALHOST, 0).into(), identity).unwrap();
    let addr = endpoint.local_addr().unwrap();
    let icon = png(1, 1000);
    let options = Options {
        sign_up_password: Some(SIGN_UP_PASSWORD.into()),
        icon: Some(icon.clone()),
        ..Options::default()
    };
    let server = Server::new(endpoint, Db::from(pool), options).await.unwrap();
    tokio::spawn(async move { server.run().await });

    let (mut zoe, me, channels) = Client::join(addr, "zoe").await;
    assert_eq!(me.picture, None);
    let mut max = Client::connect(addr).await;
    let icon_id = match max.ask(register("max", PASSWORD)).await {
        ToClient::Welcome { icon, commands, .. } => {
            assert!(commands.is_empty(), "there's no bot");
            icon.unwrap()
        }
        other => panic!("{other:?}"),
    };
    let content = Some(icon.clone());
    assert_eq!(
        max.ask(ToServer::GetPicture(icon_id)).await,
        ToClient::Picture { id: icon_id, content }
    );

    // Pictures that can't be one, or that are too large, are refused.
    for nonsense in [b"<svg>".to_vec(), png(2, MAX_PICTURE + 1)] {
        assert_eq!(
            zoe.ask(ToServer::SetPicture(Some(nonsense))).await,
            ToClient::PictureRefused(Refusal::BadPicture)
        );
    }
    let picture = png(3, MAX_PICTURE);
    let id = PictureId::of(&picture);
    zoe.tell(ToServer::SetPicture(Some(picture.clone()))).await;
    let changed = User {
        picture: Some(id),
        ..me.clone()
    };
    for client in [&mut zoe, &mut max] {
        assert_eq!(client.hear().await, ToClient::Changed(changed.clone()));
    }
    let content = Some(picture);
    assert_eq!(
        max.ask(ToServer::GetPicture(id)).await,
        ToClient::Picture { id, content }
    );

    // It's theirs from now on, wherever they are.
    let lounge = channels[2].id;
    zoe.enter(lounge, VoiceState::default()).await;
    max.sees(zoe.session, Some((lounge, VoiceState::default()))).await;
    zoe.ask(post(channels[0].id, "hi")).await;
    assert!(matches!(max.hear().await, ToClient::Posted(_)));
    let (messages, _) = max.history(channels[0].id, None).await;
    assert_eq!(messages[0].author.picture, Some(id));
    let mut again = Client::connect(addr).await;
    match again.ask(ToServer::LogIn(login("zoe", PASSWORD))).await {
        ToClient::Welcome { you, in_voice, .. } => {
            assert_eq!(you.picture, Some(id));
            assert_eq!(in_voice[0].user.picture, Some(id));
        }
        other => panic!("{other:?}"),
    }

    // Until it's taken away.
    zoe.tell(ToServer::SetPicture(None)).await;
    loop {
        if let ToClient::Changed(user) = max.hear().await {
            assert_eq!(user, me);
            break;
        }
    }
    let content = None;
    assert_eq!(
        max.ask(ToServer::GetPicture(id)).await,
        ToClient::Picture { id, content }
    );
}

/// Songs that are a tone, a second long for each letter of their names. "broken" isn't
/// available.
struct Tones;

impl Library for Tones {
    fn find<'a>(&'a self, what: &'a str) -> Finding<'a> {
        Box::pin(async move {
            if what == "nothing" {
                return Err(Sorry("I found nothing like that.".into()));
            }
            let song = |title: &str| Song {
                id: title.into(),
                title: title.into(),
                artist: Some("Tones".into()),
                length: Duration::from_secs(title.len() as u64),
                link: None,
            };
            Ok(Found {
                songs: what.split(',').map(song).collect(),
                title: what.contains(',').then(|| "Mix".into()),
            })
        })
    }

    fn load(&self, song: &Song) -> Tape {
        let tape = Tape::new();
        if song.title == "broken" {
            tape.end();
        } else {
            let seconds = song.title.len();
            let tone = (0..seconds * RATE).map(|i| {
                let value = (i as f32 * 440.0 / RATE as f32 * std::f32::consts::TAU).sin();
                [value * 0.5; 2]
            });
            let writer = tape.clone();
            let samples: Vec<Sample> = tone.collect();
            std::thread::spawn(move || {
                writer.write(&samples);
                writer.end();
            });
        }
        tape
    }
}

/// The next message that the bot posts.
async fn bot_says(client: &mut Client) -> String {
    loop {
        if let ToClient::Posted(message) = client.hear().await
            && message.author.bot
        {
            return message.body;
        }
    }
}

#[sqlx::test]
async fn the_bot_plays_what_it_is_told_to(pool: PgPool) {
    let identity = Identity::generate().unwrap();
    let endpoint = net::listen((Ipv4Addr::LOCALHOST, 0).into(), identity).unwrap();
    let addr = endpoint.local_addr().unwrap();
    let options = Options {
        sign_up_password: Some(SIGN_UP_PASSWORD.into()),
        bot: Some(Bot {
            name: "kun-bot".into(),
            library: std::sync::Arc::new(Tones),
        }),
        ..Options::default()
    };
    let server = Server::new(endpoint, Db::from(pool), options).await.unwrap();
    tokio::spawn(async move { server.run().await });

    let mut zoe = Client::connect(addr).await;
    let channels = match zoe.ask(register("zoe", PASSWORD)).await {
        ToClient::Welcome {
            session,
            channels,
            commands,
            ..
        } => {
            zoe.session = session;
            let names: Vec<_> = commands.iter().map(|c| c.name.as_str()).collect();
            assert!(names.contains(&"play") && names.contains(&"skip"), "{names:?}");
            channels
        }
        other => panic!("{other:?}"),
    };
    let (general, lounge) = (channels[0].id, channels[2].id);
    // Nobody can be the bot.
    let mut eve = Client::connect(addr).await;
    for asked in [register("kun-bot", PASSWORD), ToServer::LogIn(login("kun-bot", ""))] {
        assert!(matches!(eve.ask(asked).await, ToClient::Refused(_)));
    }

    zoe.tell(post(general, "/play abc")).await;
    let said = bot_says(&mut zoe).await;
    assert!(said.starts_with("Join a voice channel first"), "{said}");
    zoe.enter(lounge, VoiceState::default()).await;
    zoe.tell(post(general, "s.PLAY abc")).await;
    // It comes, and says so.
    let (mut bot, mut said) = (None, None);
    while bot.is_none() || said.is_none() {
        match zoe.hear().await {
            ToClient::InVoice(member) if member.user.bot => bot = Some(member),
            ToClient::Posted(message) if message.author.bot => said = Some(message.body),
            _ => {}
        }
    }
    let bot = bot.unwrap();
    assert_eq!(said.unwrap(), "Playing **abc** by Tones (0:03).");
    assert_eq!(bot.channel, lounge);
    assert_eq!(bot.playing.as_deref(), Some("abc · Tones"));
    // There's music, in stereo, every 10 ms.
    let started = std::time::Instant::now();
    let mut decoder = ropus::Decoder::new(48_000, ropus::Channels::Stereo).unwrap();
    let mut loudest = 0.0f32;
    for _ in 0..100 {
        let (kind, from, content) = zoe.datagram().await;
        assert_eq!((kind, from), (Kind::Music, bot.session));
        let packet = koeyo_common::sound::Packet::decode(&content).unwrap();
        let mut out = [0.0; 960];
        let decoded = decoder.decode_float(&packet.opus, &mut out, ropus::DecodeMode::Normal);
        assert_eq!(decoded, Ok(480));
        loudest = out.iter().fold(loudest, |m, s| m.max(s.abs()));
    }
    let took = started.elapsed();
    assert!(took > Duration::from_millis(900) && took < Duration::from_millis(1500), "{took:?}");
    // (It fades in over 1.5 s, to half as loud as a song is.)
    assert!(loudest > 0.08, "{loudest}");

    zoe.tell(post(general, "/play nothing")).await;
    assert_eq!(bot_says(&mut zoe).await, "I found nothing like that.");
    zoe.tell(post(general, "/playnext x,broken")).await;
    assert_eq!(bot_says(&mut zoe).await, "Up next: 2 songs of **Mix**.");
    zoe.tell(post(general, "/q")).await;
    let queue = bot_says(&mut zoe).await;
    assert_eq!(queue, "Now: **abc** by Tones (0:03)\n\n1. **x** by Tones (0:01)\n2. **broken** by Tones (0:06)");
    zoe.tell(post(general, "/skip")).await;
    assert_eq!(bot_says(&mut zoe).await, "Skipped **abc** by Tones (0:03).");
    // "x" plays, and then "broken" doesn't.
    let said = bot_says(&mut zoe).await;
    assert_eq!(said, "I couldn't play **broken** by Tones (0:06).");

    // It leaves when told, and once it's alone.
    zoe.tell(post(general, "/leave")).await;
    zoe.sees(bot.session, None).await;
    zoe.tell(post(general, "/join")).await;
    zoe.sees(bot.session, Some((lounge, bot.state))).await;
}
