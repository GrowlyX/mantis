//! The panel under the board: checks, the parts to buy, and the CAD program's
//! parameters.

use super::*;
use gpui::{AnyElement, FontWeight, SharedString, div, px};
use mantis_ui::{
    Badge, BadgeVariant, Button, ButtonGroup, ButtonSize, ButtonVariant, Empty, FONT_MONO, GroupButton, ScrollArea, Slider, Table, TableBody, TableCell, TableFooter, TableHead, TableHeader, TableRow,
    Tabs, Theme,
};

/// What a check came to. One meaning keeps one badge everywhere.
#[derive(Copy, Clone)]
enum Verdict {
    Pass,
    Warn,
    Fail,
    Info,
    Waived,
}

fn verdict(v: Verdict) -> Badge {
    match v {
        Verdict::Pass => Badge::new("Pass").variant(BadgeVariant::Secondary).icon("circle-check"),
        Verdict::Warn => Badge::new("Warn").icon("alert-triangle"),
        Verdict::Fail => Badge::new("Fail").variant(BadgeVariant::Destructive).icon("alert-octagon"),
        Verdict::Info => Badge::new("Info").variant(BadgeVariant::Outline).icon("info-circle"),
        Verdict::Waived => Badge::new("Waived").variant(BadgeVariant::Outline),
    }
}

/// Exact money: four decimals under a dollar so a real cost never shows as $0.00.
fn money(v: f64) -> String {
    if v < 1.0 { format!("${v:.4}") } else { format!("${v:.2}") }
}

fn mono(text: impl Into<SharedString>) -> gpui::Div {
    div().font_family(FONT_MONO).child(text.into())
}

/// What a tab shows until the first results for a design are in.
fn working_out(what: &'static str) -> AnyElement {
    div().flex().flex_col().size_full().items_center().justify_center().child(Empty::new(what).icon("loader")).into_any_element()
}

