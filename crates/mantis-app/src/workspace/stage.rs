//! The board view and what floats over it: the view switches, the card for
//! what is selected, and the right-click menu.

use super::*;
use gpui::{canvas, div, px};
use mantis_core::mech::{COLORS, Finish, MATERIALS, Process};
use mantis_ui::{Badge, BadgeVariant, Button, ButtonSize, ButtonVariant, Card, CardHeader, ContextMenu, DropdownMenu, MenuContent, MenuItem, Tabs, Theme, alpha};

/// The six ways up a gravity test is replayed, as the switch names them.
const WAYS: [&str; 6] = ["Upright", "Upside down", "Front", "Back", "Left", "Right"];

impl Workspace {
    /// Choose what a mechanical part is made of and its colour. The choice is kept with the
    /// board and wins over what the part was drawn with; `None` goes back to that.
    fn set_finish(&mut self, part: String, change: impl FnOnce(&mut Finish) + 'static, cx: &mut Context<Self>) {
        if self.busy() {
            Toast::info("Wait for the turn to finish").description("The design is being changed by the agent.").show(cx);
            return;
        }
        self.change(cx, move |b| {
            let finish = b.finishes.entry(part.clone()).or_default();
            change(finish);
            if *finish == Finish::default() {
                b.finishes.remove(&part);
            }
            b.record("user", "finish", serde_json::json!({"part": part, "finish": b.finishes.get(&part)}));
            Ok(())
        });
    }

