//! The Mantis store as a program of its own, for hosting it somewhere other than
//! inside the app.
//!
//! ```sh
//! MANTIS_STORE_TOKEN=... mantis-server --db /var/lib/mantis/mantis.db --listen 0.0.0.0:8787
//! ```
//!
//! Point the app at it with `MANTIS_STORE_URL` and `MANTIS_STORE_TOKEN`. It speaks
//! plain HTTP: put it behind something that terminates TLS before it leaves a machine.

use anyhow::{Context, Result, bail};
use mantis_store::{Db, serve};
use std::path::PathBuf;
use std::sync::Arc;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let value = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("mantis-server --db <file> [--listen <address:port>]\n\nThe token clients must send is read from MANTIS_STORE_TOKEN.");
        return Ok(());
    }
    let db = PathBuf::from(value("--db").context("say where the store is kept: --db <file>")?);
    let listen = value("--listen").unwrap_or_else(|| "127.0.0.1:8787".into());
    let token = std::env::var("MANTIS_STORE_TOKEN").ok().filter(|t| !t.trim().is_empty());
    // Anyone who can reach an open address can read and change every project.
    if token.is_none() && !listen.starts_with("127.0.0.1:") && !listen.starts_with("localhost:") {
        bail!("refusing to listen on {listen} without a token: set MANTIS_STORE_TOKEN");
    }
    let server = serve(Arc::new(Db::open(&db)?), &listen, token)?;
    println!("mantis-server: {} at {}", db.display(), server.url);
    loop {
        std::thread::park();
    }
}
