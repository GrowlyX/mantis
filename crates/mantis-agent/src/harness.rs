//! The agent run through Claude Code instead of the API, the way T3 Code does it.
//!
//! Each turn starts `claude -p` in its streaming JSON mode, resumed on the conversation's
//! own session. The board tools are not reimplemented for it: the app serves them over MCP
//! on a loopback port for as long as the turn runs, and every call lands on the same
//! [`Session`] and the same [`run_tool`] as the API path, so the board moves as it does
//! there. Signing in, billing and the model come from the person's Claude Code.
//!
//! Claude Code shows an MCP tool's PDF only as a file it saved, so a PDF the tools would
//! hand the model is written into the agent's folder instead, and the model opens it with
//! Claude Code's own Read, which shows each page as printed.

use crate::{AgentEvent, Emit, ModelChoice, Research, SYSTEM, Session, Steering, run_tool, tools, web};
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

/// The prefix Claude Code gives the tools of the server named `mantis`.
const PREFIX: &str = "mcp__mantis__";

/// What the model is told on top of Mantis's own instructions when it runs here.
const HARNESS_NOTE: &str = "\n\nYou are running inside Claude Code. The Mantis tools named above are yours under the prefix `mcp__mantis__` (for example `mcp__mantis__add_part`); call them by that name. When a tool says it saved pages to a file, open the file with Read to see them as printed. Read only opens files in the folder you start in.";

/// The `claude` program to run: `MANTIS_CLAUDE` or `claude_path` in Mantis's config, else
/// the first one found on the search path or where its installers put it. An app started
/// from the Finder has a short search path, so the usual places are tried by name.
pub fn find_claude() -> Option<PathBuf> {
    if let Some(path) = crate::config_value("MANTIS_CLAUDE", "claude_path") {
        let path = PathBuf::from(path);
        return runnable(&path).then_some(path);
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut places: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    if let Some(home) = &home {
        places.extend([home.join(".local/bin"), home.join(".claude/local"), home.join(".npm-global/bin"), home.join(".bun/bin")]);
    }
    places.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    places.into_iter().map(|dir| dir.join("claude")).find(|p| runnable(p))
}

fn runnable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// Which way the agent reaches the model: `claude-code` (the default, when Claude Code is
/// installed) or `api`, from `MANTIS_AGENT` or `agent` in Mantis's config.
pub fn engine_setting() -> String {
    crate::config_value("MANTIS_AGENT", "agent").unwrap_or_else(|| "claude-code".into())
}

/// Claude Code, when it is installed and the agent is set to use it.
pub fn claude_code() -> Option<PathBuf> {
    if engine_setting() == "api" { None } else { find_claude() }
}

/// The folder Claude Code runs in for Mantis: where its sessions are filed and where pages
/// are left for it to read.
fn workdir() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("no home directory")?;
    let dir = PathBuf::from(home).join("Library/Application Support/Mantis/agent");
    std::fs::create_dir_all(dir.join("pages"))?;
    Ok(dir)
}

/// One conversation as Claude Code keeps it.
pub struct Harness {
    pub claude: PathBuf,
    /// Claude Code's session for this conversation. A conversation's id in the store is
    /// already a UUID and is used as it is, so the session is found again after a restart.
    session: String,
    /// Whether Claude Code has the session: unknown until a turn has tried.
    known: Option<bool>,
    /// What was said before, as saved text, for a session Claude Code turns out not to have.
    earlier: Vec<(bool, String)>,
    turns: usize,
    /// How many tokens the last step filled the context with.
    context: usize,
}

/// How a run of `claude` ended.
#[derive(Default)]
struct Run {
    /// Claude Code has no session by that id.
    missing: bool,
    /// Claude Code already has a session by that id.
    in_use: bool,
    stopped: bool,
    /// Claude Code started and took the message.
    began: bool,
    failure: Option<String>,
}

impl Harness {
    pub fn new(claude: PathBuf) -> Harness {
        Harness { claude, session: uuid::Uuid::now_v7().to_string(), known: Some(false), earlier: Vec::new(), turns: 0, context: 0 }
    }

