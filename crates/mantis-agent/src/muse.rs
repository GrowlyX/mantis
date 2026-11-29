//! The agent run through Meta's Muse Code, the way T3 Code does it: `muse serve`, which
//! speaks MSP (JSON-RPC, a message a line) over stdio, signed in as the person is in Muse.
//!
//! Each turn starts a host with Mantis's instructions in place of Muse's, only the board
//! tools in its toolset and no reminder agents, then starts or resumes the conversation's
//! session (Muse lets the client choose its id) with the board tools attached over MCP.
//! Muse shows the model pictures from a tool but not PDFs, so datasheet pages reach it
//! drawn as pictures.

use crate::mcp::{McpServer, Pdfs};
use crate::models::ModelInfo;
use crate::rpc::{Incoming, Rpc};
use crate::{AgentEvent, Emit, ModelChoice, Research, SYSTEM, Session, Steering, tools, web};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

const PREFIX: &str = "mcp__mantis__";

const NOTE: &str = "\n\nYou are running inside Muse Code. The Mantis tools named above are yours from the `mantis` MCP server, named `mcp__mantis__<tool>`; you have no shell and no file access beyond them. Datasheet and document pages you ask to see come back as pictures, one per page.";

pub struct Muse {
    program: PathBuf,
    /// The session's id, which the client chooses.
    session: String,
    /// Whether Muse has the session: unknown until a turn has tried.
    known: Option<bool>,
    earlier: Vec<(bool, String)>,
    turns: usize,
    context: usize,
    /// The instructions, fixed for the conversation as on the other paths.
    system: Option<String>,
}

impl Muse {
    pub fn new(program: PathBuf) -> Muse {
        Muse { program, session: uuid::Uuid::now_v7().to_string(), known: Some(false), earlier: Vec::new(), turns: 0, context: 0, system: None }
    }
}

fn command_id() -> String {
    uuid::Uuid::now_v7().to_string()
}

/// The person is signed in to Muse, or why not. Muse's protocol has no way to ask, so its
/// command line is asked.
fn signed_in(program: &Path) -> Result<()> {
    let mut command = Command::new(program);
    command.args(["usage", "--json"]).env("MUSE_NO_AUTO_UPDATE", "1").env_remove("META_API_KEY");
    crate::harness::agent_home(&mut command);
    let out = command.output().context("could not run Muse")?;
    if !out.status.success() {
        let said = String::from_utf8_lossy(&out.stderr);
        if said.contains("not logged in") {
            bail!("Muse is not signed in. Open Terminal, run `muse login`, then try again.");
        }
        bail!("Muse could not be asked about its sign-in: {}", said.trim());
    }
    Ok(())
}

/// A host, initialized. `settings` are its `-c` settings.
fn start(program: &Path, settings: &[(String, Value)]) -> Result<Rpc> {
    let mut command = Command::new(program);
    // Muse loads the rules of a trusted workspace; this one is Mantis's own folder.
    command.args(["serve", "--trust-workspace", "--disable-shell", "--disable-write", "--disable-request-user-input"]);
    for (key, value) in settings {
        command.arg("-c").arg(format!("{key}={value}"));
    }
    command
        .current_dir(crate::harness::workdir()?)
        // The launcher otherwise updates Muse in the background, or blocks to download it.
        .env("MUSE_NO_AUTO_UPDATE", "1")
        // An API key in the environment would quietly take the place of the person's sign-in.
        .env_remove("META_API_KEY");
    crate::harness::agent_home(&mut command);
    let mut rpc = Rpc::spawn(command).context("could not start Muse")?;
    rpc.timeout = Duration::from_secs(60);
    let hello = rpc.request("initialize", json!({"clientInfo": {"name": "mantis", "title": "Mantis", "version": env!("CARGO_PKG_VERSION")}, "capabilities": {"requestedCapabilities": ["sessionMcp"], "userInputDialogs": false}}));
    let hello = hello.map_err(|e| anyhow!("Muse would not start: {e:#}{}", rpc.said()))?;
    if !hello["grantedCapabilities"].as_array().is_some_and(|c| c.iter().any(|c| c == "sessionMcp")) {
        bail!("this Muse cannot attach the board tools to a session; update Muse");
    }
    rpc.notify("initialized", Value::Null)?;
    Ok(rpc)
}

