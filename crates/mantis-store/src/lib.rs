//! Where Mantis keeps what must outlive the window: projects, each one's
//! design, its conversation and the trace of every turn, the agent's memory,
//! and the files of a project's workspace.
//!
//! Everything goes through one contract, [`Api`]. Three things implement it:
//!
//! - [`Db`] is the store itself, on SQLite.
//! - [`serve`] puts a [`Db`] behind HTTP.
//! - [`Client`] speaks that HTTP.
//!
//! The app only ever holds a [`Client`]. Today it starts a server of its own on
//! this machine and talks to that; pointed at another address it talks to one
//! hosted elsewhere, and nothing above this crate changes. `mantis-server` is
//! the same server as a program of its own, for when it is.

mod client;
mod db;
mod server;
mod writer;

pub use client::Client;
pub use db::Db;
pub use server::{Server, serve};
pub use writer::Writer;

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Milliseconds since 1970, which is how the store records when.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub created_at: i64,
    /// When its design, conversation or files last changed.
    pub updated_at: i64,
    /// What it is marked with in the sidebar: an icon's name and a colour's, if it was given them.
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
}

/// What to change about a project. What is left out stays as it is; an empty icon or
/// colour takes the one it had away.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ProjectChange {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
}

/// One conversation in a project. A project has as many as are started in it, and all of
/// them work on its one design.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatInfo {
    pub id: String,
    pub project: String,
    /// Empty until it is named, usually from what was first asked in it.
    pub title: String,
    pub created_at: i64,
    /// When something was last said in it.
    pub updated_at: i64,
}

/// What a project starts with.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct NewProject {
    pub name: String,
    /// The design, if it has one already.
    #[serde(default)]
    pub board: Option<Value>,
    /// The first conversation's turns, if it has had one. A project starts with one
    /// conversation either way.
    #[serde(default)]
    pub chat: Option<Value>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    /// Where it was brought in from. Creating a project from a source that has been
    /// brought in before returns the project it became, so an import can be run again.
    #[serde(default)]
    pub source: Option<String>,
}

/// A project's design, and how many times it has been written.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Document {
    pub revision: u64,
    pub data: Value,
}

/// One thing that happened in a turn, as it happened: a piece of text, a thought, a tool
/// call and what it returned. The conversation is what is shown; the trace is what occurred.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TraceEvent {
    /// Its place in the project's trace. The store assigns it.
    #[serde(default)]
    pub seq: i64,
    /// Which conversation of the project, and which turn of it, it belongs to.
    #[serde(default)]
    pub chat: Option<String>,
    pub turn: u32,
    pub at: i64,
    pub kind: String,
    pub data: Value,
}

/// Something the agent has noted to know next time. With a project it is about that
/// project; without one it is about the person and holds everywhere.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Memory {
    pub project: Option<String>,
    pub name: String,
    pub content: String,
    pub updated_at: i64,
}

/// A file in a project's workspace, without its contents.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileInfo {
    /// Relative to the workspace, with `/` between folders: `firmware/src/main.c`.
    pub path: String,
    pub size: u64,
    pub media_type: String,
    pub updated_at: i64,
}

/// No file may be larger than this.
pub const MAX_FILE_BYTES: usize = 32 * 1024 * 1024;

/// One recorded version of a project's design: its files as they were, with a message.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Revision {
    /// Counts up from 1 within a project.
    pub number: u64,
    pub message: String,
    pub at: i64,
    /// How many files it holds.
    pub files: usize,
}

/// The store's contract. Methods take `&self` and may be called from any thread.
pub trait Api: Send + Sync {
    /// Every project that has not been deleted, the most recently changed first.
    fn projects(&self) -> Result<Vec<Project>>;
    fn create_project(&self, new: &NewProject) -> Result<Project>;
    /// Change a project's name, icon or colour. A name already in use is given a number, as a new one is.
    fn update_project(&self, id: &str, change: &ProjectChange) -> Result<Project>;
    fn rename_project(&self, id: &str, name: &str) -> Result<Project> {
        self.update_project(id, &ProjectChange { name: Some(name.to_string()), ..Default::default() })
    }
    fn delete_project(&self, id: &str) -> Result<()>;

