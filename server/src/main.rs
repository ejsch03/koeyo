use anyhow::{Context, Result, anyhow};
use clap::Parser;
use koeyo_common::{
    net::{self, WebCertificate},
    proto::{DEFAULT_PORT, check_name},
};
use koeyo_server::{
    Bot, Db, Options, Server,
    music::{Library, Local, Pictures, Spotify, setup},
};
use std::{
    fs,
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::Arc,
    time::Duration,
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
    /// by (whoever has that can pass for the server), and the Spotify account that the music
    /// bot uses, once an admin logged it in
    #[arg(long, default_value = "koeyo-data")]
    data: PathBuf,

    /// Takes browsers too: a certificate for the server's name, as websites have (PEM, with
    /// those that vouch for it: certbot's fullchain.pem). It's read again when it's renewed
    #[arg(long, env = "KOEYO_WEB_CERTIFICATE", requires = "web_key")]
    web_certificate: Option<PathBuf>,

    /// The private key of that (PEM: certbot's privkey.pem)
    #[arg(long, env = "KOEYO_WEB_KEY", requires = "web_certificate")]
    web_key: Option<PathBuf>,

    /// Goes without a music bot
    #[arg(long, env = "KOEYO_NO_BOT")]
    no_bot: bool,

    /// What the music bot is called
    #[arg(long, env = "KOEYO_BOT_NAME", default_value = "kun-bot")]
    bot_name: String,

    /// The key for MusicLink, which the bot turns links from other music services into
    /// Spotify's with. Better given in the environment
    #[arg(long, env = "KOEYO_MUSICLINK_KEY", hide_env_values = true)]
    musiclink_key: Option<String>,

    /// A key for KLIPY, where GIFs are searched for (free, from partner.klipy.com). Better
    /// given in the environment
    #[arg(long, env = "KOEYO_KLIPY_KEY", hide_env_values = true)]
    gif_key: Option<String>,

    /// The name of the user who owns the server: they name it, give it its picture, and
    /// make others admins. If they have no account yet, the one by that name will
    #[arg(long, env = "KOEYO_OWNER")]
    owner: Option<String>,

    /// What the pictures are called that the bot's `w` shows one of (from w/ in the data
    /// folder)
    #[arg(long, env = "KOEYO_PICTURES_TITLE", default_value = "Pictures")]
    pictures_title: String,
}

/// The music bot, if there's to be one.
fn bot(args: &Args) -> Result<Option<Bot>> {
    if args.no_bot {
        return Ok(None);
    }
    let folder = args.data.join("spotify");
    check_name(&args.bot_name).map_err(|why| anyhow!("the bot's name: {why}"))?;
    let spotify = Spotify::new(&folder, args.musiclink_key.clone(), Some(this_program()?))?;
    let has = spotify.has();
    if !has.app {
        info!("the music channel only finds songs: an admin can give it a Spotify app in koeyo");
    }
    if args.musiclink_key.is_none() {
        info!("the music bot takes no links from elsewhere than Spotify: there's no MusicLink key");
    }
    // So that problems show now, and not once someone asks for a song.
    let trying = spotify.clone();
    match has.account {
        true => drop(tokio::spawn(async move {
            match trying.session().await {
                Ok(_) => info!("the music bot is logged in to Spotify"),
                Err(e) => warn!("the music bot can't log in to Spotify: {e:#}"),
            }
        })),
        false => info!("the music bot has no Spotify account: an admin can log it in from koeyo"),
    }
    // Songs on the server, if there are: `./name` and `/folder`.
    let media = args.data.join("media");
    let library: Arc<dyn Library> = match media.is_dir() {
        true => Arc::new(Local::new(media, Arc::new(spotify.clone()))),
        false => {
            info!(
                "the music bot plays no files: there's no {}",
                media.display()
            );
            Arc::new(spotify.clone())
        }
    };
    let folder = args.data.join("w");
    let pictures = folder.is_dir().then(|| Pictures {
        title: args.pictures_title.clone(),
        folder,
    });
    Ok(Some(Bot {
        name: args.bot_name.clone(),
        library,
        spotify: Some(spotify),
        pictures,
    }))
}

/// How often the certificate for browsers is looked at, in case it was renewed.
const RENEWED: Duration = Duration::from_secs(3600);

/// What browsers know the server by, if they're to be let in.
fn web(args: &Args) -> Result<Option<Arc<WebCertificate>>> {
    let (Some(chain), Some(key)) = (args.web_certificate.clone(), args.web_key.clone()) else {
        info!("browsers can't connect: there's no certificate for them");
        return Ok(None);
    };
    let certificate = WebCertificate::load(chain, key)
        .map_err(|e| anyhow!("can't use the certificate for browsers: {e}"))?;
    let certificate = Arc::new(certificate);
    let looked_at = certificate.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(RENEWED).await;
            match looked_at.renew() {
                Ok(true) => info!("there's a new certificate for browsers"),
                Ok(false) => {}
                Err(e) => warn!("can't read the certificate for browsers again: {e}"),
            }
        }
    });
    info!("browsers can connect, too");
    Ok(Some(certificate))
}

/// What runs now, also once its file was replaced by a newer one.
fn this_program() -> Result<PathBuf> {
    match cfg!(target_os = "linux") {
        true => Ok("/proc/self/exe".into()),
        false => Ok(std::env::current_exe()?),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| "info,sqlx=warn".into());
    tracing_subscriber::fmt().with_env_filter(filter).init();
    // The server calls itself like this, to try a Spotify account.
    let mut called = std::env::args_os().skip(1);
    if let (Some(what), Some(folder)) = (called.next(), called.next())
        && what == setup::TRY
    {
        std::process::exit(setup::try_spotify(folder.into()).await);
    }
    let args = Args::parse();

    let db = Db::connect(&args.database).await?;
    fs::create_dir_all(&args.data)
        .with_context(|| format!("can't make the folder {}", args.data.display()))?;
    let path = args.data.join("identity.pem");
    let identity = net::Identity::load(&path)
        .map_err(|e| anyhow!("can't use the identity in {}: {e}", path.display()))?;
    let fingerprint = identity.fingerprint();
    let endpoint = net::listen_to_all(args.listen, identity, web(&args)?)
        .map_err(|e| anyhow!("can't listen at {}: {e}", args.listen))?;
    info!("listening at {}", endpoint.local_addr()?);
    info!("fingerprint, for users to compare: {fingerprint}");

    let bot = bot(&args)?;
    let options = Options {
        gif_key: args.gif_key.clone(),
        sign_up_password: args.sign_up_password,
        owner: args.owner,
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
