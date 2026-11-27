//! The rail down the left: the logo, a way to start a project, and every
//! project by the day it was last worked on.

use super::ui::{Ink, SWIFT, spinner};
use super::*;
use crate::projects;
use mantis_store::Project;
use gpui::{AnyElement, FontWeight, SharedString, div, px};
use mantis_ui::{AlertDialog, ButtonVariant, ChatText, ContextMenu, Icon, MenuContent, MenuItem, ScrollArea, Transition, Wordmark, alert_dialog_action, alert_dialog_cancel};
use std::time::SystemTime;

pub(super) const EXPANDED: f32 = 224.;
/// Collapsed, the rail is gone; its control stays in the top band, beside the window's buttons.
pub(super) const COLLAPSED: f32 = 0.;
/// A row, and the hairline of space between two.
const ROW: f32 = 32.;
const GAP: f32 = 1.;
/// A day's heading: the space above it, then its own height.
const DAY_ABOVE: f32 = 8.;
const DAY: f32 = 19.25;

/// Which rows the sliding highlight belongs to.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Rail {
    Actions,
    Projects,
}

impl Workspace {
    /// The highlight that follows the pointer from row to row, in one group of rows. `tops` is where each row starts.
    fn glide(&self, rail: Rail, tops: &[f32], window: &mut Window, cx: &App) -> AnyElement {
        let ink = Ink::of(cx);
        let name = if rail == Rail::Actions { "glide-actions" } else { "glide-projects" };
        let over = self.hovered_row.filter(|(r, i)| *r == rail && *i < tops.len()).map(|(_, i)| tops[i]);
        // It fades in where the pointer is and slides from the row it was last on.
        let seen = tween((name, 1usize), if over.is_some() { 1. } else { 0. }, Transition::ms(140, mantis_ui::Ease::EASE_OUT), window);
        if let Some(top) = over {
            self.last_row_top.set(top);
        }
        let top = tween((name, 0usize), self.last_row_top.get(), Transition::ms(180, SWIFT), window);
        div().absolute().top(px(top)).left(px(8.)).right(px(8.)).h(px(ROW)).rounded(px(7.)).bg(ink.hover2).opacity(seen).into_any_element()
    }

    /// One row of the rail: an icon and a label, or a project's name.
    #[allow(clippy::too_many_arguments)]
    fn rail_row(&self, id: (&'static str, usize), at: (Rail, usize), icon: Option<&'static str>, label: SharedString, active: bool, trailing: Option<AnyElement>, collapsed: f32, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let ink = Ink::of(cx);
        let tone = if active { ink.ink } else { ink.ink2 };
        // Collapsed, a row is its icon alone: 36 wide, and the words slide away to the left.
        let copy = 1. - collapsed;
        div()
            .id(id)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .mx(px(8.))
            .h(px(ROW))
            .w(px(EXPANDED - 16. - (EXPANDED - 16. - 36.) * collapsed))
            .rounded(px(8.))
            .px(px(8.))
            .cursor_pointer()
            .when(active, |d| d.bg(ink.hover2))
            .on_hover(cx.listener(move |this, over: &bool, _, cx| {
                if *over {
                    this.hovered_row = Some(at);
                } else if this.hovered_row == Some(at) {
                    this.hovered_row = None;
                }
                // The highlight follows the pointer in this column only.
                this.touch(Column::Rail, cx);
            }))
            .when_some(icon, |d, icon| d.child(div().flex().flex_none().size(px(20.)).items_center().justify_center().child(Icon::new(icon).size(px(18.)).color(tone))))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .when(icon.is_some(), |d| d.ml(px(6.)))
                    .text_size(px(14.))
                    .line_height(px(21.))
                    .text_color(tone)
                    .opacity(copy)
                    .child(ChatText::new(label).truncate()),
            )
            .children(trailing)
    }

    /// Where the top band's own content starts: past the window's buttons, unless the window
    /// is full screen and has none.
    pub(super) fn band_start(&self, window: &Window) -> f32 {
        if window.is_fullscreen() { 14. } else { LIGHTS_X + LIGHTS_WIDTH + 14. }
    }

    /// The control that folds the rail away or brings it back. It keeps its place in the top
    /// band either way, so it is drawn over the window rather than inside the rail.
    pub(super) fn sidebar_control(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ink = Ink::of(cx);
        let collapsed = self.sidebar_collapsed;
        div()
            .id("sidebar-control")
            .absolute()
            .top(px((BAND - 28.) / 2.))
            .left(px(self.band_start(window)))
            .flex()
            .size(px(28.))
            .items_center()
            .justify_center()
            .rounded(px(8.))
            .text_color(ink.ink3)
            .cursor_pointer()
            .hover(|s| s.bg(ink.hover2).text_color(ink.ink))
            .tooltip(mantis_ui::tooltip(if collapsed { "Expand sidebar" } else { "Collapse sidebar" }))
            .on_click(click(cx, |this, _, _| this.toggle_sidebar()))
            .child(Icon::new(if collapsed { "layout-sidebar-left-expand" } else { "layout-sidebar-left-collapse" }).size(px(18.)))
    }

