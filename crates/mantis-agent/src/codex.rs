//! The agent run through OpenAI's Codex, the way T3 Code does it: `codex app-server`
//! over stdio, signed in as the person is in Codex.
//!
//! Each turn starts an app-server, starts or resumes the conversation's Codex thread, and
//! runs one turn on it. The thread's config, sent each time, takes away every tool Codex
//! has of its own (shell, patches, agents, plugins, the person's own MCP servers) and adds
//! the board tools, served by the app over MCP. Codex picks a thread's id itself; the app
//! keeps it to resume by. Codex shows the model pictures from a tool but not PDFs, so
//! datasheet pages reach it drawn as pictures.

use crate::mcp::{McpServer, Pdfs};
use crate::models::ModelInfo;
use crate::rpc::{Incoming, Rpc};
use crate::{AgentEvent, Emit, ModelChoice, Research, SYSTEM, Session, Steering, tools, web};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

const NOTE: &str = "\n\nYou are running inside Codex. The Mantis tools named above are yours from the `mantis` MCP server; you have no shell and no file access beyond them. Datasheet and document pages you ask to see come back as pictures, one per page.";

pub struct Codex {
    program: PathBuf,
    /// Codex's id for this conversation's thread, once it has one.
    thread: Option<String>,
    /// What was said before, for a thread Codex does not have.
    earlier: Vec<(bool, String)>,
    turns: usize,
    context: usize,
}

impl Codex {
    pub fn new(program: PathBuf) -> Codex {
        Codex { program, thread: None, earlier: Vec::new(), turns: 0, context: 0 }
    }
}

/// An app-server, initialized.
fn start(program: &Path) -> Result<Rpc> {
    let mut command = Command::new(program);
    command
        .arg("app-server")
        .current_dir(crate::harness::workdir()?)
        // The person's ChatGPT sign-in, not an API key that happens to be set.
        .env_remove("OPENAI_API_KEY")
        .env_remove("CODEX_API_KEY")
        .env("CODEX_INTERNAL_ORIGINATOR_OVERRIDE", "mantis");
    crate::harness::agent_home(&mut command);
    let rpc = Rpc::spawn(command).context("could not start Codex")?;
    rpc.request("initialize", json!({"clientInfo": {"name": "mantis", "title": "Mantis", "version": env!("CARGO_PKG_VERSION")}, "capabilities": {"experimentalApi": true}}))?;
    rpc.notify("initialized", Value::Null)?;
    Ok(rpc)
}

/// Codex is signed in, or why not.
fn signed_in(rpc: &Rpc) -> Result<()> {
    let account = rpc.request("account/read", json!({"refreshToken": false}))?;
    if account["account"].is_null() && account["requiresOpenaiAuth"] == true {
        bail!("Codex is not signed in. Open Terminal, run `codex login`, then try again.");
    }
    Ok(())
}

