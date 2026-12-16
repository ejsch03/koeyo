//! Clients against a server, over QUIC. Each test gets a database of its own, made on the
//! PostgreSQL server that `DATABASE_URL` tells:
//! `DATABASE_URL=postgres://... cargo test -p koeyo-server`

use koeyo_common::{
    net::{self, Identity},
    proto::*,
    voice::{self, Packet},
    wire::{self, MAX_TO_CLIENT, Reader},
};
use koeyo_server::{Db, Server};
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
    let server = Server::new(endpoint, Db::from(pool), sign_up_password.map(Into::into));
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

    fn say(&self, words: &'static str) {
        let opus = words.into();
        let packet = Packet {
            time: 7,
            last: false,
            held: false,
            opus,
        };
        self.connection.send_datagram(packet.encode()).unwrap();
    }

    /// What someone says.
    async fn hears(&self) -> (SessionId, String) {
        let heard = timeout(Duration::from_secs(10), self.connection.read_datagram()).await;
        let datagram = heard.expect("nothing was said").unwrap();
        let (from, packet) = voice::passed_on(datagram).unwrap();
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