    /// The rail's share of the top band: the wordmark, after the window's buttons and the control.
    fn rail_head(&self, collapsed: f32, window: &Window, cx: &App) -> AnyElement {
        div()
            .id("rail-head")
            .relative()
            .flex_none()
            .h(px(BAND))
            .mb(px(8.))
            .border_b_1()
            .border_color(Ink::of(cx).line)
            // Pressed twice, the band does what a title bar does.
            .on_click(|ev, window, _| {
                if ev.click_count() == 2 {
                    window.titlebar_double_click();
                }
            })
            // The script's letters sit low in their box, so it is raised to share the title's centre line.
            .child(div().absolute().top(px((BAND - 18.) / 2. - 3.)).left(px(self.band_start(window) + 28. + 12. - 8. * collapsed)).opacity(1. - collapsed).child(Wordmark::new(px(18.))))
            .into_any_element()
    }

    /// "Projects", with the search that grows out of its icon.
    fn projects_header(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        let open = self.searching;
        let grown = tween("search-grow", if open { 1. } else { 0. }, Transition::ms(200, SWIFT), window);
        let inner = EXPANDED - 16.;
        let button = div()
            .id("search-projects")
            .flex()
            .flex_none()
            .size(px(28.))
            .items_center()
            .justify_center()
            .rounded(px(7.))
            .cursor_pointer()
            .text_color(if open { ink.ink } else { ink.ink3 })
            .when(!open, |d| d.hover(|s| s.bg(ink.hover2).text_color(ink.ink)))
            .tooltip(mantis_ui::tooltip(if open { "Close search" } else { "Search projects" }))
            .on_click(cx.listener(|this, _, window, cx| {
                this.set_searching(!this.searching, window, cx);
                cx.notify();
            }))
            .child(Icon::new("search").size(px(16.)));
        let shell = div()
            .absolute()
            .top(px(2.))
            .right(px(8.))
            .flex()
            .items_center()
            .h(px(28.))
            .w(px(28. + (inner - 16. - 28.) * grown))
            .rounded(px(8.))
            .overflow_hidden()
            .when(grown > 0.01, |d| d.bg(ink.field).border_1().border_color(mantis_ui::alpha(ink.line, grown)))
            .when(open, |d| d.child(div().flex().flex_col().flex_1().min_w_0().pl(px(8.)).text_size(px(13.)).opacity(grown).child(self.search_input.clone())))
            .child(button);
        div()
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .mx(px(8.))
            .mb(px(4.))
            .h(px(32.))
            .px(px(8.))
            .text_size(px(15.))
            .line_height(px(22.5))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(ink.ink)
            .child(div().opacity(1. - grown).child("Projects"))
            .child(shell)
            .into_any_element()
    }

    /// What a project's row carries at its end: working, or changed since it was last looked at.
    fn state_mark(&self, entry: &Project, window: &Window, cx: &mut App) -> Option<AnyElement> {
        let ink = Ink::of(cx);
        // Being fetched from the store counts as working too.
        let opening = self.opening.as_ref() == Some(&entry.id);
        let chat = self.chats.get(&entry.id);
        let mark = if opening || chat.is_some_and(|c| c.busy) {
            spinner(12., ink.ink3, window, cx).into_any_element()
        } else if chat.is_some_and(|c| c.unseen) {
            div().size(px(7.)).rounded_full().bg(ink.primary).into_any_element()
        } else {
            return None;
        };
        Some(div().flex().flex_none().size(px(12.)).items_center().justify_center().ml(px(6.)).child(mark).into_any_element())
    }

