//! The dialog that starts a project, or changes what an existing one is called and how it
//! is marked in the sidebar.
//!
//! A new project is given a name, an icon and a colour, files or folders from this Mac to
//! start from (datasheets, a firmware tree, notes), and, if wanted, what it should be, which
//! is sent as its first message.

use super::ui::Ink;
use super::*;
use gpui::{PathPromptOptions, SharedString, div, px};
use mantis_ui::{Button, ButtonSize, ButtonVariant, ChatText, Dialog, Field, FieldGroup, Icon, ScrollArea, Theme, Toggle, ToggleSize, alpha};

/// The icons a project can be marked with: the kinds of thing Mantis makes.
pub(super) const ICONS: &[&str] = &[
    "cpu",
    "circuit-diode",
    "robot",
    "drone",
    "device-gamepad-2",
    "microphone",
    "antenna",
    "wifi",
    "bolt",
    "battery-charging",
    "bulb",
    "temperature",
    "heart-rate-monitor",
    "device-watch",
    "keyboard",
    "camera",
    "music",
    "radar",
    "car",
    "rocket",
    "home",
    "plant",
    "plug-connected",
    "tool",
];

/// The colours a project can be marked with, by name, as hue and saturation.
pub(super) const COLORS: &[(&str, f32, f32)] = &[
    ("gray", 0.6, 0.06),
    ("red", 0.0, 0.72),
    ("orange", 0.07, 0.85),
    ("amber", 0.12, 0.9),
    ("green", 0.37, 0.55),
    ("teal", 0.48, 0.6),
    ("blue", 0.6, 0.75),
    ("violet", 0.73, 0.6),
    ("pink", 0.92, 0.65),
];

/// A project's colour as it is drawn: the theme's own accent when it has none.
pub(super) fn hue(name: Option<&str>, cx: &App) -> Hsla {
    let t = Theme::of(cx);
    match name.and_then(|n| COLORS.iter().find(|(c, ..)| *c == n)) {
        Some((_, h, s)) => gpui::hsla(*h, *s, if t.is_dark() { 0.66 } else { 0.46 }, 1.),
        None => t.primary,
    }
}

/// The tile a project is shown with: its icon on a wash of its colour.
pub(super) fn tile(icon: Option<&str>, color: Option<&str>, size: f32, cx: &App) -> gpui::Div {
    let tone = hue(color, cx);
    let icon = icon.and_then(|i| ICONS.iter().find(|k| **k == i)).copied().unwrap_or("folder");
    div().flex().flex_none().size(px(size)).items_center().justify_center().rounded(px(size * 0.3)).bg(alpha(tone, 0.16)).text_color(tone).child(Icon::new(icon).size(px(size * 0.66)).color(tone))
}

/// What a new project starts with.
#[derive(Clone, Default)]
pub(super) struct Start {
    pub name: String,
    pub icon: Option<String>,
    pub color: Option<String>,
    pub files: Vec<PathBuf>,
    /// Sent as the first message, when there is one.
    pub brief: String,
}

pub(super) struct ProjectForm {
    pub open: bool,
    /// The project being changed; none while one is being started.
    pub editing: Option<String>,
    pub name: Entity<TextInput>,
    pub brief: Entity<Textarea>,
    pub icon: Option<&'static str>,
    pub color: Option<&'static str>,
    pub files: Vec<PathBuf>,
}

impl ProjectForm {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> ProjectForm {
        let name = cx.new(|cx| TextInput::new("Untitled", window, cx));
        let brief = cx.new(|cx| {
            let mut input = Textarea::new("A handheld that plays Pong on a small screen, with two buttons and a USB-C charged battery", window, cx);
            input.min_height = px(72.);
            input.max_height = Some(px(160.));
            input
        });
        ProjectForm { open: false, editing: None, name, brief, icon: None, color: None, files: Vec::new() }
    }