    /// Carry on the conversation with this id, which Claude Code may already have.
    pub fn conversation(&mut self, id: &str) {
        if let Ok(id) = uuid::Uuid::parse_str(id) {
            self.session = id.to_string();
            self.known = None;
        }
    }

    pub fn transcript(&mut self, turns: Vec<(bool, String)>) {
        self.turns = turns.iter().filter(|(user, _)| *user).count();
        self.earlier = turns;
    }

    pub fn turns(&self) -> usize {
        self.turns
    }

    pub fn context_tokens(&self) -> usize {
        self.context
    }

    #[allow(clippy::too_many_arguments)]
    pub fn run_turn(&mut self, user_text: &str, model: &ModelChoice, effort: &str, session: &Arc<Mutex<Session>>, emit: &Emit, cancel: &Arc<AtomicBool>, steering: &Steering) -> Result<()> {
        cancel.store(false, Ordering::SeqCst);
        // Tried as Claude Code is believed to have it, then the other way if it says otherwise.
        let mut resume = self.known.unwrap_or(!self.earlier.is_empty());
        for _ in 0..2 {
            let prompt = if resume { user_text.to_string() } else { with_earlier(&self.earlier, user_text) };
            let run = self.run(&prompt, resume, model, effort, session, emit, cancel, Some(steering))?;
            if run.missing && resume {
                resume = false;
                continue;
            }
            if run.in_use && !resume {
                resume = true;
                continue;
            }
            if run.began {
                self.known = Some(true);
                self.earlier.clear();
                self.turns += 1;
            }
            return finish(run, emit);
        }
        bail!("Claude Code could neither start nor resume this conversation")
    }

    /// Have Claude Code summarize the conversation in place, as its /compact does.
    pub fn compact(&mut self, model: &ModelChoice, effort: &str, session: &Arc<Mutex<Session>>, emit: &Emit, cancel: &Arc<AtomicBool>) -> Result<()> {
        if self.known == Some(false) && self.earlier.is_empty() {
            bail!("There is nothing to summarize yet");
        }
        cancel.store(false, Ordering::SeqCst);
        emit(AgentEvent::Compacting);
        let run = self.run("/compact", true, model, effort, session, emit, cancel, None)?;
        if run.missing {
            bail!("Claude Code has none of this conversation to summarize yet; it starts from what was said on the next turn");
        }
        self.context = 0;
        finish(run, emit)
    }

