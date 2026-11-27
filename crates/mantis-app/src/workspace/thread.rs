//! The conversation: the transcript in a column down the middle, and the
//! composer docked under it.

use super::markdown::{markdown, plain};
use super::ui::{Ink, Shimmer, arrival, loading, reveal, spinner, turned};
use super::*;
use crate::transcript::{Call, CallState, Part, Step, Turn, Working, label_of_thought, thinking_time, tool_icon};
use gpui::{AnyElement, ClipboardItem, Edges, FontWeight, SharedString, canvas, div, linear_color_stop, linear_gradient, px, relative};
use mantis_ui::{AlertDialog, ChatText, DropdownMenu, FONT_MONO, Icon, MenuAlign, MenuContent, MenuItem, MenuSide, MessageScroller, MessageScrollerItem, Transition, alert_dialog_action, alert_dialog_cancel, mix};

/// The width of the conversation's column, and the space either side of it.
const COLUMN: f32 = 768.;
const GUTTER: f32 = 16.;

/// How hard the model works on a turn.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Effort {
    Fast,
    Standard,
    Max,
}

impl Effort {
    const ALL: [Effort; 3] = [Effort::Fast, Effort::Standard, Effort::Max];

    pub(super) fn label(self) -> &'static str {
        match self {
            Effort::Fast => "Fast",
            Effort::Standard => "Standard",
            Effort::Max => "Max",
        }
    }

    /// The effort level the model is asked for.
    pub(super) fn level(self) -> &'static str {
        match self {
            Effort::Fast => "low",
            Effort::Standard => "high",
            Effort::Max => "xhigh",
        }
    }
}

/// Ways to start a design, offered while the conversation is empty.
const SUGGESTIONS: [&str; 3] = ["A USB-C LiPo charger with a 3.3 V rail", "An ESP32-C3 sensor node with a BME280", "A four-key macro pad with a case"];

/// The conversation's column: full width up to its limit, centred, with its gutters.
fn column() -> gpui::Div {
    div().flex().flex_col().w_full().max_w(px(COLUMN)).px(px(GUTTER))
}

/// A row that centres the column in whatever width the pane has.
fn centred(content: impl IntoElement) -> gpui::Div {
    div().flex().w_full().justify_center().child(column().child(content))
}

impl Workspace {
    /// How wide the conversation's column is, inside its gutters.
    fn column_width(&self, window: &Window) -> f32 {
        let beside = if self.board_open && !self.board_wide { self.panel_width_now.get() } else { 0. };
        (f32::from(window.viewport_size().width) - self.sidebar_width.get() - beside).min(COLUMN) - 2. * GUTTER
    }

    // The transcript -----------------------------------------------------------------

    fn user_turn(&self, text: &str, cx: &App) -> AnyElement {
        let ink = Ink::of(cx);
        let bubble = div()
            .flex()
            .flex_col()
            .bg(ink.primary)
            .text_color(ink.primary_foreground)
            .rounded_tl(px(16.))
            .rounded_tr(px(16.))
            .rounded_bl(px(16.))
            .rounded_br(px(6.))
            .px(px(14.))
            .py(px(8.))
            .text_size(px(14.))
            .line_height(px(21.))
            .child(ChatText::new(text.trim().to_string()));
        div().flex().w_full().justify_end().child(div().flex().flex_col().items_end().max_w(relative(0.8)).child(bubble)).into_any_element()
    }

