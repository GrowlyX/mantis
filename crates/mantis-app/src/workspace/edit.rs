//! Editing by hand: dragging parts, keyboard actions and the right-click menu.
//!
//! The rule for dragging is the usual one: click to select, then drag what is
//! selected. Dragging anything else moves the camera, so the board is never
//! rearranged by accident.

use super::*;
use mantis_core::Board;

/// An object held by the pointer.
#[derive(Clone, Copy)]
pub(super) struct Grab {
    subject: Pick,
    /// Object position minus pointer position, so it does not jump when picked up.
    offset: [f64; 2],
    /// Height of the plane the pointer is followed on.
    z: f32,
    /// True once the drag has actually moved the object (and an undo step exists).
    started: bool,
}

pub(super) struct Menu {
    pub pos: Point<Pixels>,
    pub target: Pick,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Command {
    Ask,
    Suggest,
    Rotate,
    Flip,
    Reroute,
    Release,
    Refit,
    Delete,
    Fit,
    RouteAll,
}

const GRID: f64 = 0.25;
const FINE: f64 = 0.05;

fn snap(v: f64, step: f64) -> f64 {
    (v / step).round() * step
}

/// Re-route what a change to component `ci` disturbed, when the board was routed.
fn reroute_around(b: &mut Board, ci: usize, was_routed: bool) {
    if was_routed {
        let nets = route::nets_disturbed_by(b, ci);
        route::route_nets(b, &nets);
    }
}

impl Workspace {
    /// A pad stands for the component it belongs to.
    pub(super) fn subject(pick: Pick) -> Pick {
        match pick {
            Pick::Pad { comp, .. } => Pick::Component(comp),
            Pick::Board => Pick::None,
            other => other,
        }
    }

    fn movable(subject: Pick) -> bool {
        matches!(subject, Pick::Component(_) | Pick::Mechanical(_) | Pick::Mount(_))
    }

    /// Where an object is, in millimetres, and the height of the surface it moves on.
    fn place_of(b: &Board, subject: Pick) -> Option<([f64; 2], f32)> {
        let t = to_mm(b.stackup.thickness) as f32;
        let side_z = |side: Layer| if side == Layer::Top { 0.0 } else { -t };
        match subject {
            Pick::Component(i) => b.components.get(i).map(|c| ([to_mm(c.pos.x), to_mm(c.pos.y)], side_z(c.side))),
            Pick::Mechanical(i) => b.mechanicals.get(i).map(|m| ([to_mm(m.pos.x), to_mm(m.pos.y)], side_z(m.side))),
            Pick::Mount(i) => b.mount_holes.get(i).map(|m| ([to_mm(m.pos.x), to_mm(m.pos.y)], 0.0)),
            _ => None,
        }
    }

    fn set_place(b: &mut Board, subject: Pick, at: [f64; 2]) {
        let p = mantis_core::geom::Pt::mm(at[0], at[1]);
        match subject {
            Pick::Component(i) => {
                if let Some(c) = b.components.get_mut(i) {
                    c.pos = p;
                }
            }
            Pick::Mechanical(i) => {
                if let Some(m) = b.mechanicals.get_mut(i) {
                    m.pos = p;
                }
            }
            Pick::Mount(i) => {
                if let Some(m) = b.mount_holes.get_mut(i) {
                    m.pos = p;
                }
            }
            _ => {}
        }
    }

    fn name_of(b: &Board, subject: Pick) -> String {
        match subject {
            Pick::Component(i) => b.components.get(i).map(|c| c.refdes.clone()),
            Pick::Mechanical(i) => b.mechanicals.get(i).map(|m| m.name.clone()),
            Pick::Mount(i) => b.mount_holes.get(i).map(|m| m.name.clone()),
            Pick::Wire(i) => b.wires.get(i).map(|w| w.name.clone()),
            Pick::Track(i) => b.tracks.get(i).map(|t| t.net.clone()),
            Pick::Via(i) => b.vias.get(i).map(|v| v.net.clone()),
            _ => None,
        }
        .unwrap_or_default()
    }

