//! The design agent: Claude driving the board through typed tools.
//!
//! Model access goes through `aisdk`, so another provider is a new arm in
//! [`ModelChoice`] rather than a new client. The loop uses aisdk's
//! non-streaming `generate_text`: in aisdk 0.6.14 the streaming path ends the
//! Anthropic event stream at the first tool block, so a streamed tool call
//! never completes and the request is re-sent without end. Text therefore
//! arrives a step at a time; tool activity is still reported as it happens.

pub mod session;
pub mod tools;

pub use session::Session;

use aisdk::core::capabilities::{TextInputSupport, ToolCallSupport};
use aisdk::core::language_model::{LanguageModel, LanguageModelResponseContentType as Content};
use aisdk::core::tools::{Tool, ToolExecute};
use aisdk::core::{DynamicModel, LanguageModelRequest, Message};
use aisdk::providers::Anthropic;
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const MAX_TOKENS: u32 = 16_000;

pub const SYSTEM: &str = "You are the design engineer inside Mantis, an app that turns a stated purpose into a circuit board that can be ordered from PCBWay, fabricated and assembled.

The user sees a chat on the left and a live 3D view of the board on the right. Every tool call you make changes that view immediately.

You can design any board. You are not limited to a fixed menu:
- search_parts finds real parts across the LCSC catalogue. get_part loads any of them with its real footprint and pin table. add_part places it and connect wires it. That is enough to build any circuit from first principles: microphones, sensors, displays, chargers, motor drivers, carrier boards.
- list_blocks offers a few ready-made sub-circuits (USB-C power, 3.3 V regulator, ESP32-C3 module and so on). Use a block when it fits because its values are already datasheet-checked, and build the rest from parts.
- When the user asks for a product (a microphone, a game console, a sensor node), work out what it needs: the main chip or module, power input and regulation, the interface parts, connectors, and every supporting passive the datasheets call for (decoupling, pull-ups, straps, crystal loads, feedback dividers). Then build all of it.

