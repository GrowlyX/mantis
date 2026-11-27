//! Mantis: describe a board, watch it take shape, order it from PCBWay.

mod assets;
mod projects;
mod snapshot;
mod transcript;
mod viewport;
mod workspace;

use gpui::{App, AppContext, Application, Bounds, KeyBinding, TitlebarOptions, WindowBounds, WindowOptions, point, px, size};
use mantis_agent::Session;
use mantis_core::{Board, Library, blocks, route};
use std::path::PathBuf;
use workspace::{DeleteSelection, Deselect, NudgeDown, NudgeLeft, NudgeRight, NudgeUp, Quit, RotateSelection, Undo, Workspace};

/// Open the project named on the command line, else the one open last time, else the most
/// recent one, else the reference design.
fn open_session() -> anyhow::Result<Session> {
    let path = match std::env::args().nth(1) {
        Some(p) => PathBuf::from(p),
        None => workspace::last_project()
            .or_else(|| projects::list(&projects::home()).into_iter().next().map(|p| p.path))
            .unwrap_or_else(|| projects::home().join("ESP32-C3 dev board.mantis")),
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
    // A snapshot run must not take the keyboard from whoever is using this Mac.
    let quiet = std::env::var_os("MANTIS_SNAPSHOT").is_some();
    Application::new().with_assets(assets::Assets).run(move |cx: &mut App| {
        // Fonts, the kit's keys and its theme. The window sets light or dark once it knows its appearance.
        mantis_ui::init(cx, mantis_ui::Mode::Dark);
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
        // A test run can ask for another size, to look at the window narrow: MANTIS_SIZE=900x600.
        let asked: Vec<f32> = std::env::var("MANTIS_SIZE").unwrap_or_default().split('x').filter_map(|v| v.parse().ok()).collect();
        let (width, height) = if asked.len() == 2 { (asked[0], asked[1]) } else { (1360., 860.) };
        let bounds = Bounds::centered(None, size(px(width), px(height)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            // No bar of its own: the window's buttons sit in the top band, beside the sidebar's
            // control and the logo.
            titlebar: Some(TitlebarOptions { title: Some("Mantis".into()), appears_transparent: true, traffic_light_position: Some(point(px(workspace::LIGHTS_X), px(workspace::LIGHTS_Y))) }),
            window_min_size: Some(size(px(900.), px(600.))),
            focus: !quiet,
            ..Default::default()
        };
        cx.open_window(options, |window, cx| {
            mantis_ui::set_mode(cx, workspace::scripted_mode().unwrap_or_else(|| mantis_ui::mode_for(window.appearance())));
            let view = cx.new(|cx| Workspace::new(session, window, cx));
            view.update(cx, |ws, cx| ws.attach_panes(cx));
            if !quiet {
                view.update(cx, |ws, cx| ws.focus_input(window, cx));
            }
            view
        })
        .expect("window opens");
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        if !quiet {
            cx.activate(true);
        }
    });
}