    /// Take hold of the selected object, if the pointer is on it.
    pub(super) fn begin_grab(&mut self, pos: Point<Pixels>, subject: Pick) -> Option<Grab> {
        if self.busy || !Self::movable(subject) || subject != self.view.borrow().selected {
            return None;
        }
        let s = self.session.lock().ok()?;
        let (at, z) = Self::place_of(&s.board, subject)?;
        let under = self.view.borrow().plane_point(pos, z)?;
        Some(Grab { subject, offset: [at[0] - under[0] as f64, at[1] - under[1] as f64], z, started: false })
    }

    /// Follow the pointer. Returns true once the object has actually moved.
    pub(super) fn move_grab(&mut self, g: &mut Grab, pos: Point<Pixels>, fine: bool, cx: &mut Context<Self>) -> bool {
        let Some(under) = self.view.borrow().plane_point(pos, g.z) else { return g.started };
        let step = if fine { FINE } else { GRID };
        let at = [snap(under[0] as f64 + g.offset[0], step), snap(under[1] as f64 + g.offset[1], step)];
        let Ok(mut s) = self.session.lock() else { return g.started };
        if Self::place_of(&s.board, g.subject).is_none_or(|(now, _)| (now[0] - at[0]).abs() < 1e-9 && (now[1] - at[1]).abs() < 1e-9) {
            return g.started;
        }
        if !g.started {
            // The CAD program is not re-run for every step of a drag; the parts catch up when it ends.
            mantis_cad::hold(true);
            // One undo step for the whole drag, taken when it first moves.
            let name = Self::name_of(&s.board, g.subject);
            let _ = s.edit(|b, _| {
                b.record("user", "move", serde_json::json!({"object": name}));
                Ok(())
            });
            g.started = true;
            self.view.borrow_mut().dragging = g.subject;
        }
        let subject = g.subject;
        s.touch_wires(|b| Self::set_place(b, subject, at));
        drop(s);
        cx.notify();
        true
    }

    /// Let go: tidy the routing the move disturbed and run the checks again.
    pub(super) fn end_grab(&mut self, g: Grab, cx: &mut Context<Self>) {
        self.view.borrow_mut().dragging = Pick::None;
        if !g.started {
            return;
        }
        if let Ok(mut s) = self.session.lock() {
            s.touch(|b| {
                let routed = !b.tracks.is_empty();
                match g.subject {
                    Pick::Component(i) => reroute_around(b, i, routed),
                    // A hole or an off-board item changes what copper may go where.
                    Pick::Mount(_) if routed => {
                        route::autoroute(b);
                    }
                    _ => {}
                }
            });
            let _ = s.save();
        }
        self.refresh_cad(cx);
        mantis_cad::hold(false);
        cx.notify();
    }