    /// One run of `claude` on this conversation, with the board tools served for it.
    #[allow(clippy::too_many_arguments)]
    fn run(&mut self, prompt: &str, resume: bool, model: &ModelChoice, effort: &str, session: &Arc<Mutex<Session>>, emit: &Emit, cancel: &Arc<AtomicBool>, steering: Option<&Steering>) -> Result<Run> {
        let dir = workdir()?;
        let exa = web::exa_key().is_some();
        let research = Research { key: None, model: model.label().to_string() };
        let server = McpServer::start(session.clone(), emit.clone(), research, dir.clone(), exa)?;
        let system = {
            let place = session.lock().map_err(|_| anyhow!("the design session is unavailable"))?.place.clone();
            format!("{SYSTEM}{}{HARNESS_NOTE}", tools::memory_block(place.as_ref()))
        };
        let mcp = json!({"mcpServers": {"mantis": {"type": "http", "url": server.url, "headers": {"Authorization": format!("Bearer {}", server.token)}}}});
        // Without an Exa key, searching is Claude Code's own.
        let (builtin, allowed) = if exa { ("Read", "mcp__mantis") } else { ("Read,WebSearch", "mcp__mantis WebSearch") };
        let mut command = Command::new(&self.claude);
        command
            .current_dir(&dir)
            .args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose", "--include-partial-messages"])
            .args(["--model", model.label(), "--effort", effort])
            // Only what Mantis gives it: none of the person's own settings, hooks, MCP servers or plugins.
            .args(["--setting-sources", "", "--strict-mcp-config", "--mcp-config", &mcp.to_string()])
            .args(["--tools", builtin, "--allowedTools", allowed, "--permission-prompts", "none"])
            .args(["--system-prompt", &system])
            .args([if resume { "--resume" } else { "--session-id" }, &self.session])
            // Room for a board and for long CAD runs.
            .env("MAX_MCP_OUTPUT_TOKENS", "200000")
            .env("MCP_TOOL_TIMEOUT", "3600000")
            .env_remove("CLAUDECODE")
            .env_remove("CLAUDE_CODE_ENTRYPOINT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(home) = std::env::var_os("MANTIS_CLAUDE_HOME") {
            command.env("HOME", home);
        }
        let mut child = command.spawn().with_context(|| format!("could not start Claude Code at {}", self.claude.display()))?;
        let mut stdin = child.stdin.take();
        let lines = lines_of(child.stdout.take().context("no output from Claude Code")?);
        let errors = Arc::new(Mutex::new(String::new()));
        if let Some(mut err) = child.stderr.take() {
            let errors = errors.clone();
            std::thread::spawn(move || {
                let mut text = String::new();
                let _ = err.read_to_string(&mut text);
                *errors.lock().unwrap_or_else(|p| p.into_inner()) = text;
            });
        }
        if let Some(input) = stdin.as_mut() {
            say(input, prompt)?;
        }

        let mut stream = Stream::default();
        let mut run = Run::default();
        loop {
            if cancel.load(Ordering::SeqCst) {
                let _ = child.kill();
                run.stopped = true;
                break;
            }
            // What was said meanwhile goes in at once; Claude Code gives it to the model at its next step.
            if let (Some(input), Some(steering)) = (stdin.as_mut(), steering) {
                for text in steering.take() {
                    if say(input, &text).is_ok() {
                        emit(AgentEvent::Steered(text));
                    }
                }
            }
            match lines.recv_timeout(Duration::from_millis(100)) {
                Ok(line) => {
                    let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
                    if stream.take(&message, emit, &mut run, &mut self.context) {
                        // Everything said has been answered: let it finish and exit.
                        stdin = None;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        drop(stdin);
        let status = child.wait().ok();
        drop(server);
        if run.stopped {
            return Ok(run);
        }
        std::thread::sleep(Duration::from_millis(20));
        let said = format!("{}\n{}", errors.lock().unwrap_or_else(|p| p.into_inner()), stream.errors.join("\n"));
        run.missing = said.contains("No conversation found");
        run.in_use = said.contains("already in use");
        if !run.began && !run.missing && !run.in_use && run.failure.is_none() {
            let said = said.trim();
            run.failure = Some(if said.is_empty() { format!("Claude Code stopped without answering ({})", status.map_or("no status".into(), |s| s.to_string())) } else { said.to_string() });
        }
        Ok(run)
    }
}

fn finish(run: Run, emit: &Emit) -> Result<()> {
    if run.stopped {
        bail!("Stopped. Say continue to pick up where it left off.");
    }
    if let Some(failure) = run.failure {
        bail!(friendly(&failure));
    }
    emit(AgentEvent::Done);
    Ok(())
}

/// A message for Claude Code that also carries what was said before, for a conversation it
/// does not have: saved text, without the work behind it.
fn with_earlier(earlier: &[(bool, String)], text: &str) -> String {
    if earlier.is_empty() {
        return text.to_string();
    }
    let mut out = String::from("[This conversation began before you joined it. What was said so far, without the tool calls behind it; the board itself is there to read:]\n\n");
    for (user, said) in earlier {
        out.push_str(if *user { "User: " } else { "Engineer: " });
        out.push_str(said.trim());
        out.push_str("\n\n");
    }
    out.push_str("[The new message:]\n\n");
    out.push_str(text);
    out
}

fn say(input: &mut ChildStdin, text: &str) -> Result<()> {
    let line = json!({"type": "user", "message": {"role": "user", "content": text}});
    writeln!(input, "{line}")?;
    input.flush()?;
    Ok(())
}

fn lines_of(out: impl Read + Send + 'static) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(out).lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    rx
}

/// Claude Code's own tools, under the names the transcript knows.
fn shown_name(name: &str) -> String {
    match name {
        "WebSearch" => "web_search".into(),
        "Read" => "read_pages".into(),
        _ => name.strip_prefix(PREFIX).unwrap_or(name).to_string(),
    }
}

/// Reading Claude Code's stream into the agent's events.
#[derive(Default)]
struct Stream {
    /// Calls to Claude Code's own tools, by id, which the app does not run and so hears of here.
    builtin: std::collections::HashMap<String, String>,
    /// A summary is on its way, after Claude Code compacted the conversation.
    summary_next: bool,
    /// Messages sent and answers received; the run is over when they match.
    asked: usize,
    answered: usize,
    errors: Vec<String>,
}

impl Stream {
    /// Take one message from the stream. True when every message sent has been answered.
    fn take(&mut self, m: &Value, emit: &Emit, run: &mut Run, context: &mut usize) -> bool {
        // A sub-agent's work is its own; none is offered, but nothing of it would be ours.
        if m["parent_tool_use_id"].is_string() {
            return false;
        }
        match m["type"].as_str().unwrap_or_default() {
            "system" => match m["subtype"].as_str().unwrap_or_default() {
                "init" => {
                    run.began = true;
                    self.asked = self.asked.max(1);
                }
                "status" if m["status"] == "compacting" => emit(AgentEvent::Compacting),
                "compact_boundary" => {
                    self.summary_next = true;
                    *context = m["compact_metadata"]["post_tokens"].as_u64().unwrap_or(0) as usize;
                }
                _ => {}
            },
            "stream_event" => {
                let e = &m["event"];
                match e["type"].as_str().unwrap_or_default() {
                    "content_block_start" if e["content_block"]["type"] == "tool_use" => {
                        let block = &e["content_block"];
                        emit(AgentEvent::ToolStart { id: block["id"].as_str().unwrap_or_default().into(), name: shown_name(block["name"].as_str().unwrap_or_default()) });
                    }
                    "content_block_delta" => match e["delta"]["type"].as_str().unwrap_or_default() {
                        "text_delta" => emit(AgentEvent::Text(e["delta"]["text"].as_str().unwrap_or_default().into())),
                        "thinking_delta" => emit(AgentEvent::Thinking(e["delta"]["thinking"].as_str().unwrap_or_default().into())),
                        _ => {}
                    },
                    "message_delta" | "message_start" => {
                        let usage = if e["type"] == "message_start" { &e["message"]["usage"] } else { &e["usage"] };
                        let n = |k: &str| usage[k].as_u64().unwrap_or(0) as usize;
                        let filled = n("input_tokens") + n("cache_read_input_tokens") + n("cache_creation_input_tokens") + n("output_tokens");
                        if filled > 0 {
                            *context = filled;
                        }
                    }
                    _ => {}
                }
            }
            "assistant" => {
                for block in m["message"]["content"].as_array().into_iter().flatten() {
                    let name = block["name"].as_str().unwrap_or_default();
                    if block["type"] == "tool_use" && !name.starts_with(PREFIX) {
                        let id = block["id"].as_str().unwrap_or_default().to_string();
                        self.builtin.insert(id, shown_name(name));
                        emit(AgentEvent::ToolInput { name: shown_name(name), input: block["input"].clone() });
                    }
                }
            }
            "user" => {
                let content = &m["message"]["content"];
                if self.summary_next
                    && let Some(text) = content.as_str()
                {
                    self.summary_next = false;
                    let summary = text.split_once("Summary:").map_or(text, |(_, s)| s).trim().to_string();
                    emit(AgentEvent::Compacted { summary });
                    return false;
                }
                // The message sent was replayed or a command answered: neither is a tool's result.
                for block in content.as_array().into_iter().flatten() {
                    if block["type"] != "tool_result" {
                        continue;
                    }
                    let Some(name) = block["tool_use_id"].as_str().and_then(|id| self.builtin.remove(id)) else { continue };
                    let text = match &block["content"] {
                        Value::String(s) => s.clone(),
                        Value::Array(parts) => parts.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join("\n"),
                        _ => String::new(),
                    };
                    let ok = block["is_error"] != true;
                    let summary = if ok { String::new() } else { text.chars().take(120).collect() };
                    emit(AgentEvent::ToolDone { name, ok, summary, detail: text.chars().take(1600).collect() });
                }
            }
            "result" => {
                self.answered += 1;
                if m["is_error"] == true {
                    let said = m["result"].as_str().map(String::from).or_else(|| m["errors"].as_array().map(|e| e.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("; "))).unwrap_or_else(|| m["subtype"].as_str().unwrap_or("error").to_string());
                    self.errors.push(said.clone());
                    run.failure = Some(said);
                } else {
                    run.failure = None;
                }
                return self.answered >= self.asked;
            }
            _ => {}
        }
        false
    }
}

fn friendly(raw: &str) -> String {
    let lower = raw.to_lowercase();
    if lower.contains("/login") || lower.contains("not logged in") || lower.contains("invalid api key") || lower.contains("authentication") {
        "Claude Code is not signed in. Open Terminal, run `claude` and sign in with /login, then try again.".into()
    } else if lower.contains("limit") && (lower.contains("reset") || lower.contains("usage")) {
        format!("Claude Code says: {raw}")
    } else if lower.contains("overloaded") || lower.contains("529") {
        "The model is overloaded right now. Try again in a moment.".into()
    } else {
        format!("Claude Code failed: {raw}")
    }
}

// The board tools over MCP ------------------------------------------------------------

/// The board tools served to Claude Code over MCP's HTTP transport, on a loopback port and
/// behind a token, for one run. It stops serving when dropped; a tool already running is
/// left to finish on its own thread.
struct McpServer {
    url: String,
    token: String,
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
}

impl McpServer {
    fn start(session: Arc<Mutex<Session>>, emit: Emit, research: Research, dir: PathBuf, exa: bool) -> Result<McpServer> {
        let inner = Arc::new(tiny_http::Server::http("127.0.0.1:0").map_err(|e| anyhow!("could not serve the board tools: {e}"))?);
        let address = inner.server_addr().to_ip().context("the tool server has no address")?;
        let token = format!("{}{}", uuid::Uuid::now_v7().simple(), uuid::Uuid::new_v4().simple());
        // Searching goes through Exa when there is a key, else through Claude Code's own WebSearch.
        let tools = tools::definitions()
            .into_iter()
            .filter(|d| exa || d["name"] != "web_search")
            .map(|d| json!({"name": d["name"], "description": d["description"], "inputSchema": d["input_schema"]}))
            .collect();
        let served = Arc::new(Served { session, emit, research, dir, tools, saved: AtomicU64::new(0) });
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

/// A tool's result as MCP content: its text, its pictures as pictures, and any PDF saved
/// as a file for the model to open with Read.
fn content(served: &Served, result: &Value) -> Vec<Value> {
    let Some(blocks) = result.get("$content").and_then(Value::as_array) else {
        return vec![json!({"type": "text", "text": result.to_string()})];
    };
    blocks
        .iter()
        .filter_map(|b| match b["type"].as_str().unwrap_or_default() {
            "text" => Some(json!({"type": "text", "text": b["text"]})),
            "image" => Some(json!({"type": "image", "data": b["source"]["data"], "mimeType": b["source"]["media_type"]})),
            "document" => {
                let bytes = base64::engine::general_purpose::STANDARD.decode(b["source"]["data"].as_str().unwrap_or_default()).ok()?;
                let n = served.saved.fetch_add(1, Ordering::SeqCst);
                let path = served.dir.join("pages").join(format!("{}-{n}.pdf", uuid::Uuid::now_v7().simple()));
                let text = match std::fs::write(&path, bytes) {
                    Ok(()) => format!("The pages ({}) are saved as {}. Open that file with Read to see them as printed.", b["title"].as_str().unwrap_or("the document"), path.display()),
                    Err(e) => format!("The pages could not be saved for you to see: {e}"),
                };
                Some(json!({"type": "text", "text": text}))
            }
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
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

    #[test]
    fn the_board_tools_are_served_over_mcp_and_act_on_the_session() {
        let dir = std::env::temp_dir().join(format!("mantis-mcp-{}", uuid::Uuid::now_v7().simple()));
        std::fs::create_dir_all(dir.join("pages")).unwrap();
        let session = Arc::new(Mutex::new(Session::new(Board::new("t", 34.0, 50.0), None)));
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let server = McpServer::start(session.clone(), Arc::new(move |e| sink.lock().unwrap().push(e)), Research::default(), dir.clone(), false).unwrap();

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
        let served = Served { session: Arc::new(Mutex::new(Session::new(Board::new("t", 10.0, 10.0), None))), emit: Arc::new(|_| {}), research: Research::default(), dir: dir.clone(), tools: vec![], saved: AtomicU64::new(0) };
        let result = json!({"$content": [
            {"type": "text", "text": "two views"},
            {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "iVBORw0K"}},
            {"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": base64::engine::general_purpose::STANDARD.encode(b"%PDF-1.4 x")}, "title": "ds, pages 3"},
        ]});
        let out = content(&served, &result);
        assert_eq!(out[0], json!({"type": "text", "text": "two views"}));
        assert_eq!(out[1], json!({"type": "image", "data": "iVBORw0K", "mimeType": "image/png"}));
        let note = out[2]["text"].as_str().unwrap();
        let path = note.split(" are saved as ").nth(1).unwrap().split(". Open").next().unwrap();
        assert_eq!(std::fs::read(path).unwrap(), b"%PDF-1.4 x");
        assert_eq!(content(&served, &json!({"a": 1})), vec![json!({"type": "text", "text": "{\"a\":1}"})]);
    }

    #[test]
    fn claude_codes_stream_becomes_the_agents_events() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let emit: Emit = Arc::new(move |e| sink.lock().unwrap().push(e));
        let (mut stream, mut run, mut context) = (Stream::default(), Run::default(), 0);
        let lines = [
            json!({"type": "system", "subtype": "init", "session_id": "s"}),
            json!({"type": "stream_event", "event": {"type": "content_block_start", "index": 0, "content_block": {"type": "tool_use", "id": "t1", "name": "mcp__mantis__get_board", "input": {}}}}),
            json!({"type": "stream_event", "event": {"type": "content_block_start", "index": 1, "content_block": {"type": "tool_use", "id": "t2", "name": "WebSearch", "input": {}}}}),
            json!({"type": "assistant", "message": {"content": [{"type": "tool_use", "id": "t1", "name": "mcp__mantis__get_board", "input": {}}, {"type": "tool_use", "id": "t2", "name": "WebSearch", "input": {"query": "ESP32 strapping"}}]}}),
            json!({"type": "user", "message": {"content": [{"type": "tool_result", "tool_use_id": "t1", "content": "{}"}, {"type": "tool_result", "tool_use_id": "t2", "content": [{"type": "text", "text": "GPIO9 must be high"}]}]}}),
            json!({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "Hm."}}}),
            json!({"type": "stream_event", "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Done."}}}),
            json!({"type": "stream_event", "parent_tool_use_id": "x", "event": {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "not ours"}}}),
            json!({"type": "stream_event", "event": {"type": "message_delta", "usage": {"input_tokens": 5, "cache_read_input_tokens": 1000, "output_tokens": 20}}}),
        ];
        for line in &lines {
            assert!(!stream.take(line, &emit, &mut run, &mut context));
        }
        assert!(stream.take(&json!({"type": "result", "subtype": "success", "is_error": false}), &emit, &mut run, &mut context));
        assert!(run.began && run.failure.is_none());
        assert_eq!(context, 1025);
        let events = events.lock().unwrap().clone();
        assert_eq!(
            events,
            vec![
                AgentEvent::ToolStart { id: "t1".into(), name: "get_board".into() },
                AgentEvent::ToolStart { id: "t2".into(), name: "web_search".into() },
                // The board tool's own input and result come from the tool server, not from here.
                AgentEvent::ToolInput { name: "web_search".into(), input: json!({"query": "ESP32 strapping"}) },
                AgentEvent::ToolDone { name: "web_search".into(), ok: true, summary: String::new(), detail: "GPIO9 must be high".into() },
                AgentEvent::Thinking("Hm.".into()),
                AgentEvent::Text("Done.".into()),
            ]
        );

        // A compaction, and a refusal.
        let sink = Arc::new(Mutex::new(Vec::new()));
        let s2 = sink.clone();
        let emit: Emit = Arc::new(move |e| s2.lock().unwrap().push(e));
        let (mut stream, mut run) = (Stream::default(), Run::default());
        stream.take(&json!({"type": "system", "subtype": "status", "status": "compacting"}), &emit, &mut run, &mut context);
        stream.take(&json!({"type": "system", "subtype": "compact_boundary", "compact_metadata": {"post_tokens": 900}}), &emit, &mut run, &mut context);
        stream.take(&json!({"type": "user", "message": {"content": "This session is being continued.\n\nSummary:\n1. A blue case."}}), &emit, &mut run, &mut context);
        assert!(stream.take(&json!({"type": "result", "is_error": true, "result": "You've hit your weekly limit · resets Dec 3"}), &emit, &mut run, &mut context));
        assert_eq!(*sink.lock().unwrap(), vec![AgentEvent::Compacting, AgentEvent::Compacted { summary: "1. A blue case.".into() }]);
        assert_eq!(context, 900);
        assert!(friendly(run.failure.as_deref().unwrap()).contains("weekly limit"));
    }

