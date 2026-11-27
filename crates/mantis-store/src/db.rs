//! The store itself, on SQLite.

use crate::{Api, ChatInfo, Document, FileInfo, MAX_FILE_BYTES, Memory, NewProject, Project, ProjectChange, TraceEvent, clean_path, clean_title, now_ms};
use anyhow::{Context, Result, anyhow, bail};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use std::path::Path;
use std::sync::Mutex;

/// The tables. A project's design and each of its conversations are one document each:
/// they are read and written whole. (`chats` is where a project's only conversation was
/// kept before a project could have several; it is read once, to bring them over.) Its trace only grows. `PRAGMA user_version` says which of these a
/// file has, so a later build can add to them.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS projects (
    id         TEXT PRIMARY KEY,
    name       TEXT NOT NULL,
    source     TEXT UNIQUE,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    deleted_at INTEGER,
    icon       TEXT,
    color      TEXT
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
    data       TEXT NOT NULL,
    chat_id    TEXT
);
CREATE INDEX IF NOT EXISTS trace_by_project ON trace(project_id, seq);
CREATE TABLE IF NOT EXISTS conversations (
    id         TEXT PRIMARY KEY,
    project_id TEXT NOT NULL REFERENCES projects(id),
    title      TEXT NOT NULL,
    turns      TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    deleted_at INTEGER
);
CREATE INDEX IF NOT EXISTS conversations_by_project ON conversations(project_id, updated_at);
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

const PROJECT: &str = "id, name, created_at, updated_at, icon, color";
fn project_row(r: &rusqlite::Row) -> rusqlite::Result<Project> {
    Ok(Project { id: r.get(0)?, name: r.get(1)?, created_at: r.get(2)?, updated_at: r.get(3)?, icon: r.get(4)?, color: r.get(5)? })
}

const CHAT: &str = "c.id, c.project_id, c.title, c.created_at, c.updated_at";
fn chat_row(r: &rusqlite::Row) -> rusqlite::Result<ChatInfo> {
    Ok(ChatInfo { id: r.get(0)?, project: r.get(1)?, title: r.get(2)?, created_at: r.get(3)?, updated_at: r.get(4)? })
}

/// What a conversation is called before anyone names it: the first thing asked in it, cut
/// to a few words.
fn first_asked(turns: &Value) -> String {
    let asked = turns.as_array().into_iter().flatten().find_map(|t| t["User"].as_str()).unwrap_or_default();
    let words = clean_title(asked);
    if words.chars().count() <= 48 {
        return words;
    }
    let cut: String = words.chars().take(48).collect();
    cut.rfind(' ').map_or(cut.clone(), |space| cut[..space].to_string())
}

