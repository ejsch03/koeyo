//! Clients against a server, over QUIC. Each test gets a database of its own, made on the
//! PostgreSQL server that `DATABASE_URL` tells:
//! `DATABASE_URL=postgres://... cargo test -p koeyo-server`

use bytes::Bytes;
use koeyo_common::{
    datagram::{self, Kind},
    net::{self, Connection, Ended, Identity, SendStream, WebCertificate},
    proto::*,
    video::{Form, Header, LONGEST, MAX_PACKET, Missing, Packetizer, Report},
    voice::Packet,
    wire::{self, MAX_TO_CLIENT, Reader},
};
use koeyo_server::{
    Bot, Db, Options, Server,
    music::{Finding, Found, Library, RATE, Sample, Song, Sorry, Spotify, Tape},
};
use quinn::Endpoint;
use sqlx::PgPool;
use std::{
    fs,
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
    time::Duration,
};
use tokio::time::timeout;

const PASSWORD: &str = "correct horse";
const SIGN_UP_PASSWORD: &str = "open sesame";

async fn start(pool: PgPool) -> SocketAddr {
    start_with(pool, Some(SIGN_UP_PASSWORD)).await
}

async fn start_with(pool: PgPool, sign_up_password: Option<&str>) -> SocketAddr {
    let options = Options {
        sign_up_password: sign_up_password.map(Into::into),
        ..Options::default()
    };
    serve(pool, options).await
}

async fn serve(pool: PgPool, options: Options) -> SocketAddr {
    let identity = Identity::generate().unwrap();
    let any = (Ipv4Addr::LOCALHOST, 0).into();
    let endpoint = net::listen_to_all(any, identity, Some(web_certificate())).unwrap();
    let addr = endpoint.local_addr().unwrap();
    let server = Server::new(endpoint, Db::from(pool), options)
        .await
        .unwrap();
    tokio::spawn(async move { server.run().await });
    addr
}

/// A certificate for browsers, which the tests' own don't look at.
fn web_certificate() -> Arc<WebCertificate> {
    let folder = std::env::temp_dir().join(format!("koeyo-chat-{}", rand::random::<u64>()));
    fs::create_dir_all(&folder).unwrap();
    let made = rcgen::generate_simple_self_signed(["localhost".to_owned()]).unwrap();
    let [chain, key] = ["chain.pem", "key.pem"].map(|name| folder.join(name));
    fs::write(&chain, made.cert.pem()).unwrap();
    fs::write(&key, made.signing_key.serialize_pem()).unwrap();
    let certificate = WebCertificate::load(chain, key).unwrap();
    fs::remove_dir_all(folder).unwrap();
    Arc::new(certificate)
}

struct Client {
    /// Who it is in voice channels, once it's welcome.
    session: SessionId,
    connection: Connection,
    outbox: SendStream,
    inbox: Reader<ToClient>,
    /// Whether [`Client::hear`] skips news of new accounts.
    newcomers: bool,
}

impl Client {
    async fn connect(addr: SocketAddr) -> Self {
        Self::connect_from(net::client().unwrap(), addr).await
    }

    async fn connect_from(endpoint: Endpoint, addr: SocketAddr) -> Self {
        Self::over(net::connect(&endpoint, addr).await.unwrap().0).await
    }

    /// As browsers do.
    async fn browse(addr: SocketAddr) -> Self {
        Self::over(net::connect_as_browser(addr, NEWER[0]).await.unwrap()).await
    }

    async fn over(connection: Connection) -> Self {
        let (outbox, inbox) = connection.open_bi().await.unwrap();
        Self {
            session: SessionId::default(),
            connection,
            outbox,
            inbox: Reader::new(inbox, MAX_TO_CLIENT),
            newcomers: true,
        }
    }

    /// With a new account.
    async fn join(addr: SocketAddr, name: &str) -> (Self, User, Vec<Channel>) {
        Self::connect(addr).await.register(name).await
    }