    /// Runs the real Claude Code, signed in as on this machine: `cargo test -p mantis-agent live -- --ignored`.
    #[test]
    #[ignore]
    fn live_claude_code_builds_on_the_board_and_resumes() {
        let claude = find_claude().expect("Claude Code is installed");
        let session = Arc::new(Mutex::new(Session::new(Board::new("t", 34.0, 50.0), None)));
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let emit: Emit = Arc::new(move |e| sink.lock().unwrap().push(e));
        let model = ModelChoice::Anthropic { model: std::env::var("MANTIS_TEST_MODEL").unwrap_or("haiku".into()) };
        let (cancel, steering) = (Arc::new(AtomicBool::new(false)), Steering::default());
        let mut h = Harness::new(claude);
        let said = steering.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(6));
            said.say("Also tell me the board's width in mm at the end.");
        });
        h.run_turn("Add the ldo_3v3 block at x 17, y 15.5 with add_block, then say done. Do nothing else.", &model, "low", &session, &emit, &cancel, &steering).unwrap();
        assert_eq!(session.lock().unwrap().board.blocks.len(), 1);
        h.run_turn("Which block did you add? Answer in three words.", &model, "low", &session, &emit, &cancel, &steering).unwrap();
        let events = events.lock().unwrap();
        let text: String = events.iter().filter_map(|e| if let AgentEvent::Text(t) = e { Some(t.as_str()) } else { None }).collect();
        eprintln!("{events:#?}");
        assert!(events.iter().any(|e| matches!(e, AgentEvent::ToolDone { name, ok: true, .. } if name == "add_block")));
        assert!(text.to_lowercase().contains("ldo") || text.contains("3.3") || text.contains("3V3"), "{text}");
        assert_eq!(events.iter().filter(|e| matches!(e, AgentEvent::Done)).count(), 2);
    }

    #[test]
    fn a_conversation_claude_code_does_not_have_is_given_what_was_said() {
        assert_eq!(with_earlier(&[], "hi"), "hi");
        let text = with_earlier(&[(true, "make a supply".into()), (false, "Built it.".into())], "now route it");
        assert!(text.contains("User: make a supply\n\nEngineer: Built it.") && text.ends_with("now route it"));
        let mut h = Harness::new(PathBuf::from("/bin/false"));
        h.conversation("019ad0e2-7c3a-7d7e-9b1f-2a3b4c5d6e7f");
        assert_eq!(h.session, "019ad0e2-7c3a-7d7e-9b1f-2a3b4c5d6e7f");
        assert_eq!(h.known, None);
    }
}