/// An icon or colour as it is kept: none for an empty one.
fn mark(value: &Option<String>) -> Option<String> {
    value.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(|v| v.chars().take(40).collect())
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
        // Columns added since the first version go onto a file made before them.
        let added = [("projects", "icon"), ("projects", "color"), ("trace", "chat_id")];
        let had_tables: bool = conn.query_row("SELECT count(*) > 0 FROM sqlite_master WHERE name = 'projects'", [], |r| r.get(0))?;
        if had_tables {
            for (table, column) in added {
                let there: bool = conn.query_row(&format!("SELECT count(*) > 0 FROM pragma_table_info('{table}') WHERE name = '{column}'"), [], |r| r.get(0))?;
                if !there {
                    conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} TEXT"))?;
                }
            }
        }
        conn.execute_batch(SCHEMA)?;
        Db::bring_over_conversations(&conn)?;
        conn.pragma_update(None, "user_version", 2)?;
        Ok(Db { conn: Mutex::new(conn) })
    }

    /// Every project has a conversation: the one it had when it could only have one, or an
    /// empty one.
    fn bring_over_conversations(conn: &Connection) -> Result<()> {
        let mut q = conn.prepare(
            "SELECT p.id, ch.turns, coalesce(ch.updated_at, p.updated_at) FROM projects p LEFT JOIN chats ch ON ch.project_id = p.id
             WHERE NOT EXISTS (SELECT 1 FROM conversations c WHERE c.project_id = p.id)",
        )?;
        let missing: Vec<(String, Option<String>, i64)> = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<rusqlite::Result<_>>()?;
        for (project, turns, at) in missing {
            let turns = turns.unwrap_or_else(|| "[]".into());
            let title = serde_json::from_str::<Value>(&turns).map(|t| first_asked(&t)).unwrap_or_default();
            conn.execute(
                "INSERT INTO conversations (id, project_id, title, turns, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
                params![uuid::Uuid::now_v7().to_string(), project, title, turns, at],
            )?;
        }
        Ok(())
    }

    fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The project, if it is there and has not been deleted.
    fn project(conn: &Connection, id: &str) -> Result<Project> {
        conn.query_row(&format!("SELECT {PROJECT} FROM projects WHERE id = ?1 AND deleted_at IS NULL"), [id], project_row).optional()?.ok_or_else(|| anyhow!("no project {id}"))
    }

    /// The conversation, if it and its project are there and neither has been deleted.
    fn conversation(conn: &Connection, id: &str) -> Result<ChatInfo> {
        conn.query_row(&format!("SELECT {CHAT} FROM conversations c JOIN projects p ON p.id = c.project_id WHERE c.id = ?1 AND c.deleted_at IS NULL AND p.deleted_at IS NULL"), [id], chat_row)
            .optional()?
            .ok_or_else(|| anyhow!("no conversation {id}"))
    }

    fn add_conversation(conn: &Connection, project: &str, title: &str, turns: &Value) -> Result<ChatInfo> {
        let (id, now) = (uuid::Uuid::now_v7().to_string(), now_ms());
        let title = clean_title(title);
        conn.execute("INSERT INTO conversations (id, project_id, title, turns, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?5)", params![id, project, title, turns.to_string(), now])?;
        Ok(ChatInfo { id, project: project.to_string(), title, created_at: now, updated_at: now })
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
        let mut q = conn.prepare(&format!("SELECT {PROJECT} FROM projects WHERE deleted_at IS NULL ORDER BY updated_at DESC, name"))?;
        let rows = q.query_map([], project_row)?;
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
        let (icon, color) = (mark(&new.icon), mark(&new.color));
        tx.execute("INSERT INTO projects (id, name, source, created_at, updated_at, icon, color) VALUES (?1, ?2, ?3, ?4, ?4, ?5, ?6)", params![id, name, new.source, now, icon, color])?;
        if let Some(board) = &new.board {
            tx.execute("INSERT INTO boards (project_id, revision, data, updated_at) VALUES (?1, 1, ?2, ?3)", params![id, board.to_string(), now])?;
        }
        let turns = new.chat.clone().filter(Value::is_array).unwrap_or_else(|| Value::Array(Vec::new()));
        Db::add_conversation(&tx, &id, &first_asked(&turns), &turns)?;
        tx.commit()?;
        Ok(Project { id, name, created_at: now, updated_at: now, icon, color })
    }

    fn update_project(&self, id: &str, change: &ProjectChange) -> Result<Project> {
        let conn = self.conn();
        Db::project(&conn, id)?;
        if let Some(name) = &change.name {
            let name = Db::free_name(&conn, name, Some(id))?;
            conn.execute("UPDATE projects SET name = ?2 WHERE id = ?1", params![id, name])?;
        }
        if change.icon.is_some() {
            conn.execute("UPDATE projects SET icon = ?2 WHERE id = ?1", params![id, mark(&change.icon)])?;
        }
        if change.color.is_some() {
            conn.execute("UPDATE projects SET color = ?2 WHERE id = ?1", params![id, mark(&change.color)])?;
        }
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

    fn chats(&self, project: Option<&str>) -> Result<Vec<ChatInfo>> {
        let conn = self.conn();
        if let Some(id) = project {
            Db::project(&conn, id)?;
        }
        let mut q = conn.prepare(&format!(
            "SELECT {CHAT} FROM conversations c JOIN projects p ON p.id = c.project_id
             WHERE c.deleted_at IS NULL AND p.deleted_at IS NULL AND (?1 IS NULL OR c.project_id = ?1)
             ORDER BY c.updated_at DESC, c.created_at DESC"
        ))?;
        let rows = q.query_map(params![project], chat_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn create_chat(&self, project: &str, title: &str) -> Result<ChatInfo> {
        let conn = self.conn();
        Db::project(&conn, project)?;
        let made = Db::add_conversation(&conn, project, title, &Value::Array(Vec::new()))?;
        Db::touch(&conn, project)?;
        Ok(made)
    }

    fn rename_chat(&self, chat: &str, title: &str) -> Result<ChatInfo> {
        let conn = self.conn();
        Db::conversation(&conn, chat)?;
        conn.execute("UPDATE conversations SET title = ?2 WHERE id = ?1", params![chat, clean_title(title)])?;
        Db::conversation(&conn, chat)
    }

    fn delete_chat(&self, chat: &str) -> Result<()> {
        let conn = self.conn();
        Db::conversation(&conn, chat)?;
        conn.execute("UPDATE conversations SET deleted_at = ?2 WHERE id = ?1", params![chat, now_ms()])?;
        Ok(())
    }

    fn chat(&self, chat: &str) -> Result<Value> {
        let conn = self.conn();
        Db::conversation(&conn, chat)?;
        let turns: String = conn.query_row("SELECT turns FROM conversations WHERE id = ?1", [chat], |r| r.get(0))?;
        Ok(serde_json::from_str(&turns)?)
    }

    fn put_chat(&self, chat: &str, turns: &Value) -> Result<()> {
        if !turns.is_array() {
            bail!("a conversation is an array of turns");
        }
        let conn = self.conn();
        let info = Db::conversation(&conn, chat)?;
        conn.execute("UPDATE conversations SET turns = ?2, updated_at = ?3 WHERE id = ?1", params![chat, turns.to_string(), now_ms()])?;
        Db::touch(&conn, &info.project)
    }

    fn append_trace(&self, id: &str, events: &[TraceEvent]) -> Result<()> {
        let mut conn = self.conn();
        Db::project(&conn, id)?;
        let tx = conn.transaction()?;
        for e in events {
            tx.execute("INSERT INTO trace (project_id, turn, at, kind, data, chat_id) VALUES (?1, ?2, ?3, ?4, ?5, ?6)", params![id, e.turn, e.at, e.kind, e.data.to_string(), e.chat])?;
        }
        Ok(tx.commit()?)
    }

    fn trace(&self, id: &str, after: i64, limit: u32) -> Result<Vec<TraceEvent>> {
        let conn = self.conn();
        Db::project(&conn, id)?;
        let mut q = conn.prepare("SELECT seq, turn, at, kind, data, chat_id FROM trace WHERE project_id = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3")?;
        let rows = q.query_map(params![id, after, limit.clamp(1, 5000)], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get::<_, String>(4)?, r.get(5)?)))?;
        rows.map(|row| {
            let (seq, turn, at, kind, data, chat) = row?;
            Ok(TraceEvent { seq, chat, turn, at, kind, data: serde_json::from_str(&data)? })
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
        let tree: String =
            conn.query_row("SELECT tree FROM revisions WHERE project_id = ?1 AND number = ?2", params![id, number], |r| r.get(0)).optional()?.ok_or_else(|| anyhow!("there is no version {number}"))?;
        let tree: serde_json::Map<String, Value> = serde_json::from_str(&tree).context("a version's file list is damaged")?;
        let mut out = std::collections::BTreeMap::new();
        for (path, h) in tree {
            let h = h.as_str().unwrap_or_default();
            let text: String =
                conn.query_row("SELECT content FROM blobs WHERE hash = ?1", [h], |r| r.get(0)).optional()?.ok_or_else(|| anyhow!("version {number} is missing the contents of {path}"))?;
            out.insert(path, text);
        }
        Ok(out)
    }
}
