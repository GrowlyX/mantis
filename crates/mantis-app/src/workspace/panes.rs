//! The window's three columns as views of their own.
//!
//! GPUI redraws a view when it is notified and reuses what it drew last time when
//! it is not. With the whole window as one view, a label shimmering in the
//! conversation had the rail, the board and its checks laid out again sixty times
//! a second. Each column is a view here, so an animation or a stream of text
//! redraws only the column it is in.

use super::*;
use gpui::{AnyElement, div};

/// Which column a pane draws.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Part {
    Rail = 0,
    Conversation = 1,
    Board = 2,
}

pub(super) struct Pane {
    part: Part,
    workspace: gpui::WeakEntity<Workspace>,
}

impl Pane {
    pub(super) fn new(part: Part, workspace: &Entity<Workspace>, cx: &mut Context<Workspace>) -> Entity<Pane> {
        let weak = workspace.downgrade();
        cx.new(|cx| {
            // A change the workspace does not pin on one column is drawn by all of them.
            cx.observe(workspace, |_, _, cx| cx.notify()).detach();
            Pane { part, workspace: weak }
        })
    }
}

impl Render for Pane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (part, started) = (self.part, std::time::Instant::now());
        let drawn: Option<AnyElement> = self
            .workspace
            .update(cx, |ws, cx| {
                // Whatever the design now is, without waiting for whoever is changing it.
                ws.sync(cx);
                match part {
                    Part::Rail => ws.sidebar(window, cx).into_any_element(),
                    Part::Conversation => ws.conversation(window, cx),
                    Part::Board => ws.board_panel(window, cx),
                }
            })
            .ok();
        frame_built(started);
        drawn.unwrap_or_else(|| div().into_any_element())
    }
}
