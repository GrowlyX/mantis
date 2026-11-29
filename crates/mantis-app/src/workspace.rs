//! The main window: projects down the left, the conversation in the middle,
//! the live board on the right.

use crate::projects;
use crate::store::Store;
use crate::transcript::{Call, Chat, Part, Step, Turn, Working};
use crate::viewport::Viewport;
use futures::StreamExt;
use gpui::{
    App, ClickEvent, Context, Entity, FocusHandle, Focusable, Hsla, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Rgba, ScrollDelta, ScrollWheelEvent, Subscription,
    Window, actions, prelude::*, px,
};
use mantis_agent::{Agent, AgentEvent, Published, Session, Snapshot, Steering};
use mantis_core::board::Layer;
use mantis_core::check::{Severity, TIERS};
use mantis_core::geom::to_mm;
use mantis_core::{Board, route};
use mantis_fab::{ExportOptions, bom, export_pcbway, pricing};
use mantis_render::{CaseView, Pick, ViewMode};
use mantis_store::{ChatInfo, FileInfo, Memory, Project, TraceEvent};
use mantis_ui::{Changed, MessageScrollerHandle, Mode, Submitted, TextInput, Textarea, Toast, tween};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

mod browser;
mod edit;
mod explorer;
mod form;
mod markdown;
mod panel;
mod panes;
mod picker;
mod shell;
mod sidebar;
mod stage;
mod thread;
mod ui;

use panes::{Pane, Part as Column};
use picker::{ChatAgent, Choice, Picker};

/// The band across the top of the window. It holds the window's own buttons, the sidebar's
/// control and the logo, then each column's title, and it is what the window is dragged by.
const BAND: f32 = 48.;
/// Where the window's close, minimise and zoom buttons are put, and how much room they take.
pub const LIGHTS_X: f32 = 20.;
pub const LIGHTS_Y: f32 = 16.;
const LIGHTS_WIDTH: f32 = 52.;

actions!(mantis, [Undo, Quit, DeleteSelection, RotateSelection, Deselect, NudgeLeft, NudgeRight, NudgeUp, NudgeDown]);

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Checks,
    Parts,
    /// The CAD program's parameters.
    Model,
    /// The project's workspace files.
    Files,
    /// What the agent has noted.
    Memory,
    /// The parametric design: its browser and inspector.
    Design,
}

struct Drag {
    last: Point<Pixels>,
    moved: bool,
    pan: bool,
    /// Set while a wire is being pulled: the height its held point is moved at.
    wire: Option<f32>,
    /// Set while a part, item or hole is being moved.
    grab: Option<edit::Grab>,
}

/// A project that has been opened this run: its design. One stays loaded when another is
/// opened, so a turn can finish in the background.
#[derive(Clone)]
struct Loaded {
    session: Arc<Mutex<Session>>,
    /// The design as the session last published it, which is what the interface reads.
    published: Published,
}

/// A conversation that has been opened this run, and the agent that speaks in it. Every
/// conversation of a project works on that project's one design.
#[derive(Clone)]
struct Talk {
    project: String,
    agent: Arc<Mutex<Option<Agent>>>,
    /// Set to end the running turn.
    stop: Arc<AtomicBool>,
    /// The way to speak to the running turn.
    steering: Steering,
}

impl Talk {
    /// The agent itself is made when the conversation first runs, on the model chosen for it.
    fn new(project: &str) -> Talk {
        Talk { project: project.to_string(), agent: Arc::new(Mutex::new(None)), stop: Arc::new(AtomicBool::new(false)), steering: Steering::default() }
    }
}

/// What the window opens on: a project, its design, one of its conversations, and the list
/// of every project and conversation.
pub struct First {
    pub project: Project,
    pub board: Board,
    pub chat: ChatInfo,
    pub turns: Chat,
    pub projects: Vec<Project>,
    pub chats: Vec<ChatInfo>,
}

/// A name being edited in the sidebar.
#[derive(Clone, PartialEq)]
enum Naming {
    Project(String),
    Chat(String),
}

pub struct Workspace {
    /// Where everything that outlives the window is kept.
    store: Arc<Store>,
    /// The project that is open, by its id in the store, and what is loaded for it.
    project: String,
    /// The conversation that is open, which is one of the open project's.
    chat_id: String,
    /// A conversation being fetched from the store, to be opened when it arrives.
    opening: Option<String>,
    /// Counts changes made to the list here, so an answer from the store that set out before
    /// one of them does not undo it.
    list_changes: u64,
    /// The open project's workspace files and the agent's notes, as last fetched.
    files: Vec<FileInfo>,
    notes: Vec<Memory>,
    /// Taken only to change the design by hand, never to read it: a tool may hold it for
    /// seconds, and the interface reads `design` instead.
    session: Arc<Mutex<Session>>,
    published: Published,
    /// The design as last published, and what has been worked out from it in the background.
    design: Snapshot,
    derived: Option<Arc<Derived>>,
    /// The project and version being worked out now.
    deriving: Option<(String, u64)>,
    /// A gravity replay asked for before the test it shows had been run.
    wants_gravity: Option<Option<usize>>,
    /// What was last said about the selection, and for which selection of which design.
    described: RefCell<Option<Described>>,
    /// The three columns, each drawn and cached on its own.
    panes: Option<[Entity<Pane>; 3]>,
    /// Every project opened this run, the open one included.
    loaded: HashMap<String, Loaded>,
    /// Every conversation opened this run, by its id: what has been said and who says it.
    talks: HashMap<String, Talk>,
    chats: HashMap<String, Chat>,
    /// The conversation last open in each project this run.
    last_chat: HashMap<String, String>,
    /// What the sidebar lists: every project, and every project's conversations.
    projects: Vec<Project>,
    conversations: Vec<ChatInfo>,
    /// The projects whose conversations are shown under them in the sidebar.
    expanded: HashSet<String>,
    /// The dialog that starts a project or changes how one is marked.
    form: form::ProjectForm,
    /// The workspace's files as a tree.
    explorer: explorer::Explorer,
    has_key: bool,
    key_error: Option<String>,
    input: Entity<Textarea>,
    /// The field the API key is pasted into before there is one.
    key_input: Entity<TextInput>,
    search_input: Entity<TextInput>,
    rename_input: Entity<TextInput>,
    /// What each provider offers, as last asked.
    catalog: Vec<mantis_agent::models::ProviderStatus>,
    /// The model last chosen, which a conversation without a choice of its own runs on.
    choice: Choice,
    /// Each conversation's model and its session with that model's provider.
    chat_agents: HashMap<String, ChatAgent>,
    picker: Picker,
    view: Rc<RefCell<Viewport>>,
    tab: Tab,
    drag: Option<Drag>,
    scroller: MessageScrollerHandle,
    focus: FocusHandle,
    /// Takes the keyboard while the pointer is working in the board view.
    stage_focus: FocusHandle,
    /// What the right-click menu is about: whatever was under the pointer when it opened.
    menu_target: Pick,
    /// The package waiting on the answer to "Upload to PCBWay?".
    upload_zip: Option<PathBuf>,
    confirm_upload: bool,
    /// Parameter values being dragged, shown at once and applied when the dragging pauses.
    param_edits: std::collections::BTreeMap<String, f64>,
    param_generation: u64,
    /// How many background runs of the CAD program are under way.
    rebuilding: usize,
    /// The Design tab's browser and inspector.
    browser: browser::Browser,
    // The sidebar.
    sidebar_collapsed: bool,
    searching: bool,
    renaming: Option<Naming>,
    /// The project or conversation waiting on "Delete this …?".
    pending_delete: Option<Naming>,
    /// The row under the pointer, which the sliding highlight follows.
    hovered_row: Option<(sidebar::Rail, usize)>,
    last_row_top: Cell<f32>,
    sidebar_width: Cell<f32>,
    // The board panel.
    board_open: bool,
    /// The board has the whole window and the conversation is out of the way.
    board_wide: bool,
    /// The width the panel was dragged to; an even split until it is.
    board_width: Option<f32>,
    resizing: Option<shell::Resize>,
    panel_width_now: Rc<Cell<f32>>,
    /// How tall the composer is, which the transcript keeps clear under its last turn.
    dock_height: Rc<Cell<f32>>,
    /// The reply and the kind of copy last taken from it, so its button can show a tick.
    copied: Option<(usize, u8, std::time::Instant)>,
    _subs: Vec<Subscription>,
}

/// The appearance a test run asks for with `MANTIS_STATE=theme=light`, if it does.
pub fn scripted_mode() -> Option<Mode> {
    let state = std::env::var("MANTIS_STATE").unwrap_or_default();
    state.split(',').find_map(|p| match p {
        "theme=light" => Some(Mode::Light),
        "theme=dark" => Some(Mode::Dark),
        _ => None,
    })
}

/// Frames drawn and the longest any one took to build, in microseconds, for a measured run.
pub(crate) static FRAMES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) static SLOWEST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Count a frame that took this long to build.
pub(crate) fn frame_built(since: std::time::Instant) {
    FRAMES.fetch_add(1, Ordering::Relaxed);
    SLOWEST.fetch_max(since.elapsed().as_micros() as u64, Ordering::Relaxed);
}

/// What was said about a selection: for which version of the design, which wire shapes and
/// which thing, then its name, one line of detail and why it is there.
type Described = ((u64, u64, Pick), Option<(String, String, String)>);

/// What is worked out from one version of the design, off the interface's thread: the
/// checks, the gravity test behind the fastening ones, the parts to buy, and what the CAD
/// program built.
pub(crate) struct Derived {
    version: u64,
    report: mantis_core::check::Report,
    gravity: Option<Arc<mantis_sim::Report>>,
    quote: bom::Quote,
    built: Option<Arc<mantis_cad::Built>>,
    /// The parametric design, built and posed, for the Design tab.
    cad: Option<browser::CadInfo>,
}

/// A batch of a turn's events as the trace keeps them. Text and thinking that arrived in
/// pieces within the batch are kept as one event each, in the order they came.
fn traced(turn: u32, events: &[AgentEvent]) -> Vec<TraceEvent> {
    let at = mantis_store::now_ms();
    let mut out: Vec<TraceEvent> = Vec::new();
    for ev in events {
        let (kind, data) = match ev {
            AgentEvent::Text(t) => ("text", serde_json::json!(t)),
            AgentEvent::Thinking(t) => ("thinking", serde_json::json!(t)),
            AgentEvent::ToolStart { id, name } => ("tool_start", serde_json::json!({"id": id, "name": name})),
            AgentEvent::ToolInput { name, input } => ("tool_input", serde_json::json!({"name": name, "input": input})),
            AgentEvent::ToolDone { name, ok, summary, detail } => ("tool_done", serde_json::json!({"name": name, "ok": ok, "summary": summary, "detail": detail})),
            AgentEvent::Error(e) => ("error", serde_json::json!(e)),
            AgentEvent::Steered(t) => ("steered", serde_json::json!(t)),
            AgentEvent::Compacting => ("compacting", serde_json::Value::Null),
            AgentEvent::Compacted { summary } => ("compacted", serde_json::json!(summary)),
            AgentEvent::BoardChanged => ("board_changed", serde_json::Value::Null),
            AgentEvent::Done => ("done", serde_json::Value::Null),
        };
        match out.last_mut() {
            Some(last) if last.kind == kind && matches!(kind, "text" | "thinking") => {
                if let (serde_json::Value::String(so_far), serde_json::Value::String(more)) = (&mut last.data, &data) {
                    so_far.push_str(more);
                }
            }
            _ => out.push(TraceEvent { seq: 0, chat: None, turn, at, kind: kind.into(), data }),
        }
    }
    out
}

/// True for a run that only takes a picture, which must leave what is saved alone.
/// Whether any way of reaching a model is set up here: an agent program installed, or an API key.
fn any_provider() -> bool {
    mantis_agent::models::Provider::ALL.iter().any(|p| p.program().is_some()) || mantis_agent::anthropic_key().is_some()
}

