//! A design session: the board, the part library and an undo stack.
//!
//! The app and the agent share one `Session` behind a mutex. Every change goes
//! through it, so the view only ever has to watch `version`.
//!
//! A tool can hold that mutex for seconds (a CAD program, a route, a datasheet),
//! and the interface must not wait for it. So each change also publishes a
//! [`Snapshot`], which a reader takes without touching the session at all.

use mantis_core::check::Report;
use mantis_core::{Board, Library};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

/// Where a session's project lives in the store: what its design is saved to, and what
/// the agent's memory and workspace-file tools read and write.
#[derive(Clone)]
pub struct Place {
    pub store: Arc<dyn mantis_store::Api>,
    /// Saves go through here so that nobody waits for one.
    pub writer: mantis_store::Writer,
    pub project: String,
}

/// The design as of one change. Cheap to hold and to pass to another thread.
#[derive(Clone)]
pub struct Snapshot {
    pub board: Arc<Board>,
    pub version: u64,
    pub wire_version: u64,
}

/// Where a session's latest [`Snapshot`] is kept. Its lock is held only to swap or copy
/// two pointers, never while anything is computed.
#[derive(Clone)]
pub struct Published(Arc<Mutex<Snapshot>>);

impl Published {
    /// The design as last published.
    pub fn get(&self) -> Snapshot {
        self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone()
    }
}

pub struct Session {
    pub board: Board,
    pub lib: Library,
    /// Bumped on every change to the board.
    pub version: u64,
    pub path: Option<PathBuf>,
    /// The project in the store, when the session is of one. Saving goes there; without it,
    /// saving writes the folder at `path`.
    pub place: Option<Place>,
    /// Set while the user is dragging something.
    pub live: bool,
    /// Bumped when only wire shapes change.
    pub wire_version: u64,
    undo: Vec<Board>,
    report: Option<(u64, Report)>,
    gravity: Option<Arc<mantis_sim::Report>>,
    published: Published,
}

impl Session {
    pub fn new(board: Board, path: Option<PathBuf>) -> Session {
        // Boards with a CAD program draw their parts through the CAD crate.
        mantis_cad::install();
        let published = Published(Arc::new(Mutex::new(Snapshot { board: Arc::new(board.clone()), version: 1, wire_version: 0 })));
        Session { board, lib: Library::builtin(), version: 1, path, place: None, live: false, wire_version: 0, undo: Vec::new(), report: None, gravity: None, published }
    }

    /// Where readers that must not wait on the session find the design.
    pub fn published(&self) -> Published {
        self.published.clone()
    }

    /// Make the design as it now is the one readers see. Every method here that changes
    /// the board does this; call it after changing `board` directly.
    pub fn publish(&self) {
        let now = Snapshot { board: Arc::new(self.board.clone()), version: self.version, wire_version: self.wire_version };
        *self.published.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = now;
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
                self.publish();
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
                self.publish();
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
        self.publish();
    }

    /// Reshape wires without touching anything else. Only `wire_version`
    /// moves, so the view redraws the wires and nothing is rebuilt or rechecked
    /// until the drag ends.
    pub fn touch_wires(&mut self, f: impl FnOnce(&mut Board)) {
        f(&mut self.board);
        self.wire_version += 1;
        self.publish();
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

    /// A session of a project in the store.
    pub fn at(board: Board, place: Place) -> Session {
        let mut session = Session::new(board, None);
        session.place = Some(place);
        session
    }

    /// Keep the design as it now is. In the store this returns at once: the write is queued,
    /// and a later save of the same project replaces one still waiting.
    pub fn save(&self) -> anyhow::Result<()> {
        match (&self.place, &self.path) {
            (Some(place), _) => {
                let (board, project) = (Arc::new(self.board.clone()), place.project.clone());
                place.writer.submit(Some(format!("board:{project}")), move |store| store.put_board(&project, &serde_json::to_value(&*board)?).map(drop));
                Ok(())
            }
            (None, Some(p)) => self.board.save(p),
            (None, None) => Ok(()),
        }
    }
}