/// "muse-spark-1.3" as "Muse Spark 1.3".
fn pretty(id: &str) -> String {
    id.split('-').map(|w| if w.chars().next().is_some_and(|c| c.is_ascii_digit()) { w.to_string() } else { w[..1].to_uppercase() + &w[1..] }).collect::<Vec<_>>().join(" ")
}

/// The models Muse offers.
pub fn models(program: &Path) -> Result<Vec<ModelInfo>> {
    signed_in(program).map_err(|_| anyhow!("Not signed in"))?;
    let mut rpc = start(program, &[])?;
    // A Muse that has not fetched its catalog yet answers from an empty built-in one while
    // it does; it is asked again for a few seconds.
    let mut listed = rpc.request("model/list", json!({}))?;
    for _ in 0..6 {
        if listed["models"].as_array().is_some_and(|m| !m.is_empty()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(800));
        listed = rpc.request("model/list", json!({}))?;
    }
    rpc.close(Duration::from_secs(2));
    if listed["models"].as_array().is_none_or(|m| m.is_empty()) {
        // Its command line fetches the catalog itself, and names the models.
        let mut command = Command::new(program);
        command.args(["exec", "--list-models"]).env("MUSE_NO_AUTO_UPDATE", "1").env_remove("META_API_KEY");
        crate::harness::agent_home(&mut command);
        let out = command.output().context("could not run Muse")?;
        let ids: Vec<Value> = String::from_utf8_lossy(&out.stdout).lines().map(str::trim).filter(|l| l.starts_with("muse-")).map(|id| json!({"modelId": id, "displayLabel": id})).collect();
        if let Some(first) = ids.first().cloned() {
            let mut ids = ids;
            ids[0] = json!({"modelId": first["modelId"], "displayLabel": first["displayLabel"], "isDefault": true});
            listed = json!({"models": ids});
        }
    }
    Ok(listed["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let id = m["modelId"].as_str()?.to_string();
            let label = m["displayLabel"].as_str().unwrap_or(&id);
            let efforts: Vec<String> = match m["variants"].as_array() {
                Some(v) => v.iter().filter_map(|e| e.as_str().map(String::from)).collect(),
                None => ["low", "medium", "high", "xhigh", "max"].map(String::from).to_vec(),
            };
            Some(ModelInfo { name: if label == id { pretty(&id) } else { label.to_string() }, id, efforts, default_effort: m["defaultReasoningEffort"].as_str().map(String::from).or(Some("high".into())), default: m["isDefault"] == true })
        })
        .collect())
}

#[derive(Default)]
struct Run {
    stopped: bool,
    failure: Option<String>,
}

impl crate::External for Muse {
    fn run_turn(&mut self, user_text: &str, model: &ModelChoice, effort: &str, session: &Arc<Mutex<Session>>, emit: &Emit, cancel: &Arc<AtomicBool>, steering: &Steering) -> Result<()> {
        cancel.store(false, Ordering::SeqCst);
        signed_in(&self.program)?;
        let (mut rpc, server) = self.host(model, session, emit)?;
        let fresh = self.open_session(&rpc, &server, model)?;
        let text = if fresh { crate::harness::with_earlier(&self.earlier, user_text) } else { user_text.to_string() };
        let ack = rpc.request("turn/start", json!({"commandId": command_id(), "sessionId": self.session, "input": [{"type": "text", "text": text}], "reasoningEffort": effort, "displayText": user_text}))?;
        let turn = ack["turnId"].as_str().context("Muse did not say which turn took the message")?.to_string();
        self.known = Some(true);
        self.earlier.clear();
        self.turns += 1;
        let run = follow(&rpc, &self.session, Some(&turn), emit, cancel, Some(steering), &mut self.context);
        rpc.close(Duration::from_secs(5));
        drop(server);
        finish(run, emit)
    }

    fn compact(&mut self, model: &ModelChoice, _effort: &str, session: &Arc<Mutex<Session>>, emit: &Emit, cancel: &Arc<AtomicBool>) -> Result<()> {
        if self.known == Some(false) {
            bail!("There is nothing to summarize yet: Muse has not taken part in this conversation");
        }
        cancel.store(false, Ordering::SeqCst);
        signed_in(&self.program)?;
        let (mut rpc, server) = self.host(model, session, emit)?;
        if self.open_session(&rpc, &server, model)? {
            bail!("Muse no longer has this conversation; it starts from what was said on the next turn");
        }
        emit(AgentEvent::Compacting);
        let ack = rpc.request("session/compact", json!({"commandId": command_id(), "sessionId": self.session}))?;
        let run = if ack["status"] == "noop" {
            emit(AgentEvent::Compacted { summary: "There was nothing to summarize yet.".into() });
            Run::default()
        } else {
            follow(&rpc, &self.session, None, emit, cancel, None, &mut self.context)
        };
        rpc.close(Duration::from_secs(5));
        drop(server);
        finish(run, emit)
    }