impl Workspace {
    fn checks(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = Theme::of(cx);
        // The checks run on another thread; until a design's first are in there is nothing to list.
        // After that the last results stay up while the next are worked out.
        let Some(derived) = self.derived.clone() else {
            return working_out("Checking");
        };
        let (refs, report) = (self.design.board.components.iter().map(|c| c.refdes.clone()).collect::<Vec<_>>(), &derived.report);
        let mut list = div().flex().flex_col().px(px(16.)).pb(px(12.));
        for (tier, name, method) in TIERS {
            let worst = match report.tier_worst(tier) {
                Some(Severity::Error) => Verdict::Fail,
                Some(Severity::Warning) => Verdict::Warn,
                _ => Verdict::Pass,
            };
            list = list.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(10.))
                    .h(px(32.))
                    .child(div().flex().flex_none().w(px(72.)).child(verdict(worst)))
                    .child(div().flex_none().child(name))
                    .child(div().flex_1().min_w_0().truncate().text_color(t.muted_foreground).child(method)),
            );
            for (i, d) in report.tier(tier).enumerate() {
                let kind = match (&d.waived, d.severity) {
                    (Some(_), _) => Verdict::Waived,
                    (None, Severity::Error) => Verdict::Fail,
                    (None, Severity::Warning) => Verdict::Warn,
                    (None, Severity::Info) => Verdict::Info,
                };
                // A finding about a part selects it on the board.
                let target = refs.iter().position(|r| *r == d.subject || d.subject.starts_with(&format!("{r} ")));
                list = list.child(
                    div()
                        .id(("finding", tier as usize * 1000 + i))
                        .flex()
                        .flex_none()
                        .items_start()
                        .gap(px(10.))
                        .pl(px(82.))
                        .py(px(4.))
                        .when(target.is_some(), |d| d.cursor_pointer())
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            if let Some(ci) = target {
                                this.select(Pick::Component(ci), cx);
                            }
                        }))
                        .child(div().flex().flex_none().w(px(72.)).child(verdict(kind)))
                        .child(div().flex().flex_col().flex_1().min_w_0().font_weight(FontWeight::NORMAL).child(SharedString::from(d.message.clone()))),
                );
            }
        }
        list.into_any_element()
    }

    fn parts(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = Theme::of(cx);
        let Some(derived) = self.derived.clone() else {
            return working_out("Pricing");
        };
        let (quote, index) = (&derived.quote, self.design.board.components.iter().enumerate().map(|(i, c)| (c.refdes.clone(), i)).collect::<Vec<_>>());
        if quote.lines.is_empty() {
            return div().flex().flex_col().size_full().items_center().justify_center().child(Empty::new("No parts").icon("inbox")).into_any_element();
        }
        let mut body = TableBody::new();
        for c in &quote.lines {
            let first = index.iter().find(|(r, _)| *r == c.line.refs[0]).map(|x| x.1);
            let refs = if c.line.refs.len() > 4 { format!("{} +{}", c.line.refs[..3].join(" "), c.line.refs.len() - 3) } else { c.line.refs.join(" ") };
            let stock = c.line.offer.as_ref().map(|o| o.stock).unwrap_or(0);
            let part = div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(mono(format!("{} · {}", c.line.mpn, c.line.package)).text_color(t.muted_foreground))
                .when(stock == 0, |d| d.child(Badge::new("No stock").variant(BadgeVariant::Destructive)));
            body = body.row(
                TableRow::new()
                    .child(TableCell::new(mono(refs)))
                    .child(TableCell::new(SharedString::from(c.line.value.clone())))
                    .child(TableCell::new(part))
                    .child(TableCell::new(mono(c.unit_price.map(money).unwrap_or_default())).right())
                    .child(TableCell::new(mono(c.extended.map(money).unwrap_or_default())).right())
                    .on_click(click(cx, move |this, _, cx| {
                        if let Some(ci) = first {
                            this.select(Pick::Component(ci), cx);
                        }
                    })),
            );
        }
        let table = Table::new("parts")
            .header(TableHeader::new().row(TableRow::new().children([
                TableHead::new("Refs"),
                TableHead::new("Value"),
                TableHead::new("Part"),
                TableHead::new("Each").right(),
                TableHead::new("Total").right(),
            ])))
            .body(body)
            .footer(TableFooter::new().row(TableRow::new().child(TableCell::new(format!("{} boards", quote.boards)).span(4)).child(TableCell::new(mono(money(quote.parts_total))).right())));
        div().flex().flex_col().px(px(16.)).pb(px(12.)).child(table).into_any_element()
    }

    /// The CAD program's parameters. A dragged value shows at once and is applied when the dragging pauses.
    fn model(&self, cx: &mut Context<Self>) -> AnyElement {
        let params = self.derived.as_ref().and_then(|d| d.built.as_ref()).map(|b| b.params.clone()).unwrap_or_default();
        if params.is_empty() {
            return div().flex().flex_col().size_full().items_center().justify_center().child(Empty::new("No parameters").icon("ruler-measure")).into_any_element();
        }
        let mut list = div().flex().flex_col().px(px(16.)).pb(px(12.));
        for (i, p) in params.iter().enumerate() {
            let value = self.param_edits.get(&p.name).copied().unwrap_or(p.value);
            let step = p.step.unwrap_or(if value.abs() >= 20.0 { 1.0 } else { 0.1 });
            // As short as the number allows: 9, 2.2, 3.25.
            let number = format!("{value:.2}");
            let shown = format!("{} {}", number.trim_end_matches('0').trim_end_matches('.'), p.unit);
            // A program names its parameters as code does; show them as words.
            let mut label = p.label.replace('_', " ");
            if let Some(first) = label.get(..1).map(str::to_uppercase) {
                label.replace_range(..1, &first);
            }
            let name = p.name.clone();
            let control = match (p.min, p.max) {
                (Some(min), Some(max)) if max > min => {
                    let name = name.clone();
                    div()
                        .flex()
                        .flex_none()
                        .w(px(220.))
                        .child(
                            Slider::new(("param", i), value as f32)
                                .min(min as f32)
                                .max(max as f32)
                                .step(step as f32)
                                .on_change(on(cx, move |this, v: f32, _, cx| this.edit_param(name.clone(), (v as f64 * 1e4).round() / 1e4, cx))),
                        )
                        .into_any_element()
                }
                // With no range to slide along, step down and up.
                _ => {
                    let (less, more) = (name.clone(), name.clone());
                    ButtonGroup::new()
                        .button(
                            GroupButton::icon(("less", i), "minus")
                                .size(ButtonSize::IconSm)
                                .variant(ButtonVariant::Outline)
                                .on_click(click(cx, move |this, _, cx| this.edit_param(less.clone(), value - step, cx))),
                        )
                        .button(
                            GroupButton::icon(("more", i), "plus")
                                .size(ButtonSize::IconSm)
                                .variant(ButtonVariant::Outline)
                                .on_click(click(cx, move |this, _, cx| this.edit_param(more.clone(), value + step, cx))),
                        )
                        .into_any_element()
                }
            };
            let changed = (value - p.default).abs() > 1e-9;
            let reset = name.clone();
            list = list.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(12.))
                    .h(px(40.))
                    .child(div().flex_none().w(px(260.)).truncate().child(SharedString::from(label)))
                    .child(control)
                    .child(mono(shown).flex_none().w(px(84.)))
                    .when(changed, |d| {
                        d.child(
                            Button::icon(("reset", i), "arrow-back-up")
                                .variant(ButtonVariant::Ghost)
                                .size(ButtonSize::IconSm)
                                .tooltip("Reset")
                                .on_click(click(cx, move |this, _, cx| this.set_params(vec![(reset.clone(), None)], cx))),
                        )
                    }),
            );
        }
        list.into_any_element()
    }

    /// Fetch a workspace file and hand a copy to the system to open.
    pub(super) fn open_file(&mut self, path: String, cx: &mut Context<Self>) {
        let (store, project) = (self.store.clone(), self.project.clone());
        let work = cx.background_executor().spawn(async move {
            let bytes = store.api.read_file(&project, &path)?;
            let to = std::env::temp_dir().join("mantis-files").join(&project).join(&path);
            if let Some(dir) = to.parent() {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(&to, bytes)?;
            anyhow::Ok(to)
        });
        cx.spawn(async move |_, cx| {
            let copied = work.await;
            let _ = cx.update(|cx| match copied {
                Ok(to) => cx.open_with_system(&to),
                Err(e) => drop(Toast::error("Could not open the file").description(format!("{e:#}")).show(cx)),
            });
        })
        .detach();
    }

    /// What the agent has noted to know next time, each note with the way to make it forget.
    fn memory(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = Theme::of(cx);
        if self.notes.is_empty() {
            return div()
                .flex()
                .flex_col()
                .size_full()
                .items_center()
                .justify_center()
                .child(Empty::new("Nothing noted").icon("inbox").description("What the agent learns about this project and how you like things done is kept here."))
                .into_any_element();
        }
        let mut list = div().flex().flex_col().px(px(16.)).pb(px(12.));
        for (i, note) in self.notes.iter().enumerate() {
            let (name, scope) = (note.name.clone(), note.project.clone());
            list = list.child(
                div()
                    .flex()
                    .flex_none()
                    .items_start()
                    .gap(px(10.))
                    .py(px(8.))
                    .child(div().flex().flex_none().w(px(104.)).child(Badge::new(if note.project.is_some() { "This project" } else { "Everywhere" }).variant(BadgeVariant::Outline)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .child(mantis_ui::ChatText::new(note.name.clone()))
                            .child(div().flex().flex_col().font_weight(FontWeight::NORMAL).text_color(t.muted_foreground).child(mantis_ui::ChatText::new(note.content.clone()))),
                    )
                    .child(
                        Button::icon(("forget", i), "trash")
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::IconSm)
                            .tooltip("Forget")
                            .on_click(click(cx, move |this, _, cx| this.forget(scope.clone(), name.clone(), cx))),
                    ),
            );
        }
        list.into_any_element()
    }

    /// Take a note out of the agent's memory.
    fn forget(&mut self, scope: Option<String>, name: String, cx: &mut Context<Self>) {
        self.notes.retain(|n| !(n.project == scope && n.name == name));
        self.store.writer.submit(None, move |store| store.forget(scope.as_deref(), &name).map(drop));
        self.refresh_workspace(cx);
    }

    pub(super) fn panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let has_model = self.design.board.cad.is_some();
        let (errors, warnings) = self.derived.as_ref().map_or((0, 0), |d| (d.report.errors(), d.report.warnings()));
        // The results on show are for an earlier version of the design; the next are on their way.
        let behind = self.derived.is_some() && self.current().is_none();
        let tab = if self.tab == Tab::Model && !has_model { Tab::Checks } else { self.tab };
        // The tabs there are for this project, in order.
        let tabs: Vec<(Tab, &'static str)> = [(Tab::Checks, "Checks"), (Tab::Design, "Design"), (Tab::Parts, "Parts"), (Tab::Model, "Model"), (Tab::Files, "Files"), (Tab::Memory, "Memory")]
            .into_iter()
            .filter(|(t, _)| *t != Tab::Model || has_model)
            .collect();
        let index = tabs.iter().position(|(t, _)| *t == tab).unwrap_or(0);
        let body = match tab {
            Tab::Checks => self.checks(cx),
            Tab::Parts => self.parts(cx),
            Tab::Model => self.model(cx),
            Tab::Files => self.explorer_tab(cx),
            Tab::Memory => self.memory(cx),
            Tab::Design => self.design_tab(cx),
        };
        let order: Vec<Tab> = tabs.iter().map(|(t, _)| *t).collect();
        let count = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .px(px(12.))
                    .py(px(8.))
                    .child(Tabs::new("panel-tabs", tabs.iter().map(|(_, name)| *name), index).on_change(on(cx, move |this, i: usize, _, cx| {
                        this.tab = order.get(i).copied().unwrap_or(Tab::Checks);
                        // Files and notes are read again when they are looked at.
                        if matches!(this.tab, Tab::Files | Tab::Memory) {
                            this.refresh_workspace(cx);
                        }
                        if this.tab == Tab::Design {
                            this.refresh_versions(cx);
                        }
                    })))
                    .child(div().flex_1())
                    .when(behind, |d| d.child(Badge::new("Checking").variant(BadgeVariant::Secondary).spinner("checking")))
                    .when(errors > 0, |d| d.child(Badge::new(count(errors, "error", "errors")).variant(BadgeVariant::Destructive)))
                    .when(warnings > 0, |d| d.child(Badge::new(count(warnings, "warning", "warnings")))),
            )
            // The Design and Files tabs scroll their parts on their own.
            .child(
                div().flex().flex_col().flex_1().min_h_0().map(
                    |d| {
                        if matches!(tab, Tab::Design | Tab::Files) { d.child(body) } else { d.child(ScrollArea::new("panel-scroll").size_full().child(body)) }
                    },
                ),
            )
    }
}
