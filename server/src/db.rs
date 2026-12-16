//! What's kept in PostgreSQL.

use anyhow::{Context, Result};
use koeyo_common::proto::*;
use sqlx::{PgPool, postgres::PgPoolOptions};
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
        }))
    }

    pub async fn account(&self, name: &str) -> Result<Option<Account>> {
        let row: Option<(i64, String, String)> =
            sqlx::query_as("SELECT id, name, password FROM users WHERE lower(name) = lower($1)")
                .bind(name)
                .fetch_optional(&self.0)
                .await?;
        Ok(row.map(|(id, name, password)| Account {
            user: User {
                id: UserId(id),
                name,
            },
            password,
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
        let rows: Vec<(i64, i64, String, i64, String)> = sqlx::query_as(
            "SELECT m.id, u.id, u.name, (extract(epoch FROM m.sent) * 1000)::bigint, m.body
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
        let message = |(id, author, name, sent_ms, body)| Message {
            id: MessageId(id),
            channel,
            author: User {
                id: UserId(author),
                name,
            },
            sent_ms,
            body,
        };
        let mut messages: Vec<_> = rows.into_iter().take(HISTORY_PAGE).map(message).collect();
        messages.reverse();
        Ok((messages, more))
    }
}