fn scripted() -> bool {
    std::env::var_os("MANTIS_SNAPSHOT").is_some() || std::env::var_os("MANTIS_STATE").is_some()
}

/// Where the window's layout is remembered between runs.
fn layout_path() -> Option<PathBuf> {
    Some(mantis_agent::config_path()?.with_file_name("window.json"))
}

/// What was saved of the layout last time, under one name.
fn saved_layout(name: &str) -> Option<String> {
    let text = std::fs::read_to_string(layout_path()?).ok()?;
    let saved: serde_json::Value = serde_json::from_str(&text).ok()?;
    saved[name].as_str().map(String::from)
}

/// The project that was open last time, by its id.
pub fn last_project() -> Option<String> {
    saved_layout("project")
}

/// The conversation that was open last time, by its id.
pub fn last_chat() -> Option<String> {
    saved_layout("chat")
}

/// A colour as the three bytes the board renderer takes.
fn bytes(c: Hsla) -> [u8; 3] {
    let c = Rgba::from(c);
    [(c.r * 255.0).round() as u8, (c.g * 255.0).round() as u8, (c.b * 255.0).round() as u8]
}

/// A kit callback that acts on the workspace. Kit components report through
/// `Fn(T, &mut Window, &mut App)`; this is the bridge from that to `&mut Workspace`.
fn on<T: 'static>(cx: &Context<Workspace>, f: impl Fn(&mut Workspace, T, &mut Window, &mut Context<Workspace>) + 'static) -> impl Fn(T, &mut Window, &mut App) + 'static {
    let view = cx.entity().downgrade();
    move |value, window, cx| {
        let _ = view.update(cx, |this, cx| {
            f(this, value, window, cx);
            cx.notify();
        });
    }
}

/// The same bridge for a click.
fn click(cx: &Context<Workspace>, f: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let act = on(cx, move |this, _: (), window, cx| f(this, window, cx));
    move |_, window, cx| act((), window, cx)
}

/// And for a menu item, which reports with no value.
fn chosen(cx: &Context<Workspace>, f: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static) -> impl Fn(&mut Window, &mut App) + 'static {
    let act = on(cx, move |this, _: (), window, cx| f(this, window, cx));
    move |window, cx| act((), window, cx)
}

