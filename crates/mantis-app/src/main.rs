//! Mantis: describe a board, watch it take shape, order it from PCBWay.

mod assets;
mod projects;
mod snapshot;
mod store;
mod transcript;
mod viewport;
mod workspace;

use gpui::{App, AppContext, Application, Bounds, KeyBinding, TitlebarOptions, WindowBounds, WindowOptions, point, px, size};
use mantis_core::{Board, Library, blocks, route};
use mantis_store::NewProject;
use std::path::PathBuf;
use store::Store;
use workspace::{DeleteSelection, Deselect, First, NudgeDown, NudgeLeft, NudgeRight, NudgeUp, Quit, RotateSelection, Undo, Workspace};

/// Connect to the store and pick the project to open: the folder named on the command line,
/// else the one open last time, else the most recent, else the reference design. Then its
/// conversation that was open last time, else its most recent.
fn open_first(store: &Store) -> anyhow::Result<First> {
    // Projects made by builds that kept them as folders are brought in, once each.
    store.import_folders(&projects::home());
    let named = std::env::args().nth(1).map(PathBuf::from);
    let project = match named {
        Some(folder) => {
            if !folder.join("board.json").exists() {
                reference_board()?.save(&folder)?;
            }
            store.import_folder(&folder)?
        }
        None => {
            let all = store.api.projects()?;
            let last = workspace::last_project();
            match all.iter().find(|p| Some(&p.id) == last.as_ref()).or(all.first()) {
                Some(project) => project.clone(),
                None => store.api.create_project(&NewProject { name: "ESP32-C3 dev board".into(), board: Some(serde_json::to_value(reference_board()?)?), ..Default::default() })?,
            }
        }
    };
    let board = store.open(&project.id)?;
    let mut chats = store.api.chats(None)?;
    let last = workspace::last_chat();
    let chat = match chats.iter().find(|c| c.project == project.id && Some(&c.id) == last.as_ref()).or_else(|| chats.iter().find(|c| c.project == project.id)) {
        Some(chat) => chat.clone(),
        None => {
            let made = store.api.create_chat(&project.id, "")?;
            chats.insert(0, made.clone());
            made
        }
    };
    let turns = store.open_chat(&chat.id)?;
    Ok(First { project, board, chat, turns, projects: store.api.projects()?, chats })
}

/// The reference design, routed.
fn reference_board() -> anyhow::Result<Board> {
    let mut b = blocks::demo_board(&Library::builtin())?;
    let r = route::autoroute(&mut b);
    b.record("mantis", "autoroute", serde_json::to_value(&r)?);
    Ok(b)
}

fn main() {
    // A CAD program runs in a child copy of this executable, which is this call.
    mantis_cad::run_worker_if_asked();
    mantis_cad::install();
    let (store, first) = match Store::start().and_then(|store| Ok((store.clone(), open_first(&store)?))) {
        Ok(opened) => opened,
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
        // Nothing handed to the store is left behind when the app goes.
        let saver = store.clone();
        cx.on_action(move |_: &Quit, cx| {
            saver.writer.flush(std::time::Duration::from_secs(5));
            cx.quit();
        });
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
            let view = cx.new(|cx| Workspace::new(store.clone(), first, window, cx));
            view.update(cx, |ws, cx| ws.attach_panes(cx));
            if !quiet {
                view.update(cx, |ws, cx| ws.focus_input(window, cx));
            }
            view
        })
        .expect("window opens");
        let saver = store.clone();
        cx.on_window_closed(move |cx| {
            if cx.windows().is_empty() {
                saver.writer.flush(std::time::Duration::from_secs(5));
                cx.quit();
            }
        })
        .detach();
        if !quiet {
            cx.activate(true);
        }
    });
}
