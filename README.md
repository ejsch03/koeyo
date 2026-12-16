# koeyo

Text and voice channels for now; screen sharing is to come. Everything goes through one server.

- `client`: the app. Its window is in [Slint](https://slint.dev) (`client/ui`).
- `server`: passes messages on, and keeps them and the accounts in PostgreSQL.
- `common`: what both agree on: the messages (`proto.rs`), how they're written (`wire.rs`),
  what's said (`voice.rs`), and the QUIC connections (`net.rs`).

## Voice

The client removes echo and noise and levels the volume (with a Rust port of WebRTC's audio
processing), and sends [Opus](https://opus-codec.org) at 48 kbit/s while its user talks: about
70 kbit/s with everything around it, and nothing while they're silent or nobody hears them. The
server passes the packets on without looking inside. The client holds back what it gets only as
long as the connection's unevenness takes (`client/src/voice/listen.rs`), makes up for what
gets lost, and plays it.

Channels are rows in the database's `channels` table, whose `kind` is `text` or `voice`.

## Running it

The server needs PostgreSQL. On Windows, `winget install PostgreSQL.PostgreSQL.18` installs it.
Then make a user and a database for it, in `psql -U postgres`:

```sql
CREATE ROLE koeyo LOGIN CREATEDB PASSWORD 'choose-one';
CREATE DATABASE koeyo OWNER koeyo;
```

(`CREATEDB` is only for the tests, which make a database each.)

```powershell
$env:DATABASE_URL = "postgres://koeyo:choose-one@localhost/koeyo"
$env:KOEYO_SIGN_UP_PASSWORD = "choose-another"
cargo run --release -p koeyo-server
cargo run --release -p koeyo-client   # in another terminal
```

In the client, enter `localhost` as the server, and choose "I'm new here" to make an account.
That takes the sign-up password; without one, the server takes no new accounts.

The server only takes clients from the same computer unless it's started with
`--listen [::]:54288` (after `--`, with `cargo run`); others reach it by UDP on that port.

It makes its identity when it first starts, in `koeyo-data`. Clients know it by that identity's
fingerprint, which the server shows when it starts, so keep the folder, and keep it secret.

## Hosting it

On Linux, with PostgreSQL 18 running on the same machine:

```sh
cargo build --release -p koeyo-server
sudo install -m 755 target/release/koeyo-server /usr/local/bin/
sudo useradd --system --home-dir /var/lib/koeyo --shell /usr/sbin/nologin koeyo
sudo -u postgres psql -c 'CREATE ROLE koeyo LOGIN' -c 'CREATE DATABASE koeyo OWNER koeyo'
sudo install -m 644 server/koeyo-server.service /etc/systemd/system/   # has the address to listen at
sudo install -d -m 755 /etc/koeyo
echo "KOEYO_SIGN_UP_PASSWORD=$(openssl rand -hex 12)" | sudo install -m 600 /dev/stdin /etc/koeyo/server.env
sudo systemctl daemon-reload
sudo systemctl enable --now koeyo-server
journalctl -u koeyo-server   # shows the fingerprint
```

`sudo cat /etc/koeyo/server.env` shows the sign-up password, for those who may have an account.
To change it, edit that file and restart the server. Accounts that exist aren't affected.

To update it, build and install it again, then `sudo systemctl restart koeyo-server`. When the
version in `common/src/proto.rs` changed, the clients have to be updated too.

Clients need UDP port 54288 to be open. The server's name has to lead straight to the machine:
proxies for websites, such as Cloudflare's, don't pass UDP on. Back up the database and
`/var/lib/koeyo`, which has the server's identity.

## Tests

```powershell
$env:DATABASE_URL = "postgres://koeyo:choose-one@localhost/koeyo"
cargo test --workspace
```
