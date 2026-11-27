//! The main window: chat on the left, the live board on the right.

use crate::text_input::{Submitted, TextInput};
use crate::theme::Theme;
use crate::viewport::Viewport;
use futures::StreamExt;
use gpui::{
    App, ClickEvent, Context, Div, Entity, FocusHandle, Focusable, FontWeight, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point,
    Rgba, ScrollDelta, ScrollHandle, ScrollWheelEvent, SharedString, Stateful, Subscription, Window, actions, canvas, div, prelude::*, px, rgb,
};
use mantis_agent::{Agent, AgentEvent, ModelChoice, Session};
use mantis_core::board::Layer;
use mantis_core::check::{Severity, TIERS};
use mantis_core::geom::to_mm;
use mantis_core::route;
use mantis_fab::{ExportOptions, bom, export_pcbway, pricing};
use mantis_render::{CaseView, Pick, ViewMode};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

mod edit;

actions!(mantis, [Undo, Quit, DeleteSelection, RotateSelection, Deselect, NudgeLeft, NudgeRight, NudgeUp, NudgeDown]);

#[derive(Clone, Copy, PartialEq)]
enum ToolState {
    Running,
    Ok,
    Failed,
}

enum Item {
    User(String),
    Assistant(String),
    Tool { name: String, state: ToolState, summary: String },
    Error(String),
    Exported { dir: PathBuf, zip: PathBuf, files: usize },
    Link(String),
}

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

pub struct Workspace {
    session: Arc<Mutex<Session>>,
    agent: Arc<Mutex<Option<Agent>>>,
    has_key: bool,
    key_error: Option<String>,
    items: Vec<Item>,
    busy: bool,
    /// Set to end the running turn after its current step.
    stop: Arc<std::sync::atomic::AtomicBool>,
    input: Entity<TextInput>,
    view: Rc<RefCell<Viewport>>,
    tab: Tab,
    drag: Option<Drag>,
    chat_scroll: ScrollHandle,
    theme: Theme,
    focus: FocusHandle,
    /// Takes the keyboard while the pointer is working in the board view.
    stage_focus: FocusHandle,
    menu: Option<edit::Menu>,
    _subs: Vec<Subscription>,
}

fn tool_label(name: &str) -> &'static str {
    match name {
        "get_board" => "Read board",
        "list_blocks" => "List blocks",
        "search_parts" => "Search parts",
        "get_part" => "Read part",
        "add_part" => "Add part",
        "connect" => "Connect",
        "remove_component" => "Remove",
        "read_datasheet" => "Datasheet",
        "add_mechanical" => "Add item",
        "add_mount_hole" => "Add hole",
        "set_enclosure" => "Enclosure",
        "add_wire" => "Add wire",
        "remove_wire" => "Remove wire",
        "get_enclosure" => "Read enclosure",
        "remove_mount_hole" => "Remove hole",
        "remove_mechanical" => "Remove item",
        "set_pin_role" => "Pin role",
        "auto_place" => "Place",
        "add_block" => "Add block",
        "remove_block" => "Remove block",
        "move_component" => "Move",
        "set_board" => "Board",
        "set_intent" => "Intent",
        "connect_pin" => "Connect",
        "inspect" => "Inspect",
        "autoroute" => "Route",
        "run_checks" => "Check",
        "waive_check" => "Waive",
        "quote" => "Quote",
        "refresh_prices" => "Prices",
        "export_pcbway" => "Export",
        "undo" => "Undo",
        _ => "Tool",
    }
}

/// Exact money: four decimals under a dollar so a real cost never shows as $0.00.
fn money(v: f64) -> String {
    if v < 1.0 { format!("${v:.4}") } else { format!("${v:.2}") }
}

fn bytes(c: Rgba) -> [u8; 3] {
    [(c.r * 255.0) as u8, (c.g * 255.0) as u8, (c.b * 255.0) as u8]
}

