//! The model picker in the composer, after T3 Code's: the providers down the left (with
//! favourites at the top), their models in the middle under a search field, and the
//! chosen model's reasoning efforts on the right. Each conversation keeps its own choice,
//! and the last one chosen is what a new conversation starts with.

use super::ui::Ink;
use super::*;
use gpui::{AnyElement, Hsla, SharedString, div, px, rgb, svg};
use mantis_agent::ModelChoice;
use mantis_agent::models::{ModelInfo, Provider, ProviderStatus, effort_label};
use mantis_ui::{Icon, OverlayAlign, OverlaySide, Popover};

/// A provider, one of its models, and how hard it works.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Choice {
    pub provider: Provider,
    pub model: String,
    pub effort: String,
}

impl Choice {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({"provider": self.provider.id(), "model": self.model, "effort": self.effort})
    }

    pub fn from_json(v: &serde_json::Value) -> Option<Choice> {
        Some(Choice { provider: Provider::from_id(v["provider"].as_str()?)?, model: v["model"].as_str()?.to_string(), effort: v["effort"].as_str().unwrap_or("high").to_string() })
    }

    pub fn model_choice(&self) -> ModelChoice {
        ModelChoice::new(self.provider, self.model.clone())
    }

    /// How a favourite is kept.
    pub fn key(provider: Provider, model: &str) -> String {
        format!("{}/{model}", provider.id())
    }

    /// What to start with when nothing was chosen: the first provider that is set up here,
    /// in the order of [`Provider::ALL`], on its default model.
    pub fn first_available() -> Choice {
        let setting = mantis_agent::harness::engine_setting();
        let usable = |p: Provider| if p == Provider::AnthropicApi { mantis_agent::anthropic_key().is_some() } else { p.program().is_some() };
        let provider = if setting == "api" && usable(Provider::AnthropicApi) { Provider::AnthropicApi } else { Provider::ALL.into_iter().find(|p| usable(*p)).unwrap_or(Provider::ClaudeCode) };
        // Codex and Muse say what they offer once asked; until then their default stands in.
        let model = match provider {
            Provider::ClaudeCode | Provider::AnthropicApi => "claude-opus-5-5",
            Provider::Codex | Provider::Muse => "",
        };
        Choice { provider, model: model.into(), effort: "high".into() }
    }
}

/// What a conversation runs on, and the provider's own id for its conversation there.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ChatAgent {
    pub choice: Choice,
    pub session: Option<(Provider, String)>,
}

impl ChatAgent {
    pub fn to_json(&self) -> serde_json::Value {
        let mut v = self.choice.to_json();
        if let Some((provider, id)) = &self.session {
            v["session"] = serde_json::json!({"provider": provider.id(), "id": id});
        }
        v
    }

    pub fn from_json(v: &serde_json::Value) -> Option<ChatAgent> {
        let session = Provider::from_id(v["session"]["provider"].as_str().unwrap_or_default()).zip(v["session"]["id"].as_str().map(String::from));
        Some(ChatAgent { choice: Choice::from_json(v)?, session })
    }
}

/// The picker's own state.
pub(super) struct Picker {
    pub open: bool,
    /// The provider whose models are listed; none for the favourites.
    pub tab: Option<Provider>,
    pub query: Entity<TextInput>,
    pub favorites: Vec<String>,
}

/// A provider's mark at a size, in its own colour or the text's.
pub(super) fn logo(provider: Provider, size: f32, ink: &Ink) -> impl IntoElement {
    let color: Hsla = provider.color().map_or(ink.ink, |c| rgb(c).into());
    svg().path(SharedString::from(format!("icons/{}.svg", provider.icon()))).size(px(size)).flex_none().text_color(color)
}

