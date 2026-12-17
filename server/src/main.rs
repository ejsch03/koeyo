use anyhow::{Context, Result, anyhow};
use clap::Parser;
use koeyo_common::{
    net,
    proto::{DEFAULT_PORT, check_name, check_picture},
};
use koeyo_server::{Bot, Db, Options, Server, music::Spotify};
use std::{
    fs,
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::Arc,
};
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

#[derive(Parser)]
#[command(version, about = "The koeyo server")]
struct Args {
    /// Local UDP address, where clients connect. By default only from this computer;
    /// [::]:54288 takes them from anywhere
    #[arg(long, default_value_t = SocketAddr::from((Ipv4Addr::LOCALHOST, DEFAULT_PORT)))]
    listen: SocketAddr,

    /// The PostgreSQL database, such as postgres://koeyo:password@localhost/koeyo. Better
    /// given in the environment, which other users can't see
    #[arg(long, env = "DATABASE_URL", hide_env_values = true)]
    database: String,

    /// What people have to enter to make an account. Without it, nobody can make one. Better
    /// given in the environment, like the database
    #[arg(long, env = "KOEYO_SIGN_UP_PASSWORD", hide_env_values = true)]
    sign_up_password: Option<String>,

    /// Folder for what isn't in the database: the server's identity, which clients know it
    /// by (whoever has that can pass for the server); its picture, if there's an icon.webp,
    /// icon.png or icon.jpg; and the Spotify account that the music bot uses, if there's a
    /// spotify/credentials.json
    #[arg(long, default_value = "koeyo-data")]
    data: PathBuf,

    /// What the music bot is called
    #[arg(long, env = "KOEYO_BOT_NAME", default_value = "kun-bot")]
    bot_name: String,

    /// The key for MusicLink, which the bot turns links from other music services into
    /// Spotify's with. Better given in the environment
    #[arg(long, env = "KOEYO_MUSICLINK_KEY", hide_env_values = true)]
    musiclink_key: Option<String>,
}

/// The server's picture, if it has one.
fn icon(data: &Path) -> Option<Vec<u8>> {
    let found = ["icon.webp", "icon.png", "icon.jpg"].map(|name| data.join(name));
    let path = found.into_iter().find(|path| path.exists())?;
    let icon = fs::read(&path).inspect_err(|e| warn!("can't read {}: {e}", path.display()));
    let icon = icon.ok()?;
    match check_picture(&icon) {
        Ok(()) => Some(icon),
        Err(why) => {
            warn!("{} can't be the server's picture: {why}", path.display());
            None
        }
    }
}

/// The music bot, if there's a Spotify account for it.
fn bot(args: &Args) -> Result<Option<Bot>> {
    let folder = args.data.join("spotify");
    if !folder.join("credentials.json").exists() {
        info!("there's no music bot: {} has no credentials.json", folder.display());
        return Ok(None);
    }
    check_name(&args.bot_name).map_err(|why| anyhow!("the bot's name: {why}"))?;
    let spotify = Spotify::new(&folder, args.musiclink_key.clone())?;
    if args.musiclink_key.is_none() {
        info!("the music bot takes no links from elsewhere than Spotify: there's no MusicLink key");
    }
    // So that problems show now, and not once someone asks for a song.
    let trying = spotify.clone();
    tokio::spawn(async move {
        match trying.session().await {
            Ok(_) => info!("the music bot is logged in to Spotify"),
            Err(e) => warn!("the music bot can't log in to Spotify: {e:#}"),
        }
    });
    Ok(Some(Bot {
        name: args.bot_name.clone(),
        library: Arc::new(spotify),
    }))
}

#[tokio::main]
async fn main() -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,sqlx=warn".into());
    tracing_subscriber::fmt().with_env_filter(filter).init();
    let args = Args::parse();

    let db = Db::connect(&args.database).await?;
    fs::create_dir_all(&args.data)
        .with_context(|| format!("can't make the folder {}", args.data.display()))?;
    let path = args.data.join("identity.pem");
    let identity = net::Identity::load(&path)
        .map_err(|e| anyhow!("can't use the identity in {}: {e}", path.display()))?;
    let fingerprint = identity.fingerprint();
    let endpoint = net::listen(args.listen, identity)
        .map_err(|e| anyhow!("can't listen at {}: {e}", args.listen))?;
    info!("listening at {}", endpoint.local_addr()?);
    info!("fingerprint, for users to compare: {fingerprint}");

    let icon = icon(&args.data);
    let bot = bot(&args)?;
    let options = Options {
        sign_up_password: args.sign_up_password,
        icon,
        bot,
    };
    let server = Server::new(endpoint, db, options).await?;
    match server.takes_sign_ups() {
        true => info!("new accounts need the sign-up password"),
        false => warn!("nobody can make an account: there's no sign-up password"),
    }
    tokio::select! {
        () = server.run() => {}
        quit = tokio::signal::ctrl_c() => quit?,
    }
    info!("quitting");
    server.close().await;
    Ok(())
}
