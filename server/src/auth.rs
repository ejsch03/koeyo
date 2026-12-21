//! Accounts: making them, and logging in to them.

use crate::db::Account;
use crate::{Db, db::Status};
use anyhow::{Result, anyhow};
use argon2::{
    Argon2,
    password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash},
};
use koeyo_common::proto::*;
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv6Addr},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tokio::{sync::Semaphore, task::spawn_blocking};

/// Passwords hashed at once, at most: each takes a CPU core and 19 MiB for a moment.
const MOST_HASHING: usize = 4;

/// Wrong logins, and tries to make an account, that an address gets...
const ATTEMPTS: u32 = 10;

/// ...in this long.
const ATTEMPTS_WINDOW: Duration = Duration::from_secs(10 * 60);

/// Addresses remembered before those whose time is up are forgotten.
const MANY_ADDRESSES: usize = 10_000;

pub struct Auth {
    /// What it takes to make an account. Nobody can if it's `None`.
    sign_up_password: Option<String>,
    /// The name of the user who owns the server, whose account may not be made yet.
    owner: Option<String>,
    hashing: Semaphore,
    attempts: Mutex<Attempts>,
}

impl Auth {
    /// A blank password is like none: it would let anyone in.
    pub fn new(sign_up_password: Option<String>, owner: Option<String>) -> Self {
        let sign_up_password = sign_up_password.map(|p| p.trim().to_owned());
        Self {
            sign_up_password: sign_up_password.filter(|p| !p.is_empty()),
            owner,
            hashing: Semaphore::new(MOST_HASHING),
            attempts: Mutex::default(),
        }
    }

    /// Whether accounts can be made.
    pub fn takes_sign_ups(&self) -> bool {
        self.sign_up_password.is_some()
    }

    /// Makes an account.
    pub async fn register(
        &self,
        db: &Db,
        from: IpAddr,
        new: NewAccount,
    ) -> Result<Result<User, Refusal>> {
        let Some(expected) = &self.sign_up_password else {
            return Ok(Err(Refusal::NoSignUps));
        };
        let Credentials { name, password } = new.credentials;
        if let Err(why) = check_name(&name).and(check_password(&password)) {
            return Ok(Err(why));
        }
        if !self.attempt(from) {
            return Ok(Err(Refusal::TooManyAttempts));
        }
        // Before anything that tells who has an account.
        let given = new.sign_up_password.as_bytes();
        if !bool::from(given.ct_eq(expected.as_bytes())) {
            return Ok(Err(Refusal::WrongSignUpPassword));
        }
        let typed = password.clone();
        let hashed = self.hash(move || hash(&typed)).await??;
        // (The owner may have another name by now, which makes nobody else the owner.)
        let role = match self.is_for_owner(&name) {
            true if db.has_owner().await? => return Ok(Err(Refusal::NameTaken)),
            true => Role::Owner,
            false => Role::Member,
        };
        match db.add_user(&name, &hashed, role).await? {
            Some(user) => Ok(Ok(user)),
            None => self.come_back(db, &name, password).await,
        }
    }

    /// Whether this is the name that the server's settings give for the owner.
    pub fn is_for_owner(&self, name: &str) -> bool {
        let owner = self.owner.as_deref().map(str::to_lowercase);
        owner.is_some_and(|owner| owner == name.to_lowercase())
    }

    /// Someone who was kicked signs up again: with the password they had, it's their account.
    async fn come_back(
        &self,
        db: &Db,
        name: &str,
        password: String,
    ) -> Result<Result<User, Refusal>> {
        let gone = db
            .account(name)
            .await?
            .filter(|account| account.status != Status::Member);
        let Some(Account {
            user,
            password: expected,
            status,
        }) = gone
        else {
            return Ok(Err(Refusal::NameTaken));
        };
        if !self.hash(move || verify(&password, &expected)).await?? {
            return Ok(Err(Refusal::NameTaken));
        }
        if status == Status::Banned {
            return Ok(Err(Refusal::NotAllowed));
        }
        db.take_back(user.id).await?;
        Ok(Ok(user))
    }

    pub async fn log_in(
        &self,
        db: &Db,
        from: IpAddr,
        Credentials { name, password }: Credentials,
    ) -> Result<Result<User, Refusal>> {
        // No account has others.
        if check_name(&name).and(check_password(&password)).is_err() {
            return Ok(Err(Refusal::WrongLogin));
        }
        // Counted before it's known to be wrong, so many at once don't get around it.
        if !self.attempt(from) {
            return Ok(Err(Refusal::TooManyAttempts));
        }
        let (user, expected) = match db.account(&name).await? {
            Some(account) => (Some((account.user, account.status)), account.password),
            // It takes as long as with a user, so that doesn't tell who has an account.
            None => (None, NOBODY.clone()),
        };
        let right = self.hash(move || verify(&password, &expected)).await??;
        let Some((user, status)) = user.filter(|_| right) else {
            return Ok(Err(Refusal::WrongLogin));
        };
        self.attempts.lock().unwrap().forgive(from);
        Ok(match status {
            Status::Member => Ok(user),
            // They have to sign up again, which takes the sign-up password. (Apps read it like
            // that: there's no other refusal that all of them know.)
            Status::Kicked => Err(Refusal::WrongSignUpPassword),
            Status::Banned => Err(Refusal::NotAllowed),
        })
    }

