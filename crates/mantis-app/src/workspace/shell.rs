//! The window's three columns: the rail, the conversation under its title,
//! and the board in a panel that can be widened, filled or put away.

use super::ui::Ink;
use super::*;
use gpui::{AnyElement, AnyView, FontWeight, SharedString, StyleRefinement, div, px, relative};
use mantis_ui::{ChatText, Icon, ResizableHandle, ResizablePanel, ResizablePanelGroup};

/// The board panel is never narrower than this, and never leaves the conversation less than `MIN_CHAT`.
const MIN_PANEL: f32 = 320.;
const MIN_CHAT: f32 = 380.;
/// Dragging this far past the widest split gives the board the whole window.
const FULL_OVERSHOOT: f32 = 96.;

/// A drag of the divider between the conversation and the board.
#[derive(Clone, Copy)]
pub(super) struct Resize {
    /// How far inside the panel's edge the pointer took hold.
    grab: f32,
}

impl Workspace {
    /// The widest the board panel may be dragged in a window this wide.
    fn widest_panel(&self, window: &Window) -> f32 {
        let shared = f32::from(window.viewport_size().width) - self.sidebar_width.get();
        (shared - MIN_CHAT).max(MIN_PANEL)
    }

    /// The board panel's width as it is drawn, if it has been set by hand.
    fn panel_width(&self, window: &Window) -> Option<f32> {
        self.board_width.map(|w| w.clamp(MIN_PANEL, self.widest_panel(window)))
    }

    pub(super) fn resize_move(&mut self, ev: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(resize) = self.resizing else { return };
        if ev.pressed_button.is_none() {
            self.resize_end(cx);
            return;
        }
        let asked = f32::from(window.viewport_size().width) - (f32::from(ev.position.x) - resize.grab);
        let widest = self.widest_panel(window);
        self.board_width = Some(asked.clamp(MIN_PANEL, widest));
        self.board_wide = asked >= widest + FULL_OVERSHOOT;
        cx.notify();
    }

    pub(super) fn resize_end(&mut self, cx: &mut Context<Self>) {
        if self.resizing.take().is_some() {
            self.save_layout();
            cx.notify();
        }
    }

    /// The conversation's title bar: which project this is, and the way back to the board when it is put away.
    fn header(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        // The title lines up with the conversation's own gutter.
        let gutter: f32 = 16.;
        // With the rail folded away, the title starts after the window's buttons and the rail's control.
        let start = gutter.max(self.band_start(window) + 28. + 14. - self.sidebar_width.get());
        let title: SharedString = self.title().into();
        let chat: SharedString = self.chat_title(&self.chat_id).into();
        let show_board = div()
            .id("show-board")
            .flex()
            .flex_none()
            .size(px(28.))
            .items_center()
            .justify_center()
            .rounded(px(8.))
            .text_color(ink.ink3)
            .cursor_pointer()
            .hover(|s| s.bg(ink.hover2).text_color(ink.ink))
            .tooltip(mantis_ui::tooltip("Show the board"))
            .on_click(click(cx, |this, _, _| {
                this.board_open = true;
                this.save_layout();
            }))
            .child(Icon::new("layout-sidebar-right").size(px(18.)));
        div()
            .id("band")
            .on_click(|ev, window, _| {
                if ev.click_count() == 2 {
                    window.titlebar_double_click();
                }
            })
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(px(4.))
            .h(px(BAND))
            .w_full()
            .pl(px(start))
            .pr(px(gutter))
            // One line runs under the band, the whole width of the window.
            .border_b_1()
            .border_color(ink.line)
            // The project, then which of its conversations this is.
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(14.))
                    .line_height(px(20.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(div().flex().flex_col().flex_shrink().min_w_0().max_w(relative(0.5)).text_color(ink.ink3).child(ChatText::new(title).truncate()))
                    .child(div().flex_none().text_color(ink.ink3).child("/"))
                    .child(div().flex().flex_col().flex_1().min_w_0().text_color(ink.ink).child(ChatText::new(chat).truncate())),
            )
            .when(!self.board_open, |d| d.child(show_board))
            .into_any_element()
    }