    /// The material menu and colour swatches under a selected part's card.
    fn finish_controls(&self, part: &str, material: &str, color: &str, cx: &mut Context<Self>) -> gpui::AnyElement {
        let t = Theme::of(cx);
        let known = mantis_core::mech::material(material);
        let chosen = MATERIALS.iter().position(|m| Some(m.name) == known.map(|k| k.name));
        let name = part.to_string();
        let pick = MenuContent::new().width(px(220.)).radio_group(
            chosen,
            MATERIALS.iter().map(|m| MenuItem::radio(m.name)),
            on(cx, move |this, i: usize, _, cx| {
                let material = MATERIALS[i.min(MATERIALS.len() - 1)].name.to_string();
                // A new material starts in its own colour unless one was chosen that it can take.
                this.set_finish(name.clone(), move |f| f.material = Some(material), cx);
            }),
        );
        let trigger = Button::new("finish-material", known.map_or(material.to_string(), |k| k.name.to_string())).variant(ButtonVariant::Outline).size(ButtonSize::Sm).icon_end("chevron-down");
        let menu = DropdownMenu::new("finish-material-menu", pick).trigger(trigger);
        let overridden = self.design.board.finishes.contains_key(part);
        let colored = known.is_none_or(|k| k.colored);
        let clear_ok = known.is_some_and(|k| k.process == Process::LaserCut || k.name == "Resin");
        let current = mantis_core::mech::color_rgb(color);
        let mut swatches = div().flex().flex_wrap().gap(px(6.));
        if colored {
            for (i, (label, rgb)) in COLORS.iter().enumerate().filter(|(_, (label, _))| *label != "clear" || clear_ok) {
                let (name, label) = (part.to_string(), label.to_string());
                let on_it = current == Some(*rgb) || color.eq_ignore_ascii_case(&label);
                let fill = gpui::rgb(u32::from_be_bytes([0, rgb[0], rgb[1], rgb[2]]));
                swatches = swatches.child(
                    div()
                        .id(("swatch", i))
                        .size(px(20.))
                        .rounded_full()
                        .bg(fill)
                        .border_1()
                        .border_color(alpha(t.foreground, 0.18))
                        .when(on_it, |d| d.border_2().border_color(t.primary))
                        .cursor_pointer()
                        .tooltip(mantis_ui::tooltip(label.clone()))
                        .on_click(click(cx, move |this, _, cx| {
                            let label = label.clone();
                            this.set_finish(name.clone(), move |f| f.color = Some(label), cx);
                        })),
                );
            }
        }
        let reset = part.to_string();
        div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(menu)
                    .child(div().flex_1())
                    .when(overridden, |d| {
                        d.child(Button::new("finish-reset", "As drawn").variant(ButtonVariant::Ghost).size(ButtonSize::Sm).tooltip("Use the material and colour the part was drawn with").on_click(click(cx, move |this, _, cx| {
                            this.set_finish(reset.clone(), |f| *f = Finish::default(), cx);
                        })))
                    }),
            )
            .when(colored, |d| d.child(swatches))
            .when(!colored, |d| d.child(div().text_color(t.muted_foreground).child("Its own colour")))
            .into_any_element()
    }

    /// The switches at the top left: what is drawn, and how.
    fn view_switches(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (mode, case, exploded) = {
            let v = self.view.borrow();
            (v.mode, v.case, v.exploded)
        };
        let has_case = self.design.board.enclosure.is_some() || self.design.board.cad.is_some() || self.design.board.design.as_ref().is_some_and(|d| !d.parts.is_empty());
        let way = self.view.borrow().play.as_ref().map(|p| p.run);
        let row = div().flex().flex_wrap().items_center().gap(px(8.));
        if let Some(way) = way {
            // While a gravity test is replayed, the switches choose which way up to watch.
            return row.child(Tabs::new("way", WAYS, way).on_change(on(cx, |this, i: usize, _, _| this.view.borrow_mut().show_way(i)))).when(has_case, |d| {
                d.child(Tabs::new("see", ["Case", "Ghost"], if case == CaseView::Closed { 0 } else { 1 }).on_change(on(cx, |this, i: usize, _, _| this.view.borrow_mut().case = if i == 0 { CaseView::Closed } else { CaseView::Ghost })))
            });
        }
        row.child(Tabs::new("mode", ["3D", "Copper"], if mode == ViewMode::Realistic { 0 } else { 1 }).on_change(on(cx, |this, i: usize, _, _| this.view.borrow_mut().set_mode(if i == 0 { ViewMode::Realistic } else { ViewMode::Layout })))).when(
            has_case && mode == ViewMode::Realistic,
            |d| {
                let shown = match case {
                    CaseView::Closed => 0,
                    CaseView::Ghost => 1,
                    CaseView::Hidden => 2,
                };
                d.child(Tabs::new("case", ["Case", "Ghost", "Board"], shown).on_change(on(cx, |this, i: usize, _, _| this.view.borrow_mut().case = [CaseView::Closed, CaseView::Ghost, CaseView::Hidden][i.min(2)])))
                    .child(Tabs::new("explode", ["Assembled", "Exploded"], usize::from(exploded)).on_change(on(cx, |this, i: usize, _, _| this.view.borrow_mut().exploded = i == 1)))
            },
        )
    }

    pub(super) fn stage(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        // The renderer paints its own backdrop and selection outline, in the theme's colours.
        let (view, design, backdrop, outline) = (self.view.clone(), self.design.clone(), bytes(t.background), bytes(t.primary));
        let paint_view = self.view.clone();
        let selection = self.describe(self.view.borrow().selected);
        // A press on something floating over the board is not a press on the board.
        let stop = |_: &MouseDownEvent, _: &mut Window, cx: &mut App| cx.stop_propagation();
        let surface = div()
            .size_full()
            .relative()
            .overflow_hidden()
            .bg(t.background)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::stage_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::stage_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::stage_down))
            .on_mouse_move(cx.listener(Self::stage_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::stage_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::stage_up))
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
                this.view.borrow_mut().stop_play();
                this.select(Pick::None, cx);
            }))
            .on_action(cx.listener(|this, _: &NudgeLeft, _, cx| this.nudge(-0.25, 0.0, cx)))
            .on_action(cx.listener(|this, _: &NudgeRight, _, cx| this.nudge(0.25, 0.0, cx)))
            .on_action(cx.listener(|this, _: &NudgeUp, _, cx| this.nudge(0.0, 0.25, cx)))
            .on_action(cx.listener(|this, _: &NudgeDown, _, cx| this.nudge(0.0, -0.25, cx)))
            .child(canvas(move |bounds, window, _| view.borrow_mut().prepare(bounds, window.scale_factor(), &design, backdrop, outline), move |bounds, _, window, _| paint_view.borrow_mut().paint(bounds, window)).size_full())
            // The switches float over the top left of the view.
            .child(div().absolute().top(px(12.)).left(px(12.)).right(px(12.)).flex().child(div().flex().on_mouse_down(MouseButton::Left, stop).on_mouse_down(MouseButton::Right, stop).child(self.view_switches(cx))))
            .when(self.view.borrow().blank(), |d| {
                // The first frame of a board is built on another thread; say so until it is here.
                d.child(div().absolute().top_0().left_0().size_full().flex().items_center().justify_center().child(Badge::new("Drawing the board").variant(BadgeVariant::Secondary).spinner("drawing")))
            })
            .when(self.rebuilding > 0 || self.view.borrow().behind(), |d| {
                // The parts on show are from before a change; the new ones are being built.
                d.child(div().absolute().bottom(px(12.)).right(px(12.)).child(Badge::new("Building").variant(BadgeVariant::Secondary).spinner("building")))
            })
            .when_some(selection, |d, (label, detail, why)| {
                // A mechanical part can be given another material or colour from here.
                let finish = matches!(self.view.borrow().selected, Pick::Piece(_)).then(|| {
                    let mut said = detail.split(" · ").skip(1);
                    let (material, color) = (said.next().unwrap_or_default().to_string(), said.next().unwrap_or_default().to_string());
                    self.finish_controls(&label, &material, &color, cx)
                });
                let card = Card::new().small().header(CardHeader::new(label).description(detail).small());
                let card = match (why.is_empty(), finish) {
                    (true, None) => card,
                    (false, None) => card.content(div().flex().flex_col().child(why)),
                    (_, Some(controls)) => card.content(div().flex().flex_col().gap(px(10.)).when(!why.is_empty(), |d| d.child(why)).child(controls)),
                };
                d.child(div().absolute().bottom(px(12.)).left(px(12.)).w(px(340.)).flex().flex_col().on_mouse_down(MouseButton::Left, stop).on_mouse_down(MouseButton::Right, stop).child(card))
            });
        // A right-click anywhere on the board opens the menu for what is under the pointer.
        ContextMenu::new("board-menu", self.menu_content(cx)).size_full().child(surface)
    }
}
