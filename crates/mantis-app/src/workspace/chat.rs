//! The conversation: its transcript, the composer, and the form that takes
//! the API key before there is one.

use super::*;
use gpui::{FontWeight, SharedString, div, px};
use mantis_ui::{
    Alert, AlertDialog, Badge, BadgeVariant, Bubble, BubbleGroup, BubbleVariant, Button, ButtonSize, ButtonVariant, ChatAlign, Empty, Field, FieldError, FieldLabel, InputGroup,
    InputGroupAddon, InputGroupButton, Item as Row, ItemSize, ItemVariant, Mark, Marker, Message, MessageScroller, MessageScrollerButton, MessageScrollerItem, Separator,
    alert_dialog_action, alert_dialog_cancel,
};

/// The icon that stands for a tool in the transcript.
fn tool_icon(name: &str) -> &'static str {
    match name {
        "cad" => "cube",
        "autoroute" | "connect" | "connect_pin" => "route",
        "run_checks" | "waive_check" => "list-check",
        "search_parts" => "search",
        "get_part" | "inspect" | "get_board" | "list_blocks" => "file-search",
        "read_datasheet" => "file-text",
        "add_part" | "add_block" | "add_mechanical" | "add_mount_hole" | "add_wire" => "plus",
        "remove_component" | "remove_block" | "remove_mechanical" | "remove_mount_hole" | "remove_wire" => "trash",
        "move_component" | "auto_place" => "hand-move",
        "export_pcbway" => "file-export",
        "undo" => "arrow-back-up",
        _ => "cpu",
    }
}

impl Workspace {
    fn transcript(&self, cx: &mut Context<Self>) -> impl IntoElement {
        if self.items.is_empty() && !self.busy {
            let empty = if self.has_key { Empty::new("New conversation").icon("schema").description("Describe a board, or select a part and ask about it.") } else { Empty::new("No key yet").icon("lock").description("Mantis designs with Claude. Paste an Anthropic API key below.") };
            return div().flex().flex_col().size_full().items_center().justify_center().child(empty).into_any_element();
        }
        let mut list = MessageScroller::new("transcript", &self.scroller).gap(px(12.)).p(px(16.)).button(MessageScrollerButton::end());
        for (i, item) in self.items.iter().enumerate() {
            let entry = match item {
                Item::User(text) => MessageScrollerItem::new(Message::new().align(ChatAlign::End).bubble(Bubble::new(text.clone()))).scroll_anchor(true),
                Item::Assistant(text) => {
                    // One bubble to a paragraph, so each wraps on its own.
                    let paragraphs = text.split("\n\n").map(str::trim).filter(|p| !p.is_empty()).map(|p| Bubble::new(p.to_string()).variant(BubbleVariant::Ghost));
                    MessageScrollerItem::new(Message::new().ghost().bubbles(BubbleGroup::new().bubbles(paragraphs)))
                }
                Item::Tool { name, state, summary } => {
                    let label = tool_label(name);
                    let text = if summary.is_empty() { label.to_string() } else { format!("{label} · {summary}") };
                    let marker = Marker::new(text).id(("tool", i));
                    MessageScrollerItem::new(match state {
                        ToolState::Running => marker.spinner().shimmer(),
                        ToolState::Ok => marker.icon(tool_icon(name)),
                        ToolState::Failed => marker.icon("alert-triangle"),
                    })
                }
                Item::Error(text) => MessageScrollerItem::new(Alert::new("Stopped").description(text.clone()).icon("alert-octagon").destructive()),
                Item::Link(url) => {
                    let open = url.clone();
                    MessageScrollerItem::new(Marker::new(url.clone()).id(("link", i)).icon("arrow-up-right").link().on_click(click(cx, move |_, _, cx| cx.open_url(&open))))
                }
                Item::Exported { dir, zip, files } => {
                    let (dir, zip) = (dir.clone(), zip.clone());
                    MessageScrollerItem::new(
                        Row::new("PCBWay package")
                            .description(format!("{files} files"))
                            .icon("package")
                            .variant(ItemVariant::Outline)
                            .size(ItemSize::Sm)
                            // Under the name, not beside it: the pane can be too narrow for both.
                            .footer(
                                div()
                                    .flex()
                                    .gap(px(8.))
                                    .child(Button::new(("reveal", i), "Reveal").variant(ButtonVariant::Outline).size(ButtonSize::Sm).on_click(click(cx, move |_, _, cx| cx.reveal_path(&dir))))
                                    .child(Button::new(("upload", i), "Upload").size(ButtonSize::Sm).on_click(click(cx, move |this, _, _| {
                                        this.upload_zip = Some(zip.clone());
                                        this.confirm_upload = true;
                                    }))),
                            ),
                    )
                }
            };
            list = list.item(entry.message_id(format!("item-{i}")));
        }
        if self.busy {
            let stopping = self.stop.load(std::sync::atomic::Ordering::SeqCst);
            list = list.item(MessageScrollerItem::new(Marker::new(if stopping { "Stopping" } else { "Working" }).id("working").spinner().shimmer()).message_id("working"));
        }
        list.into_any_element()
    }

