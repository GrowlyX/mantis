//! A design session: the board, the part library and an undo stack.
//!
//! The app and the agent share one `Session` behind a mutex. Every change goes
//! through it, so the view only ever has to watch `version`.

use mantis_core::check::Report;
use mantis_core::{Board, Library};
use std::path::PathBuf;
use std::sync::Arc;

pub struct Session {
    pub board: Board,
    pub lib: Library,
    /// Bumped on every change to the board.
    pub version: u64,
    pub path: Option<PathBuf>,
    /// Set while the user is dragging something.
    pub live: bool,
    /// Bumped when only wire shapes change.
    pub wire_version: u64,
    undo: Vec<Board>,
    report: Option<(u64, Report)>,
    gravity: Option<Arc<mantis_sim::Report>>,
}

impl Session {
    pub fn new(board: Board, path: Option<PathBuf>) -> Session {
        // Boards with a CAD program draw their parts through the CAD crate.
        mantis_cad::install();
        Session { board, lib: Library::builtin(), version: 1, path, live: false, wire_version: 0, undo: Vec::new(), report: None, gravity: None }
    }

    /// Run `f` as one undoable change. A failed change leaves the board untouched.
    pub fn edit<T>(&mut self, f: impl FnOnce(&mut Board, &Library) -> anyhow::Result<T>) -> anyhow::Result<T> {
        let before = self.board.clone();
        match f(&mut self.board, &self.lib) {
            Ok(v) => {
                self.undo.push(before);
                if self.undo.len() > 64 {
                    self.undo.remove(0);
                }
                self.version += 1;
                Ok(v)
            }
            Err(e) => {
                self.board = before;
                Err(e)
            }
        }
    }

    pub fn undo(&mut self) -> bool {
        match self.undo.pop() {
            Some(b) => {
                self.board = b;
                self.version += 1;
                true
            }
            None => false,
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// Change the board without an undo step, for continuous edits such as
    /// dragging. Call `edit` once first so the drag as a whole can be undone.
    pub fn touch(&mut self, f: impl FnOnce(&mut Board)) {
        f(&mut self.board);
        self.version += 1;
    }

    /// Reshape wires without touching anything else. Only `wire_version`
    /// moves, so the view redraws the wires and nothing is rebuilt or rechecked
    /// until the drag ends.
    pub fn touch_wires(&mut self, f: impl FnOnce(&mut Board)) {
        f(&mut self.board);
        self.wire_version += 1;
    }

    /// Check results for the current board, computed once per version. While
    /// `live` is set (mid-drag) the last results are reused, so the view keeps up.
    pub fn report(&mut self) -> &Report {
        if self.report.as_ref().is_none_or(|(v, _)| *v != self.version && !self.live) {
            let (report, gravity) = mantis_sim::check(&self.board);
            self.report = Some((self.version, report));
            self.gravity = gravity.map(Arc::new);
        }
        &self.report.as_ref().unwrap().1
    }

    /// The gravity test behind the fastening checks, for the current board. `None` when
    /// there is nothing that could come loose.
    pub fn gravity(&mut self) -> Option<Arc<mantis_sim::Report>> {
        self.report();
        self.gravity.clone()
    }

    pub fn save(&self) -> anyhow::Result<()> {
        match &self.path {
            Some(p) => self.board.save(p),
            None => Ok(()),
        }
    }
}
