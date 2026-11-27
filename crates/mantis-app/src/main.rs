//! Mantis: describe a board, watch it take shape, order it from PCBWay.

mod snapshot;
mod text_input;
mod theme;
mod viewport;
mod workspace;

use gpui::{App, AppContext, Application, Bounds, KeyBinding, TitlebarOptions, WindowBounds, WindowOptions, px, size};
use mantis_agent::Session;
use mantis_core::{Board, Library, blocks, route};
use std::path::PathBuf;
use workspace::{DeleteSelection, Deselect, NudgeDown, NudgeLeft, NudgeRight, NudgeUp, Quit, RotateSelection, Undo, Workspace};

/// Open the board named on the command line, or the reference design.
fn open_session() -> anyhow::Result<Session> {
    let path = match std::env::args().nth(1) {
        Some(p) => PathBuf::from(p),
        None => {
            let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
            home.join("Mantis/ESP32-C3 dev board.mantis")
        }
    };
    let board = if path.join("board.json").exists() {
        Board::load(&path)?
    } else {
        let mut b = blocks::demo_board(&Library::builtin())?;
        let r = route::autoroute(&mut b);
        b.record("mantis", "autoroute", serde_json::to_value(&r)?);
        b.save(&path)?;
        b
    };
    Ok(Session::new(board, Some(path)))
}

fn main() {
    // A CAD program runs in a child copy of this executable, which is this call.
    mantis_cad::run_worker_if_asked();
    mantis_cad::install();
    let session = match open_session() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("mantis: {e:#}");
            std::process::exit(1);
        }
    };
    Application::new().run(move |cx: &mut App| {
        text_input::bind_keys(cx);
        cx.bind_keys([KeyBinding::new("cmd-z", Undo, Some("Workspace")), KeyBinding::new("cmd-q", Quit, None)]);
        // These apply while the board view has the keyboard, not while typing in the chat.
        let stage = Some("Stage");
        cx.bind_keys([
            KeyBinding::new("backspace", DeleteSelection, stage),
            KeyBinding::new("delete", DeleteSelection, stage),
            KeyBinding::new("r", RotateSelection, stage),
            KeyBinding::new("escape", Deselect, stage),
            KeyBinding::new("left", NudgeLeft, stage),
            KeyBinding::new("right", NudgeRight, stage),
            KeyBinding::new("up", NudgeUp, stage),
            KeyBinding::new("down", NudgeDown, stage),
        ]);
        cx.on_action(|_: &Quit, cx| cx.quit());
        let bounds = Bounds::centered(None, size(px(1360.), px(860.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions { title: Some("Mantis".into()), ..Default::default() }),
            window_min_size: Some(size(px(900.), px(600.))),
            ..Default::default()
        };
        cx.open_window(options, |window, cx| {
            let view = cx.new(|cx| Workspace::new(session, window, cx));
            view.update(cx, |ws, cx| ws.focus_input(window, cx));
            view
        })
        .expect("window opens");
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}