    /// The field a message is typed into, with whatever is selected on the board above it.
    fn composer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let selection = self.describe(self.view.borrow().selected);
        let action = if self.busy {
            let stopping = self.stop.load(std::sync::atomic::Ordering::SeqCst);
            InputGroupButton::new("stop", "Stop").variant(ButtonVariant::Destructive).disabled(stopping).on_click(click(cx, |this, _, _| this.stop.store(true, std::sync::atomic::Ordering::SeqCst)))
        } else {
            InputGroupButton::icon("send", "arrow-up").variant(ButtonVariant::Default).tooltip("Send").on_click(click(cx, |this, _, cx| {
                let text = this.input.read(cx).text().to_string();
                this.submit(text, cx);
            }))
        };
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .when_some(selection, |d, (label, _, _)| {
                // The selection travels with the next message; pressing it lets go of it.
                d.child(div().flex().child(Badge::new(label).variant(BadgeVariant::Secondary).icon_end("x").on_click("selection", click(cx, |this, _, cx| this.select(Pick::None, cx)))))
            })
            .child(InputGroup::new("composer").input(&self.input).addon(InputGroupAddon::inline_end().button(action)))
    }

    /// Shown in place of the composer until an Anthropic key has been saved.
    fn key_form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let save = InputGroupButton::new("save-key", "Save").variant(ButtonVariant::Default).on_click(click(cx, |this, _, cx| {
            let text = this.key_input.read(cx).text().to_string();
            this.save_key(text, cx);
        }));
        let field = Field::new()
            .label(FieldLabel::new("Anthropic API key"))
            .invalid(self.key_error.is_some())
            .control(InputGroup::new("key").input(&self.key_input).invalid(self.key_error.is_some()).addon(InputGroupAddon::inline_end().button(save)));
        match &self.key_error {
            Some(e) => field.error(FieldError::new(e.clone())),
            None => field,
        }
    }

    pub(super) fn chat(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let name: SharedString = self.session.lock().map(|s| s.board.name.clone()).unwrap_or_default().into();
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(div().flex().flex_none().items_center().gap(px(10.)).h(px(48.)).px(px(16.)).child(Mark::new(px(18.))).child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::SEMIBOLD).child(name)))
            .child(Separator::horizontal())
            .child(div().flex().flex_col().flex_1().min_h_0().child(self.transcript(cx)))
            .child(div().flex().flex_col().flex_none().p(px(12.)).child(if self.has_key { self.composer(cx).into_any_element() } else { self.key_form(cx).into_any_element() }))
    }

    /// Sending a design to PCBWay leaves this machine, so it is asked first.
    pub(super) fn upload_dialog(&self, cx: &mut Context<Self>) -> impl IntoElement {
        AlertDialog::new("upload", self.confirm_upload)
            .title("Upload to PCBWay?")
            .description("The Gerber zip is sent to pcbway.com and its order page opens in your browser.")
            .footer(alert_dialog_cancel("upload-cancel", "Cancel").on_click(click(cx, |this, _, _| this.confirm_upload = false)))
            .footer(alert_dialog_action("upload-go", "Upload").on_click(click(cx, |this, _, cx| {
                this.confirm_upload = false;
                if let Some(zip) = this.upload_zip.take() {
                    this.upload(zip, cx);
                }
            })))
    }
}
