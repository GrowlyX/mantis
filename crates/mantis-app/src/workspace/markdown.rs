//! A finished answer, drawn from its Markdown: paragraphs, headings, lists,
//! quotes, rules, tables and code, at the sizes the conversation uses.
//!
//! GPUI styles a run of text by weight, slant, colour and background but not by
//! typeface, so `inline code` keeps the answer's own face on the inset fill.

use super::ui::Ink;
use gpui::{AnyElement, App, ClipboardItem, FontStyle, FontWeight, HighlightStyle, InteractiveText, IntoElement, SharedString, StyledText, UnderlineStyle, div, prelude::*, px};
use mantis_ui::FONT_MONO;
use std::ops::Range;

/// A piece of text with the styled stretches inside it.
#[derive(Debug, Default, PartialEq, Clone)]
pub struct Rich {
    pub text: String,
    pub bold: Vec<Range<usize>>,
    pub italic: Vec<Range<usize>>,
    pub code: Vec<Range<usize>>,
    pub links: Vec<(Range<usize>, String)>,
}

#[derive(Debug, PartialEq)]
pub enum Block {
    Paragraph(Rich),
    Heading(u8, Rich),
    /// Items with how deep each is nested and, in a numbered list, its number.
    List(Vec<(usize, Option<u64>, Rich)>),
    Quote(Rich),
    Code { language: String, code: String },
    Table { head: Vec<Rich>, rows: Vec<Vec<Rich>> },
    Rule,
}

/// The text of a span with its emphasis, code and links picked out.
pub fn inline(source: &str) -> Rich {
    let mut out = Rich::default();
    let chars: Vec<char> = source.chars().collect();
    let (mut i, mut bold, mut italic): (usize, Option<usize>, Option<usize>) = (0, None, None);
    let is = |at: usize, c: char| chars.get(at) == Some(&c);
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\\' if i + 1 < chars.len() && chars[i + 1].is_ascii_punctuation() => {
                out.text.push(chars[i + 1]);
                i += 2;
            }
            '`' => match chars[i + 1..].iter().position(|x| *x == '`') {
                Some(len) => {
                    let start = out.text.len();
                    out.text.extend(&chars[i + 1..i + 1 + len]);
                    out.code.push(start..out.text.len());
                    i += len + 2;
                }
                None => {
                    out.text.push(c);
                    i += 1;
                }
            },
            '*' if is(i + 1, '*') => {
                match bold.take() {
                    Some(start) => out.bold.push(start..out.text.len()),
                    // An opening mark needs a closing one, or it is just two asterisks.
                    None if chars[i + 2..].windows(2).any(|w| w == ['*', '*']) => bold = Some(out.text.len()),
                    None => out.text.push_str("**"),
                }
                i += 2;
            }
            '*' | '_' => {
                let inside_word = c == '_' && i > 0 && chars[i - 1].is_alphanumeric() && chars.get(i + 1).is_some_and(|x| x.is_alphanumeric());
                let opens = italic.is_none() && !inside_word && chars.get(i + 1).is_some_and(|x| !x.is_whitespace()) && chars[i + 1..].contains(&c);
                match italic {
                    Some(start) if !inside_word => {
                        out.italic.push(start..out.text.len());
                        italic = None;
                    }
                    None if opens => italic = Some(out.text.len()),
                    _ => out.text.push(c),
                }
                i += 1;
            }
            '[' => {
                // [label](address)
                let close = chars[i + 1..].iter().position(|x| *x == ']').map(|p| i + 1 + p);
                let address = close.filter(|close| is(close + 1, '(')).and_then(|close| chars[close + 2..].iter().position(|x| *x == ')').map(|p| (close, close + 2 + p)));
                match address {
                    Some((close, end)) => {
                        let label = inline(&chars[i + 1..close].iter().collect::<String>());
                        let start = out.text.len();
                        out.text.push_str(&label.text);
                        out.links.push((start..out.text.len(), chars[close + 2..end].iter().collect()));
                        i = end + 1;
                    }
                    None => {
                        out.text.push(c);
                        i += 1;
                    }
                }
            }
            _ => {
                out.text.push(c);
                i += 1;
            }
        }
    }
    out
}