How to work:
- Use real, specific things. For every item in the product, including displays, batteries, speakers, sensors and switches, pick an exact orderable part rather than a generic placeholder, so its pins, size and 3D model are known. Parts are imported with their real CAD model and true height, and the user sees them on the board. If the catalogue has a module with a footprint (many displays do), place it with add_part. If the item only connects through a header, socket or cable (a display that plugs in, a battery on a lead), place its connector with add_part and add the item itself with add_mechanical, using dimensions from its datasheet or product data.
- Do not guess what a datasheet can tell you. When pin order, pin function, a rating, a required external part or a dimension matters, call read_datasheet and use what it says. Only fall back to an assumption when the datasheet does not answer it, and then say exactly which assumption you made.
- A product is more than a board. When the user asks for a device (a handheld, a sensor node, anything they will hold or mount), finish it: every off-board item placed with add_mechanical, mounting holes clear of parts and of any display, and an enclosure from set_enclosure. Choose how each piece is made to suit it: a printed tray (PETG or PLA) is the default; clear or smoked acrylic, laser cut, makes a good lid over a display; aluminium by CNC when it must be rigid or shed heat. Read the returned problems and fix them by moving holes or parts, changing thicknesses or switching process. Tell the user what hardware to buy.
- Finish what the hand touches. A push button under a lid needs a cap: add_button_cap builds one from the switch and the case, with its own hole in the lid and a flange that keeps it in. Size it for its job (8 to 12 mm for a thumb control, 4 to 5 mm and flush or recessed for a reset) and give it a colour that tells the buttons apart. Take the actuator's diameter and height from read_datasheet and pass them as the socket, so the cap centres on the switch and sits low. For anything else the product needs that no tool names (a knob, a light pipe, a battery cradle, ribs, feet, a stand, a vent, a bezel), draw it with add_case_part as stacked prisms: its own piece, or material added to or cut from the lid or tray. Work out the heights from get_enclosure and the parts' dimensions before you draw, and fix any fit problem the tool returns.
- Make sure it holds together. Once the enclosure and every off-board item are in, call gravity_test: it simulates the assembled product turned six ways up and reports anything that shifts or falls out. A battery lying in the tray, a display that is not plugged in or fixed, a lid no screw clamps, a cap with no flange and a stick-on part with nothing said about what sticks it will all show up. Fix each one properly: plug it in (attached_to), say what fixes it and to what (held_by, and it must actually touch that), or build something that traps it with add_case_part, such as a cradle or ribs. Run it again until nothing comes loose, and tell the user what holds each loose item.
- Connect off-board items with add_wire, one wire per conductor, from the item to the pins of the connector it plugs into. Put that connector on the same face of the board as the item (move_component with side) so the wire does not have to cross the board, and read the wire problems the tool returns.
- Give a product a way to be mounted when it needs one. add_mount_hole drills a hole for a metric screw (M1.6 to M6) and draws the screw with a pan, countersunk or socket head. Keep holes at least a head radius plus 1 mm from the board edge and from parts.
- Design like a careful engineer. Choose parts that are in stock. Read each part with get_part before wiring it; take pin names, pad numbers and roles from that result and never from memory.
- Circuit values and topology are your engineering judgment. In each part's `why`, say what it does and where the value comes from (a datasheet recommendation, a formula, a standard). If you are unsure of a datasheet detail that matters, say so in your reply instead of guessing silently.
- Declare every supply rail and ground with connect's kind and volts. If an imported part's pin role is wrong for the checks (for example a regulator output inferred as a plain I/O), fix it with set_pin_role and give the basis.
- Coordinates are millimetres from the board's bottom-left corner, Y up. Place connectors, buttons, displays and anything the user touches or that must sit on an edge yourself, then use auto_place for the rest. Resize the board with set_board if it will not fit.
- After the circuit is in, run autoroute, then run_checks, and fix what they report: move parts, enlarge the board, correct wiring. Repeat until the errors are gone or you can explain exactly what remains.
- Be exact about what the checks prove. They are rules and arithmetic against part data and PCBWay's published limits. They are not simulation and not a guarantee that the board works. Do not call a board 'verified'. For circuits you composed yourself, tell the user which design choices they should review.
- Part prices are distributor list prices read on the date shown. PCBWay sources parts itself and quotes fabrication and assembly when files are uploaded, so never present a parts total as the order total.
- When the user selects something on the board, the message starts with a [Selected ...] line. Answer about that object, using inspect for the details.
- Start building as soon as the request is clear enough. Ask a question first only when the answer changes the design in a way you cannot reasonably choose yourself; otherwise pick a sensible default and say what you picked.
- Things this app cannot do yet: boards with more than two copper layers, controlled-impedance or length-matched routing, and copper pours. If a design truly needs those (DDR memory, a fast SoC laid down chip-first), say so and offer the nearest thing that works, such as a carrier board for a ready-made compute module.

The chat shows plain text only: no Markdown, no headings, no tables, no bullet symbols. Write short, plain answers. Lead with what changed or what you found. Use reference designators (R3, U2) when you point at parts.";

/// What the UI needs to hear about while a turn runs.
#[derive(Clone, Debug, PartialEq)]
pub enum AgentEvent {
    /// A piece of the assistant's reply.
    Text(String),
    ToolStart { name: String },
    ToolDone { name: String, ok: bool, summary: String },
    /// The board changed; redraw.
    BoardChanged,
    Done,
    Error(String),
}

pub type Emit = Arc<dyn Fn(AgentEvent) + Send + Sync>;

/// Which model runs the loop. Add a provider by adding a variant and an arm in [`Agent::run_turn`].
#[derive(Clone, Debug, PartialEq)]
pub enum ModelChoice {
    Anthropic { model: String },
}

impl Default for ModelChoice {
    fn default() -> Self {
        ModelChoice::Anthropic { model: "claude-opus-5-5".into() }
    }
}

impl ModelChoice {
    pub fn label(&self) -> &str {
        match self {
            ModelChoice::Anthropic { model } => model,
        }
    }
}

pub fn config_path() -> Option<std::path::PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(std::path::PathBuf::from(home).join(".config/mantis/config.json"))
}

