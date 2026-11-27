//! The store behind HTTP.
//!
//! Plain JSON over a handful of routes under `/v1`. A file's contents travel as the
//! body itself, with its media type in `Content-Type`. Every request carries the
//! server's token as a bearer when the server was given one.

use crate::{Api, MAX_FILE_BYTES, NewProject, ProjectChange, TraceEvent};
use anyhow::{Context, Result, anyhow};
use serde_json::{Value, json};
use std::io::Read;
use std::sync::Arc;

/// A running server. It stops when this is dropped.
pub struct Server {
    /// Where it is listening, as a client is given it: `http://127.0.0.1:53412`.
    pub url: String,
    inner: Arc<tiny_http::Server>,
    workers: Vec<std::thread::JoinHandle<()>>,
}

impl Drop for Server {
    fn drop(&mut self) {
        for _ in &self.workers {
            self.inner.unblock();
        }
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

/// Serve `api` at `listen`, which is an address and port; port 0 takes any free one.
/// With a token, a request without it is refused.
pub fn serve(api: Arc<dyn Api>, listen: &str, token: Option<String>) -> Result<Server> {
    let inner = Arc::new(tiny_http::Server::http(listen).map_err(|e| anyhow!("could not listen on {listen}: {e}"))?);
    let address = inner.server_addr().to_ip().context("the server has no address")?;
    let workers = (0..4)
        .map(|n| {
            let (inner, api, token) = (inner.clone(), api.clone(), token.clone());
            std::thread::Builder::new()
                .name(format!("mantis-store-{n}"))
                .spawn(move || {
                    while let Ok(mut request) = inner.recv() {
                        let reply = answer(api.as_ref(), token.as_deref(), &mut request);
                        let header = |name: &str, value: &str| tiny_http::Header::from_bytes(name, value).expect("a plain header");
                        let response = tiny_http::Response::from_data(reply.body).with_status_code(reply.status).with_header(header("Content-Type", &reply.media_type));
                        let _ = request.respond(response);
                    }
                })
                .expect("a worker thread starts")
        })
        .collect();
    Ok(Server { url: format!("http://{address}"), inner, workers })
}

struct Reply {
    status: u16,
    media_type: String,
    body: Vec<u8>,
}

fn json_reply(status: u16, value: Value) -> Reply {
    Reply { status, media_type: "application/json".into(), body: value.to_string().into_bytes() }
}

/// What went wrong, as a status: something that is not there, a request that cannot be
/// met as asked, or the store itself failing.
fn failure(error: &anyhow::Error) -> Reply {
    let message = format!("{error:#}");
    let status = if error.chain().any(|e| e.is::<rusqlite::Error>()) {
        500
    } else if message.starts_with("no ") {
        404
    } else {
        400
    };
    json_reply(status, json!({"error": message}))
}

/// `%41` to `A`, and `+` left alone: these are paths, not form fields.
pub(crate) fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(bytes.len()), 0);
    while i < bytes.len() {
        let hex = (bytes[i] == b'%').then(|| text.get(i + 1..i + 3)).flatten().and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(byte) => {
                out.push(byte);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Everything but letters, digits and `-._~` as `%XX`.
pub(crate) fn encode(text: &str) -> String {
    text.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn answer(api: &dyn Api, token: Option<&str>, request: &mut tiny_http::Request) -> Reply {
    let header = |name: &str| request.headers().iter().find(|h| h.field.as_str().as_str().eq_ignore_ascii_case(name)).map(|h| h.value.as_str().to_string());
    if let Some(token) = token
        && header("Authorization").as_deref() != Some(&format!("Bearer {token}"))
    {
        return json_reply(401, json!({"error": "this server needs its token"}));
    }
    let media_type = header("Content-Type").unwrap_or_default();
    let method = request.method().as_str().to_ascii_uppercase();
    let url = request.url().to_string();
    let (path, query) = url.split_once('?').unwrap_or((&url, ""));
    let query: Vec<(String, String)> = query.split('&').filter_map(|pair| pair.split_once('=')).map(|(k, v)| (decode(k), decode(v))).collect();
    let asked = |name: &str| query.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str()).filter(|v| !v.is_empty());

    let mut body = Vec::new();
    if request.as_reader().take(MAX_FILE_BYTES as u64 + 1).read_to_end(&mut body).is_err() {
        return json_reply(400, json!({"error": "the request could not be read"}));
    }
    if body.len() > MAX_FILE_BYTES {
        return json_reply(413, json!({"error": "the request is too large"}));
    }
    let parsed = || -> Result<Value> { serde_json::from_slice(&body).context("the request is not JSON") };

    let segments: Vec<String> = path.split('/').filter(|s| !s.is_empty()).map(decode).collect();
    let segments: Vec<&str> = segments.iter().map(String::as_str).collect();
    let done = |result: Result<Value>| match result {
        Ok(value) => json_reply(200, value),
        Err(e) => failure(&e),
    };
    match (method.as_str(), segments.as_slice()) {
        ("GET", ["v1", "health"]) => json_reply(200, json!({"ok": true, "service": "mantis-store", "version": env!("CARGO_PKG_VERSION")})),

        ("GET", ["v1", "projects"]) => done(api.projects().map(|p| json!({"projects": p}))),
        ("POST", ["v1", "projects"]) => done(parsed().and_then(|v| Ok(serde_json::from_value::<NewProject>(v)?)).and_then(|new| api.create_project(&new)).map(|p| json!(p))),
        ("PATCH", ["v1", "projects", id]) => done(parsed().and_then(|v| Ok(serde_json::from_value::<ProjectChange>(v)?)).and_then(|change| api.update_project(id, &change)).map(|p| json!(p))),
        ("DELETE", ["v1", "projects", id]) => done(api.delete_project(id).map(|()| json!({"deleted": true}))),

        ("GET", ["v1", "projects", id, "board"]) => done(api.board(id).map(|d| json!(d))),
        ("PUT", ["v1", "projects", id, "board"]) => done(parsed().and_then(|v| api.put_board(id, &v)).map(|revision| json!({"revision": revision}))),

        ("GET", ["v1", "chats"]) => done(api.chats(asked("project")).map(|c| json!({"chats": c}))),
        ("POST", ["v1", "projects", id, "chats"]) => done(parsed().and_then(|v| api.create_chat(id, v["title"].as_str().unwrap_or_default())).map(|c| json!(c))),
        ("PATCH", ["v1", "chats", id]) => done(parsed().and_then(|v| api.rename_chat(id, v["title"].as_str().context("a title is needed")?)).map(|c| json!(c))),
        ("DELETE", ["v1", "chats", id]) => done(api.delete_chat(id).map(|()| json!({"deleted": true}))),
        ("GET", ["v1", "chats", id, "turns"]) => done(api.chat(id).map(|turns| json!({"turns": turns}))),
        ("PUT", ["v1", "chats", id, "turns"]) => done(parsed().and_then(|v| api.put_chat(id, &v["turns"])).map(|()| json!({"saved": true}))),

        ("GET", ["v1", "projects", id, "trace"]) => {
            let number = |name: &str, otherwise: i64| asked(name).and_then(|v| v.parse().ok()).unwrap_or(otherwise);
            done(api.trace(id, number("after", 0), number("limit", 500) as u32).map(|events| json!({"events": events})))
        }
        ("POST", ["v1", "projects", id, "trace"]) => {
            done(parsed().and_then(|v| Ok(serde_json::from_value::<Vec<TraceEvent>>(v["events"].clone())?)).and_then(|events| api.append_trace(id, &events)).map(|()| json!({"saved": true})))
        }

        ("GET", ["v1", "memory"]) => done(api.memories(asked("project")).map(|m| json!({"memories": m}))),
        ("PUT", ["v1", "memory"]) => {
            done(parsed().and_then(|v| api.remember(v["project"].as_str(), v["name"].as_str().context("a name is needed")?, v["content"].as_str().unwrap_or_default())).map(|m| json!(m)))
        }
        ("DELETE", ["v1", "memory"]) => done(asked("name").context("a name is needed").and_then(|name| api.forget(asked("project"), name)).map(|was| json!({"deleted": was}))),

        ("GET", ["v1", "projects", id, "files"]) => done(api.files(id).map(|files| json!({"files": files}))),
        (verb @ ("GET" | "PUT" | "DELETE"), ["v1", "projects", id, "files", rest @ ..]) if !rest.is_empty() => {
            let file = rest.join("/");
            match verb {
                "GET" => match api.read_file(id, &file) {
                    Ok(bytes) => {
                        let media_type = api.files(id).ok().and_then(|all| all.into_iter().find(|f| f.path == file)).map_or("application/octet-stream".to_string(), |f| f.media_type);
                        Reply { status: 200, media_type, body: bytes }
                    }
                    Err(e) => failure(&e),
                },
                "PUT" => done(api.write_file(id, &file, &body, &media_type).map(|info| json!(info))),
                _ => done(api.delete_file(id, &file).map(|was| json!({"deleted": was}))),
            }
        }
        ("GET", ["v1", "projects", id, "revisions"]) => done(api.revisions(id).map(|r| json!({"revisions": r}))),
        ("POST", ["v1", "projects", id, "revisions"]) => done(
            parsed()
                .and_then(|v| Ok((v["message"].as_str().unwrap_or_default().to_string(), serde_json::from_value::<std::collections::BTreeMap<String, String>>(v["files"].clone())?)))
                .and_then(|(message, files)| api.commit(id, &message, &files))
                .map(|r| json!(r)),
        ),
        ("GET", ["v1", "projects", id, "revisions", n]) => done(n.parse::<u64>().context("a version is a number").and_then(|n| api.revision_files(id, n)).map(|files| json!({"files": files}))),
        _ => json_reply(404, json!({"error": format!("no route {method} {path}")})),
    }
}