    fn board(&self, id: &str) -> Result<Document>;
    /// Returns the new revision.
    fn put_board(&self, id: &str, data: &Value) -> Result<u64>;

    /// A project's conversations, or every project's, the most recently spoken in first.
    fn chats(&self, project: Option<&str>) -> Result<Vec<ChatInfo>>;
    fn create_chat(&self, project: &str, title: &str) -> Result<ChatInfo>;
    fn rename_chat(&self, chat: &str, title: &str) -> Result<ChatInfo>;
    fn delete_chat(&self, chat: &str) -> Result<()>;
    /// A conversation's turns, as an array.
    fn chat(&self, chat: &str) -> Result<Value>;
    fn put_chat(&self, chat: &str, turns: &Value) -> Result<()>;

    fn append_trace(&self, id: &str, events: &[TraceEvent]) -> Result<()>;
    /// Events after `after` in the trace, oldest first, `limit` at most.
    fn trace(&self, id: &str, after: i64, limit: u32) -> Result<Vec<TraceEvent>>;

    /// What holds everywhere, then what is about this project, each by name.
    fn memories(&self, project: Option<&str>) -> Result<Vec<Memory>>;
    /// Note something, replacing what was noted under the same name.
    fn remember(&self, project: Option<&str>, name: &str, content: &str) -> Result<Memory>;
    /// True if there was something under that name.
    fn forget(&self, project: Option<&str>, name: &str) -> Result<bool>;

    fn files(&self, id: &str) -> Result<Vec<FileInfo>>;
    fn read_file(&self, id: &str, path: &str) -> Result<Vec<u8>>;
    fn write_file(&self, id: &str, path: &str, bytes: &[u8], media_type: &str) -> Result<FileInfo>;
    fn delete_file(&self, id: &str, path: &str) -> Result<bool>;

    /// Record the design's files as the next version. A file that has not changed is kept
    /// once however many versions hold it. Refused when nothing changed since the last.
    fn commit(&self, id: &str, message: &str, files: &std::collections::BTreeMap<String, String>) -> Result<Revision>;
    /// Every version of a project's design, newest first.
    fn revisions(&self, id: &str) -> Result<Vec<Revision>>;
    /// The files of one version.
    fn revision_files(&self, id: &str, number: u64) -> Result<std::collections::BTreeMap<String, String>>;
}

/// A conversation's title as the store keeps it: one line, 80 characters at most.
pub fn clean_title(title: &str) -> String {
    title.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(80).collect()
}

/// A workspace path as the store keeps it, or why it cannot be one. Files stay inside
/// their project: no absolute paths, no `..`, nothing that is not a plain name.
pub fn clean_path(path: &str) -> Result<String> {
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    if parts.is_empty() || path.starts_with('/') || path.len() > 512 {
        anyhow::bail!("not a workspace path: {path:?}");
    }
    if parts.iter().any(|p| *p == ".." || p.contains('\\') || p.chars().any(char::is_control)) {
        anyhow::bail!("not a workspace path: {path:?}");
    }
    Ok(parts.join("/"))
}

/// The media type a file's name suggests, for one written without saying.
pub fn media_type_of(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "md" => "text/markdown",
        "txt" | "log" | "c" | "h" | "cpp" | "hpp" | "ino" | "rs" | "py" | "js" | "ts" | "toml" | "yaml" | "yml" | "ini" | "cfg" | "csv" | "s" | "ld" | "cmake" => "text/plain",
        "json" => "application/json",
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "svg" => "image/svg+xml",
        "zip" => "application/zip",
        "step" | "stp" => "model/step",
        "stl" => "model/stl",
        "bin" | "hex" | "elf" | "uf2" => "application/octet-stream",
        _ => "application/octet-stream",
    }
}