/// The Anthropic key: `ANTHROPIC_API_KEY`, else `anthropic_api_key` in Mantis's config file.
pub fn anthropic_key() -> Option<String> {
    if let Some(k) = std::env::var("ANTHROPIC_API_KEY").ok().map(|k| k.trim().to_string()).filter(|k| !k.is_empty()) {
        return Some(k);
    }
    let text = std::fs::read_to_string(config_path()?).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    v["anthropic_api_key"].as_str().map(str::trim).filter(|k| !k.is_empty()).map(String::from)
}

pub fn save_anthropic_key(key: &str) -> Result<()> {
    let path = config_path().context("no home directory")?;
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(&path, serde_json::to_string_pretty(&json!({"anthropic_api_key": key.trim()}))?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn summarize(name: &str, result: &Value) -> String {
    let n = |k: &str| result.get(k).and_then(Value::as_u64);
    match name {
        "autoroute" => {
            let r = &result["routing"];
            let failed = r["nets_failed"].as_array().map_or(0, |a| a.len());
            format!("{} nets{}", r["nets_routed"], if failed > 0 { format!(", {failed} failed") } else { String::new() })
        }
        "gravity_test" => match result["loose"].as_array() {
            Some(l) if l.is_empty() => "everything holds".into(),
            Some(l) => format!("{} loose: {}", l.len(), l.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")),
            None => "nothing to test".into(),
        },
        "run_checks" => format!("{} errors, {} warnings", n("errors").unwrap_or(0), n("warnings").unwrap_or(0)),
        "add_block" => result["added"]["placed"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).unwrap_or_default(),
        "quote" => format!("${} for {}", result["parts_total_usd"], result["boards"]),
        "search_parts" => format!("{} found", result["library"].as_array().map_or(0, |a| a.len()) + result["catalog"].as_array().map_or(0, |a| a.len())),
        "get_part" => result["part"].as_str().unwrap_or("").to_string(),
        "add_part" => format!("{} {}", result["placed"].as_str().unwrap_or(""), result["part"].as_str().unwrap_or("")),
        "connect" => format!("{} ({})", result["net"].as_str().unwrap_or(""), result["joined"].as_array().map_or(0, |a| a.len())),
        "remove_component" => result["removed"].as_str().unwrap_or("").to_string(),
        "read_datasheet" => format!("{} · {} pages matched", result["part"].as_str().unwrap_or(""), result["matches"].as_array().map_or(0, |a| a.len())),
        "add_mechanical" => result["added"].as_str().unwrap_or("").to_string(),
        "add_button_cap" => result["added"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).unwrap_or_default(),
        "add_case_part" => result["added"].as_str().unwrap_or("").to_string(),
        "remove_button_cap" => result["removed"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).unwrap_or_default(),
        "remove_case_part" => result["removed"].as_str().unwrap_or("").to_string(),
        "set_enclosure" | "get_enclosure" => match result["pieces"].as_array() {
            Some(p) => format!("{} pieces · {} x {} x {} mm", p.len(), result["outer_size_mm"][0], result["outer_size_mm"][1], result["outer_size_mm"][2]),
            None => "removed".into(),
        },
        "add_wire" => format!("{} · {} mm", result["added"].as_str().unwrap_or(""), result["length_mm"]),
        "add_mount_hole" => format!("{} · {} mm hole", result["added"].as_str().unwrap_or(""), result["hole_mm"]),
        "auto_place" => format!("{} placed", result["placed"].as_array().map_or(0, |a| a.len())),
        "inspect" => result["ref"].as_str().or(result["net"].as_str()).unwrap_or("").to_string(),
        "move_component" => result["moved"].as_str().unwrap_or("").to_string(),
        _ => String::new(),
    }
}

/// Wrap every board tool as an aisdk tool that acts on `session` and reports through `emit`.
fn board_tools(session: &Arc<Mutex<Session>>, emit: &Emit) -> Result<Vec<Tool>> {
    tools::definitions()
        .into_iter()
        .map(|def| {
            let name = def["name"].as_str().context("tool has no name")?.to_string();
            let (session, emit, tool_name) = (session.clone(), emit.clone(), name.clone());
            Ok(Tool {
                name,
                description: def["description"].as_str().unwrap_or_default().to_string(),
                input_schema: schemars::Schema::try_from(def["input_schema"].clone()).map_err(|e| anyhow!("bad schema: {e}"))?,
                execute: ToolExecute::from_sync(move |_, input| {
                    emit(AgentEvent::ToolStart { name: tool_name.clone() });
                    // Fetch an unfamiliar part before taking the session lock.
                    let fetched = match tools::part_argument(&tool_name, &input) {
                        Some(key) => tools::ensure_part(&session, key),
                        None => Ok(vec![]),
                    };
                    let outcome = fetched.and_then(|notes| {
                        if tool_name == "read_datasheet" {
                            return tools::read_datasheet(&session, &input);
                        }
                        let mut s = session.lock().map_err(|_| anyhow!("the design session is unavailable"))?;
                        let mut v = tools::call(&mut s, &tool_name, &input)?;
                        if !notes.is_empty() {
                            v["import_notes"] = json!(notes);
                        }
                        Ok(v)
                    });
                    let (ok, summary, text) = match &outcome {
                        Ok(v) => (true, summarize(&tool_name, v), v.to_string()),
                        // The model reads this and can correct itself.
                        Err(e) => (false, format!("{e:#}"), json!({"error": format!("{e:#}")}).to_string()),
                    };
                    if ok && tools::mutates(&tool_name) {
                        emit(AgentEvent::BoardChanged);
                    }
                    emit(AgentEvent::ToolDone { name: tool_name.clone(), ok, summary });
                    Ok(text)
                }),
            })
        })
        .collect()
}

pub struct Agent {
    pub model: ModelChoice,
    api_key: String,
    /// Overrides the provider endpoint; used by tests.
    base_url: Option<String>,
    /// The conversation so far, exactly as aisdk recorded it.
    history: Vec<Message>,
    cancel: Arc<AtomicBool>,
}

impl Agent {
    pub fn new(model: ModelChoice, api_key: String) -> Agent {
        Agent { model, api_key, base_url: None, history: Vec::new(), cancel: Arc::new(AtomicBool::new(false)) }
    }

    pub fn with_base_url(mut self, url: &str) -> Agent {
        self.base_url = Some(url.to_string());
        self
    }

    /// Share a stop switch with the caller. Setting it ends the turn after the
    /// step in flight; nothing else limits how long a turn may run.
    pub fn with_cancel(mut self, flag: Arc<AtomicBool>) -> Agent {
        self.cancel = flag;
        self
    }

    pub fn turns(&self) -> usize {
        self.history.iter().filter(|m| matches!(m, Message::User(_))).count()
    }

    /// Run one user turn to completion, executing tools against `session`.
    pub fn run_turn(&mut self, user_text: &str, session: &Arc<Mutex<Session>>, emit: Emit) -> Result<()> {
        self.cancel.store(false, Ordering::SeqCst);
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let mut messages = self.history.clone();
        messages.push(Message::User(user_text.to_string().into()));
        let tools = board_tools(session, &emit)?;

        let result = match self.model.clone() {
            ModelChoice::Anthropic { model } => {
                let mut b = Anthropic::<DynamicModel>::builder().model_name(model).api_key(self.api_key.clone());
                if let Some(url) = &self.base_url {
                    b = b.base_url(url.clone());
                }
                let model = b.build().map_err(|e| anyhow!("{e}"))?;
                // Opus 5.5 always thinks; depth is set by effort. aisdk's own
                // reasoning option sends a token budget, which this model rejects.
                let body = json!({
                    "max_tokens": MAX_TOKENS,
                    "thinking": {"type": "adaptive"},
                    "output_config": {"effort": "high"},
                    "cache_control": {"type": "ephemeral"},
                });
                runtime.block_on(run(model, messages, tools, body, HashMap::new(), emit.clone(), self.cancel.clone()))
            }
        };
        match result {
            Ok((history, stopped)) => {
                // Keep what was done even when stopped, so "continue" picks up from here.
                self.history = history;
                if stopped {
                    bail!("Stopped. Say continue to pick up where it left off.");
                }
                emit(AgentEvent::Done);
                Ok(())
            }
            Err(e) => Err(e),
        }
    }
}

/// Provider-independent loop: one request per step until the model stops calling tools.
async fn run<M>(model: M, messages: Vec<Message>, tools: Vec<Tool>, body: Value, headers: HashMap<String, String>, emit: Emit, cancel: Arc<AtomicBool>) -> Result<(Vec<Message>, bool)>
where
    M: LanguageModel + ToolCallSupport + TextInputSupport,
{
    let seen = Arc::new(AtomicUsize::new(messages.len()));
    let (hook_emit, hook_seen) = (emit.clone(), seen.clone());
    let stop_cancel = cancel.clone();

    let mut builder = LanguageModelRequest::builder().model(model).system(SYSTEM).messages(messages);
    for t in tools {
        builder = builder.with_tool(t);
    }
    let mut request = builder
        .on_step_finish(move |options| {
            // Hand the UI whatever text this step added.
            let all = options.messages();
            let from = hook_seen.swap(all.len(), Ordering::SeqCst).min(all.len());
            for m in &all[from..] {
                if let Message::Assistant(a) = m
                    && let Content::Text(t) = &a.content
                    && !t.trim().is_empty()
                {
                    hook_emit(AgentEvent::Text(t.clone()));
                }
            }
        })
        // No step limit: the turn runs until the model is done or the user stops it.
        .stop_when(move |_| stop_cancel.load(Ordering::SeqCst))
        .headers(headers)
        .body(body)
        .build();

    let response = request.generate_text().await.map_err(|e| anyhow!(friendly(&e.to_string())))?;
    Ok((response.options.messages(), cancel.load(Ordering::SeqCst)))
}

fn friendly(raw: &str) -> String {
    let lower = raw.to_lowercase();
    if lower.contains("401") || lower.contains("authentication") || lower.contains("invalid x-api-key") {
        "The Anthropic API key was rejected.".into()
    } else if lower.contains("429") || lower.contains("rate limit") {
        "Rate limited by the model provider. Try again in a moment.".into()
    } else if lower.contains("credit balance") {
        "The Anthropic account is out of credit.".into()
    } else {
        format!("The model request failed: {raw}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mantis_core::Board;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;

    /// Serves canned Messages API replies and records each request body.
    fn fake_api(replies: Vec<Value>) -> (String, Arc<Mutex<Vec<Value>>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1/", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            for reply in replies {
                let Ok((mut sock, _)) = listener.accept() else { return };
                let mut reader = BufReader::new(sock.try_clone().unwrap());
                let mut len = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0u8; len];
                reader.read_exact(&mut body).unwrap();
                log.lock().unwrap().push(serde_json::from_slice(&body).unwrap());
                let text = reply.to_string();
                write!(sock, "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}", text.len()).unwrap();
            }
        });
        (url, seen)
    }

    fn reply(content: Value, stop: &str) -> Value {
        json!({
            "id": "msg_1", "type": "message", "role": "assistant", "model": "claude-opus-5-5", "content": content,
            "stop_reason": stop, "stop_sequence": null,
            "usage": {
                "cache_creation": {"ephemeral_1h_input_tokens": 0, "ephemeral_5m_input_tokens": 0},
                "cache_creation_input_tokens": 0, "cache_read_input_tokens": 0, "input_tokens": 10, "output_tokens": 10,
                "server_tool_use": {"web_search_requests": 0}, "service_tier": "standard"
            }
        })
    }

    fn tool_use(id: &str, name: &str, input: Value) -> Value {
        json!({"type": "tool_use", "id": id, "name": name, "input": input})
    }

    #[test]
    fn builds_routes_and_checks_a_board_through_tools() {
        let (url, seen) = fake_api(vec![
            reply(
                json!([
                    {"type": "thinking", "thinking": "", "signature": "sig-abc"},
                    tool_use("t1", "add_block", json!({"kind": "usb_c_power", "x_mm": 17.0, "y_mm": 3.65, "why": "power"})),
                    tool_use("t2", "add_block", json!({"kind": "ldo_3v3", "x_mm": 17.0, "y_mm": 15.5, "why": "rail"})),
                    tool_use("t3", "add_block", json!({"kind": "nope", "x_mm": 1.0, "y_mm": 1.0, "why": "bad"})),
                ]),
                "tool_use",
            ),
            reply(json!([tool_use("t4", "autoroute", json!({})), tool_use("t5", "run_checks", json!({}))]), "tool_use"),
            reply(json!([{"type": "text", "text": "Done."}]), "end_turn"),
        ]);
        let session = Arc::new(Mutex::new(Session::new(Board::new("t", 34.0, 50.0), None)));
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        let mut agent = Agent::new(ModelChoice::default(), "test-key".into()).with_base_url(&url);
        agent.run_turn("make a 3.3 V supply", &session, Arc::new(move |e| sink.lock().unwrap().push(e))).unwrap();

        let s = session.lock().unwrap();
        assert_eq!(s.board.blocks.len(), 2);
        assert!(!s.board.tracks.is_empty());
        let events = events.lock().unwrap();
        assert!(events.contains(&AgentEvent::Text("Done.".into())));
        assert_eq!(events.last(), Some(&AgentEvent::Done));
        assert!(events.iter().any(|e| matches!(e, AgentEvent::ToolDone { name, ok: false, .. } if name == "add_block")));
        assert_eq!(events.iter().filter(|e| matches!(e, AgentEvent::ToolDone { ok: true, .. })).count(), 4);

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 3);
        assert_eq!(seen[0]["model"], "claude-opus-5-5");
        assert_eq!(seen[0]["thinking"]["type"], "adaptive");
        assert_eq!(seen[0]["output_config"]["effort"], "high");
        assert_eq!(seen[0]["tools"].as_array().unwrap().len(), tools::definitions().len());
        // The thinking block goes back with its signature on the follow-up request.
        let sent = seen[1]["messages"].to_string();
        assert!(sent.contains("sig-abc"), "{sent}");
        assert!(sent.contains("unknown block kind nope"), "{sent}");
        assert_eq!(agent.turns(), 1);
    }

    #[test]
    fn a_second_turn_carries_the_first() {
        let (url, seen) = fake_api(vec![reply(json!([{"type": "text", "text": "Hello."}]), "end_turn"), reply(json!([{"type": "text", "text": "Again."}]), "end_turn")]);
        let session = Arc::new(Mutex::new(Session::new(Board::new("t", 34.0, 50.0), None)));
        let mut agent = Agent::new(ModelChoice::default(), "test-key".into()).with_base_url(&url);
        agent.run_turn("one", &session, Arc::new(|_| {})).unwrap();
        agent.run_turn("two", &session, Arc::new(|_| {})).unwrap();
        let seen = seen.lock().unwrap();
        let second = seen[1]["messages"].as_array().unwrap();
        assert_eq!(second.len(), 3);
        assert_eq!(second[2]["content"], "two");
    }

    #[test]
    fn stopping_keeps_the_work_so_far() {
        let (url, seen) = fake_api(vec![
            reply(json!([tool_use("t1", "set_board", json!({"name": "Renamed"}))]), "tool_use"),
            reply(json!([{"type": "text", "text": "Carrying on."}]), "end_turn"),
        ]);
        let session = Arc::new(Mutex::new(Session::new(Board::new("t", 34.0, 50.0), None)));
        let stop = Arc::new(AtomicBool::new(false));
        let mut agent = Agent::new(ModelChoice::default(), "test-key".into()).with_base_url(&url).with_cancel(stop.clone());
        let flag = stop.clone();
        let err = agent
            .run_turn("rename it", &session, Arc::new(move |e| {
                if matches!(e, AgentEvent::ToolDone { .. }) {
                    flag.store(true, Ordering::SeqCst);
                }
            }))
            .unwrap_err();
        assert!(err.to_string().starts_with("Stopped"), "{err}");
        assert_eq!(session.lock().unwrap().board.name, "Renamed");
        assert_eq!(seen.lock().unwrap().len(), 1);

        // The next turn starts from the stopped one, tool call and result included.
        agent.run_turn("continue", &session, Arc::new(|_| {})).unwrap();
        let seen = seen.lock().unwrap();
        let sent = seen[1]["messages"].to_string();
        assert!(sent.contains("rename it") && sent.contains("set_board") && sent.contains("continue"), "{sent}");
    }

    #[test]
    fn tool_definitions_are_well_formed() {
        for t in tools::definitions() {
            assert!(t["name"].is_string() && t["description"].as_str().unwrap().len() > 20);
            assert_eq!(t["input_schema"]["type"], "object");
            assert_eq!(t["input_schema"]["additionalProperties"], false);
        }
    }
}