    fn project_list(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        let query = self.search_input.read(cx).text().trim().to_lowercase();
        let shown: Vec<&Project> = self.projects.iter().filter(|e| query.is_empty() || !self.searching || e.name.to_lowercase().contains(&query)).collect();
        let now = SystemTime::now();
        let mut list = div().relative().flex().flex_col().gap(px(GAP));
        let (mut tops, mut y, mut day) = (Vec::new(), 0f32, String::new());
        let mut rows: Vec<AnyElement> = Vec::new();
        for (index, entry) in shown.iter().enumerate() {
            let label = projects::day_label(entry.updated_at, now);
            if label != day {
                rows.push(div().flex_none().mx(px(8.)).mt(px(DAY_ABOVE)).h(px(DAY)).px(px(8.)).text_size(px(11.5)).line_height(px(17.25)).text_color(ink.ink3).child(SharedString::from(label.clone())).into_any_element());
                y += DAY_ABOVE + DAY + GAP;
                day = label;
            }
            tops.push(y);
            y += ROW + GAP;
            if self.renaming.as_ref() == Some(&entry.id) {
                rows.push(div().flex().flex_none().items_center().mx(px(8.)).h(px(ROW)).rounded(px(8.)).bg(ink.hover2).px(px(8.)).text_size(px(14.)).child(div().flex().flex_col().flex_1().min_w_0().child(self.rename_input.clone())).into_any_element());
                continue;
            }
            let active = entry.id == self.project;
            let path = entry.id.clone();
            let menu_path = entry.id.clone();
            rows.push(
                self.rail_row(("project", index), (Rail::Projects, index), None, entry.name.clone().into(), active, self.state_mark(entry, window, cx), 0., cx)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_searching(false, window, cx);
                        this.open_project(path.clone(), window, cx);
                    }))
                    // The menu that is about to open is for this project.
                    .on_mouse_down(gpui::MouseButton::Right, cx.listener(move |this, _, _, cx| {
                        this.menu_project = Some(menu_path.clone());
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        list = list.child(self.glide(Rail::Projects, &tops, window, cx)).children(rows);
        if shown.is_empty() {
            list = list.child(div().mx(px(8.)).px(px(8.)).py(px(8.)).text_size(px(12.5)).line_height(px(18.75)).text_color(ink.ink3).child(if query.is_empty() || !self.searching { "No projects yet" } else { "No projects found" }));
        }
        let menu = MenuContent::new()
            .width(px(176.))
            .item(MenuItem::new("Rename").icon("pencil").on_select(chosen(cx, |this, window, cx| {
                if let Some(path) = this.menu_project.clone() {
                    this.begin_rename(path, window, cx);
                }
            })))
            .item(MenuItem::new("Delete").icon("trash").destructive().on_select(chosen(cx, |this, _, _| this.pending_delete = this.menu_project.clone())));
        ContextMenu::new("project-menu", menu).child(list.pb(px(8.))).into_any_element()
    }

    pub(super) fn sidebar(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ink = Ink::of(cx);
        let collapsed = tween("sidebar-collapsed", if self.sidebar_collapsed { 1. } else { 0. }, Transition::ms(280, SWIFT), window);
        let width = EXPANDED - (EXPANDED - COLLAPSED) * collapsed;
        let actions = div()
            .relative()
            .flex()
            .flex_col()
            .gap(px(GAP))
            .child(self.glide(Rail::Actions, &[0.], window, cx))
            .child(self.rail_row(("rail", 0), (Rail::Actions, 0), Some("folder-plus"), "New project".into(), false, None, collapsed, cx).on_click(cx.listener(|this, _, window, cx| this.new_project(window, cx))));
        let history = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .mt(px(12.))
            .opacity(1. - collapsed)
            .child(self.projects_header(window, cx))
            .child(div().flex().flex_col().flex_1().min_h_0().child(ScrollArea::new("projects").size_full().child(self.project_list(window, cx))));
        let _ = width;
        div().flex().size_full().overflow_hidden().bg(ink.canvas).when(collapsed < 0.999, |d| d.border_r_1().border_color(ink.line)).child(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .min_h_0()
                .h_full()
                .w(px(EXPANDED))
                .pb(px(10.))
                .child(self.rail_head(collapsed, window, cx))
                .child(actions)
                // Folded away, the list is not there to be pressed.
                .when(collapsed < 0.999, |d| d.child(history)),
        )
    }

    /// Deleting a project cannot be taken back from here, so it is asked first.
    pub(super) fn delete_dialog(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let title = self.pending_delete.as_deref().map(|id| self.project_name(id)).unwrap_or_default();
        AlertDialog::new("delete-project", self.pending_delete.is_some())
            .title("Delete this project?")
            .description(format!("“{title}” will be removed, with its conversation, its files and what was noted about it."))
            .footer(alert_dialog_cancel("delete-cancel", "Cancel").on_click(click(cx, |this, _, _| this.pending_delete = None)))
            .footer(alert_dialog_action("delete-go", "Delete project").variant(ButtonVariant::Destructive).on_click(cx.listener(|this, _, window, cx| {
                if let Some(path) = this.pending_delete.take() {
                    this.delete_project(path, window, cx);
                }
                cx.notify();
            })))
    }
}
