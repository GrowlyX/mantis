//! The rail down the left: the logo, a way to start a project, and every project
//! with its conversations under it.

use super::ui::{Ink, SWIFT, spinner};
use super::*;
use gpui::{AnyElement, FontWeight, SharedString, div, px};
use mantis_store::ChatInfo;
use mantis_ui::{AlertDialog, ButtonVariant, ChatText, ContextMenu, Icon, MenuContent, MenuItem, ScrollArea, Transition, Wordmark, alert_dialog_action, alert_dialog_cancel};

pub(super) const EXPANDED: f32 = 224.;
/// Collapsed, the rail is gone; its control stays in the top band, beside the window's buttons.
pub(super) const COLLAPSED: f32 = 0.;
/// A row, and the hairline of space between two.
const ROW: f32 = 32.;
const GAP: f32 = 1.;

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

    /// One row of the rail: an icon and a label, or a project's or conversation's name.
    /// `active` brightens its words, `filled` marks it as the one that is open.
    #[allow(clippy::too_many_arguments)]
    fn rail_row(
        &self,
        id: (&'static str, usize),
        at: (Rail, usize),
        icon: Option<&'static str>,
        label: SharedString,
        (active, filled): (bool, bool),
        trailing: Option<AnyElement>,
        collapsed: f32,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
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
            .when(filled, |d| d.bg(ink.hover2))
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

    /// What a row carries at its end: working, changed since it was last looked at, or for a
    /// conversation how long ago it was spoken in.
    fn state_mark(&self, chats: &[&str], age: Option<i64>, window: &Window, cx: &mut App) -> Option<AnyElement> {
        let ink = Ink::of(cx);
        // Being fetched from the store counts as working too.
        let opening = self.opening.as_deref().is_some_and(|o| chats.contains(&o));
        let state = |f: fn(&crate::transcript::Chat) -> bool| chats.iter().any(|c| self.chats.get(*c).is_some_and(f));
        let mark = if opening || state(|c| c.busy) {
            spinner(12., ink.ink3, window, cx).into_any_element()
        } else if state(|c| c.unseen) {
            div().size(px(7.)).rounded_full().bg(ink.primary).into_any_element()
        } else {
            let at = age?;
            return Some(div().flex_none().ml(px(6.)).text_size(px(11.5)).text_color(ink.ink3).child(SharedString::from(ago(at))).into_any_element());
        };
        Some(div().flex().flex_none().size(px(12.)).items_center().justify_center().ml(px(6.)).child(mark).into_any_element())
    }

    /// The field a row's name is edited in, in the row's place.
    fn naming_row(&self, indent: f32, cx: &App) -> AnyElement {
        let ink = Ink::of(cx);
        div()
            .flex()
            .flex_none()
            .items_center()
            .mx(px(8.))
            .h(px(ROW))
            .rounded(px(8.))
            .bg(ink.hover2)
            .pl(px(8. + indent))
            .pr(px(8.))
            .text_size(px(14.))
            .child(div().flex().flex_col().flex_1().min_w_0().child(self.rename_input.clone()))
            .into_any_element()
    }

    /// A small button at the end of a row, for what is done to the thing in it.
    fn row_button(&self, id: (&'static str, usize), icon: &'static str, tip: &'static str, cx: &App) -> gpui::Stateful<gpui::Div> {
        let ink = Ink::of(cx);
        div()
            .id(id)
            .flex()
            .flex_none()
            .size(px(22.))
            .ml(px(4.))
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .text_color(ink.ink3)
            .cursor_pointer()
            .hover(|s| s.bg(ink.hover).text_color(ink.ink))
            .tooltip(mantis_ui::tooltip(tip))
            .child(Icon::new(icon).size(px(14.)))
    }

    fn project_list(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        let query = self.search_input.read(cx).text().trim().to_lowercase();
        let searching = self.searching && !query.is_empty();
        let mut list = div().relative().flex().flex_col().gap(px(GAP));
        let (mut tops, mut y) = (Vec::new(), 0f32);
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut shown = 0;
        for (index, entry) in self.projects.iter().enumerate() {
            let chats = self.chats_of(&entry.id);
            // A search finds a project by its name or by the title of one of its conversations.
            let named = entry.name.to_lowercase().contains(&query);
            let chats: Vec<&ChatInfo> = if searching && !named { chats.into_iter().filter(|c| c.title.to_lowercase().contains(&query)).collect() } else { chats };
            if searching && !named && chats.is_empty() {
                continue;
            }
            shown += 1;
            let open = self.expanded.contains(&entry.id) || searching;
            let at = (Rail::Projects, tops.len());
            tops.push(y);
            y += ROW + GAP;
            if self.renaming == Some(Naming::Project(entry.id.clone())) {
                rows.push(self.naming_row(28., cx));
            } else {
                let hovered = self.hovered_row == Some(at);
                let ids: Vec<&str> = chats.iter().map(|c| c.id.as_str()).collect();
                // Folded, the row says what its conversations are doing; open, they say it themselves.
                let mark = if open { None } else { self.state_mark(&ids, None, window, cx) };
                let id = entry.id.clone();
                let add = self.row_button(("new-chat", index), "plus", "New chat", cx).on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.new_chat(id.clone(), window, cx);
                }));
                // Under the pointer, the tile turns into the way to fold the project.
                let lead = if hovered {
                    div()
                        .flex()
                        .flex_none()
                        .size(px(20.))
                        .items_center()
                        .justify_center()
                        .text_color(ink.ink3)
                        .child(Icon::new(if open { "chevron-down" } else { "chevron-right" }).size(px(14.)))
                        .into_any_element()
                } else {
                    form::tile(entry.icon.as_deref(), entry.color.as_deref(), 20., cx).into_any_element()
                };
                let trailing = div().flex().flex_none().items_center().children(mark).when(hovered, |d| d.child(add)).into_any_element();
                let toggle = entry.id.clone();
                let row = self
                    .rail_row(("project", index), at, None, entry.name.clone().into(), (entry.id == self.project, false), Some(trailing), 0., cx)
                    .child(div().absolute().left(px(8.)).top(px((ROW - 20.) / 2.)).child(lead))
                    .pl(px(36.))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_searching(false, window, cx);
                        if !this.expanded.remove(&toggle) {
                            this.expanded.insert(toggle.clone());
                        }
                        this.save_layout();
                        this.touch(Column::Rail, cx);
                    }));
                let (new, edit, rename, delete) = (entry.id.clone(), entry.id.clone(), entry.id.clone(), entry.id.clone());
                let menu = MenuContent::new()
                    .width(px(184.))
                    .item(MenuItem::new("New chat").icon("message-plus").on_select(chosen(cx, move |this, window, cx| this.new_chat(new.clone(), window, cx))))
                    .item(MenuItem::new("Edit project").icon("edit").on_select(chosen(cx, move |this, window, cx| this.edit_project(&edit, window, cx))))
                    .item(MenuItem::new("Rename").icon("pencil").on_select(chosen(cx, move |this, window, cx| this.begin_rename(Naming::Project(rename.clone()), window, cx))))
                    .separator()
                    .item(MenuItem::new("Delete project").icon("trash").destructive().on_select(chosen(cx, move |this, _, _| this.pending_delete = Some(Naming::Project(delete.clone())))));
                rows.push(ContextMenu::new(("project-menu", index), menu).child(row).into_any_element());
            }
            if !open {
                continue;
            }
            for (n, chat) in chats.iter().enumerate() {
                let at = (Rail::Projects, tops.len());
                tops.push(y);
                y += ROW + GAP;
                let key = index * 1000 + n;
                if self.renaming == Some(Naming::Chat(chat.id.clone())) {
                    rows.push(self.naming_row(28., cx));
                    continue;
                }
                let title = if chat.title.is_empty() { "New chat".to_string() } else { chat.title.clone() };
                let active = chat.id == self.chat_id;
                let mark = self.state_mark(&[chat.id.as_str()], Some(chat.updated_at), window, cx);
                let open = chat.id.clone();
                let row = self.rail_row(("chat", key), at, None, title.into(), (active, active), mark, 0., cx).pl(px(36.)).on_click(cx.listener(move |this, _, window, cx| {
                    this.set_searching(false, window, cx);
                    this.open_chat(open.clone(), window, cx);
                }));
                let (rename, delete) = (chat.id.clone(), chat.id.clone());
                let menu = MenuContent::new()
                    .width(px(176.))
                    .item(MenuItem::new("Rename").icon("pencil").on_select(chosen(cx, move |this, window, cx| this.begin_rename(Naming::Chat(rename.clone()), window, cx))))
                    .item(MenuItem::new("Delete chat").icon("trash").destructive().on_select(chosen(cx, move |this, _, _| this.pending_delete = Some(Naming::Chat(delete.clone())))));
                rows.push(ContextMenu::new(("chat-menu", key), menu).child(row).into_any_element());
            }
        }
        list = list.child(self.glide(Rail::Projects, &tops, window, cx)).children(rows);
        if shown == 0 {
            list = list.child(div().mx(px(8.)).px(px(8.)).py(px(8.)).text_size(px(12.5)).line_height(px(18.75)).text_color(ink.ink3).child(if searching {
                "No projects found"
            } else {
                "No projects yet"
            }));
        }
        list.pb(px(8.)).into_any_element()
    }

    pub(super) fn sidebar(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ink = Ink::of(cx);
        let collapsed = tween("sidebar-collapsed", if self.sidebar_collapsed { 1. } else { 0. }, Transition::ms(280, SWIFT), window);
        let width = EXPANDED - (EXPANDED - COLLAPSED) * collapsed;
        let actions = div().relative().flex().flex_col().gap(px(GAP)).child(self.glide(Rail::Actions, &[0.], window, cx)).child(
            self.rail_row(("rail", 0), (Rail::Actions, 0), Some("folder-plus"), "New project".into(), (false, false), None, collapsed, cx)
                .on_click(cx.listener(|this, _, window, cx| this.new_project(window, cx))),
        );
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

    /// Deleting a project or a conversation cannot be taken back from here, so it is asked first.
    pub(super) fn delete_dialog(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, description, action) = match &self.pending_delete {
            Some(Naming::Project(id)) => {
                ("Delete this project?", format!("“{}” will be removed, with its conversations, its files and what was noted about it.", self.project_name(id)), "Delete project")
            }
            Some(Naming::Chat(id)) => ("Delete this chat?", format!("“{}” will be removed. The design and the project's other chats stay as they are.", self.chat_title(id)), "Delete chat"),
            None => ("", String::new(), "Delete"),
        };
        AlertDialog::new("delete-project", self.pending_delete.is_some())
            .title(title)
            .description(description)
            .footer(alert_dialog_cancel("delete-cancel", "Cancel").on_click(click(cx, |this, _, _| this.pending_delete = None)))
            .footer(alert_dialog_action("delete-go", action).variant(ButtonVariant::Destructive).on_click(cx.listener(|this, _, window, cx| {
                match this.pending_delete.take() {
                    Some(Naming::Project(id)) => this.delete_project(id, window, cx),
                    Some(Naming::Chat(id)) => this.delete_chat(id, window, cx),
                    None => {}
                }
                cx.notify();
            })))
    }
}

/// How long ago, as briefly as a sidebar can say it: now, 5m, 3h, 2d, 6w.
fn ago(at: i64) -> String {
    let secs = (mantis_store::now_ms() - at).max(0) / 1000;
    match secs {
        s if s < 60 => "now".into(),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h", s / 3600),
        s if s < 86_400 * 14 => format!("{}d", s / 86_400),
        s => format!("{}w", s / (86_400 * 7)),
    }
}