    /// What can be done with the board, at the right of its panel's title.
    fn board_actions(&self, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        let b = &self.design.board;
        let testable = b.enclosure.is_some() || b.cad.is_some() || !b.mechanicals.is_empty();
        let way = self.view.borrow().play.as_ref().map(|p| p.run);
        let round = |id: &'static str| {
            div().id(id).flex().flex_none().items_center().justify_center().h(px(32.)).rounded_full().text_color(ink.ink2).cursor_pointer().hover(|s| s.bg(ink.hover).text_color(ink.ink))
        };
        // A narrow panel keeps the icons and lets the words go.
        let roomy = self.panel_width_now.get() >= 560.;
        let text = |id: &'static str, label: &'static str, icon: &'static str| {
            let button = round(id).child(Icon::new(icon).size(px(15.)));
            if roomy { button.gap(px(8.)).px(px(12.)).child(div().text_size(px(12.)).line_height(px(18.)).child(label)) } else { button.w(px(32.)).tooltip(mantis_ui::tooltip(label)) }
        };
        let icon = |id: &'static str, icon: &'static str, tip: &'static str| round(id).w(px(32.)).tooltip(mantis_ui::tooltip(tip)).child(Icon::new(icon).size(px(16.)));
        let mut row = div().flex().flex_none().items_center().gap(px(4.));
        if let Some(way) = way {
            // While a gravity test is replayed, the actions are to watch it again or leave it.
            row = row
                .child(text("replay", "Replay", "refresh").on_click(click(cx, move |this, _, _| this.view.borrow_mut().show_way(way))))
                .child(text("done", "Done", "check").on_click(click(cx, |this, _, _| this.view.borrow_mut().stop_play())));
        } else {
            row = row
                .when(testable, |d| d.child(text("gravity", "Gravity", "arrow-down").on_click(click(cx, |this, _, cx| this.gravity(None, cx)))))
                .child(text("fit", "Fit", "zoom-scan").on_click(click(cx, |this, _, _| this.view.borrow_mut().refit())))
                .child(text("route", "Route", "route").on_click(click(cx, |this, _, cx| this.route(cx))))
                .child(text("export", "Export", "file-export").on_click(click(cx, |this, _, cx| this.export(cx))));
        }
        let wide = self.board_wide;
        row.child(icon("widen", if wide { "arrows-minimize" } else { "arrows-maximize" }, if wide { "Show the conversation" } else { "Fill the window" }).on_click(click(cx, |this, _, _| {
            this.board_wide = !this.board_wide;
            this.save_layout();
        })))
        .child(icon("hide-board", "x", "Hide the board").on_click(click(cx, |this, _, _| {
            this.board_open = false;
            this.board_wide = false;
            this.save_layout();
        })))
        .into_any_element()
    }

    /// The divider at the panel's left edge: drag to resize, press twice to go back to an even split.
    fn divider(&self, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        let dragging = self.resizing.is_some();
        div()
            .id("board-divider")
            .group("board-divider")
            .absolute()
            .top_0()
            .bottom_0()
            .left_0()
            .w(px(7.))
            .flex()
            .justify_center()
            .cursor_col_resize()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    if ev.click_count >= 2 {
                        this.board_width = None;
                        this.board_wide = false;
                        this.resizing = None;
                        this.save_layout();
                    } else {
                        // Hold of the edge is taken where it is drawn, so it does not jump to the pointer.
                        let width = this.panel_width_now.get();
                        let edge = f32::from(window.viewport_size().width) - width;
                        this.resizing = Some(Resize { grab: f32::from(ev.position.x) - edge });
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .child(div().w(px(2.)).h_full().rounded_full().when(dragging, |d| d.bg(ink.ring)).when(!dragging, |d| d.group_hover("board-divider", |s| s.bg(ink.line_strong))))
            .into_any_element()
    }

    /// The board in its panel: a title with the actions, the view, and the checks under it.
    pub(super) fn board_panel(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        // A held wire or a replay is a running simulation: keep drawing frames while it moves.
        if self.view.borrow_mut().animating() {
            window.request_animation_frame();
        }
        let name: SharedString = self.design.board.name.clone().into();
        let header = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .h(px(BAND))
            .pl(px(16.))
            .pr(px(8.))
            .border_b_1()
            .border_color(ink.line)
            .child(div().flex().flex_col().flex_1().min_w_0().text_size(px(14.)).line_height(px(20.)).font_weight(FontWeight::MEDIUM).text_color(ink.ink).child(ChatText::new(name).truncate()))
            .child(self.board_actions(cx));
        // The Design tab is a CAD browser and inspector, and the Files tab a file tree beside the
        // file on show; each gets half the column to itself, and its split is remembered apart
        // from the other tabs'.
        let design = matches!(self.tab, Tab::Design | Tab::Files);
        let body = ResizablePanelGroup::vertical(match self.tab {
            Tab::Design => "board-design",
            Tab::Files => "board-files",
            _ => "board",
        })
        .size_full()
        .panel(ResizablePanel::new().default_size(if design { 52. } else { 70. }).min_size(30.).child(self.stage(cx)))
        .handle(ResizableHandle::new())
        .panel(ResizablePanel::new().default_size(if design { 48. } else { 30. }).min_size(12.).child(self.panel(cx)));
        // Beside the conversation it is ruled off from it; filling the window it has no neighbour.
        let panel = div().relative().flex().flex_col().size_full().min_w_0().bg(ink.canvas).when(!self.board_wide, |d| d.border_l_1().border_color(ink.line));
        let _ = window;
        // Where the panel's edge is, for a drag that starts on it.
        let now = self.panel_width_now.clone();
        let measure = gpui::canvas(
            move |bounds: gpui::Bounds<Pixels>, window, _| {
                let width = f32::from(bounds.size.width);
                if (width - now.get()).abs() > 0.5 {
                    now.set(width);
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        panel.child(measure).child(header).child(div().flex().flex_col().flex_1().min_h_0().child(body)).when(!self.board_wide, |d| d.child(self.divider(cx))).into_any_element()
    }

    /// The conversation's column: its title bar and the thread under it.
    pub(super) fn conversation(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        div().flex().flex_col().size_full().min_w_0().child(self.header(window, cx)).child(div().flex().flex_col().flex_1().min_h_0().child(self.thread(window, cx))).into_any_element()
    }

    /// Everything in the window: the three columns side by side, each a view that is drawn
    /// again only when it has something new to show.
    pub(super) fn shell(&self, window: &mut Window) -> AnyElement {
        let Some([rail, conversation, board]) = self.panes.clone() else {
            return div().into_any_element();
        };
        // The rail's width is set here, so the title beside it is placed by the same number.
        let collapsed = tween("rail-width", if self.sidebar_collapsed { 1. } else { 0. }, mantis_ui::Transition::ms(280, super::ui::SWIFT), window);
        let width = super::sidebar::EXPANDED * (1. - collapsed);
        self.sidebar_width.set(width);
        let column = || StyleRefinement::default().flex().flex_col().h_full().min_w_0();
        // The board takes the width it was dragged to, or half of what the rail leaves, up to
        // 58% of the window; filling the window, it takes all of it.
        let board_style = match (self.board_wide, self.panel_width(window)) {
            (true, _) => column().flex_1(),
            (false, Some(width)) => column().flex_none().w(px(width)),
            (false, None) => column().flex_1().max_w(relative(0.58)),
        };
        let showing_board = self.board_open;
        div()
            .flex()
            .size_full()
            .overflow_hidden()
            .child(AnyView::from(rail).cached(column().flex_none().w(px(width))))
            // The conversation steps aside while the board fills the window.
            .when(!(showing_board && self.board_wide), |d| d.child(AnyView::from(conversation).cached(column().flex_1())))
            .when(showing_board, |d| d.child(AnyView::from(board).cached(board_style)))
            .into_any_element()
    }
}
