//! What's kept in PostgreSQL.

use anyhow::{Context, Result};
use koeyo_common::proto::*;
use sqlx::{FromRow, PgPool, postgres::PgPoolOptions};
use std::time::Duration;

/// How long to wait for the database.
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct Db(PgPool);

/// A database whose tables are up to date.
impl From<PgPool> for Db {
    fn from(pool: PgPool) -> Self {
        Self(pool)
    }
}

/// A user's row, without the picture itself.
#[derive(FromRow)]
struct UserRow {
    id: i64,
    name: String,
    picture_id: Option<Vec<u8>>,
    bot: bool,
}

impl From<UserRow> for User {
    fn from(row: UserRow) -> Self {
        Self {
            id: UserId(row.id),
            name: row.name,
            picture: row.picture_id.and_then(picture_id),
            bot: row.bot,
        }
    }
}

fn picture_id(id: Vec<u8>) -> Option<PictureId> {
    id.try_into().ok().map(PictureId)
}

/// A user, as logging in needs it.
pub struct Account {
    pub user: User,
    /// The password's hash.
    pub password: String,
}

impl Db {
    /// Connects to the database at `url`, and brings its tables up to date.
    pub async fn connect(url: &str) -> Result<Self> {
        let pool = PgPoolOptions::new()
            .acquire_timeout(TIMEOUT)
            .connect(url)
            .await
            .context("can't connect to the database")?;
        sqlx::migrate!()
            .run(&pool)
            .await
            .context("can't bring the database up to date")?;
        Ok(Self(pool))
    }

    /// Adds a user, unless there's one of that name.
    pub async fn add_user(&self, name: &str, password: &str) -> Result<Option<User>> {
        let id: Option<i64> = sqlx::query_scalar(
            "INSERT INTO users (name, password) VALUES ($1, $2)
             ON CONFLICT (lower(name)) DO NOTHING RETURNING id",
        )
        .bind(name)
        .bind(password)
        .fetch_optional(&self.0)
        .await?;
        Ok(id.map(|id| User {
            id: UserId(id),
            name: name.to_owned(),
            picture: None,
            bot: false,
        }))
    }

    /// The server's own user, by this name from now on.
    pub async fn bot(&self, name: &str) -> Result<User> {
        let renamed = "UPDATE users SET name = $1 WHERE bot RETURNING id, name, picture_id, bot";
        let renamed: Option<UserRow> = sqlx::query_as(renamed)
            .bind(name)
            .fetch_optional(&self.0)
            .await?;
        if let Some(bot) = renamed {
            return Ok(bot.into());
        }
        // (No password has this hash.)
        let new = "INSERT INTO users (name, password, bot) VALUES ($1, '', true)
             RETURNING id, name, picture_id, bot";
        let new: UserRow = sqlx::query_as(new).bind(name).fetch_one(&self.0).await?;
        Ok(new.into())
    }

    /// Changes a user's picture. Returns what it's known by.
    pub async fn set_picture(
        &self,
        user: UserId,
        picture: Option<&[u8]>,
    ) -> Result<Option<PictureId>> {
        let set = "UPDATE users SET picture = $2 WHERE id = $1 RETURNING picture_id";
        let id: Option<Vec<u8>> = sqlx::query_scalar(set)
            .bind(user.0)
            .bind(picture)
            .fetch_one(&self.0)
            .await?;
        Ok(id.and_then(picture_id))
    }

    /// The picture that someone has.
    pub async fn picture(&self, id: PictureId) -> Result<Option<Vec<u8>>> {
        let picture = "SELECT picture FROM users WHERE picture_id = $1 LIMIT 1";
        let picture = sqlx::query_scalar(picture).bind(&id.0[..]);
        Ok(picture.fetch_optional(&self.0).await?.flatten())
    }

    pub async fn account(&self, name: &str) -> Result<Option<Account>> {
        #[derive(FromRow)]
        struct Row {
            #[sqlx(flatten)]
            user: UserRow,
            password: String,
        }
        let row: Option<Row> = sqlx::query_as(
            "SELECT id, name, picture_id, bot, password FROM users
             WHERE lower(name) = lower($1) AND NOT bot",
        )
        .bind(name)
        .fetch_optional(&self.0)
        .await?;
        Ok(row.map(|row| Account {
            user: row.user.into(),
            password: row.password,
        }))
    }

    pub async fn channels(&self) -> Result<Vec<Channel>> {
        let rows: Vec<(i64, String, bool)> =
            sqlx::query_as("SELECT id, name, kind = 'voice' FROM channels ORDER BY position, id")
                .fetch_all(&self.0)
                .await?;
        let channel = |(id, name, voice)| Channel {
            id: ChannelId(id),
            name,
            kind: match voice {
                true => ChannelKind::Voice,
                false => ChannelKind::Text,
            },
        };
        Ok(rows.into_iter().map(channel).collect())
    }

    pub async fn is_voice_channel(&self, channel: ChannelId) -> Result<bool> {
        let is = "SELECT EXISTS (SELECT FROM channels WHERE id = $1 AND kind = 'voice')";
        let is = sqlx::query_scalar(is).bind(channel.0);
        Ok(is.fetch_one(&self.0).await?)
    }

    /// Keeps a message, unless there's no such text channel.
    pub async fn post(
        &self,
        author: &User,
        channel: ChannelId,
        body: &str,
    ) -> Result<Option<Message>> {
        let row: Option<(i64, i64)> = sqlx::query_as(
            "INSERT INTO messages (channel, author, body)
             SELECT id, $2, $3 FROM channels WHERE id = $1 AND kind = 'text'
             RETURNING id, (extract(epoch FROM sent) * 1000)::bigint",
        )
        .bind(channel.0)
        .bind(author.id.0)
        .bind(body)
        .fetch_optional(&self.0)
        .await?;
        Ok(row.map(|(id, sent_ms)| Message {
            id: MessageId(id),
            channel,
            author: author.clone(),
            sent_ms,
            body: body.to_owned(),
        }))
    }

    /// The newest messages of a channel (of those before `before`), oldest first: up to
    /// [`HISTORY_PAGE`], and whether there are older ones.
    pub async fn history(
        &self,
        channel: ChannelId,
        before: Option<MessageId>,
    ) -> Result<(Vec<Message>, bool)> {
        // One more than a page tells whether there are more.
        #[derive(FromRow)]
        struct Row {
            #[sqlx(flatten)]
            author: UserRow,
            message: i64,
            sent_ms: i64,
            body: String,
        }
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT u.id, u.name, u.picture_id, u.bot, m.id AS message, m.body,
                (extract(epoch FROM m.sent) * 1000)::bigint AS sent_ms
             FROM messages m JOIN users u ON u.id = m.author
             WHERE m.channel = $1 AND m.id < $2
             ORDER BY m.id DESC LIMIT $3",
        )
        .bind(channel.0)
        .bind(before.map_or(i64::MAX, |id| id.0))
        .bind(HISTORY_PAGE as i64 + 1)
        .fetch_all(&self.0)
        .await?;
        let more = rows.len() > HISTORY_PAGE;
        let message = |row: Row| Message {
            id: MessageId(row.message),
            channel,
            author: row.author.into(),
            sent_ms: row.sent_ms,
            body: row.body,
        };
        let mut messages: Vec<_> = rows.into_iter().take(HISTORY_PAGE).map(message).collect();
        messages.reverse();
        Ok((messages, more))
    }
}
