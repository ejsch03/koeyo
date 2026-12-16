use anyhow::{Context, Result, anyhow};
use clap::Parser;
use koeyo_common::{net, proto::DEFAULT_PORT};
use koeyo_server::{Db, Server};
use std::{
    fs,
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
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
    /// by. Whoever has that can pass for the server
    #[arg(long, default_value = "koeyo-data")]
    data: PathBuf,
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

    let server = Server::new(endpoint, db, args.sign_up_password);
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
