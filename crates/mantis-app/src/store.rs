//! The app's end of the store.
//!
//! Projects, their designs and conversations, the trace of each turn, the agent's
//! memory and the workspace files are all kept by a store the app reaches over
//! HTTP (`mantis-store`). Unless told of one elsewhere, the app starts that store
//! itself, on this machine, in a SQLite file under Application Support. Set
//! `MANTIS_STORE_URL` (and `MANTIS_STORE_TOKEN`) and it uses the one there instead;
//! nothing else in the app knows the difference.

use crate::transcript::Chat;
use anyhow::{Context, Result};
use mantis_agent::Place;
use mantis_core::Board;
use mantis_store::{Api, Client, Db, NewProject, Project, Server, Writer, serve};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub struct Store {
    pub api: Arc<dyn Api>,
    /// Every write goes through here, so that nothing waits for one.
    pub writer: Writer,
    /// The server, when it is the app's own. Dropping it stops it.
    _server: Option<Server>,
}

/// Where the app's own store keeps its file.
fn database() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join("Library/Application Support/Mantis/mantis.db")
}

impl Store {
    /// Connect to the store named by `MANTIS_STORE_URL`, or start one here.
    pub fn start() -> Result<Arc<Store>> {
        let named = std::env::var("MANTIS_STORE_URL").ok().filter(|u| !u.trim().is_empty());
        let (client, server) = match named {
            Some(url) => {
                let client = Client::new(&url, std::env::var("MANTIS_STORE_TOKEN").ok().filter(|t| !t.is_empty()));
                if !client.healthy() {
                    anyhow::bail!("the store at {url} did not answer, or did not take the token");
                }
                (client, None)
            }
            None => {
                // Its own server listens only on this machine, with a token made for this run.
                let token = uuid::Uuid::new_v4().to_string();
                let db = Db::open(&database()).context("opening the store")?;
                let server = serve(Arc::new(db), "127.0.0.1:0", Some(token.clone()))?;
                (Client::new(&server.url, Some(token)), Some(server))
            }
        };
        let api: Arc<dyn Api> = Arc::new(client);
        Ok(Arc::new(Store { writer: Writer::new(api.clone()), api, _server: server }))
    }

    /// Where a project's session saves to, and where its agent's memory and files are.
    pub fn place(&self, project: &str) -> Place {
        Place { store: self.api.clone(), writer: self.writer.clone(), project: project.to_string() }
    }

    /// Bring a `.mantis` folder into the store as a project: its board, its operation log and
    /// its conversation. A folder brought in before gives the project it became. The folder
    /// itself is left as it is.
    pub fn import_folder(&self, folder: &Path) -> Result<Project> {
        let folder = folder.canonicalize().unwrap_or_else(|_| folder.to_path_buf());
        let board = Board::load(&folder)?;
        let chat = Chat::load(&folder);
        self.api.create_project(&NewProject {
            name: folder.file_stem().and_then(|s| s.to_str()).unwrap_or("Untitled").to_string(),
            board: Some(serde_json::to_value(&board)?),
            chat: Some(serde_json::to_value(&chat.turns)?),
            source: Some(folder.to_string_lossy().into_owned()),
        })
    }

    /// Bring in every project folder in `dir` that has not been brought in yet.
    pub fn import_folders(&self, dir: &Path) {
        let folders = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "mantis") && p.join("board.json").exists());
        for folder in folders {
            // One that was brought in and then deleted is refused, which is as it should be.
            let _ = self.import_folder(&folder);
        }
    }

    /// Start a project with an empty board.
    pub fn create(&self, name: &str) -> Result<Project> {
        let project = self.api.create_project(&NewProject { name: name.to_string(), ..Default::default() })?;
        // The board carries the name the store settled on, which may have taken a number.
        self.api.put_board(&project.id, &serde_json::to_value(Board::new(&project.name, 50.0, 40.0))?)?;
        Ok(project)
    }

    /// A project's design and conversation.
    pub fn open(&self, project: &str) -> Result<(Board, Chat)> {
        let board = Board::from_value(self.api.board(project)?.data)?;
        let turns = serde_json::from_value(self.api.chat(project)?).unwrap_or_default();
        Ok((board, Chat { turns, ..Default::default() }))
    }
}