/// The models this Codex account offers.
pub fn models(program: &Path) -> Result<Vec<ModelInfo>> {
    let rpc = start(program)?;
    signed_in(&rpc).map_err(|_| anyhow!("Not signed in"))?;
    let listed = rpc.request("model/list", json!({}))?;
    Ok(listed["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["hidden"] != true)
        .map(|m| {
            let efforts: Vec<String> = m["supportedReasoningEfforts"].as_array().into_iter().flatten().filter_map(|e| e["reasoningEffort"].as_str().map(String::from)).collect();
            ModelInfo {
                id: m["id"].as_str().or(m["model"].as_str()).unwrap_or_default().to_string(),
                name: m["displayName"].as_str().unwrap_or_default().to_string(),
                efforts,
                default_effort: m["defaultReasoningEffort"].as_str().map(String::from),
                default: m["isDefault"] == true,
            }
        })
        .filter(|m| !m.id.is_empty())
        .collect())
}

/// The thread's config: none of Codex's own tools, none of the person's MCP servers, and the
/// board tools. Sent with every start and resume, as Codex keeps it only for the run.
fn thread_config(rpc: &Rpc, server: &McpServer, exa: bool) -> Result<Value> {
    let mut config = json!({
        "features.shell_tool": false,
        "features.unified_exec": false,
        "features.goals": false,
        "features.sleep_tool": false,
        "features.multi_agent": false,
        "features.multi_agent_v2": false,
        "agents.enabled": false,
        "features.apps": false,
        "features.plugins": false,
        "features.tool_suggest": false,
        "features.view_image": false,
        "features.image_generation": false,
        "features.browser_use": false,
        "features.computer_use": false,
        "features.hooks": false,
        "features.code_mode.excluded_tool_namespaces": ["clock", "functions"],
        "tools.experimental_request_user_input.enabled": false,
        // Without an Exa key, searching is Codex's own.
        "web_search": if exa { "disabled" } else { "live" },
        "include_permissions_instructions": false,
        "include_environment_context": false,
        "include_collaboration_mode_instructions": false,
        "include_apps_instructions": false,
        "skills.include_instructions": false,
        "project_doc_max_bytes": 0,
        "model_reasoning_summary": "detailed",
        // A board or a long datasheet passage, whole.
        "tool_output_token_limit": 30000,
        "mcp_servers.mantis": {
            "url": server.url,
            "http_headers": {"Authorization": format!("Bearer {}", server.token)},
            "tool_timeout_sec": 3600,
            "startup_timeout_sec": 20,
            // Codex asks before every MCP call otherwise, and with nobody to ask, refuses.
            "default_tools_approval_mode": "approve",
            // As plain tools: called from Codex's script tool, pictures never reach the model.
            "omit_tools_from": ["code_mode", "deferred"],
        },
    });
    // The person's own MCP servers are left out, by name: naming one that is not there fails.
    let read = rpc.request("config/read", json!({})).unwrap_or(Value::Null);
    for name in read["config"]["mcp_servers"].as_object().map(Map::keys).into_iter().flatten() {
        if name != "mantis" {
            config[format!("mcp_servers.{name}.enabled")] = json!(false);
        }
    }
    Ok(config)
}

/// How a run on Codex ended.
#[derive(Default)]
struct Run {
    stopped: bool,
    failure: Option<String>,
}

impl crate::External for Codex {
    fn run_turn(&mut self, user_text: &str, model: &ModelChoice, effort: &str, session: &Arc<Mutex<Session>>, emit: &Emit, cancel: &Arc<AtomicBool>, steering: &Steering) -> Result<()> {
        cancel.store(false, Ordering::SeqCst);
        let rpc = start(&self.program)?;
        signed_in(&rpc)?;
        let exa = web::exa_key().is_some();
        let research = Research { key: None, model: model.label().to_string() };
        let server = McpServer::start(session.clone(), emit.clone(), research, crate::harness::workdir()?, exa, Pdfs::Pictures)?;
        let config = thread_config(&rpc, &server, exa)?;
        let (thread, fresh) = self.open_thread(&rpc, model, session, config)?;
        let text = if fresh { crate::harness::with_earlier(&self.earlier, user_text) } else { user_text.to_string() };
        let started = rpc.request("turn/start", json!({"threadId": thread, "input": [{"type": "text", "text": text, "text_elements": []}], "model": model.label(), "effort": effort, "summary": "detailed"}))?;
        let turn = started["turn"]["id"].as_str().unwrap_or_default().to_string();
        self.thread = Some(thread.clone());
        self.earlier.clear();
        self.turns += 1;
        let run = follow(&rpc, &thread, &turn, emit, cancel, Some(steering), &mut self.context);
        drop(server);
        finish(run, emit)
    }

    fn compact(&mut self, model: &ModelChoice, _effort: &str, session: &Arc<Mutex<Session>>, emit: &Emit, cancel: &Arc<AtomicBool>) -> Result<()> {
        if self.thread.is_none() {
            bail!("There is nothing to summarize yet: Codex has not taken part in this conversation");
        }
        cancel.store(false, Ordering::SeqCst);
        let rpc = start(&self.program)?;
        signed_in(&rpc)?;
        let exa = web::exa_key().is_some();
        let server = McpServer::start(session.clone(), emit.clone(), Research::default(), crate::harness::workdir()?, exa, Pdfs::Pictures)?;
        let config = thread_config(&rpc, &server, exa)?;
        let (thread, fresh) = self.open_thread(&rpc, model, session, config)?;
        if fresh {
            bail!("Codex no longer has this conversation; it starts from what was said on the next turn");
        }
        emit(AgentEvent::Compacting);
        rpc.request("thread/compact/start", json!({"threadId": thread}))?;
        let run = follow(&rpc, &thread, "", emit, cancel, None, &mut self.context);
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
        self.thread = session;
    }

    fn session_id(&self) -> Option<String> {
        self.thread.clone()
    }
}

impl Codex {
    /// Resume the conversation's thread, or start one when there is none or Codex lost it.
    /// True with the id when the thread is new.
    fn open_thread(&mut self, rpc: &Rpc, model: &ModelChoice, session: &Arc<Mutex<Session>>, config: Value) -> Result<(String, bool)> {
        if let Some(id) = &self.thread {
            match rpc.request("thread/resume", json!({"threadId": id, "approvalPolicy": "never", "sandbox": "read-only", "excludeTurns": true, "config": config})) {
                Ok(_) => return Ok((id.clone(), false)),
                Err(e) => eprintln!("mantis: Codex could not resume thread {id} ({e:#}); starting a new one"),
            }
        }
        let place = session.lock().map_err(|_| anyhow!("the design session is unavailable"))?.place.clone();
        let instructions = format!("{SYSTEM}{}{NOTE}", tools::memory_block(place.as_ref()));
        let started = rpc.request(
            "thread/start",
            json!({"model": model.label(), "cwd": crate::harness::workdir()?, "approvalPolicy": "never", "sandbox": "read-only", "baseInstructions": instructions, "config": config}),
        )?;
        let id = started["thread"]["id"].as_str().context("Codex gave the thread no id")?.to_string();
        Ok((id, true))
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

/// Follow a turn on `thread` until it completes, passing on what it does. With an empty
/// `turn`, the first turn to complete is the one (a compaction makes its own).
fn follow(rpc: &Rpc, thread: &str, turn: &str, emit: &Emit, cancel: &Arc<AtomicBool>, steering: Option<&Steering>, context: &mut usize) -> Run {
    let mut run = Run::default();
    let mut turn = turn.to_string();
    let mut stream = Stream::default();
    let mut interrupted_at: Option<Instant> = None;
    loop {
        if cancel.load(Ordering::SeqCst) && interrupted_at.is_none() {
            interrupted_at = Some(Instant::now());
            run.stopped = true;
            let _ = rpc.send_request("turn/interrupt", json!({"threadId": thread, "turnId": turn}));
        }
        // Codex closes an interrupted turn at once; one that does not is let go.
        if interrupted_at.is_some_and(|t| t.elapsed() > Duration::from_secs(5)) {
            break;
        }
        if let Some(steering) = steering.filter(|_| interrupted_at.is_none() && !turn.is_empty()) {
            for text in steering.take() {
                match rpc.request("turn/steer", json!({"threadId": thread, "expectedTurnId": turn, "input": [{"type": "text", "text": text, "text_elements": []}]})) {
                    Ok(_) => emit(AgentEvent::Steered(text)),
                    // The turn is over: what was said goes back to wait for the next.
                    Err(_) => steering.say(text),
                }
            }
        }
        match rpc.incoming.recv_timeout(Duration::from_millis(100)) {
            Ok(Incoming::Request { id, method, params }) => answer(rpc, &id, &method, &params),
            Ok(Incoming::Note { method, params }) => {
                if params["threadId"].as_str().is_some_and(|t| t != thread) {
                    continue;
                }
                if method == "turn/started" && turn.is_empty() {
                    turn = params["turn"]["id"].as_str().unwrap_or_default().to_string();
                }
                if method == "turn/completed" && (turn.is_empty() || params["turn"]["id"].as_str() == Some(turn.as_str())) {
                    let t = &params["turn"];
                    match t["status"].as_str().unwrap_or_default() {
                        "interrupted" => run.stopped = true,
                        "failed" => run.failure = Some(failure(&t["error"]).unwrap_or_else(|| stream.error.clone().unwrap_or_else(|| "Codex could not finish the turn".into()))),
                        _ => {}
                    }
                    break;
                }
                stream.take(&method, &params, emit, context);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if !run.stopped {
                    run.failure = Some(format!("Codex stopped in the middle of the turn{}", rpc.said()));
                }
                break;
            }
        }
    }
    run
}

/// A turn's error, in words.
fn failure(error: &Value) -> Option<String> {
    let message = error["message"].as_str()?.to_string();
    let info = &error["codexErrorInfo"];
    let kind = info.as_str().map(String::from).or_else(|| info.as_object().and_then(|o| o.keys().next().cloned())).unwrap_or_default();
    let status = info.as_object().and_then(|o| o.values().next()).and_then(|v| v["httpStatusCode"].as_u64());
    Some(match (kind.as_str(), status) {
        ("usageLimitExceeded" | "rateLimitExceeded", _) | (_, Some(429)) => format!("Codex says the usage limit is reached: {message}"),
        ("unauthorized", _) | (_, Some(401)) => "Codex is not signed in. Open Terminal, run `codex login`, then try again.".into(),
        ("contextWindowExceeded", _) => format!("The conversation has grown too long for the model. Send /compact to summarize it, then carry on. ({message})"),
        ("serverOverloaded", _) => "The model is overloaded right now. Try again in a moment.".into(),
        _ => format!("Codex failed: {message}"),
    })
}

/// Answer what Codex asks, so a turn never waits on nobody: the board tools may run, and
/// nothing else may.
fn answer(rpc: &Rpc, id: &Value, method: &str, params: &Value) {
    let _ = match method {
        "mcpServer/elicitation/request" => {
            let action = if params["serverName"] == "mantis" { "accept" } else { "decline" };
            rpc.reply(id, json!({"action": action, "content": null, "_meta": null}))
        }
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => rpc.reply(id, json!({"decision": "decline"})),
        "item/tool/requestUserInput" => rpc.reply(id, json!({"answers": {}})),
        "applyPatchApproval" | "execCommandApproval" => rpc.reply(id, json!({"decision": "denied"})),
        _ => rpc.reply_error(id, -32601, "Mantis does not handle this"),
    };
}

/// Reading Codex's notifications into the agent's events.
#[derive(Default)]
struct Stream {
    /// Something was written and nothing has happened since, so the next message starts a
    /// new paragraph rather than running on.
    wrote: bool,
    thought: bool,
    error: Option<String>,
}

impl Stream {
    fn take(&mut self, method: &str, p: &Value, emit: &Emit, context: &mut usize) {
        let item = &p["item"];
        match method {
            "item/agentMessage/delta" => {
                emit(AgentEvent::Text(p["delta"].as_str().unwrap_or_default().into()));
            }
            "item/started" if item["type"] == "agentMessage" => {
                if self.wrote {
                    emit(AgentEvent::Text("\n\n".into()));
                }
                self.wrote = true;
            }
            "item/reasoning/summaryTextDelta" => {
                self.thought = true;
                emit(AgentEvent::Thinking(p["delta"].as_str().unwrap_or_default().into()));
            }
            "item/reasoning/summaryPartAdded" if self.thought => emit(AgentEvent::Thinking("\n\n".into())),
            "item/started" if item["type"] == "mcpToolCall" => {
                self.wrote = false;
                emit(AgentEvent::ToolStart { id: item["id"].as_str().unwrap_or_default().into(), name: item["tool"].as_str().unwrap_or_default().into() });
            }
            "item/started" if item["type"] == "webSearch" => {
                self.wrote = false;
                emit(AgentEvent::ToolStart { id: item["id"].as_str().unwrap_or_default().into(), name: "web_search".into() });
            }
            "item/completed" if item["type"] == "webSearch" => {
                let query = item["action"]["query"].as_str().or(item["query"].as_str()).unwrap_or_default();
                emit(AgentEvent::ToolInput { name: "web_search".into(), input: json!({"query": query}) });
                let results = item["results"].as_array().cloned().unwrap_or_default();
                let detail = results.iter().map(|r| format!("{} — {}", r["title"].as_str().unwrap_or_default(), r["url"].as_str().unwrap_or_default())).collect::<Vec<_>>().join("\n");
                let summary = if results.is_empty() { String::new() } else { format!("{} results", results.len()) };
                emit(AgentEvent::ToolDone { name: "web_search".into(), ok: true, summary, detail });
            }
            "item/started" if item["type"] == "contextCompaction" => emit(AgentEvent::Compacting),
            "item/completed" if item["type"] == "contextCompaction" => emit(AgentEvent::Compacted { summary: "Codex summarized the conversation so far to make room. It keeps the summary to itself.".into() }),
            "thread/tokenUsage/updated" => {
                let last = &p["tokenUsage"]["last"];
                let filled = last["inputTokens"].as_u64().unwrap_or(0) + last["outputTokens"].as_u64().unwrap_or(0);
                if filled > 0 {
                    *context = filled as usize;
                }
            }
            "error" if p["willRetry"] != true => self.error = failure(&p["error"]),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::External;
    use mantis_core::Board;

    #[test]
    fn codexs_notifications_become_the_agents_events() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let emit: Emit = Arc::new(move |e| sink.lock().unwrap().push(e));
        let (mut stream, mut context) = (Stream::default(), 0);
        let notes = [
            ("item/reasoning/summaryTextDelta", json!({"delta": "**Reading the board**"})),
            ("item/started", json!({"item": {"type": "agentMessage", "id": "m1"}})),
            ("item/agentMessage/delta", json!({"delta": "Looking."})),
            ("item/started", json!({"item": {"type": "mcpToolCall", "id": "call_1", "server": "mantis", "tool": "get_board", "arguments": {}}})),
            ("item/started", json!({"item": {"type": "agentMessage", "id": "m2"}})),
            ("item/agentMessage/delta", json!({"delta": "Done."})),
            ("item/started", json!({"item": {"type": "agentMessage", "id": "m3"}})),
            ("item/agentMessage/delta", json!({"delta": "Also this."})),
            ("item/completed", json!({"item": {"type": "webSearch", "id": "ws", "action": {"type": "search", "query": "ESP32 strapping"}, "results": [{"title": "Datasheet", "url": "https://example.com/ds"}]}})),
            ("thread/tokenUsage/updated", json!({"tokenUsage": {"last": {"inputTokens": 2000, "outputTokens": 20}}})),
            ("error", json!({"error": {"message": "Reconnecting... 1/5"}, "willRetry": true})),
        ];
        for (method, params) in notes {
            stream.take(method, &params, &emit, &mut context);
        }
        assert_eq!(context, 2020);
        assert!(stream.error.is_none());
        let text: String = events.lock().unwrap().iter().filter_map(|e| if let AgentEvent::Text(t) = e { Some(t.clone()) } else { None }).collect();
        assert_eq!(text, "Looking.Done.\n\nAlso this.");
        let events = events.lock().unwrap();
        assert!(events.contains(&AgentEvent::ToolStart { id: "call_1".into(), name: "get_board".into() }));
        assert!(events.contains(&AgentEvent::ToolDone { name: "web_search".into(), ok: true, summary: "1 results".into(), detail: "Datasheet — https://example.com/ds".into() }));
        assert!(failure(&json!({"message": "x", "codexErrorInfo": {"httpConnectionFailed": {"httpStatusCode": 401}}})).unwrap().contains("codex login"));
        assert!(failure(&json!({"message": "x", "codexErrorInfo": "usageLimitExceeded"})).unwrap().contains("usage limit"));
    }

    /// Runs the real Codex, signed in as on this machine: `cargo test -p mantis-agent live_codex -- --ignored`.
    #[test]
    #[ignore]
    fn live_codex_builds_on_the_board_and_resumes() {
        let program = crate::models::Provider::Codex.program().expect("Codex is installed");
        let models = models(&program).unwrap();
        eprintln!("{models:#?}");
        let model = ModelChoice::new(crate::models::Provider::Codex, std::env::var("MANTIS_TEST_MODEL").unwrap_or_else(|_| models.iter().find(|m| m.default).unwrap().id.clone()));
        let session = Arc::new(Mutex::new(Session::new(Board::new("t", 34.0, 50.0), None)));
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let emit: Emit = Arc::new(move |e| sink.lock().unwrap().push(e));
        let (cancel, steering) = (Arc::new(AtomicBool::new(false)), Steering::default());
        let mut agent = Codex::new(program.clone());
        agent.run_turn("Add the ldo_3v3 block at x 17, y 15.5 with add_block, then say done. Do nothing else.", &model, "low", &session, &emit, &cancel, &steering).unwrap();
        assert_eq!(session.lock().unwrap().board.blocks.len(), 1);
        // A new agent, as after a restart, resumes the thread by its id.
        let mut again = Codex::new(program);
        again.resume(agent.session_id());
        again.run_turn("Which block did you add? Answer in three words.", &model, "low", &session, &emit, &cancel, &steering).unwrap();
        let events = events.lock().unwrap();
        eprintln!("{events:#?}");
        let text: String = events.iter().filter_map(|e| if let AgentEvent::Text(t) = e { Some(t.as_str()) } else { None }).collect();
        assert!(events.iter().any(|e| matches!(e, AgentEvent::ToolDone { name, ok: true, .. } if name == "add_block")));
        assert!(text.to_lowercase().contains("ldo") || text.contains("3.3") || text.contains("3V3"), "{text}");
    }
}