impl Workspace {
    /// What a conversation runs on: its own choice, else the last one made. A model its
    /// provider no longer offers (or one not yet known) gives way to the provider's default.
    pub(super) fn chat_choice(&self, chat: &str) -> Choice {
        let mut choice = self.chat_agents.get(chat).map_or_else(|| self.choice.clone(), |a| a.choice.clone());
        if let Some(status) = self.status(choice.provider).filter(|s| !s.models.is_empty() && s.model(&choice.model).is_none()) {
            let fallback = status.models.iter().find(|m| m.default).unwrap_or(&status.models[0]);
            choice.model = fallback.id.clone();
            if let Some(effort) = fallback.effort_for(&choice.effort) {
                choice.effort = effort;
            }
        }
        choice
    }

    fn status(&self, provider: Provider) -> Option<&ProviderStatus> {
        self.catalog.iter().find(|s| s.provider == provider)
    }

    /// The model's details, when its provider has said what it offers.
    pub(super) fn model_info(&self, choice: &Choice) -> Option<&ModelInfo> {
        self.status(choice.provider).and_then(|s| s.model(&choice.model))
    }

    /// Ask every provider what it offers, off the interface thread, and show it when known.
    pub(super) fn refresh_catalog(&mut self, cx: &mut Context<Self>) {
        let task = cx.background_executor().spawn(async move { mantis_agent::models::catalog() });
        cx.spawn(async move |this, cx| {
            let catalog = task.await;
            let _ = this.update(cx, |this, cx| {
                this.catalog = catalog;
                this.touch(Column::Conversation, cx);
            });
        })
        .detach();
    }