    fn context_tokens(&self) -> usize {
        self.context
    }

    fn turns(&self) -> usize {
        self.turns
    }

    fn transcript(&mut self, turns: Vec<(bool, String)>) {
        self.turns = turns.iter().filter(|(user, _)| *user).count();
        self.earlier = turns;
    }

    fn resume(&mut self, session: Option<String>) {
        match session.filter(|s| uuid::Uuid::parse_str(s).is_ok()) {
            Some(id) => {
                self.session = id;
                self.known = None;
            }
            None => {
                self.session = uuid::Uuid::now_v7().to_string();
                self.known = Some(false);
            }
        }
    }

    fn session_id(&self) -> Option<String> {
        (self.known == Some(true)).then(|| self.session.clone())
    }
}

impl Muse {
    /// A host with Mantis's instructions and only the board tools, and the server for them.
    fn host(&mut self, model: &ModelChoice, session: &Arc<Mutex<Session>>, emit: &Emit) -> Result<(Rpc, McpServer)> {
        let exa = web::exa_key().is_some();
        let research = Research { key: None, model: model.label().to_string() };
        let server = McpServer::start(session.clone(), emit.clone(), research, crate::harness::workdir()?, exa, Pdfs::Pictures)?;
        let system = match &self.system {
            Some(s) => s.clone(),
            None => {
                let place = session.lock().map_err(|_| anyhow!("the design session is unavailable"))?.place.clone();
                let s = format!("{SYSTEM}{}{NOTE}", tools::memory_block(place.as_ref()));
                self.system = Some(s.clone());
                s
            }
        };
        // Every board tool by name, as Muse takes no pattern; without an Exa key, Muse's own search.
        let mut toolset: Vec<String> = tools::definitions().iter().filter_map(|d| d["name"].as_str()).filter(|n| exa || *n != "web_search").map(|n| format!("{PREFIX}{n}")).collect();
        if !exa {
            toolset.push("web_search".into());
        }
        let mut settings = vec![
            ("run.system_prompt".to_string(), json!(system)),
            ("run.toolset".to_string(), json!(toolset)),
            // Muse's reminder agents would run beside every turn, at a cost, and rewrite answers.
            ("run.reminder_roster.agents".to_string(), json!([])),
            ("tools.web_search.mode".to_string(), json!(if exa { "off" } else { "client" })),
            ("tools.web_fetch.enabled".to_string(), json!(false)),
        ];
        // For testing against a stand-in for Meta's model service.
        if let Ok(url) = std::env::var("MANTIS_MUSE_ENDPOINT") {
            settings.push(("endpoint_transport.base_url".to_string(), json!(url)));
        }
        Ok((start(&self.program, &settings)?, server))
    }

    /// Resume the session, or start it when Muse does not have it. True when it is new.
    fn open_session(&mut self, rpc: &Rpc, server: &McpServer, model: &ModelChoice) -> Result<bool> {
        let mcp = json!({"mantis": {"transport": "streamableHttp", "mode": "required", "url": server.url, "headers": {"Authorization": format!("Bearer {}", server.token)}}});
        if self.known != Some(false) {
            match rpc.request("session/resume", json!({"commandId": command_id(), "sessionId": self.session, "excludeItems": true, "modelId": model.label(), "config": {"mcpServers": mcp}})) {
                Ok(_) => {
                    let _ = rpc.request("session/setApprovalMode", json!({"commandId": command_id(), "sessionId": self.session, "mode": "allowAll"}));
                    return Ok(false);
                }
                Err(e) if e.to_string().to_lowercase().contains("not found") || e.to_string().contains("sessionNotFound") => {}
                Err(e) => return Err(e.context("Muse could not resume the conversation")),
            }
        }
        rpc.request(
            "session/start",
            json!({"commandId": command_id(), "sessionId": self.session, "workspaceRoot": crate::harness::workdir()?.canonicalize()?, "modelId": model.label(), "providerId": "meta", "approvalMode": "allowAll", "config": {"mcpServers": mcp}}),
        )?;
        Ok(true)
    }
}

