//! Starts the Cursor BYOK server executable.
use std::{
    env,
    io::{self, Write},
    path::PathBuf,
};

use cursor_server::{config::ConsoleSource, App, Config, Error, Result};
use tracing_subscriber::prelude::*;

fn configuration() -> Result<Config> {
    let mut config = Config::from_env()?;
    let mut args = env::args_os().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .ok_or_else(|| Error::Config(format!("missing value for {arg:?}")))
        };
        match arg.to_str() {
            Some("--extension-mode") => {}
            Some("--console-dir") => {
                config.console = Some(ConsoleSource::Directory(PathBuf::from(value()?)))
            }
            Some("--app-version") => {
                config.app_version = value()?
                    .into_string()
                    .map_err(|_| Error::Config("invalid app version".into()))?;
            }
            _ => return Err(Error::Config(format!("unknown argument: {arg:?}"))),
        }
    }
    Ok(config)
}

#[tokio::main]
async fn main() -> Result<()> {
    let config = configuration()?;
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "cursor_server=info".into()),
        )
        .with(tracing_subscriber::fmt::layer().with_writer(io::stderr))
        .init();

    let app = App::new(config).await?;
    let listener = app.bind().await?;
    app.harness().cleanup_stale_settings().await?;
    let addr = listener.local_addr()?;
    let ready = serde_json::json!({"addr": addr, "port": addr.port(), "pid": std::process::id()});
    writeln!(io::stdout(), "CURSOR_BYOK_READY {ready}")?;
    io::stdout().flush()?;
    app.serve_until_signal(listener).await
}
