//! The board tools served over MCP, for the agents that run as programs of their own
//! (Claude Code, Codex, Muse Code). Every call lands on the same [`Session`] and the same
//! [`run_tool`] as the API path, so the board moves as it does there.

use crate::{Emit, Research, Session, run_tool, tools};
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// How a PDF the tools hand the model reaches it. None of these agents shows a PDF that
/// comes back from an MCP tool.
#[derive(Clone, Copy)]
pub enum Pdfs {
    /// Saved as a file for the agent's own way of opening one; the function says what the
    /// model is told, given the file and the document's title. Claude Code reads PDFs itself.
    File(fn(&Path, &str) -> String),
    /// Each page drawn as a picture, which every agent shows the model.
    Pictures,
}

/// The board tools served to Claude Code over MCP's HTTP transport, on a loopback port and
/// behind a token, for one run. It stops serving when dropped; a tool already running is
/// left to finish on its own thread.
pub struct McpServer {
    pub url: String,
    pub token: String,
    inner: Arc<tiny_http::Server>,
    workers: usize,
    stop: Arc<AtomicBool>,
}

impl Drop for McpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        for _ in 0..self.workers {
            self.inner.unblock();
        }
    }
}

/// What a tool call needs, shared by the server's threads.
struct Served {
    session: Arc<Mutex<Session>>,
    emit: Emit,
    research: Research,
    /// Where pages are saved for the model to open.
    dir: PathBuf,
    tools: Vec<Value>,
    saved: AtomicU64,
    pdfs: Pdfs,
}

impl McpServer {
    /// Serve the board tools on a loopback port. Without an Exa key `web_search` is left out,
    /// for the agent's own search to stand in. PDFs are saved under `dir/pages`.
    pub(crate) fn start(session: Arc<Mutex<Session>>, emit: Emit, research: Research, dir: PathBuf, exa: bool, pdfs: Pdfs) -> Result<McpServer> {
        let inner = Arc::new(tiny_http::Server::http("127.0.0.1:0").map_err(|e| anyhow!("could not serve the board tools: {e}"))?);
        let address = inner.server_addr().to_ip().context("the tool server has no address")?;
        let token = format!("{}{}", uuid::Uuid::now_v7().simple(), uuid::Uuid::new_v4().simple());
        // Searching goes through Exa when there is a key, else through Claude Code's own WebSearch.
        let tools = tools::definitions()
            .into_iter()
            .filter(|d| exa || d["name"] != "web_search")
            .map(|d| json!({"name": d["name"], "description": d["description"], "inputSchema": d["input_schema"]}))
            .collect();
        let served = Arc::new(Served { session, emit, research, dir, tools, saved: AtomicU64::new(0), pdfs });
        let stop = Arc::new(AtomicBool::new(false));
        let workers = 6;
        for n in 0..workers {
            let (inner, served, token, stop) = (inner.clone(), served.clone(), token.clone(), stop.clone());
            std::thread::Builder::new().name(format!("mantis-mcp-{n}")).spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    let Ok(mut request) = inner.recv() else { break };
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let (status, body) = answer(&served, &token, &mut request);
                    let mut response = tiny_http::Response::from_data(body.unwrap_or_default()).with_status_code(status);
                    if status == 200 {
                        response = response.with_header(tiny_http::Header::from_bytes("Content-Type", "application/json").expect("a plain header"));
                    }
                    let _ = request.respond(response);
                }
            })?;
        }
        Ok(McpServer { url: format!("http://{address}/mcp"), token, inner, workers, stop })
    }
}