fn cells(line: &str) -> Vec<String> {
    line.trim().trim_matches('|').split('|').map(|c| c.trim().to_string()).collect()
}

fn is_divider(line: &str) -> bool {
    let line = line.trim();
    line.contains('-') && line.contains('|') && line.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '))
}

/// A list item's nesting, number and text, if the line starts one.
fn item(line: &str) -> Option<(usize, Option<u64>, &str)> {
    let indent = line.len() - line.trim_start().len();
    let body = line.trim_start();
    if let Some(rest) = ["- ", "* ", "+ "].iter().find_map(|mark| body.strip_prefix(mark)) {
        return Some((indent / 2, None, rest));
    }
    let digits = body.chars().take_while(char::is_ascii_digit).count();
    let rest = body[digits..].strip_prefix(". ").or_else(|| body[digits..].strip_prefix(") "))?;
    (digits > 0).then(|| (indent / 2, body[..digits].parse().ok(), rest))
}

pub fn parse(source: &str) -> Vec<Block> {
    let lines: Vec<&str> = source.lines().collect();
    let mut blocks = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed.is_empty() {
            i += 1;
        } else if let Some(fence) = trimmed.strip_prefix("```") {
            let end = lines[i + 1..].iter().position(|l| l.trim().starts_with("```")).map_or(lines.len(), |p| i + 1 + p);
            blocks.push(Block::Code { language: fence.trim().to_string(), code: lines[i + 1..end].join("\n") });
            i = end + 1;
        } else if trimmed.starts_with('#') && trimmed.trim_start_matches('#').starts_with(' ') {
            let level = trimmed.chars().take_while(|c| *c == '#').count().min(3) as u8;
            blocks.push(Block::Heading(level, inline(trimmed.trim_start_matches('#').trim())));
            i += 1;
        } else if trimmed.len() >= 3 && (trimmed.chars().all(|c| c == '-') || trimmed.chars().all(|c| c == '*') || trimmed.chars().all(|c| c == '_')) {
            blocks.push(Block::Rule);
            i += 1;
        } else if trimmed.starts_with('|') && lines.get(i + 1).is_some_and(|next| is_divider(next)) {
            let head = cells(trimmed).iter().map(|c| inline(c)).collect();
            let mut rows = Vec::new();
            i += 2;
            while i < lines.len() && lines[i].trim().starts_with('|') {
                rows.push(cells(lines[i]).iter().map(|c| inline(c)).collect());
                i += 1;
            }
            blocks.push(Block::Table { head, rows });
        } else if trimmed.starts_with('>') {
            let mut quoted = Vec::new();
            while i < lines.len() && lines[i].trim().starts_with('>') {
                quoted.push(lines[i].trim().trim_start_matches('>').trim());
                i += 1;
            }
            blocks.push(Block::Quote(inline(&quoted.join(" "))));
        } else if item(line).is_some() {
            let mut items: Vec<(usize, Option<u64>, String)> = Vec::new();
            while i < lines.len() {
                match item(lines[i]) {
                    Some((depth, number, text)) => items.push((depth, number, text.to_string())),
                    // A line set in under an item carries it on.
                    None if !lines[i].trim().is_empty() && lines[i].starts_with(' ') && !items.is_empty() => {
                        let last = items.last_mut().unwrap();
                        last.2.push(' ');
                        last.2.push_str(lines[i].trim());
                    }
                    None => break,
                }
                i += 1;
            }
            blocks.push(Block::List(items.into_iter().map(|(depth, number, text)| (depth, number, inline(&text))).collect()));
        } else {
            let mut text = vec![trimmed];
            i += 1;
            while i < lines.len() {
                let next = lines[i].trim();
                let starts_block = next.is_empty() || next.starts_with("```") || next.starts_with('#') || next.starts_with('>') || next.starts_with('|') || item(lines[i]).is_some();
                if starts_block {
                    break;
                }
                text.push(next);
                i += 1;
            }
            blocks.push(Block::Paragraph(inline(&text.join(" "))));
        }
    }
    blocks
}