fn finish(run: Run, emit: &Emit) -> Result<()> {
    if run.stopped {
        bail!("Stopped. Say continue to pick up where it left off.");
    }
    if let Some(failure) = run.failure {
        bail!(failure);
    }
    emit(AgentEvent::Done);
    Ok(())
}

/// Follow the session until `turn` and any turn a late steer started have completed, or,
/// with no turn, until a compaction finishes.
fn follow(rpc: &Rpc, session: &str, turn: Option<&str>, emit: &Emit, cancel: &Arc<AtomicBool>, steering: Option<&Steering>, context: &mut usize) -> Run {
    let mut run = Run::default();
    let mut running: HashSet<String> = turn.map(String::from).into_iter().collect();
    let mut current = turn.map(String::from);
    let mut stream = Stream::default();
    let mut interrupted_at: Option<Instant> = None;
    loop {
        if cancel.load(Ordering::SeqCst) && interrupted_at.is_none() {
            interrupted_at = Some(Instant::now());
            run.stopped = true;
            for t in &running {
                let _ = rpc.send_request("turn/interrupt", json!({"commandId": command_id(), "sessionId": session, "turnId": t}));
            }
        }
        if interrupted_at.is_some_and(|t| t.elapsed() > Duration::from_secs(5)) {
            break;
        }
        if let (Some(steering), Some(turn)) = (steering.filter(|_| interrupted_at.is_none()), current.as_deref()) {
            for text in steering.take() {
                match rpc.request("turn/steer", json!({"commandId": command_id(), "sessionId": session, "expectedTurnId": turn, "input": [{"type": "text", "text": text}]})) {
                    Ok(_) => emit(AgentEvent::Steered(text)),
                    Err(_) => steering.say(text),
                }
            }
        }
        match rpc.incoming.recv_timeout(Duration::from_millis(100)) {
            Ok(Incoming::Request { id, method, params }) => answer(rpc, session, &id, &method, &params),
            Ok(Incoming::Note { method, params }) => {
                if params["sessionId"].as_str().is_some_and(|s| s != session) {
                    continue;
                }
                match method.as_str() {
                    // A steer that came as the answer was being written runs as a turn of its own.
                    "turn/started" => {
                        if let Some(t) = params["turnId"].as_str() {
                            running.insert(t.to_string());
                            current = Some(t.to_string());
                        }
                    }
                    "turn/completed" => {
                        let t = params["turnId"].as_str().unwrap_or_default();
                        running.remove(t);
                        match params["terminal"].as_str().unwrap_or_default() {
                            "cancelled" => run.stopped = true,
                            "failed" => run.failure = Some(failure(&params["error"])),
                            _ => {}
                        }
                        if running.is_empty() && turn.is_some() {
                            break;
                        }
                    }
                    _ => {
                        if stream.take(&method, &params, emit, context) && turn.is_none() {
                            break;
                        }
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if !run.stopped {
                    run.failure = Some(format!("Muse stopped in the middle of the turn{}", rpc.said()));
                }
                break;
            }
        }
    }
    run
}

fn failure(error: &Value) -> String {
    let message = error["message"].as_str().unwrap_or("Muse could not finish the turn").to_string();
    match error["kind"].as_str().unwrap_or_default() {
        "authRequired" => "Muse is not signed in. Open Terminal, run `muse login`, then try again.".into(),
        _ if !error["quota"].is_null() || message.contains("429") || message.to_lowercase().contains("quota") => format!("Muse says the usage limit is reached: {message}"),
        "configError" => format!("Muse could not reach the board tools: {message}"),
        _ => format!("Muse failed: {message}"),
    }
}

/// Answer what Muse asks: an approval is granted once (only the board tools are offered),
/// and a question for the person is cancelled. Each is acknowledged first, then decided.
fn answer(rpc: &Rpc, session: &str, id: &Value, method: &str, params: &Value) {
    match method {
        "approval/request" => {
            let _ = rpc.reply(id, json!({}));
            let approval = params["approvalId"].as_str().or(params["approval"]["approvalId"].as_str()).unwrap_or_default();
            let _ = rpc.send_request("approval/decide", json!({"commandId": command_id(), "sessionId": session, "approvalId": approval, "choiceId": "allow_once", "requirementId": {"approvalId": approval, "sourceIndex": 0}}));
        }
        "userInput/request" => {
            let _ = rpc.reply(id, json!({}));
            let input = params["userInputId"].as_str().unwrap_or_default();
            let _ = rpc.send_request("userInput/cancel", json!({"commandId": command_id(), "sessionId": session, "userInputId": input, "reason": "Mantis cannot ask the person mid-turn"}));
        }
        _ => {
            let _ = rpc.reply_error(id, -32601, "Mantis does not handle this");
        }
    }
}

/// Reading Muse's notifications into the agent's events.
#[derive(Default)]
struct Stream {
    wrote: bool,
    /// Muse's own tools by item, which the app does not run and so hears of here.
    builtin: HashSet<String>,
    summary_part: String,
}

impl Stream {
    /// Take one notification. True when a compaction has finished.
    fn take(&mut self, method: &str, p: &Value, emit: &Emit, context: &mut usize) -> bool {
        let item = &p["item"];
        let tool = item["tool"].as_str().unwrap_or_default();
        let shown = tool.strip_prefix(PREFIX).unwrap_or(if tool.ends_with("web_search") { "web_search" } else { tool }).to_string();
        match (method, item["kind"].as_str().unwrap_or_default()) {
            ("item/delta", _) => {
                let delta = p["delta"].as_str().unwrap_or_default().to_string();
                match p["field"].as_str().unwrap_or_default() {
                    "text" => emit(AgentEvent::Text(delta)),
                    f if f.starts_with("summary.") => {
                        // Each part of a summary is a paragraph of its own.
                        if !self.summary_part.is_empty() && self.summary_part != f {
                            emit(AgentEvent::Thinking("\n\n".into()));
                        }
                        self.summary_part = f.to_string();
                        emit(AgentEvent::Thinking(delta))
                    }
                    _ => {}
                }
            }
            ("item/started", "agentMessage") => {
                if self.wrote {
                    emit(AgentEvent::Text("\n\n".into()));
                }
                self.wrote = true;
            }
            ("item/started", "toolCall") => {
                self.wrote = false;
                let id = item["itemId"].as_str().unwrap_or_default().to_string();
                emit(AgentEvent::ToolStart { id: id.clone(), name: shown.clone() });
                if !tool.starts_with(PREFIX) {
                    self.builtin.insert(id);
                    let input = item["args"].as_str().and_then(|a| serde_json::from_str(a).ok()).unwrap_or(Value::Null);
                    emit(AgentEvent::ToolInput { name: shown, input });
                }
            }
            ("item/completed", "toolCall") if self.builtin.remove(item["itemId"].as_str().unwrap_or_default()) => {
                let ok = item["status"] == "completed";
                let detail: String = item["visibleOutput"].as_str().unwrap_or_default().chars().take(1600).collect();
                let summary = if ok { String::new() } else { item["failureReason"].as_str().unwrap_or_default().to_string() };
                emit(AgentEvent::ToolDone { name: shown, ok, summary, detail });
            }
            ("item/started", "compaction") => emit(AgentEvent::Compacting),
            ("item/completed", "compaction") => {
                if item["outcome"] == "compacted" {
                    emit(AgentEvent::Compacted { summary: "Muse summarized the conversation so far to make room. It keeps the summary to itself.".into() });
                }
                return true;
            }
            ("session/contextUsage", _) => {
                if let Some(used) = p["usedTokens"].as_u64() {
                    *context = used as usize;
                }
            }
            _ => {}
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::External;
    use mantis_core::Board;

    #[test]
    fn muses_notifications_become_the_agents_events() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let emit: Emit = Arc::new(move |e| sink.lock().unwrap().push(e));
        let (mut stream, mut context) = (Stream::default(), 0);
        let notes = [
            ("item/delta", json!({"itemId": "R", "field": "summary.0", "delta": "Reading the board"})),
            ("item/started", json!({"item": {"itemId": "I", "kind": "agentMessage"}})),
            ("item/delta", json!({"itemId": "I", "field": "text", "delta": "Looking."})),
            ("item/started", json!({"item": {"itemId": "C", "kind": "toolCall", "tool": "mcp__mantis__get_board", "args": "{}"}})),
            ("item/started", json!({"item": {"itemId": "W", "kind": "toolCall", "tool": "web_search", "args": "{\"query\":\"ESP32\"}"}})),
            ("item/completed", json!({"item": {"itemId": "W", "kind": "toolCall", "tool": "web_search", "status": "completed", "visibleOutput": "1. Datasheet"}})),
            ("item/started", json!({"item": {"itemId": "J", "kind": "agentMessage"}})),
            ("item/delta", json!({"itemId": "J", "field": "text", "delta": "Done."})),
            ("session/contextUsage", json!({"usedTokens": 11264, "windowTokens": 1007997})),
        ];
        for (method, params) in notes {
            assert!(!stream.take(method, &params, &emit, &mut context));
        }
        assert!(stream.take("item/completed", &json!({"item": {"itemId": "X", "kind": "compaction", "outcome": "compacted"}}), &emit, &mut context));
        assert_eq!(context, 11264);
        let events = events.lock().unwrap();
        assert_eq!(events[0], AgentEvent::Thinking("Reading the board".into()));
        assert!(events.contains(&AgentEvent::ToolStart { id: "C".into(), name: "get_board".into() }));
        assert!(events.contains(&AgentEvent::ToolInput { name: "web_search".into(), input: json!({"query": "ESP32"}) }));
        assert!(events.contains(&AgentEvent::ToolDone { name: "web_search".into(), ok: true, summary: String::new(), detail: "1. Datasheet".into() }));
        let text: String = events.iter().filter_map(|e| if let AgentEvent::Text(t) = e { Some(t.as_str()) } else { None }).collect();
        assert_eq!(text, "Looking.Done.");
        assert!(matches!(events.last(), Some(AgentEvent::Compacted { .. })));
        assert!(failure(&json!({"kind": "authRequired", "message": "not logged in"})).contains("muse login"));
        assert!(failure(&json!({"kind": "modelError", "message": "API error 429: Subscription quota exhausted", "quota": {"limitKind": "tierLimit"}})).contains("usage limit"));
        assert_eq!(pretty("muse-spark-1.3"), "Muse Spark 1.3");
    }

    /// Runs the real Muse, signed in as on this machine: `cargo test -p mantis-agent live_muse -- --ignored`.
    #[test]
    #[ignore]
    fn live_muse_builds_on_the_board_and_resumes() {
        let program = crate::models::Provider::Muse.program().expect("Muse is installed");
        let models = models(&program).unwrap();
        eprintln!("{models:#?}");
        let model = ModelChoice::new(crate::models::Provider::Muse, std::env::var("MANTIS_TEST_MODEL").unwrap_or_else(|_| "muse-spark-1.2".into()));
        let session = Arc::new(Mutex::new(Session::new(Board::new("t", 34.0, 50.0), None)));
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let emit: Emit = Arc::new(move |e| sink.lock().unwrap().push(e));
        let (cancel, steering) = (Arc::new(AtomicBool::new(false)), Steering::default());
        let mut agent = Muse::new(program.clone());
        // Against the stand-in, the message names the call it makes.
        let first = if std::env::var("MANTIS_MUSE_ENDPOINT").is_ok() { r#"TOOL mcp__mantis.add_block {"kind":"ldo_3v3","x_mm":17,"y_mm":15.5,"why":"rail"}"# } else { "Add the ldo_3v3 block at x 17, y 15.5 with add_block, then say done. Do nothing else." };
        agent.run_turn(first, &model, "minimal", &session, &emit, &cancel, &steering).unwrap();
        assert_eq!(session.lock().unwrap().board.blocks.len(), 1);
        let mut again = Muse::new(program);
        again.resume(agent.session_id());
        again.run_turn("Which block did you add? Answer in three words.", &model, "minimal", &session, &emit, &cancel, &steering).unwrap();
        let events = events.lock().unwrap();
        eprintln!("{events:#?}");
        let text: String = events.iter().filter_map(|e| if let AgentEvent::Text(t) = e { Some(t.as_str()) } else { None }).collect();
        assert!(events.iter().any(|e| matches!(e, AgentEvent::ToolDone { name, ok: true, .. } if name == "add_block")));
        if std::env::var("MANTIS_MUSE_ENDPOINT").is_err() {
            assert!(text.to_lowercase().contains("ldo") || text.contains("3.3") || text.contains("3V3"), "{text}");
        }
    }
}