/// One HTTP request to the tool server: its status and body.
fn answer(served: &Served, token: &str, request: &mut tiny_http::Request) -> (u16, Option<Vec<u8>>) {
    let bearer = format!("Bearer {token}");
    if !request.headers().iter().any(|h| h.field.equiv("Authorization") && h.value.as_str() == bearer) {
        return (401, None);
    }
    // Answers come back in the reply to each post; there is no stream to open.
    if *request.method() != tiny_http::Method::Post {
        return (405, None);
    }
    let mut body = String::new();
    if request.as_reader().read_to_string(&mut body).is_err() {
        return (400, None);
    }
    let Ok(message) = serde_json::from_str::<Value>(&body) else {
        return (200, Some(rpc_error(Value::Null, -32700, "not JSON").to_string().into_bytes()));
    };
    let replies: Vec<Value> = match &message {
        Value::Array(batch) => batch.iter().filter_map(|m| reply(served, m)).collect(),
        m => reply(served, m).into_iter().collect(),
    };
    match (&message, replies.len()) {
        (_, 0) => (202, None),
        (Value::Array(_), _) => (200, Some(Value::Array(replies).to_string().into_bytes())),
        _ => (200, Some(replies[0].to_string().into_bytes())),
    }
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// The answer to one JSON-RPC message, or none for a notification.
fn reply(served: &Served, m: &Value) -> Option<Value> {
    let id = m.get("id").cloned()?;
    let ok = |result: Value| json!({"jsonrpc": "2.0", "id": id, "result": result});
    Some(match m["method"].as_str().unwrap_or_default() {
        "initialize" => ok(json!({
            "protocolVersion": m["params"]["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "mantis", "version": env!("CARGO_PKG_VERSION")},
        })),
        "ping" => ok(json!({})),
        "tools/list" => ok(json!({"tools": served.tools})),
        "tools/call" => {
            let name = m["params"]["name"].as_str().unwrap_or_default();
            if !served.tools.iter().any(|t| t["name"] == name) {
                return Some(rpc_error(id, -32602, &format!("no tool named {name}")));
            }
            let input = match &m["params"]["arguments"] {
                Value::Null => json!({}),
                v => v.clone(),
            };
            ok(match run_tool(&served.session, &served.emit, &served.research, name, &input) {
                Ok(v) => json!({"content": content(served, &v)}),
                // The model reads this and can correct itself.
                Err(e) => json!({"content": [{"type": "text", "text": json!({"error": format!("{e:#}")}).to_string()}], "isError": true}),
            })
        }
        _ => rpc_error(id, -32601, "no such method"),
    })
}

/// A tool's result as MCP content: its text, its pictures as pictures, and any PDF as the
/// agent can see one (see [`Pdfs`]).
fn content(served: &Served, result: &Value) -> Vec<Value> {
    let Some(blocks) = result.get("$content").and_then(Value::as_array) else {
        return vec![json!({"type": "text", "text": result.to_string()})];
    };
    blocks
        .iter()
        .flat_map(|b| match b["type"].as_str().unwrap_or_default() {
            "text" => vec![json!({"type": "text", "text": b["text"]})],
            "image" => vec![json!({"type": "image", "data": b["source"]["data"], "mimeType": b["source"]["media_type"]})],
            "document" => {
                let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b["source"]["data"].as_str().unwrap_or_default()) else { return vec![] };
                let title = b["title"].as_str().unwrap_or("the document");
                let n = served.saved.fetch_add(1, Ordering::SeqCst);
                let path = served.dir.join("pages").join(format!("{}-{n}.pdf", uuid::Uuid::now_v7().simple()));
                match served.pdfs {
                    Pdfs::File(note) => vec![json!({"type": "text", "text": match std::fs::write(&path, &bytes) {
                        Ok(()) => note(&path, title),
                        Err(e) => format!("The pages could not be saved for you to see: {e}"),
                    }})],
                    Pdfs::Pictures => match page_pictures(&bytes, &path) {
                        Ok(pictures) => {
                            let mut out = vec![json!({"type": "text", "text": format!("{title}, drawn as pictures, one per page, in the order asked for.")})];
                            out.extend(pictures.into_iter().map(|png| json!({"type": "image", "data": base64::engine::general_purpose::STANDARD.encode(png), "mimeType": "image/png"})));
                            out
                        }
                        Err(e) => vec![json!({"type": "text", "text": format!("The pages could not be drawn for you to see ({e:#}); rely on their text above.")})],
                    },
                }
            }
            _ => vec![],
        })
        .collect()
}

/// Each page of a PDF as a PNG 1600 pixels across, drawn by Quick Look, which every Mac
/// has and which draws text sharply. `stem` is where the work files go.
fn page_pictures(bytes: &[u8], stem: &Path) -> Result<Vec<Vec<u8>>> {
    let count = mantis_fab::models::pdf_page_count(bytes)?;
    let dir = stem.with_extension("d");
    std::fs::create_dir_all(&dir)?;
    let mut pictures = Vec::new();
    for page in 1..=count {
        let one = dir.join(format!("p{page}.pdf"));
        std::fs::write(&one, mantis_fab::models::pdf_extract_pages(bytes, &[page])?)?;
        let status = std::process::Command::new("/usr/bin/qlmanage").args(["-t", "-s", "1600", "-o"]).arg(&dir).arg(&one).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().context("Quick Look could not be run")?;
        let png = dir.join(format!("p{page}.pdf.png"));
        if !status.success() || !png.exists() {
            bail!("Quick Look could not draw page {page}");
        }
        pictures.push(std::fs::read(&png)?);
    }
    let _ = std::fs::remove_dir_all(&dir);
    Ok(pictures)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AgentEvent;
    use mantis_core::Board;

    fn post(url: &str, token: &str, body: Value) -> (u16, Value) {
        match ureq::post(url).set("Authorization", &format!("Bearer {token}")).send_json(body) {
            Ok(r) => {
                let status = r.status();
                let text = r.into_string().unwrap_or_default();
                (status, serde_json::from_str(&text).unwrap_or(Value::Null))
            }
            Err(ureq::Error::Status(code, _)) => (code, Value::Null),
            Err(e) => panic!("{e}"),
        }
    }

    /// A PDF of two pages that each say ZEBRA-731, with a proper cross-reference table.
    fn two_page_pdf() -> Vec<u8> {
        let objects = [
            "<</Type/Catalog/Pages 2 0 R>>".to_string(),
            "<</Type/Pages/Kids[3 0 R 6 0 R]/Count 2>>".to_string(),
            "<</Type/Page/Parent 2 0 R/MediaBox[0 0 300 100]/Contents 4 0 R/Resources<</Font<</F1 5 0 R>>>>>>".to_string(),
            "<</Length 37>>stream\nBT /F1 24 Tf 20 40 Td (ZEBRA-731) Tj ET\nendstream".to_string(),
            "<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>".to_string(),
            "<</Type/Page/Parent 2 0 R/MediaBox[0 0 300 100]/Contents 4 0 R/Resources<</Font<</F1 5 0 R>>>>>>".to_string(),
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend(format!("{} 0 obj\n{body}\nendobj\n", i + 1).bytes());
        }
        let xref = out.len();
        out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).bytes());
        for o in offsets {
            out.extend(format!("{o:010} 00000 n \n").bytes());
        }
        out.extend(format!("trailer\n<</Size {}/Root 1 0 R>>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).bytes());
        out
    }

    #[test]
    fn the_board_tools_are_served_over_mcp_and_act_on_the_session() {
        let dir = std::env::temp_dir().join(format!("mantis-mcp-{}", uuid::Uuid::now_v7().simple()));
        std::fs::create_dir_all(dir.join("pages")).unwrap();
        let session = Arc::new(Mutex::new(Session::new(Board::new("t", 34.0, 50.0), None)));
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let server = McpServer::start(session.clone(), Arc::new(move |e| sink.lock().unwrap().push(e)), Research::default(), dir.clone(), false, Pdfs::File(|p, _| p.display().to_string())).unwrap();

        // Refused without the token.
        assert_eq!(post(&server.url, "wrong", json!({"jsonrpc": "2.0", "id": 1, "method": "ping"})).0, 401);
        let (status, init) = post(&server.url, &server.token, json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}}}));
        assert_eq!(status, 200);
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(post(&server.url, &server.token, json!({"jsonrpc": "2.0", "method": "notifications/initialized"})).0, 202);

        let (_, list) = post(&server.url, &server.token, json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}));
        let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert!(names.contains(&"add_block") && names.contains(&"cad"));
        // Without an Exa key, searching is left to Claude Code's own tool.
        assert!(!names.contains(&"web_search"));
        assert!(list["result"]["tools"][0]["inputSchema"]["type"] == "object");

        let (_, added) = post(&server.url, &server.token, json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "add_block", "arguments": {"kind": "ldo_3v3", "x_mm": 17.0, "y_mm": 15.5, "why": "rail"}}}));
        assert!(added["result"]["isError"].is_null(), "{added}");
        assert_eq!(session.lock().unwrap().board.blocks.len(), 1);
        let (_, bad) = post(&server.url, &server.token, json!({"jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": {"name": "add_block", "arguments": {"kind": "nope", "x_mm": 1.0, "y_mm": 1.0, "why": "bad"}}}));
        assert_eq!(bad["result"]["isError"], true);
        let events = events.lock().unwrap();
        assert!(events.iter().any(|e| matches!(e, AgentEvent::ToolDone { name, ok: true, .. } if name == "add_block")));
        assert!(events.iter().any(|e| matches!(e, AgentEvent::BoardChanged)));
        assert!(events.iter().any(|e| matches!(e, AgentEvent::ToolDone { ok: false, .. })));
    }

    #[test]
    fn pictures_stay_pictures_and_pdfs_become_files_to_read() {
        let dir = std::env::temp_dir().join(format!("mantis-mcp-{}", uuid::Uuid::now_v7().simple()));
        std::fs::create_dir_all(dir.join("pages")).unwrap();
        let served = Served { session: Arc::new(Mutex::new(Session::new(Board::new("t", 10.0, 10.0), None))), emit: Arc::new(|_| {}), research: Research::default(), dir: dir.clone(), tools: vec![], saved: AtomicU64::new(0), pdfs: Pdfs::File(|p, t| format!("{t} at {} .", p.display())) };
        let result = json!({"$content": [
            {"type": "text", "text": "two views"},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "iVBORw0K"}},
            {"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": base64::engine::general_purpose::STANDARD.encode(b"%PDF-1.4 x")}, "title": "ds, pages 3"},
        ]});
        let out = content(&served, &result);
        assert_eq!(out[0], json!({"type": "text", "text": "two views"}));
        assert_eq!(out[1], json!({"type": "image", "data": "iVBORw0K", "mimeType": "image/png"}));
        let note = out[2]["text"].as_str().unwrap();
        assert!(note.starts_with("ds, pages 3 at "));
        let path = note.trim_start_matches("ds, pages 3 at ").trim_end_matches(" .");
        assert_eq!(std::fs::read(path).unwrap(), b"%PDF-1.4 x");
        assert_eq!(content(&served, &json!({"a": 1})), vec![json!({"type": "text", "text": "{\"a\":1}"})]);

        // For an agent that cannot open a PDF, each page becomes a picture.
        let pdf = two_page_pdf();
        let served = Served { pdfs: Pdfs::Pictures, ..served };
        let doc = json!({"$content": [{"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": base64::engine::general_purpose::STANDARD.encode(&pdf)}, "title": "ds, pages 1-2"}]});
        let out = content(&served, &doc);
        assert_eq!(out.len(), 3, "{out:?}");
        assert_eq!(out[1]["mimeType"], "image/png");
        let png = base64::engine::general_purpose::STANDARD.decode(out[2]["data"].as_str().unwrap()).unwrap();
        assert_eq!(image::load_from_memory(&png).unwrap().width(), 1600);
    }

}
