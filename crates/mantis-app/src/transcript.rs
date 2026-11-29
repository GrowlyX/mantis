//! A conversation as the chat draws it: what was asked, and each reply as the
//! stretches of working (thoughts and tool calls) and the text between them.
//!
//! The agent reports a turn as a stream of small events. [`Chat::apply`] folds
//! them into this shape as they arrive, so the view only ever draws what is here.

use mantis_agent::AgentEvent;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum CallState {
    Running,
    Ok,
    Failed,
    /// The turn ended before the call did.
    Stopped,
}

/// One tool call.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Call {
    pub name: String,
    pub input: Option<Value>,
    pub state: CallState,
    /// A few words on what it came to: "12 nets", "0 errors, 1 warnings".
    pub summary: String,
    /// What it returned, as text.
    pub detail: String,
    /// Whether its row is expanded.
    #[serde(skip)]
    pub open: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Step {
    Thought(String),
    Tools(Vec<Call>),
}

/// A stretch of working: everything the model thought and did before it next spoke.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Working {
    pub steps: Vec<Step>,
    /// How long the model spent thinking in this stretch.
    pub thinking_ms: u64,
    #[serde(skip)]
    pub open: bool,
    /// Set while a thought is being written.
    #[serde(skip)]
    thinking_since: Option<Instant>,
}

impl PartialEq for Working {
    fn eq(&self, other: &Self) -> bool {
        self.steps == other.steps
    }
}

impl Working {
    /// A stretch that is over: these steps, and how long was spent thinking in it.
    pub fn of(steps: Vec<Step>, thinking_ms: u64) -> Working {
        Working { steps, thinking_ms, ..Default::default() }
    }

    /// Thinking time so far, counting a thought still being written.
    pub fn thought_ms(&self) -> u64 {
        self.thinking_ms + self.thinking_since.map_or(0, |t| t.elapsed().as_millis() as u64)
    }

    /// True while a thought is arriving.
    pub fn thinking(&self) -> bool {
        self.thinking_since.is_some()
    }

    fn settle(&mut self) {
        if let Some(since) = self.thinking_since.take() {
            self.thinking_ms += since.elapsed().as_millis() as u64;
        }
    }

    /// The thought being written, or the last one written.
    pub fn newest_thought(&self) -> Option<&str> {
        self.steps.iter().rev().find_map(|s| match s {
            Step::Thought(t) if !t.trim().is_empty() => Some(t.trim()),
            _ => None,
        })
    }

    pub fn calls(&self) -> impl Iterator<Item = &Call> {
        self.steps.iter().flat_map(|s| match s {
            Step::Tools(calls) => calls.as_slice(),
            Step::Thought(_) => &[],
        })
    }

