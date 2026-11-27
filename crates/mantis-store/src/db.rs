//! The store itself, on SQLite.

use crate::{Api, Document, FileInfo, MAX_FILE_BYTES, Memory, NewProject, Project, TraceEvent, clean_path, now_ms};
use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use std::path::Path;
use std::sync::Mutex;

/// The tables. A project's design and conversation are each one document: they are read
/// and written whole. Its trace only grows. `PRAGMA user_version` says which of these a
/// file has, so a later build can add to them.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS projects (
    id         TEXT PRIMARY KEY,
    name       TEXT NOT NULL,
    source     TEXT UNIQUE,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    deleted_at INTEGER
);
CREATE TABLE IF NOT EXISTS boards (
    project_id TEXT PRIMARY KEY REFERENCES projects(id),
    revision   INTEGER NOT NULL,
    data       TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS chats (
    project_id TEXT PRIMARY KEY REFERENCES projects(id),
    turns      TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS trace (
    seq        INTEGER PRIMARY KEY AUTOINCREMENT,
    project_id TEXT NOT NULL REFERENCES projects(id),
    turn       INTEGER NOT NULL,
    at         INTEGER NOT NULL,
    kind       TEXT NOT NULL,
    data       TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS trace_by_project ON trace(project_id, seq);
CREATE TABLE IF NOT EXISTS memory (
    scope      TEXT NOT NULL,
    name       TEXT NOT NULL,
    content    TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (scope, name)
);
CREATE TABLE IF NOT EXISTS files (
    project_id TEXT NOT NULL REFERENCES projects(id),
    path       TEXT NOT NULL,
    media_type TEXT NOT NULL,
    content    BLOB NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (project_id, path)
);
CREATE TABLE IF NOT EXISTS blobs (
    hash    TEXT PRIMARY KEY,
    content TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS revisions (
    project_id TEXT NOT NULL REFERENCES projects(id),
    number     INTEGER NOT NULL,
    message    TEXT NOT NULL,
    at         INTEGER NOT NULL,
    tree       TEXT NOT NULL,
    PRIMARY KEY (project_id, number)
);
";

/// A file's contents named by what they are, so the same contents are kept once.
fn hash(text: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// Memory that holds everywhere is kept under this scope; a project's under its id.
const EVERYWHERE: &str = "";

pub struct Db {
    conn: Mutex<Connection>,
}

impl Db {
    /// Open the store in a file, making the file and its folder if they are not there.
    pub fn open(path: &Path) -> Result<Db> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        Db::prepare(Connection::open(path).with_context(|| format!("opening {}", path.display()))?)
    }

    /// A store that lives only as long as it is held, for tests.
    pub fn in_memory() -> Result<Db> {
        Db::prepare(Connection::open_in_memory()?)
    }

    fn prepare(conn: Connection) -> Result<Db> {
        // Writers wait for each other rather than fail, and a reader never waits for a writer.
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let _ = conn.pragma_update(None, "journal_mode", "WAL");
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.execute_batch(SCHEMA)?;
        conn.pragma_update(None, "user_version", 1)?;
        Ok(Db { conn: Mutex::new(conn) })
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The project, if it is there and has not been deleted.
    fn project(conn: &Connection, id: &str) -> Result<Project> {
        conn.query_row("SELECT id, name, created_at, updated_at FROM projects WHERE id = ?1 AND deleted_at IS NULL", [id], |r| Ok(Project { id: r.get(0)?, name: r.get(1)?, created_at: r.get(2)?, updated_at: r.get(3)? }))
            .optional()?
            .ok_or_else(|| anyhow!("no project {id}"))
    }

    /// `name`, or the first of `name 2`, `name 3` that no other project has.
    fn free_name(conn: &Connection, name: &str, except: Option<&str>) -> Result<String> {
        let name = Some(name.trim()).filter(|n| !n.is_empty()).unwrap_or("Untitled");
        for n in 1.. {
            let candidate = if n == 1 { name.to_string() } else { format!("{name} {n}") };
            let taken: Option<String> = conn.query_row("SELECT id FROM projects WHERE name = ?1 AND deleted_at IS NULL", [&candidate], |r| r.get(0)).optional()?;
            if taken.is_none() || taken.as_deref() == except {
                return Ok(candidate);
            }
        }
        unreachable!("some number is free")
    }

    fn touch(conn: &Connection, id: &str) -> Result<()> {
        conn.execute("UPDATE projects SET updated_at = ?2 WHERE id = ?1", params![id, now_ms()])?;
        Ok(())
    }
}

impl Api for Db {
    fn projects(&self) -> Result<Vec<Project>> {
        let conn = self.conn();
        let mut q = conn.prepare("SELECT id, name, created_at, updated_at FROM projects WHERE deleted_at IS NULL ORDER BY updated_at DESC, name")?;
        let rows = q.query_map([], |r| Ok(Project { id: r.get(0)?, name: r.get(1)?, created_at: r.get(2)?, updated_at: r.get(3)? }))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn create_project(&self, new: &NewProject) -> Result<Project> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        if let Some(source) = &new.source {
            let before: Option<String> = tx.query_row("SELECT id FROM projects WHERE source = ?1", [source], |r| r.get(0)).optional()?;
            if let Some(id) = before {
                // Brought in before. If it was deleted since, it stays deleted.
                return Db::project(&tx, &id).with_context(|| format!("{source} was brought in before and has since been deleted"));
            }
        }
        let (id, now) = (uuid::Uuid::now_v7().to_string(), now_ms());
        let name = Db::free_name(&tx, &new.name, None)?;
        tx.execute("INSERT INTO projects (id, name, source, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4)", params![id, name, new.source, now])?;
        if let Some(board) = &new.board {
            tx.execute("INSERT INTO boards (project_id, revision, data, updated_at) VALUES (?1, 1, ?2, ?3)", params![id, board.to_string(), now])?;
        }
        if let Some(chat) = &new.chat {
            tx.execute("INSERT INTO chats (project_id, turns, updated_at) VALUES (?1, ?2, ?3)", params![id, chat.to_string(), now])?;
        }
        tx.commit()?;
        Ok(Project { id, name, created_at: now, updated_at: now })
    }

    fn rename_project(&self, id: &str, name: &str) -> Result<Project> {
        let conn = self.conn();
        Db::project(&conn, id)?;
        let name = Db::free_name(&conn, name, Some(id))?;
        conn.execute("UPDATE projects SET name = ?2 WHERE id = ?1", params![id, name])?;
        Db::project(&conn, id)
    }

    fn delete_project(&self, id: &str) -> Result<()> {
        let conn = self.conn();
        Db::project(&conn, id)?;
        // Kept, and out of every list: a mistake can still be taken back by hand.
        conn.execute("UPDATE projects SET deleted_at = ?2 WHERE id = ?1", params![id, now_ms()])?;
        Ok(())
    }

    fn board(&self, id: &str) -> Result<Document> {
        let conn = self.conn();
        Db::project(&conn, id)?;
        let row: Option<(u64, String)> = conn.query_row("SELECT revision, data FROM boards WHERE project_id = ?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        let (revision, data) = row.ok_or_else(|| anyhow!("project {id} has no design yet"))?;
        Ok(Document { revision, data: serde_json::from_str(&data)? })
    }

    fn put_board(&self, id: &str, data: &Value) -> Result<u64> {
        let conn = self.conn();
        Db::project(&conn, id)?;
        let revision: u64 = conn.query_row(
            "INSERT INTO boards (project_id, revision, data, updated_at) VALUES (?1, 1, ?2, ?3)
             ON CONFLICT(project_id) DO UPDATE SET revision = revision + 1, data = excluded.data, updated_at = excluded.updated_at
             RETURNING revision",
            params![id, data.to_string(), now_ms()],
            |r| r.get(0),
        )?;
        Db::touch(&conn, id)?;
        Ok(revision)
    }

    fn chat(&self, id: &str) -> Result<Value> {
        let conn = self.conn();
        Db::project(&conn, id)?;
        let turns: Option<String> = conn.query_row("SELECT turns FROM chats WHERE project_id = ?1", [id], |r| r.get(0)).optional()?;
        Ok(match turns {
            Some(text) => serde_json::from_str(&text)?,
            None => Value::Array(Vec::new()),
        })
    }

    fn put_chat(&self, id: &str, turns: &Value) -> Result<()> {
        if !turns.is_array() {
            bail!("a conversation is an array of turns");
        }
        let conn = self.conn();
        Db::project(&conn, id)?;
        conn.execute(
            "INSERT INTO chats (project_id, turns, updated_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(project_id) DO UPDATE SET turns = excluded.turns, updated_at = excluded.updated_at",
            params![id, turns.to_string(), now_ms()],
        )?;
        Db::touch(&conn, id)
    }

    fn append_trace(&self, id: &str, events: &[TraceEvent]) -> Result<()> {
        let mut conn = self.conn();
        Db::project(&conn, id)?;
        let tx = conn.transaction()?;
        for e in events {
            tx.execute("INSERT INTO trace (project_id, turn, at, kind, data) VALUES (?1, ?2, ?3, ?4, ?5)", params![id, e.turn, e.at, e.kind, e.data.to_string()])?;
        }
        Ok(tx.commit()?)
    }

    fn trace(&self, id: &str, after: i64, limit: u32) -> Result<Vec<TraceEvent>> {
        let conn = self.conn();
        Db::project(&conn, id)?;
        let mut q = conn.prepare("SELECT seq, turn, at, kind, data FROM trace WHERE project_id = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3")?;
        let rows = q.query_map(params![id, after, limit.clamp(1, 5000)], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get::<_, String>(4)?)))?;
        rows.map(|row| {
            let (seq, turn, at, kind, data) = row?;
            Ok(TraceEvent { seq, turn, at, kind, data: serde_json::from_str(&data)? })
        })
        .collect()
    }

    fn memories(&self, project: Option<&str>) -> Result<Vec<Memory>> {
        let conn = self.conn();
        let mut q = conn.prepare("SELECT scope, name, content, updated_at FROM memory WHERE scope = ?1 OR scope = ?2 ORDER BY scope, name")?;
        let rows = q.query_map(params![EVERYWHERE, project.unwrap_or(EVERYWHERE)], |r| {
            let scope: String = r.get(0)?;
            Ok(Memory { project: Some(scope).filter(|s| !s.is_empty()), name: r.get(1)?, content: r.get(2)?, updated_at: r.get(3)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn remember(&self, project: Option<&str>, name: &str, content: &str) -> Result<Memory> {
        let name = name.trim();
        if name.is_empty() || name.len() > 120 {
            bail!("a memory needs a short name");
        }
        let conn = self.conn();
        if let Some(id) = project {
            Db::project(&conn, id)?;
        }
        let now = now_ms();
        conn.execute(
            "INSERT INTO memory (scope, name, content, updated_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(scope, name) DO UPDATE SET content = excluded.content, updated_at = excluded.updated_at",
            params![project.unwrap_or(EVERYWHERE), name, content, now],
        )?;
        Ok(Memory { project: project.map(String::from), name: name.to_string(), content: content.to_string(), updated_at: now })
    }

    fn forget(&self, project: Option<&str>, name: &str) -> Result<bool> {
        Ok(self.conn().execute("DELETE FROM memory WHERE scope = ?1 AND name = ?2", params![project.unwrap_or(EVERYWHERE), name.trim()])? > 0)
    }

    fn files(&self, id: &str) -> Result<Vec<FileInfo>> {
        let conn = self.conn();
        Db::project(&conn, id)?;
        let mut q = conn.prepare("SELECT path, length(content), media_type, updated_at FROM files WHERE project_id = ?1 ORDER BY path")?;
        let rows = q.query_map([id], |r| Ok(FileInfo { path: r.get(0)?, size: r.get(1)?, media_type: r.get(2)?, updated_at: r.get(3)? }))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn read_file(&self, id: &str, path: &str) -> Result<Vec<u8>> {
        let path = clean_path(path)?;
        let conn = self.conn();
        Db::project(&conn, id)?;
        conn.query_row("SELECT content FROM files WHERE project_id = ?1 AND path = ?2", params![id, path], |r| r.get(0)).optional()?.ok_or_else(|| anyhow!("no file {path}"))
    }

    fn write_file(&self, id: &str, path: &str, bytes: &[u8], media_type: &str) -> Result<FileInfo> {
        let path = clean_path(path)?;
        if bytes.len() > MAX_FILE_BYTES {
            bail!("{path} is {} bytes; a file may be {MAX_FILE_BYTES} at most", bytes.len());
        }
        let media_type = Some(media_type.trim()).filter(|m| !m.is_empty()).unwrap_or_else(|| crate::media_type_of(&path));
        let conn = self.conn();
        Db::project(&conn, id)?;
        let now = now_ms();
        conn.execute(
            "INSERT INTO files (project_id, path, media_type, content, updated_at) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(project_id, path) DO UPDATE SET media_type = excluded.media_type, content = excluded.content, updated_at = excluded.updated_at",
            params![id, path, media_type, bytes, now],
        )?;
        Db::touch(&conn, id)?;
        Ok(FileInfo { path, size: bytes.len() as u64, media_type: media_type.to_string(), updated_at: now })
    }

    fn delete_file(&self, id: &str, path: &str) -> Result<bool> {
        let path = clean_path(path)?;
        let conn = self.conn();
        Db::project(&conn, id)?;
        Ok(conn.execute("DELETE FROM files WHERE project_id = ?1 AND path = ?2", params![id, path])? > 0)
    }

    fn commit(&self, id: &str, message: &str, files: &std::collections::BTreeMap<String, String>) -> Result<crate::Revision> {
        let message = message.trim();
        if message.is_empty() {
            bail!("a version needs a message saying what changed");
        }
        let mut tree = serde_json::Map::new();
        for path in files.keys() {
            let clean = clean_path(path)?;
            if &clean != path {
                bail!("not a design path: {path:?}");
            }
        }
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        Db::project(&tx, id)?;
        for (path, text) in files {
            let h = hash(text);
            tx.execute("INSERT OR IGNORE INTO blobs (hash, content) VALUES (?1, ?2)", params![h, text])?;
            tree.insert(path.clone(), Value::String(h));
        }
        let tree = Value::Object(tree).to_string();
        let last: Option<(u64, String)> = tx.query_row("SELECT number, tree FROM revisions WHERE project_id = ?1 ORDER BY number DESC LIMIT 1", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
        if let Some((n, before)) = &last
            && *before == tree
        {
            bail!("nothing has changed since version {n}");
        }
        let number = last.map_or(1, |(n, _)| n + 1);
        let at = now_ms();
        tx.execute("INSERT INTO revisions (project_id, number, message, at, tree) VALUES (?1, ?2, ?3, ?4, ?5)", params![id, number, message, at, tree])?;
        Db::touch(&tx, id)?;
        tx.commit()?;
        Ok(crate::Revision { number, message: message.to_string(), at, files: files.len() })
    }

    fn revisions(&self, id: &str) -> Result<Vec<crate::Revision>> {
        let conn = self.conn();
        Db::project(&conn, id)?;
        let mut q = conn.prepare("SELECT number, message, at, tree FROM revisions WHERE project_id = ?1 ORDER BY number DESC")?;
        let rows = q.query_map([id], |r| {
            let tree: String = r.get(3)?;
            let files = serde_json::from_str::<Value>(&tree).ok().and_then(|v| v.as_object().map(|o| o.len())).unwrap_or(0);
            Ok(crate::Revision { number: r.get(0)?, message: r.get(1)?, at: r.get(2)?, files })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn revision_files(&self, id: &str, number: u64) -> Result<std::collections::BTreeMap<String, String>> {
        let conn = self.conn();
        Db::project(&conn, id)?;
        let tree: String = conn.query_row("SELECT tree FROM revisions WHERE project_id = ?1 AND number = ?2", params![id, number], |r| r.get(0)).optional()?.ok_or_else(|| anyhow!("there is no version {number}"))?;
        let tree: serde_json::Map<String, Value> = serde_json::from_str(&tree).context("a version's file list is damaged")?;
        let mut out = std::collections::BTreeMap::new();
        for (path, h) in tree {
            let h = h.as_str().unwrap_or_default();
            let text: String = conn.query_row("SELECT content FROM blobs WHERE hash = ?1", [h], |r| r.get(0)).optional()?.ok_or_else(|| anyhow!("version {number} is missing the contents of {path}"))?;
            out.insert(path, text);
        }
        Ok(out)
    }
}
