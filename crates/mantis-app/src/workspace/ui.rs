//! The pieces every part of the window is drawn with: the colour roles, the
//! moving marks of work in progress, and a section that opens and closes.

use gpui::{
    AnyElement, App, Bounds, ElementId, HighlightStyle, Hsla, IntoElement, ParentElement, Pixels, RenderOnce, SharedString, StyledText, Styled, TextRun, Transformation, Window, canvas, div,
    percentage, px, svg,
};
use mantis_ui::{Ease, Theme, Transition, alpha, blend, key, mix, tween};
use std::ops::Range;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// The colour roles the conversation is drawn in, worked out from the theme.
#[derive(Clone, Copy)]
pub struct Ink {
    /// The page.
    pub canvas: Hsla,
    /// Text, then two steps quieter.
    pub ink: Hsla,
    pub ink2: Hsla,
    pub ink3: Hsla,
    /// Hairlines, and the firmer one a divider shows when pointed at.
    pub line: Hsla,
    pub line_strong: Hsla,
    /// What a row or a button takes on under the pointer; `hover2` is the lighter.
    pub hover: Hsla,
    pub hover2: Hsla,
    /// The fill of a field, and of anything set into the page.
    pub field: Hsla,
    pub inset: Hsla,
    pub card: Hsla,
    pub primary: Hsla,
    pub primary_foreground: Hsla,
    pub muted_foreground: Hsla,
    pub destructive: Hsla,
    pub ring: Hsla,
    pub border: Hsla,
    pub accent: Hsla,
}

impl Ink {
    pub fn of(cx: &App) -> Ink {
        let t = Theme::of(cx);
        Ink {
            canvas: t.background,
            ink: t.foreground,
            ink2: alpha(t.foreground, 0.72),
            ink3: alpha(t.foreground, 0.48),
            line: t.border,
            line_strong: mix(t.border, t.foreground, 0.4),
            hover: alpha(t.foreground, 0.06),
            hover2: alpha(t.foreground, 0.04),
            field: mix(t.background, t.foreground, 0.04),
            inset: t.muted,
            card: t.card,
            primary: t.primary,
            primary_foreground: t.primary_foreground,
            muted_foreground: t.muted_foreground,
            destructive: t.destructive,
            ring: t.ring,
            border: t.border,
            accent: t.accent,
        }
    }
}

/// The curve the sidebar and the working block ease on.
pub const SWIFT: Ease = Ease(0.16, 1., 0.3, 1.);

fn clock() -> f32 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f32()
}

/// The views waiting on their next animation frame.
#[derive(Default)]
struct Moving(std::collections::HashSet<gpui::EntityId>);

impl gpui::Global for Moving {}

/// Draw the view being drawn again in a thirtieth of a second: what a shimmer, a spinner or
/// the loading squares ask for instead of every frame the display has. They read the same at
/// thirty frames a second, and the view they are in is laid out half as often or less.
pub fn animate(window: &Window, cx: &mut App) {
    let view = window.current_view();
    if !cx.default_global::<Moving>().0.insert(view) {
        return;
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_millis(33)).await;
        let _ = cx.update(|cx| {
            cx.default_global::<Moving>().0.remove(&view);
            cx.notify(view);
        });
    })
    .detach();
}

/// A label with a band of light crossing it every 1.4 seconds: the name of work in progress.
/// It takes the text style around it and stays on one line.
#[derive(IntoElement)]
pub struct Shimmer {
    text: SharedString,
    /// The most room it may take; past that it ends in an ellipsis.
    room: Option<f32>,
}

impl Shimmer {
    pub fn new(text: impl Into<SharedString>) -> Shimmer {
        let text: SharedString = text.into();
        Shimmer { text: if text.contains('\n') { text.replace('\n', " ").into() } else { text }, room: None }
    }

    pub fn room(mut self, width: f32) -> Shimmer {
        self.room = Some(width.max(40.));
        self
    }
}