    fn calls_mut(&mut self) -> impl Iterator<Item = &mut Call> {
        self.steps.iter_mut().flat_map(|s| match s {
            Step::Tools(calls) => calls.as_mut_slice(),
            Step::Thought(_) => &mut [],
        })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Part {
    Working(Working),
    Text(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Turn {
    User(String),
    Assistant {
        parts: Vec<Part>,
        /// Why the turn ended early, if it did.
        error: Option<String>,
    },
    /// A PCBWay package was written.
    Exported { dir: PathBuf, zip: PathBuf, files: usize },
    /// The order page a package was uploaded to.
    Link(String),
    /// Everything above here was replaced, for the agent, by this summary of it.
    Compacted {
        summary: String,
        /// Whether the summary is unfolded.
        #[serde(skip)]
        open: bool,
    },
}

#[derive(Default, Serialize, Deserialize)]
pub struct Chat {
    pub turns: Vec<Turn>,
    /// A turn is running.
    #[serde(skip)]
    pub busy: bool,
    /// Something arrived while another project was open.
    #[serde(skip)]
    pub unseen: bool,
    /// Messages written while a turn ran, waiting for it to end. Each becomes a turn of its own.
    #[serde(skip)]
    pub queue: Vec<String>,
    /// Messages handed to the running turn, which the model reads at its next step.
    #[serde(skip)]
    pub steering: Vec<String>,
    /// The conversation is being summarized.
    #[serde(skip)]
    pub compacting: bool,
    /// The last turn was stopped by hand, so what is queued waits to be sent by hand too.
    #[serde(skip)]
    pub stopped: bool,
}

impl Chat {
    /// The conversation an earlier build saved in a project folder, or an empty one.
    pub fn load(project: &Path) -> Chat {
        std::fs::read_to_string(project.join("chat.json")).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
    }

    #[cfg(test)]
    pub fn save(&self, project: &Path) -> anyhow::Result<()> {
        if self.turns.is_empty() && !project.join("chat.json").exists() {
            return Ok(());
        }
        std::fs::write(project.join("chat.json"), serde_json::to_string(self)?)?;
        Ok(())
    }

    /// What was said, for an agent that picks the conversation up again: each
    /// question and the text of each answer, without the working behind it.
    pub fn spoken(&self) -> Vec<(bool, String)> {
        self.turns
            .iter()
            // After a summary, the agent starts from it; what came before is in it.
            .skip(self.turns.iter().rposition(|t| matches!(t, Turn::Compacted { .. })).unwrap_or(0))
            .filter_map(|turn| match turn {
                Turn::Compacted { summary, .. } => Some((true, format!("[The conversation up to here was summarized to save room. The summary:]\n\n{summary}"))),
                Turn::User(text) => Some((true, text.clone())),
                Turn::Assistant { parts, .. } => {
                    let said: Vec<&str> = parts.iter().filter_map(|p| if let Part::Text(t) = p { Some(t.trim()) } else { None }).filter(|t| !t.is_empty()).collect();
                    Some((false, said.join("\n\n"))).filter(|(_, text)| !text.is_empty())
                }
                _ => None,
            })
            .collect()
    }

    /// The reply being written: the last turn, made a reply if it is not one.
    fn reply(&mut self) -> &mut Vec<Part> {
        if !matches!(self.turns.last(), Some(Turn::Assistant { .. })) {
            self.turns.push(Turn::Assistant { parts: Vec::new(), error: None });
        }
        match self.turns.last_mut() {
            Some(Turn::Assistant { parts, .. }) => parts,
            _ => unreachable!("a reply was just pushed"),
        }
    }

    /// The stretch of working at the end of the reply, started if the reply last spoke.
    fn working(&mut self) -> &mut Working {
        let parts = self.reply();
        if !matches!(parts.last(), Some(Part::Working(_))) {
            parts.push(Part::Working(Working::default()));
        }
        match parts.last_mut() {
            Some(Part::Working(w)) => w,
            _ => unreachable!("a stretch of working was just pushed"),
        }
    }

    fn settle_thinking(&mut self) {
        if let Some(Turn::Assistant { parts, .. }) = self.turns.last_mut()
            && let Some(Part::Working(w)) = parts.last_mut()
        {
            w.settle();
        }
    }

    /// The first call in the reply that `pick` accepts, oldest first.
    fn call_mut(&mut self, pick: impl Fn(&Call) -> bool) -> Option<&mut Call> {
        let Some(Turn::Assistant { parts, .. }) = self.turns.last_mut() else { return None };
        parts.iter_mut().filter_map(|p| if let Part::Working(w) = p { Some(w) } else { None }).flat_map(Working::calls_mut).find(|c| pick(c))
    }

    fn start_call(&mut self, name: String, input: Option<Value>) {
        self.settle_thinking();
        let call = Call { name, input, state: CallState::Running, summary: String::new(), detail: String::new(), open: false };
        let working = self.working();
        match working.steps.last_mut() {
            Some(Step::Tools(calls)) => calls.push(call),
            _ => working.steps.push(Step::Tools(vec![call])),
        }
    }

    /// Take one event of a running turn.
    pub fn apply(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::Text(text) => {
                self.settle_thinking();
                let parts = self.reply();
                match parts.last_mut() {
                    Some(Part::Text(so_far)) => so_far.push_str(&text),
                    // Space before the first word is not a reply yet.
                    _ if text.trim().is_empty() => {}
                    _ => parts.push(Part::Text(text.trim_start().to_string())),
                }
            }
            AgentEvent::Thinking(text) => {
                let working = self.working();
                working.thinking_since.get_or_insert_with(Instant::now);
                match working.steps.last_mut() {
                    Some(Step::Thought(so_far)) => so_far.push_str(&text),
                    _ => working.steps.push(Step::Thought(text)),
                }
            }
            AgentEvent::ToolStart { name, .. } => self.start_call(name, None),
            AgentEvent::ToolInput { name, input } => match self.call_mut(|c| c.name == name && c.state == CallState::Running && c.input.is_none()) {
                Some(call) => call.input = Some(input),
                None => self.start_call(name, Some(input)),
            },
            AgentEvent::ToolDone { name, ok, summary, detail } => {
                let state = if ok { CallState::Ok } else { CallState::Failed };
                // Calls run in the order they were written, so the oldest one running is this one.
                match self.call_mut(|c| c.name == name && c.state == CallState::Running) {
                    Some(call) => (call.state, call.summary, call.detail) = (state, summary, detail),
                    None => {
                        self.start_call(name.clone(), None);
                        if let Some(call) = self.call_mut(|c| c.name == name && c.state == CallState::Running) {
                            (call.state, call.summary, call.detail) = (state, summary, detail);
                        }
                    }
                }
            }
            AgentEvent::Error(message) => {
                self.reply();
                if let Some(Turn::Assistant { error, .. }) = self.turns.last_mut() {
                    *error = Some(message);
                }
            }
            AgentEvent::Steered(text) => {
                // What was said mid-turn takes its place in the conversation where the model read it.
                self.settle_thinking();
                if let Some(at) = self.steering.iter().position(|waiting| *waiting == text) {
                    self.steering.remove(at);
                }
                self.turns.push(Turn::User(text));
            }
            AgentEvent::Compacting => self.compacting = true,
            AgentEvent::Compacted { summary } => {
                self.compacting = false;
                // The summary stands for everything before the message that is being answered.
                let at = match self.turns.last() {
                    Some(Turn::User(_)) if self.busy => self.turns.len() - 1,
                    _ => self.turns.len(),
                };
                self.turns.insert(at, Turn::Compacted { summary, open: false });
            }
            AgentEvent::BoardChanged | AgentEvent::Done => {}
        }
    }

    /// The turn is over: nothing in it is still thinking or running.
    pub fn finish(&mut self) {
        self.busy = false;
        self.compacting = false;
        self.settle_thinking();
        for turn in &mut self.turns {
            if let Turn::Assistant { parts, .. } = turn {
                for part in parts {
                    if let Part::Working(w) = part {
                        w.settle();
                        for call in w.calls_mut().filter(|c| c.state == CallState::Running) {
                            call.state = CallState::Stopped;
                        }
                    }
                }
            }
        }
    }

    /// The reply in progress, if the last turn is one.
    fn last_reply(&self) -> Option<&[Part]> {
        match self.turns.last() {
            Some(Turn::Assistant { parts, .. }) => Some(parts),
            _ => None,
        }
    }

    /// What the newest turn is doing, in a few words.
    pub fn activity(&self) -> String {
        if self.compacting {
            return "Summarizing the conversation".into();
        }
        let Some(parts) = self.last_reply() else { return "Thinking…".into() };
        let running = parts.iter().filter_map(|p| if let Part::Working(w) = p { Some(w) } else { None }).flat_map(Working::calls).find(|c| c.state == CallState::Running);
        match (running, parts.last()) {
            (Some(call), _) => words(&call.name).0.to_string(),
            (None, Some(Part::Text(_))) => "Writing the answer".into(),
            _ => "Thinking…".into(),
        }
    }
}

/// What a tool is called while it runs, once it has run, and as a plain name.
fn words(name: &str) -> (&'static str, &'static str, &'static str) {
    match name {
        "get_board" => ("Reading the board", "Read the board", "Read board"),
        "list_blocks" => ("Listing blocks", "Listed blocks", "List blocks"),
        "search_parts" => ("Searching parts", "Searched parts", "Search"),
        "get_part" => ("Opening the part", "Read part", "Read part"),
        "add_part" => ("Adding a part", "Added part", "Add part"),
        "connect" | "connect_pin" => ("Connecting", "Connected", "Connect"),
        "remove_component" => ("Removing a part", "Removed part", "Remove"),
        "read_datasheet" => ("Reading the datasheet", "Read datasheet", "Datasheet"),
        "add_mechanical" => ("Adding an item", "Added item", "Add item"),
        "add_mount_hole" => ("Adding a hole", "Added hole", "Add hole"),
        "cad" => ("Modelling", "Modelled", "CAD"),
        "add_wire" => ("Adding a wire", "Added wire", "Add wire"),
        "remove_wire" => ("Removing a wire", "Removed wire", "Remove wire"),
        "remove_mount_hole" => ("Removing a hole", "Removed hole", "Remove hole"),
        "remove_mechanical" => ("Removing an item", "Removed item", "Remove item"),
        "set_pin_role" => ("Setting a pin role", "Set pin role", "Pin role"),
        "auto_place" => ("Placing parts", "Placed parts", "Place"),
        "add_block" => ("Adding a block", "Added block", "Add block"),
        "remove_block" => ("Removing a block", "Removed block", "Remove block"),
        "move_component" => ("Moving a part", "Moved part", "Move"),
        "set_board" => ("Updating the board", "Updated the board", "Board"),
        "set_intent" => ("Noting the intent", "Noted the intent", "Intent"),
        "inspect" => ("Inspecting", "Inspected", "Inspect"),
        "autoroute" => ("Routing", "Routed", "Route"),
        "run_checks" => ("Running the checks", "Ran the checks", "Check"),
        "waive_check" => ("Waiving a check", "Waived check", "Waive"),
        "quote" => ("Pricing the parts", "Priced the parts", "Quote"),
        "refresh_prices" => ("Refreshing prices", "Refreshed prices", "Prices"),
        "export_pcbway" => ("Exporting", "Exported", "Export"),
        "undo" => ("Undoing", "Undid the last change", "Undo"),
        "web_search" => ("Searching the web", "Searched the web", "Web search"),
        "read_url" => ("Reading the page", "Read the page", "Read page"),
        "read_pages" => ("Looking at the pages", "Looked at the pages", "Pages"),
        _ => ("Working", "Done", "Tool"),
    }
}

impl Call {
    /// The row's label for the state the call is in.
    pub fn label(&self) -> String {
        let (running, done, plain) = words(&self.name);
        match self.state {
            CallState::Running => running.to_string(),
            CallState::Ok => done.to_string(),
            CallState::Failed => format!("{plain} failed"),
            CallState::Stopped => "Stopped before this finished".to_string(),
        }
    }

    /// What the call was about, for the chip beside its label: its main argument, else what it came to.
    pub fn chip(&self) -> String {
        if self.state == CallState::Stopped {
            return String::new();
        }
        let argument = self.input.as_ref().and_then(|input| ["query", "part", "target", "refdes", "name", "net", "kind", "id"].iter().find_map(|key| input.get(key)?.as_str())).unwrap_or_default();
        match (argument.is_empty(), self.summary.is_empty() || self.state == CallState::Failed) {
            (false, true) => argument.to_string(),
            (false, false) if !self.summary.contains(argument) => format!("{argument} · {}", self.summary),
            (_, false) => self.summary.clone(),
            (true, true) => String::new(),
        }
    }

    /// The lines shown when the row is opened.
    pub fn lines(&self) -> Vec<String> {
        const MOST: usize = 8;
        let all: Vec<&str> = self.detail.lines().filter(|l| !l.trim().is_empty()).collect();
        let mut lines: Vec<String> = all.iter().take(MOST).map(|l| l.to_string()).collect();
        if all.len() > MOST {
            lines.push("…".into());
        }
        lines
    }
}

/// The icon that stands for a tool in the transcript.
pub fn tool_icon(name: &str) -> &'static str {
    match name {
        "cad" => "cube",
        "autoroute" | "connect" | "connect_pin" => "route",
        "run_checks" | "waive_check" => "list-check",
        "search_parts" => "search",
        "get_part" | "inspect" | "get_board" | "list_blocks" => "file-search",
        "read_datasheet" => "file-text",
        "add_part" | "add_block" | "add_mechanical" | "add_mount_hole" | "add_wire" => "plus",
        "remove_component" | "remove_block" | "remove_mechanical" | "remove_mount_hole" | "remove_wire" => "trash",
        "move_component" | "auto_place" => "hand-move",
        "export_pcbway" => "file-export",
        "undo" => "arrow-back-up",
        _ => "cpu",
    }
}

// The label of a stretch of thinking ------------------------------------------------

const GIST_CHARS: usize = 120;
const MIN_SENTENCE_CHARS: usize = 25;
/// How much of a long thought the peek under the label keeps, and how far it jumps when it moves on.
const PEEK_WINDOW_CHARS: usize = 2000;
const PEEK_STRIDE_CHARS: usize = 1000;

/// A thought on one line, without the marks of emphasis.
fn one_line(text: &str) -> String {
    text.replace("**", "").replace('`', "").split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The thought's own heading, when its first line is nothing but bold text.
fn heading(text: &str) -> Option<&str> {
    let first = text.lines().next()?.trim();
    let inner = first.strip_prefix("**")?.strip_suffix("**")?;
    Some(inner.trim()).filter(|h| !h.is_empty() && !h.contains("**"))
}

fn first_sentence(text: &str) -> String {
    let paragraph = text.split("\n\n").next().unwrap_or(text);
    let line = one_line(paragraph);
    let chars: Vec<(usize, char)> = line.char_indices().collect();
    for (n, (at, c)) in chars.iter().enumerate() {
        if !matches!(c, '.' | '!' | '?' | '…') {
            continue;
        }
        // A stop ends a sentence when the text ends there or a new sentence starts after it.
        let rest = &line[at + c.len_utf8()..];
        let after = rest.trim_start();
        let ends = after.is_empty() || (rest.len() > after.len() && after.chars().next().is_some_and(|x| x.is_uppercase() || x.is_ascii_digit() || matches!(x, '"' | '\'' | '“' | '‘')));
        if ends && n + 1 >= MIN_SENTENCE_CHARS {
            return line[..at + c.len_utf8()].to_string();
        }
    }
    line
}

/// What stands for a thought while it is being written: a short gist beside
/// the spark, and the rest of it underneath.
pub fn label_of_thought(thought: &str) -> (Option<String>, Option<String>) {
    let line = one_line(thought);
    let lead = one_line(&heading(thought).map(str::to_string).unwrap_or_else(|| first_sentence(thought)));
    let (gist, shown) = if lead.chars().count() <= GIST_CHARS {
        (lead.clone(), lead.len())
    } else {
        let cut: String = lead.chars().take(GIST_CHARS).collect();
        let kept = cut.rfind(' ').map_or(cut.as_str(), |at| &cut[..at]).to_string();
        (format!("{kept}…"), kept.len())
    };
    let from = if line.starts_with(gist.trim_end_matches('…')) { shown } else { 0 };
    // Only the newest part of a very long thought is kept, moving on a stride at a time.
    let excess = line.len().saturating_sub(from + PEEK_WINDOW_CHARS);
    let mut start = (from + excess.div_ceil(PEEK_STRIDE_CHARS) * PEEK_STRIDE_CHARS).min(line.len());
    while !line.is_char_boundary(start) {
        start += 1;
    }
    let mid_word = start > 0 && start < line.len() && !line[..start].ends_with(' ') && !line[start..].starts_with(' ');
    let rest = if mid_word { line[start..].split_once(' ').map_or("", |(_, r)| r) } else { &line[start..] }.trim();
    let peek = Some(rest).filter(|r| !r.is_empty()).map(|r| if start > from { format!("…{r}") } else { r.to_string() });
    (Some(gist).filter(|g| !g.is_empty()), peek)
}

/// "12s", "1m 4s": how long a stretch of thinking took. Nothing under a second.
pub fn thinking_time(ms: u64) -> Option<String> {
    let total = ms / 1000;
    match (total / 60, total % 60) {
        (0, 0) => None,
        (0, s) => Some(format!("{s}s")),
        (m, s) => Some(format!("{m}m {s}s")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn done(name: &str, ok: bool, summary: &str) -> AgentEvent {
        AgentEvent::ToolDone { name: name.into(), ok, summary: summary.into(), detail: format!("{name} detail") }
    }

    fn parts(chat: &Chat) -> &[Part] {
        chat.last_reply().expect("a reply")
    }

    #[test]
    fn a_stream_folds_into_working_then_text() {
        let mut chat = Chat { turns: vec![Turn::User("make a supply".into())], busy: true, ..Default::default() };
        assert_eq!(chat.activity(), "Thinking…");
        for event in [
            AgentEvent::Thinking("A supply needs ".into()),
            AgentEvent::Thinking("an input.".into()),
            AgentEvent::ToolStart { id: "t1".into(), name: "add_block".into() },
            AgentEvent::ToolStart { id: "t2".into(), name: "add_block".into() },
        ] {
            chat.apply(event);
        }
        assert_eq!(chat.activity(), "Adding a block");
        // The calls run in order: each takes its arguments, then its result.
        chat.apply(AgentEvent::ToolInput { name: "add_block".into(), input: json!({"kind": "usb_c_power"}) });
        chat.apply(done("add_block", true, "J1, R1"));
        chat.apply(AgentEvent::ToolInput { name: "add_block".into(), input: json!({"kind": "nope"}) });
        chat.apply(done("add_block", false, "unknown block kind nope"));
        chat.apply(AgentEvent::Thinking("Now route.".into()));
        chat.apply(AgentEvent::ToolStart { id: "t3".into(), name: "autoroute".into() });
        chat.apply(AgentEvent::Text("\n\n".into()));
        chat.apply(AgentEvent::Text("Done: ".into()));
        chat.apply(AgentEvent::Text("two rails.".into()));

        let [Part::Working(w), Part::Text(text)] = parts(&chat) else { panic!("{:?}", parts(&chat)) };
        assert_eq!(text, "Done: two rails.");
        let [Step::Thought(first), Step::Tools(calls), Step::Thought(second), Step::Tools(route)] = w.steps.as_slice() else { panic!("{:?}", w.steps) };
        assert_eq!((first.as_str(), second.as_str()), ("A supply needs an input.", "Now route."));
        assert_eq!(calls.iter().map(|c| (c.state, c.chip())).collect::<Vec<_>>(), [(CallState::Ok, "usb_c_power · J1, R1".to_string()), (CallState::Failed, "nope".to_string())]);
        assert_eq!((calls[0].label(), calls[1].label()), ("Added block".to_string(), "Add block failed".to_string()));
        assert_eq!(route[0].state, CallState::Running);
        assert_eq!(chat.activity(), "Routing");

        // Ending the turn leaves nothing spinning.
        chat.finish();
        let [Part::Working(w), _] = parts(&chat) else { panic!() };
        assert_eq!(w.calls().last().map(|c| (c.state, c.label())), Some((CallState::Stopped, "Stopped before this finished".into())));
        assert!(!w.thinking() && !chat.busy);
    }

    #[test]
    fn text_between_two_stretches_of_working_keeps_them_apart() {
        let mut chat = Chat::default();
        chat.apply(AgentEvent::ToolStart { id: "a".into(), name: "get_board".into() });
        chat.apply(done("get_board", true, ""));
        chat.apply(AgentEvent::Text("Looking at U2.".into()));
        chat.apply(AgentEvent::ToolStart { id: "b".into(), name: "inspect".into() });
        assert!(matches!(parts(&chat), [Part::Working(_), Part::Text(_), Part::Working(_)]));
    }

    #[test]
    fn what_is_said_mid_turn_and_a_summary_take_their_places() {
        let mut chat = Chat { turns: vec![Turn::User("first".into())], busy: true, ..Default::default() };
        chat.apply(AgentEvent::Text("Working on it.".into()));
        chat.steering.push("make it blue".into());
        chat.apply(AgentEvent::ToolStart { id: "a".into(), name: "cad".into() });
        chat.apply(done("cad", true, "case"));
        chat.apply(AgentEvent::Steered("make it blue".into()));
        chat.apply(AgentEvent::Text("Blue it is.".into()));
        // The steered message sits between the two replies, and is no longer waiting.
        assert!(matches!(chat.turns.as_slice(), [Turn::User(_), Turn::Assistant { .. }, Turn::User(said), Turn::Assistant { .. }] if said == "make it blue"));
        assert!(chat.steering.is_empty());
        chat.finish();

        // A summary made as the next turn starts goes above the message being answered.
        chat.turns.push(Turn::User("second".into()));
        chat.busy = true;
        chat.apply(AgentEvent::Compacting);
        assert_eq!(chat.activity(), "Summarizing the conversation");
        chat.apply(AgentEvent::Compacted { summary: "A blue case was made.".into() });
        chat.apply(AgentEvent::Text("Done.".into()));
        assert!(matches!(&chat.turns[4], Turn::Compacted { .. }) && matches!(&chat.turns[5], Turn::User(t) if t == "second"));
        // An agent picking this up starts from the summary.
        let spoken = chat.spoken();
        assert!(spoken[0].0 && spoken[0].1.contains("A blue case was made."));
        assert_eq!(spoken[1..], [(true, "second".to_string()), (false, "Done.".to_string())]);
    }

    #[test]
    fn a_conversation_survives_being_saved() {
        let dir = std::env::temp_dir().join(format!("mantis-chat-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut chat = Chat { turns: vec![Turn::User("hello".into())], ..Default::default() };
        chat.apply(AgentEvent::Thinking("Greeting.".into()));
        chat.apply(AgentEvent::ToolInput { name: "get_board".into(), input: json!({}) });
        chat.apply(done("get_board", true, ""));
        chat.apply(AgentEvent::Text("Hi.".into()));
        chat.apply(AgentEvent::Error("connection reset".into()));
        chat.turns.push(Turn::Link("https://example.com".into()));
        chat.finish();
        chat.save(&dir).unwrap();
        let back = Chat::load(&dir);
        assert_eq!(back.turns, chat.turns);
        assert_eq!(back.spoken(), [(true, "hello".to_string()), (false, "Hi.".to_string())]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_thought_is_labelled_by_its_heading_or_first_sentence() {
        let (gist, peek) = label_of_thought("**Choosing the regulator**\n\nThe AP2112K fits. It needs 1 µF on each side.");
        assert_eq!(gist.as_deref(), Some("Choosing the regulator"));
        assert_eq!(peek.as_deref(), Some("The AP2112K fits. It needs 1 µF on each side."));
        let (gist, peek) = label_of_thought("The board needs a 3.3 V rail from USB. I will use the LDO block.");
        assert_eq!(gist.as_deref(), Some("The board needs a 3.3 V rail from USB."));
        assert_eq!(peek.as_deref(), Some("I will use the LDO block."));
        // A short lead is not cut at an early full stop such as "3.3".
        assert_eq!(label_of_thought("Use 3.3 V.").0.as_deref(), Some("Use 3.3 V."));
        let long = "word ".repeat(60);
        let (gist, _) = label_of_thought(&long);
        assert!(gist.as_ref().is_some_and(|g| g.ends_with('…') && g.chars().count() <= GIST_CHARS + 1), "{gist:?}");
        assert_eq!(label_of_thought("  "), (None, None));
    }

    #[test]
    fn thinking_time_reads_as_a_duration() {
        assert_eq!(thinking_time(900), None);
        assert_eq!(thinking_time(12_400).as_deref(), Some("12s"));
        assert_eq!(thinking_time(64_000).as_deref(), Some("1m 4s"));
    }
}
