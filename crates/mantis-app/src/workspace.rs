//! The main window: projects down the left, the conversation in the middle,
//! the live board on the right.

use crate::projects;
use crate::transcript::{Call, Chat, Part, Step, Turn, Working};
use crate::viewport::Viewport;
use futures::StreamExt;
use gpui::{
    App, ClickEvent, Context, Entity, FocusHandle, Focusable, Hsla, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Rgba, ScrollDelta, ScrollWheelEvent,
    Subscription, Window, actions, prelude::*, px,
};
use mantis_agent::{Agent, AgentEvent, ModelChoice, Session};
use mantis_core::board::Layer;
use mantis_core::check::{Severity, TIERS};
use mantis_core::geom::to_mm;
use mantis_core::{Board, route};
use mantis_fab::{ExportOptions, bom, export_pcbway, pricing};
use mantis_render::{CaseView, Pick, ViewMode};
use mantis_ui::{Changed, MessageScrollerHandle, Mode, Submitted, TextInput, Textarea, Toast, tween};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

mod edit;
mod markdown;
mod panel;
mod shell;
mod sidebar;
mod stage;
mod thread;
mod ui;

use thread::Effort;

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

/// A project that has been opened this run: its design, and the agent working on it.
/// One stays loaded when another is opened, so a turn can finish in the background.
#[derive(Clone)]
struct Loaded {
    session: Arc<Mutex<Session>>,
    agent: Arc<Mutex<Option<Agent>>>,
    /// Set to end the running turn.
    stop: Arc<AtomicBool>,
}