    /// Re-run the board's CAD program in the background after a change made by hand, showing
    /// the previous parts until the new ones are ready, so the kernel never stalls the window.
    pub(super) fn refresh_cad(&mut self, cx: &mut Context<Self>) {
        let board = match self.session.lock() {
            Ok(s) if s.board.cad.is_some() => s.board.clone(),
            _ => return,
        };
        mantis_cad::hold(true);
        let task = cx.background_executor().spawn(async move { mantis_cad::warm(&board) });
        cx.spawn(async move |this, cx| {
            task.await;
            mantis_cad::hold(false);
            let _ = this.update(cx, |this, cx| {
                // Checks and the scene were made from the previous parts; make them again.
                if let Ok(mut s) = this.session.lock() {
                    s.touch(|_| {});
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Change one of the CAD program's parameters, or clear it back to the program's default.
    pub(super) fn set_param(&mut self, name: String, value: Option<f64>, cx: &mut Context<Self>) {
        self.change(cx, move |b| {
            let Some(cad) = b.cad.as_mut() else { return Ok(()) };
            match value {
                Some(v) => drop(cad.params.insert(name.clone(), v)),
                None => drop(cad.params.remove(&name)),
            }
            b.record("user", "cad", serde_json::json!({"action": "set_params", "name": name, "value": value}));
            Ok(())
        });
    }

    /// Move an object to a position exactly as a finished drag would: one
    /// undo step, the move, then the same tidy-up. Used by the scripted test hook.
    pub(super) fn scripted_move(&mut self, subject: Pick, at: [f64; 2], cx: &mut Context<Self>) {
        let mut g = Grab { subject, offset: [0.0, 0.0], z: 0.0, started: false };
        if let Ok(mut s) = self.session.lock() {
            let name = Self::name_of(&s.board, subject);
            let _ = s.edit(|b, _| {
                b.record("user", "move", serde_json::json!({"object": name}));
                Ok(())
            });
            s.touch_wires(|b| Self::set_place(b, subject, at));
            g.started = true;
        }
        self.end_grab(g, cx);
    }

    /// Run `f` as one undoable edit, then save.
    fn change(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Board) -> anyhow::Result<()>) {
        if self.busy {
            return;
        }
        if let Ok(mut s) = self.session.lock() {
            if let Err(e) = s.edit(|b, _| f(b)) {
                self.items.push(Item::Error(format!("{e:#}")));
            }
            let _ = s.save();
        }
        self.refresh_cad(cx);
        cx.notify();
    }

    /// The cap or custom part a picked enclosure piece stands for; `None` for the case itself.
    fn fitted(b: &Board, target: Pick) -> Option<mantis_core::mech::Source> {
        let Pick::Piece(i) = target else { return None };
        let source = mantis_core::mech::build(b)?.pieces.get(i)?.source.clone();
        matches!(source, mantis_core::mech::Source::Cap(_) | mantis_core::mech::Source::Part(_)).then_some(source)
    }

    pub(super) fn delete(&mut self, target: Pick, cx: &mut Context<Self>) {
        if matches!(target, Pick::None | Pick::Board | Pick::Pad { .. }) {
            return;
        }
        if let Pick::Piece(_) = target {
            // Only caps and custom parts can go; the case itself is changed through its settings.
            let source = self.session.lock().ok().and_then(|s| Self::fitted(&s.board, target));
            let Some(source) = source else { return };
            self.view.borrow_mut().selected = Pick::None;
            self.change(cx, |b| {
                let Some(spec) = b.enclosure.as_mut() else { return Ok(()) };
                let name = match &source {
                    mantis_core::mech::Source::Cap(r) => {
                        spec.caps.retain(|c| &c.refdes != r);
                        format!("Cap {r}")
                    }
                    mantis_core::mech::Source::Part(n) => {
                        spec.parts.retain(|p| &p.name != n);
                        n.clone()
                    }
                    mantis_core::mech::Source::Case | mantis_core::mech::Source::Program => return Ok(()),
                };
                b.record("user", "delete", serde_json::json!({"object": name}));
                Ok(())
            });
            return;
        }
        self.view.borrow_mut().selected = Pick::None;
        self.change(cx, |b| {
            let routed = !b.tracks.is_empty();
            let name = Self::name_of(b, target);
            match target {
                Pick::Component(i) if i < b.components.len() => {
                    let nets: Vec<String> = b.components[i].pins.values().cloned().collect();
                    b.components.remove(i);
                    if routed {
                        route::route_nets(b, &nets);
                    }
                }
                Pick::Mechanical(i) if i < b.mechanicals.len() => drop(b.mechanicals.remove(i)),
                Pick::Mount(i) if i < b.mount_holes.len() => drop(b.mount_holes.remove(i)),
                Pick::Wire(i) if i < b.wires.len() => drop(b.wires.remove(i)),
                Pick::Track(i) if i < b.tracks.len() => drop(b.tracks.remove(i)),
                Pick::Via(i) if i < b.vias.len() => drop(b.vias.remove(i)),
                _ => {}
            }
            b.record("user", "delete", serde_json::json!({"object": name}));
            Ok(())
        });
    }

    pub(super) fn rotate(&mut self, target: Pick, cx: &mut Context<Self>) {
        self.change(cx, |b| {
            let routed = !b.tracks.is_empty();
            match target {
                Pick::Component(i) if i < b.components.len() => {
                    b.components[i].rot = (b.components[i].rot + 90).rem_euclid(360);
                    reroute_around(b, i, routed);
                }
                Pick::Mechanical(i) if i < b.mechanicals.len() => b.mechanicals[i].rot = (b.mechanicals[i].rot + 90).rem_euclid(360),
                _ => {}
            }
            Ok(())
        });
    }

    pub(super) fn flip(&mut self, target: Pick, cx: &mut Context<Self>) {
        self.change(cx, |b| {
            let routed = !b.tracks.is_empty();
            match target {
                Pick::Component(i) if i < b.components.len() => {
                    b.components[i].side = b.components[i].side.other();
                    reroute_around(b, i, routed);
                }
                Pick::Mechanical(i) if i < b.mechanicals.len() => b.mechanicals[i].side = b.mechanicals[i].side.other(),
                Pick::Mount(i) if i < b.mount_holes.len() => b.mount_holes[i].side = b.mount_holes[i].side.other(),
                _ => {}
            }
            Ok(())
        });
    }

    pub(super) fn nudge(&mut self, dx: f64, dy: f64, cx: &mut Context<Self>) {
        let target = self.view.borrow().selected;
        if !Self::movable(target) {
            return;
        }
        self.change(cx, |b| {
            let routed = !b.tracks.is_empty();
            if let Some((at, _)) = Self::place_of(b, target) {
                Self::set_place(b, target, [snap(at[0] + dx, FINE), snap(at[1] + dy, FINE)]);
            }
            if let Pick::Component(i) = target {
                reroute_around(b, i, routed);
            }
            Ok(())
        });
    }

    fn reroute(&mut self, target: Pick, cx: &mut Context<Self>) {
        self.change(cx, |b| {
            let nets = match target {
                Pick::Component(i) => route::nets_disturbed_by(b, i),
                Pick::Track(i) => b.tracks.get(i).map(|t| vec![t.net.clone()]).unwrap_or_default(),
                Pick::Via(i) => b.vias.get(i).map(|v| vec![v.net.clone()]).unwrap_or_default(),
                _ => vec![],
            };
            let r = route::route_nets(b, &nets);
            if !r.nets_failed.is_empty() {
                anyhow::bail!("Could not route: {}", r.nets_failed.join(", "));
            }
            Ok(())
        });
    }

    /// What the menu offers for a target: command, title, one line of what it does, destructive.
    pub(super) fn menu_items(&self, target: Pick) -> Vec<(Command, &'static str, &'static str, bool)> {
        let ask = (Command::Ask, "Ask", "Attach it to your next message", false);
        let suggest = (Command::Suggest, "Suggest", "Have Claude review it and propose changes", false);
        let delete = (Command::Delete, "Delete", "Remove it from the board", true);
        let fitted = self.session.lock().map(|s| Self::fitted(&s.board, target).is_some()).unwrap_or(false);
        match target {
            Pick::Component(_) => {
                let mut items = vec![ask, suggest, (Command::Rotate, "Rotate", "Turn it a quarter turn", false), (Command::Flip, "Flip", "Move it to the other face of the board", false), (Command::Reroute, "Reroute", "Route its nets again", false)];
                items.push(delete);
                items
            }
            Pick::Piece(_) if fitted => vec![ask, suggest, (Command::Delete, "Delete", "Remove it from the enclosure", true)],
            Pick::Mechanical(_) => vec![ask, suggest, (Command::Rotate, "Rotate", "Turn it a quarter turn", false), (Command::Flip, "Flip", "Move it to the other face of the board", false), delete],
            Pick::Mount(_) => vec![ask, (Command::Flip, "Flip", "Put the screw head on the other face", false), delete],
            Pick::Wire(_) => vec![
                ask,
                (Command::Release, "Release", "Let go of every point it is held at", false),
                (Command::Refit, "Refit", "Recut it to the length its route needs", false),
                delete,
            ],
            Pick::Track(_) | Pick::Via(_) => vec![ask, (Command::Reroute, "Reroute", "Route this net again", false), delete],
            Pick::Piece(_) => vec![ask, suggest],
            _ => vec![(Command::Fit, "Fit", "Frame the whole board", false), (Command::RouteAll, "Route", "Route every net", false)],
        }
    }

    pub(super) fn run_command(&mut self, cmd: Command, target: Pick, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        match cmd {
            Command::Ask => {
                self.select(target, cx);
                self.focus_input(window, cx);
            }
            Command::Suggest => {
                self.select(target, cx);
                self.submit("Review what I have selected: is it the right choice, value and position for this design? Suggest specific changes and wait for my go-ahead before making any.".into(), cx);
            }
            Command::Rotate => self.rotate(target, cx),
            Command::Flip => self.flip(target, cx),
            Command::Reroute => self.reroute(target, cx),
            Command::Release | Command::Refit => self.change(cx, |b| {
                if let Pick::Wire(i) = target
                    && let Some(w) = b.wires.get_mut(i)
                {
                    w.shape.clear();
                    if cmd == Command::Release {
                        w.waypoints.clear();
                        w.hold_at.clear();
                    } else {
                        w.length_mm = None;
                    }
                }
                Ok(())
            }),
            Command::Delete => self.delete(target, cx),
            Command::Fit => self.view.borrow_mut().refit(),
            Command::RouteAll => self.route(cx),
        }
        cx.notify();
    }

    /// The right-click menu, placed at the pointer and kept inside the view.
    pub(super) fn render_menu(&self, cx: &mut Context<Self>) -> Option<Div> {
        let menu = self.menu.as_ref()?;
        let t = self.theme;
        let items = self.menu_items(menu.target);
        let bounds = self.view.borrow().bounds;
        let (width, row) = (236.0f32, 46.0f32);
        let height = items.len() as f32 * row + 8.0;
        let x = (f32::from(menu.pos.x - bounds.origin.x)).min(f32::from(bounds.size.width) - width - 8.0).max(8.0);
        let y = (f32::from(menu.pos.y - bounds.origin.y)).min(f32::from(bounds.size.height) - height - 8.0).max(8.0);
        let target = menu.target;
        let mut panel = div()
            .absolute()
            .left(px(x))
            .top(px(y))
            .w(px(width))
            .p(px(4.))
            .flex()
            .flex_col()
            .rounded(px(10.))
            .bg(rgb(0x1b1d21))
            .border_1()
            .border_color(rgb(0x30343a))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());
        for (i, (cmd, title, hint, destructive)) in items.into_iter().enumerate() {
            panel = panel.child(
                div()
                    .id(("menu", i))
                    .h(px(row))
                    .px(px(10.))
                    .flex()
                    .flex_col()
                    .justify_center()
                    .rounded(px(7.))
                    .cursor_pointer()
                    .when(destructive, |d| d.bg(t.red).hover(|s| s.opacity(0.9)))
                    .when(!destructive, |d| d.hover(|s| s.bg(rgb(0x2a2d33))))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.run_command(cmd, target, window, cx)))
                    .child(div().text_size(px(13.)).line_height(px(16.)).font_weight(FontWeight::MEDIUM).text_color(rgb(0xf2f3f5)).child(title))
                    .child(div().text_size(px(12.)).line_height(px(16.)).text_color(if destructive { rgb(0xffe3e3) } else { rgb(0x9aa0aa) }).child(hint)),
            );
        }
        Some(panel)
    }
}