    /// One tool call: its mark, what it did, what it was about, and what it returned when opened.
    fn call_row(&self, at: (usize, usize, usize, usize), call: &Call, live: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        let (turn, part, step, index) = at;
        let id = ("call", turn * 1_000_000 + part * 10_000 + step * 100 + index);
        // A call the turn left behind is reported as stopped, not as still running.
        let running = call.state == CallState::Running && live;
        let stopped = call.state == CallState::Stopped || (call.state == CallState::Running && !live);
        let label = if stopped { "Stopped before this finished".to_string() } else { call.label() };
        let chip = if stopped { String::new() } else { call.chip() };
        let lines = call.lines();
        let expandable = !lines.is_empty() && !stopped && !running;
        let open = call.open && expandable;
        let group: SharedString = format!("call-{}-{}-{}-{}", turn, part, step, index).into();

        let mark = if running {
            div().flex().flex_none().size(px(16.)).items_center().justify_center().child(spinner(13., ink.ink3, window, cx))
        } else {
            let chevron = tween(("call-chevron", id.1), if open { 0. } else { -0.25 }, Transition::ms(150, mantis_ui::Ease::STANDARD), window);
            div()
                .relative()
                .flex()
                .flex_none()
                .size(px(16.))
                .items_center()
                .justify_center()
                // The tool's own mark, which gives way to a chevron under the pointer and while open.
                .child(div().flex().when(open, |d| d.opacity(0.)).when(expandable && !open, |d| d.group_hover(group.clone(), |s| s.opacity(0.))).child(Icon::new(tool_icon(&call.name)).size(px(13.)).color(ink.ink3)))
                .when(expandable, |d| {
                    d.child(div().absolute().top(px(2.)).left(px(2.)).when(!open, |d| d.opacity(0.).group_hover(group.clone(), |s| s.opacity(1.))).child(turned("caret", 12., ink.ink3, chevron)))
                })
        };
        let row = div()
            .id(id)
            .group(group.clone())
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .h(px(28.))
            .w_full()
            .min_w_0()
            .rounded(px(7.))
            .px(px(3.))
            .when(expandable, |d| {
                d.cursor_pointer().hover(|s| s.bg(ink.hover2)).on_click(click(cx, move |this, _, _| {
                    if let Some(call) = this.call_mut(turn, part, step, index) {
                        call.open = !call.open;
                    }
                }))
            })
            .child(mark)
            .child(div().flex_none().text_size(px(12.5)).line_height(px(18.75)).text_color(ink.ink).child(SharedString::from(label)))
            .when(!chip.is_empty(), |d| {
                // Part numbers, nets and designators read as code; a sentence does not.
                let technical = !chip.contains(' ') || chip.contains(" · ");
                d.child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .h(px(22.))
                        .rounded(px(7.))
                        .bg(ink.field)
                        .border_1()
                        .border_color(ink.line)
                        .px(px(6.))
                        .text_size(px(11.5))
                        .line_height(px(17.25))
                        .text_color(ink.ink2)
                        .when(technical, |d| d.font_family(FONT_MONO))
                        .child(div().flex().flex_col().flex_1().min_w_0().child(ChatText::new(chip).truncate())),
                )
            });
        let failed = call.state == CallState::Failed;
        let detail = reveal(("call-detail", id.1), open, Transition::ms(300, mantis_ui::Ease::OUT), window, cx, move |_, _| {
            let mut list = div().flex().flex_col().min_w_0().gap(px(2.)).py(px(2.)).pl(px(14.)).ml(px(8.)).mt(px(2.)).mb(px(4.)).border_l_1().border_color(ink.line);
            for line in lines {
                list = list.child(div().flex().flex_col().w_full().text_size(px(11.5)).line_height(px(18.4)).font_weight(FontWeight::NORMAL).text_color(if failed { ink.destructive } else { ink.ink2 }).child(ChatText::new(line).truncate()));
            }
            list.into_any_element()
        });
        // Each row rises into place as it arrives.
        let shown = arrival(("call-in", id.1), 300, window);
        div().flex().flex_col().min_w_0().opacity(shown).pt(px((1. - shown) * 4.)).child(row).child(detail).into_any_element()
    }

    /// A stretch of working: a label that says what is being thought about, and under it, when
    /// opened, every thought and call in order.
    fn working_block(&self, at: (usize, usize), work: &Working, streaming: bool, live: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        let (turn, part) = at;
        let key = turn * 1000 + part;
        let (gist, peek) = match (streaming, work.newest_thought()) {
            (true, Some(thought)) => label_of_thought(thought),
            _ => (None, None),
        };
        let peek = peek.filter(|_| !work.open);
        // The time is a total: shown once the thought it measures is complete.
        let elapsed = thinking_time(work.thought_ms()).filter(|_| !work.thinking());
        let headline = if streaming {
            div().flex().items_center().min_w_0().gap(px(8.)).child(Shimmer::new(gist.unwrap_or_else(|| "Thinking…".into())).room(self.column_width(window) - if elapsed.is_some() { 110. } else { 60. })).when_some(elapsed.clone(), |d, time| {
                d.child(div().flex_none().text_size(px(12.5)).font_weight(FontWeight::NORMAL).text_color(ink.ink3).child(SharedString::from(time)))
            })
        } else {
            let settled = arrival(("work-settled", key), 350, window);
            div().flex().min_w_0().text_color(ink.ink2).opacity(settled).child(SharedString::from(match elapsed {
                Some(time) => format!("Thought for {time}"),
                None => "Thought process".to_string(),
            }))
        };
        let chevron = tween(("work-chevron", key), if work.open { 0.5 } else { 0. }, Transition::ms(300, mantis_ui::Ease::STANDARD), window);
        let toggle = div()
            .id(("work", key))
            .relative()
            .left(px(-6.))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .max_w_full()
            .rounded(px(7.))
            .px(px(6.))
            .py(px(4.))
            .text_size(px(13.))
            .line_height(px(19.5))
            .cursor_pointer()
            .hover(|s| s.bg(ink.hover2))
            .on_click(click(cx, move |this, _, _| {
                if let Some(work) = this.working_mut(turn, part) {
                    work.open = !work.open;
                }
            }))
            .child(Icon::new("spark").size(px(16.)).color(if streaming { ink.ink2 } else { ink.ink3 }))
            .child(headline)
            .child(turned("caret", 14., ink.ink3, chevron));

        let peek_shown = peek.is_some();
        let peek_text: SharedString = peek.unwrap_or_default().into();
        let peek = reveal(("work-peek", key), peek_shown, Transition::ms(300, mantis_ui::Ease::OUT), window, cx, move |_, _| {
            // Three lines at most, kept to the newest of them.
            div()
                .flex()
                .flex_col()
                .justify_end()
                .max_h(px(40.6))
                .overflow_hidden()
                .ml(px(5.))
                .pl(px(16.))
                .mt(px(2.))
                .text_size(px(12.5))
                .line_height(px(20.3))
                .font_weight(FontWeight::NORMAL)
                .text_color(ink.ink3)
                .child(ChatText::new(peek_text))
                .into_any_element()
        });

        let open = work.open;
        let steps: Vec<AnyElement> = {
            work.steps
                .iter()
                .enumerate()
                .filter_map(|(s, step)| match step {
                    Step::Thought(text) if text.trim().is_empty() => None,
                    Step::Thought(text) => Some(div().flex().flex_col().w_full().text_size(px(12.5)).line_height(px(20.3)).font_weight(FontWeight::NORMAL).text_color(ink.ink2).child(ChatText::new(text.trim().replace("**", ""))).into_any_element()),
                    Step::Tools(calls) => {
                        let mut rows = div().flex().flex_col().min_w_0().gap(px(4.));
                        for (c, call) in calls.iter().enumerate() {
                            rows = rows.child(self.call_row((turn, part, s, c), call, live, window, cx));
                        }
                        Some(rows.into_any_element())
                    }
                })
                .collect()
        };
        let trace = reveal(("work-trace", key), open, Transition::ms(400, mantis_ui::Ease::OUT), window, cx, move |_, _| {
            div()
                .relative()
                .flex()
                .flex_col()
                .mt(px(4.))
                .ml(px(5.))
                .pl(px(16.))
                // The line the steps hang from.
                .child(div().absolute().top(px(-8.)).bottom(px(10.)).left(px(3.)).w(px(1.)).bg(ink.line))
                .child(div().flex().flex_col().min_w_0().gap(px(8.)).py(px(4.)).children(steps))
                .into_any_element()
        });
        div().flex().flex_col().w_full().pb(px(4.)).child(div().flex().child(toggle)).child(peek).child(trace).into_any_element()
    }

    /// The copy buttons under a finished reply.
    fn reply_actions(&self, turn: usize, parts: &[Part], window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        let source: String = parts.iter().filter_map(|p| if let Part::Text(t) = p { Some(t.trim()) } else { None }).collect::<Vec<_>>().join("\n\n");
        if source.is_empty() {
            return div().into_any_element();
        }
        let action = |which: u8, tip: &'static str, icon: &'static str, text: String, cx: &mut Context<Self>| {
            let copied = self.copied.is_some_and(|(t, w, at)| t == turn && w == which && at.elapsed().as_millis() < 1600);
            div()
                .id(("copy", turn * 2 + which as usize))
                .flex()
                .size(px(24.))
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .text_color(ink.ink3)
                .cursor_pointer()
                .hover(|s| s.bg(ink.hover2).text_color(ink.ink2))
                .tooltip(mantis_ui::tooltip(if copied { "Copied" } else { tip }))
                .on_click(click(cx, move |this, _, cx| {
                    cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                    this.copied = Some((turn, which, std::time::Instant::now()));
                    // Put the copy mark back once the tick has been seen.
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(std::time::Duration::from_millis(1700)).await;
                        let _ = this.update(cx, |_, cx| cx.notify());
                    })
                    .detach();
                }))
                .child(Icon::new(if copied { "check" } else { icon }).size(px(14.)))
        };
        let shown = arrival(("actions", turn), 400, window);
        div().flex().items_center().gap(px(2.)).mt(px(8.)).opacity(shown).child(action(0, "Copy answer", "copy", plain(&source), cx)).child(action(1, "Copy as Markdown", "markdown", source, cx)).into_any_element()
    }

    fn assistant_turn(&self, turn: usize, parts: &[Part], error: Option<&str>, newest: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        let busy = self.busy() && newest;
        let mut reply = div().flex().flex_col().w_full().gap(px(8.));
        for (p, part) in parts.iter().enumerate() {
            let live = busy && p + 1 == parts.len();
            reply = reply.child(match part {
                Part::Working(work) => self.working_block((turn, p), work, live, busy, window, cx),
                // While it is being written an answer is plain text with a caret; finished, it is typeset.
                Part::Text(text) if live => div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .text_size(px(13.))
                    .line_height(px(21.125))
                    .text_color(ink.ink)
                    .child(ChatText::new(format!("{}\u{2009}▍", plain(text))))
                    .into_any_element(),
                Part::Text(text) => markdown(turn * 100 + p, text, cx),
            });
        }
        if let Some(error) = error {
            reply = reply.child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .rounded(px(12.))
                    .border_1()
                    .border_color(mantis_ui::alpha(ink.destructive, 0.3))
                    .bg(mantis_ui::alpha(ink.destructive, 0.1))
                    .px(px(12.))
                    .py(px(8.))
                    .text_size(px(12.))
                    .line_height(px(18.))
                    .text_color(ink.destructive)
                    .child(ChatText::new(error.to_string())),
            );
        }
        if newest && !busy {
            reply = reply.child(self.reply_actions(turn, parts, window, cx));
        }
        reply.into_any_element()
    }

    /// A package that was written, with what can be done with it.
    fn exported_turn(&self, turn: usize, dir: &std::path::Path, zip: &std::path::Path, files: usize, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        let (dir, zip) = (dir.to_path_buf(), zip.to_path_buf());
        let pill = |id: (&'static str, usize), label: &'static str| {
            div()
                .id(id)
                .flex()
                .flex_none()
                .items_center()
                .h(px(28.))
                .px(px(12.))
                .rounded_full()
                .border_1()
                .border_color(ink.border)
                .text_size(px(12.))
                .line_height(px(18.))
                .cursor_pointer()
                .hover(|s| s.bg(ink.accent))
                .child(label)
        };
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(10.))
            .w_full()
            .rounded(px(12.))
            .bg(ink.card)
            .border_1()
            .border_color(ink.line)
            .p(px(10.))
            .child(div().flex().flex_none().size(px(32.)).items_center().justify_center().rounded(px(8.)).bg(ink.inset).child(Icon::new("package").size(px(16.)).color(ink.ink2)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w(px(120.))
                    .child(div().text_size(px(13.)).line_height(px(19.5)).text_color(ink.ink).child("PCBWay package"))
                    .child(div().text_size(px(12.)).line_height(px(18.)).font_weight(FontWeight::NORMAL).text_color(ink.ink3).child(SharedString::from(format!("{files} files")))),
            )
            .child(pill(("reveal", turn), "Reveal").on_click(click(cx, move |_, _, cx| cx.reveal_path(&dir))))
            .child(pill(("upload", turn), "Upload").on_click(click(cx, move |this, _, _| {
                this.upload_zip = Some(zip.clone());
                this.confirm_upload = true;
            })))
            .into_any_element()
    }

    fn link_turn(&self, turn: usize, url: &str, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        let open = url.to_string();
        div()
            .flex()
            .w_full()
            .child(
                div()
                    .id(("link", turn))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .w_full()
                    .min_w_0()
                    .text_size(px(12.5))
                    .line_height(px(18.75))
                    .text_color(ink.ink2)
                    .cursor_pointer()
                    .hover(|s| s.text_color(ink.ink))
                    .on_click(click(cx, move |_, _, cx| cx.open_url(&open)))
                    .child(Icon::new("arrow-up-right").size(px(13.)))
                    .child(div().flex().flex_col().flex_1().min_w_0().child(ChatText::new(url.to_string()).truncate())),
            )
            .into_any_element()
    }

    /// Where the conversation was summarized: a rule across the column that unfolds to the summary.
    fn compacted_turn(&self, turn: usize, summary: &str, open: bool, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        let chevron = tween(("compacted-chevron", turn), if open { 0.5 } else { 0. }, Transition::ms(300, mantis_ui::Ease::STANDARD), window);
        let rule = || div().flex_1().h(px(1.)).bg(ink.line);
        let label = div()
            .id(("compacted", turn))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .rounded(px(7.))
            .px(px(6.))
            .py(px(2.))
            .text_size(px(12.))
            .line_height(px(18.))
            .text_color(ink.ink3)
            .cursor_pointer()
            .hover(|s| s.bg(ink.hover2).text_color(ink.ink2))
            .on_click(click(cx, move |this, _, _| {
                if let Some(Turn::Compacted { open, .. }) = this.chat_mut().turns.get_mut(turn) {
                    *open = !*open;
                }
            }))
            .child("Earlier conversation summarized")
            .child(turned("caret", 12., ink.ink3, chevron));
        let text = summary.trim().to_string();
        let unfolded = reveal(("compacted-summary", turn), open, Transition::ms(400, mantis_ui::Ease::OUT), window, cx, move |_, _| {
            div().flex().flex_col().w_full().pt(px(8.)).text_size(px(12.5)).line_height(px(20.3)).font_weight(FontWeight::NORMAL).text_color(ink.ink2).child(ChatText::new(text)).into_any_element()
        });
        div().flex().flex_col().w_full().child(div().flex().items_center().gap(px(10.)).child(rule()).child(label).child(rule())).child(unfolded).into_any_element()
    }

    /// The messages written while a turn runs: those handed to it, which the model reads at
    /// its next step, and those waiting for it to end. Each waiting one can be handed over
    /// or taken back.
    fn waiting(&self, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        let busy = self.busy();
        let row = |icon: &'static str, text: &str| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .h(px(30.))
                .rounded(px(10.))
                .bg(ink.card)
                .border_1()
                .border_color(ink.line)
                .pl(px(8.))
                .pr(px(4.))
                .text_size(px(12.5))
                .line_height(px(18.75))
                .child(Icon::new(icon).size(px(13.)).color(ink.ink3))
                .child(div().flex().flex_col().flex_1().min_w_0().text_color(ink.ink2).child(ChatText::new(text.to_string()).truncate()))
        };
        let mut list = div().flex().flex_col().gap(px(4.)).px(px(10.)).pt(px(10.));
        for text in &self.chat().steering {
            list = list.child(row("arrow-forward-up", text).child(div().flex_none().pr(px(6.)).text_size(px(11.5)).text_color(ink.ink3).child("at the next step")));
        }
        for (i, text) in self.chat().queue.iter().enumerate() {
            let hand_over = div()
                .id(("steer", i))
                .flex()
                .flex_none()
                .items_center()
                .h(px(22.))
                .px(px(8.))
                .rounded_full()
                .text_size(px(11.5))
                .text_color(ink.ink2)
                .cursor_pointer()
                .hover(|s| s.bg(ink.hover).text_color(ink.ink))
                .tooltip(mantis_ui::tooltip(if busy { "Give it to the turn that is running" } else { "Send it now" }))
                .on_click(click(cx, move |this, _, cx| this.steer(i, cx)))
                .child(if busy { "Steer" } else { "Send" });
            let take_back = div()
                .id(("unqueue", i))
                .flex()
                .flex_none()
                .size(px(22.))
                .items_center()
                .justify_center()
                .rounded_full()
                .text_color(ink.ink3)
                .cursor_pointer()
                .hover(|s| s.bg(ink.hover).text_color(ink.ink))
                .tooltip(mantis_ui::tooltip("Remove"))
                .on_click(click(cx, move |this, _, _| {
                    if i < this.chat().queue.len() {
                        this.chat_mut().queue.remove(i);
                    }
                }))
                .child(Icon::new("x").size(px(12.)));
            list = list.child(row("clock", text).child(hand_over).child(take_back));
        }
        list.into_any_element()
    }

    /// What stands in the middle of an empty conversation.
    fn empty_state(&self, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        let (title, hint) = if self.has_key {
            ("Describe a board", "Mantis picks real parts, lays them out and checks the result.")
        } else {
            ("Add your API key", "Mantis designs with Claude. Paste an Anthropic API key below.")
        };
        let mut suggestions = div().flex().flex_wrap().justify_center().gap(px(8.));
        if self.has_key {
            for (i, text) in SUGGESTIONS.into_iter().enumerate() {
                suggestions = suggestions.child(
                    div()
                        .id(("suggestion", i))
                        .flex_none()
                        .rounded_full()
                        .border_1()
                        .border_color(ink.border)
                        .px(px(12.))
                        .py(px(6.))
                        .text_size(px(12.))
                        .line_height(px(18.))
                        .cursor_pointer()
                        .hover(|s| s.bg(ink.accent))
                        .on_click(click(cx, move |this, _, cx| this.submit(text.to_string(), cx)))
                        .child(text),
                );
            }
        }
        div()
            .flex()
            .flex_col()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(16.))
            .px(px(GUTTER))
            .pb(px(self.dock_height.get()))
            .child(div().flex().size(px(44.)).items_center().justify_center().rounded(px(16.)).bg(mantis_ui::alpha(ink.primary, 0.1)).child(Icon::new("spark").size(px(20.)).color(ink.primary)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(div().font_weight(FontWeight::SEMIBOLD).text_size(px(16.)).line_height(px(24.)).child(title))
                    .child(div().mt(px(4.)).text_size(px(14.)).line_height(px(21.)).text_color(ink.muted_foreground).child(hint)),
            )
            .child(suggestions)
            .into_any_element()
    }

    fn transcript(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let chat = self.chat();
        if chat.turns.is_empty() && !chat.busy {
            return self.empty_state(cx);
        }
        // Room under the last turn for the composer.
        let below = 24. + self.dock_height.get();
        let mut list = MessageScroller::new("transcript", &self.scroller)
            // Follow a reply while it grows. Once it is done, opening a block of working must
            // not drag the view down to the end.
            .auto_scroll(chat.busy)
            .scroll_edge_threshold(px(64.))
            .gap(px(16.))
            .fade(false)
            .padding(Edges { top: px(24.), bottom: px(below), left: px(0.), right: px(0.) });
        // The newest reply is the one that can still be growing, and the one that offers to be copied.
        let newest = chat.turns.iter().rposition(|t| matches!(t, Turn::Assistant { .. }));
        for (i, turn) in chat.turns.iter().enumerate() {
            let content = match turn {
                Turn::User(text) => self.user_turn(text, cx),
                Turn::Assistant { parts, error } => self.assistant_turn(i, parts, error.as_deref(), Some(i) == newest, window, cx),
                Turn::Exported { dir, zip, files } => self.exported_turn(i, dir, zip, *files, cx),
                Turn::Link(url) => self.link_turn(i, url, cx),
                Turn::Compacted { summary, open } => self.compacted_turn(i, summary, *open, window, cx),
            };
            list = list.item(MessageScrollerItem::new(centred(content)).message_id(format!("turn-{i}")));
        }
        list.into_any_element()
    }

    // The composer -------------------------------------------------------------------

    fn effort_select(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        // In a narrow column the gauge stands for the setting on its own.
        let roomy = self.column_width(window) >= 420.;
        let selected = Effort::ALL.iter().position(|e| *e == self.effort);
        let content = MenuContent::new().width(px(180.)).radio_group(selected, Effort::ALL.map(|e| MenuItem::radio(e.label())), on(cx, |this, index: usize, _, _| this.set_effort(Effort::ALL[index.min(2)])));
        let trigger = div()
            .id("effort")
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(px(6.))
            .h(px(40.))
            .min_w(px(if roomy { 82. } else { 48. }))
            .rounded_full()
            .pl(px(if roomy { 10. } else { 8. }))
            .pr(px(8.))
            .text_size(px(12.))
            .line_height(px(18.))
            .text_color(ink.ink2)
            .cursor_pointer()
            .hover(|s| s.bg(ink.hover))
            .child(Icon::new("gauge").size(px(15.)))
            .when(roomy, |d| d.child(self.effort.label()))
            .child(div().flex().opacity(0.6).child(Icon::new("chevron-down").size(px(13.))));
        DropdownMenu::new("effort-menu", content).side(MenuSide::Top).align(MenuAlign::End).trigger(trigger).into_any_element()
    }

    /// The round button at the end of the composer: Stop while a turn runs and nothing is typed, Send otherwise.
    fn send_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        let typed = !self.input.read(cx).text().trim().is_empty();
        if self.busy() && !typed {
            let stopping = self.stop.load(std::sync::atomic::Ordering::SeqCst);
            return div()
                .id("stop")
                .flex()
                .flex_none()
                .size(px(40.))
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(ink.ink)
                .text_color(ink.canvas)
                .when(stopping, |d| d.opacity(0.4))
                .when(!stopping, |d| d.cursor_pointer().hover(|s| s.opacity(0.9)))
                .tooltip(mantis_ui::tooltip("Stop generating"))
                .on_click(click(cx, |this, _, _| this.stop.store(true, std::sync::atomic::Ordering::SeqCst)))
                .child(Icon::new("player-stop-filled").size(px(16.)))
                .into_any_element();
        }
        // The action colour, lit from above.
        let fill = linear_gradient(180., linear_color_stop(mix(ink.primary, gpui::white(), 0.22), 0.), linear_color_stop(ink.primary, 1.));
        div()
            .id("send")
            .flex()
            .flex_none()
            .size(px(40.))
            .items_center()
            .justify_center()
            .rounded_full()
            .border_1()
            .border_color(ink.line)
            .bg(fill)
            .text_color(gpui::white())
            .when(!typed, |d| d.opacity(0.3))
            .when(typed, |d| d.cursor_pointer().hover(|s| s.opacity(0.9)))
            .when(self.busy(), |d| d.tooltip(mantis_ui::tooltip("Add to the queue")))
            .on_click(click(cx, |this, _, cx| {
                let text = this.input.read(cx).text().to_string();
                this.submit(text, cx);
            }))
            .child(Icon::new("arrow-up").size(px(18.)))
            .into_any_element()
    }

    /// The field a message is typed into, with whatever is selected on the board riding above it.
    fn composer(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        let selection = self.describe(self.view.borrow().selected);
        let focused = self.input.focus_handle(cx).is_focused(window);
        let focus = tween("composer-focus", if focused { 1. } else { 0. }, Transition::DEFAULT, window);
        // One line holds the draft and the controls together; a longer draft takes the row above them.
        let expanded = self.input.read(cx).text().contains('\n') || self.input.read(cx).text().chars().count() > 60;
        let controls = div().flex().flex_none().items_end().gap(px(4.)).child(self.effort_select(window, cx)).child(self.send_button(cx));
        let draft = div().flex().flex_col().flex_1().min_w_0().child(self.input.clone());
        let bar = if expanded {
            div().flex().flex_col().gap(px(8.)).p(px(8.)).pl(px(4.)).child(div().flex().child(draft)).child(div().flex().justify_end().child(controls))
        } else {
            div().flex().items_end().gap(px(4.)).p(px(8.)).pl(px(4.)).child(draft).child(controls)
        };
        div()
            .relative()
            .flex()
            .flex_col()
            .min_w_0()
            .rounded(px(20.))
            .bg(ink.field)
            .border_1()
            .border_color(mantis_ui::blend(ink.line, ink.ring, focus))
            // What the turn under way is doing, at the top of the box it was asked in.
            .when(self.busy(), |d| d.child(div().flex().px(px(14.)).pt(px(12.)).child(loading(self.chat().activity(), window, cx))))
            .when(!self.chat().queue.is_empty() || !self.chat().steering.is_empty(), |d| d.child(self.waiting(cx)))
            .when_some(selection, |d, (label, _, _)| {
                // The selection travels with the next message; pressing its mark lets go of it.
                d.child(
                    div().flex().flex_wrap().gap(px(8.)).px(px(10.)).pt(px(10.)).child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .h(px(28.))
                            .max_w_full()
                            .rounded(px(10.))
                            .bg(ink.card)
                            .border_1()
                            .border_color(ink.line)
                            .pl(px(8.))
                            .pr(px(4.))
                            .text_size(px(12.))
                            .line_height(px(18.))
                            .child(Icon::new("pointer").size(px(13.)).color(ink.ink3))
                            .child(div().flex().flex_col().flex_1().min_w_0().child(ChatText::new(label).truncate()))
                            .child(
                                div()
                                    .id("drop-selection")
                                    .flex()
                                    .flex_none()
                                    .size(px(20.))
                                    .items_center()
                                    .justify_center()
                                    .rounded_full()
                                    .text_color(ink.ink3)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(ink.hover).text_color(ink.ink))
                                    .on_click(click(cx, |this, _, cx| this.select(Pick::None, cx)))
                                    .child(Icon::new("x").size(px(12.))),
                            ),
                    ),
                )
            })
            .child(bar)
            // The ring a focused field wears outside its edge.
            .when(focus > 0.01, |d| d.child(div().absolute().top(px(-3.)).left(px(-3.)).right(px(-3.)).bottom(px(-3.)).rounded(px(23.)).border_2().border_color(mantis_ui::alpha(ink.ring, 0.3 * focus))))
            .into_any_element()
    }

    /// Shown in place of the composer until an Anthropic key has been saved.
    fn key_form(&self, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        let save = div()
            .id("save-key")
            .flex()
            .flex_none()
            .size(px(40.))
            .items_center()
            .justify_center()
            .rounded_full()
            .bg(ink.ink)
            .text_color(ink.canvas)
            .cursor_pointer()
            .hover(|s| s.opacity(0.9))
            .tooltip(mantis_ui::tooltip("Save the key"))
            .on_click(click(cx, |this, _, cx| {
                let text = this.key_input.read(cx).text().to_string();
                this.save_key(text, cx);
            }))
            .child(Icon::new("check").size(px(18.)));
        let field = div()
            .flex()
            .items_center()
            .gap(px(4.))
            .min_w_0()
            .rounded(px(20.))
            .bg(ink.field)
            .border_1()
            .border_color(if self.key_error.is_some() { ink.destructive } else { ink.line })
            .p(px(8.))
            .pl(px(16.))
            .child(div().flex().flex_none().text_color(ink.ink3).child(Icon::new("lock").size(px(15.))))
            .child(div().flex().flex_col().flex_1().min_w_0().px(px(8.)).font_family(FONT_MONO).child(self.key_input.clone()))
            .child(save);
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(field)
            .when_some(self.key_error.clone(), |d, error| d.child(div().px(px(16.)).text_size(px(12.5)).line_height(px(18.75)).text_color(ink.destructive).child(SharedString::from(error))))
            .into_any_element()
    }

    /// The composer, docked over the bottom of the transcript in the same column.
    fn dock(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let ink = Ink::of(cx);
        let clear = mantis_ui::alpha(ink.canvas, 0.);
        let field = if self.has_key { self.composer(window, cx) } else { self.key_form(cx) };
        // Report the dock's height, which the transcript keeps clear under its last turn.
        let (height, scroller) = (self.dock_height.clone(), self.scroller.clone());
        let measure = canvas(
            move |bounds: gpui::Bounds<Pixels>, window, _| {
                let now = f32::from(bounds.size.height);
                if (now - height.get()).abs() > 0.5 {
                    height.set(now);
                    // A transcript that was at its end stays there as the composer grows over it.
                    if !scroller.scrollable().end {
                        scroller.scroll_to_end(false);
                    }
                    window.request_animation_frame();
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        div()
            .absolute()
            .bottom_0()
            .left_0()
            .right_0()
            .flex()
            .flex_col()
            .child(
                div().relative().flex().w_full().justify_center().child(measure).child(
                    column()
                        .relative()
                        .bg(ink.canvas)
                        .pt(px(4.))
                        .pb(px(12.))
                        // The transcript fades out behind the top of the dock.
                        .child(div().absolute().left_0().right_0().top(px(-24.)).h(px(24.)).bg(linear_gradient(0., linear_color_stop(ink.canvas, 0.), linear_color_stop(clear, 1.))))
                        .child(field),
                ),
            )
            .into_any_element()
    }

    pub(super) fn thread(&self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div().relative().flex().flex_col().size_full().min_h_0().child(div().flex().flex_col().flex_1().min_h_0().child(self.transcript(window, cx))).child(self.dock(window, cx))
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

