//! What's kept in PostgreSQL.

use anyhow::{Context, Result};
use koeyo_common::proto::*;
use sqlx::{FromRow, PgPool, postgres::PgPoolOptions};
use std::{collections::HashMap, time::Duration};

/// How long to wait for the database.
const TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct Db(PgPool);

/// That name is someone else's.
#[derive(Debug)]
pub struct Taken;

/// How late after posting a message may still be changed without that showing, as PostgreSQL
/// writes it.
macro_rules! unnoticed {
    () => {
        "interval '15 seconds'"
    };
}

/// Whether someone with an account may use it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Member,
    /// They may sign up again.
    Kicked,
    Banned,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Self::Member => "member",
            Self::Kicked => "kicked",
            Self::Banned => "banned",
        }
    }

    /// (Whatever isn't known doesn't let anyone in.)
    fn named(name: &str) -> Self {
        match name {
            "member" => Self::Member,
            "kicked" => Self::Kicked,
            _ => Self::Banned,
        }
    }
}

/// A database whose tables are up to date.
impl From<PgPool> for Db {
    fn from(pool: PgPool) -> Self {
        Self(pool)
    }
}

/// A user's row, without the picture itself.
#[derive(Clone, FromRow)]
struct UserRow {
    id: i64,
    name: String,
    picture_id: Option<Vec<u8>>,
    bot: bool,
    role: String,
}

/// What [`UserRow`] is read from.
macro_rules! user {
    () => {
        "id, name, picture_id, bot, role"
    };
}

impl From<UserRow> for User {
    fn from(row: UserRow) -> Self {
        Self {
            id: UserId(row.id),
            name: row.name,
            picture: row.picture_id.and_then(picture_id),
            bot: row.bot,
            role: match row.role.as_str() {
                "owner" => Role::Owner,
                "admin" => Role::Admin,
                _ => Role::Member,
            },
        }
    }
}

fn role_name(role: Role) -> &'static str {
    match role {
        Role::Owner => "owner",
        Role::Admin => "admin",
        Role::Member => "member",
    }
}

fn picture_id(id: Vec<u8>) -> Option<PictureId> {
    id.try_into().ok().map(PictureId)
}

/// What a bot's message has besides words.
#[derive(Default)]
pub struct Extra {
    pub card: Option<Card>,
    pub asked: Option<Asked>,
}

/// A user, as logging in needs it.
pub struct Account {
    pub user: User,
    /// The password's hash.
    pub password: String,
    pub status: Status,
}

/// A page of a channel's messages.
pub struct Page {
    pub messages: Vec<Message>,
    /// Whether there are older ones.
    pub more: bool,
    /// Those of them that show that they were edited.
    pub edited: Vec<MessageId>,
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
    pub async fn add_user(&self, name: &str, password: &str, role: Role) -> Result<Option<User>> {
        let id: Option<i64> = sqlx::query_scalar(
            "INSERT INTO users (name, password, role) VALUES ($1, $2, $3)
             ON CONFLICT (lower(name)) DO NOTHING RETURNING id",
        )
        .bind(name)
        .bind(password)
        .bind(role_name(role))
        .fetch_optional(&self.0)
        .await?;
        Ok(id.map(|id| User {
            id: UserId(id),
            name: name.to_owned(),
            picture: None,
            bot: false,
            role,
        }))
    }