pub struct Workspace {
    /// The project that is open, and what is loaded for it.
    path: PathBuf,
    session: Arc<Mutex<Session>>,
    agent: Arc<Mutex<Option<Agent>>>,
    stop: Arc<AtomicBool>,
    /// Every project opened this run, the open one included, and each one's conversation.
    loaded: HashMap<PathBuf, Loaded>,
    chats: HashMap<PathBuf, Chat>,
    /// What the sidebar lists.
    projects: Vec<projects::Entry>,
    has_key: bool,
    key_error: Option<String>,
    input: Entity<Textarea>,
    /// The field the API key is pasted into before there is one.
    key_input: Entity<TextInput>,
    search_input: Entity<TextInput>,
    rename_input: Entity<TextInput>,
    /// A message typed while a turn was running, sent once it has stopped.
    queued: Option<(PathBuf, String)>,
    effort: Effort,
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
    // The sidebar.
    sidebar_collapsed: bool,
    searching: bool,
    renaming: Option<PathBuf>,
    /// The project the right-click menu is about, and the one waiting on "Delete this project?".
    menu_project: Option<PathBuf>,
    pending_delete: Option<PathBuf>,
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

/// True for a run that only takes a picture, which must leave what is saved alone.
fn scripted() -> bool {
    std::env::var_os("MANTIS_SNAPSHOT").is_some() || std::env::var_os("MANTIS_STATE").is_some()
}

/// Where the window's layout is remembered between runs.
fn layout_path() -> Option<PathBuf> {
    Some(mantis_agent::config_path()?.with_file_name("window.json"))
}

/// The project to open when none is named: the one open last time, if it is still there.
pub fn last_project() -> Option<PathBuf> {
    let text = std::fs::read_to_string(layout_path()?).ok()?;
    let saved: serde_json::Value = serde_json::from_str(&text).ok()?;
    Some(PathBuf::from(saved["project"].as_str()?)).filter(|p| p.join("board.json").exists())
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
    pub fn new(session: Session, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let key = mantis_agent::anthropic_key();
        let has_key = key.is_some();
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
        let search_input = bare("Search projects", window, cx);
        let rename_input = bare("", window, cx);
        let rename_focus = rename_input.focus_handle(cx);
        let subs = vec![
            cx.subscribe(&input, |this, _, ev: &Submitted, cx| this.submit(ev.0.clone(), cx)),
            // What is typed decides whether the button sends or stops.
            cx.subscribe(&input, |_, _, _: &Changed, cx| cx.notify()),
            cx.subscribe(&key_input, |this, _, ev: &Submitted, cx| this.save_key(ev.0.clone(), cx)),
            cx.subscribe(&search_input, |_, _, _: &Changed, cx| cx.notify()),
            cx.subscribe(&rename_input, |this, _, ev: &Submitted, cx| this.commit_rename(ev.0.clone(), cx)),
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
        let path = session.path.clone().unwrap_or_else(|| projects::home().join("Untitled.mantis"));
        let chat = Chat::load(&path);
        let stop = Arc::new(AtomicBool::new(false));
        let first = Loaded {
            session: Arc::new(Mutex::new(session)),
            agent: Arc::new(Mutex::new(key.map(|k| Agent::new(ModelChoice::default(), k).with_cancel(stop.clone()).with_transcript(chat.spoken())))),
            stop,
        };
        let mut ws = Workspace {
            path: path.clone(),
            session: first.session.clone(),
            agent: first.agent.clone(),
            stop: first.stop.clone(),
            loaded: HashMap::from([(path.clone(), first)]),
            chats: HashMap::from([(path, chat)]),
            projects: Vec::new(),
            has_key,
            key_error: None,
            input,
            key_input,
            search_input,
            rename_input,
            queued: None,
            effort: Effort::Standard,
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
            param_generation: 0,
            rebuilding: 0,
            sidebar_collapsed: false,
            searching: false,
            renaming: None,
            menu_project: None,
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
        ws.refresh_projects();
        ws.upgrade_parts();
        // Parts' models and datasheets arrive in the background, and the list of projects
        // follows what is on disk.
        cx.spawn(async move |this, cx| {
            let mut ticks = 0u32;
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(600)).await;
                ticks += 1;
                let alive = this.update(cx, |this, cx| {
                    let fetched = this.view.borrow().fetched.swap(false, Ordering::SeqCst);
                    if ticks.is_multiple_of(8) {
                        let before = std::mem::take(&mut this.projects);
                        this.refresh_projects();
                        if before != this.projects {
                            cx.notify();
                        }
                    }
                    if fetched {
                        cx.notify();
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
            let Ok(board) = session.lock().map(|s| s.board.clone()) else { return };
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

    // The open project's conversation ---------------------------------------------------

    fn chat(&self) -> &Chat {
        self.chats.get(&self.path).expect("the open project has a conversation")
    }

    fn chat_mut(&mut self) -> &mut Chat {
        self.chats.entry(self.path.clone()).or_default()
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

    fn set_effort(&mut self, effort: Effort) {
        self.effort = effort;
        self.save_layout();
    }

    // The window's layout, kept between runs ----------------------------------------------

    fn load_layout(&mut self) {
        if scripted() {
            return;
        }
        let Some(saved) = layout_path().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok()) else { return };
        self.sidebar_collapsed = saved["sidebar_collapsed"].as_bool().unwrap_or(false);
        self.board_open = saved["board_open"].as_bool().unwrap_or(true);
        self.board_wide = saved["board_wide"].as_bool().unwrap_or(false) && self.board_open;
        self.board_width = saved["board_width"].as_f64().map(|w| w as f32);
        self.effort = match saved["effort"].as_str() {
            Some("Fast") => Effort::Fast,
            Some("Max") => Effort::Max,
            _ => Effort::Standard,
        };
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
            "effort": self.effort.label(),
            "project": self.path,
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

    // Projects -------------------------------------------------------------------------

    fn refresh_projects(&mut self) {
        self.projects = projects::list(&projects::home());
        // A project opened from somewhere else is still listed while it is open.
        if !self.projects.iter().any(|p| p.path == self.path) {
            self.projects.insert(0, projects::Entry { title: projects::title_of(&self.path), modified: std::time::SystemTime::now(), path: self.path.clone() });
        }
    }

    fn set_searching(&mut self, open: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.searching = open;
        if open {
            window.focus(&self.search_input.focus_handle(cx));
        } else {
            self.search_input.update(cx, |input, cx| input.clear(cx));
        }
    }

    /// Load a project, or find it if it has been opened before.
    fn load(&mut self, path: &Path) -> anyhow::Result<Loaded> {
        if let Some(loaded) = self.loaded.get(path) {
            return Ok(loaded.clone());
        }
        let session = Session::new(Board::load(path)?, Some(path.to_path_buf()));
        let chat = Chat::load(path);
        let stop = Arc::new(AtomicBool::new(false));
        // The agent picks the conversation up from what was said, without the working behind it.
        let agent = mantis_agent::anthropic_key().map(|k| Agent::new(ModelChoice::default(), k).with_cancel(stop.clone()).with_transcript(chat.spoken()));
        let loaded = Loaded { session: Arc::new(Mutex::new(session)), agent: Arc::new(Mutex::new(agent)), stop };
        self.loaded.insert(path.to_path_buf(), loaded.clone());
        self.chats.insert(path.to_path_buf(), chat);
        Ok(loaded)
    }

    fn open_project(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if path == self.path {
            return;
        }
        let loaded = match self.load(&path) {
            Ok(loaded) => loaded,
            Err(e) => {
                Toast::error("Could not open the project").description(format!("{e:#}")).show(cx);
                return;
            }
        };
        (self.session, self.agent, self.stop) = (loaded.session, loaded.agent, loaded.stop);
        self.path = path;
        self.chat_mut().unseen = false;
        // The board view, its selection and the transcript's place all belong to the project.
        self.view = Rc::new(RefCell::new(Viewport::new()));
        self.scroller = MessageScrollerHandle::new();
        self.drag = None;
        self.menu_target = Pick::None;
        self.param_edits.clear();
        self.renaming = None;
        self.copied = None;
        self.input.update(cx, |input, cx| input.clear(cx));
        self.upgrade_parts();
        self.save_layout();
        self.focus_input(window, cx);
        cx.notify();
    }

    fn new_project(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match projects::create(&projects::home(), "Untitled") {
            Ok(path) => {
                self.refresh_projects();
                self.open_project(path, window, cx);
            }
            Err(e) => drop(Toast::error("Could not start a project").description(format!("{e:#}")).show(cx)),
        }
    }

    fn begin_rename(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let title = projects::title_of(&path);
        self.rename_input.update(cx, |input, cx| input.set_text(&title, cx));
        self.renaming = Some(path);
        window.focus(&self.rename_input.focus_handle(cx));
        cx.notify();
    }

    fn commit_rename(&mut self, title: String, cx: &mut Context<Self>) {
        let Some(path) = self.renaming.take() else { return };
        if title.trim().is_empty() || title.trim() == projects::title_of(&path) {
            cx.notify();
            return;
        }
        if let Err(e) = self.move_project(&path, &title) {
            Toast::error("Could not rename the project").description(format!("{e:#}")).show(cx);
        }
        cx.notify();
    }

    /// Give a project a new name: its folder, and everything here that knows it by the old one.
    fn move_project(&mut self, path: &Path, title: &str) -> anyhow::Result<PathBuf> {
        if self.chats.get(path).is_some_and(|c| c.busy) {
            anyhow::bail!("Wait for the turn to finish, or stop it");
        }
        let to = projects::rename(path, title)?;
        if let Some(loaded) = self.loaded.remove(path) {
            if let Ok(mut s) = loaded.session.lock() {
                s.path = Some(to.clone());
                s.board.name = projects::title_of(&to);
                let _ = s.save();
            }
            self.loaded.insert(to.clone(), loaded);
        }
        if let Some(chat) = self.chats.remove(path) {
            self.chats.insert(to.clone(), chat);
        }
        if self.path == path {
            self.path = to.clone();
            self.save_layout();
        }
        self.refresh_projects();
        Ok(to)
    }

    fn delete_project(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        if self.chats.get(&path).is_some_and(|c| c.busy) {
            Toast::error("Could not delete the project").description("Wait for the turn to finish, or stop it").show(cx);
            return;
        }
        if path == self.path {
            // Something else has to be open: the next project, or a new one if this was the last.
            let next = self.projects.iter().map(|p| p.path.clone()).find(|p| *p != path);
            match next.map(Ok).unwrap_or_else(|| projects::create(&projects::home(), "Untitled")) {
                Ok(next) => self.open_project(next, window, cx),
                Err(e) => {
                    Toast::error("Could not delete the project").description(format!("{e:#}")).show(cx);
                    return;
                }
            }
            if self.path == path {
                return;
            }
        }
        match projects::trash(&path) {
            Ok(()) => {
                self.loaded.remove(&path);
                self.chats.remove(&path);
            }
            Err(e) => drop(Toast::error("Could not delete the project").description(format!("{e:#}")).show(cx)),
        }
        self.refresh_projects();
    }

    /// A conversation that has been read, with thinking, calls, an answer and what followed it.
    fn sample_chat() -> Vec<Turn> {
        use crate::transcript::CallState;
        let call = |name: &str, input: serde_json::Value, state: CallState, summary: &str, detail: &str| Call { name: name.into(), input: Some(input), state, summary: summary.into(), detail: detail.into(), open: false };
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
                Some(("select", refdes)) => {
                    let found = self.session.lock().ok().and_then(|s| s.board.comp_index(refdes));
                    if let Some(i) = found {
                        self.view.borrow_mut().selected = Pick::Component(i);
                    }
                }
                Some(("tab", "parts")) => self.tab = Tab::Parts,
                Some(("tab", "model")) => self.tab = Tab::Model,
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
                                if let Ok(s) = this.session.lock()
                                    && let Some(wi) = s.board.wires.iter().position(|w| w.name == name)
                                {
                                    this.view.borrow_mut().hold_wire_near(&s.board, wi, [v[0], v[1], v[2]]);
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
                        let found = self.session.lock().ok().and_then(|s| s.board.comp_index(refdes));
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
                Some(("rename", _)) => {
                    let path = self.path.clone();
                    self.begin_rename(path, window, cx);
                }
                Some(("delete", _)) => self.pending_delete = Some(self.path.clone()),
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
        let Some(path) = std::env::var_os("MANTIS_SNAPSHOT").map(PathBuf::from) else { return };
        let id = crate::snapshot::window_id(window);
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
        cx.spawn(async move |_, cx| {
            let wait = std::env::var("MANTIS_SNAPSHOT_DELAY").ok().and_then(|v| v.parse().ok()).unwrap_or(1800);
            cx.background_executor().timer(std::time::Duration::from_millis(wait)).await;
            let result = match id {
                Some(id) => crate::snapshot::capture(id, &path),
                None => Err(anyhow::anyhow!("no window id")),
            };
            match result {
                Ok(()) => println!("snapshot {}", path.display()),
                Err(e) => eprintln!("snapshot failed: {e:#}"),
            }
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
                        let s = this.session.lock().ok()?;
                        let c = s.board.comp(arg)?;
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
        let s = self.session.lock().ok()?;
        let b = &s.board;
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
                    mantis_core::board::ScrewHead::Pan => format!("pan head · {} mm long", to_mm(m.length)),
                    mantis_core::board::ScrewHead::Countersunk => format!("countersunk · {} mm long", to_mm(m.length)),
                    mantis_core::board::ScrewHead::Socket => format!("socket cap · {} mm long", to_mm(m.length)),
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
        let s = self.session.lock().ok()?;
        let b = &s.board;
        Some(match pick {
            Pick::Component(i) => format!("[Selected component {}]", b.components.get(i)?.refdes),
            Pick::Pad { comp, pad } => {
                let (c, p) = b.pad(comp, pad)?;
                format!("[Selected pad {} of component {}, net {}]", p.name, c.refdes, c.pins.get(&p.name).map(String::as_str).unwrap_or("none"))
            }
            Pick::Track(i) => format!("[Selected track on net {}]", b.tracks.get(i)?.net),
            Pick::Via(i) => format!("[Selected via on net {}]", b.vias.get(i)?.net),
            Pick::Mechanical(i) => format!("[Selected off-board item {}]", b.mechanicals.get(i)?.name),
            Pick::Mount(i) => format!("[Selected mounting hole {}]", b.mount_holes.get(i)?.name),
            Pick::Wire(i) => format!("[Selected wire {}]", b.wires.get(i)?.name),
            Pick::Piece(i) => format!("[Selected enclosure piece {}]", mantis_core::mech::build(b)?.pieces.get(i)?.name),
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
                // Every project opened so far gets an agent; none can be mid-turn without a key.
                for (path, loaded) in &self.loaded {
                    let spoken = self.chats.get(path).map(Chat::spoken).unwrap_or_default();
                    if let Ok(mut agent) = loaded.agent.try_lock() {
                        *agent = Some(Agent::new(ModelChoice::default(), text.clone()).with_cancel(loaded.stop.clone()).with_transcript(spoken));
                    }
                }
                self.has_key = true;
                self.key_error = None;
                self.key_input.update(cx, |i, cx| i.clear(cx));
            }
            Err(e) => self.key_error = Some(format!("{e:#}")),
        }
        cx.notify();
    }

    fn submit(&mut self, text: String, cx: &mut Context<Self>) {
        let text = text.trim().to_string();
        if text.is_empty() || !self.has_key {
            return;
        }
        self.input.update(cx, |i, cx| i.clear(cx));
        if self.busy() {
            // Sending while an answer is being written stops it and asks this instead.
            self.stop.store(true, Ordering::SeqCst);
            self.queued = Some((self.path.clone(), text));
            cx.notify();
            return;
        }
        // A project still called Untitled takes its name from what is first asked of it.
        if projects::title_of(&self.path).starts_with("Untitled") && self.chat().turns.is_empty() && !scripted() {
            let title = projects::safe_title(&text);
            let path = self.path.clone();
            if !title.is_empty() {
                let _ = self.move_project(&path, &title);
            }
        }
        let sent = match self.selection_context() {
            Some(ctx) => format!("{ctx}\n{text}"),
            None => text.clone(),
        };
        let path = self.path.clone();
        self.start_turn(path, text, sent, cx);
    }

    /// Run one turn in a project, which need not stay the open one while it runs.
    fn start_turn(&mut self, path: PathBuf, shown: String, sent: String, cx: &mut Context<Self>) {
        let Some(loaded) = self.loaded.get(&path).cloned() else { return };
        let chat = self.chats.entry(path.clone()).or_default();
        chat.turns.push(Turn::User(shown));
        chat.busy = true;
        if path == self.path {
            self.scroller.scroll_to_end(true);
        }

        let (tx, mut rx) = futures::channel::mpsc::unbounded::<AgentEvent>();
        let effort = self.effort.level();
        std::thread::spawn(move || {
            let Ok(mut guard) = loaded.agent.lock() else { return };
            let Some(a) = guard.as_mut() else { return };
            a.effort = effort.to_string();
            let events = tx.clone();
            if let Err(e) = a.run_turn(&sent, &loaded.session, Arc::new(move |ev| drop(events.unbounded_send(ev)))) {
                let _ = tx.unbounded_send(AgentEvent::Error(format!("{e:#}")));
            }
            if let Ok(s) = loaded.session.lock() {
                let _ = s.save();
            }
        });
        cx.spawn(async move |this, cx| {
            while let Some(ev) = rx.next().await {
                let project = path.clone();
                if this.update(cx, |this, cx| this.on_agent_event(&project, ev, cx)).is_err() {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| this.end_turn(path, cx));
        })
        .detach();
        cx.notify();
    }

    fn on_agent_event(&mut self, path: &Path, ev: AgentEvent, cx: &mut Context<Self>) {
        // Being stopped is how a turn ends when asked to, not something that went wrong with it.
        let stopped = matches!(&ev, AgentEvent::Error(e) if e.starts_with("Stopped"));
        if let Some(chat) = self.chats.get_mut(path)
            && !stopped
        {
            chat.apply(ev);
        }
        cx.notify();
    }

    fn end_turn(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let elsewhere = path != self.path;
        if let Some(chat) = self.chats.get_mut(&path) {
            chat.finish();
            chat.unseen = elsewhere;
            let _ = chat.save(&path);
        }
        self.refresh_projects();
        if let Some((project, text)) = self.queued.take_if(|(project, _)| *project == path) {
            let sent = match self.selection_context().filter(|_| !elsewhere) {
                Some(ctx) => format!("{ctx}\n{text}"),
                None => text.clone(),
            };
            self.start_turn(project, text, sent, cx);
        }
        cx.notify();
    }

    /// Add something that happened to the open conversation, and keep it.
    fn note(&mut self, turn: Turn) {
        let path = self.path.clone();
        let chat = self.chat_mut();
        chat.turns.push(turn);
        let _ = chat.save(&path);
        self.scroller.scroll_to_end(true);
    }

    // Board actions --------------------------------------------------------------

    fn route(&mut self, cx: &mut Context<Self>) {
        let result = self.session.lock().unwrap().edit(|b, _| {
            let r = route::autoroute(b);
            b.record("user", "autoroute", serde_json::to_value(&r)?);
            Ok(r)
        });
        match result {
            Ok(r) if r.nets_failed.is_empty() => drop(Toast::success("Routed").show(cx)),
            Ok(r) => drop(Toast::error("Could not route").description(r.nets_failed.join(", ")).show(cx)),
            Err(e) => drop(Toast::error("Could not route").description(format!("{e:#}")).show(cx)),
        }
        let _ = self.session.lock().unwrap().save();
        cx.notify();
    }

    fn export(&mut self, cx: &mut Context<Self>) {
        let (board, dir) = {
            let s = self.session.lock().unwrap();
            let dir = match &s.path {
                Some(p) => p.with_file_name(format!("{}-pcbway", p.file_stem().and_then(|f| f.to_str()).unwrap_or("board"))),
                None => std::env::temp_dir().join("mantis-pcbway"),
            };
            (s.board.clone(), dir)
        };
        match export_pcbway(&board, &dir, &ExportOptions::default()) {
            Ok(r) => {
                cx.reveal_path(&r.gerber_zip);
                self.note(Turn::Exported { dir: r.dir, zip: r.gerber_zip, files: r.gerber_files.len() + 3 + r.mechanical.len() });
            }
            Err(e) => {
                // The reasons are the failing checks, so show them.
                self.tab = Tab::Checks;
                Toast::error("Could not export").description(format!("{e:#}")).show(cx);
            }
        }
        cx.notify();
    }

    /// Send the Gerber zip to PCBWay's cart and open the pre-filled order page.
    fn upload(&mut self, zip: PathBuf, cx: &mut Context<Self>) {
        let (w, h, layers) = {
            let s = self.session.lock().unwrap();
            (to_mm(s.board.outline.w), to_mm(s.board.outline.h), s.board.stackup.copper_layers)
        };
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
        if !self.busy() {
            self.session.lock().unwrap().undo();
            cx.notify();
        }
    }

    /// Replay the gravity test in the view, starting with the way up that shows the most.
    fn gravity(&mut self, way: Option<usize>, cx: &mut Context<Self>) {
        if let Ok(mut s) = self.session.lock()
            && let Some(report) = s.gravity()
        {
            let run = way.unwrap_or_else(|| report.worst_run());
            self.view.borrow_mut().start_play(&s.board, s.version, report, run);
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
        let Pick::Wire(wi) = self.view.borrow().pick_at(pos) else { return None };
        if self.busy() {
            return None;
        }
        let s = self.session.lock().ok()?;
        let mut view = self.view.borrow_mut();
        if !view.hold_wire(&s.board, wi, pos) {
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
                if let (Some(at), Ok(s), Some(live)) = (at, self.session.lock(), view.live.as_mut()) {
                    // Aim for where the pointer is, kept to places a wire can be. The
                    // wire itself decides how far it can follow: it has a fixed length.
                    live.target = mantis_core::wires::reachable(&s.board, cavity, [at[0] as f64, at[1] as f64, z as f64], live.rope.radius);
                    live.moved = true;
                }
                cx.notify();
                return;
            }
            let (scale, fh) = (view.scale, view.frame_height());
            if let Some(cam) = view.camera.as_mut() {
                if d.pan { cam.pan(dx * scale, dy * scale, fh) } else { cam.orbit(dx, dy) }
            }
            view.hovered = Pick::None;
            cx.notify();
        } else {
            let hit = match view.pick_at(ev.position) {
                Pick::Board => Pick::None,
                p => p,
            };
            if hit != view.hovered {
                view.hovered = hit;
                cx.notify();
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
                        let Some(w) = b.wires.get_mut(live.wire) else { return Ok(()) };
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
        cx.notify();
    }

}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A held wire or a replay is a running simulation: keep drawing frames while it moves.
        if self.view.borrow_mut().animating() {
            window.request_animation_frame();
        }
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
            .child(self.shell(window, cx))
            .child(self.sidebar_control(window, cx))
            .child(self.upload_dialog(cx))
            .child(self.delete_dialog(cx))
    }
}