impl Workspace {
    /// The window on one project, already fetched from the store along with the list of them all.
    pub fn new(store: Arc<Store>, first: First, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let has_key = any_provider();
        let bare = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut input = TextInput::new(placeholder, window, cx);
                input.bare = true;
                input
            })
        };
        // One line tall until more is typed, then up to 200 points before it scrolls.
        let input = cx.new(|cx| {
            let mut input = Textarea::new("Describe a board or ask about a part", window, cx);
            input.bare = true;
            input.submit_on_enter = true;
            input.min_height = px(40.);
            input.max_height = Some(px(200.));
            input
        });
        let key_input = bare("Paste an Anthropic API key", window, cx);
        let model_query = bare("Search models", window, cx);
        let search_input = bare("Search projects", window, cx);
        let rename_input = bare("", window, cx);
        let rename_focus = rename_input.focus_handle(cx);
        let browser = browser::Browser::new(window, cx);
        let form = form::ProjectForm::new(window, cx);
        let explorer = explorer::Explorer::new(window, cx);
        let form_name = form.name.clone();
        let editor = explorer.editor.clone();
        let (naming, naming_focus) = (explorer.naming.clone(), explorer.naming.focus_handle(cx));
        let (field, field_focus) = (browser.field.clone(), browser.field.focus_handle(cx));
        let commit = browser.commit.clone();
        let subs = vec![
            cx.subscribe(&input, |this, _, ev: &Submitted, cx| this.submit(ev.0.clone(), cx)),
            // What is typed decides whether the button sends or stops.
            cx.subscribe(&input, |this, _, _: &Changed, cx| this.touch(Column::Conversation, cx)),
            cx.subscribe(&key_input, |this, _, ev: &Submitted, cx| this.save_key(ev.0.clone(), cx)),
            cx.subscribe(&search_input, |this, _, _: &Changed, cx| this.touch(Column::Rail, cx)),
            cx.subscribe(&model_query, |this, _, _: &Changed, cx| this.touch(Column::Conversation, cx)),
            cx.subscribe(&rename_input, |this, _, ev: &Submitted, cx| this.commit_rename(ev.0.clone(), cx)),
            // A value edited in the Design tab is kept on Return, or on leaving the field.
            cx.subscribe(&field, |this, _, ev: &Submitted, cx| this.submit_field(ev.0.clone(), cx)),
            cx.on_blur(&field_focus, window, |this, _, cx| {
                if this.browser.editing.is_some() {
                    let text = this.browser.field.read(cx).text().to_string();
                    this.submit_field(text, cx);
                }
            }),
            cx.subscribe(&commit, |this, _, _: &Submitted, cx| this.commit_version(cx)),
            cx.subscribe_in(&form_name, window, |this, _, _: &Submitted, window, cx| this.submit_form(window, cx)),
            cx.subscribe(&form_name, |this, _, _: &Changed, cx| this.touch(Column::Rail, cx)),
            cx.subscribe(&editor, |this, _, _: &Changed, cx| this.edited_file(cx)),
            cx.subscribe_in(&naming, window, |this, _, _: &Submitted, window, cx| this.create_file(window, cx)),
            // Leaving the new file's name without pressing Return lets it go.
            cx.on_blur(&naming_focus, window, |this, _, cx| {
                this.explorer.creating = false;
                this.touch(Column::Board, cx);
            }),
            // Leaving the name keeps it, as pressing Return does.
            cx.on_blur(&rename_focus, window, |this, _, cx| {
                let text = this.rename_input.read(cx).text().to_string();
                this.commit_rename(text, cx);
            }),
            cx.observe_window_appearance(window, |_, window, cx| {
                if scripted_mode().is_none() {
                    mantis_ui::set_mode(cx, mantis_ui::mode_for(window.appearance()));
                }
            }),
        ];
        let First { project, board, chat, turns, projects, chats: conversations } = first;
        let path = project.id;
        let session = Session::at(board, store.place(&path));
        let loaded = Loaded { published: session.published(), session: Arc::new(Mutex::new(session)) };
        let talk = Talk::new(&path);
        let mut ws = Workspace {
            store,
            project: path.clone(),
            chat_id: chat.id.clone(),
            opening: None,
            list_changes: 0,
            files: Vec::new(),
            notes: Vec::new(),
            session: loaded.session.clone(),
            design: loaded.published.get(),
            published: loaded.published.clone(),
            derived: None,
            deriving: None,
            wants_gravity: None,
            described: RefCell::new(None),
            panes: None,
            loaded: HashMap::from([(path.clone(), loaded)]),
            talks: HashMap::from([(chat.id.clone(), talk)]),
            chats: HashMap::from([(chat.id.clone(), turns)]),
            last_chat: HashMap::from([(path.clone(), chat.id.clone())]),
            projects,
            conversations,
            expanded: HashSet::from([path]),
            form,
            explorer,
            has_key,
            key_error: None,
            input,
            key_input,
            search_input,
            rename_input,
            catalog: mantis_agent::models::quick_catalog(),
            choice: Choice::first_available(),
            chat_agents: HashMap::new(),
            picker: Picker { open: false, tab: None, query: model_query, favorites: Vec::new() },
            view: Rc::new(RefCell::new(Viewport::new())),
            tab: Tab::Checks,
            drag: None,
            scroller: MessageScrollerHandle::new(),
            focus: cx.focus_handle(),
            stage_focus: cx.focus_handle(),
            menu_target: Pick::None,
            upload_zip: None,
            confirm_upload: false,
            param_edits: Default::default(),
            browser,
            param_generation: 0,
            rebuilding: 0,
            sidebar_collapsed: false,
            searching: false,
            renaming: None,
            pending_delete: None,
            hovered_row: None,
            last_row_top: Cell::new(0.),
            sidebar_width: Cell::new(sidebar::EXPANDED),
            board_open: true,
            board_wide: false,
            board_width: None,
            resizing: None,
            panel_width_now: Rc::new(Cell::new(0.)),
            dock_height: Rc::new(Cell::new(72.)),
            copied: None,
            _subs: subs,
        };
        eprintln!("mantis: drawing with {}", ws.view.borrow().renderer());
        ws.load_layout();
        ws.refresh_catalog(cx);
        ws.refresh_workspace(cx);
        ws.upgrade_parts();
        ws.listen_for_frames(cx);
        // Parts' models arrive in the background, a change made off this thread is picked up,
        // and the list of projects follows what is on disk.
        cx.spawn(async move |this, cx| {
            let mut ticks = 0u32;
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(600)).await;
                ticks += 1;
                let alive = this.update(cx, |this, cx| {
                    if this.view.borrow().fetched.swap(false, Ordering::SeqCst) {
                        this.view.borrow_mut().redraw();
                        this.touch(Column::Board, cx);
                    }
                    if this.sync(cx) {
                        this.touch(Column::Board, cx);
                    }
                    if ticks.is_multiple_of(8) {
                        this.refresh_projects(cx);
                        // A save that failed is said, once.
                        if let Some(why) = this.store.writer.take_failure() {
                            Toast::error("Could not save").description(why).show(cx);
                        }
                    }
                });
                if alive.is_err() {
                    return;
                }
            }
        })
        .detach();
        ws.apply_scripted_state(window, cx);
        ws
    }

    /// Boards saved by an older build get their parts' models and datasheets attached.
    fn upgrade_parts(&self) {
        let (session, done) = (self.session.clone(), self.view.borrow().fetched.clone());
        std::thread::spawn(move || {
            let Ok(board) = session.lock().map(|s| s.board.clone()) else {
                return;
            };
            let upgraded = pricing::upgrade_parts(&board);
            if upgraded.is_empty() {
                return;
            }
            if let Ok(mut s) = session.lock() {
                let _ = s.edit(|b, _| {
                    for p in upgraded {
                        b.parts.insert(p.mpn.clone(), p);
                    }
                    Ok(())
                });
                let _ = s.save();
            }
            done.store(true, Ordering::SeqCst);
        });
    }

    // The design, read without waiting ----------------------------------------------------

    /// Make the three columns. Called once the workspace exists, before it is first drawn.
    pub fn attach_panes(&mut self, cx: &mut Context<Self>) {
        let me = cx.entity();
        self.panes = Some([Column::Rail, Column::Conversation, Column::Board].map(|part| Pane::new(part, &me, cx)));
    }

    /// Have one column drawn again. Anything that changes several is a plain `cx.notify()`.
    fn touch(&self, part: Column, cx: &mut App) {
        if let Some(panes) = &self.panes {
            cx.notify(panes[part as usize].entity_id());
        }
    }

    /// Take up the design as last published. True if it had changed. Never waits on the session.
    fn sync(&mut self, cx: &mut Context<Self>) -> bool {
        let now = self.published.get();
        let changed = now.version != self.design.version || now.wire_version != self.design.wire_version;
        if changed {
            self.design = now;
        }
        self.derive(cx);
        changed
    }

    /// What has been worked out from the design, if it is for the design as it now is.
    fn current(&self) -> Option<&Arc<Derived>> {
        self.derived.as_ref().filter(|d| d.version == self.design.version)
    }

    /// Work out the checks, the gravity test, the parts to buy and the CAD parts for the
    /// design as it now is, on another thread. One at a time; the newest version is started
    /// when the one under way finishes.
    fn derive(&mut self, cx: &mut Context<Self>) {
        if self.current().is_some() || self.deriving.is_some() {
            return;
        }
        let (path, version, board) = (self.project.clone(), self.design.version, self.design.board.clone());
        self.deriving = Some((path.clone(), version));
        let work = cx.background_executor().spawn(async move {
            let built = mantis_cad::built(&board);
            let (report, gravity) = mantis_sim::check(&board);
            let cad = browser::cad_info(&board);
            Derived { version, report, gravity: gravity.map(Arc::new), quote: bom::quote(&board, 5), built, cad }
        });
        cx.spawn(async move |this, cx| {
            let derived = work.await;
            let _ = this.update(cx, |this, cx| {
                if this.deriving.as_ref() == Some(&(path.clone(), version)) {
                    this.deriving = None;
                }
                if this.project != path {
                    // The project was changed while this ran; work out the one that is open.
                    this.derive(cx);
                    return;
                }
                // Parts that reach beyond the board are framed with it.
                this.view.borrow_mut().set_extent(derived.cad.as_ref().and_then(|c| c.extent));
                this.derived = Some(Arc::new(derived));
                this.derive(cx);
                if this.current().is_some()
                    && let Some(way) = this.wants_gravity.take()
                {
                    this.gravity(way, cx);
                }
                // The selection's card may name a part of the case, which is known now.
                cx.notify();
            });
        })
        .detach();
    }

    /// Pass each frame the render thread finishes to the board view, and draw it.
    fn listen_for_frames(&mut self, cx: &mut Context<Self>) {
        let Some(mut frames) = self.view.borrow_mut().frames() else {
            return;
        };
        let view = Rc::downgrade(&self.view);
        cx.spawn(async move |this, cx| {
            while let Some(mut frame) = frames.next().await {
                // Only the newest of those waiting is worth showing.
                while let Ok(newer) = frames.try_recv() {
                    frame = newer;
                }
                let Some(view) = view.upgrade() else { return };
                view.borrow_mut().show(frame);
                if this.update(cx, |this, cx| this.touch(Column::Board, cx)).is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    // The open conversation ------------------------------------------------------------

    fn chat(&self) -> &Chat {
        self.chats.get(&self.chat_id).expect("the open conversation is loaded")
    }

    fn chat_mut(&mut self) -> &mut Chat {
        self.chats.entry(self.chat_id.clone()).or_default()
    }

    /// The open conversation's agent and the way to stop or steer it.
    fn talk(&self) -> Option<&Talk> {
        self.talks.get(&self.chat_id)
    }

    /// The open conversation's turn has been asked to stop.
    fn stopping(&self) -> bool {
        self.talk().is_some_and(|t| t.stop.load(Ordering::SeqCst))
    }

    fn stop_turn(&self) {
        if let Some(talk) = self.talk() {
            talk.stop.store(true, Ordering::SeqCst);
        }
    }

    /// A turn is running in the open project.
    fn busy(&self) -> bool {
        self.chat().busy
    }

    fn working_mut(&mut self, turn: usize, part: usize) -> Option<&mut Working> {
        match self.chat_mut().turns.get_mut(turn)? {
            Turn::Assistant { parts, .. } => match parts.get_mut(part)? {
                Part::Working(work) => Some(work),
                Part::Text(_) => None,
            },
            _ => None,
        }
    }

    fn call_mut(&mut self, turn: usize, part: usize, step: usize, index: usize) -> Option<&mut Call> {
        match self.working_mut(turn, part)?.steps.get_mut(step)? {
            Step::Tools(calls) => calls.get_mut(index),
            Step::Thought(_) => None,
        }
    }

    // The window's layout, kept between runs ----------------------------------------------

    fn load_layout(&mut self) {
        if scripted() {
            return;
        }
        let Some(saved) = layout_path().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()) else {
            return;
        };
        self.sidebar_collapsed = saved["sidebar_collapsed"].as_bool().unwrap_or(false);
        self.board_open = saved["board_open"].as_bool().unwrap_or(true);
        self.board_wide = saved["board_wide"].as_bool().unwrap_or(false) && self.board_open;
        self.board_width = saved["board_width"].as_f64().map(|w| w as f32);
        if let Some(open) = saved["expanded"].as_array() {
            self.expanded.extend(open.iter().filter_map(|v| v.as_str().map(String::from)));
        }
        if let Some(choice) = Choice::from_json(&saved["model"]) {
            self.choice = choice;
        }
        if let Some(chats) = saved["chats"].as_object() {
            self.chat_agents.extend(chats.iter().filter_map(|(id, v)| Some((id.clone(), ChatAgent::from_json(v)?))));
        }
        self.picker.favorites = saved["favorite_models"].as_array().map(|f| f.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
    }

    fn save_layout(&self) {
        if scripted() {
            return;
        }
        let Some(path) = layout_path() else { return };
        let saved = serde_json::json!({
            "sidebar_collapsed": self.sidebar_collapsed,
            "board_open": self.board_open,
            "board_wide": self.board_wide,
            "board_width": self.board_width,
            "model": self.choice.to_json(),
            "chats": self.chat_agents.iter().map(|(id, a)| (id.clone(), a.to_json())).collect::<serde_json::Map<_, _>>(),
            "favorite_models": self.picker.favorites,
            "project": self.project,
            "chat": self.chat_id,
            "expanded": self.expanded.iter().collect::<Vec<_>>(),
        });
        let _ = path.parent().map(std::fs::create_dir_all);
        let _ = std::fs::write(path, saved.to_string());
    }

    fn toggle_sidebar(&mut self) {
        self.sidebar_collapsed = !self.sidebar_collapsed;
        self.searching = false;
        self.hovered_row = None;
        self.save_layout();
    }

    // Projects and their conversations ----------------------------------------------------

    /// The open project's name.
    fn title(&self) -> String {
        self.project_name(&self.project)
    }

    fn project_name(&self, project: &str) -> String {
        self.projects.iter().find(|p| p.id == project).map_or_else(|| "Untitled".to_string(), |p| p.name.clone())
    }

    /// A conversation's title, or what it is called until it has one.
    fn chat_title(&self, chat: &str) -> String {
        self.conversations.iter().find(|c| c.id == chat).map(|c| c.title.clone()).filter(|t| !t.is_empty()).unwrap_or_else(|| "New chat".into())
    }

    /// A conversation has been named, by hand or from what was first asked in it.
    fn chat_named(&self, chat: &str) -> bool {
        self.conversations.iter().any(|c| c.id == chat && !c.title.is_empty())
    }

    /// A project's conversations, the most recently spoken in first.
    fn chats_of(&self, project: &str) -> Vec<&ChatInfo> {
        self.conversations.iter().filter(|c| c.project == project).collect()
    }

    /// The project a conversation belongs to.
    fn project_of(&self, chat: &str) -> Option<String> {
        self.talks.get(chat).map(|t| t.project.clone()).or_else(|| self.conversations.iter().find(|c| c.id == chat).map(|c| c.project.clone()))
    }

    /// Ask the store for the list of projects and conversations, on another thread, once
    /// every change made here has reached it.
    fn refresh_projects(&mut self, cx: &mut Context<Self>) {
        let (store, asked_at) = (self.store.clone(), self.list_changes);
        let work = cx.background_executor().spawn(async move {
            store.writer.flush(std::time::Duration::from_secs(10));
            anyhow::Ok((store.api.projects()?, store.api.chats(None)?))
        });
        cx.spawn(async move |this, cx| {
            let Ok((list, chats)) = work.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                // An answer from before a change made here would undo it; the next one will not.
                if this.list_changes == asked_at && (this.projects != list || this.conversations != chats) {
                    this.projects = list;
                    this.conversations = chats;
                    this.touch(Column::Rail, cx);
                    this.touch(Column::Conversation, cx);
                }
            });
        })
        .detach();
    }

    /// Fetch the open project's files and the agent's notes, on another thread.
    fn refresh_workspace(&mut self, cx: &mut Context<Self>) {
        let (store, project) = (self.store.clone(), self.project.clone());
        let work = cx.background_executor().spawn({
            let project = project.clone();
            async move {
                store.writer.flush(std::time::Duration::from_secs(10));
                (store.api.files(&project), store.api.memories(Some(&project)))
            }
        });
        cx.spawn(async move |this, cx| {
            let (files, notes) = work.await;
            let _ = this.update(cx, |this, cx| {
                if this.project != project {
                    return;
                }
                if let Ok(files) = files {
                    this.files = files;
                    this.files_changed(cx);
                }
                if let Ok(notes) = notes {
                    this.notes = notes;
                }
                this.touch(Column::Board, cx);
            });
        })
        .detach();
    }

    /// Keep a conversation in the store. Nothing waits for it.
    fn keep_chat(&self, chat: &str) {
        let Some(kept) = self.chats.get(chat) else {
            return;
        };
        let Ok(turns) = serde_json::to_value(&kept.turns) else {
            return;
        };
        let id = chat.to_string();
        self.store.writer.submit(Some(format!("chat:{id}")), move |store| store.put_chat(&id, &turns));
    }

    /// Add to a project's trace what happened in one of its conversations, as it happened.
    fn trace(&self, chat: &str, mut events: Vec<TraceEvent>) {
        let Some(project) = self.project_of(chat) else {
            return;
        };
        if events.is_empty() {
            return;
        }
        for event in &mut events {
            event.chat = Some(chat.to_string());
        }
        self.store.writer.submit(None, move |store| store.append_trace(&project, &events));
    }

    fn set_searching(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.searching = open;
        if open {
            window.focus(&self.search_input.focus_handle(cx));
        } else {
            self.search_input.update(cx, |input, cx| input.clear(cx));
        }
    }

    /// Take a project's design fetched from the store into the window.
    fn take_in_project(&mut self, id: &str, board: Board) {
        let session = Session::at(board, self.store.place(id));
        self.loaded.insert(id.to_string(), Loaded { published: session.published(), session: Arc::new(Mutex::new(session)) });
    }

    /// Take a conversation fetched from the store into the window, with an agent to speak in it.
    fn take_in_chat(&mut self, project: &str, chat: &str, turns: Chat) {
        self.talks.insert(chat.to_string(), Talk::new(project));
        self.chats.insert(chat.to_string(), turns);
    }

    /// Open a project at the conversation last open in it, else its most recent.
    fn open_project(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if id == self.project {
            return;
        }
        let chat = self.last_chat.get(&id).cloned().or_else(|| self.chats_of(&id).first().map(|c| c.id.clone()));
        match chat {
            Some(chat) => self.open_chat(chat, window, cx),
            None => self.new_chat(id, window, cx),
        }
    }

    /// Open a conversation. One opened before is shown at once. Any other is fetched from the
    /// store first, with its project's design if that has not been opened either, on another
    /// thread, while what is open stays up.
    fn open_chat(&mut self, chat: String, window: &mut Window, cx: &mut Context<Self>) {
        if chat == self.chat_id {
            return;
        }
        let Some(project) = self.project_of(&chat) else {
            return;
        };
        let (need_board, need_turns) = (!self.loaded.contains_key(&project), !self.chats.contains_key(&chat));
        if !need_board && !need_turns {
            self.opening = None;
            self.show_chat(chat, window, cx);
            return;
        }
        self.opening = Some(chat.clone());
        self.touch(Column::Rail, cx);
        let store = self.store.clone();
        let work = cx.background_executor().spawn({
            let (project, chat) = (project.clone(), chat.clone());
            async move {
                let board = if need_board { Some(store.open(&project)?) } else { None };
                let turns = if need_turns { Some(store.open_chat(&chat)?) } else { None };
                anyhow::Ok((board, turns))
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let fetched = work.await;
            let _ = this.update_in(cx, |this, window, cx| {
                // Another was asked for while this one was on its way.
                if this.opening.as_ref() != Some(&chat) {
                    return;
                }
                this.opening = None;
                match fetched {
                    Ok((board, turns)) => {
                        if let Some(board) = board.filter(|_| !this.loaded.contains_key(&project)) {
                            this.take_in_project(&project, board);
                        }
                        if let Some(turns) = turns.filter(|_| !this.chats.contains_key(&chat)) {
                            this.take_in_chat(&project, &chat, turns);
                        }
                        this.show_chat(chat, window, cx);
                    }
                    Err(e) => drop(Toast::error("Could not open the conversation").description(format!("{e:#}")).show(cx)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Put a conversation that has been taken in on screen, and its project's design with it.
    fn show_chat(&mut self, chat: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.talks.get(&chat).map(|t| t.project.clone()) else {
            return;
        };
        if project != self.project {
            let Some(loaded) = self.loaded.get(&project).cloned() else {
                return;
            };
            self.session = loaded.session;
            self.published = loaded.published;
            self.design = self.published.get();
            self.derived = None;
            self.wants_gravity = None;
            *self.described.borrow_mut() = None;
            self.project = project.clone();
            (self.files, self.notes) = (Vec::new(), Vec::new());
            self.explorer.reset();
            // The board view, its selection and what is being dragged all belong to the project.
            self.view = Rc::new(RefCell::new(Viewport::new()));
            self.listen_for_frames(cx);
            self.derive(cx);
            self.refresh_workspace(cx);
            self.drag = None;
            self.menu_target = Pick::None;
            self.param_edits.clear();
            if matches!(self.tab, Tab::Model) {
                self.tab = Tab::Checks;
            }
            self.upgrade_parts();
        }
        self.chat_id = chat.clone();
        self.last_chat.insert(project.clone(), chat);
        self.expanded.insert(project);
        self.chat_mut().unseen = false;
        // The transcript's place belongs to the conversation.
        self.scroller = MessageScrollerHandle::new();
        self.renaming = None;
        self.copied = None;
        self.input.update(cx, |input, cx| input.clear(cx));
        self.save_layout();
        self.focus_input(window, cx);
        cx.notify();
    }

    /// Ask for a new project: the dialog that names it and says what it starts with.
    fn new_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.form.open_new(window, cx);
        cx.notify();
    }

    /// Make a project, open it, and once it is open copy in the files it was given and say
    /// what it was asked to be.
    fn start_project(&mut self, start: form::Start, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let files = start.files.clone();
        let work = cx.background_executor().spawn(async move {
            let project = store.create(&start.name, start.icon, start.color)?;
            let board = store.open(&project.id)?;
            let chat = match store.api.chats(Some(&project.id))?.into_iter().next() {
                Some(chat) => chat,
                None => store.api.create_chat(&project.id, "")?,
            };
            let turns = store.open_chat(&chat.id)?;
            let imported = (!files.is_empty()).then(|| store.import_files(&project.id, "", &files));
            anyhow::Ok((project, board, chat, turns, imported))
        });
        let brief = start.brief;
        cx.spawn_in(window, async move |this, cx| {
            let made = work.await;
            let _ = this.update_in(cx, |this, window, cx| match made {
                Ok((project, board, chat, turns, imported)) => {
                    this.list_changes += 1;
                    this.take_in_project(&project.id, board);
                    this.take_in_chat(&project.id, &chat.id, turns);
                    this.projects.insert(0, project);
                    this.conversations.insert(0, chat.clone());
                    this.show_chat(chat.id, window, cx);
                    if let Some((copied, failed)) = imported {
                        let toast = if failed.is_empty() {
                            Toast::success(format!("Added {copied} file{}", if copied == 1 { "" } else { "s" }))
                        } else {
                            Toast::warning(format!("Added {copied} files; {} could not be", failed.len())).description(failed.join("\n"))
                        };
                        toast.show(cx);
                        this.refresh_workspace(cx);
                    }
                    if !brief.trim().is_empty() {
                        this.submit(brief, cx);
                    }
                    this.refresh_projects(cx);
                }
                Err(e) => drop(Toast::error("Could not start a project").description(format!("{e:#}")).show(cx)),
            });
        })
        .detach();
    }

    /// Start a project called Untitled without asking anything, for when one has to be open.
    fn blank_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let start = form::Start { name: "Untitled".into(), ..Default::default() };
        self.start_project(start, window, cx);
    }

    /// Start a conversation in a project, and open it.
    fn new_chat(&mut self, project: String, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.store.clone();
        let need_board = !self.loaded.contains_key(&project);
        let work = cx.background_executor().spawn({
            let project = project.clone();
            async move {
                let board = if need_board { Some(store.open(&project)?) } else { None };
                anyhow::Ok((store.api.create_chat(&project, "")?, board))
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let made = work.await;
            let _ = this.update_in(cx, |this, window, cx| match made {
                Ok((chat, board)) => {
                    this.list_changes += 1;
                    if let Some(board) = board.filter(|_| !this.loaded.contains_key(&project)) {
                        this.take_in_project(&project, board);
                    }
                    this.take_in_chat(&project, &chat.id, Chat::default());
                    this.conversations.insert(0, chat.clone());
                    this.show_chat(chat.id, window, cx);
                    this.refresh_projects(cx);
                }
                Err(e) => drop(Toast::error("Could not start a conversation").description(format!("{e:#}")).show(cx)),
            });
        })
        .detach();
    }

    fn begin_rename(&mut self, naming: Naming, window: &mut Window, cx: &mut Context<Self>) {
        let title = match &naming {
            Naming::Project(id) => self.project_name(id),
            Naming::Chat(id) => self.conversations.iter().find(|c| &c.id == id).map(|c| c.title.clone()).unwrap_or_default(),
        };
        if let Naming::Chat(id) = &naming
            && let Some(project) = self.project_of(id)
        {
            self.expanded.insert(project);
        }
        self.rename_input.update(cx, |input, cx| input.set_text(&title, cx));
        self.renaming = Some(naming);
        window.focus(&self.rename_input.focus_handle(cx));
        cx.notify();
    }

    fn commit_rename(&mut self, title: String, cx: &mut Context<Self>) {
        let Some(naming) = self.renaming.take() else {
            return;
        };
        match naming {
            Naming::Project(id) if !title.trim().is_empty() && title.trim() != self.project_name(&id) => self.rename_project(&id, &title, cx),
            Naming::Chat(id) if !title.trim().is_empty() => self.rename_chat(&id, &title, cx),
            _ => {}
        }
        cx.notify();
    }

    /// Give a project a new name. It shows at once; the store is told behind it, and if the
    /// name was taken, the one the store settled on replaces it when the list is next read.
    fn rename_project(&mut self, id: &str, title: &str, cx: &mut Context<Self>) {
        let title = mantis_store::clean_title(title);
        if title.is_empty() {
            return;
        }
        self.list_changes += 1;
        if let Some(project) = self.projects.iter_mut().find(|p| p.id == id) {
            project.name = title.clone();
        }
        // The board carries the name too. Not while a turn has the design: it is not worth waiting for.
        if let Some(loaded) = self.loaded.get(id)
            && let Ok(mut s) = loaded.session.try_lock()
        {
            s.board.name = title.clone();
            s.publish();
            let _ = s.save();
        }
        let project = id.to_string();
        self.store.writer.submit(None, move |store| store.rename_project(&project, &title).map(drop));
        self.sync(cx);
        self.refresh_projects(cx);
    }

    /// Mark a project with another icon or colour.
    fn mark_project(&mut self, id: &str, icon: Option<String>, color: Option<String>, cx: &mut Context<Self>) {
        self.list_changes += 1;
        if let Some(project) = self.projects.iter_mut().find(|p| p.id == id) {
            project.icon = icon.clone().filter(|i| !i.is_empty());
            project.color = color.clone().filter(|c| !c.is_empty());
        }
        let (project, change) = (id.to_string(), mantis_store::ProjectChange { name: None, icon: Some(icon.unwrap_or_default()), color: Some(color.unwrap_or_default()) });
        self.store.writer.submit(None, move |store| store.update_project(&project, &change).map(drop));
        self.refresh_projects(cx);
    }

    fn rename_chat(&mut self, id: &str, title: &str, cx: &mut Context<Self>) {
        let title = mantis_store::clean_title(title);
        self.list_changes += 1;
        if let Some(chat) = self.conversations.iter_mut().find(|c| c.id == id) {
            chat.title = title.clone();
        }
        let chat = id.to_string();
        self.store.writer.submit(None, move |store| store.rename_chat(&chat, &title).map(drop));
        self.touch(Column::Conversation, cx);
        self.refresh_projects(cx);
    }

    /// Some conversation of the project has a turn running.
    fn project_busy(&self, project: &str) -> bool {
        self.talks.iter().any(|(id, t)| t.project == project && self.chats.get(id).is_some_and(|c| c.busy))
    }

    fn delete_project(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.project_busy(&id) {
            Toast::error("Could not delete the project").description("Wait for the turn to finish, or stop it").show(cx);
            return;
        }
        self.list_changes += 1;
        self.projects.retain(|p| p.id != id);
        self.conversations.retain(|c| c.project != id);
        self.expanded.remove(&id);
        self.last_chat.remove(&id);
        if id != self.project {
            self.loaded.remove(&id);
            let gone: Vec<String> = self.talks.iter().filter(|(_, t)| t.project == id).map(|(c, _)| c.clone()).collect();
            for chat in gone {
                self.talks.remove(&chat);
                self.chats.remove(&chat);
            }
        }
        let gone = id.clone();
        self.store.writer.submit(None, move |store| store.delete_project(&gone));
        if id == self.project {
            // Something else has to be open: the next project, or a new one if this was the last.
            match self.projects.first().map(|p| p.id.clone()) {
                Some(next) => self.open_project(next, window, cx),
                None => self.blank_project(window, cx),
            }
        }
        self.refresh_projects(cx);
    }

    fn delete_chat(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.chats.get(&id).is_some_and(|c| c.busy) {
            Toast::error("Could not delete the conversation").description("Wait for the turn to finish, or stop it").show(cx);
            return;
        }
        let Some(project) = self.project_of(&id) else {
            return;
        };
        self.list_changes += 1;
        self.conversations.retain(|c| c.id != id);
        if self.last_chat.get(&project) == Some(&id) {
            self.last_chat.remove(&project);
        }
        if id != self.chat_id {
            self.talks.remove(&id);
            self.chats.remove(&id);
        }
        let gone = id.clone();
        self.store.writer.submit(None, move |store| store.delete_chat(&gone));
        if id == self.chat_id {
            // The project stays open, at another of its conversations or a new one.
            match self.chats_of(&project).first().map(|c| c.id.clone()) {
                Some(next) => self.open_chat(next, window, cx),
                None => self.new_chat(project, window, cx),
            }
        }
        self.refresh_projects(cx);
    }

    /// A conversation that has been read, with thinking, calls, an answer and what followed it.
    fn sample_chat() -> Vec<Turn> {
        use crate::transcript::CallState;
        let call = |name: &str, input: serde_json::Value, state: CallState, summary: &str, detail: &str| Call {
            name: name.into(),
            input: Some(input),
            state,
            summary: summary.into(),
            detail: detail.into(),
            open: false,
        };
        vec![
            Turn::User("What is R3 for, and is this board ready to order?".into()),
            Turn::Assistant {
                parts: vec![
                    Part::Working(Working::of(
                        vec![
                            Step::Thought("**Reading the board**\n\nR3 sits between +3V3 and EN on U2, so it is almost certainly the enable pull-up. I will confirm that from the part data and then run the checks.".into()),
                            Step::Tools(vec![
                                call("inspect", serde_json::json!({"target": "R3"}), CallState::Ok, "R3", "{\n  \"ref\": \"R3\",\n  \"part\": \"0402WGF1002TCE\",\n  \"value\": \"10k\",\n  \"nets\": [\"+3V3\", \"EN\"]\n}"),
                                call("run_checks", serde_json::json!({}), CallState::Ok, "0 errors, 1 warnings", "{\n  \"errors\": 0,\n  \"warnings\": 1\n}"),
                                call("add_block", serde_json::json!({"kind": "i2c_sensor"}), CallState::Failed, "unknown block kind i2c_sensor", "unknown block kind i2c_sensor"),
                            ]),
                        ],
                        12_400,
                    )),
                    Part::Text(
                        "**R3 is a 10k pull-up** from `+3V3` to the `EN` pin on U2. With C5 it holds the chip in reset until the 3.3 V rail has settled.\n\nThe checks report 0 errors and 1 warning:\n\n- `IO20` on U2 is not connected to anything.\n- Every supply rail is within its part's rating.\n\n### Before you order\n\n1. Decide whether `IO20` should be left open.\n2. Export the package and upload it.\n\n| Ref | Value | Role |\n| --- | --- | --- |\n| R3 | 10k | EN pull-up |\n| C5 | 1 µF | Reset delay |\n\n```js\nconst pullUp = 10e3; // ohms\n```"
                            .into(),
                    ),
                ],
                error: None,
            },
            Turn::Exported { dir: PathBuf::from("/tmp"), zip: PathBuf::from("/tmp/x.zip"), files: 14 },
            Turn::Link("https://www.pcbway.com/orderonline.aspx?id=1234".into()),
        ]
    }

    /// Test hook: `MANTIS_STATE` puts the window into a known state and
    /// `MANTIS_SNAPSHOT` writes a picture of it, then quits.
    fn apply_scripted_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for part in std::env::var("MANTIS_STATE").unwrap_or_default().split(',') {
            match part.split_once('=') {
                // A part of the case by name: `select=piece:Lid`.
                Some(("select", piece)) if piece.starts_with("piece:") => {
                    let name = &piece["piece:".len()..];
                    if let Some(i) = mantis_core::mech::build(&self.design.board).and_then(|a| a.pieces.iter().position(|p| p.name == name)) {
                        self.view.borrow_mut().selected = Pick::Piece(i);
                    }
                }
                Some(("select", refdes)) => {
                    let found = self.design.board.comp_index(refdes);
                    if let Some(i) = found {
                        self.view.borrow_mut().selected = Pick::Component(i);
                    }
                }
                Some(("tab", "parts")) => self.tab = Tab::Parts,
                Some(("tab", "model")) => self.tab = Tab::Model,
                Some(("tab", "design")) => {
                    self.tab = Tab::Design;
                    self.refresh_versions(cx);
                }
                // A thing in the Design tab: `dsel=feature:part:id`, `dsel=joint:id`, `dsel=part:id`.
                Some(("dsel", what)) => {
                    let bits: Vec<&str> = what.split(':').collect();
                    self.browser.sel = match bits.as_slice() {
                        ["feature", p, f] => browser::Sel::Feature(p.to_string(), f.to_string()),
                        ["part", p] => browser::Sel::Part(p.to_string()),
                        ["joint", j] => browser::Sel::Joint(j.to_string()),
                        ["occurrence", o] => browser::Sel::Occurrence(o.to_string()),
                        ["param", n] => browser::Sel::Parameter(n.to_string()),
                        ["link", l] => browser::Sel::Link(l.to_string()),
                        _ => browser::Sel::None,
                    };
                }
                // Replay the gravity test: `gravity=worst` or `gravity=4` for one way up.
                Some(("gravity", way)) => self.gravity(way.parse().ok(), cx),
                // Take hold of a wire and pull it toward a point, as a drag would,
                // once the first frame has been drawn.
                Some(("pull", spec)) => {
                    let mut it = spec.split(':');
                    let name = it.next().unwrap_or_default().to_string();
                    let v: Vec<f64> = it.filter_map(|x| x.parse().ok()).collect();
                    if v.len() == 3 {
                        cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(std::time::Duration::from_millis(900)).await;
                            let _ = this.update(cx, |this, cx| {
                                let board = this.design.board.clone();
                                if let Some(wi) = board.wires.iter().position(|w| w.name == name) {
                                    this.view.borrow_mut().hold_wire_near(&board, wi, [v[0], v[1], v[2]]);
                                }
                                cx.notify();
                            });
                        })
                        .detach();
                    }
                }
                // The states that are otherwise reached only by clicking.
                Some(("key", "none")) => self.has_key = false,
                Some(("key", "bad")) => {
                    self.has_key = false;
                    self.key_error = Some("Paste a key that starts with sk-ant-".into());
                }
                Some(("upload", _)) => {
                    self.upload_zip = Some(PathBuf::from("/tmp/x.zip"));
                    self.confirm_upload = true;
                }
                Some(("toast", _)) => {
                    // Shown once the window is up, as a real one would be.
                    cx.spawn(async move |_, cx| {
                        cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
                        let _ = cx.update(|cx| {
                            Toast::error("Could not route").description("USB_DP, USB_DM").show(cx);
                            Toast::success("Routed").show(cx);
                        });
                    })
                    .detach();
                }
                // Move a component by hand, through the same code a drag ends with.
                Some(("drag", spec)) => {
                    let mut it = spec.split(':');
                    if let (Some(refdes), Some(x), Some(y)) = (it.next(), it.next().and_then(|v| v.parse::<f64>().ok()), it.next().and_then(|v| v.parse::<f64>().ok())) {
                        let found = self.design.board.comp_index(refdes);
                        if let Some(i) = found {
                            self.view.borrow_mut().selected = Pick::Component(i);
                            self.scripted_move(Pick::Component(i), [x, y], cx);
                        }
                    }
                }
                Some(("mode", "copper")) => self.view.borrow_mut().set_mode(ViewMode::Layout),
                Some(("ask", text)) => self.submit(text.to_string(), cx),
                Some(("sidebar", "collapsed")) => self.sidebar_collapsed = true,
                Some(("board", "hidden")) => self.board_open = false,
                Some(("board", "wide")) => self.board_wide = true,
                Some(("board", width)) => self.board_width = width.parse().ok(),
                Some(("search", text)) => {
                    self.searching = true;
                    self.search_input.update(cx, |input, cx| input.set_text(text, cx));
                }
                Some(("rename", "chat")) => {
                    let chat = self.chat_id.clone();
                    self.begin_rename(Naming::Chat(chat), window, cx);
                }
                Some(("rename", _)) => {
                    let path = self.project.clone();
                    self.begin_rename(Naming::Project(path), window, cx);
                }
                Some(("delete", "chat")) => self.pending_delete = Some(Naming::Chat(self.chat_id.clone())),
                Some(("delete", _)) => self.pending_delete = Some(Naming::Project(self.project.clone())),
                // The dialog that starts a project, or the one that changes the open project.
                Some(("form", "new")) => self.form.open_new(window, cx),
                Some(("form", "edit")) => {
                    let project = self.projects.iter().find(|p| p.id == self.project).cloned();
                    if let Some(project) = project {
                        self.form.open_edit(&project, window, cx);
                    }
                }
                // The model picker open on a provider's tab, or the favourites: `picker=codex`, `picker=favorites`.
                Some(("picker", tab)) => {
                    self.picker.open = true;
                    self.picker.tab = mantis_agent::models::Provider::from_id(tab);
                }
                // The open conversation's model: `model=codex/gpt-5.5/medium`.
                Some(("model", spec)) => {
                    let mut parts = spec.split('/');
                    if let (Some(provider), Some(model)) = (parts.next().and_then(mantis_agent::models::Provider::from_id), parts.next()) {
                        let effort = parts.next().unwrap_or("high").to_string();
                        self.chat_agents.insert(self.chat_id.clone(), ChatAgent { choice: Choice { provider, model: model.to_string(), effort }, session: None });
                    }
                }
                // Projects listed closed in the sidebar, by name: `collapse=Charger|Lamp`.
                Some(("collapse", names)) => {
                    let ids: Vec<String> = self.projects.iter().filter(|p| names.split('|').any(|n| n == p.name)).map(|p| p.id.clone()).collect();
                    for id in ids {
                        self.expanded.remove(&id);
                    }
                }
                // A file of the workspace opened in the Files tab: `file=firmware/src/main.c`.
                Some(("file", path)) => {
                    self.tab = Tab::Files;
                    self.open_in_explorer(path.to_string(), cx);
                }
                Some(("tab", "files")) => self.tab = Tab::Files,
                Some(("tab", "memory")) => self.tab = Tab::Memory,
                // Stand in for a tool that works on the design for a while: hold it for this many
                // milliseconds, a second in. The window must go on drawing meanwhile.
                Some(("hold", ms)) => {
                    let (session, ms) = (self.session.clone(), ms.parse().unwrap_or(2000));
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_millis(1000));
                        let held = session.lock();
                        std::thread::sleep(std::time::Duration::from_millis(ms));
                        drop(held);
                    });
                }
                // Messages waiting behind a running turn, the first of them handed to it.
                Some(("queue", texts)) => {
                    let chat = self.chat_mut();
                    chat.queue = texts.split('|').map(String::from).collect();
                    if chat.queue.len() > 1 {
                        let steered = chat.queue.remove(0);
                        chat.steering.push(steered);
                    }
                }
                Some(("draft", text)) => self.input.update(cx, |input, cx| input.set_text(&text.replace("\\n", "\n"), cx)),
                // The conversation in each state it passes through. `sample` has been read; the
                // others are a turn under way: nothing back yet, thinking, calling tools, writing.
                Some(("chat", state)) => {
                    use crate::transcript::CallState;
                    self.has_key = true;
                    let mut turns = Self::sample_chat();
                    let chat = self.chat_mut();
                    match state {
                        "empty" => turns.clear(),
                        "compacted" => {
                            turns.insert(0, Turn::Compacted { summary: "The user is building a handheld Pong console round an ESP32-C3 with a 2.8 inch ILI9341 display. The case is printed PETG with an acrylic lid, and two arcade buttons sit to the right of the screen.".into(), open: false });
                            turns.truncate(3);
                        }
                        "open" => {
                            if let Some(Turn::Assistant { parts, .. }) = turns.get_mut(1)
                                && let Some(Part::Working(work)) = parts.first_mut()
                            {
                                work.open = true;
                                if let Some(Step::Tools(calls)) = work.steps.get_mut(1) {
                                    calls[0].open = true;
                                }
                            }
                        }
                        "waiting" => {
                            turns.truncate(1);
                            chat.busy = true;
                        }
                        "thinking" | "calling" | "writing" => {
                            turns.truncate(1);
                            chat.turns = turns;
                            chat.busy = true;
                            chat.apply(AgentEvent::Thinking("**Reading the board**\n\nR3 sits between +3V3 and EN on U2, so it is almost certainly the enable pull-up. I will confirm that from the part data and then run the checks to see what still stands between this board and an order.".into()));
                            if state != "thinking" {
                                chat.apply(AgentEvent::ToolInput { name: "inspect".into(), input: serde_json::json!({"target": "R3"}) });
                                chat.apply(AgentEvent::ToolDone { name: "inspect".into(), ok: true, summary: "R3".into(), detail: "R3".into() });
                                chat.apply(AgentEvent::ToolStart { id: "t2".into(), name: "run_checks".into() });
                            }
                            if state == "writing" {
                                chat.apply(AgentEvent::ToolDone { name: "run_checks".into(), ok: true, summary: "0 errors, 1 warnings".into(), detail: String::new() });
                                chat.apply(AgentEvent::Text("R3 is a 10k pull-up from +3V3 to the EN pin on U2. With C5 it holds the chip in reset until".into()));
                            }
                            if state == "calling"
                                && let Some(Turn::Assistant { parts, .. }) = chat.turns.last_mut()
                                && let Some(Part::Working(work)) = parts.first_mut()
                            {
                                work.open = true;
                            }
                            turns = std::mem::take(&mut chat.turns);
                        }
                        "failed" => {
                            turns.truncate(2);
                            if let Some(Turn::Assistant { parts, error }) = turns.get_mut(1) {
                                parts.truncate(1);
                                *error = Some("The model request failed: connection reset by peer".into());
                                if let Some(Part::Working(work)) = parts.first_mut()
                                    && let Some(Step::Tools(calls)) = work.steps.get_mut(1)
                                {
                                    calls[1].state = CallState::Stopped;
                                }
                            }
                        }
                        _ => {}
                    }
                    self.chat_mut().turns = turns;
                }
                _ => {}
            }
        }
        self.scripted_presses(window, cx);
        let Some(path) = std::env::var_os("MANTIS_SNAPSHOT").map(PathBuf::from) else {
            return;
        };
        let id = crate::snapshot::window_id(window);
        // How long the interface thread went without running anything, measured by a task
        // that should wake every 5 ms. A stall is the window not answering.
        let stalls = Rc::new(Cell::new((0f64, 0u32)));
        let meter = stalls.clone();
        cx.spawn(async move |_, cx| {
            let mut last = std::time::Instant::now();
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(5)).await;
                let gap = last.elapsed().as_secs_f64() * 1000.;
                last = std::time::Instant::now();
                let (worst, long) = meter.get();
                meter.set((worst.max(gap), long + u32::from(gap > 50.)));
            }
        })
        .detach();
        // The snapshot window stays behind whatever is in use, where macOS would not draw it.
        cx.spawn_in(window, async move |_, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(16)).await;
                if cx.update(|window, _| crate::snapshot::draw_soon(window)).is_err() {
                    return;
                }
            }
        })
        .detach();
        let writer = self.store.writer.clone();
        cx.spawn(async move |_, cx| {
            let wait = std::env::var("MANTIS_SNAPSHOT_DELAY").ok().and_then(|v| v.parse().ok()).unwrap_or(1800);
            cx.background_executor().timer(std::time::Duration::from_millis(wait)).await;
            let result = match id {
                Some(id) => crate::snapshot::capture(id, &path),
                None => Err(anyhow::anyhow!("no window id")),
            };
            let mut used: libc::rusage = unsafe { std::mem::zeroed() };
            // SAFETY: the pointer is to a live rusage, which getrusage fills in.
            unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut used) };
            let cpu = (used.ru_utime.tv_sec + used.ru_stime.tv_sec) as f64 * 1000. + (used.ru_utime.tv_usec + used.ru_stime.tv_usec) as f64 / 1000.;
            let (worst, long) = stalls.get();
            println!(
                "interface: longest stall {worst:.0} ms, {long} over 50 ms, {} frames built, slowest {:.1} ms, {cpu:.0} ms of processor time",
                FRAMES.load(Ordering::Relaxed),
                SLOWEST.load(Ordering::Relaxed) as f64 / 1000.
            );
            match result {
                Ok(()) => println!("snapshot {}", path.display()),
                Err(e) => eprintln!("snapshot failed: {e:#}"),
            }
            // What was changed during the run is kept, as quitting by hand keeps it.
            writer.flush(std::time::Duration::from_secs(5));
            let _ = cx.update(|cx| cx.quit());
        })
        .detach();
    }

    /// Test hook: `MANTIS_DO` presses things as a person would, once the first frame is up.
    /// Steps are separated by `;`: `click@x,y` and `rclick@x,y` in window points from the top
    /// left, `rclick@REF` on a component where it is drawn, `item@n` for the nth row of the menu
    /// that opened, and `wait@ms`.
    fn scripted_presses(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use crate::snapshot::{Press, post_mouse};
        let steps: Vec<String> = std::env::var("MANTIS_DO").unwrap_or_default().split(';').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect();
        if steps.is_empty() {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(900)).await;
            let mut last = (0.0f64, 0.0f64);
            for step in steps {
                let (what, arg) = step.split_once('@').unwrap_or((step.as_str(), ""));
                if what == "wait" {
                    cx.background_executor().timer(std::time::Duration::from_millis(arg.parse().unwrap_or(300))).await;
                    continue;
                }
                if what == "item" {
                    // The nth row of the menu the last press opened, which hangs just right of it.
                    let (x, y) = (last.0 + 60., last.1 + 20. + 36. * arg.parse::<f64>().unwrap_or(0.));
                    let _ = cx.update(|window, _| post_mouse(window, Press::LeftDown, x, y));
                    cx.background_executor().timer(std::time::Duration::from_millis(60)).await;
                    let _ = cx.update(|window, _| post_mouse(window, Press::LeftUp, x, y));
                    cx.background_executor().timer(std::time::Duration::from_millis(250)).await;
                    continue;
                }
                // Where to press, from the top left of the window's content.
                let at = this.update_in(cx, |this, _, _| {
                    let xy: Vec<f32> = arg.split(',').filter_map(|v| v.parse().ok()).collect();
                    let point = if xy.len() == 2 {
                        Some((xy[0], xy[1]))
                    } else {
                        let c = this.design.board.comp(arg)?;
                        let p = this.view.borrow().screen_point([to_mm(c.pos.x) as f32, to_mm(c.pos.y) as f32, 0.5])?;
                        Some((f32::from(p.x), f32::from(p.y)))
                    };
                    point.map(|(x, y)| (x as f64, y as f64))
                });
                let Ok(Some((x, y))) = at else { continue };
                last = (x, y);
                let (down, up) = if what == "rclick" { (Press::RightDown, Press::RightUp) } else { (Press::LeftDown, Press::LeftUp) };
                let _ = cx.update(|window, _| post_mouse(window, down, x, y));
                cx.background_executor().timer(std::time::Duration::from_millis(60)).await;
                let _ = cx.update(|window, _| post_mouse(window, up, x, y));
                cx.background_executor().timer(std::time::Duration::from_millis(250)).await;
            }
        })
        .detach();
    }

    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        let field = if self.has_key { self.input.focus_handle(cx) } else { self.key_input.focus_handle(cx) };
        window.focus(&field);
    }

    // Selection ----------------------------------------------------------------

    /// Short label and one line of detail for whatever is selected.
    fn describe(&self, pick: Pick) -> Option<(String, String, String)> {
        if pick == Pick::None {
            return None;
        }
        let key = (self.design.version, self.design.wire_version, pick);
        if let Some((for_key, said)) = self.described.borrow().as_ref() {
            // A wire's length and a case part's size come from the CAD parts. Until those have
            // been worked out for this version, what was last said about the same thing stands.
            let waiting = matches!(pick, Pick::Wire(_) | Pick::Piece(_)) && self.current().is_none();
            if *for_key == key || (waiting && for_key.2 == pick) {
                return said.clone();
            }
        }
        if matches!(pick, Pick::Wire(_) | Pick::Piece(_)) && self.current().is_none() {
            return None;
        }
        let said = self.describe_now(pick);
        *self.described.borrow_mut() = Some((key, said.clone()));
        said
    }

    fn describe_now(&self, pick: Pick) -> Option<(String, String, String)> {
        let b = &*self.design.board;
        match pick {
            Pick::Component(i) => {
                let c = b.components.get(i)?;
                let p = b.part_of(c)?;
                let side = if c.side == Layer::Bottom { " · bottom" } else { "" };
                Some((format!("{} · {}", c.refdes, p.value), format!("{} · {} · x {:.2} y {:.2} · {}°{side}", p.mpn, p.package, to_mm(c.pos.x), to_mm(c.pos.y), c.rot), c.why.clone()))
            }
            Pick::Pad { comp, pad } => {
                let (c, p) = b.pad(comp, pad)?;
                let part = b.part_of(c)?;
                let pin = part.pin(&p.name).map(|x| x.name.clone()).unwrap_or_else(|| p.name.clone());
                let net = c.pins.get(&p.name).cloned().unwrap_or_else(|| "unconnected".into());
                let funcs = part.pin(&p.name).map(|x| x.functions.join(", ")).unwrap_or_default();
                Some((format!("{}.{}", c.refdes, pin), format!("Pad {} · {}", p.name, net), funcs))
            }
            Pick::Track(i) => {
                let t = b.tracks.get(i)?;
                let side = if t.layer == Layer::Top { "top" } else { "bottom" };
                Some((t.net.clone(), format!("Track · {side} · {} mm", to_mm(t.width)), String::new()))
            }
            Pick::Via(i) => {
                let v = b.vias.get(i)?;
                Some((v.net.clone(), format!("Via · {} mm drill", to_mm(v.drill)), String::new()))
            }
            Pick::Wire(i) => {
                let w = b.wires.get(i)?;
                let asm = mantis_core::mech::build(b);
                let len = mantis_core::wires::solve(b, asm.as_ref()).0.iter().find(|p| p.name == w.name).map(|p| p.length).unwrap_or(0.0);
                Some((w.name.clone(), format!("{} AWG · {} · {:.0} mm", w.awg, w.color, len.ceil()), w.why.clone()))
            }
            Pick::Piece(i) => {
                let asm = mantis_core::mech::build(b)?;
                let p = asm.pieces.get(i)?;
                let bb = p.bounds();
                Some((
                    p.name.clone(),
                    format!("{} · {} · {}", p.fab.process.label(), p.fab.material, p.fab.color),
                    format!("{:.1} x {:.1} x {:.1} mm, {:.1} cm³", bb[3] - bb[0], bb[4] - bb[1], bb[5] - bb[2], p.volume_mm3() / 1000.0),
                ))
            }
            Pick::Mount(i) => {
                let m = b.mount_holes.get(i)?;
                let spec = m.spec()?;
                let head = match m.head {
                    mantis_core::board::ScrewHead::None => "hole only".to_string(),
                    mantis_core::board::ScrewHead::Pan => {
                        format!("pan head · {} mm long", to_mm(m.length))
                    }
                    mantis_core::board::ScrewHead::Countersunk => {
                        format!("countersunk · {} mm long", to_mm(m.length))
                    }
                    mantis_core::board::ScrewHead::Socket => {
                        format!("socket cap · {} mm long", to_mm(m.length))
                    }
                };
                Some((format!("{} · {}", m.name, m.thread), head, format!("{} mm hole, {} mm head", to_mm(spec.hole), to_mm(spec.head_dia))))
            }
            Pick::Mechanical(i) => {
                let m = b.mechanicals.get(i)?;
                Some((m.name.clone(), format!("{} · {} x {} x {} mm", m.part, to_mm(m.size[0]), to_mm(m.size[1]), to_mm(m.size[2])), m.why.clone()))
            }
            _ => None,
        }
    }

    /// The line prepended to a chat message so Claude knows what is selected.
    fn selection_context(&self) -> Option<String> {
        let pick = self.view.borrow().selected;
        let b = &*self.design.board;
        Some(match pick {
            Pick::Component(i) => format!("[Selected component {}]", b.components.get(i)?.refdes),
            Pick::Pad { comp, pad } => {
                let (c, p) = b.pad(comp, pad)?;
                format!("[Selected pad {} of component {}, net {}]", p.name, c.refdes, c.pins.get(&p.name).map(String::as_str).unwrap_or("none"))
            }
            Pick::Track(i) => format!("[Selected track on net {}]", b.tracks.get(i)?.net),
            Pick::Via(i) => format!("[Selected via on net {}]", b.vias.get(i)?.net),
            Pick::Mechanical(i) => {
                format!("[Selected off-board item {}]", b.mechanicals.get(i)?.name)
            }
            Pick::Mount(i) => format!("[Selected mounting hole {}]", b.mount_holes.get(i)?.name),
            Pick::Wire(i) => format!("[Selected wire {}]", b.wires.get(i)?.name),
            Pick::Piece(_) => format!("[Selected enclosure piece {}]", self.describe(pick)?.0),
            _ => return None,
        })
    }

    fn select(&mut self, pick: Pick, cx: &mut Context<Self>) {
        let pick = if pick == Pick::Board { Pick::None } else { pick };
        self.view.borrow_mut().selected = pick;
        cx.notify();
    }

    // Chat ---------------------------------------------------------------------

    /// Keep the Anthropic key that was pasted, if it looks like one.
    fn save_key(&mut self, text: String, cx: &mut Context<Self>) {
        let text = text.trim().to_string();
        if !text.starts_with("sk-ant-") || text.len() < 40 {
            self.key_error = Some("Paste a key that starts with sk-ant-".into());
            cx.notify();
            return;
        }
        match mantis_agent::save_anthropic_key(&text) {
            Ok(()) => {
                self.has_key = true;
                self.refresh_catalog(cx);
                self.key_error = None;
                self.key_input.update(cx, |i, cx| i.clear(cx));
            }
            Err(e) => self.key_error = Some(format!("{e:#}")),
        }
        cx.notify();
    }

    /// Make sure a conversation's agent runs on the model chosen for it, before a turn. A
    /// conversation that moves to another provider starts a conversation there, given what
    /// was said so far; one that comes back to a provider it left starts afresh there too, as
    /// that provider never saw what was said elsewhere. The model and effort are set every time.
    fn prepare_agent(&mut self, chat: &str) -> Result<(), String> {
        let choice = self.chat_choice(chat);
        let Some(talk) = self.talks.get(chat).cloned() else { return Err("The conversation is not open".into()) };
        let Ok(mut guard) = talk.agent.try_lock() else { return Err("The conversation is busy".into()) };
        let record = self.chat_agents.get(chat).cloned();
        if guard.as_ref().map(Agent::provider) != Some(choice.provider) {
            let mut agent = Agent::for_choice(&choice.model_choice()).ok_or_else(|| match choice.provider {
                mantis_agent::models::Provider::AnthropicApi => "There is no Anthropic API key. Paste one, or choose another provider.".to_string(),
                p => format!("{} is not installed. Choose another provider, or install it and sign in.", p.label()),
            })?;
            // The provider's own conversation, when it is the one this conversation last ran
            // on. A conversation that never recorded one ran on Claude Code under its own id.
            let session = match record.as_ref().and_then(|r| r.session.clone()) {
                Some((provider, id)) => (provider == choice.provider).then_some(id),
                None => (choice.provider == mantis_agent::models::Provider::ClaudeCode).then(|| chat.to_string()),
            };
            let spoken = self.chats.get(chat).map(Chat::spoken).unwrap_or_default();
            agent = agent.with_transcript(spoken).with_session(session).with_cancel(talk.stop.clone()).with_steering(talk.steering.clone());
            *guard = Some(agent);
        }
        if choice.model.is_empty() {
            return Err(format!("{} has not said which models it offers yet. Open the model menu to check it is signed in.", choice.provider.label()));
        }
        if let Some(agent) = guard.as_mut() {
            agent.model = choice.model_choice();
            agent.effort = self.model_info(&choice).map_or(Some(choice.effort.clone()), |m| m.effort_for(&choice.effort)).unwrap_or_else(|| choice.effort.clone());
        }
        self.chat_agents.entry(chat.to_string()).or_insert(ChatAgent { choice, session: None });
        Ok(())
    }

    /// Keep the provider's id for a conversation's session, once a turn has given it one.
    fn note_session(&mut self, chat: &str) {
        let Some(talk) = self.talks.get(chat) else { return };
        let Some((provider, id)) = talk.agent.try_lock().ok().and_then(|a| a.as_ref().and_then(|a| Some((a.provider(), a.session_id()?)))) else { return };
        if let Some(record) = self.chat_agents.get_mut(chat)
            && record.session.as_ref() != Some(&(provider, id.clone()))
        {
            record.session = Some((provider, id));
            self.save_layout();
        }
    }

    fn submit(&mut self, text: String, cx: &mut Context<Self>) {
        let text = text.trim().to_string();
        if text.is_empty() || !self.has_key {
            return;
        }
        self.input.update(cx, |i, cx| i.clear(cx));
        if text == "/compact" {
            self.compact(cx);
            return;
        }
        // The Exa key is a setting, not something to say to the model.
        if let Some(key) = text.strip_prefix("/exa").filter(|k| k.is_empty() || k.starts_with(' ')).map(str::trim) {
            if key.len() < 20 {
                Toast::error("No Exa key").description("Write /exa followed by the key from dashboard.exa.ai").show(cx);
            } else {
                match mantis_agent::save_exa_key(key) {
                    Ok(()) => Toast::success("Exa key saved").description("Web search now goes through Exa").show(cx),
                    Err(e) => Toast::error("Could not save the Exa key").description(format!("{e:#}")).show(cx),
                };
            }
            return;
        }
        if self.busy() {
            // Written while a turn runs, a message waits its turn. From the queue it can be
            // handed to the running turn instead, or taken back.
            self.chat_mut().queue.push(text);
            self.touch(Column::Conversation, cx);
            return;
        }
        self.ask(text, cx);
    }

    /// Start a turn in the open conversation with what the person wrote.
    fn ask(&mut self, text: String, cx: &mut Context<Self>) {
        // A conversation takes its name from what is first asked in it, and so does a project
        // still called Untitled.
        if self.chat().turns.is_empty() && !scripted() {
            let title = projects::safe_title(&text);
            if !title.is_empty() {
                if !self.chat_named(&self.chat_id) {
                    let chat = self.chat_id.clone();
                    self.rename_chat(&chat, &title, cx);
                }
                if self.title().starts_with("Untitled") {
                    let id = self.project.clone();
                    self.rename_project(&id, &title, cx);
                }
            }
        }
        let sent = match self.selection_context() {
            Some(ctx) => format!("{ctx}\n{text}"),
            None => text.clone(),
        };
        let chat = self.chat_id.clone();
        self.start_turn(chat, text, sent, cx);
    }

    /// Hand a queued message to the turn that is running: the model reads it at its next step.
    /// With no turn running, it is simply sent.
    fn steer(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.chat().queue.len() {
            return;
        }
        let text = self.chat_mut().queue.remove(index);
        if self.busy() {
            if let Some(talk) = self.talk() {
                talk.steering.say(text.clone());
            }
            self.chat_mut().steering.push(text);
            self.touch(Column::Conversation, cx);
        } else {
            self.ask(text, cx);
        }
    }

    /// Have the agent replace the conversation so far with a summary of it.
    fn compact(&mut self, cx: &mut Context<Self>) {
        if self.busy() || self.chat().turns.is_empty() {
            return;
        }
        let chat = self.chat_id.clone();
        if let Err(e) = self.prepare_agent(&chat) {
            Toast::error("Could not summarize").description(e).show(cx);
            return;
        }
        self.chat_mut().busy = true;
        self.chat_mut().compacting = true;
        self.run_agent(chat, |agent, session, emit| agent.compact_in(session, &emit), cx);
    }

    /// Run one turn in a conversation, which need not stay the open one while it runs.
    fn start_turn(&mut self, path: String, shown: String, sent: String, cx: &mut Context<Self>) {
        if !self.talks.get(&path).is_some_and(|t| self.loaded.contains_key(&t.project)) {
            return;
        }
        if let Err(e) = self.prepare_agent(&path) {
            // What was written goes back where it came from, to send once a model can take it.
            if path == self.chat_id && self.input.read(cx).text().trim().is_empty() {
                self.input.update(cx, |i, cx| i.set_text(&shown, cx));
            }
            Toast::error("No model to send to").description(e).show(cx);
            return;
        }
        let choice = self.chat_choice(&path);
        let chat = self.chats.entry(path.clone()).or_default();
        chat.turns.push(Turn::User(shown));
        chat.busy = true;
        chat.stopped = false;
        let turn = chat.turns.len() as u32;
        // What was asked is kept at once, and opens the turn's trace exactly as it was sent.
        self.keep_chat(&path);
        self.trace(&path, vec![TraceEvent { seq: 0, chat: None, turn, at: mantis_store::now_ms(), kind: "user".into(), data: serde_json::json!({"text": sent, "model": choice.to_json()}) }]);
        if path == self.chat_id {
            self.scroller.scroll_to_end(true);
        }
        self.run_agent(path, move |agent, session, emit| agent.run_turn(&sent, session, emit), cx);
    }

    /// Give a conversation's agent a job on a thread of its own, and take in what it reports until it is done.
    fn run_agent(&mut self, path: String, job: impl FnOnce(&mut Agent, &Arc<Mutex<Session>>, mantis_agent::Emit) -> anyhow::Result<()> + Send + 'static, cx: &mut Context<Self>) {
        let Some(talk) = self.talks.get(&path).cloned() else {
            return;
        };
        let Some(loaded) = self.loaded.get(&talk.project).cloned() else {
            return;
        };
        let (tx, mut rx) = futures::channel::mpsc::unbounded::<AgentEvent>();
        std::thread::spawn(move || {
            let Ok(mut guard) = talk.agent.lock() else {
                return;
            };
            let Some(a) = guard.as_mut() else { return };
            let events = tx.clone();
            if let Err(e) = job(a, &loaded.session, Arc::new(move |ev| drop(events.unbounded_send(ev)))) {
                let _ = tx.unbounded_send(AgentEvent::Error(format!("{e:#}")));
            }
            if let Ok(s) = loaded.session.lock() {
                let _ = s.save();
            }
        });
        cx.spawn(async move |this, cx| {
            while let Some(first) = rx.next().await {
                // Everything that has arrived since the last frame is taken in one go.
                let mut events = vec![first];
                while let Ok(more) = rx.try_recv() {
                    events.push(more);
                }
                let project = path.clone();
                if this.update(cx, |this, cx| this.on_agent_events(&project, events, cx)).is_err() {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| this.end_turn(path, cx));
        })
        .detach();
        cx.notify();
    }

    fn on_agent_events(&mut self, path: &str, events: Vec<AgentEvent>, cx: &mut Context<Self>) {
        let (mut board, mut workspace) = (false, false);
        let turn = self.chats.get(path).map_or(0, |c| c.turns.iter().rposition(|t| matches!(t, Turn::User(_))).map_or(0, |i| i + 1)) as u32;
        self.trace(path, traced(turn, &events));
        if let Some(chat) = self.chats.get_mut(path) {
            for ev in events {
                board |= matches!(ev, AgentEvent::BoardChanged | AgentEvent::ToolDone { .. });
                workspace |= matches!(&ev, AgentEvent::ToolDone { name, .. } if mantis_agent::tools::is_workspace_tool(name));
                // Being stopped is how a turn ends when asked to, not something that went wrong with it.
                if matches!(&ev, AgentEvent::Error(e) if e.starts_with("Stopped")) {
                    chat.stopped = true;
                } else {
                    chat.apply(ev);
                }
            }
        }
        // Only the columns this touches are drawn again: the conversation for every event,
        // the board when the design moved. Another conversation of the open project moves
        // the board too.
        if path == self.chat_id {
            self.touch(Column::Conversation, cx);
        } else {
            self.touch(Column::Rail, cx);
        }
        if self.project_of(path).as_ref() == Some(&self.project) {
            if workspace {
                self.refresh_workspace(cx);
            }
            if board && self.sync(cx) {
                self.touch(Column::Board, cx);
                if self.view.borrow().selected != Pick::None {
                    self.touch(Column::Conversation, cx);
                }
            }
        }
    }

    fn end_turn(&mut self, path: String, cx: &mut Context<Self>) {
        self.note_session(&path);
        let elsewhere = path != self.chat_id;
        let mut turn = 0;
        if let Some(chat) = self.chats.get_mut(&path) {
            chat.finish();
            chat.unseen = elsewhere;
            turn = chat.turns.iter().rposition(|t| matches!(t, Turn::User(_))).map_or(0, |i| i + 1) as u32;
        }
        self.keep_chat(&path);
        self.trace(&path, vec![TraceEvent { seq: 0, chat: None, turn, at: mantis_store::now_ms(), kind: "end".into(), data: serde_json::Value::Null }]);
        self.refresh_projects(cx);
        if self.project_of(&path).as_ref() == Some(&self.project) {
            self.refresh_workspace(cx);
        }
        // What was handed to the turn and never read goes back to the head of the queue.
        let unread = self.talks.get(&path).map(|t| t.steering.take()).unwrap_or_default();
        let next = self.chats.get_mut(&path).and_then(|chat| {
            chat.steering.clear();
            chat.queue.splice(0..0, unread);
            // A turn that was stopped by hand does not start the next one by itself.
            (!chat.stopped && !chat.queue.is_empty()).then(|| chat.queue.remove(0))
        });
        if let Some(text) = next {
            let sent = match self.selection_context().filter(|_| !elsewhere) {
                Some(ctx) => format!("{ctx}\n{text}"),
                None => text.clone(),
            };
            self.start_turn(path, text, sent, cx);
        }
        cx.notify();
    }

    /// Add something that happened to the open conversation, and keep it.
    fn note(&mut self, turn: Turn) {
        self.chat_mut().turns.push(turn);
        self.keep_chat(&self.chat_id);
        self.scroller.scroll_to_end(true);
    }

    // Board actions --------------------------------------------------------------

    /// Route every net, on another thread, and take the result if the design has not moved on.
    fn route(&mut self, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        let (session, version, mut board) = (self.session.clone(), self.design.version, (*self.design.board).clone());
        let toast = Toast::loading("Routing").show(cx);
        let work = cx.background_executor().spawn(async move {
            let routed = route::autoroute(&mut board);
            let mut s = session.lock().map_err(|_| anyhow::anyhow!("the design is unavailable"))?;
            if s.version != version {
                anyhow::bail!("The design changed while it was being routed");
            }
            s.edit(|b, _| {
                *b = board;
                b.record("user", "autoroute", serde_json::to_value(&routed)?);
                Ok(())
            })?;
            let _ = s.save();
            Ok(routed)
        });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(r) if r.nets_failed.is_empty() => Toast::success("Routed").replace(toast, cx),
                    Ok(r) => Toast::error("Could not route").description(r.nets_failed.join(", ")).replace(toast, cx),
                    Err(e) => Toast::error("Could not route").description(format!("{e:#}")).replace(toast, cx),
                }
                this.sync(cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// Write the PCBWay package, on another thread: it runs every check first.
    fn export(&mut self, cx: &mut Context<Self>) {
        let board = self.design.board.clone();
        let name = Some(projects::safe_title(&self.title())).filter(|n| !n.is_empty()).unwrap_or_else(|| "Untitled".into());
        let dir = projects::home().join(format!("{name}-pcbway"));
        let (store, project) = (self.store.clone(), self.project.clone());
        let toast = Toast::loading("Exporting").show(cx);
        let work = cx.background_executor().spawn(async move { export_pcbway(&board, &dir, &ExportOptions::default()) });
        cx.spawn(async move |this, cx| {
            let result = work.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(r) => {
                        mantis_ui::dismiss_toast(toast, cx);
                        cx.reveal_path(&r.gerber_zip);
                        // The package goes into the project's workspace too, so it travels with the project.
                        let zip = r.gerber_zip.clone();
                        store.writer.submit(None, move |api| {
                            let name = zip.file_name().and_then(|n| n.to_str()).unwrap_or("gerbers.zip").to_string();
                            api.write_file(&project, &format!("exports/{name}"), &std::fs::read(&zip)?, "application/zip").map(drop)
                        });
                        this.refresh_workspace(cx);
                        this.note(Turn::Exported { dir: r.dir, zip: r.gerber_zip, files: r.gerber_files.len() + 3 + r.mechanical.len() });
                    }
                    Err(e) => {
                        // The reasons are the failing checks, so show them.
                        this.tab = Tab::Checks;
                        Toast::error("Could not export").description(format!("{e:#}")).replace(toast, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Send the Gerber zip to PCBWay's cart and open the pre-filled order page.
    fn upload(&mut self, zip: PathBuf, cx: &mut Context<Self>) {
        let b = &self.design.board;
        let (w, h, layers) = (to_mm(b.outline.w), to_mm(b.outline.h), b.stackup.copper_layers);
        let task = cx.background_executor().spawn(async move { pricing::upload_to_pcbway(&zip, w, h, layers) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(url) => {
                        cx.open_url(&url);
                        this.note(Turn::Link(url));
                    }
                    Err(e) => drop(Toast::error("Could not upload").description(format!("{e:#}")).show(cx)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn undo(&mut self, _: &Undo, _: &mut Window, cx: &mut Context<Self>) {
        // Not while a turn has the design: this must never wait for it.
        let session = self.session.clone();
        if !self.busy()
            && let Ok(mut s) = session.try_lock()
        {
            s.undo();
            drop(s);
            self.sync(cx);
            cx.notify();
        }
    }

    /// Replay the gravity test in the view, starting with the way up that shows the most.
    /// If the test for this version of the design is still running, the replay starts when it is done.
    fn gravity(&mut self, way: Option<usize>, cx: &mut Context<Self>) {
        match self.current().map(|d| d.gravity.clone()) {
            Some(Some(report)) => {
                let run = way.unwrap_or_else(|| report.worst_run());
                self.view.borrow_mut().start_play(&self.design.board, self.design.version, report, run);
            }
            // Nothing in this design could come loose.
            Some(None) => {}
            None => {
                self.wants_gravity = Some(way);
                self.derive(cx);
            }
        }
        cx.notify();
    }

    // Pointer ----------------------------------------------------------------------

    fn stage_down(&mut self, ev: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.stage_focus);
        let flat = self.view.borrow().mode == ViewMode::Layout;
        let left = ev.button == MouseButton::Left;
        // Dragging what is already selected moves it; anything else moves the camera.
        let under = Self::subject(self.view.borrow().pick_at(ev.position));
        if ev.button == MouseButton::Right {
            // The menu that is about to open is for whatever is under the pointer.
            self.menu_target = under;
            if under != Pick::None && self.view.borrow().play.is_none() {
                self.view.borrow_mut().selected = under;
            }
            cx.notify();
            return;
        }
        // A replay is for looking at: the pointer only moves the camera.
        let replaying = self.view.borrow().play.is_some();
        let grab = if left && !ev.modifiers.shift && !replaying { self.begin_grab(ev.position, under) } else { None };
        let wire = if left && !flat && grab.is_none() && !replaying { self.grab_wire(ev.position) } else { None };
        self.drag = Some(Drag { last: ev.position, moved: false, pan: flat || ev.modifiers.shift || !left, wire, grab });
    }

    /// If the pointer is on a wire, take hold of it. Returns the height the
    /// held point starts at, which is the plane it is dragged in.
    fn grab_wire(&mut self, pos: Point<Pixels>) -> Option<f32> {
        let Pick::Wire(wi) = self.view.borrow().pick_at(pos) else {
            return None;
        };
        if self.busy() {
            return None;
        }
        let mut view = self.view.borrow_mut();
        if !view.hold_wire(&self.design.board, wi, pos) {
            return None;
        }
        view.live.as_ref().map(|l| l.target[2] as f32)
    }

    fn stage_move(&mut self, ev: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.drag.as_ref().is_some_and(|d| d.grab.is_some()) {
            let mut d = self.drag.take().unwrap();
            let mut g = d.grab.take().unwrap();
            if ev.pressed_button.is_none() {
                // The button was released outside the view.
                self.end_grab(g, cx);
                return;
            }
            d.moved |= self.move_grab(&mut g, ev.position, ev.modifiers.alt, cx);
            d.last = ev.position;
            d.grab = Some(g);
            self.drag = Some(d);
            return;
        }
        let mut view = self.view.borrow_mut();
        if let Some(d) = &mut self.drag {
            if ev.pressed_button.is_none() {
                self.drag = None;
                return;
            }
            let (dx, dy) = (f32::from(ev.position.x - d.last.x), f32::from(ev.position.y - d.last.y));
            if dx.abs() + dy.abs() < 0.5 {
                return;
            }
            d.moved = true;
            d.last = ev.position;
            if let Some(z) = d.wire.as_mut() {
                // Option-drag lifts the point; a plain drag slides it at its height.
                if ev.modifiers.alt {
                    let per_px = view.camera.as_ref().map_or(0.05, |c| c.dist / 1100.0);
                    *z -= dy * per_px;
                }
                let (at, cavity, z) = (view.plane_point(ev.position, *z), view.cavity(), *z);
                if let (Some(at), Some(live)) = (at, view.live.as_mut()) {
                    // Aim for where the pointer is, kept to places a wire can be. The
                    // wire itself decides how far it can follow: it has a fixed length.
                    live.target = mantis_core::wires::reachable(&self.design.board, cavity, [at[0] as f64, at[1] as f64, z as f64], live.rope.radius);
                    live.moved = true;
                }
                drop(view);
                self.touch(Column::Board, cx);
                return;
            }
            let (scale, fh) = (view.scale, view.frame_height());
            if let Some(cam) = view.camera.as_mut() {
                if d.pan { cam.pan(dx * scale, dy * scale, fh) } else { cam.orbit(dx, dy) }
            }
            view.hovered = Pick::None;
            drop(view);
            // Turning the view is the board's business alone; nothing else is drawn again.
            self.touch(Column::Board, cx);
        } else {
            let hit = match view.pick_at(ev.position) {
                Pick::Board => Pick::None,
                p => p,
            };
            if hit != view.hovered {
                view.hovered = hit;
                drop(view);
                self.touch(Column::Board, cx);
            }
        }
    }

    fn stage_up(&mut self, ev: &MouseUpEvent, _: &mut Window, cx: &mut Context<Self>) {
        let mut d = self.drag.take();
        if let Some(g) = d.as_mut().and_then(|d| d.grab.take()) {
            self.end_grab(g, cx);
        }
        if d.as_ref().is_some_and(|d| d.wire.is_some()) {
            // Let go: the wire keeps the length it had, the grip it was given and the shape it reached.
            let live = self.view.borrow_mut().live.take();
            if let (Some(live), Ok(mut s)) = (live, self.session.lock()) {
                let release = !live.moved && ev.modifiers.alt;
                if live.moved || release {
                    let _ = s.edit(|b, _| {
                        let Some(w) = b.wires.get_mut(live.wire) else {
                            return Ok(());
                        };
                        if release {
                            // Option-click lets the whole wire go back to its natural shape.
                            w.waypoints.clear();
                            w.hold_at.clear();
                            w.shape.clear();
                        } else {
                            let holds = live.rope.holds();
                            w.length_mm = Some(live.rope.length());
                            w.hold_at = holds.iter().map(|h| h.0).collect();
                            w.waypoints = holds.iter().map(|h| h.1).collect();
                            w.shape = live.rope.pts.clone();
                        }
                        let name = w.name.clone();
                        b.record("user", "shape_wire", serde_json::json!({"wire": name}));
                        Ok(())
                    });
                    let _ = s.save();
                }
            }
            cx.notify();
        }
        if let Some(d) = d
            && !d.moved
            && ev.button == MouseButton::Left
        {
            let pick = self.view.borrow().pick_at(ev.position);
            self.select(pick, cx);
        }
    }

    fn stage_scroll(&mut self, ev: &ScrollWheelEvent, _: &mut Window, cx: &mut Context<Self>) {
        let dy = match ev.delta {
            ScrollDelta::Pixels(p) => f32::from(p.y),
            ScrollDelta::Lines(l) => l.y * 24.0,
        };
        if let Some(cam) = self.view.borrow_mut().camera.as_mut() {
            cam.zoom((-dy * 0.004).exp());
        }
        self.touch(Column::Board, cx);
    }
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let started = std::time::Instant::now();
        let columns = self.shell(window);
        frame_built(started);
        mantis_ui::root(cx)
            .size_full()
            .flex()
            .track_focus(&self.focus)
            .key_context("Workspace")
            .on_action(cx.listener(Self::undo))
            // A drag of the board panel's edge is followed wherever the pointer goes.
            .on_mouse_move(cx.listener(Self::resize_move))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, cx| this.resize_end(cx)))
            .when(self.resizing.is_some(), |d| d.cursor_col_resize())
            // Takes no room; it is what lets a toast show from anywhere.
            .child(mantis_ui::toaster(cx))
            .child(columns)
            .child(self.sidebar_control(window, cx))
            .child(self.upload_dialog(cx))
            .child(self.delete_dialog(cx))
            .child(self.project_dialog(window, cx))
    }
}