/// One run of rich text, wrapping to the width it is given.
fn rich(id: impl Into<gpui::ElementId>, rich: &Rich, ink: &Ink) -> AnyElement {
    let mut marks: Vec<(usize, usize, HighlightStyle)> = Vec::new();
    for r in &rich.bold {
        marks.push((r.start, r.end, HighlightStyle { font_weight: Some(FontWeight::SEMIBOLD), ..Default::default() }));
    }
    for r in &rich.italic {
        marks.push((r.start, r.end, HighlightStyle { font_style: Some(FontStyle::Italic), ..Default::default() }));
    }
    for r in &rich.code {
        marks.push((r.start, r.end, HighlightStyle { background_color: Some(ink.inset), ..Default::default() }));
    }
    for (r, _) in &rich.links {
        marks.push((r.start, r.end, HighlightStyle { underline: Some(UnderlineStyle { thickness: px(1.), color: Some(ink.ink3), wavy: false }), ..Default::default() }));
    }
    // Stretches may overlap (bold inside a link); cut the text at every edge and merge what covers each piece.
    let mut edges: Vec<usize> = marks.iter().flat_map(|m| [m.0, m.1]).filter(|at| *at <= rich.text.len() && rich.text.is_char_boundary(*at)).collect();
    edges.sort_unstable();
    edges.dedup();
    let mut highlights: Vec<(Range<usize>, HighlightStyle)> = Vec::new();
    for pair in edges.windows(2) {
        let (from, to) = (pair[0], pair[1]);
        let mut merged: Option<HighlightStyle> = None;
        for (start, end, style) in &marks {
            if *start <= from && to <= *end {
                let base = merged.get_or_insert_with(HighlightStyle::default);
                base.font_weight = style.font_weight.or(base.font_weight);
                base.font_style = style.font_style.or(base.font_style);
                base.background_color = style.background_color.or(base.background_color);
                base.underline = style.underline.or(base.underline);
            }
        }
        if let Some(style) = merged {
            highlights.push((from..to, style));
        }
    }
    let text = StyledText::new(SharedString::from(rich.text.clone())).with_highlights(highlights);
    if rich.links.is_empty() {
        return div().flex().flex_col().w_full().child(text).into_any_element();
    }
    let (ranges, addresses): (Vec<Range<usize>>, Vec<String>) = rich.links.iter().cloned().unzip();
    div().flex().flex_col().w_full().child(InteractiveText::new(id, text).on_click(ranges, move |index, _, cx| cx.open_url(&addresses[index]))).into_any_element()
}

fn code_block(id: (&'static str, usize), language: &str, code: &str, ink: &Ink) -> AnyElement {
    let copied = code.to_string();
    let copy = div()
        .id((id.0, id.1 * 2 + 1))
        .flex_none()
        .rounded(px(6.))
        .px(px(6.))
        .py(px(2.))
        .text_size(px(11.))
        .line_height(px(16.5))
        .text_color(ink.ink3)
        .cursor_pointer()
        .hover(|s| s.bg(ink.hover2).text_color(ink.ink))
        .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copied.clone())))
        .child("Copy");
    let header = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .px(px(10.))
        .py(px(6.))
        .border_b_1()
        .border_color(ink.line)
        .bg(ink.inset)
        .rounded_t(px(9.))
        .text_color(ink.ink2)
        .child(div().flex_1().min_w_0().truncate().font_family(FONT_MONO).text_size(px(11.5)).line_height(px(17.)).child(SharedString::from(if language.is_empty() { "code".to_string() } else { language.to_string() })))
        .child(copy);
    let mut body = div().flex().flex_col().px(px(12.)).py(px(10.)).font_family(FONT_MONO).font_weight(FontWeight::NORMAL).text_size(px(12.5)).line_height(px(19.)).whitespace_nowrap();
    for line in code.lines() {
        // An empty line still takes a row.
        body = body.child(div().flex_none().min_h(px(19.)).child(SharedString::from(line.to_string())));
    }
    div()
        .flex()
        .flex_col()
        .w_full()
        .my(px(8.))
        .rounded(px(10.))
        .border_1()
        .border_color(ink.line)
        .child(header)
        .child(div().id((id.0, id.1 * 2)).flex().w_full().overflow_x_scroll().child(body))
        .into_any_element()
}