    /// Open it empty, to start a project.
    pub fn open_new(&mut self, window: &mut Window, cx: &mut Context<Workspace>) {
        self.open = true;
        self.editing = None;
        // A new project gets a colour of its own until another is picked.
        let made = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as usize);
        self.icon = Some("cpu");
        self.color = Some(COLORS[1 + made % (COLORS.len() - 1)].0);
        self.files.clear();
        self.name.update(cx, |i, cx| i.clear(cx));
        self.brief.update(cx, |i, cx| i.clear(cx));
        window.focus(&self.name.focus_handle(cx));
    }

    /// Open it on a project, to change its name, icon and colour.
    pub fn open_edit(&mut self, project: &Project, window: &mut Window, cx: &mut Context<Workspace>) {
        self.open = true;
        self.editing = Some(project.id.clone());
        self.icon = project.icon.as_deref().and_then(|i| ICONS.iter().find(|k| **k == i)).copied();
        self.color = project.color.as_deref().and_then(|c| COLORS.iter().find(|(k, ..)| *k == c)).map(|(k, ..)| *k);
        self.files.clear();
        self.name.update(cx, |i, cx| i.set_text(&project.name, cx));
        window.focus(&self.name.focus_handle(cx));
    }
}

impl Workspace {
    /// Change the open project's name, icon and colour.
    pub(super) fn edit_project(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(project) = self.projects.iter().find(|p| p.id == id).cloned() else {
            return;
        };
        self.form.open_edit(&project, window, cx);
        cx.notify();
    }

    fn close_form(&mut self, cx: &mut Context<Self>) {
        self.form.open = false;
        cx.notify();
    }