impl RenderOnce for Shimmer {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let ink = Ink::of(cx);
        let style = window.text_style();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let run = |len: usize| TextRun { len, font: style.font(), color: ink.ink3, background_color: None, underline: None, strikethrough: None };
        let mut text = self.text.clone();
        let mut line = window.text_system().shape_line(text.clone(), font_size, &[run(text.len())], None);
        if let Some(room) = self.room.filter(|room| f32::from(line.width) > *room) {
            let mut runs = vec![run(text.len())];
            text = cx.text_system().line_wrapper(style.font(), font_size).truncate_line(text, px(room), "…", &mut runs);
            line = window.text_system().shape_line(text.clone(), font_size, &[run(text.len())], None);
        }
        let width = f32::from(line.width).max(1.);
        // The light is a gradient twice the label's width, quiet to 35%, brightest at 50%, quiet
        // again from 65%, sliding one full width of itself per cycle.
        let centre = (width + 2. * width * (clock() / 1.4).fract()) % (2. * width);
        let reach = 0.3 * width;
        let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
        let mut start = 0;
        for at in text.char_indices().skip(1).map(|(at, _)| at).chain(std::iter::once(text.len())) {
            let x = f32::from(line.x_for_index(start) + line.x_for_index(at)) / 2.;
            let apart = (x - centre).abs();
            let apart = apart.min(2. * width - apart);
            let color = if apart < reach { blend(ink.ink, ink.ink3, apart / reach) } else { ink.ink3 };
            highlights.push((start..at, HighlightStyle { color: Some(color), ..Default::default() }));
            start = at;
        }
        animate(window, cx);
        div().flex().flex_col().min_w_0().whitespace_nowrap().overflow_hidden().child(StyledText::new(text).with_highlights(highlights))
    }
}

/// Nine squares lighting in a chevron that runs left to right: the mark beside "Working".
pub fn pixels(cx: &App) -> impl IntoElement {
    let ink = Ink::of(cx).ink;
    let now = clock() * 1000.;
    let mut grid = div().flex().flex_none().flex_wrap().w(px(15.)).gap(px(1.5));
    for i in 0..9 {
        let (row, column) = (i / 3, i % 3);
        let delay = (column + (row as i32 - 1).unsigned_abs() as usize) as f32 * 90.;
        // Dim, up to full and back, eased both ways, every 650 ms.
        let phase = ((now - delay).max(0.) / 650.).fract();
        let lit = Ease::IN_OUT.at(1. - (2. * phase - 1.).abs());
        grid = grid.child(div().size(px(4.)).rounded(px(1.)).bg(alpha(ink, 0.15 + 0.85 * lit)));
    }
    grid
}

/// The line that stands for a reply that is still coming: the squares and a shimmering label.
pub fn loading(label: impl Into<SharedString>, window: &mut Window, cx: &mut App) -> impl IntoElement {
    animate(window, cx);
    div().flex().flex_none().items_center().gap(px(10.)).text_size(px(13.)).line_height(px(19.5)).child(pixels(cx)).child(Shimmer::new(label))
}

/// The arc that turns while a call runs, once a second.
pub fn spinner(size: f32, color: Hsla, window: &Window, cx: &mut App) -> impl IntoElement {
    animate(window, cx);
    svg().path("icons/arc.svg").size(px(size)).flex_none().text_color(color).with_transformation(Transformation::rotate(percentage(clock().fract())))
}

/// An icon turned by a share of a full turn, for a chevron that follows what it opens.
pub fn turned(icon: &'static str, size: f32, color: Hsla, turn: f32) -> impl IntoElement {
    svg().path(format!("icons/{icon}.svg")).size(px(size)).flex_none().text_color(color).with_transformation(Transformation::rotate(percentage(turn)))
}

/// A section whose height and opacity ease between nothing and its content's, as a CSS grid row
/// does between `0fr` and `1fr`. `content` is only built while any of it shows.
pub fn reveal(id: impl Into<ElementId>, open: bool, with: Transition, window: &mut Window, cx: &mut App, content: impl FnOnce(&mut Window, &mut App) -> AnyElement) -> AnyElement {
    let id: ElementId = id.into();
    let shown = tween(key(&id, "shown"), if open { 1. } else { 0. }, with, window);
    if !open && shown <= 0.001 {
        return div().into_any_element();
    }
    let height = window.use_keyed_state(key(&id, "height"), cx, |_, _| 0f32);
    let full = *height.read(cx);
    let body = content(window, cx);
    // Reports the content's own height, which the clip eases to.
    let measure = canvas(
        move |bounds: Bounds<Pixels>, window, cx| {
            let now = f32::from(bounds.size.height);
            if (now - *height.read(cx)).abs() > 0.5 {
                height.update(cx, |h, _| *h = now);
                window.request_animation_frame();
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full();
    let inner = div().flex().flex_col().child(measure).child(body);
    if open && shown >= 0.999 {
        return inner.relative().w_full().into_any_element();
    }
    div().relative().w_full().h(px(full * shown.clamp(0., 1.))).overflow_hidden().opacity(shown.clamp(0., 1.)).child(inner.absolute().top_0().left_0().right_0()).into_any_element()
}

/// How far something that has just appeared is through fading in, 0 to 1. `id` must be new with the thing.
pub fn arrival(id: impl Into<ElementId>, ms: u64, window: &mut Window) -> f32 {
    mantis_ui::tween_from(id, 0., 1., Transition::ms(ms, Ease::OUT), window)
}
