//! The main window: chat on the left, the live board on the right.

use crate::viewport::Viewport;
use futures::StreamExt;
use gpui::{
    App, ClickEvent, Context, Entity, FocusHandle, Focusable, Hsla, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Rgba, ScrollDelta, ScrollWheelEvent,
    Subscription, Window, actions, prelude::*,
};
use mantis_ui::{MessageScrollerHandle, Mode, ResizableHandle, ResizablePanel, ResizablePanelGroup, Submitted, TextInput, Toast};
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

mod chat;
mod edit;
mod panel;
mod stage;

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
    /// The field the API key is pasted into before there is one.
    key_input: Entity<TextInput>,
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
        "cad" => "CAD",
        "add_wire" => "Add wire",
        "remove_wire" => "Remove wire",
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

impl Workspace {
    pub fn new(session: Session, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let key = mantis_agent::anthropic_key();
        let has_key = key.is_some();
        // Both fields sit inside an input group, which draws the field around them.
        let bare = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut input = TextInput::new(placeholder, window, cx);
                input.bare = true;
                input
            })
        };
        let input = bare("Describe a board or ask about a part", window, cx);
        let key_input = bare("sk-ant-...", window, cx);
        let subs = vec![
            cx.subscribe(&input, |this, _, ev: &Submitted, cx| this.submit(ev.0.clone(), cx)),
            cx.subscribe(&key_input, |this, _, ev: &Submitted, cx| this.save_key(ev.0.clone(), cx)),
            cx.observe_window_appearance(window, |_, window, cx| {
                if scripted_mode().is_none() {
                    mantis_ui::set_mode(cx, mantis_ui::mode_for(window.appearance()));
                }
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
            key_input,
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
            _subs: subs,
        };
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
                Some(("busy", _)) => self.busy = true,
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
                Some(("chat", "sample")) => {
                    self.has_key = true;
                    self.items = vec![
                        Item::User("What is R3 for, and is this board ready to order?".into()),
                        Item::Tool { name: "inspect".into(), state: ToolState::Ok, summary: "R3".into() },
                        Item::Tool { name: "run_checks".into(), state: ToolState::Ok, summary: "0 errors, 1 warnings".into() },
                        Item::Tool { name: "add_block".into(), state: ToolState::Failed, summary: "unknown block kind i2c_sensor".into() },
                        Item::Tool { name: "cad".into(), state: ToolState::Running, summary: String::new() },
                        Item::Assistant("R3 is a 10k pull-up from +3V3 to the EN pin on U2. With C5 it holds the chip in reset until the 3.3 V rail has settled.\n\nThe checks report 0 errors and 1 warning: IO20 on U2 is not connected to anything.".into()),
                        Item::Exported { dir: PathBuf::from("/tmp"), zip: PathBuf::from("/tmp/x.zip"), files: 14 },
                        Item::Error("The model stopped responding: connection reset by peer".into()),
                        Item::Link("https://www.pcbway.com/orderonline.aspx?id=1234".into()),
                    ];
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
        let field = if self.has_key { &self.input } else { &self.key_input };
        window.focus(&field.focus_handle(cx));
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
                *self.agent.lock().unwrap() = Some(Agent::new(ModelChoice::default(), text).with_cancel(self.stop.clone()));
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
        if text.is_empty() || self.busy {
            return;
        }
        if !self.has_key {
            return;
        }
        self.input.update(cx, |i, cx| i.clear(cx));
        let sent = match self.selection_context() {
            Some(ctx) => format!("{ctx}\n{text}"),
            None => text.clone(),
        };
        self.items.push(Item::User(text));
        self.busy = true;
        self.scroller.scroll_to_end(true);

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
        self.scroller.scroll_to_end(true);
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
                self.items.push(Item::Exported { dir: r.dir, zip: r.gerber_zip, files: r.gerber_files.len() + 3 + r.mechanical.len() });
            }
            Err(e) => {
                // The reasons are the failing checks, so show them.
                self.tab = Tab::Checks;
                Toast::error("Could not export").description(format!("{e:#}")).show(cx);
            }
        }
        self.scroller.scroll_to_end(true);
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
                    Err(e) => drop(Toast::error("Could not upload").description(format!("{e:#}")).show(cx)),
                }
                this.scroller.scroll_to_end(true);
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
        let right = ResizablePanelGroup::vertical("right")
            .size_full()
            .panel(ResizablePanel::new().default_size(70.).min_size(35.).child(self.stage(cx)))
            .handle(ResizableHandle::new())
            .panel(ResizablePanel::new().default_size(30.).min_size(12.).child(self.panel(cx)));
        // The conversation opens about 400 points wide whatever the window's width, and can be
        // dragged between 300 points and half the window.
        let width = f32::from(window.viewport_size().width).max(600.);
        let share = |points: f32| (points / width * 100.).min(50.);
        let panes = ResizablePanelGroup::horizontal("main")
            .size_full()
            .panel(ResizablePanel::new().default_size(share(400.)).min_size(share(300.)).max_size(50.).child(self.chat(cx)))
            .handle(ResizableHandle::new())
            .panel(ResizablePanel::new().default_size(100. - share(400.)).child(right));
        mantis_ui::root(cx)
            .size_full()
            .flex()
            .track_focus(&self.focus)
            .key_context("Workspace")
            .on_action(cx.listener(Self::undo))
            // Takes no room; it is what lets a toast show from anywhere.
            .child(mantis_ui::toaster(cx))
            .child(panes)
            .child(self.upload_dialog(cx))
    }
}