    /// Start the project the dialog describes, or keep what was changed about one.
    pub(super) fn submit_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.form.open {
            return;
        }
        let typed = self.form.name.read(cx).text().trim().to_string();
        let (icon, color) = (self.form.icon.map(String::from), self.form.color.map(String::from));
        self.form.open = false;
        match self.form.editing.clone() {
            Some(id) => {
                if !typed.is_empty() && typed != self.project_name(&id) {
                    self.rename_project(&id, &typed, cx);
                }
                self.mark_project(&id, icon, color, cx);
            }
            None => {
                let brief = self.form.brief.read(cx).text().trim().to_string();
                // Without a name, one is taken from what it should be.
                let name = Some(typed).filter(|n| !n.is_empty()).or_else(|| Some(projects::safe_title(&brief)).filter(|n| !n.is_empty())).unwrap_or_else(|| "Untitled".into());
                let start = Start { name, icon, color, files: std::mem::take(&mut self.form.files), brief };
                self.start_project(start, window, cx);
            }
        }
        cx.notify();
    }

    /// Ask this Mac for files, or for folders, to start the project from.
    fn pick_files(&mut self, folders: bool, cx: &mut Context<Self>) {
        let asked = cx.prompt_for_paths(PathPromptOptions { files: !folders, directories: folders, multiple: true, prompt: Some("Add".into()) });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = asked.await else {
                return;
            };
            let _ = this.update(cx, |this, cx| {
                for path in paths {
                    if !this.form.files.contains(&path) {
                        this.form.files.push(path);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn project_dialog(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = Theme::of(cx);
        let ink = Ink::of(cx);
        let editing = self.form.editing.is_some();
        let picked = self.form.color;
        let tone = hue(picked, cx);

        let mut icons = div().flex().flex_wrap().gap(px(4.));
        for (i, icon) in ICONS.iter().enumerate() {
            let on = self.form.icon == Some(*icon);
            icons = icons.child(Toggle::icon_only(("form-icon", i), icon, on).size(ToggleSize::Sm).on_change(on_toggle(cx, move |this| this.form.icon = Some(ICONS[i]))));
        }

        let mut swatches = div().flex().flex_wrap().items_center().gap(px(8.));
        for (i, (name, ..)) in COLORS.iter().enumerate() {
            let on = picked == Some(*name);
            let fill = hue(Some(name), cx);
            swatches = swatches.child(
                div()
                    .id(("form-color", i))
                    .flex()
                    .flex_none()
                    .size(px(24.))
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .cursor_pointer()
                    .border_2()
                    .border_color(if on { fill } else { gpui::transparent_black() })
                    .tooltip(mantis_ui::tooltip(SharedString::from(name.to_string())))
                    .on_click(click(cx, move |this, _, _| this.form.color = Some(COLORS[i].0)))
                    .child(div().size(px(16.)).rounded_full().bg(fill)),
            );
        }

        // The name, beside the tile it will be shown with in the sidebar.
        let name = div().flex().items_center().gap(px(10.)).child(tile(self.form.icon, picked, 36., cx)).child(div().flex().flex_col().flex_1().min_w_0().child(self.form.name.clone()));
        let mut fields = FieldGroup::new()
            .gap(20.)
            .child(Field::new().label("Name").control(name))
            .child(Field::new().label("Icon and colour").control(div().flex().flex_col().gap(px(12.)).child(icons).child(swatches)));

        if !editing {
            let mut list = div().flex().flex_col().gap(px(2.));
            for (i, path) in self.form.files.iter().enumerate() {
                let folder = path.is_dir();
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let place = path.parent().map(|p| p.display().to_string().replace(&std::env::var("HOME").unwrap_or_default(), "~")).unwrap_or_default();
                list = list.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .h(px(32.))
                        .pl(px(8.))
                        .pr(px(2.))
                        .rounded(px(8.))
                        .bg(ink.field)
                        .child(Icon::new(if folder { "folder" } else { "file" }).size(px(15.)).color(if folder { tone } else { ink.ink3 }))
                        .child(div().flex().flex_col().flex_none().max_w(px(180.)).text_size(px(13.)).child(ChatText::new(format!("{name}{}", if folder { "/" } else { "" })).truncate()))
                        .child(div().flex().flex_col().flex_1().min_w_0().text_size(px(12.)).text_color(t.muted_foreground).child(ChatText::new(place).truncate()))
                        .child(Button::icon(("form-file-remove", i), "x").variant(ButtonVariant::Ghost).size(ButtonSize::IconXs).tooltip("Leave out").on_click(click(cx, move |this, _, _| {
                            if i < this.form.files.len() {
                                this.form.files.remove(i);
                            }
                        }))),
                );
            }
            let buttons = div()
                .flex()
                .gap(px(8.))
                .child(
                    Button::new("form-add-files", "Add files")
                        .icon_start("file-plus")
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .on_click(click(cx, |this, _, cx| this.pick_files(false, cx))),
                )
                .child(
                    Button::new("form-add-folder", "Add folder")
                        .icon_start("folder-plus")
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .on_click(click(cx, |this, _, cx| this.pick_files(true, cx))),
                );
            fields = fields.child(Field::new().label("What are you making?").description("Optional. Sent as the first message.").control(self.form.brief.clone())).child(
                Field::new()
                    .label("Start from")
                    .description("Datasheets, a firmware folder, notes. They are copied into the project's files, folders as they are.")
                    .control(div().flex().flex_col().gap(px(8.)).child(list).child(buttons)),
            );
        }

        // A short window scrolls the fields rather than pushing the buttons off it.
        let room = (f32::from(window.viewport_size().height) - 200.).clamp(240., 600.);
        let body =
            if editing { div().child(fields).into_any_element() } else { ScrollArea::new("project-form-scroll").h(px(room)).child(div().pr(px(8.)).pb(px(4.)).child(fields)).into_any_element() };
        Dialog::new("project-form", self.form.open)
            .title(if editing { "Edit project" } else { "New project" })
            .width(px(480.))
            .on_close(chosen(cx, |this, _, cx| this.close_form(cx)))
            .child(body)
            .footer(Button::new("form-cancel", "Cancel").variant(ButtonVariant::Outline).on_click(click(cx, |this, _, cx| this.close_form(cx))))
            .footer(Button::new("form-go", if editing { "Save" } else { "Create project" }).on_click(click(cx, |this, window, cx| this.submit_form(window, cx))))
    }
}

/// A toggle's report, which only matters when it is pressed on.
fn on_toggle(cx: &Context<Workspace>, f: impl Fn(&mut Workspace) + 'static) -> impl Fn(bool, &mut Window, &mut App) + 'static {
    on(cx, move |this, _: bool, _, _| f(this))
}