    async fn register(self, name: &str) -> (Self, User, Vec<Channel>) {
        let mut client = self;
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

    /// What the server says next, but who's online, which channels are busy, how long packets may
    /// be, and what was missed. (Those that are about that see it with [`Client::hear_all`].)
    async fn hear(&mut self) -> ToClient {
        loop {
            match self.hear_all().await {
                ToClient::Online { .. }
                | ToClient::Active { .. }
                | ToClient::Room(_)
                | ToClient::Missed(_) => {}
                ToClient::Changed(user)
                    if user.picture.is_none() && user.role == Role::Member && self.newcomers => {}
                heard => return heard,
            }
        }
    }

    async fn hear_all(&mut self) -> ToClient {
        let heard = timeout(Duration::from_secs(10), self.inbox.next()).await;
        heard.expect("nothing came").unwrap().expect("it ended")
    }

    /// Waits for what `wanted` takes, and returns what it makes of it.
    async fn wait_for<T>(&mut self, mut wanted: impl FnMut(ToClient) -> Option<T>) -> T {
        loop {
            if let Some(found) = wanted(self.hear_all().await) {
                return found;
            }
        }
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
        self.connection.send_datagram(datagram);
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

    /// Sends a file, and waits to hear what became of it.
    async fn upload(&mut self, name: &str, content: &[u8]) -> Result<File, Refusal> {
        let mut stream = self.connection.open_uni().await.unwrap();
        let upload = Upload {
            tag: 9,
            name: name.into(),
            size: content.len() as u64,
        };
        stream.write_all(&wire::encode(&upload)).await.unwrap();
        // (It may stop reading what's too much.)
        let _ = stream.write_all(content).await;
        let _ = stream.finish();
        self.wait_for(|heard| match heard {
            ToClient::Uploaded { tag: 9, file } => Some(file),
            _ => None,
        })
        .await
    }

    /// What's fetched, if anything.
    async fn fetch(&self, what: Fetch) -> Vec<u8> {
        let (mut send, mut got) = self.connection.open_bi().await.unwrap();
        send.write_all(&wire::encode(&what)).await.unwrap();
        send.finish().unwrap();
        got.read_to_end(usize::MAX).await.unwrap()
    }

    /// Why what was asked wasn't done.
    async fn refused(&mut self, message: ToServer) -> Refusal {
        self.tell(message).await;
        self.wait_for(|heard| match heard {
            ToClient::NotDone(why) => Some(why),
            _ => None,
        })
        .await
    }

    /// How the channels are, once an admin changes them.
    async fn arranged(&mut self) -> (Vec<Category>, Vec<Channel>) {
        self.wait_for(|heard| match heard {
            ToClient::Channels {
                categories,
                channels,
            } => Some((categories, channels)),
            _ => None,
        })
        .await
    }

    async fn posted(&mut self) -> Message {
        self.wait_for(|heard| match heard {
            ToClient::Posted(message) => Some(message),
            _ => None,
        })
        .await
    }

    async fn reacted(&mut self) -> (MessageId, Vec<Reaction>) {
        self.wait_for(|heard| match heard {
            ToClient::Reacted {
                message, reactions, ..
            } => Some((message, reactions)),
            _ => None,
        })
        .await
    }

    /// Why the server ends the connection.
    async fn end(&self) -> String {
        let ended = timeout(Duration::from_secs(10), self.connection.closed()).await;
        match ended.expect("it goes on") {
            Ended::Closed { reason, .. } => reason,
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
    ToServer::Post {
        channel,
        body,
        reply: None,
        files: Vec::new(),
    }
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

/// Browsers connect in another way than koeyo's own app, but it's the same server for them.
#[sqlx::test]
async fn browsers_do_what_everyone_does(pool: PgPool) {
    let addr = start(pool).await;
    let (mut ada, _, channels) = Client::browse(addr).await.register("ada").await;
    let (mut bob, _, _) = Client::join(addr, "bob").await;
    let of = |kind| channels.iter().find(|c| c.kind == kind).unwrap().id;
    let (text, voice) = (of(ChannelKind::Text), of(ChannelKind::Voice));

    // What's said, and longer than one packet.
    let said = "words ".repeat(600);
    ada.tell(post(text, &said)).await;
    for client in [&mut ada, &mut bob] {
        assert_eq!(client.posted().await.body, said.trim());
    }

    // Files, more of them than may be sent at once.
    let content = vec![3; 300_000];
    for i in 0..5 {
        let name = format!("{i}.bin");
        let file = ada.upload(&name, &content).await.unwrap();
        assert_eq!(ada.fetch(Fetch::File(file.id)).await, content);
    }

    // Voice, both ways.
    let open = VoiceState::default();
    ada.enter(voice, open).await;
    bob.enter(voice, open).await;
    ada.sees(bob.session, Some((voice, open))).await;
    ada.say("hi");
    assert_eq!(bob.hears().await, (ada.session, "hi".into()));
    bob.say("hello");
    assert_eq!(ada.hears().await, (bob.session, "hello".into()));

    // One who leaves is gone.
    let gone = ada.session;
    drop(ada);
    bob.sees(gone, None).await;

    // Whoever is thrown out hears why.
    let mut eve = Client::browse(addr).await;
    eve.tell(ToServer::LogOut).await;
    assert_eq!(eve.end().await, "log in first");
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
        assert_eq!(zoe.ask(post(channel, &body)).await, expected);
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
    picture_in(Form::Plain, from, rendition, frame, depth)
}

fn picture_in(form: Form, from: SessionId, rendition: u8, frame: u32, depth: u8) -> Bytes {
    let mut packetizer = Packetizer::new(from);
    let header = Header {
        rendition,
        frame,
        depth,
        ..Default::default()
    };
    packetizer.start(header, form);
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
    ada.tell(post(channels[0].id, "done")).await;
    let done = zoe.hear().await;
    assert!(matches!(done, ToClient::Posted(_)), "{done:?}");
    let viewer = max.session;
    max.tell(ToServer::Watch { sharer, wishes }).await;
    // How long packets may be is told before who watches.
    let room = zoe.wait_for(|heard| match heard {
        ToClient::Room(room) => Some(room),
        ToClient::Watched { .. } => panic!("it isn't known how long packets may be"),
        _ => None,
    });
    let room = usize::from(room.await);
    assert!((MAX_PACKET..=LONGEST).contains(&room), "{room}");
    assert_eq!(zoe.hear().await, ToClient::Watched { viewer, wishes });
    for sound in [false, true] {
        wishes.sound = sound;
        max.tell(ToServer::Watch { sharer, wishes }).await;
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
    let header = Header::take(kind, &mut content).unwrap();
    assert_eq!((header.rendition, header.frame), (3, 2));
    let tight = picture_in(Form::Tight(room), sharer, 3, 3, 1);
    zoe.send(tight.clone());
    let (kind, from, mut content) = max.datagram().await;
    assert_eq!((kind, from), (Kind::Tight, sharer));
    let header = Header::take(kind, &mut content).unwrap();
    assert!(header.frame == 3 && content == b"picture\x80"[..]);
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
    let (kind, _, mut content) = max.datagram().await;
    let header = Header::take(kind, &mut content).unwrap();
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
async fn one_viewer_at_a_time_controls_what_is_shared(pool: PgPool) {
    let state = VoiceState::default();
    let addr = start(pool).await;
    let (mut zoe, _, channels) = Client::join(addr, "zoe").await;
    let (mut max, _, _) = Client::join(addr, "max").await;
    let (mut ada, _, _) = Client::join(addr, "ada").await;
    let lounge = channels[2].id;
    for client in [&mut zoe, &mut max, &mut ada] {
        client.enter(lounge, state).await;
    }
    let sharing = Sharing {
        title: "a screen".into(),
        sound: false,
    };
    let sharer = zoe.session;
    zoe.tell(ToServer::Share(sharing.clone())).await;
    let wishes = Wishes::default();
    for client in [&mut max, &mut ada] {
        while client.sees_shared(sharer).await.is_none() {}
        client.tell(ToServer::Watch { sharer, wishes }).await;
        let viewer = client.session;
        while zoe.hear().await != (ToClient::Watched { viewer, wishes }) {}
    }

    // Older clients wouldn't understand it, so they never hear of it.
    let lend = |viewer, loan| ToServer::Lend(Some((viewer, Loan(loan))));
    zoe.tell(lend(max.session, 1)).await;
    assert_eq!(zoe.hear().await, ToClient::NotDone(Refusal::CannotControl));
    let text = channels[0].id;
    for client in [&mut max, &mut ada] {
        client.tell(ToServer::CanControl).await;
        all_heard(client, text).await;
    }

    /// Once this is answered, the server heard all that came before.
    async fn all_heard(client: &mut Client, channel: ChannelId) {
        let before = None;
        client.tell(ToServer::History { channel, before }).await;
        let answer = |heard| matches!(heard, ToClient::History { .. }).then_some(());
        client.wait_for(answer).await;
    }
    async fn lent(client: &mut Client) -> (SessionId, Option<Loan>) {
        client
            .wait_for(|heard| match heard {
                ToClient::Lent { sharer, loan } => Some((sharer, loan)),
                _ => None,
            })
            .await
    }
    let input = |from: &Client, what: u8| datagram::encode(Kind::Input, from.session, &what);
    let pointer = datagram::encode(Kind::Pointer, sharer, &1u8);
    zoe.tell(lend(max.session, 2)).await;
    assert_eq!(lent(&mut max).await, (sharer, Some(Loan(2))));
    ada.send(input(&ada, 1));
    ada.send(input(&max, 2)); // which isn't who she is
    max.send(input(&max, 3));
    let (kind, from, content) = zoe.datagram().await;
    assert_eq!((kind, from), (Kind::Input, max.session));
    assert_eq!(datagram::decode(&content), Some(3u8));
    zoe.send(pointer.clone());
    assert_eq!(max.datagram().await.0, Kind::Pointer);

    // It goes from one to the other, and back to nobody.
    zoe.tell(lend(ada.session, 3)).await;
    assert_eq!(lent(&mut max).await, (sharer, None));
    assert_eq!(lent(&mut ada).await, (sharer, Some(Loan(3))));
    max.send(input(&max, 4));
    ada.send(input(&ada, 5));
    let (_, from, content) = zoe.datagram().await;
    assert_eq!((from, datagram::decode(&content)), (ada.session, Some(5u8)));
    zoe.tell(ToServer::Lend(None)).await;
    assert_eq!(lent(&mut ada).await, (sharer, None));

    // It ends when something else is shared...
    zoe.tell(lend(max.session, 4)).await;
    assert_eq!(lent(&mut max).await, (sharer, Some(Loan(4))));
    zoe.tell(ToServer::Share(sharing)).await;
    assert_eq!(lent(&mut max).await, (sharer, None));
    // ...and for good when they stop watching.
    zoe.tell(lend(max.session, 5)).await;
    assert_eq!(lent(&mut max).await, (sharer, Some(Loan(5))));
    max.tell(ToServer::Unwatch).await;
    max.tell(ToServer::Watch { sharer, wishes }).await;
    all_heard(&mut max, text).await;
    max.send(input(&max, 6));
    // Nor does anyone control it who doesn't watch.
    ada.tell(ToServer::Unwatch).await;
    while zoe.hear().await != ToClient::Unwatched(ada.session) {}
    zoe.tell(lend(ada.session, 6)).await;
    all_heard(&mut zoe, text).await;
    ada.send(input(&ada, 7));
    // (Connections don't wait for each other, so hers gets time to overtake his.)
    tokio::time::sleep(Duration::from_millis(100)).await;
    let report = Report {
        to: sharer,
        ..Default::default()
    };
    max.send(datagram::encode(Kind::Report, max.session, &report));
    assert_eq!(zoe.datagram().await.0, Kind::Report);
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

/// The start of a PNG of this size, made as long as `len`.
fn png_sized(width: u32, height: u32, len: usize) -> Vec<u8> {
    let mut picture = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    picture.extend(width.to_be_bytes());
    picture.extend(height.to_be_bytes());
    picture.extend([8, 6, 0, 0, 0]);
    picture.resize(len, 0);
    picture
}

/// A picture as far as the server can tell: it starts like a PNG.
fn png(fill: u8, len: usize) -> Vec<u8> {
    let mut picture = b"\x89PNG\r\n\x1a\n".to_vec();
    picture.resize(len, fill);
    picture
}

#[sqlx::test]
async fn everyone_sees_who_has_which_picture(pool: PgPool) {
    let addr = start(pool).await;
    let (mut zoe, me, channels) = Client::join(addr, "zoe").await;
    assert_eq!(me.picture, None);
    let mut max = Client::connect(addr).await;
    match max.ask(register("max", PASSWORD)).await {
        ToClient::Welcome {
            server, commands, ..
        } => {
            assert!(commands.is_empty(), "there's no bot");
            assert_eq!(server, ServerInfo::default());
        }
        other => panic!("{other:?}"),
    };
    let max_came =
        |heard| matches!(heard, ToClient::Changed(user) if user.name == "max").then_some(());
    zoe.wait_for(max_came).await;
    zoe.newcomers = false;
    max.newcomers = false;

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
    max.sees(zoe.session, Some((lounge, VoiceState::default())))
        .await;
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
                cover: None,
            };
            Ok(Found {
                songs: what.split(',').map(song).collect(),
                title: what.contains(',').then(|| "Mix".into()),
            })
        })
    }

    fn load(&self, song: &Song, _from: Duration) -> Tape {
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
        owner: Some("zoe".into()),
        bot: Some(Bot {
            name: "kun-bot".into(),
            library: std::sync::Arc::new(Tones),
            spotify: None,
            pictures: None,
        }),
        ..Options::default()
    };
    let server = Server::new(endpoint, Db::from(pool.clone()), options)
        .await
        .unwrap();
    tokio::spawn(async move { server.run().await });

    let mut zoe = Client::connect(addr).await;
    let (me, channels) = match zoe.ask(register("zoe", PASSWORD)).await {
        ToClient::Welcome {
            you,
            session,
            channels,
            commands,
            ..
        } => {
            zoe.session = session;
            let names: Vec<_> = commands.iter().map(|c| c.name.as_str()).collect();
            assert!(
                names.contains(&"play") && names.contains(&"skip"),
                "{names:?}"
            );
            (you, channels)
        }
        other => panic!("{other:?}"),
    };
    let named = |name: &str| {
        channels
            .iter()
            .find(|channel| channel.name == name)
            .unwrap()
            .id
    };
    let (general, lounge) = (named("general"), named("Lounge"));
    // The music channel comes first, when there's a bot.
    assert_eq!(channels[0].kind, ChannelKind::Music);
    // Nobody can be the bot.
    let mut eve = Client::connect(addr).await;
    for asked in [
        register("kun-bot", PASSWORD),
        ToServer::LogIn(login("kun-bot", "")),
    ] {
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
            ToClient::Posted(message) if message.author.bot => said = Some(message),
            ToClient::Posted(message) => panic!("commands aren't posted: {message:?}"),
            _ => {}
        }
    }
    let bot = bot.unwrap();
    let said = said.unwrap();
    assert_eq!(said.body, "Playing **abc** by Tones (0:03).");
    // It shows a card, which tells who asked.
    let asked = said.asked.unwrap();
    assert_eq!(
        (asked.by.name.as_str(), asked.command.as_str()),
        ("zoe", "play")
    );
    let card = said.card.unwrap();
    assert_eq!(
        (card.tone, card.title.as_str(), card.footer.as_str()),
        (Tone::Good, "Now Playing", "Queue Length: 1")
    );
    assert_eq!(card.lines, ["**abc** ◦ Tones · 3s"]);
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
    assert!(
        took > Duration::from_millis(900) && took < Duration::from_millis(1500),
        "{took:?}"
    );
    // (It fades in over 1.5 s, to half as loud as a song is.)
    assert!(loudest > 0.08, "{loudest}");

    zoe.tell(post(general, "/play nothing")).await;
    assert_eq!(bot_says(&mut zoe).await, "I found nothing like that.");
    zoe.tell(post(general, "/playnext x,broken")).await;
    assert_eq!(bot_says(&mut zoe).await, "Up next: 2 songs of **Mix**.");
    zoe.tell(post(general, "/q")).await;
    let queue = bot_says(&mut zoe).await;
    assert_eq!(
        queue,
        "Now: **abc** by Tones (0:03)\n\n1. **x** by Tones (0:01)\n2. **broken** by Tones (0:06)"
    );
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

    // The music channel's buttons work as commands do, and everyone hears what it plays.
    let music = channels[0].id;
    zoe.tell(ToServer::Enqueue {
        uri: "abc".into(),
        next: false,
    })
    .await;
    let playing = loop {
        match zoe.hear().await {
            ToClient::Queue(queue) if queue.playing.is_some() => break queue,
            ToClient::Posted(message) if message.author.bot => assert_eq!(message.channel, music),
            _ => {}
        }
    };
    assert_eq!(playing.channel, Some(lounge));
    let song = playing.playing.unwrap();
    assert_eq!(
        (song.title.as_str(), song.about.as_str(), song.length_ms),
        ("abc", "Tones", 3000)
    );
    assert_eq!(playing.by, Some(me.id));
    zoe.tell(ToServer::Control(Control::Pause)).await;
    zoe.wait_for(|heard| matches!(heard, ToClient::Queue(queue) if queue.paused).then_some(()))
        .await;
    // Who queued it moves about in it, without a word.
    zoe.tell(ToServer::Control(Control::Seek(1500))).await;
    let moved = |heard: ToClient| match heard {
        ToClient::Queue(queue) if queue.loading && queue.played_ms == 1500 => Some(()),
        _ => None,
    };
    zoe.wait_for(moved).await;
    // Not past its end. (What it said before comes later than the queue does.)
    zoe.tell(post(general, "/seek 0:09")).await;
    let said = |heard: ToClient| match heard {
        ToClient::Posted(message) if message.author.bot => {
            assert!(!message.body.starts_with("Jumped"), "{}", message.body);
            (message.body == "It's only 3s long.").then_some(())
        }
        _ => None,
    };
    zoe.wait_for(said).await;
    // Songs that are next move about, without a word when they're dragged.
    let next = |wanted: [&'static str; 3]| {
        move |heard: ToClient| match heard {
            ToClient::Queue(queue) if queue.next.iter().map(|m| m.title.as_str()).eq(wanted) => {
                Some(())
            }
            ToClient::Posted(message) if message.author.bot => panic!("{}", message.body),
            _ => None,
        }
    };
    zoe.tell(ToServer::Enqueue {
        uri: "x,y,z".into(),
        next: false,
    })
    .await;
    bot_says(&mut zoe).await;
    zoe.tell(ToServer::Control(Control::Move { from: 3, to: 1 }))
        .await;
    zoe.wait_for(next(["z", "x", "y"])).await;
    zoe.tell(post(general, "/move 1 2")).await;
    assert_eq!(
        bot_says(&mut zoe).await,
        "Moved **z** by Tones (0:01) to number 2."
    );
    zoe.tell(post(general, "/move 1 4")).await;
    assert_eq!(
        bot_says(&mut zoe).await,
        "There's no song with that number."
    );
    zoe.tell(ToServer::Control(Control::Clear)).await;
    assert_eq!(bot_says(&mut zoe).await, "Cleared the queue.");
    // This library can't search for more than songs.
    zoe.tell(ToServer::Search("  some   words ".into())).await;
    let found = zoe
        .wait_for(|heard| match heard {
            ToClient::Found { words, found } => Some((words, found)),
            _ => None,
        })
        .await;
    assert_eq!(
        found,
        ("some words".into(), Err("I can't search here.".into()))
    );
    // The owner can take it out of the channel.
    zoe.tell(ToServer::Disconnect(bot.session)).await;
    zoe.sees(bot.session, None).await;

    // And rename it, but not with someone else's name, nor anyone but a bot. It keeps its name.
    let bot = bot.user.id;
    zoe.tell(ToServer::RenameBot {
        bot,
        name: " dj.kun ".into(),
    })
    .await;
    let renamed = |heard: ToClient| match heard {
        ToClient::Changed(user) if user.id == bot => Some(user.name),
        _ => None,
    };
    assert_eq!(zoe.wait_for(renamed).await, "dj.kun");
    assert_eq!(
        zoe.refused(ToServer::RenameBot {
            bot,
            name: "ZOE".into()
        })
        .await,
        Refusal::NameTaken
    );
    assert_eq!(
        zoe.refused(ToServer::RenameBot {
            bot,
            name: "d j".into()
        })
        .await,
        Refusal::BadName
    );
    let not_a_bot = ToServer::RenameBot {
        bot: me.id,
        name: "zed".into(),
    };
    assert_eq!(zoe.refused(not_a_bot).await, Refusal::NotAllowed);
    assert_eq!(Db::from(pool).bot("kun-bot").await.unwrap().name, "dj.kun");
}

#[sqlx::test]
async fn owners_and_admins_run_the_server(pool: PgPool) {
    let options = Options {
        sign_up_password: Some(SIGN_UP_PASSWORD.into()),
        owner: Some("Zoe".into()),
        ..Options::default()
    };
    let addr = serve(pool.clone(), options).await;
    let (mut zoe, me, channels) = Client::join(addr, "zoe").await;
    assert_eq!(me.role, Role::Owner);
    let (mut max, max_user, _) = Client::join(addr, "max").await;
    let (mut eve, eve_user, _) = Client::join(addr, "eve").await;
    assert_eq!(max_user.role, Role::Member);
    let lounge = channels
        .iter()
        .find(|c| c.kind == ChannelKind::Voice)
        .unwrap()
        .id;

    // Members can't change the server.
    for asked in [
        ToServer::RenameServer("Mine".into()),
        ToServer::SetAdmin {
            user: eve_user.id,
            admin: true,
        },
        ToServer::AddCategory("Mine".into()),
        ToServer::RemoveChannel(channels[0].id),
    ] {
        assert_eq!(max.refused(asked).await, Refusal::NotAllowed);
    }
    // The owner names it, and gives it a picture.
    zoe.tell(ToServer::RenameServer("  The   Den ".into()))
        .await;
    let named = ServerInfo {
        name: Some("The Den".into()),
        icon: None,
    };
    assert_eq!(max.hear().await, ToClient::Server(named.clone()));
    let icon = png(5, 1000);
    zoe.tell(ToServer::SetServerIcon(Some(icon.clone()))).await;
    let id = PictureId::of(&icon);
    assert_eq!(
        max.hear().await,
        ToClient::Server(ServerInfo {
            icon: Some(id),
            ..named
        })
    );
    assert_eq!(
        max.ask(ToServer::GetPicture(id)).await,
        ToClient::Picture {
            id,
            content: Some(icon)
        }
    );

    // The owner makes max an admin, who can then arrange the channels.
    zoe.tell(ToServer::SetAdmin {
        user: max_user.id,
        admin: true,
    })
    .await;
    let admin = eve.wait_for(|heard| match heard {
        ToClient::Changed(user) if user.role == Role::Admin => Some(user),
        _ => None,
    });
    assert_eq!(admin.await.id, max_user.id);
    // Nobody can make the owner anything else.
    assert_eq!(
        zoe.refused(ToServer::SetAdmin {
            user: me.id,
            admin: true
        })
        .await,
        Refusal::NotAllowed
    );
    max.tell(ToServer::AddCategory("Games".into())).await;
    let (categories, after) = eve.arranged().await;
    let names: Vec<_> = categories.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["Text channels", "Voice channels", "Games"]);
    assert_eq!(after, channels);
    let games = categories[2].id;
    let add = ToServer::AddChannel {
        name: "  lol ".into(),
        kind: ChannelKind::Voice,
        category: Some(games),
    };
    max.tell(add).await;
    let (_, after) = eve.arranged().await;
    let lol = after.last().unwrap();
    assert_eq!(
        (lol.name.as_str(), lol.kind, lol.category),
        ("lol", ChannelKind::Voice, Some(games))
    );
    let lol = lol.id;
    let unnamed = ToServer::AddChannel {
        name: " ".into(),
        kind: ChannelKind::Text,
        category: None,
    };
    assert_eq!(max.refused(unnamed).await, Refusal::BadChannelName);
    let music = ToServer::AddChannel {
        name: "x".into(),
        kind: ChannelKind::Music,
        category: None,
    };
    assert_eq!(max.refused(music).await, Refusal::NotAllowed);
    // Into a category that isn't there: refused, and not as if the server broke.
    let nowhere = ToServer::AddChannel {
        name: "x".into(),
        kind: ChannelKind::Text,
        category: Some(CategoryId(0)),
    };
    assert_eq!(max.refused(nowhere).await, Refusal::NoSuchChannel);
    // Games first, then the others; and lol on its own, first of all.
    max.tell(ToServer::ArrangeCategories(vec![
        games,
        categories[0].id,
        categories[1].id,
    ]))
    .await;
    let (arranged, _) = eve.arranged().await;
    assert_eq!(arranged[0].id, games);
    let mut order: Vec<(ChannelId, Option<CategoryId>)> =
        after.iter().map(|c| (c.id, c.category)).collect();
    order.retain(|(id, _)| *id != lol);
    order.insert(0, (lol, None));
    max.tell(ToServer::ArrangeChannels(order.clone())).await;
    let (_, arranged) = eve.arranged().await;
    assert_eq!((arranged[0].id, arranged[0].category), (lol, None));
    // Not all of them: not done.
    order.pop();
    assert_eq!(
        max.refused(ToServer::ArrangeChannels(order)).await,
        Refusal::NoSuchChannel
    );
    max.tell(ToServer::RenameChannel(lol, "League".into()))
        .await;
    let (_, renamed) = eve.arranged().await;
    assert_eq!(renamed[0].name, "League");

    // Admins take people out of voice channels, but not the owner. Removing a channel takes
    // everyone out.
    eve.enter(lol, VoiceState::default()).await;
    zoe.enter(lol, VoiceState::default()).await;
    assert_eq!(
        max.refused(ToServer::Disconnect(zoe.session)).await,
        Refusal::NotAllowed
    );
    max.tell(ToServer::Disconnect(eve.session)).await;
    let by = eve.wait_for(|heard| match heard {
        ToClient::Disconnected { by } => Some(by),
        _ => None,
    });
    assert_eq!(by.await.id, max_user.id);
    assert_eq!(
        max.refused(ToServer::Disconnect(eve.session)).await,
        Refusal::NotInVoice
    );
    max.tell(ToServer::RemoveChannel(lol)).await;
    zoe.sees(zoe.session, None).await;
    max.tell(ToServer::RemoveCategory(games)).await;
    while eve.arranged().await.0.len() != 2 {}

    // A ping comes back.
    zoe.enter(lounge, VoiceState::default()).await;
    zoe.send(datagram::encode(Kind::Ping, zoe.session, &7u32));
    loop {
        let (kind, _, content) = zoe.datagram().await;
        if kind == Kind::Ping {
            assert_eq!(datagram::decode::<u32>(&content), Some(7));
            break;
        }
    }
    drop(eve);

    // When the server starts with another owner, zoe isn't anymore.
    let options = Options {
        owner: Some("max".into()),
        ..Options::default()
    };
    let addr = serve(pool, options).await;
    let mut zoe = Client::connect(addr).await;
    match zoe.ask(ToServer::LogIn(login("zoe", PASSWORD))).await {
        ToClient::Welcome {
            you,
            people,
            server,
            ..
        } => {
            assert_eq!(you.role, Role::Member);
            let max = people.iter().find(|p| p.user.id == max_user.id).unwrap();
            assert_eq!(max.user.role, Role::Owner);
            assert_eq!(server.name.as_deref(), Some("The Den"));
        }
        other => panic!("{other:?}"),
    }
}

#[sqlx::test]
async fn messages_have_files_replies_and_reactions(pool: PgPool) {
    let addr = start(pool).await;
    let (mut zoe, me, channels) = Client::join(addr, "zoe").await;
    let (mut max, max_user, _) = Client::join(addr, "max").await;
    let general = channels[0].id;

    // Files are sent on streams of their own, then posted.
    let picture = png_sized(40, 30, 3000);
    let file = zoe
        .upload("C:\\Users\\zoe\\cat.png", &picture)
        .await
        .unwrap();
    assert_eq!(
        (file.name.as_str(), file.size, file.image),
        ("cat.png", 3000, Some((40, 30)))
    );
    let other = zoe.upload("notes.txt", b"hello").await.unwrap();
    assert_eq!(other.image, None);
    // Others can't post them, nor fetch them before they're posted.
    assert_eq!(max.fetch(Fetch::File(file.id)).await, b"");
    let with = |body: &str, reply, files| ToServer::Post {
        channel: general,
        body: body.into(),
        reply,
        files,
    };
    max.tell(with("", None, vec![file.id])).await;
    let why = max.wait_for(|heard| match heard {
        ToClient::NotPosted { why, .. } => Some(why),
        _ => None,
    });
    assert_eq!(why.await, Refusal::NotSent);
    assert_eq!(zoe.fetch(Fetch::File(file.id)).await, picture);
    zoe.tell(with(" ", None, vec![file.id, other.id])).await;
    let posted = max.posted().await;
    assert_eq!((posted.body.as_str(), posted.files.len()), ("", 2));
    assert_eq!(posted.files[0], file);
    assert_eq!(max.fetch(Fetch::File(file.id)).await, picture);
    // Not twice.
    zoe.tell(with("again", None, vec![file.id])).await;
    let why = zoe.wait_for(|heard| match heard {
        ToClient::NotPosted { why, .. } => Some(why),
        _ => None,
    });
    assert_eq!(why.await, Refusal::NotSent);
    // Too much isn't kept.
    let big = vec![0; MAX_FILE as usize + 1];
    assert_eq!(zoe.upload("big.bin", &big).await, Err(Refusal::TooBig));

    // Replies show what they answer.
    zoe.tell(post(general, "first\nline")).await;
    let first = max.posted().await;
    max.tell(with("yes", Some(first.id), Vec::new())).await;
    let answer = loop {
        let posted = zoe.posted().await;
        if posted.body == "yes" {
            break posted;
        }
    };
    let shown = answer.reply.unwrap();
    assert_eq!(
        (shown.id, shown.author.unwrap().id, shown.snippet.as_str()),
        (first.id, me.id, "first line")
    );

    // Reactions come in the order they were first put there.
    let react = |emoji: &str| ToServer::React {
        message: first.id,
        emoji: emoji.into(),
        on: true,
    };
    // (One after the other.)
    max.tell(react("👍")).await;
    max.reacted().await;
    zoe.tell(react("😂")).await;
    while zoe.reacted().await.1.len() < 2 {}
    zoe.tell(react("👍")).await;
    let (mut message, mut last) = max.reacted().await;
    while last.len() < 2 || last[0].by.len() < 2 {
        (message, last) = max.reacted().await;
    }
    assert_eq!(message, first.id);
    let thumbs = Reaction {
        emoji: "👍".into(),
        by: vec![max_user.id, me.id],
    };
    assert_eq!(
        last,
        [
            thumbs,
            Reaction {
                emoji: "😂".into(),
                by: vec![me.id]
            }
        ]
    );
    let word = ToServer::React {
        message: first.id,
        emoji: "lol".into(),
        on: true,
    };
    assert_eq!(max.refused(word).await, Refusal::NotAllowed);
    max.tell(ToServer::React {
        message: first.id,
        emoji: "👍".into(),
        on: false,
    })
    .await;
    let (_, reactions) = max.reacted().await;
    assert_eq!(reactions[0].by, [me.id]);
    let (history, _) = max.history(general, None).await;
    let kept = history.iter().find(|m| m.id == first.id).unwrap();
    assert_eq!(kept.reactions, reactions);
    assert_eq!(
        history.last().unwrap().reply.as_ref().unwrap().snippet,
        "first line"
    );
    assert_eq!(
        history.iter().find(|m| m.id == posted.id).unwrap().files,
        posted.files
    );

    // Only its author deletes a message (or an admin). Replies to it stay.
    assert_eq!(
        max.refused(ToServer::Delete(first.id)).await,
        Refusal::NotAllowed
    );
    zoe.tell(ToServer::Delete(first.id)).await;
    let deleted = max.wait_for(|heard| match heard {
        ToClient::Deleted { channel, message } => Some((channel, message)),
        _ => None,
    });
    assert_eq!(deleted.await, (general, first.id));
    assert_eq!(
        max.refused(ToServer::Delete(first.id)).await,
        Refusal::NoSuchMessage
    );
    let (history, _) = max.history(general, None).await;
    let reply = history.last().unwrap().reply.as_ref().unwrap();
    assert_eq!((reply.id, reply.author.as_ref()), (first.id, None));
    assert_eq!(max.fetch(Fetch::File(file.id)).await, picture);

    // Without a key, there are no GIFs.
    max.tell(ToServer::FindGifs("cat".into())).await;
    let found = max.wait_for(|heard| match heard {
        ToClient::Gifs { words, found } => Some((words, found)),
        _ => None,
    });
    assert_eq!(
        found.await,
        ("cat".into(), Err(Refusal::NoGifs.to_string()))
    );
}

#[sqlx::test]
async fn tokens_log_in_until_logging_out(pool: PgPool) {
    let addr = start(pool).await;
    let welcome = |heard| match heard {
        ToClient::Welcome { you, token, .. } => Ok((you, token)),
        other => Err(Box::new(other)),
    };
    let mut zoe = Client::connect(addr).await;
    let (_, token) = welcome(zoe.ask(register("zoe", PASSWORD)).await).unwrap();
    let mut again = Client::connect(addr).await;
    let (you, same) = welcome(again.ask(ToServer::Resume(token.clone())).await).unwrap();
    assert_eq!((you.name.as_str(), &same), ("zoe", &token));
    // A password gives a new one.
    let mut third = Client::connect(addr).await;
    let (_, other) = welcome(third.ask(ToServer::LogIn(login("zoe", PASSWORD))).await).unwrap();
    assert_ne!(other, token);
    // Logging out forgets the token it came with, but not others.
    again.tell(ToServer::LogOut).await;
    // (Once it's answered, that was done.)
    again.history(ChannelId(1), None).await;
    let mut fourth = Client::connect(addr).await;
    let refused = welcome(fourth.ask(ToServer::Resume(token)).await);
    assert_eq!(
        *refused.unwrap_err(),
        ToClient::Refused(Refusal::WrongLogin)
    );
    assert!(welcome(fourth.ask(ToServer::Resume(other)).await).is_ok());
    let mut fifth = Client::connect(addr).await;
    let made_up = welcome(fifth.ask(ToServer::Resume(Token("0".repeat(64)))).await);
    assert_eq!(
        *made_up.unwrap_err(),
        ToClient::Refused(Refusal::WrongLogin)
    );
}

/// What a client that understands everything hears next of what older ones aren't told.
async fn newer(addr: SocketAddr, name: &str) -> (Client, User, Vec<Channel>) {
    let (mut client, user, channels) = Client::join(addr, name).await;
    client.tell(ToServer::CanControl).await;
    (client, user, channels)
}

#[sqlx::test]
async fn messages_are_edited_by_who_wrote_them(pool: PgPool) {
    let addr = start(pool.clone()).await;
    let (mut ada, _, channels) = newer(addr, "ada").await;
    let (mut bob, ..) = newer(addr, "bob").await;
    let (mut old, ..) = Client::join(addr, "old").await;
    let channel = channels[0].id;
    let edit = |message, body: &str| ToServer::Edit {
        message,
        body: body.into(),
    };
    ada.tell(post(channel, "helo")).await;
    let message = ada.posted().await.id;
    // Right away, that doesn't show.
    ada.tell(edit(message, "  hello ")).await;
    let edited = |body: &str, shows| ToClient::Edited {
        channel,
        message,
        body: body.into(),
        shows,
    };
    assert_eq!(ada.hear().await, edited("hello", false));
    bob.posted().await;
    assert_eq!(bob.hear().await, edited("hello", false));
    assert_eq!(bob.refused(edit(message, "bye")).await, Refusal::NotAllowed);
    assert_eq!(ada.refused(edit(message, " ")).await, Refusal::BadBody);
    assert_eq!(
        ada.refused(edit(message, &"a".repeat(MAX_BODY + 1))).await,
        Refusal::BadBody
    );
    assert_eq!(
        ada.refused(edit(MessageId(99), "hi")).await,
        Refusal::NoSuchMessage
    );
    assert_eq!(ada.history(channel, None).await.0[0].body, "hello");
    // Later, it does, if it says something else.
    sqlx::query("UPDATE messages SET sent = sent - interval '16 seconds'")
        .execute(&pool)
        .await
        .unwrap();
    ada.tell(edit(message, "hello")).await;
    assert_eq!(ada.hear().await, edited("hello", false));
    ada.tell(edit(message, "hello all")).await;
    assert_eq!(ada.hear().await, edited("hello all", true));
    ada.tell(post(channel, "and then")).await;
    ada.posted().await;
    ada.tell(ToServer::History {
        channel,
        before: None,
    })
    .await;
    assert_eq!(ada.hear().await, ToClient::WereEdited(vec![message]));
    let ToClient::History { messages, .. } = ada.hear().await else {
        panic!("no history")
    };
    assert_eq!(messages[0].body, "hello all");
    // Older clients hear nothing that they wouldn't understand.
    assert_eq!(old.posted().await.body, "helo");
    assert_eq!(old.posted().await.body, "and then");
    assert_eq!(old.history(channel, None).await.0[0].body, "hello all");
}

/// What someone hears that they missed, right after they're welcome.
async fn missed(addr: SocketAddr, name: &str) -> (Client, Vec<Missed>) {
    let (client, missed) = missed_by(Client::connect(addr).await, name).await;
    (client, missed.expect("it's always told"))
}

/// The same, or nothing if the server doesn't say.
async fn missed_by(mut client: Client, name: &str) -> (Client, Option<Vec<Missed>>) {
    let welcome = client.ask(ToServer::LogIn(login(name, PASSWORD))).await;
    let ToClient::Welcome { you, session, .. } = welcome else {
        panic!("{welcome:?}")
    };
    client.session = session;
    // Whatever was missed comes before the answer to this.
    client.tell(ToServer::GetPicture(PictureId([0; 32]))).await;
    let mut missed = None;
    loop {
        match client.hear_all().await {
            ToClient::Missed(all) => missed = Some(all),
            ToClient::Picture { .. } => break,
            ToClient::Online { .. } | ToClient::Room(_) => {}
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(you.name, name);
    (client, missed)
}

#[sqlx::test]
async fn who_was_away_hears_what_they_missed(pool: PgPool) {
    let addr = start(pool.clone()).await;
    let (mut ada, me, channels) = Client::join(addr, "ada").await;
    let texts = channels.iter().filter(|c| c.kind == ChannelKind::Text);
    let [general, random] = texts.map(|c| c.id).collect::<Vec<_>>()[..] else {
        panic!("{channels:?}")
    };
    ada.tell(post(general, "for whoever comes later, @bob"))
        .await;
    ada.posted().await;
    // What was there before someone came is no news to them.
    drop(Client::join(addr, "bob").await);
    let (mut bob, news) = missed(addr, "bob").await;
    assert_eq!(news, []);
    ada.tell(post(general, "one")).await;
    let one = ada.posted().await.id;
    bob.posted().await;
    let seen = |channel, message| ToServer::Seen { channel, message };
    bob.tell(seen(general, one)).await;
    // (Voice channels have none, and there's none that's as late as that: neither does harm.)
    bob.tell(seen(channels.last().unwrap().id, one)).await;
    bob.tell(seen(random, MessageId(i64::MAX))).await;
    bob.history(general, None).await;
    drop(bob);

    let mut said = Vec::new();
    for (channel, body) in [
        (general, "two"),
        (random, "hey @BOB, look"),
        (random, "nothing much"),
        (random, "@bobby and bob@bob.example"),
        (random, "@bob again"),
    ] {
        ada.tell(post(channel, body)).await;
        said.push(ada.posted().await.id);
    }
    let call = |at: usize, body: &str| Call {
        message: said[at],
        author: me.id,
        body: body.into(),
    };
    let (mut bob, news) = missed(addr, "bob").await;
    let expected = [
        Missed {
            channel: general,
            seen: one,
            calls: vec![],
        },
        // (Which of them really call him, his koeyo knows.)
        Missed {
            channel: random,
            seen: MessageId(0),
            calls: vec![
                call(1, "hey @BOB, look"),
                call(3, "@bobby and bob@bob.example"),
                call(4, "@bob again"),
            ],
        },
    ];
    assert_eq!(news, expected);
    // Until they're seen, they're news each time; and one's own never are.
    let (mut second, again) = missed(addr, "bob").await;
    assert_eq!(again, expected);
    assert_eq!(missed(addr, "ada").await.1, []);
    // One's other clients hear of what's seen, but not the one that says so.
    bob.tell(seen(random, said[4])).await;
    let heard = ToClient::Seen {
        channel: random,
        message: said[4],
    };
    while second.hear_all().await != heard {}
    bob.tell(seen(general, said[0])).await;
    // It doesn't go back.
    bob.tell(seen(random, said[1])).await;
    bob.history(general, None).await;
    assert_eq!(missed(addr, "bob").await.1, []);
    // At most so many call someone.
    sqlx::query("INSERT INTO messages (channel, author, body) SELECT $1, $2, '@bob' || n FROM generate_series(1, 150) n")
        .bind(random.0)
        .bind(me.id.0)
        .execute(&pool)
        .await
        .unwrap();
    let news = missed(addr, "bob").await.1;
    assert_eq!(news.len(), 1);
    assert_eq!(news[0].calls.len(), MOST_MISSED);
    assert_eq!(news[0].calls.last().unwrap().body, "@bob150");
    // An older koeyo doesn't understand it, so it isn't told. But who writes has seen the rest.
    let old = net::client_speaking(&[b"koeyo/6.1", VERSION]).unwrap();
    let old = Client::connect_from(old, addr).await;
    let (mut old, news) = missed_by(old, "bob").await;
    assert_eq!(news, None);
    old.tell(post(random, "what a lot")).await;
    let said = old.posted().await.id;
    old.history(random, None).await;
    let (mut newer, news) = missed(addr, "bob").await;
    assert_eq!(news, []);
    newer.tell(seen(random, said)).await;
    newer.history(random, None).await;
    // (Anything that it doesn't understand would end its connection.)
    old.history(random, None).await;
}

#[sqlx::test(migrations = false)]
async fn what_there_was_before_is_no_news(pool: PgPool) {
    // As the database was before it kept what everyone has seen.
    let all = sqlx::migrate!("./migrations");
    let mut before = sqlx::migrate!("./migrations");
    before.migrations = all.iter().filter(|m| m.version < 6).cloned().collect();
    before.run(&pool).await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO users (name, password, created) VALUES ('ada', '', now()), ('bob', '', now());
         INSERT INTO messages (channel, author, body)
         SELECT c.id, u.id, '@ada, @bob' FROM users u CROSS JOIN channels c WHERE c.kind = 'text';",
    )
    .execute(&pool)
    .await
    .unwrap();
    all.run(&pool).await.unwrap();
    let left: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM messages m JOIN users u ON true
         LEFT JOIN seen s ON s.user_id = u.id AND s.channel = m.channel
         WHERE m.id > coalesce(s.message, 0)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(left, 0);
}

#[sqlx::test]
async fn users_rename_themselves(pool: PgPool) {
    let options = || Options {
        sign_up_password: Some(SIGN_UP_PASSWORD.into()),
        owner: Some("Zoe".into()),
        ..Options::default()
    };
    let addr = serve(pool.clone(), options()).await;
    let (mut zoe, me, _) = Client::join(addr, "zoe").await;
    assert_eq!(me.role, Role::Owner);
    let (mut ada, ada_is, _) = Client::join(addr, "ada").await;
    ada.tell(ToServer::Rename(" Lovelace ".into())).await;
    let renamed = ada.wait_for(|heard| match heard {
        ToClient::Changed(user) if user.id == ada_is.id => Some(user.name),
        _ => None,
    });
    assert_eq!(renamed.await, "Lovelace");
    let refused = [
        ("zoe", Refusal::NameTaken),
        ("l o", Refusal::BadName),
        ("x", Refusal::BadName),
    ];
    for (name, why) in refused {
        assert_eq!(
            ada.refused(ToServer::Rename(name.into())).await,
            why,
            "{name}"
        );
    }
    // The owner is the owner by any name, also after the server starts again. And nobody
    // becomes it by taking the name they had.
    zoe.tell(ToServer::Rename("boss".into())).await;
    zoe.wait_for(|heard| {
        matches!(heard, ToClient::Changed(user) if user.name == "boss").then_some(())
    })
    .await;
    assert_eq!(
        ada.refused(ToServer::Rename("ZOE".into())).await,
        Refusal::NameTaken
    );
    let addr = serve(pool.clone(), options()).await;
    let mut other = Client::connect(addr).await;
    assert_eq!(
        other.ask(register("zoe", PASSWORD)).await,
        ToClient::Refused(Refusal::NameTaken)
    );
    let mut zoe = Client::connect(addr).await;
    let ToClient::Welcome { you, people, .. } =
        zoe.ask(ToServer::LogIn(login("Boss", PASSWORD))).await
    else {
        panic!("not welcome")
    };
    assert_eq!((you.name.as_str(), you.role), ("boss", Role::Owner));
    assert_eq!(
        people
            .iter()
            .filter(|person| person.user.role == Role::Owner)
            .count(),
        1
    );
    // Unless the settings name someone else.
    let addr = serve(
        pool,
        Options {
            owner: Some("lovelace".into()),
            ..options()
        },
    )
    .await;
    let mut ada = Client::connect(addr).await;
    let ToClient::Welcome { you, people, .. } =
        ada.ask(ToServer::LogIn(login("lovelace", PASSWORD))).await
    else {
        panic!("not welcome")
    };
    assert_eq!(you.role, Role::Owner);
    assert_eq!(
        people
            .iter()
            .filter(|person| person.user.role == Role::Owner)
            .count(),
        1
    );
}

#[sqlx::test]
async fn passwords_are_changed_by_who_knows_them(pool: PgPool) {
    let addr = start(pool).await;
    let change = |old: &str, new: &str| {
        ToServer::ChangePassword(NewPassword {
            old: old.into(),
            new: new.into(),
        })
    };
    let answered = |heard| match heard {
        ToClient::PasswordChanged(done) => Some(done),
        _ => None,
    };
    let mut zoe = Client::connect(addr).await;
    let ToClient::Welcome { token, .. } = zoe.ask(register("zoe", PASSWORD)).await else {
        panic!("not welcome")
    };
    let mut elsewhere = Client::connect(addr).await;
    let ToClient::Welcome { token: other, .. } =
        elsewhere.ask(ToServer::LogIn(login("zoe", PASSWORD))).await
    else {
        panic!("not welcome")
    };
    let (mut ada, _, _) = Client::join(addr, "ada").await;
    let refused = [
        ("wrong horse", "battery staple", Refusal::WrongPassword),
        (PASSWORD, "short", Refusal::BadPassword),
    ];
    for (old, new, why) in refused {
        zoe.tell(change(old, new)).await;
        assert_eq!(zoe.wait_for(answered).await, Err(why));
    }
    zoe.tell(change(PASSWORD, "battery staple")).await;
    assert_eq!(zoe.wait_for(answered).await, Ok(()));
    // Whoever else is logged in as them has to know the new one. They stay, and so do others.
    assert!(
        elsewhere
            .end()
            .await
            .contains("Your password was changed: log in with the new one.")
    );
    zoe.history(ChannelId(1), None).await;
    ada.history(ChannelId(1), None).await;
    let mut again = Client::connect(addr).await;
    for old in [
        ToServer::Resume(other),
        ToServer::LogIn(login("zoe", PASSWORD)),
    ] {
        assert_eq!(again.ask(old).await, ToClient::Refused(Refusal::WrongLogin));
    }
    let new = ToServer::LogIn(login("zoe", "battery staple"));
    assert!(matches!(again.ask(new).await, ToClient::Welcome { .. }));
    let mut resumed = Client::connect(addr).await;
    let kept = resumed.ask(ToServer::Resume(token)).await;
    assert!(matches!(kept, ToClient::Welcome { .. }));
}

#[sqlx::test]
async fn passwords_are_not_guessed_by_who_is_logged_in(pool: PgPool) {
    let addr = start(pool).await;
    let (mut zoe, ..) = Client::join(addr, "zoe").await;
    let mut said = Vec::new();
    for _ in 0..12 {
        zoe.tell(ToServer::ChangePassword(NewPassword {
            old: "a guess".into(),
            new: "battery staple".into(),
        }))
        .await;
        let heard = zoe.wait_for(|heard| match heard {
            ToClient::PasswordChanged(done) => Some(done.unwrap_err()),
            _ => None,
        });
        said.push(heard.await);
    }
    assert_eq!(said[0], Refusal::WrongPassword);
    assert_eq!(said[11], Refusal::TooManyAttempts);
}

#[sqlx::test]
async fn the_owner_kicks_and_bans(pool: PgPool) {
    let options = Options {
        sign_up_password: Some(SIGN_UP_PASSWORD.into()),
        owner: Some("zoe".into()),
        ..Options::default()
    };
    let addr = serve(pool, options).await;
    let (mut zoe, me, channels) = newer(addr, "zoe").await;
    let (mut ada, ada_is, _) = newer(addr, "ada").await;
    let mut bob = Client::connect(addr).await;
    let ToClient::Welcome {
        you: bob_is, token, ..
    } = bob.ask(register("bob", PASSWORD)).await
    else {
        panic!("not welcome")
    };
    let channel = channels[0].id;
    bob.tell(post(channel, "hi")).await;
    bob.posted().await;
    // Only the owner, and not themselves.
    zoe.tell(ToServer::SetAdmin {
        user: ada_is.id,
        admin: true,
    })
    .await;
    for what in [
        ToServer::Kick(bob_is.id),
        ToServer::Ban {
            user: me.id,
            banned: true,
        },
        ToServer::GetBans,
    ] {
        assert_eq!(ada.refused(what).await, Refusal::NotAllowed);
    }
    assert_eq!(
        zoe.refused(ToServer::Kick(me.id)).await,
        Refusal::NotAllowed
    );
    assert_eq!(
        zoe.refused(ToServer::Kick(UserId(99))).await,
        Refusal::NotAllowed
    );
    // They're thrown out, and everyone hears that they're gone. What they wrote stays.
    let gone =
        |who| move |heard| matches!(heard, ToClient::Gone(user) if user == who).then_some(());
    zoe.tell(ToServer::Kick(bob_is.id)).await;
    assert!(
        bob.end()
            .await
            .contains("You were removed from this server.")
    );
    ada.wait_for(gone(bob_is.id)).await;
    zoe.wait_for(gone(bob_is.id)).await;
    assert_eq!(zoe.history(channel, None).await.0[0].author.name, "bob");
    // They can't come back by themselves, but with the sign-up password.
    let mut bob = Client::connect(addr).await;
    assert_eq!(
        bob.ask(ToServer::Resume(token)).await,
        ToClient::Refused(Refusal::WrongLogin)
    );
    let login = || ToServer::LogIn(login("bob", PASSWORD));
    assert_eq!(
        bob.ask(login()).await,
        ToClient::Refused(Refusal::WrongSignUpPassword)
    );
    let other = register("bob", "another password");
    assert_eq!(bob.ask(other).await, ToClient::Refused(Refusal::NameTaken));
    let ToClient::Welcome {
        you, people, token, ..
    } = bob.ask(register("bob", PASSWORD)).await
    else {
        panic!("not welcome")
    };
    assert_eq!(you, bob_is);
    assert_eq!(people.len(), 3);
    // Those who are banned can't at all...
    zoe.tell(ToServer::Ban {
        user: bob_is.id,
        banned: true,
    })
    .await;
    assert!(
        bob.end()
            .await
            .contains("You were banned from this server.")
    );
    let bans = zoe.wait_for(|heard| {
        if let ToClient::Bans(bans) = heard {
            Some(bans)
        } else {
            None
        }
    });
    assert_eq!(bans.await, std::slice::from_ref(&bob_is));
    let mut bob = Client::connect(addr).await;
    assert_eq!(
        bob.ask(ToServer::Resume(token)).await,
        ToClient::Refused(Refusal::WrongLogin)
    );
    assert_eq!(
        bob.ask(login()).await,
        ToClient::Refused(Refusal::NotAllowed)
    );
    assert_eq!(
        bob.ask(register("bob", PASSWORD)).await,
        ToClient::Refused(Refusal::NotAllowed)
    );
    // ...until they aren't banned anymore. (That kicks nobody.)
    zoe.tell(ToServer::Ban {
        user: bob_is.id,
        banned: false,
    })
    .await;
    let bans = zoe.wait_for(|heard| {
        if let ToClient::Bans(bans) = heard {
            Some(bans)
        } else {
            None
        }
    });
    assert_eq!(bans.await, []);
    assert_eq!(
        zoe.refused(ToServer::Ban {
            user: ada_is.id,
            banned: false
        })
        .await,
        Refusal::NotAllowed
    );
    assert!(matches!(
        bob.ask(register("bob", PASSWORD)).await,
        ToClient::Welcome { .. }
    ));
}

#[sqlx::test]
async fn admins_set_up_the_bot(pool: PgPool) {
    let folder = std::env::temp_dir().join(format!("koeyo-bot-{}", rand::random::<u64>()));
    let spotify = Spotify::new(&folder, None, None).unwrap();
    let options = Options {
        sign_up_password: Some(SIGN_UP_PASSWORD.into()),
        owner: Some("zoe".into()),
        bot: Some(Bot {
            name: "kun-bot".into(),
            library: std::sync::Arc::new(spotify.clone()),
            spotify: Some(spotify),
            pictures: None,
        }),
        ..Options::default()
    };
    let addr = serve(pool, options).await;
    let (mut zoe, _, channels) = newer(addr, "zoe").await;
    let nothing = MusicSetup::default();
    assert_eq!(
        zoe.hear().await,
        ToClient::MusicSetup {
            has: nothing,
            wanted: false
        }
    );
    let (mut ada, ..) = newer(addr, "ada").await;
    assert_eq!(
        ada.hear().await,
        ToClient::MusicSetup {
            has: nothing,
            wanted: false
        }
    );
    let of = |kind| {
        channels
            .iter()
            .find(|channel| channel.kind == kind)
            .unwrap()
            .id
    };
    let (text, voice) = (of(ChannelKind::Text), of(ChannelKind::Voice));
    // Whoever asks for a song is told what's missing; an admin is asked for it.
    let state = VoiceState {
        muted: false,
        deafened: false,
    };
    for (client, asked) in [(&mut ada, false), (&mut zoe, true)] {
        client.enter(voice, state).await;
        client.tell(post(text, "/play something")).await;
        let mut wanted = false;
        let said = client.wait_for(|heard| match heard {
            ToClient::MusicSetup { wanted: true, .. } => {
                wanted = true;
                None
            }
            ToClient::Posted(message) => Some(message.body),
            _ => None,
        });
        assert!(said.await.contains("I'm not connected to Spotify."));
        assert_eq!(wanted, asked);
    }
    let begin = || ToServer::SetUpMusic(SetUpMusic::Begin);
    assert_eq!(ada.refused(begin()).await, Refusal::NotAllowed);
    zoe.tell(begin()).await;
    let page = zoe.wait_for(|heard| {
        if let ToClient::SpotifyPage(page) = heard {
            Some(page)
        } else {
            None
        }
    });
    assert!(page.await.starts_with(SPOTIFY_PAGES));
    // Not an app's, and no login that was begun.
    zoe.tell(ToServer::SetUpMusic(SetUpMusic::App {
        id: "?".into(),
        secret: "?".into(),
    }))
    .await;
    assert!(matches!(zoe.hear().await, ToClient::MusicSetUp(Err(_))));
    let mut other = Client::connect(addr).await;
    other.ask(ToServer::LogIn(login("zoe", PASSWORD))).await;
    other
        .tell(ToServer::SetUpMusic(SetUpMusic::Finish {
            code: "x".into(),
        }))
        .await;
    assert!(matches!(other.hear().await, ToClient::MusicSetUp(Err(_))));
    let _ = std::fs::remove_dir_all(folder);
}