    /// Makes the user of this name the owner, and nobody else. Returns the owner, if there's
    /// such a user yet. (Whoever became the owner by this name is it, also by another.)
    pub async fn set_owner(&self, name: Option<&str>) -> Result<Option<User>> {
        let owner = concat!(
            "SELECT ",
            user!(),
            " FROM users WHERE role = 'owner'
             AND EXISTS (SELECT FROM server WHERE lower(owner_name) = lower($1))"
        );
        let owner: Option<UserRow> = sqlx::query_as(owner)
            .bind(name)
            .fetch_optional(&self.0)
            .await?;
        if let Some(owner) = owner {
            return Ok(Some(owner.into()));
        }
        sqlx::query("UPDATE server SET owner_name = $1")
            .bind(name)
            .execute(&self.0)
            .await?;
        let set = concat!("UPDATE users SET role = CASE WHEN lower(name) = lower($1) THEN 'owner' ELSE 'member' END,
                status = CASE WHEN lower(name) = lower($1) THEN 'member' ELSE status END
             WHERE NOT bot AND (role = 'owner' OR lower(name) = lower($1)) RETURNING ", user!());
        let changed: Vec<UserRow> = sqlx::query_as(set).bind(name).fetch_all(&self.0).await?;
        let mut changed = changed.into_iter().map(User::from);
        Ok(changed.find(|user| user.role == Role::Owner))
    }

    /// Whether the server has its owner, by whatever name.
    pub async fn has_owner(&self) -> Result<bool> {
        let has = sqlx::query_scalar("SELECT EXISTS (SELECT FROM users WHERE role = 'owner')");
        Ok(has.fetch_one(&self.0).await?)
    }

    /// Makes someone a member again who was one before.
    pub async fn take_back(&self, user: UserId) -> Result<()> {
        sqlx::query("UPDATE users SET status = 'member' WHERE id = $1 AND status = 'kicked'")
            .bind(user.0)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    /// Takes someone off the server, by status, or changes that of someone who isn't on it. What
    /// logs them in is forgotten, and that they were an admin. `false` for the owner and the bot,
    /// and for whom that status changes nothing.
    pub async fn remove_user(&self, user: UserId, status: Status) -> Result<bool> {
        let mut tx = self.0.begin().await?;
        let removed = sqlx::query(
            "UPDATE users SET status = $2, role = 'member'
             WHERE id = $1 AND status <> $2 AND role <> 'owner' AND NOT bot",
        )
        .bind(user.0)
        .bind(status.name())
        .execute(&mut *tx)
        .await?;
        sqlx::query("DELETE FROM tokens t USING users u WHERE t.user_id = $1 AND u.id = $1 AND u.status <> 'member'")
            .bind(user.0)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(removed.rows_affected() == 1)
    }

    /// Lets someone sign up again, if they're banned.
    pub async fn unban(&self, user: UserId) -> Result<bool> {
        let unbanned =
            sqlx::query("UPDATE users SET status = 'kicked' WHERE id = $1 AND status = 'banned'");
        Ok(unbanned
            .bind(user.0)
            .execute(&self.0)
            .await?
            .rows_affected()
            == 1)
    }

    pub async fn is_member(&self, user: UserId) -> Result<bool> {
        let is = "SELECT EXISTS (SELECT FROM users WHERE id = $1 AND status = 'member')";
        Ok(sqlx::query_scalar(is)
            .bind(user.0)
            .fetch_one(&self.0)
            .await?)
    }

    pub async fn banned(&self) -> Result<Vec<User>> {
        let banned = concat!(
            "SELECT ",
            user!(),
            " FROM users WHERE status = 'banned' ORDER BY lower(name)"
        );
        let rows: Vec<UserRow> = sqlx::query_as(banned).fetch_all(&self.0).await?;
        Ok(rows.into_iter().map(User::from).collect())
    }

    /// Makes someone an admin, or a member. Not the owner, nor the bot.
    pub async fn set_admin(&self, user: UserId, admin: bool) -> Result<Option<User>> {
        let role = role_name(if admin { Role::Admin } else { Role::Member });
        let set = concat!(
            "UPDATE users SET role = $2 WHERE id = $1 AND NOT bot AND role <> 'owner'
             RETURNING ",
            user!()
        );
        let user: Option<UserRow> = sqlx::query_as(set)
            .bind(user.0)
            .bind(role)
            .fetch_optional(&self.0)
            .await?;
        Ok(user.map(User::from))
    }

    /// Everyone on the server, the bot too.
    pub async fn users(&self) -> Result<Vec<User>> {
        let all = concat!(
            "SELECT ",
            user!(),
            " FROM users WHERE status = 'member' ORDER BY lower(name)"
        );
        let rows: Vec<UserRow> = sqlx::query_as(all).fetch_all(&self.0).await?;
        Ok(rows.into_iter().map(User::from).collect())
    }

    /// What the owner decided of the server.
    pub async fn server(&self) -> Result<ServerInfo> {
        let row: (Option<String>, Option<Vec<u8>>) =
            sqlx::query_as("SELECT name, icon_id FROM server")
                .fetch_one(&self.0)
                .await?;
        Ok(ServerInfo {
            name: row.0,
            icon: row.1.and_then(picture_id),
        })
    }

    pub async fn set_server_name(&self, name: Option<&str>) -> Result<ServerInfo> {
        sqlx::query("UPDATE server SET name = $1")
            .bind(name)
            .execute(&self.0)
            .await?;
        self.server().await
    }

    pub async fn set_server_icon(&self, icon: Option<&[u8]>) -> Result<ServerInfo> {
        sqlx::query("UPDATE server SET icon = $1")
            .bind(icon)
            .execute(&self.0)
            .await?;
        self.server().await
    }

    /// The server's own user: by this name if it's new. (The owner may have renamed it since.)
    pub async fn bot(&self, name: &str) -> Result<User> {
        let found = concat!(
            "SELECT ",
            user!(),
            " FROM users WHERE bot ORDER BY id LIMIT 1"
        );
        let found: Option<UserRow> = sqlx::query_as(found).fetch_optional(&self.0).await?;
        if let Some(bot) = found {
            return Ok(bot.into());
        }
        // (No password has this hash.)
        let new = concat!(
            "INSERT INTO users (name, password, bot) VALUES ($1, '', true) RETURNING ",
            user!()
        );
        let new: UserRow = sqlx::query_as(new).bind(name).fetch_one(&self.0).await?;
        Ok(new.into())
    }

    /// Renames someone, or a bot. Returns who they are now: `Err` if the name is someone else's,
    /// `None` if there's no such user, or no such bot.
    pub async fn rename(
        &self,
        user: UserId,
        bot: bool,
        name: &str,
    ) -> Result<Result<Option<User>, Taken>> {
        let renamed = concat!(
            "UPDATE users SET name = $3 WHERE id = $1 AND bot = $2 RETURNING ",
            user!()
        );
        let renamed = sqlx::query_as(renamed).bind(user.0).bind(bot).bind(name);
        let renamed: Result<Option<UserRow>, sqlx::Error> = renamed.fetch_optional(&self.0).await;
        match renamed {
            Ok(renamed) => Ok(Ok(renamed.map(User::from))),
            Err(e)
                if e.as_database_error()
                    .is_some_and(|e| e.is_unique_violation()) =>
            {
                Ok(Err(Taken))
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Changes a user's picture. Returns who they are now.
    pub async fn set_picture(&self, user: UserId, picture: Option<&[u8]>) -> Result<User> {
        let set = concat!(
            "UPDATE users SET picture = $2 WHERE id = $1 RETURNING ",
            user!()
        );
        let user: UserRow = sqlx::query_as(set)
            .bind(user.0)
            .bind(picture)
            .fetch_one(&self.0)
            .await?;
        Ok(user.into())
    }

    /// A picture that someone has, or the server.
    pub async fn picture(&self, id: PictureId) -> Result<Option<Vec<u8>>> {
        let picture = "SELECT picture FROM users WHERE picture_id = $1
             UNION ALL SELECT icon FROM server WHERE icon_id = $1 LIMIT 1";
        let picture = sqlx::query_scalar(picture).bind(&id.0[..]);
        Ok(picture.fetch_optional(&self.0).await?.flatten())
    }

    pub async fn account(&self, name: &str) -> Result<Option<Account>> {
        #[derive(FromRow)]
        struct Row {
            #[sqlx(flatten)]
            user: UserRow,
            password: String,
            status: String,
        }
        let row: Option<Row> = sqlx::query_as(concat!(
            "SELECT ",
            user!(),
            ", password, status FROM users WHERE lower(name) = lower($1) AND NOT bot"
        ))
        .bind(name)
        .fetch_optional(&self.0)
        .await?;
        Ok(row.map(|row| Account {
            user: row.user.into(),
            password: row.password,
            status: Status::named(&row.status),
        }))
    }

    /// The categories, and the channels in the order they show: the music channel first (if
    /// there's a bot to play), then those without a category, then those of each category.
    pub async fn layout(&self, music: bool) -> Result<(Vec<Category>, Vec<Channel>)> {
        let rows: Vec<(i64, String)> =
            sqlx::query_as("SELECT id, name FROM categories ORDER BY position, id")
                .fetch_all(&self.0)
                .await?;
        let category = |(id, name)| Category {
            id: CategoryId(id),
            name,
        };
        let categories = rows.into_iter().map(category).collect();
        let rows: Vec<(i64, String, String, Option<i64>)> = sqlx::query_as(
            "SELECT ch.id, ch.name, ch.kind, ch.category FROM channels ch
             LEFT JOIN categories c ON c.id = ch.category
             WHERE ch.kind <> 'music' OR $1
             ORDER BY ch.kind = 'music' DESC, c.id IS NOT NULL, c.position, c.id, ch.position, ch.id",
        )
        .bind(music)
        .fetch_all(&self.0)
        .await?;
        let channel = |(id, name, kind, category): (i64, String, String, Option<i64>)| Channel {
            id: ChannelId(id),
            name,
            kind: match kind.as_str() {
                "voice" => ChannelKind::Voice,
                "music" => ChannelKind::Music,
                _ => ChannelKind::Text,
            },
            category: category.map(CategoryId),
        };
        Ok((categories, rows.into_iter().map(channel).collect()))
    }

    /// The channel where the bot is shown what to play.
    pub async fn music_channel(&self) -> Result<ChannelId> {
        let id = sqlx::query_scalar("SELECT id FROM channels WHERE kind = 'music'");
        Ok(ChannelId(id.fetch_one(&self.0).await?))
    }

    pub async fn add_category(&self, name: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO categories (name, position)
             SELECT $1, coalesce(max(position) + 1, 0) FROM categories",
        )
        .bind(name)
        .execute(&self.0)
        .await?;
        Ok(())
    }

    /// Adds a text or voice channel at the end of its category. `false` if there's no such
    /// category.
    pub async fn add_channel(
        &self,
        name: &str,
        voice: bool,
        category: Option<CategoryId>,
    ) -> Result<bool> {
        let added = sqlx::query(
            "INSERT INTO channels (name, kind, category, position)
             SELECT $1, $2, $3, coalesce(max(position) + 1, 0) FROM channels
             WHERE category IS NOT DISTINCT FROM $3 AND kind <> 'music'
             -- (Not in the WHERE: with max(), there would be a row all the same.)
             HAVING $3 IS NULL OR EXISTS (SELECT FROM categories WHERE id = $3)",
        )
        .bind(name)
        .bind(if voice { "voice" } else { "text" })
        .bind(category.map(|c| c.0))
        .execute(&self.0)
        .await?;
        Ok(added.rows_affected() == 1)
    }

    /// `false` if there's no such category.
    pub async fn rename_category(&self, id: CategoryId, name: &str) -> Result<bool> {
        let renamed = sqlx::query("UPDATE categories SET name = $2 WHERE id = $1")
            .bind(id.0)
            .bind(name)
            .execute(&self.0)
            .await?;
        Ok(renamed.rows_affected() == 1)
    }

    pub async fn rename_channel(&self, id: ChannelId, name: &str) -> Result<bool> {
        let renamed = sqlx::query("UPDATE channels SET name = $2 WHERE id = $1")
            .bind(id.0)
            .bind(name)
            .execute(&self.0)
            .await?;
        Ok(renamed.rows_affected() == 1)
    }

    /// Its channels stay, without a category.
    pub async fn remove_category(&self, id: CategoryId) -> Result<bool> {
        let removed = sqlx::query("DELETE FROM categories WHERE id = $1")
            .bind(id.0)
            .execute(&self.0)
            .await?;
        Ok(removed.rows_affected() == 1)
    }

    /// Removes a channel, but not the music channel. Returns whether it was a voice channel,
    /// if there was one.
    pub async fn remove_channel(&self, id: ChannelId) -> Result<Option<bool>> {
        let removed =
            "DELETE FROM channels WHERE id = $1 AND kind <> 'music' RETURNING kind = 'voice'";
        let removed = sqlx::query_scalar(removed).bind(id.0);
        Ok(removed.fetch_optional(&self.0).await?)
    }

    /// Puts all categories in this order. `false` if those aren't all of them.
    pub async fn arrange_categories(&self, order: &[CategoryId]) -> Result<bool> {
        let mut tx = self.0.begin().await?;
        let all: Vec<i64> = sqlx::query_scalar("SELECT id FROM categories FOR UPDATE")
            .fetch_all(&mut *tx)
            .await?;
        if !same(&all, order.iter().map(|id| id.0)) {
            return Ok(false);
        }
        for (position, id) in order.iter().enumerate() {
            sqlx::query("UPDATE categories SET position = $2 WHERE id = $1")
                .bind(id.0)
                .bind(position as i32)
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    /// Puts all channels but the music channel in this order, each in that category. `false`
    /// if those aren't all of them, or a category isn't there.
    pub async fn arrange_channels(
        &self,
        order: &[(ChannelId, Option<CategoryId>)],
    ) -> Result<bool> {
        let mut tx = self.0.begin().await?;
        let all: Vec<i64> =
            sqlx::query_scalar("SELECT id FROM channels WHERE kind <> 'music' FOR UPDATE")
                .fetch_all(&mut *tx)
                .await?;
        let categories: Vec<i64> = sqlx::query_scalar("SELECT id FROM categories FOR UPDATE")
            .fetch_all(&mut *tx)
            .await?;
        let known =
            |category: &Option<CategoryId>| category.is_none_or(|c| categories.contains(&c.0));
        if !same(&all, order.iter().map(|(id, _)| id.0)) || !order.iter().all(|(_, c)| known(c)) {
            return Ok(false);
        }
        for (position, (id, category)) in order.iter().enumerate() {
            sqlx::query("UPDATE channels SET position = $2, category = $3 WHERE id = $1")
                .bind(id.0)
                .bind(position as i32)
                .bind(category.map(|c| c.0))
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    pub async fn is_voice_channel(&self, channel: ChannelId) -> Result<bool> {
        let is = "SELECT EXISTS (SELECT FROM channels WHERE id = $1 AND kind = 'voice')";
        let is = sqlx::query_scalar(is).bind(channel.0);
        Ok(is.fetch_one(&self.0).await?)
    }

    /// Keeps a message, with files that its author sent for it, unless there's no such text
    /// channel (or music channel). `Err(NotSent)` if those files aren't theirs to post.
    pub async fn post(
        &self,
        author: &User,
        channel: ChannelId,
        body: &str,
        reply: Option<MessageId>,
        files: &[FileId],
        extra: Extra,
    ) -> Result<Result<Message, Refusal>> {
        let mut tx = self.0.begin().await?;
        let card = extra.card.as_ref().map(serde_json::to_string).transpose()?;
        let row: Option<(i64, i64)> = sqlx::query_as(
            "INSERT INTO messages (channel, author, body, reply, card, asked_by, asked)
             SELECT id, $2, $3, $4, $5, $6, $7 FROM channels WHERE id = $1 AND kind IN ('text', 'music')
             RETURNING id, (extract(epoch FROM sent) * 1000)::bigint",
        )
        .bind(channel.0)
        .bind(author.id.0)
        .bind(body)
        .bind(reply.map(|id| id.0))
        .bind(card)
        .bind(extra.asked.as_ref().map(|asked| asked.by.id.0))
        .bind(extra.asked.as_ref().map(|asked| asked.command.clone()))
        .fetch_optional(&mut *tx)
        .await?;
        let Some((id, sent_ms)) = row else {
            return Ok(Err(Refusal::NoSuchChannel));
        };
        let ids: Vec<i64> = files.iter().map(|file| file.0).collect();
        let attached = sqlx::query(
            "UPDATE files SET message = $1 WHERE id = ANY($2) AND uploader = $3 AND message IS NULL",
        )
        .bind(id)
        .bind(&ids)
        .bind(author.id.0)
        .execute(&mut *tx)
        .await?;
        if attached.rows_affected() != ids.len() as u64 {
            return Ok(Err(Refusal::NotSent));
        }
        let mut message = Message {
            id: MessageId(id),
            channel,
            author: author.clone(),
            sent_ms,
            body: body.to_owned(),
            reply: reply.map(|id| Reply {
                id,
                author: None,
                snippet: String::new(),
            }),
            files: Vec::new(),
            reactions: Vec::new(),
            card: extra.card,
            asked: extra.asked,
        };
        let mut messages = [message];
        fill(&mut tx, &mut messages, true).await?;
        [message] = messages;
        tx.commit().await?;
        Ok(Ok(message))
    }

    /// Changes what a message says, if it's `by`'s: where it is, and whether it shows that it was
    /// edited.
    pub async fn edit(
        &self,
        id: MessageId,
        by: UserId,
        body: &str,
    ) -> Result<Result<(ChannelId, bool), Refusal>> {
        let edited: Option<(i64, bool)> = sqlx::query_as(concat!(
            "UPDATE messages m SET body = $3,
                edited = m.edited OR (m.body <> $3 AND now() - m.sent > ", unnoticed!(), ")
             WHERE id = $1 AND author = $2 AND ($3 <> '' OR EXISTS (SELECT FROM files WHERE message = m.id))
             RETURNING channel, edited"
        ))
        .bind(id.0)
        .bind(by.0)
        .bind(body)
        .fetch_optional(&self.0)
        .await?;
        if let Some((channel, shows)) = edited {
            return Ok(Ok((ChannelId(channel), shows)));
        }
        let author = sqlx::query_scalar("SELECT author FROM messages WHERE id = $1").bind(id.0);
        let author: Option<i64> = author.fetch_optional(&self.0).await?;
        Ok(Err(match author {
            None => Refusal::NoSuchMessage,
            Some(author) if author != by.0 => Refusal::NotAllowed,
            Some(_) => Refusal::BadBody,
        }))
    }

    /// Removes a message, if `by` may: what it was in, and who wrote it.
    pub async fn delete(&self, id: MessageId, by: &User) -> Result<Result<ChannelId, Refusal>> {
        let anyone = by.role >= Role::Admin;
        let deleted: Option<i64> = sqlx::query_scalar(
            "DELETE FROM messages WHERE id = $1 AND (author = $2 OR $3) RETURNING channel",
        )
        .bind(id.0)
        .bind(by.id.0)
        .bind(anyone)
        .fetch_optional(&self.0)
        .await?;
        if let Some(channel) = deleted {
            return Ok(Ok(ChannelId(channel)));
        }
        let there = sqlx::query_scalar("SELECT EXISTS (SELECT FROM messages WHERE id = $1)");
        Ok(Err(match there.bind(id.0).fetch_one(&self.0).await? {
            true => Refusal::NotAllowed,
            false => Refusal::NoSuchMessage,
        }))
    }

    /// Puts an emoji under a message, or takes it away: what's under it then, and where it is.
    pub async fn react(
        &self,
        id: MessageId,
        by: UserId,
        emoji: &str,
        on: bool,
    ) -> Result<Result<(ChannelId, Vec<Reaction>), Refusal>> {
        let mut tx = self.0.begin().await?;
        let channel: Option<i64> =
            sqlx::query_scalar("SELECT channel FROM messages WHERE id = $1 FOR UPDATE")
                .bind(id.0)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(channel) = channel else {
            return Ok(Err(Refusal::NoSuchMessage));
        };
        if on {
            let kinds: i64 = sqlx::query_scalar(
                "SELECT count(DISTINCT emoji) FROM reactions WHERE message = $1 AND emoji <> $2",
            )
            .bind(id.0)
            .bind(emoji)
            .fetch_one(&mut *tx)
            .await?;
            if kinds >= MAX_REACTIONS as i64 {
                return Ok(Err(Refusal::TooManyReactions));
            }
            sqlx::query("INSERT INTO reactions (message, emoji, by_user) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING")
                .bind(id.0)
                .bind(emoji)
                .bind(by.0)
                .execute(&mut *tx)
                .await?;
        } else {
            sqlx::query("DELETE FROM reactions WHERE message = $1 AND emoji = $2 AND by_user = $3")
                .bind(id.0)
                .bind(emoji)
                .bind(by.0)
                .execute(&mut *tx)
                .await?;
        }
        let mut reactions = reactions(&mut tx, &[id.0]).await?;
        tx.commit().await?;
        Ok(Ok((
            ChannelId(channel),
            reactions.remove(&id.0).unwrap_or_default(),
        )))
    }

    /// Keeps a file that someone sent, until it's posted. `image` is how big it is, if it's
    /// a picture.
    pub async fn keep_file(
        &self,
        by: UserId,
        name: &str,
        content: &[u8],
        image: Option<(u32, u32)>,
    ) -> Result<File> {
        let id = sqlx::query_scalar(
            "INSERT INTO files (uploader, name, size, width, height, content)
             VALUES ($1, $2, $3, $4, $5, $6) RETURNING id",
        )
        .bind(by.0)
        .bind(name)
        .bind(content.len() as i64)
        .bind(image.map(|(width, _)| width as i32))
        .bind(image.map(|(_, height)| height as i32))
        .bind(content)
        .fetch_one(&self.0)
        .await?;
        Ok(File {
            id: FileId(id),
            name: name.to_owned(),
            size: content.len() as u64,
            image,
        })
    }

    /// A file that was posted, or that `by` sent and may yet post.
    pub async fn file(&self, id: FileId, by: UserId) -> Result<Option<Vec<u8>>> {
        let content = sqlx::query_scalar(
            "SELECT content FROM files WHERE id = $1 AND (message IS NOT NULL OR uploader = $2)",
        )
        .bind(id.0)
        .bind(by.0)
        .fetch_optional(&self.0)
        .await?;
        Ok(content)
    }

    /// Forgets files that were sent a day ago and never posted.
    pub async fn forget_unposted(&self) -> Result<u64> {
        let forgotten =
            "DELETE FROM files WHERE message IS NULL AND uploaded < now() - interval '1 day'";
        Ok(sqlx::query(forgotten)
            .execute(&self.0)
            .await?
            .rows_affected())
    }

    /// Keeps a token that logs `user` in: its SHA-256.
    pub async fn keep_token(&self, user: UserId, hash: &[u8]) -> Result<()> {
        sqlx::query("INSERT INTO tokens (hash, user_id) VALUES ($1, $2)")
            .bind(hash)
            .bind(user.0)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    /// Who a token logs in, if it's known and was used in the last 90 days.
    pub async fn token(&self, hash: &[u8]) -> Result<Option<User>> {
        let user: Option<UserRow> = sqlx::query_as(concat!(
            "UPDATE tokens t SET used = now() FROM users u
             WHERE t.hash = $1 AND u.id = t.user_id AND t.used > now() - interval '90 days'
             RETURNING u.",
            "id, u.name, u.picture_id, u.bot, u.role"
        ))
        .bind(hash)
        .fetch_optional(&self.0)
        .await?;
        Ok(user.map(User::from))
    }

    /// The hash of a user's password.
    pub async fn password(&self, user: UserId) -> Result<Option<String>> {
        let password = "SELECT password FROM users WHERE id = $1 AND NOT bot";
        Ok(sqlx::query_scalar(password)
            .bind(user.0)
            .fetch_optional(&self.0)
            .await?)
    }

    /// Gives a user another password, by its hash, and forgets their tokens but for `keep`.
    pub async fn set_password(&self, user: UserId, password: &str, keep: &[u8]) -> Result<()> {
        let mut change = self.0.begin().await?;
        sqlx::query("UPDATE users SET password = $2 WHERE id = $1 AND NOT bot")
            .bind(user.0)
            .bind(password)
            .execute(&mut *change)
            .await?;
        sqlx::query("DELETE FROM tokens WHERE user_id = $1 AND hash <> $2")
            .bind(user.0)
            .bind(keep)
            .execute(&mut *change)
            .await?;
        change.commit().await?;
        Ok(())
    }

    pub async fn forget_token(&self, hash: &[u8]) -> Result<()> {
        sqlx::query("DELETE FROM tokens WHERE hash = $1")
            .bind(hash)
            .execute(&self.0)
            .await?;
        Ok(())
    }

    /// Someone has seen what's in a text channel, up to this message.
    pub async fn see(&self, user: UserId, channel: ChannelId, message: MessageId) -> Result<()> {
        // (No further than there are messages: those that come later aren't seen yet.)
        sqlx::query(
            "INSERT INTO seen (user_id, channel, message)
             SELECT $1, m.channel, max(m.id) FROM messages m
             WHERE m.channel = $2 AND m.id <= $3 GROUP BY m.channel
             ON CONFLICT (user_id, channel) DO UPDATE SET message = greatest(seen.message, excluded.message)",
        )
        .bind(user.0)
        .bind(channel.0)
        .bind(message.0)
        .execute(&self.0)
        .await?;
        Ok(())
    }

    /// The text channels with others' messages that someone hasn't seen.
    pub async fn missed(&self, user: &User) -> Result<Vec<Missed>> {
        let news: Vec<(i64, i64)> = sqlx::query_as(
            "SELECT c.id, s.message FROM users u CROSS JOIN channels c
             LEFT JOIN seen ON seen.user_id = u.id AND seen.channel = c.id
             CROSS JOIN LATERAL (SELECT coalesce(seen.message, (
                 SELECT max(m.id) FROM messages m WHERE m.channel = c.id AND m.sent <= u.created
             ), 0) AS message) s
             WHERE u.id = $1 AND c.kind <> 'voice' AND EXISTS (
                 SELECT FROM messages m WHERE m.channel = c.id AND m.id > s.message AND m.author <> $1
             )
             ORDER BY c.position, c.id",
        )
        .bind(user.id.0)
        .fetch_all(&self.0)
        .await?;
        if news.is_empty() {
            return Ok(Vec::new());
        }
        let (channels, seen): (Vec<i64>, Vec<i64>) = news.iter().copied().unzip();
        let mut calls: Vec<(i64, i64, i64, String)> = sqlx::query_as(
            "SELECT m.channel, m.id, m.author, m.body
             FROM unnest($2::bigint[], $3::bigint[]) AS n (channel, seen)
             JOIN messages m ON m.channel = n.channel AND m.id > n.seen
             WHERE m.author <> $1 AND position(lower($4) IN lower(m.body)) > 0
             ORDER BY m.id DESC LIMIT $5",
        )
        .bind(user.id.0)
        .bind(channels)
        .bind(seen)
        .bind(format!("@{}", user.name))
        .bind(MOST_MISSED as i64)
        .fetch_all(&self.0)
        .await?;
        calls.reverse();
        let missed = |(channel, seen): (i64, i64)| Missed {
            channel: ChannelId(channel),
            seen: MessageId(seen),
            calls: calls
                .iter()
                .filter(|(there, ..)| *there == channel)
                .map(|(_, message, author, body)| Call {
                    message: MessageId(*message),
                    author: UserId(*author),
                    body: body.clone(),
                })
                .collect(),
        };
        Ok(news.into_iter().map(missed).collect())
    }

    /// The newest messages of a channel (of those before `before`), oldest first: up to
    /// [`HISTORY_PAGE`].
    pub async fn history(&self, channel: ChannelId, before: Option<MessageId>) -> Result<Page> {
        // One more than a page tells whether there are more.
        #[derive(FromRow)]
        struct Row {
            #[sqlx(flatten)]
            author: UserRow,
            message: i64,
            sent_ms: i64,
            body: String,
            reply: Option<i64>,
            card: Option<String>,
            asked_by: Option<i64>,
            asked: Option<String>,
            edited: bool,
        }
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT u.id, u.name, u.picture_id, u.bot, u.role, m.id AS message, m.body, m.reply, m.card,
                m.asked_by, m.asked, m.edited,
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
        let edited = rows.iter().take(HISTORY_PAGE).filter(|row| row.edited);
        let edited = edited.map(|row| MessageId(row.message)).collect();
        let askers: Vec<i64> = rows.iter().filter_map(|row| row.asked_by).collect();
        let askers: HashMap<i64, User> = match askers.is_empty() {
            true => HashMap::new(),
            false => sqlx::query_as::<_, UserRow>(concat!(
                "SELECT ",
                user!(),
                " FROM users WHERE id = ANY($1)"
            ))
            .bind(&askers)
            .fetch_all(&self.0)
            .await?
            .into_iter()
            .map(|row| (row.id, User::from(row)))
            .collect(),
        };
        let message = |row: Row| Message {
            id: MessageId(row.message),
            channel,
            author: row.author.into(),
            sent_ms: row.sent_ms,
            body: row.body,
            reply: row.reply.map(|id| Reply {
                id: MessageId(id),
                author: None,
                snippet: String::new(),
            }),
            files: Vec::new(),
            reactions: Vec::new(),
            card: row.card.and_then(|card| serde_json::from_str(&card).ok()),
            asked: row
                .asked_by
                .and_then(|id| askers.get(&id))
                .zip(row.asked)
                .map(|(by, command)| Asked {
                    by: by.clone(),
                    command,
                }),
        };
        let mut messages: Vec<_> = rows.into_iter().take(HISTORY_PAGE).map(message).collect();
        messages.reverse();
        let mut connection = self.0.acquire().await?;
        fill(&mut connection, &mut messages, false).await?;
        Ok(Page {
            messages,
            more,
            edited,
        })
    }
}

/// Whether `these` are the same as `all`, each once.
fn same(all: &[i64], these: impl Iterator<Item = i64>) -> bool {
    let mut these: Vec<i64> = these.collect();
    let mut all = all.to_vec();
    these.sort_unstable();
    all.sort_unstable();
    these == all
}

/// Adds to messages what they answer, and their files and reactions (unless they're new, and
/// have none).
async fn fill(db: &mut sqlx::PgConnection, messages: &mut [Message], new: bool) -> Result<()> {
    #[derive(FromRow)]
    struct Answered {
        #[sqlx(flatten)]
        author: UserRow,
        message: i64,
        body: String,
    }
    let answered: Vec<i64> = messages
        .iter()
        .filter_map(|m| m.reply.as_ref())
        .map(|r| r.id.0)
        .collect();
    if !answered.is_empty() {
        let rows: Vec<Answered> = sqlx::query_as(
            "SELECT u.id, u.name, u.picture_id, u.bot, u.role, m.id AS message, m.body
             FROM messages m JOIN users u ON u.id = m.author WHERE m.id = ANY($1)",
        )
        .bind(&answered)
        .fetch_all(&mut *db)
        .await?;
        let rows: HashMap<i64, Answered> = rows.into_iter().map(|row| (row.message, row)).collect();
        for reply in messages.iter_mut().filter_map(|m| m.reply.as_mut()) {
            if let Some(row) = rows.get(&reply.id.0) {
                let body = if row.body.is_empty() {
                    "(a file)"
                } else {
                    &row.body
                };
                reply.snippet = snippet(body);
                reply.author = Some(User::from(row.author.clone()));
            }
        }
    }
    let ids: Vec<i64> = messages.iter().map(|m| m.id.0).collect();
    // Their message, id, name, size, and width and height if it's a picture.
    type FileRow = (i64, i64, String, i64, Option<i32>, Option<i32>);
    let rows: Vec<FileRow> = sqlx::query_as(
        "SELECT message, id, name, size, width, height FROM files WHERE message = ANY($1) ORDER BY id",
    )
    .bind(&ids)
    .fetch_all(&mut *db)
    .await?;
    let mut files: HashMap<i64, Vec<File>> = HashMap::new();
    for (message, id, name, size, width, height) in rows {
        let image = width.zip(height).map(|(w, h)| (w as u32, h as u32));
        let file = File {
            id: FileId(id),
            name,
            size: size as u64,
            image,
        };
        files.entry(message).or_default().push(file);
    }
    let mut reactions = match new {
        true => HashMap::new(),
        false => reactions(db, &ids).await?,
    };
    for message in messages {
        message.files = files.remove(&message.id.0).unwrap_or_default();
        message.reactions = reactions.remove(&message.id.0).unwrap_or_default();
    }
    Ok(())
}

/// What's under these messages, in the order it was first put there.
async fn reactions(
    db: &mut sqlx::PgConnection,
    ids: &[i64],
) -> Result<HashMap<i64, Vec<Reaction>>> {
    let rows: Vec<(i64, String, i64)> = sqlx::query_as(
        "SELECT message, emoji, by_user FROM reactions WHERE message = ANY($1)
         ORDER BY message, min(at) OVER (PARTITION BY message, emoji), emoji, at",
    )
    .bind(ids)
    .fetch_all(&mut *db)
    .await?;
    let mut all: HashMap<i64, Vec<Reaction>> = HashMap::new();
    for (message, emoji, by) in rows {
        let reactions = all.entry(message).or_default();
        match reactions.last_mut() {
            Some(last) if last.emoji == emoji => last.by.push(UserId(by)),
            _ => reactions.push(Reaction {
                emoji,
                by: vec![UserId(by)],
            }),
        }
    }
    Ok(all)
}