/// An answer drawn from its Markdown. `turn` keeps the ids of one answer apart from another's.
pub fn markdown(turn: usize, source: &str, cx: &App) -> AnyElement {
    let ink = Ink::of(cx);
    let blocks = parse(source);
    let last = blocks.len().saturating_sub(1);
    let mut column = div().flex().flex_col().w_full().text_color(ink.ink).text_size(px(13.)).line_height(px(21.125));
    for (n, block) in blocks.iter().enumerate() {
        let id = ("md", turn * 1000 + n);
        // Space under a block, except the last one.
        let below = |gap: f32| if n == last { px(0.) } else { px(gap) };
        let first = n == 0;
        column = column.child(match block {
            Block::Paragraph(text) => div().flex().flex_col().w_full().mb(below(8.)).child(rich(id, text, &ink)).into_any_element(),
            Block::Heading(level, text) => {
                let (size, weight, above, under) = match level {
                    1 => (15., FontWeight::BOLD, 12., 6.),
                    2 => (14., FontWeight::BOLD, 12., 6.),
                    _ => (13.5, FontWeight::SEMIBOLD, 10., 4.),
                };
                div().flex().flex_col().w_full().mt(px(if first { 0. } else { above })).mb(px(under)).text_size(px(size)).line_height(px(size * 1.625)).font_weight(weight).child(rich(id, text, &ink)).into_any_element()
            }
            Block::List(items) => {
                let mut list = div().flex().flex_col().w_full().mb(below(8.)).gap(px(4.));
                let mut counters: Vec<u64> = Vec::new();
                for (k, (depth, number, text)) in items.iter().enumerate() {
                    counters.resize(depth + 1, 0);
                    let mark = match number {
                        Some(start) => {
                            counters[*depth] = if counters[*depth] == 0 { *start } else { counters[*depth] + 1 };
                            format!("{}.", counters[*depth])
                        }
                        None => "•".to_string(),
                    };
                    list = list.child(
                        div()
                            .flex()
                            .w_full()
                            .pl(px(*depth as f32 * 16.))
                            .child(div().flex_none().w(px(if number.is_some() { 22. } else { 16. })).text_color(ink.ink2).child(SharedString::from(mark)))
                            .child(div().flex().flex_col().flex_1().min_w_0().child(rich(("md-item", turn * 100_000 + n * 100 + k), text, &ink))),
                    );
                }
                list.into_any_element()
            }
            Block::Quote(text) => div().flex().w_full().mb(below(8.)).child(div().flex_none().w(px(2.)).bg(ink.line)).child(div().flex().flex_col().flex_1().min_w_0().pl(px(12.)).text_color(ink.ink2).child(rich(id, text, &ink))).into_any_element(),
            Block::Code { language, code } => code_block(id, language, code, &ink),
            Block::Rule => div().w_full().my(px(12.)).h(px(1.)).bg(ink.line).into_any_element(),
            Block::Table { head, rows } => {
                let row = |cells: &[Rich], header: bool, r: usize| {
                    let mut line = div().flex().w_full().border_b_1().border_color(ink.line);
                    for (c, cell) in cells.iter().enumerate() {
                        line = line.child(div().flex().flex_col().flex_1().min_w_0().px(px(8.)).py(px(4.)).when(header, |d| d.text_color(ink.ink2)).child(rich(("md-cell", turn * 1_000_000 + n * 10_000 + r * 50 + c), cell, &ink)));
                    }
                    line
                };
                let mut table = div().flex().flex_col().w_full().mb(below(8.)).child(row(head, true, 0));
                for (r, cells) in rows.iter().enumerate() {
                    table = table.child(row(cells, false, r + 1));
                }
                table.into_any_element()
            }
        });
    }
    column.into_any_element()
}