    /// Logs in with a token that was given before.
    pub async fn resume(
        &self,
        db: &Db,
        from: IpAddr,
        token: &Token,
    ) -> Result<Result<User, Refusal>> {
        if token.0.len() != 64 {
            return Ok(Err(Refusal::WrongLogin));
        }
        if !self.attempt(from) {
            return Ok(Err(Refusal::TooManyAttempts));
        }
        match db.token(&token.hash()).await? {
            Some(user) => {
                self.attempts.lock().unwrap().forgive(from);
                Ok(Ok(user))
            }
            None => Ok(Err(Refusal::WrongLogin)),
        }
    }

    /// Gives a user another password, if they know the one they have. Of what logs them in
    /// again, only the token whose hash is `keep` still does.
    pub async fn change_password(
        &self,
        db: &Db,
        from: IpAddr,
        user: UserId,
        NewPassword { old, new }: NewPassword,
        keep: &[u8],
    ) -> Result<Result<(), Refusal>> {
        if let Err(why) = check_password(&new) {
            return Ok(Err(why));
        }
        // (Someone at a computer that's logged in could try them all.)
        if !self.attempt(from) {
            return Ok(Err(Refusal::TooManyAttempts));
        }
        let Some(expected) = db.password(user).await? else {
            return Ok(Err(Refusal::NotAllowed));
        };
        let changed = move || match verify(&old, &expected)? {
            true => hash(&new).map(Some),
            false => Ok(None),
        };
        let Some(hashed) = self.hash(changed).await?? else {
            return Ok(Err(Refusal::WrongPassword));
        };
        self.attempts.lock().unwrap().forgive(from);
        db.set_password(user, &hashed, keep).await?;
        Ok(Ok(()))
    }

    fn attempt(&self, from: IpAddr) -> bool {
        self.attempts.lock().unwrap().take(from, Instant::now())
    }

    /// Runs `work` on a thread of its own, when it's its turn.
    async fn hash<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T> {
        let _turn = self.hashing.acquire().await?;
        Ok(spawn_blocking(work).await?)
    }
}

/// The hash of a password that nobody has.
static NOBODY: LazyLock<String> = LazyLock::new(|| hash("").expect("hashing works"));

fn hash(password: &str) -> Result<String> {
    let hash = Argon2::default()
        .hash_password(password.as_bytes())
        .map_err(|e| anyhow!("can't hash a password: {e}"))?;
    Ok(hash.to_string())
}

fn verify(password: &str, expected: &str) -> Result<bool> {
    let expected =
        PasswordHash::new(expected).map_err(|e| anyhow!("not a password's hash: {e}"))?;
    let verified = Argon2::default().verify_password(password.as_bytes(), &expected);
    Ok(verified.is_ok())
}

/// How many attempts addresses made since when.
#[derive(Default)]
struct Attempts(HashMap<IpAddr, (u32, Instant)>);

impl Attempts {
    /// Whether `addr` has an attempt left at `now`, which this takes.
    fn take(&mut self, addr: IpAddr, now: Instant) -> bool {
        let over = |since: Instant| now.duration_since(since) >= ATTEMPTS_WINDOW;
        if self.0.len() >= MANY_ADDRESSES {
            self.0.retain(|_, (_, since)| !over(*since));
        }
        let (count, since) = self.0.entry(network(addr)).or_insert((0, now));
        if over(*since) {
            (*count, *since) = (0, now);
        }
        *count = count.saturating_add(1);
        *count <= ATTEMPTS
    }

    /// Takes back the latest attempt of `addr`, which was right.
    fn forgive(&mut self, addr: IpAddr) {
        if let Some((count, _)) = self.0.get_mut(&network(addr)) {
            *count = count.saturating_sub(1);
        }
    }
}

/// What counts as one address: with IPv6, a home has a whole /64 network of them.
fn network(addr: IpAddr) -> IpAddr {
    match addr.to_canonical() {
        IpAddr::V6(v6) => Ipv6Addr::from_bits(v6.to_bits() & !u128::from(u64::MAX)).into(),
        v4 => v4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_verify() {
        let hashed = hash("correct horse").unwrap();
        assert!(hashed.starts_with("$argon2id$"));
        assert!(verify("correct horse", &hashed).unwrap());
        assert!(!verify("correct house", &hashed).unwrap());
        assert!(verify("", "nonsense").is_err());
    }

    #[test]
    fn attempts_run_out_and_come_back() {
        let (mut attempts, start) = (Attempts::default(), Instant::now());
        let [home, neighbor, elsewhere] =
            ["2001:db8::1", "2001:db8::2", "2001:db8:0:1::1"].map(|a| a.parse().unwrap());
        assert!((0..ATTEMPTS).all(|_| attempts.take(home, start)));
        assert!(!attempts.take(neighbor, start), "it's the same network");
        assert!(attempts.take(elsewhere, start));
        assert!(attempts.take(home, start + ATTEMPTS_WINDOW));
    }

    #[test]
    fn right_logins_cost_nothing() {
        let (mut attempts, now) = (Attempts::default(), Instant::now());
        let addr = "::ffff:192.0.2.1".parse().unwrap();
        for _ in 0..ATTEMPTS * 2 {
            assert!(attempts.take(addr, now));
            attempts.forgive("192.0.2.1".parse().unwrap());
        }
    }
}
