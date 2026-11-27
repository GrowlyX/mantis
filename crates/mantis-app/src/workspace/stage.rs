//! The board view and what floats over it: the view switches, the actions,
//! the card for what is selected, and the right-click menu.

use super::*;
use gpui::{canvas, div, px};
use mantis_ui::{Badge, BadgeVariant, Button, ButtonSize, ButtonVariant, Card, CardHeader, ContextMenu, Tabs, Theme};

/// The six ways up a gravity test is replayed, as the switch names them.
const WAYS: [&str; 6] = ["Upright", "Upside down", "Front", "Back", "Left", "Right"];

impl Workspace {
    /// The switches at the top left: what is drawn, and how.
    fn view_switches(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (mode, case, exploded) = {
            let v = self.view.borrow();
            (v.mode, v.case, v.exploded)
        };
        let has_case = self.session.lock().map(|s| s.board.enclosure.is_some() || s.board.cad.is_some()).unwrap_or(false);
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

    /// The actions at the top right.
    fn actions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let testable = self.session.lock().map(|s| s.board.enclosure.is_some() || s.board.cad.is_some() || !s.board.mechanicals.is_empty()).unwrap_or(false);
        let way = self.view.borrow().play.as_ref().map(|p| p.run);
        let quiet = |id: &'static str, label: &'static str, icon: &'static str| Button::new(id, label).variant(ButtonVariant::Secondary).size(ButtonSize::Sm).icon_start(icon);
        let row = div().flex().items_center().gap(px(8.));
        if let Some(way) = way {
            return row
                .child(quiet("replay", "Replay", "refresh").on_click(click(cx, move |this, _, _| this.view.borrow_mut().show_way(way))))
                .child(Button::new("done", "Done").size(ButtonSize::Sm).on_click(click(cx, |this, _, _| this.view.borrow_mut().stop_play())));
        }
        row.when(testable, |d| d.child(quiet("gravity", "Gravity", "arrow-down").tooltip("Turn it each way up and see what comes loose").on_click(click(cx, |this, _, cx| this.gravity(None, cx)))))
            .child(quiet("fit", "Fit", "zoom-scan").on_click(click(cx, |this, _, _| this.view.borrow_mut().refit())))
            .child(quiet("route", "Route", "route").on_click(click(cx, |this, _, cx| this.route(cx))))
            .child(Button::new("export", "Export").size(ButtonSize::Sm).icon_start("file-export").on_click(click(cx, |this, _, cx| this.export(cx))))
    }

    pub(super) fn stage(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        // The renderer paints its own backdrop and selection outline, in the theme's colours.
        let (view, session, backdrop, outline) = (self.view.clone(), self.session.clone(), bytes(t.background), bytes(t.primary));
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
            .child(canvas(move |bounds, window, _| view.borrow_mut().prepare(bounds, window.scale_factor(), &session, backdrop, outline), move |bounds, _, window, _| paint_view.borrow_mut().paint(bounds, window)).size_full())
            // One bar across the top: the switches at the left, the actions at the right. When the
            // view is too narrow for both, the actions wrap onto a second line instead of covering them.
            .child(
                div()
                    .absolute()
                    .top(px(12.))
                    .left(px(12.))
                    .right(px(12.))
                    .flex()
                    .flex_wrap()
                    .justify_between()
                    .gap(px(8.))
                    .child(div().flex().on_mouse_down(MouseButton::Left, stop).on_mouse_down(MouseButton::Right, stop).child(self.view_switches(cx)))
                    .child(div().flex().on_mouse_down(MouseButton::Left, stop).on_mouse_down(MouseButton::Right, stop).child(self.actions(cx))),
            )
            .when(self.rebuilding > 0, |d| {
                // The CAD program is running again after a change made by hand.
                d.child(div().absolute().bottom(px(12.)).right(px(12.)).child(Badge::new("Building").variant(BadgeVariant::Secondary).spinner("building")))
            })
            .when_some(selection, |d, (label, detail, why)| {
                let card = Card::new().small().header(CardHeader::new(label).description(detail).small());
                let card = if why.is_empty() { card } else { card.content(div().flex().flex_col().child(why)) };
                d.child(div().absolute().bottom(px(12.)).left(px(12.)).w(px(340.)).flex().flex_col().on_mouse_down(MouseButton::Left, stop).on_mouse_down(MouseButton::Right, stop).child(card))
            });
        // A right-click anywhere on the board opens the menu for what is under the pointer.
        ContextMenu::new("board-menu", self.menu_content(cx)).size_full().child(surface)
    }
}
