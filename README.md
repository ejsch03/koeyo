# koeyo

Text channels, voice channels, screen sharing, and a bot that plays music from Spotify.
Everything goes through one server.

- `client`: the app, for Windows, Linux and [browsers](#in-a-browser). Its window is in
  [Slint](https://slint.dev) (`client/ui`).
- `server`: passes messages on, and keeps them and the accounts in PostgreSQL. The music bot
  is part of it (`server/src/music`).
- `common`: what both agree on: the messages (`proto.rs`), how they're written (`wire.rs`),
  what's said (`voice.rs`) and shared (`video.rs`, `sound.rs`), and the QUIC connections
  (`net.rs`).
- `noise`: leaves only the voice of what a microphone hears.
- `screen`: captures windows and screens, encodes and decodes them on the GPU, and shows them, on
  Windows, on Linux (`screen/src/linux`) and in browsers (`screen/src/web`). Elsewhere, it says
  that it can't (`screen/src/elsewhere.rs`).
- `website`: the page that tells others of koeyo, the one that koeyo runs in for browsers
  (`website/app`), and what publishes a new version of it.

The app is among the [releases](https://github.com/ejsch03/koeyo/releases): an installer for
Windows, and a Flatpak and an AppImage for Linux (on 64-bit PCs). For browsers, it's at
<https://koeyo.rustychads.com/app/>. It needs a server: somebody's that one is invited to, or
[one's own](#running-it).

Closing the window only hides it, with koeyo's icon beside the clock to bring it back, unless one
[would rather](#settings) have it quit. On Linux, it also quits where nothing shows that icon (GNOME
only does with an extension).

## Text

Messages may have up to 10 files of up to 25 MB each, which the server keeps in the database.
Pictures, GIFs among them, show in the channel; other files are saved from it. They're chosen with
the plus next to the box, pasted like text (a screenshot is too), or dragged into the window from
another program, a browser's pictures included. The GIF button finds GIFs at
[KLIPY](https://klipy.com), with the server's key in `KOEYO_KLIPY_KEY` (free, from
partner.klipy.com); there are none without one. GIFs only move while at least a third of them is on
the screen, and koeyo is; or only while the mouse is on them, for those who'd rather have it quiet.

Videos play in the middle of the window when they're clicked (`client/src/app/film.rs`), and take
the whole screen with `F`. The system plays them, or the browser (`screen/src/film.rs` and those
like it): MP4s with H.264 play everywhere, and others where there's something for them. On Linux,
that takes GStreamer with its plugins.

Addresses of websites (`https://…`, `www.…`) are links, which open in the browser, and
`[text](address)` is one that shows the text instead (`client/src/links.rs`). One that shows the
address of another website than it leads to shows as it was typed, and so do links to anything but
websites.

Messages are Markdown (`client/src/marks.rs`): text can be **bold**, *italic*, ~~struck out~~,
<u>underlined</u> or `code`, and there are headings, lists, also of things to do (`- [ ]`), quotes,
tables and lines. Blocks of code show in their colors if they start with the name of their language,
as in ` ```rust `, and have a button that copies them; while one types in one, Enter starts a new line
instead of sending. The colors are from the grammars that [bat](https://github.com/sharkdp/bat) has
(`client/src/ink.rs`). Some of what people type isn't what Markdown makes of it: `>:(` is no quote,
lines that start with spaces are no code, and blocks may start and end within a line.

Right-clicking a message reacts to it (the four emoji that one reacts with most are right there),
replies to it, copies it, edits it if it's one's own, or deletes it, if it's one's own or one is an
admin. The up arrow in an empty box edits one's last message, too. Others see that a message was
edited if that was later than 15 seconds after it was posted. Esc goes to the newest message.

`@name` stands out, and calls whom it names: until they look at the channel, it has a red circle
with the number of such messages, instead of the white dot of others that are new. koeyo's icon in
the taskbar has the number in all channels (`client/src/badge.rs`): on Linux, that's the one beside
the clock, and in KDE and others that show such numbers, the one among the windows too. It's heard,
too, and while they use another app, the message pops up in a corner of the screen: clicking it
leads to the channel (`client/src/popup.rs`). The system shows that, so nothing pops up while it's
set not to disturb. Nor does it while someone shares a whole screen, where others would read it.
Channels that someone muted don't call them at all.

The server keeps which message was the last that each person has seen in each channel. So what came
while they weren't connected is there once they are, and what they read with one koeyo isn't new to
their others. A line is above the first message that's new to them.

Once someone has logged in, the client logs in again by itself with a token that the server
gave it, until they log out. The server's address and fingerprint show only when asked for, so
that a shared screen doesn't give them away.

## Who may do what

The server's owner is the account named in `KOEYO_OWNER`, which they make like anyone else.
They name the server, give it and the music bot their pictures (click the server's name), rename
the bot (there, or by clicking it), make others admins, and kick or ban them (click someone).
Admins add, rename and remove categories and channels (right-click one, or the empty space below
them to add a category), arrange them (drag one where it should be, into another category too), delete any message,
disconnect anyone from voice, the bot too, and log the bot in to Spotify. The list on the right
shows who's what, the bots last.

- **Kicked** means logged out everywhere, and off the list; their messages stay. They may come back
  by making an account again, which takes the sign-up password: by the same name and with their old
  password, it's the account that they had.
- **Banned** means that the account can't come back until the owner unbans it, where the server's
  settings are. Someone who knows the sign-up password could still make an account with another
  name, so change that too.

What each does for themselves, which nobody else sees:

- **Nicknames** for others, which show beside their names in the list on the right.
- **Muting a channel** (right-click it): it's gray, and never looks unread, even if someone's
  named there.
- **A look**, among koeyo's own, Squint's and a few very dark ones, one of them black for OLED
  screens, and how strong its colors are.

Everyone may change their own name, picture and password, in the settings.

## Settings

The gear at the bottom left opens them, beside what mutes and deafens; so does Ctrl and the comma.
They float in the middle of the window, and Esc or a click beside them closes them. The rest of the
window is blurred meanwhile, with what's being watched: as Slint has nothing for that,
`client/src/backdrop.rs` takes a picture of the window as they open, and again when its size or the
theme changes.

They're kept on the computer, for whoever uses it (`client/src/settings.rs`), but for the account's.

- **Account**: one's picture, name and password, and logging out. (One's picture in the corner opens
  this, too.) Another password takes the one that one has now, and logs one out everywhere else.
- **Notifications**: whether messages that mention one pop up and are heard, and a button to try it.
- **Voice & Video**: the microphone and the speakers, whether noise is removed, how loud chimes are
  (or that there are none), and how one's screen is shared.
- **Appearance**: the theme, and whether the clock goes to 12 or to 24. The window's title bar takes
  the theme's colors with Windows and KDE (`client/src/title.rs`), and is light or dark with others.
- **Accessibility**: how large everything is, and whether GIFs move by themselves.
- **Keyboard**: which keys do what.
- **System**: opening koeyo when the computer starts, with its window or only beside the clock;
  whether closing the window quits, and whether minimizing it hides it, too. (Not with Wayland,
  which doesn't tell apps that they're minimized.)
- **Updates**: a button that looks for a newer koeyo at once, and one that installs it. (Not in a
  browser, where it's always the newest one.)
- **About**: the version, the website and the source code.

What opens when the computer starts is written where the system keeps that
(`client/src/autostart.rs`): Windows' own settings and the Task Manager show it, too. For a Flatpak,
the desktop does that, and may ask first.

## Voice

The client removes echo and levels the volume (with a Rust port of WebRTC's audio processing),
leaves only the voice of what's left, and sends [Opus](https://opus-codec.org) at 48 kbit/s while
its user talks: about 70 kbit/s with everything around it, and nothing while they're silent or
nobody hears them. The server passes the packets on without looking inside. The client holds back
what it gets only as long as the connection's unevenness takes (`client/src/voice/listen.rs`), makes
up for what gets lost, and plays it.

What's a voice and what's a keyboard, a fan or a dog, a neural network tells (`noise`):
[DeepFilterNet3](https://github.com/Rikorose/DeepFilterNet), in its variant that doesn't wait for
what comes next, so it's only 10 ms late. koeyo has its own code to run it, on the processor, and
its weights with 5 bits each, which makes them 7 MB rather than 36 (`noise/weights.py`). It takes a
few percent of one core while someone talks or noises come and go, a sixth of that while there's
only steady noise, and rests while it's quiet. It doesn't remove other voices, such as those of a
TV. On a device that's too slow for it, WebRTC's noise suppression does the work, which only removes
steady noise (`client/src/voice/talk.rs`).

## Screen sharing

Someone in a voice channel shares a window or a screen, with its sound if they like; the others
there hear a chime, and choose to watch. Nothing is captured while nobody does.

- **Pictures** are encoded as HEVC on the GPU: by NVENC on NVIDIA's, and else by what Windows
  has for it (`screen/src/encoder`). The viewer's GPU decodes them and draws them straight to the
  window, as soon as they're there. They never get to the CPU uncompressed. On an RTX 3070 with a
  screen at 144 Hz, that takes 7 to 14 ms from screen to screen, and 2 to 4 % of a CPU core to
  share, with 2 % more for the network at 20 Mbit/s.
- **To begin**, a GPU has to be opened, which takes longer than all the rest: a tenth of a second.
  Whoever shares has theirs open when the first viewer comes, and keeps it when they choose
  something else to share or another quality (`screen/src/share/mod.rs`). So the first picture
  is on its way after 50 ms instead of 180, and a change stops the others for 35 instead of 165.
  As its driver takes much memory, it's closed after half a minute without viewers. Whoever
  watches opens the one GPU that their window is on, and has the rest prepared meanwhile.
- **The GPU's speed** follows what it draws, and video doesn't count: with nothing else to do, an
  RTX 3070 encodes and decodes at less than half of its speed. That keeps it busy most of the time
  with 1440p at 144 pictures a second, or with 4K at 60, so koeyo asks NVIDIA's driver for full
  speed then (`screen/src/clocks.rs`): the first takes 7 ms from screen to screen instead of 14,
  and the second 14 instead of 21. That's 15 to 25 W more, so it ends a few seconds after there's
  less to do, and doesn't happen on battery.
- **A game that keeps the GPU busy** makes everything else wait until its frame is done, so there's
  nothing in the way that would: encoders read each picture from where Windows captured it. Next
  to one at 83 frames a second, 81 of them arrive (57 at best while each was copied first).
  What some viewers get in another quality is encoded on threads of its own, so that the others
  don't wait for it. At worst, next to a game that hands the GPU each of its 90 frames a second in
  one piece, that many still arrive when someone's connection takes less, and 70 when someone wants
  720p, which has to be drawn first. (It was 48 and 33.)
- **What nobody would see** isn't sent: past the point where a picture gets no better to the eye
  (a QP of 20), NVIDIA's encoder stops spending, and what scrolls takes little, as it's looked for
  where it went. Of 20 Mbit/s, a page of code that scrolls takes 0.3, and a game that isn't
  demanding 11.
- **Who can't see it now** gets the least of it after 5 seconds, 360 lines and 10 pictures a
  second: while koeyo is minimized, hidden beside the clock, or all behind the window that they use
  (`screen/src/surface/seen.rs`). That leaves 0.5 of a stream's 8 Mbit/s, and a third of the work
  for whoever shares it. When they turn to it again, all of it is back in 40 ms, 20 of which are
  the network's here. If only the other window went away, that's noticed within half a second.
- **Packets** are as large as the connections on their way take, up to 1452 bytes, and mostly have 9
  bytes that say what they are. At 20 Mbit/s, all there is around the pictures (IP, UDP, QUIC and
  its encryption as well, but not what makes up for losses) comes to 4.5 % of them.
- **The server** passes packets on as they are. It keeps the last few, to send them again to
  those who miss one, which is faster than asking the one who shares (`server/src/stream.rs`).
- **Lost packets** mostly don't need that: a few more go with each picture, any of which make up
  for any others (`common/src/video.rs`). How many weighs what they take against how often a
  picture would have to wait, by how many packets get lost on the way to a viewer, and whether
  they do so in a row: none where nothing gets lost. Should a picture be lost for good, the next
  one is made from an older one that did arrive, which takes no keyframe.
- **The bitrate** follows what each viewer's connection takes (`common/src/rate.rs`): when it was
  too much, it's soon back at a little less than that, stays there, and then looks for more. When
  that's too little, the pictures get smaller before they get blurry or fewer. A viewer whose connection
  takes less than others', or who wants a smaller picture, gets an encoding of their own
  (`screen/src/share`).
- **Sound** is that of the window's app, or all there is except koeyo's (`screen/src/sound.rs`),
  as Opus in stereo at 128 kbit/s.
- **Game mode**, which the one who shares chooses, sends every picture that the screen shows
  (up to 240 a second), and has the GPU do koeyo's work before the game's
  (`screen/src/share/head_start.rs`). That's of use to viewers who get smaller pictures, as the
  GPU has to make those: in 720p, 40 of a game's 42 frames a second arrived instead of 22 at best.
  The game lost 1 to 3 % of its frames.

**On Linux**, the system has other ways to do the same (`screen/src/linux`), and what's sent is no
different: those on Windows and those on Linux watch each other.

- **What's shared** is chosen twice: whether it's a window or a screen in koeyo, and which one when
  the desktop asks. That's up to its portal for screen casts, which KDE, GNOME and others have.
  koeyo can't look at anything by itself, so it has no small pictures to choose by, and doesn't
  know what a window is called.
- **Pictures** come from PipeWire, as the desktop has them in the GPU's memory. Shaders turn them
  into what VA-API encodes (`convert.rs`, `encoder/`), and draw what it decodes to a surface of its
  own in koeyo's window (`surface/`, for Wayland and X11). They never get to the CPU, unless the
  desktop only hands them over that way.
- **The GPU** is one of AMD's or Intel's with an encoder for HEVC, as nearly all have that were made
  since 2016, and the driver for it: Mesa's (`mesa-va-drivers`, on some systems, or
  `mesa-va-drivers-freeworld` on Fedora, whose own leaves HEVC out) or `intel-media-driver`.
  With NVIDIA's, koeyo can't share or watch on Linux yet, as their driver has no VA-API.
- **Sound** is all that plays except koeyo's (`sound.rs`), for windows as well: the desktop doesn't
  say which app a window is of.
- **Not possible**: asking the GPU for more speed, or for koeyo's work to come before a game's, as
  only the system's administrator can.

The one who shares sees who watches, and may give one of them **control**: that viewer then uses
what's shared with their own mouse and keyboard, after "Take control" or Ctrl+Alt+Shift+Z.

- **It ends** when the one who shares takes it back (with the button, or with Ctrl+Alt+Shift+Z
  wherever they are), shares something else or stops, and when the viewer stops watching. The
  viewer's Ctrl+Alt+Shift+Z gives them their own mouse and keyboard back.
- **A window** takes clicks and keys only while they're for it, and the Windows key, Alt+Tab,
  Alt+Esc and Ctrl+Esc do nothing. **A whole screen** means the whole computer: give that only to
  someone you'd let sit at it.
- **What's done** goes in datagrams that each say all of how things stand, again until it's
  surely there (`common/src/input.rs`): a lost one delays nothing, and leaves no key pressed. If
  the viewer isn't heard for 2 seconds, everything is released.
- **The pointer** is the viewer's own while only they watch, so it moves without a delay. In games
  that hide it, they get how the mouse moved, rather than where it is.
- **Not possible**: apps that run as administrator, and Windows' own questions about that, don't
  take it, as Windows keeps other apps from using them. Gamepads aren't passed on.
- **On Linux**, the desktop asks the one who shares whether it's all right, each time, and shows
  while someone has control (`screen/src/linux/control`). It goes by its portal for remote desktops,
  which KDE and GNOME have, but not Sway or Hyprland. It's only for whole screens, as nobody but the
  desktop knows where a window is. What takes control back is a shortcut that the desktop has to
  know of, and asks about the first time. Where it doesn't have such shortcuts, only koeyo's own
  window hears it. The pointer is always in the pictures, so viewers see it a moment later than
  their own. Controlling others' screens works with all desktops, but some keep Alt+Tab and such for
  themselves, or ask first.

## In a browser

It's the same koeyo, compiled to WebAssembly: the same window, drawn on the page by WebGL, and the
same code for what's said and shared. What the system does otherwise, the browser does here
(`client/src/web`, `screen/src/web`, `common/src/browser.rs`).

- **It takes** a current browser: Chrome, Edge and others that are made of Chromium were tried;
  Firefox and Safari have what it needs, too, but weren't. On phones and tablets, the lists slide
  over the messages, and what the right mouse button does elsewhere, a long press does. Added to the
  home screen, it's like an app.
- **The connection** is WebTransport, which is QUIC as well. Browsers only trust servers as they do
  websites, so the server needs a [certificate](#hosting-it), and there's no fingerprint to compare.
- **Voice, pictures and the connection** are in a worker, so that nothing waits for the page
  (`client/src/web/workers.rs`). Sound goes through an AudioWorklet, and the browser takes echo out.
  What it takes to tell voices from noise (7 MB) is only fetched once someone turns their microphone
  on.
- **Shared screens** are HEVC here, too, so the browser has to know that (WebCodecs): with
  Windows, Chrome and Edge decode it if the graphics card does. Pictures get from screen to screen
  within 24 ms at 60 a second, on one computer. Sharing takes a browser that also encodes HEVC, as
  Chrome does; Edge only does if it's started with
  `--enable-features=PlatformHEVCEncoderSupport`. Phones can't share.
- **Characters** that koeyo's font (Inter) lacks are made into fonts as they come, from how the
  browser draws them (`client/src/web/fonts`): emoji, Japanese and all others.
- **Not possible**: letting someone control what's shared (but controlling others' screens is),
  logging the bot in to Spotify, which takes an installed koeyo once, and pictures of windows to
  choose by, as the browser asks for that itself.
- **What it keeps** is in the browser: settings, and what logs one in again.

`website/app.sh <folder>` builds it, and says what that takes; any web server can have the result,
over HTTPS (or without, at `localhost`), as `website/nginx.conf` does. With `--dev`, it's built
sooner, and says more of what goes wrong. To try it with a server on the same computer, that can have
a certificate that one made (for an EC key), if Chrome or Edge is started to trust it, with a profile
of its own:

```sh
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 365 \
    -subj /CN=localhost -addext subjectAltName=DNS:localhost -keyout key.pem -out cert.pem
cargo run -p koeyo-server -- --web-certificate cert.pem --web-key key.pem
key=$(openssl x509 -in cert.pem -pubkey -noout | openssl pkey -pubin -outform der | openssl dgst -sha256 -binary | base64)
chrome --user-data-dir=/tmp/koeyo --ignore-certificate-errors-spki-list=$key http://localhost:8000/
```

## Pictures

Everyone may choose a picture, in the settings. The client makes it a square of 256 pixels at
most, and sends it as a JPEG, or as a WebP if it's see-through. The server keeps it in the database, and clients keep each that they get in their
cache folder, by its hash, so that it's only sent once.

The server's own picture and the music bot's are the owner's to choose, in the same way.

## The music bot

In any text channel, `/play` and a song's name, or a link to a song, an album or a playlist,
has the bot join the voice channel that whoever said so is in and play it there. `s.play`
works too. The others:

| Command | Also | |
|---|---|---|
| `/play <song>` | `/piss` | Queue a song, album or playlist: a name, or a Spotify or other music link |
| `/playnext <song>` | `/playtop` | Queue a song to play next |
| `/skip` | `/next`, `/nah` | Skip the current song |
| `/pause`, `/resume` | `/stop`, `/continue` | |
| `/queue` | `/q` | Show the queue |
| `/remove <position>` | `/rm` | Remove a song by its number in the queue; 0 skips the current song |
| `/move <from to>` | `/mv` | Move a song in the queue, such as `5 1` to play number 5 next |
| `/seek <time>` | `/jump` | Jump to a time in the current song, such as `1:30`, if you queued it |
| `/clear`, `/shuffle` | `/clean`, `/mix` | |
| `/join`, `/leave` | `/j`, `/hop-in`, `/quit`, `/dip` | |
| `/list <folder>` | `/ls` | List the songs in a folder on the server |
| `/fortnite` | | Queue the Fortnite OG music |
| `/w` | | Show one of the pictures in the server's `w` folder |
| `/help` | `/h`, `/commands` | |

It plays to everyone in its voice channel as Opus in stereo at 192 kbit/s, as loud as each of
them wants it (right-click it; a quarter unless they choose otherwise). It leaves once nobody's
been with it for ten minutes. Clicking it shows what it plays.

When there's a bot, the channel list starts with `music`, a text channel where its commands
are at home and that also finds songs, albums, playlists and artists on Spotify, to queue with
a click. What plays shows there, to pause, skip or jump around in; while one watches a shared
screen, that floats over the channel's messages, in whatever shape fits. In a column beside the
screen, what's next is there as well, to drag into another order or take out, and only the newest
messages show below it. In voice channels, the bot has the green ring of those who talk while it
plays.

Songs on the server are in `media` in its data folder: `/play ./name` plays a file found by
its name, `/play /folder` all those in a folder. The pictures for `/w` are in `w`, and
`KOEYO_PICTURES_TITLE` is what they're called.

It plays from a Spotify Premium account, with [librespot](https://github.com/librespot-org/librespot).
koeyo comes with none: whoever runs a server brings their own. As long as there's none, clicking the
bot or asking it for a song has koeyo offer an admin to log in, on Spotify's own page in their
browser. koeyo never sees the password. The server gets what librespot needs to play with, and
keeps that in `spotify/credentials.json` in its data folder, which only it can read. (A file that
librespot made itself works there too.) `--no-bot`, or `KOEYO_NO_BOT=true`, goes without the bot.

Links to other music services are turned into Spotify's by [MusicLink](https://musiclink.one), with
the key in `KOEYO_MUSICLINK_KEY`; without one, the bot only takes Spotify's links.
`KOEYO_BOT_NAME` is what the bot is called when its account is made (`kun-bot` unless it's set);
the owner may rename it later. Who queued the song that plays may also click along its bar in the
music channel to jump there, and whoever is in the bot's voice channel may drag the songs that are
next into another order. Finding more than songs in the music channel takes a Spotify app, which is
free ([developer.spotify.com](https://developer.spotify.com/dashboard)): an admin enters its ID and
secret where they log the bot in, under "Better search". They're kept in `spotify/app.json` there.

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

On Linux, building the client takes the headers of ALSA and fontconfig (`libasound2-dev` and
`libfontconfig1-dev` on Debian and Ubuntu, `alsa-lib-devel` and `fontconfig-devel` on Fedora).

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
sudo install -m 644 server/koeyo-server.service /etc/systemd/system/
sudo install -d -m 755 /etc/koeyo
echo "KOEYO_SIGN_UP_PASSWORD=$(openssl rand -hex 12)" | sudo install -m 600 /dev/stdin /etc/koeyo/server.env
sudo systemctl daemon-reload
sudo systemctl enable --now koeyo-server
journalctl -u koeyo-server   # shows the fingerprint
```

Linux keeps no more than 208 KB of what arrives for a socket unless it's told that it may. The
server asks for more, so that bursts of shared pictures don't get lost while it's busy:

```sh
printf 'net.core.%s_max = 4194304\n' rmem wmem | sudo tee /etc/sysctl.d/60-koeyo.conf
sudo sysctl --load /etc/sysctl.d/60-koeyo.conf
sudo systemctl restart koeyo-server
```

Everyone who watches a shared screen gets up to what its sharer chose (20 Mbit/s unless they
change it), which the server's connection has to carry for all of them together. Its processor
has little to do: ten at 20 Mbit/s each took 18 % of one core of an ARM server.

`sudo cat /etc/koeyo/server.env` shows the sign-up password, for those who may have an account.
To change it, edit that file and restart the server. Accounts that exist aren't affected.

For the owner, the GIFs, and the bot's links and files (it's logged in to Spotify from the app):

```sh
printf '%s\n' KOEYO_OWNER=… KOEYO_KLIPY_KEY=… KOEYO_MUSICLINK_KEY=… | sudo tee -a /etc/koeyo/server.env > /dev/null
sudo cp -r media w /var/lib/koeyo/ && sudo chown -R koeyo: /var/lib/koeyo/media /var/lib/koeyo/w
sudo systemctl restart koeyo-server
```

For [browsers](#in-a-browser), the server needs a certificate for its name, like a website. With
certbot's, which only root can read, have certbot give the server a copy of each new one:

```sh
sudo tee /etc/letsencrypt/renewal-hooks/deploy/koeyo-server > /dev/null <<'END'
#!/bin/sh
# koeyo-server runs as a user that can't read certbot's certificates: it gets a copy.
[ "$RENEWED_LINEAGE" = /etc/letsencrypt/live/koeyo.example.com ] || exit 0
install -d -m 750 -g koeyo /etc/koeyo/web
install -m 640 -g koeyo "$RENEWED_LINEAGE/fullchain.pem" "$RENEWED_LINEAGE/privkey.pem" /etc/koeyo/web/
END
sudo chmod 755 /etc/letsencrypt/renewal-hooks/deploy/koeyo-server
sudo RENEWED_LINEAGE=/etc/letsencrypt/live/koeyo.example.com /etc/letsencrypt/renewal-hooks/deploy/koeyo-server
printf '%s\n' KOEYO_WEB_CERTIFICATE=/etc/koeyo/web/fullchain.pem KOEYO_WEB_KEY=/etc/koeyo/web/privkey.pem |
    sudo tee -a /etc/koeyo/server.env > /dev/null
sudo systemctl restart koeyo-server
```

(`koeyo.example.com` is the server's name, twice.) It reads the certificate again by itself once
there's a new one. Browsers use the same port as everyone.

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

## The website

<https://koeyo.rustychads.com> is a page that links to the newest release, and tells how to join a
server. nginx serves it from `/var/www/koeyo`. Its DNS record may be proxied by Cloudflare, unlike
that of a server that clients connect to.

To publish a new version of the client, and the page with it: raise the version in
`client/Cargo.toml`, commit and push that, and then, for Windows, from Git Bash on Windows (with
Node.js, [GitHub's CLI](https://cli.github.com), and [NSIS](https://nsis.sourceforge.io) for the
installer: `winget install NSIS.NSIS`), and for Linux, from Linux on a 64-bit PC (with Node.js,
GitHub's CLI, podman, squashfs-tools, and flatpak-builder with Flathub):

```sh
website/publish.sh             # or with --dry-run, to only have it in target/website
website/publish-linux.sh       # or with --dry-run, to only have it in target/website-linux
```

Either makes the version's release on GitHub, where all downloads come from, or adds to it what
it built, if the other made it of the same commit. The page links to the newest that a release
has for each system (`website/page.sh`). Linux' koeyo is built in a container with Ubuntu 22.04
(`website/linux`), so that it runs where glibc is 2.35 or newer, and is put in an AppImage and in
a Flatpak that runs on Flathub's runtime.

koeyo for browsers is on the website, under `/app/`, and is published by itself, as nobody has to
install it (it takes `rustup target add wasm32-unknown-unknown`, and
`cargo install --locked wasm-bindgen-cli` in the version that `Cargo.lock` has):

```sh
website/publish-web.sh         # or with --dry-run, to only have it in target/website-app
```

Whoever opens the page gets the newest one. Pages that are open notice within 15 minutes that there's
a newer one, and load it by themselves (`client/src/web/update.rs`), once nobody looks at them and
nothing would be lost: not during a call, nor with a message half written. Where the user was, they
are again.

Clients update themselves: when they open, every 15 minutes, and when their user asks for it
(Settings, Updates), they read `update.json` (Windows') or
`update-linux.json` (the AppImage's) from the newest release that has it, which names the
installer or the AppImage, its size and its SHA-256, and is signed (`update.sig`,
`update-linux.sig`: Ed25519). A newer one is fetched and checked, and an "Update" button installs
it without a word, after which koeyo starts again. A Flatpak can't replace itself: its button
shows where the new one is. Both scripts sign with `~/.koeyo-publish/update-signing.pem`, whose
public half is in `client/src/update.rs`; keep a copy of that key somewhere safe, for without it,
nobody's koeyo can be updated anymore. Builds are numbered by when they were published
(`KOEYO_BUILD`), and others, such as `cargo run`'s, aren't updated.

When the version in `common/src/proto.rs` changed, update the servers along with it: before the
clients.

It was set up once, on the server:

```sh
sudo certbot certonly --nginx -d koeyo.rustychads.com --deploy-hook 'systemctl reload nginx'
sudo install -d -o "$USER" /var/www/koeyo
sudo install -m 644 website/nginx.conf /etc/nginx/sites-available/koeyo
sudo ln -s /etc/nginx/sites-available/koeyo /etc/nginx/sites-enabled/
sudo nginx -t && sudo systemctl reload nginx
```