impl Workspace {
    pub fn new(session: Session, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let theme = Theme::for_appearance(window.appearance());
        let key = mantis_agent::anthropic_key();
        let has_key = key.is_some();
        let input = cx.new(|cx| TextInput::new("", cx));
        let subs = vec![
            cx.subscribe(&input, |this, _, ev: &Submitted, cx| this.submit(ev.0.clone(), cx)),
            cx.observe_window_appearance(window, |this, window, cx| {
                if std::env::var_os("MANTIS_STATE").is_none_or(|v| !v.to_string_lossy().contains("theme=")) {
                    this.theme = Theme::for_appearance(window.appearance());
                }
                this.sync_input(cx);
                cx.notify();
            }),
        ];
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ws = Workspace {
            session: Arc::new(Mutex::new(session)),
            agent: Arc::new(Mutex::new(key.map(|k| Agent::new(ModelChoice::default(), k).with_cancel(stop.clone())))),
            stop,
            has_key,
            key_error: None,
            items: Vec::new(),
            busy: false,
            input,
            view: Rc::new(RefCell::new(Viewport::new())),
            tab: Tab::Checks,
            drag: None,
            chat_scroll: ScrollHandle::new(),
            theme,
            focus: cx.focus_handle(),
            stage_focus: cx.focus_handle(),
            menu: None,
            _subs: subs,
        };
        ws.sync_input(cx);
        eprintln!("mantis: drawing with {}", ws.view.borrow().renderer());
        let fetched = ws.view.borrow().fetched.clone();
        // Boards saved by an older build get their parts' models and datasheets attached.
        {
            let (session, done) = (ws.session.clone(), fetched.clone());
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
                done.store(true, std::sync::atomic::Ordering::SeqCst);
            });
        }
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(std::time::Duration::from_millis(600)).await;
                if fetched.swap(false, std::sync::atomic::Ordering::SeqCst) && this.update(cx, |_, cx| cx.notify()).is_err() {
                    return;
                }
            }
        })
        .detach();
        let mut ws = ws;
        ws.apply_scripted_state(window, cx);
        ws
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
                // Open the right-click menu for a component, as if it had been clicked.
                Some(("menu", refdes)) => {
                    let found = self.session.lock().ok().and_then(|s| s.board.comp_index(refdes));
                    if let Some(i) = found {
                        self.view.borrow_mut().selected = Pick::Component(i);
                        self.menu = Some(edit::Menu { pos: gpui::point(px(760.), px(240.)), target: Pick::Component(i) });
                    }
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
                Some(("theme", "light")) => self.theme = Theme::for_appearance(gpui::WindowAppearance::Light),
                Some(("theme", "dark")) => self.theme = Theme::for_appearance(gpui::WindowAppearance::Dark),
                Some(("ask", text)) => self.submit(text.to_string(), cx),
                Some(("chat", "sample")) => {
                    self.has_key = true;
                    self.items = vec![
                        Item::User("What is R3 for, and is this board ready to order?".into()),
                        Item::Tool { name: "inspect".into(), state: ToolState::Ok, summary: "R3".into() },
                        Item::Tool { name: "run_checks".into(), state: ToolState::Ok, summary: "0 errors, 1 warnings".into() },
                        Item::Tool { name: "add_block".into(), state: ToolState::Failed, summary: "unknown block kind i2c_sensor".into() },
                        Item::Assistant("R3 is a 10k pull-up from +3V3 to the EN pin on U2. With C5 it holds the chip in reset until the 3.3 V rail has settled.\n\nThe checks report 0 errors and 1 warning: IO20 on U2 is not connected to anything.".into()),
                        Item::Exported { dir: PathBuf::from("/tmp"), zip: PathBuf::from("/tmp/x.zip"), files: 14 },
                        Item::Error("Could not route: USB_DP".into()),
                    ];
                }
                _ => {}
            }
        }
        self.sync_input(cx);
        let Some(path) = std::env::var_os("MANTIS_SNAPSHOT").map(PathBuf::from) else { return };
        let id = crate::snapshot::window_id(window);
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

    pub fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.input.focus_handle(cx));
    }

    fn sync_input(&self, cx: &mut Context<Self>) {
        let (t, placeholder) = (self.theme, if self.has_key { "Describe a board or ask about a part" } else { "Anthropic API key" });
        self.input.update(cx, |i, cx| {
            i.placeholder = placeholder.into();
            i.text_color = t.text.into();
            i.placeholder_color = t.muted.into();
            i.accent = t.accent.into();
            cx.notify();
        });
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

    fn submit(&mut self, text: String, cx: &mut Context<Self>) {
        let text = text.trim().to_string();
        if text.is_empty() || self.busy {
            return;
        }
        if !self.has_key {
            if !text.starts_with("sk-ant-") || text.len() < 40 {
                self.key_error = Some("Paste a key that starts with sk-ant-".into());
                cx.notify();
                return;
            }
            match mantis_agent::save_anthropic_key(&text) {
                Ok(()) => {
                    *self.agent.lock().unwrap() = Some(Agent::new(ModelChoice::default(), text).with_cancel(self.stop.clone()));
                    self.has_key = true;
                    self.key_error = None;
                    self.input.update(cx, |i, cx| i.clear(cx));
                    self.sync_input(cx);
                }
                Err(e) => self.key_error = Some(format!("{e:#}")),
            }
            cx.notify();
            return;
        }
        self.input.update(cx, |i, cx| i.clear(cx));
        let sent = match self.selection_context() {
            Some(ctx) => format!("{ctx}\n{text}"),
            None => text.clone(),
        };
        self.items.push(Item::User(text));
        self.busy = true;
        self.chat_scroll.scroll_to_bottom();

        let (tx, mut rx) = futures::channel::mpsc::unbounded::<AgentEvent>();
        let (agent, session) = (self.agent.clone(), self.session.clone());
        std::thread::spawn(move || {
            let Ok(mut guard) = agent.lock() else { return };
            let Some(a) = guard.as_mut() else { return };
            let events = tx.clone();
            if let Err(e) = a.run_turn(&sent, &session, Arc::new(move |ev| drop(events.unbounded_send(ev)))) {
                let _ = tx.unbounded_send(AgentEvent::Error(format!("{e:#}")));
            }
            if let Ok(s) = session.lock() {
                let _ = s.save();
            }
        });
        cx.spawn(async move |this, cx| {
            while let Some(ev) = rx.next().await {
                if this.update(cx, |this, cx| this.on_agent_event(ev, cx)).is_err() {
                    return;
                }
            }
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn on_agent_event(&mut self, ev: AgentEvent, cx: &mut Context<Self>) {
        match ev {
            AgentEvent::Text(t) => self.items.push(Item::Assistant(t.trim().to_string())),
            AgentEvent::ToolStart { name } => self.items.push(Item::Tool { name, state: ToolState::Running, summary: String::new() }),
            AgentEvent::ToolDone { name, ok, summary } => {
                let done = if ok { ToolState::Ok } else { ToolState::Failed };
                match self.items.iter_mut().rev().find(|i| matches!(i, Item::Tool { name: n, state: ToolState::Running, .. } if *n == name)) {
                    Some(Item::Tool { state, summary: s, .. }) => {
                        *state = done;
                        *s = summary;
                    }
                    _ => self.items.push(Item::Tool { name, state: done, summary }),
                }
            }
            AgentEvent::Error(e) => self.items.push(Item::Error(e)),
            AgentEvent::BoardChanged | AgentEvent::Done => {}
        }
        self.chat_scroll.scroll_to_bottom();
        cx.notify();
    }

    // Board actions --------------------------------------------------------------

    fn route(&mut self, cx: &mut Context<Self>) {
        let result = self.session.lock().unwrap().edit(|b, _| {
            let r = route::autoroute(b);
            b.record("user", "autoroute", serde_json::to_value(&r)?);
            Ok(r)
        });
        match result {
            Ok(r) if r.nets_failed.is_empty() => {}
            Ok(r) => self.items.push(Item::Error(format!("Could not route: {}", r.nets_failed.join(", ")))),
            Err(e) => self.items.push(Item::Error(format!("{e:#}"))),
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
                self.items.push(Item::Exported { dir: r.dir, zip: r.gerber_zip, files: r.gerber_files.len() + 3 + r.mechanical.len() });
            }
            Err(e) => {
                self.tab = Tab::Checks;
                self.items.push(Item::Error(format!("{e:#}")));
            }
        }
        self.chat_scroll.scroll_to_bottom();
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
                        this.items.push(Item::Link(url));
                    }
                    Err(e) => this.items.push(Item::Error(format!("{e:#}"))),
                }
                this.chat_scroll.scroll_to_bottom();
                cx.notify();
            });
        })
        .detach();
    }

    fn undo(&mut self, _: &Undo, _: &mut Window, cx: &mut Context<Self>) {
        if !self.busy {
            self.session.lock().unwrap().undo();
            cx.notify();
        }
    }

    /// Replay the gravity test in the view, starting with the way up that shows the most.
    fn gravity(&mut self, way: Option<usize>, cx: &mut Context<Self>) {
        self.menu = None;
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
        if self.menu.take().is_some() {
            cx.notify();
        }
        let flat = self.view.borrow().mode == ViewMode::Layout;
        let left = ev.button == MouseButton::Left;
        // Dragging what is already selected moves it; anything else moves the camera.
        let under = Self::subject(self.view.borrow().pick_at(ev.position));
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
        if self.busy {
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
        // A right-click that did not turn into a pan opens the menu for what is under it.
        if ev.button == MouseButton::Right && d.as_ref().is_some_and(|d| !d.moved) && self.view.borrow().play.is_none() {
            let target = Self::subject(self.view.borrow().pick_at(ev.position));
            if target != Pick::None {
                self.view.borrow_mut().selected = target;
            }
            self.menu = Some(edit::Menu { pos: ev.position, target });
            cx.notify();
            return;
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

    // Pieces ---------------------------------------------------------------------

    fn button(&self, id: &'static str, label: &'static str, fill: Rgba) -> Stateful<Div> {
        div()
            .id(id)
            .h(px(28.))
            .px(px(12.))
            .flex()
            .items_center()
            .rounded(px(6.))
            .bg(fill)
            .text_color(rgb(0xffffff))
            .text_size(px(13.))
            .font_weight(FontWeight::SEMIBOLD)
            .cursor_pointer()
            .hover(|s| s.opacity(0.88))
            .child(label)
    }

    fn badge(&self, label: &'static str, fill: Rgba, dark_text: bool) -> Div {
        div()
            .h(px(18.))
            .px(px(6.))
            .flex()
            .flex_none()
            .items_center()
            .rounded(px(4.))
            .bg(fill)
            .text_color(if dark_text { rgb(0x111111) } else { rgb(0xffffff) })
            .text_size(px(10.5))
            .font_weight(FontWeight::BOLD)
            .child(label)
    }

    fn segment<T: Copy + PartialEq + 'static>(&self, id: &'static str, options: &[(T, &'static str)], current: T, on_pick: impl Fn(&mut Self, T, &mut Context<Self>) + Copy + 'static, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let mut row = div().flex().flex_none().p(px(2.)).gap(px(2.)).rounded(px(8.)).bg(t.raised);
        for (i, &(value, label)) in options.iter().enumerate() {
            let active = value == current;
            row = row.child(
                div()
                    .id((id, i))
                    .h(px(24.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .rounded(px(6.))
                    .text_size(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .cursor_pointer()
                    .when(active, |d| d.bg(t.neutral).text_color(rgb(0xffffff)))
                    .when(!active, |d| d.text_color(t.muted))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        on_pick(this, value, cx);
                        cx.notify();
                    }))
                    .child(label),
            );
        }
        row
    }

    fn render_item(&self, ix: usize, item: &Item, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = self.theme;
        match item {
            Item::User(text) => div()
                .flex()
                .justify_end()
                .child(div().max_w(px(300.)).px(px(12.)).py(px(8.)).rounded(px(12.)).bg(t.raised).child(SharedString::from(text.clone())))
                .into_any_element(),
            Item::Assistant(text) => div().flex().flex_col().gap(px(8.)).children(text.split("\n\n").map(|p| div().child(SharedString::from(p.trim().to_string())))).into_any_element(),
            Item::Tool { name, state, summary } => {
                let dot = match state {
                    ToolState::Running => t.muted,
                    ToolState::Ok => t.green,
                    ToolState::Failed => t.red,
                };
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .text_size(px(12.5))
                    .child(div().size(px(7.)).flex_none().rounded_full().bg(dot))
                    .child(div().flex_none().font_weight(FontWeight::MEDIUM).child(tool_label(name)))
                    .child(div().min_w_0().truncate().text_color(t.muted).child(SharedString::from(summary.clone())))
                    .into_any_element()
            }
            Item::Error(text) => div().text_color(t.red).child(SharedString::from(text.clone())).into_any_element(),
            Item::Link(url) => {
                let url = url.clone();
                div()
                    .id(("link", ix))
                    .text_color(t.accent)
                    .cursor_pointer()
                    .truncate()
                    .on_click(cx.listener({
                        let url = url.clone();
                        move |_, _: &ClickEvent, _, cx| cx.open_url(&url)
                    }))
                    .child(SharedString::from(url))
                    .into_any_element()
            }
            Item::Exported { dir, zip, files } => {
                let (dir, zip) = (dir.clone(), zip.clone());
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .p(px(10.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(t.border)
                    .child(div().flex_1().min_w_0().child(div().font_weight(FontWeight::SEMIBOLD).child("PCBWay package")).child(div().text_color(t.muted).text_size(px(12.)).child(format!("{files} files"))))
                    .child(self.button("reveal", "Reveal", t.neutral).id(("reveal", ix)).on_click(cx.listener(move |_, _: &ClickEvent, _, cx| cx.reveal_path(&dir))))
                    .child(self.button("upload", "Upload", t.green).id(("upload", ix)).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.upload(zip.clone(), cx))))
                    .into_any_element()
            }
        }
    }

    fn render_chat(&self, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let name = self.session.lock().map(|s| s.board.name.clone()).unwrap_or_default();
        let selection = self.describe(self.view.borrow().selected);
        let stopping = self.busy && self.stop.load(std::sync::atomic::Ordering::SeqCst);
        let items: Vec<gpui::AnyElement> = self.items.iter().enumerate().map(|(i, it)| self.render_item(i, it, cx)).collect();

        div()
            .w(px(400.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .bg(t.panel)
            .border_r_1()
            .border_color(t.border)
            .child(div().h(px(44.)).flex_none().px(px(16.)).flex().items_center().border_b_1().border_color(t.border).child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).truncate().child(SharedString::from(name))))
            .child(
                div()
                    .id("chat")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.chat_scroll)
                    .p(px(16.))
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .children(items)
                    .when(self.busy, |d| d.child(div().text_color(t.muted).text_size(px(12.5)).child(if stopping { "Stopping…" } else { "Working…" }))),
            )
            .child(
                div()
                    .flex_none()
                    .p(px(12.))
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .border_t_1()
                    .border_color(t.border)
                    .when_some(selection, |d, (label, _, _)| {
                        d.child(
                            div().flex().child(
                                div()
                                    .id("chip")
                                    .h(px(22.))
                                    .px(px(8.))
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .rounded(px(5.))
                                    .bg(t.accent)
                                    .text_color(rgb(0xffffff))
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.select(Pick::None, cx)))
                                    .child(SharedString::from(label))
                                    .child("×"),
                            ),
                        )
                    })
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(div().flex_1().min_w_0().h(px(36.)).px(px(12.)).flex().items_center().rounded(px(8.)).bg(t.raised).when(self.key_error.is_some(), |d| d.border_1().border_color(t.red)).child(self.input.clone()))
                            .when(!self.busy, |d| {
                                d.child(self.button("send", if self.has_key { "Send" } else { "Save" }, t.accent).h(px(36.)).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    let text = this.input.read(cx).text().to_string();
                                    this.submit(text, cx);
                                })))
                            })
                            .when(self.busy, |d| {
                                d.child(self.button("stop", "Stop", t.red).h(px(36.)).when(stopping, |b| b.opacity(0.4)).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.stop.store(true, std::sync::atomic::Ordering::SeqCst);
                                    cx.notify();
                                })))
                            }),
                    )
                    .when_some(self.key_error.clone(), |d, e| d.child(div().text_color(t.red).text_size(px(12.)).child(SharedString::from(e)))),
            )
    }

    fn render_stage(&self, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let (view, session, stage, accent) = (self.view.clone(), self.session.clone(), t.stage, bytes(t.accent));
        let paint_view = self.view.clone();
        let mode = self.view.borrow().mode;
        let (case, exploded) = (self.view.borrow().case, self.view.borrow().exploded);
        let (has_case, testable) = self.session.lock().map(|s| (s.board.enclosure.is_some() || s.board.cad.is_some(), s.board.enclosure.is_some() || s.board.cad.is_some() || !s.board.mechanicals.is_empty())).unwrap_or((false, false));
        let way = self.view.borrow().play.as_ref().map(|p| p.run);
        let selection = self.describe(self.view.borrow().selected);
        let stop = |_: &MouseDownEvent, _: &mut Window, cx: &mut App| cx.stop_propagation();

        div()
            .flex_1()
            .min_h_0()
            .relative()
            .overflow_hidden()
            .bg(rgb(((stage[0] as u32) << 16) | ((stage[1] as u32) << 8) | stage[2] as u32))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::stage_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::stage_down))
            .on_mouse_move(cx.listener(Self::stage_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::stage_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::stage_up))
            .on_scroll_wheel(cx.listener(Self::stage_scroll))
            .track_focus(&self.stage_focus)
            .key_context("Stage")
            .on_action(cx.listener(|this, _: &DeleteSelection, _, cx| {
                let target = Self::subject(this.view.borrow().selected);
                this.delete(target, cx);
            }))
            .on_action(cx.listener(|this, _: &RotateSelection, _, cx| {
                let target = Self::subject(this.view.borrow().selected);
                this.rotate(target, cx);
            }))
            .on_action(cx.listener(|this, _: &Deselect, _, cx| {
                this.menu = None;
                this.view.borrow_mut().stop_play();
                this.select(Pick::None, cx);
            }))
            .on_action(cx.listener(|this, _: &NudgeLeft, _, cx| this.nudge(-0.25, 0.0, cx)))
            .on_action(cx.listener(|this, _: &NudgeRight, _, cx| this.nudge(0.25, 0.0, cx)))
            .on_action(cx.listener(|this, _: &NudgeUp, _, cx| this.nudge(0.0, 0.25, cx)))
            .on_action(cx.listener(|this, _: &NudgeDown, _, cx| this.nudge(0.0, -0.25, cx)))
            .child(
                canvas(
                    move |bounds, window, _| view.borrow_mut().prepare(bounds, window.scale_factor(), &session, stage, accent),
                    move |bounds, _, window, _| paint_view.borrow_mut().paint(bounds, window),
                )
                .size_full(),
            )
            .child(
                div()
                    .absolute()
                    .top(px(12.))
                    .left(px(12.))
                    .flex()
                    .gap(px(8.))
                    .on_mouse_down(MouseButton::Left, stop)
                    .when_some(way, |d, way| {
                        // While a gravity test is replayed, the toolbar picks which way up to watch.
                        let ways = [(0usize, "Upright"), (1, "Upside down"), (2, "Front"), (3, "Back"), (4, "Left"), (5, "Right")];
                        d.child(self.segment("way", &ways, way, |this, w, _| this.view.borrow_mut().show_way(w), cx)).when(has_case, |d| {
                            d.child(self.segment("see", &[(CaseView::Closed, "Case"), (CaseView::Ghost, "Ghost")], if case == CaseView::Closed { CaseView::Closed } else { CaseView::Ghost }, |this, c, _| this.view.borrow_mut().case = c, cx))
                        })
                    })
                    .when(way.is_none(), |d| d.child(self.segment("mode", &[(ViewMode::Realistic, "3D"), (ViewMode::Layout, "Copper")], mode, |this, m, _| this.view.borrow_mut().set_mode(m), cx)))
                    .when(way.is_none() && has_case && mode == ViewMode::Realistic, |d| {
                        d.child(self.segment("case", &[(CaseView::Closed, "Case"), (CaseView::Ghost, "Ghost"), (CaseView::Hidden, "Board")], case, |this, c, _| this.view.borrow_mut().case = c, cx))
                            .child(self.segment("explode", &[(false, "Assembled"), (true, "Exploded")], exploded, |this, e, _| this.view.borrow_mut().exploded = e, cx))
                    }),
            )
            .child(
                div()
                    .absolute()
                    .top(px(12.))
                    .right(px(12.))
                    .flex()
                    .gap(px(8.))
                    .on_mouse_down(MouseButton::Left, stop)
                    .when_some(way, |d, way| {
                        d.child(self.button("replay", "Replay", t.neutral).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.view.borrow_mut().show_way(way);
                            cx.notify();
                        })))
                        .child(self.button("done", "Done", t.accent).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.view.borrow_mut().stop_play();
                            cx.notify();
                        })))
                    })
                    .when(way.is_none(), |d| {
                        d.when(testable, |d| d.child(self.button("gravity", "Gravity", t.neutral).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.gravity(None, cx)))))
                            .child(self.button("fit", "Fit", t.neutral).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.view.borrow_mut().refit();
                                cx.notify();
                            })))
                            .child(self.button("route", "Route", t.neutral).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.route(cx))))
                            .child(self.button("export", "Export", t.green).on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.export(cx))))
                    }),
            )
            .children(self.render_menu(cx))
            .when_some(selection, |d, (label, detail, why)| {
                d.child(
                    div()
                        .absolute()
                        .bottom(px(12.))
                        .left(px(12.))
                        .max_w(px(340.))
                        .p(px(12.))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .rounded(px(10.))
                        .bg(t.panel)
                        .border_1()
                        .border_color(t.border)
                        .on_mouse_down(MouseButton::Left, stop)
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(SharedString::from(label)))
                        .child(div().text_color(t.muted).text_size(px(12.)).child(SharedString::from(detail)))
                        .when(!why.is_empty(), |d| d.child(div().text_size(px(12.5)).child(SharedString::from(why)))),
                )
            })
    }

    fn render_checks(&self, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        let t = self.theme;
        let mut s = self.session.lock().unwrap();
        let refs: Vec<String> = s.board.components.iter().map(|c| c.refdes.clone()).collect();
        let report = s.report().clone();
        drop(s);
        let mut rows = Vec::new();
        for (tier, name, method) in TIERS {
            let (label, fill, dark) = match report.tier_worst(tier) {
                Some(Severity::Error) => ("FAIL", t.red, false),
                Some(Severity::Warning) => ("WARN", t.yellow, true),
                _ => ("PASS", t.green, false),
            };
            rows.push(
                div()
                    .h(px(30.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(10.))
                    .child(self.badge(label, fill, dark))
                    .child(div().font_weight(FontWeight::MEDIUM).child(name))
                    .child(div().text_color(t.muted).text_size(px(12.)).truncate().child(method))
                    .into_any_element(),
            );
            for (i, d) in report.tier(tier).enumerate() {
                let (label, fill, dark) = match (&d.waived, d.severity) {
                    (Some(_), _) => ("WAIVED", t.grey_badge, false),
                    (None, Severity::Error) => ("ERROR", t.red, false),
                    (None, Severity::Warning) => ("WARN", t.yellow, true),
                    (None, Severity::Info) => ("INFO", t.grey_badge, false),
                };
                let target = refs.iter().position(|r| *r == d.subject || d.subject.starts_with(&format!("{r} ")));
                rows.push(
                    div()
                        .id(("diag", tier as usize * 1000 + i))
                        .py(px(5.))
                        .pl(px(46.))
                        .flex()
                        .flex_none()
                        .items_start()
                        .gap(px(10.))
                        .text_size(px(12.5))
                        .when(target.is_some(), |d| d.cursor_pointer())
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            if let Some(ci) = target {
                                this.select(Pick::Component(ci), cx);
                            }
                        }))
                        .child(self.badge(label, fill, dark))
                        .child(div().flex_1().min_w_0().child(SharedString::from(d.message.clone())))
                        .into_any_element(),
                );
            }
        }
        rows
    }

    fn render_parts(&self, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        let t = self.theme;
        let s = self.session.lock().unwrap();
        let quote = bom::quote(&s.board, 5);
        let index: Vec<(String, usize)> = s.board.components.iter().enumerate().map(|(i, c)| (c.refdes.clone(), i)).collect();
        drop(s);
        let mut rows: Vec<gpui::AnyElement> = quote
            .lines
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let first = index.iter().find(|(r, _)| *r == c.line.refs[0]).map(|x| x.1);
                let refs = if c.line.refs.len() > 4 { format!("{} +{}", c.line.refs[..3].join(" "), c.line.refs.len() - 3) } else { c.line.refs.join(" ") };
                let stock = c.line.offer.as_ref().map(|o| o.stock).unwrap_or(0);
                div()
                    .id(("part", i))
                    .h(px(30.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(12.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if let Some(ci) = first {
                            this.select(Pick::Component(ci), cx);
                        }
                    }))
                    .child(div().w(px(130.)).flex_none().truncate().font_weight(FontWeight::MEDIUM).child(SharedString::from(refs)))
                    .child(div().w(px(150.)).flex_none().truncate().child(SharedString::from(c.line.value.clone())))
                    .child(div().flex_1().min_w_0().truncate().text_color(t.muted).child(SharedString::from(format!("{} · {}", c.line.mpn, c.line.package))))
                    .when(stock == 0, |d| d.child(self.badge("NO STOCK", t.red, false)))
                    .child(div().w(px(80.)).flex_none().flex().justify_end().child(c.unit_price.map(money).unwrap_or_default()))
                    .child(div().w(px(70.)).flex_none().flex().justify_end().font_weight(FontWeight::MEDIUM).child(c.extended.map(money).unwrap_or_default()))
                    .into_any_element()
            })
            .collect();
        rows.push(
            div()
                .h(px(34.))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(12.))
                .border_t_1()
                .border_color(t.border)
                .child(div().flex_1().text_color(t.muted).child(format!("Parts for {} boards", quote.boards)))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(money(quote.parts_total)))
                .into_any_element(),
        );
        rows
    }

    /// The CAD program's parameters: one row each, stepped down or up, or put back to the program's own value.
    fn render_model(&self, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        let t = self.theme;
        let built = self.session.lock().ok().and_then(|s| mantis_cad::built(&s.board));
        let Some(built) = built else { return Vec::new() };
        let small = |id: (&'static str, usize), label: &'static str| div().id(id).w(px(26.)).h(px(22.)).flex().items_center().justify_center().rounded(px(5.)).bg(t.neutral).text_color(rgb(0xffffff)).text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).cursor_pointer().hover(|s| s.opacity(0.88)).child(label);
        built
            .params
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let step = p.step.unwrap_or(if p.value.abs() >= 20.0 { 1.0 } else { 0.1 });
                let clamp = move |v: f64, min: Option<f64>, max: Option<f64>| ((v.max(min.unwrap_or(f64::MIN)).min(max.unwrap_or(f64::MAX))) * 1e4).round() / 1e4;
                let (name, value, min, max) = (p.name.clone(), p.value, p.min, p.max);
                let (down, up, reset) = (name.clone(), name.clone(), name.clone());
                let changed = (p.value - p.default).abs() > 1e-9;
                let shown = if (p.value - p.value.round()).abs() < 1e-9 { format!("{:.0} {}", p.value, p.unit) } else { format!("{} {}", p.value, p.unit) };
                div()
                    .h(px(30.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(10.))
                    .child(div().w(px(280.)).flex_none().truncate().font_weight(FontWeight::MEDIUM).child(SharedString::from(p.label.clone())))
                    .child(small(("less", i), "−").on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_param(down.clone(), Some(clamp(value - step, min, max)), cx))))
                    .child(div().w(px(84.)).flex_none().flex().justify_center().child(SharedString::from(shown)))
                    .child(small(("more", i), "+").on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_param(up.clone(), Some(clamp(value + step, min, max)), cx))))
                    .when(changed, |d| d.child(div().id(("reset", i)).h(px(22.)).px(px(8.)).flex().items_center().rounded(px(5.)).bg(t.neutral).text_color(rgb(0xffffff)).text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).cursor_pointer().hover(|s| s.opacity(0.88)).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_param(reset.clone(), None, cx))).child("Reset")))
                    .into_any_element()
            })
            .collect()
    }

    fn render_panel(&self, cx: &mut Context<Self>) -> Div {
        let t = self.theme;
        let rows = match self.tab {
            Tab::Checks => self.render_checks(cx),
            Tab::Parts => self.render_parts(cx),
            Tab::Model => self.render_model(cx),
        };
        let has_model = self.session.lock().map(|s| s.board.cad.is_some()).unwrap_or(false);
        let tabs: &[(Tab, &'static str)] = if has_model { &[(Tab::Checks, "Checks"), (Tab::Parts, "Parts"), (Tab::Model, "Model")] } else { &[(Tab::Checks, "Checks"), (Tab::Parts, "Parts")] };
        div()
            .h(px(260.))
            .flex_none()
            .flex()
            .flex_col()
            .bg(t.panel)
            .border_t_1()
            .border_color(t.border)
            .child(div().flex_none().px(px(12.)).pt(px(10.)).pb(px(6.)).flex().child(self.segment("tab", tabs, self.tab, |this, v, _| this.tab = v, cx)))
            .child(div().id("panel").flex_1().min_h_0().overflow_y_scroll().px(px(16.)).pb(px(12.)).flex().flex_col().children(rows))
    }
}

impl Focusable for Workspace {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A held wire is a running simulation: keep drawing frames until it is let go.
        if self.view.borrow_mut().animating() {
            window.request_animation_frame();
        }
        let t = self.theme;
        div()
            .size_full()
            .flex()
            .bg(t.bg)
            .text_color(t.text)
            .text_size(px(13.))
            .line_height(px(19.))
            .font_family(".SystemUIFont")
            .track_focus(&self.focus)
            .key_context("Workspace")
            .on_action(cx.listener(Self::undo))
            .child(self.render_chat(cx))
            .child(div().flex_1().min_w_0().h_full().flex().flex_col().child(self.render_stage(cx)).child(self.render_panel(cx)))
    }
}