    fn toggle_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.picker.open = !self.picker.open;
        if self.picker.open {
            self.picker.tab = Some(self.chat_choice(&self.chat_id).provider);
            self.picker.query.update(cx, |q, cx| q.clear(cx));
            window.focus(&self.picker.query.focus_handle(cx));
            // A provider signed in to since the last look shows up without a restart.
            self.refresh_catalog(cx);
        }
        self.touch(Column::Conversation, cx);
    }

    fn close_picker(&mut self, cx: &mut Context<Self>) {
        self.picker.open = false;
        self.touch(Column::Conversation, cx);
    }

    /// Run the open conversation on this model from its next turn, and start new ones on it.
    pub(super) fn pick_model(&mut self, provider: Provider, model: String, cx: &mut Context<Self>) {
        let mut choice = self.chat_choice(&self.chat_id);
        let wanted = choice.effort.clone();
        choice.provider = provider;
        choice.model = model;
        if let Some(effort) = self.model_info(&choice).map(|m| m.effort_for(&wanted)) {
            choice.effort = effort.unwrap_or(wanted);
        }
        self.set_choice(choice, cx);
    }

    pub(super) fn pick_effort(&mut self, effort: String, cx: &mut Context<Self>) {
        let mut choice = self.chat_choice(&self.chat_id);
        choice.effort = effort;
        self.set_choice(choice, cx);
        self.close_picker(cx);
    }

    fn set_choice(&mut self, choice: Choice, cx: &mut Context<Self>) {
        let chat = self.chat_id.clone();
        let session = self.chat_agents.get(&chat).and_then(|a| a.session.clone());
        self.chat_agents.insert(chat, ChatAgent { choice: choice.clone(), session });
        self.choice = choice;
        self.save_layout();
        self.touch(Column::Conversation, cx);
    }

    fn toggle_favorite(&mut self, provider: Provider, model: &str, cx: &mut Context<Self>) {
        let key = Choice::key(provider, model);
        match self.picker.favorites.iter().position(|f| *f == key) {
            Some(i) => {
                self.picker.favorites.remove(i);
            }
            None => self.picker.favorites.push(key),
        }
        self.save_layout();
        self.touch(Column::Conversation, cx);
    }

    /// The button in the composer that names the model, and the picker it opens.
    pub(super) fn model_picker(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        let roomy = self.column_width(window) >= 420.;
        let choice = self.chat_choice(&self.chat_id);
        let info = self.model_info(&choice);
        let name = info.map_or_else(|| if choice.model.is_empty() { choice.provider.label().to_string() } else { choice.model.clone() }, |m| m.name.clone());
        let effort = info.is_none_or(|m| !m.efforts.is_empty()).then(|| effort_label(&choice.effort));
        let trigger = div()
            .id("model-picker")
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .h(px(40.))
            .max_w(px(260.))
            .rounded_full()
            .pl(px(10.))
            .pr(px(8.))
            .text_size(px(12.))
            .line_height(px(18.))
            .text_color(ink.ink2)
            .cursor_pointer()
            .hover(|s| s.bg(ink.hover))
            .when(self.picker.open, |d| d.bg(ink.hover))
            .tooltip(mantis_ui::tooltip(format!("{} · {name}", choice.provider.label())))
            .on_click(cx.listener(|this, _, window, cx| this.toggle_picker(window, cx)))
            .child(logo(choice.provider, 15., &ink))
            .when(roomy, |d| d.child(div().min_w_0().truncate().child(name)))
            .when_some(effort.filter(|_| roomy), |d, e| d.child(div().flex_none().text_color(ink.ink3).child(e)))
            .child(div().flex().opacity(0.6).child(Icon::new("chevron-down").size(px(13.))));
        Popover::new("model-picker-popover", self.picker.open)
            .side(OverlaySide::Top)
            .align(OverlayAlign::End)
            .width(px(560.))
            .on_close({
                let view = cx.entity().downgrade();
                move |_, cx| {
                    let _ = view.update(cx, |this, cx| this.close_picker(cx));
                }
            })
            .trigger(trigger)
            .child(self.picker_panel(&choice, cx))
            .into_any_element()
    }

    fn picker_panel(&self, choice: &Choice, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        div()
            // The popover's own padding is for text; this panel runs to its edges.
            .m(px(-16.))
            .flex()
            .h(px(352.))
            .rounded(mantis_ui::Theme::of(cx).radius_3xl())
            .overflow_hidden()
            .child(self.picker_rail(&ink, cx))
            .child(self.picker_models(choice, &ink, cx))
            .child(self.picker_efforts(choice, &ink, cx))
            .into_any_element()
    }

    /// The providers, one mark each, with favourites first.
    fn picker_rail(&self, ink: &Ink, cx: &mut Context<Self>) -> AnyElement {
        let tab = if self.picker.query.read(cx).text().trim().is_empty() { self.picker.tab } else { None };
        let button = |id: SharedString, selected: bool, tip: String, body: AnyElement| {
            div()
                .id(id)
                .relative()
                .flex()
                .items_center()
                .justify_center()
                .size(px(36.))
                .rounded(px(8.))
                .cursor_pointer()
                .hover(|s| s.bg(ink.hover))
                .when(selected, |d| d.bg(ink.hover))
                .tooltip(mantis_ui::tooltip(tip))
                .child(body)
                .when(selected, |d| d.child(div().absolute().right(px(-4.)).top(px(8.)).w(px(3.)).h(px(20.)).rounded_full().bg(ink.primary)))
        };
        // GPUI clips to rectangles, not to the popover's rounded corners, so each side column
        // rounds its own outer corners.
        let r = mantis_ui::Theme::of(cx).radius_3xl();
        let mut rail = div().flex().flex_col().flex_none().gap(px(4.)).w(px(44.)).p(px(4.)).bg(ink.hover2).rounded_tl(r).rounded_bl(r).border_r_1().border_color(ink.line);
        rail = rail.child(
            button("picker-favorites".into(), tab.is_none() && self.picker.query.read(cx).text().trim().is_empty(), "Favourites".into(), div().flex().text_color(ink.ink2).child(Icon::new("star-filled").size(px(18.))).into_any_element())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.picker.tab = None;
                    this.picker.query.update(cx, |q, cx| q.clear(cx));
                    this.touch(Column::Conversation, cx);
                })),
        );
        rail = rail.child(div().h(px(1.)).mx(px(4.)).bg(ink.line));
        for provider in Provider::ALL {
            let status = self.status(provider);
            let ready = status.is_some_and(|s| s.ready);
            let tip = match status.and_then(|s| s.note.clone()) {
                Some(note) => format!("{} · {note}", provider.label()),
                None => provider.label().to_string(),
            };
            let mark = div().flex().when(!ready, |d| d.opacity(0.4)).child(logo(provider, 20., ink)).into_any_element();
            rail = rail.child(button(SharedString::from(format!("picker-{}", provider.id())), tab == Some(provider), tip, mark).on_click(cx.listener(move |this, _, _, cx| {
                this.picker.tab = Some(provider);
                this.picker.query.update(cx, |q, cx| q.clear(cx));
                this.touch(Column::Conversation, cx);
            })));
        }
        rail.into_any_element()
    }

    /// The search field and the models it leaves.
    fn picker_models(&self, choice: &Choice, ink: &Ink, cx: &mut Context<Self>) -> AnyElement {
        let query = self.picker.query.read(cx).text().trim().to_lowercase();
        let search = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .h(px(44.))
            .px(px(14.))
            .border_b_1()
            .border_color(ink.line)
            .text_size(px(13.))
            .child(div().flex().text_color(ink.ink3).child(Icon::new("search").size(px(15.))))
            .child(div().flex_1().min_w_0().child(self.picker.query.clone()));
        // Searching looks through every provider; otherwise the tab says which.
        let rows: Vec<(Provider, &ModelInfo)> = self
            .catalog
            .iter()
            .filter(|s| s.ready || !query.is_empty())
            .flat_map(|s| s.models.iter().map(move |m| (s.provider, m)))
            .filter(|(p, m)| {
                if !query.is_empty() {
                    return m.name.to_lowercase().contains(&query) || m.id.to_lowercase().contains(&query) || p.label().to_lowercase().contains(&query);
                }
                match self.picker.tab {
                    Some(tab) => *p == tab,
                    None => self.picker.favorites.contains(&Choice::key(*p, &m.id)),
                }
            })
            .collect();
        let mut list = div().id("picker-models").flex().flex_col().flex_1().min_h_0().overflow_y_scroll().p(px(4.)).gap(px(1.));
        if rows.is_empty() {
            list = list.child(self.picker_empty(&query, ink));
        }
        for (i, (provider, model)) in rows.into_iter().enumerate() {
            let selected = choice.provider == provider && choice.model == model.id;
            let favorite = self.picker.favorites.contains(&Choice::key(provider, &model.id));
            let (id, star_id) = (model.id.clone(), model.id.clone());
            let group: SharedString = format!("picker-row-{i}").into();
            let star = div()
                .id(("picker-star", i))
                .flex()
                .items_center()
                .justify_center()
                .size(px(24.))
                .rounded(px(6.))
                .text_color(if favorite { rgb(0xe8a33d).into() } else { ink.ink3 })
                .when(!favorite, |d| d.opacity(0.).group_hover(group.clone(), |s| s.opacity(1.)))
                .hover(|s| s.bg(ink.hover))
                .tooltip(mantis_ui::tooltip(if favorite { "Remove from favourites" } else { "Add to favourites" }))
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.toggle_favorite(provider, &star_id, cx);
                }))
                .child(Icon::new(if favorite { "star-filled" } else { "star" }).size(px(14.)));
            list = list.child(
                div()
                    .id(("picker-model", i))
                    .group(group)
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .h(px(34.))
                    .pl(px(10.))
                    .pr(px(4.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .hover(|s| s.bg(ink.hover))
                    .when(selected, |d| d.bg(ink.hover2))
                    .on_click(cx.listener(move |this, _, _, cx| this.pick_model(provider, id.clone(), cx)))
                    .child(logo(provider, 16., ink))
                    .child(div().min_w_0().truncate().text_size(px(13.)).text_color(ink.ink).child(model.name.clone()))
                    .when(model.default, |d| d.child(div().flex_none().text_size(px(11.)).text_color(ink.ink3).child("default")))
                    .when(selected, |d| d.child(div().flex().flex_none().text_color(ink.ink2).child(Icon::new("check").size(px(14.)))))
                    .child(div().flex_1())
                    .child(star),
            );
        }
        div().flex().flex_col().flex_1().min_w_0().child(search).child(list).into_any_element()
    }

    /// What the list says when it has nothing: why a provider cannot be used, or that
    /// nothing matched.
    fn picker_empty(&self, query: &str, ink: &Ink) -> AnyElement {
        let (title, hint): (String, String) = if !query.is_empty() {
            ("No models match".into(), "Try another name, or a provider's.".into())
        } else {
            match self.picker.tab {
                None => ("No favourites yet".into(), "Star a model to keep it here.".into()),
                Some(provider) => {
                    let status = self.status(provider);
                    let note = status.and_then(|s| s.note.clone()).unwrap_or_default();
                    let how = match provider {
                        Provider::ClaudeCode => "Install Claude Code from claude.com/code, then run claude in Terminal and sign in.",
                        Provider::Codex => "Install Codex (npm i -g @openai/codex), then run codex login in Terminal.",
                        Provider::Muse => "Install Muse Code, then run muse login in Terminal.",
                        Provider::AnthropicApi => "Paste an Anthropic API key into the composer, or set ANTHROPIC_API_KEY.",
                    };
                    match note.as_str() {
                        "Checking…" => (format!("Asking {} what it offers…", provider.label()), String::new()),
                        "" => (format!("{} offers no models", provider.label()), how.into()),
                        _ => (format!("{} · {note}", provider.label()), how.into()),
                    }
                }
            }
        };
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .p(px(16.))
            .text_size(px(12.5))
            .line_height(px(18.))
            .child(div().text_color(ink.ink).child(title))
            .when(!hint.is_empty(), |d| d.child(div().text_color(ink.ink3).child(hint)))
            .into_any_element()
    }

    /// The chosen model's reasoning efforts.
    fn picker_efforts(&self, choice: &Choice, ink: &Ink, cx: &mut Context<Self>) -> AnyElement {
        let info = self.model_info(choice);
        let r = mantis_ui::Theme::of(cx).radius_3xl();
        let mut column = div().flex().flex_col().flex_none().w(px(168.)).p(px(4.)).gap(px(1.)).bg(ink.hover2).rounded_tr(r).rounded_br(r).border_l_1().border_color(ink.line);
        column = column.child(div().px(px(10.)).pt(px(10.)).pb(px(6.)).text_size(px(11.5)).text_color(ink.ink3).child("Effort"));
        let efforts = info.map(|m| m.efforts.clone()).unwrap_or_default();
        if efforts.is_empty() {
            let said = if info.is_some() { "This model has no effort setting." } else { "Choose a model to see its efforts." };
            return column.child(div().px(px(10.)).text_size(px(12.)).line_height(px(18.)).text_color(ink.ink3).child(said)).into_any_element();
        }
        for (i, effort) in efforts.into_iter().rev().enumerate() {
            let selected = choice.effort == effort;
            let label = effort_label(&effort);
            column = column.child(
                div()
                    .id(("picker-effort", i))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .h(px(32.))
                    .px(px(10.))
                    .rounded(px(8.))
                    .cursor_pointer()
                    .text_size(px(13.))
                    .text_color(ink.ink)
                    .hover(|s| s.bg(ink.hover))
                    .when(selected, |d| d.bg(ink.hover))
                    .on_click(cx.listener(move |this, _, _, cx| this.pick_effort(effort.clone(), cx)))
                    .child(div().flex_1().child(label))
                    .when(selected, |d| d.child(div().flex().text_color(ink.ink2).child(Icon::new("check").size(px(14.))))),
            );
        }
        column.into_any_element()
    }
}