/// An answer as plain text, for the clipboard: the Markdown without its marks.
pub fn plain(source: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for block in parse(source) {
        out.push(match block {
            Block::Paragraph(t) | Block::Heading(_, t) | Block::Quote(t) => t.text,
            Block::List(items) => items.iter().map(|(depth, number, t)| format!("{}{} {}", "  ".repeat(*depth), number.map_or("-".to_string(), |n| format!("{n}.")), t.text)).collect::<Vec<_>>().join("\n"),
            Block::Code { code, .. } => code,
            Block::Table { head, rows } => std::iter::once(&head).chain(rows.iter()).map(|cells| cells.iter().map(|c| c.text.as_str()).collect::<Vec<_>>().join("\t")).collect::<Vec<_>>().join("\n"),
            Block::Rule => String::new(),
        });
    }
    out.retain(|b| !b.is_empty());
    out.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emphasis_code_and_links_are_picked_out() {
        let r = inline("Use **R3** (a `10k` pull-up) on *EN*, see [the datasheet](https://example.com/ds.pdf).");
        assert_eq!(r.text, "Use R3 (a 10k pull-up) on EN, see the datasheet.");
        assert_eq!(&r.text[r.bold[0].clone()], "R3");
        assert_eq!(&r.text[r.code[0].clone()], "10k");
        assert_eq!(&r.text[r.italic[0].clone()], "EN");
        assert_eq!((&r.text[r.links[0].0.clone()], r.links[0].1.as_str()), ("the datasheet", "https://example.com/ds.pdf"));
    }

    #[test]
    fn marks_that_are_not_emphasis_stay_as_written() {
        assert_eq!(inline("USB_DP and USB_DM, 2 * 3 = 6, a ** b").text, "USB_DP and USB_DM, 2 * 3 = 6, a ** b");
        assert_eq!(inline("net `+3V3").text, "net `+3V3");
        assert_eq!(inline("pins [1] and [2]").text, "pins [1] and [2]");
    }

    #[test]
    fn blocks_are_told_apart() {
        let blocks = parse("# Result\n\nThe rail is up.\nIt holds 3.3 V.\n\n- one\n- two\n  - nested\n\n1. first\n2. second\n\n> note\n\n---\n\n```js\nlet a = 1;\n\nbox(a);\n```\n\n| Ref | Value |\n| --- | --- |\n| R3 | 10k |\n");
        let kinds: Vec<&str> = blocks
            .iter()
            .map(|b| match b {
                Block::Paragraph(_) => "p",
                Block::Heading(..) => "h",
                Block::List(_) => "l",
                Block::Quote(_) => "q",
                Block::Code { .. } => "c",
                Block::Table { .. } => "t",
                Block::Rule => "r",
            })
            .collect();
        assert_eq!(kinds, ["h", "p", "l", "l", "q", "r", "c", "t"]);
        assert_eq!(blocks[1], Block::Paragraph(inline("The rail is up. It holds 3.3 V.")));
        let Block::List(items) = &blocks[2] else { panic!() };
        assert_eq!(items.iter().map(|(depth, _, t)| (*depth, t.text.as_str())).collect::<Vec<_>>(), [(0, "one"), (0, "two"), (1, "nested")]);
        let Block::List(numbered) = &blocks[3] else { panic!() };
        assert_eq!(numbered[1].1, Some(2));
        assert_eq!(blocks[6], Block::Code { language: "js".into(), code: "let a = 1;\n\nbox(a);".into() });
        let Block::Table { head, rows } = &blocks[7] else { panic!() };
        assert_eq!((head.len(), rows[0][1].text.as_str()), (2, "10k"));
    }

    #[test]
    fn plain_text_drops_the_marks() {
        assert_eq!(plain("**Done.** Added `R3`.\n\n- a\n- b"), "Done. Added R3.\n\n- a\n- b");
    }
}
