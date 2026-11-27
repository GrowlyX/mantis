//! The Files tab: the project's workspace as a tree of folders, with the file that is
//! picked shown beside it.
//!
//! Firmware lives here, under `firmware/`, along with notes and whatever a project was
//! started from. A text file can be read with its lines numbered and coloured, edited and
//! saved; anything can be opened in the app the system uses for it, and the whole
//! workspace, or one folder of it, written out to a folder on this Mac to build and flash.

use super::ui::Ink;
use super::*;
use gpui::{AnyElement, FontWeight, HighlightStyle, PathPromptOptions, SharedString, StyledText, div, px};
use mantis_ui::{Button, ButtonSize, ButtonVariant, ChatText, Empty, FONT_MONO, Icon, ScrollArea, Theme};
use std::ops::Range;

/// What is known of the file on show.
pub(super) enum Shown {
    Loading,
    Text(String),
    /// Not text: only how big it is.
    Binary(u64),
    Failed(String),
}

pub(super) struct Explorer {
    /// The folders open in the tree.
    pub open: HashSet<String>,
    /// The file on show, and what it holds.
    pub file: Option<String>,
    pub shown: Option<Shown>,
    /// The field a file is edited in, while it is.
    pub editor: Entity<Textarea>,
    pub editing: bool,
    /// The editor holds changes that have not been saved.
    pub dirty: bool,
    /// The field a new file's path is typed in, while one is being made.
    pub naming: Entity<TextInput>,
    pub creating: bool,
    /// Counts the files fetched, so an answer for one that has since been left is dropped.
    asked: u64,
    /// The firmware folder is opened the first time there is one.
    seen_firmware: bool,
}

impl Explorer {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Explorer {
        let editor = cx.new(|cx| {
            let mut input = Textarea::new("", window, cx);
            input.bare = true;
            input.min_height = px(120.);
            input
        });
        let naming = cx.new(|cx| {
            let mut input = TextInput::new("firmware/src/main.c", window, cx);
            input.bare = true;
            input
        });
        Explorer { open: HashSet::new(), file: None, shown: None, editor, editing: false, dirty: false, naming, creating: false, asked: 0, seen_firmware: false }
    }

    /// Another project is open: nothing of the last one's stays on show.
    pub fn reset(&mut self) {
        self.open.clear();
        (self.file, self.shown) = (None, None);
        (self.editing, self.dirty, self.creating, self.seen_firmware) = (false, false, false, false);
        self.asked += 1;
    }
}

/// One line of the tree: a folder or a file, how deep it is, and what it is called.
struct Node {
    path: String,
    name: String,
    depth: usize,
    folder: bool,
    size: u64,
}

/// The tree's lines in the order they are shown: each folder before what is in it, folders
/// before files, and nothing inside a closed folder.
fn tree(files: &[FileInfo], open: &HashSet<String>) -> Vec<Node> {
    let mut folders: Vec<String> = Vec::new();
    for f in files {
        let parts: Vec<&str> = f.path.split('/').collect();
        for n in 1..parts.len() {
            let dir = parts[..n].join("/");
            if !folders.contains(&dir) {
                folders.push(dir);
            }
        }
    }
    let mut entries: Vec<(String, bool, u64)> = folders.into_iter().map(|d| (d, true, 0)).chain(files.iter().map(|f| (f.path.clone(), false, f.size))).collect();
    // Within a folder, folders come first, then files, each by name.
    let sort_key = |(path, folder, _): &(String, bool, u64)| {
        let parts: Vec<&str> = path.split('/').collect();
        let mut key: Vec<(bool, String)> = parts[..parts.len() - 1].iter().map(|p| (false, p.to_lowercase())).collect();
        key.push((!folder, parts[parts.len() - 1].to_lowercase()));
        key
    };
    entries.sort_by_key(sort_key);
    entries
        .into_iter()
        .filter(|(path, ..)| {
            // Shown only if every folder above it is open.
            let parts: Vec<&str> = path.split('/').collect();
            (1..parts.len()).all(|n| open.contains(&parts[..n].join("/")))
        })
        .map(|(path, folder, size)| {
            let depth = path.matches('/').count();
            let name = path.rsplit('/').next().unwrap_or_default().to_string();
            Node { path, name, depth, folder, size }
        })
        .collect()
}

fn size_label(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} kB", bytes as f64 / 1024.)
    } else {
        format!("{:.1} MB", bytes as f64 / 1_048_576.)
    }
}

/// The icon for a file, by what its name says it is.
fn file_icon(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "c" | "h" | "cpp" | "hpp" | "cc" | "ino" | "rs" | "py" | "js" | "ts" | "s" | "ld" | "cmake" | "sh" | "json" | "toml" | "yaml" | "yml" | "ini" | "cfg" => "file-code",
        "md" | "txt" | "log" | "csv" => "file-text",
        "zip" => "file-zip",
        "png" | "jpg" | "jpeg" | "svg" => "photo",
        _ => "file",
    }
}

/// The kinds of source the colouring knows: how a comment starts, and the words it marks.
#[derive(Clone, Copy, PartialEq)]
enum Lang {
    C,
    Rust,
    Python,
    Script,
    Plain,
}

fn lang_of(path: &str) -> Lang {
    match path.rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str() {
        "c" | "h" | "cpp" | "hpp" | "cc" | "ino" | "js" | "ts" | "ld" | "s" | "json" => Lang::C,
        "rs" => Lang::Rust,
        "py" => Lang::Python,
        "toml" | "yaml" | "yml" | "ini" | "cfg" | "sh" | "cmake" | "txt" if !path.ends_with(".txt") || path.ends_with("CMakeLists.txt") => Lang::Script,
        _ => Lang::Plain,
    }
}

const C_WORDS: &[&str] = &[
    "auto",
    "bool",
    "break",
    "case",
    "char",
    "class",
    "const",
    "constexpr",
    "continue",
    "default",
    "delete",
    "do",
    "double",
    "else",
    "enum",
    "extern",
    "false",
    "float",
    "for",
    "goto",
    "if",
    "inline",
    "int",
    "long",
    "namespace",
    "new",
    "nullptr",
    "private",
    "protected",
    "public",
    "register",
    "return",
    "short",
    "signed",
    "sizeof",
    "static",
    "struct",
    "switch",
    "template",
    "this",
    "true",
    "typedef",
    "union",
    "unsigned",
    "using",
    "virtual",
    "void",
    "volatile",
    "while",
    "uint8_t",
    "uint16_t",
    "uint32_t",
    "uint64_t",
    "int8_t",
    "int16_t",
    "int32_t",
    "int64_t",
    "size_t",
    "let",
    "var",
    "function",
    "import",
    "export",
    "from",
    "async",
    "await",
];
const RUST_WORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "else", "enum", "extern", "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub", "ref",
    "return", "self", "Self", "static", "struct", "super", "trait", "true", "type", "unsafe", "use", "where", "while", "u8", "u16", "u32", "u64", "i32", "f32", "f64", "usize", "bool",
];
const PY_WORDS: &[&str] = &[
    "and", "as", "assert", "async", "await", "break", "class", "continue", "def", "del", "elif", "else", "except", "False", "finally", "for", "from", "global", "if", "import", "in", "is", "lambda",
    "None", "nonlocal", "not", "or", "pass", "raise", "return", "True", "try", "while", "with", "yield",
];

/// Where in one line the colours go: comments, strings, numbers, words of the language and,
/// in C, the preprocessor. A block comment that runs on is carried in `in_block`.
fn colour_line(line: &str, lang: Lang, in_block: &mut bool, t: &Theme) -> Vec<(Range<usize>, HighlightStyle)> {
    let comment = HighlightStyle { color: Some(t.muted_foreground), font_style: Some(gpui::FontStyle::Italic), ..Default::default() };
    let string = HighlightStyle { color: Some(t.chart[1]), ..Default::default() };
    let number = HighlightStyle { color: Some(t.chart[3]), ..Default::default() };
    let word = HighlightStyle { color: Some(t.primary), font_weight: Some(FontWeight::MEDIUM), ..Default::default() };
    let directive = HighlightStyle { color: Some(t.chart[4]), ..Default::default() };
    let mut out = Vec::new();
    if lang == Lang::Plain {
        return out;
    }
    let bytes = line.as_bytes();
    let (mut i, n) = (0, bytes.len());
    let hash_comments = matches!(lang, Lang::Python | Lang::Script);
    let words = match lang {
        Lang::C => C_WORDS,
        Lang::Rust => RUST_WORDS,
        Lang::Python => PY_WORDS,
        _ => &[],
    };
    if lang == Lang::C && line.trim_start().starts_with('#') && !*in_block {
        // `#include <stdio.h>`: the directive in its colour, and what follows it as a string.
        let start = line.len() - line.trim_start().len();
        let end = line[start..].find(|c: char| c.is_whitespace()).map_or(n, |e| start + e);
        out.push((start..end, directive));
        i = end;
    }
    while i < n {
        if *in_block {
            match line[i..].find("*/") {
                Some(e) => {
                    out.push((i..i + e + 2, comment));
                    i += e + 2;
                    *in_block = false;
                }
                None => {
                    out.push((i..n, comment));
                    return out;
                }
            }
            continue;
        }
        let c = bytes[i];
        let rest = &line[i..];
        if (!hash_comments && rest.starts_with("//")) || (hash_comments && c == b'#') {
            out.push((i..n, comment));
            return out;
        }
        if !hash_comments && rest.starts_with("/*") {
            *in_block = true;
            out.push((i..i + 2, comment));
            i += 2;
            continue;
        }
        if c == b'"' || c == b'\'' || (lang == Lang::C && c == b'<' && out.last().is_some_and(|(_, s)| *s == directive)) {
            let close = if c == b'<' { b'>' } else { c };
            let mut j = i + 1;
            while j < n && bytes[j] != close {
                j += if bytes[j] == b'\\' { 2 } else { 1 };
            }
            let end = (j + 1).min(n);
            out.push((i..end, string));
            i = end;
            continue;
        }
        if c.is_ascii_digit() && (i == 0 || !(bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_')) {
            let mut j = i;
            while j < n && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'.' || bytes[j] == b'_') {
                j += 1;
            }
            out.push((i..j, number));
            i = j;
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let mut j = i;
            while j < n && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                j += 1;
            }
            if words.contains(&&line[i..j]) {
                out.push((i..j, word));
            }
            i = j;
            continue;
        }
        // Past one character, whole: the line may hold more than ASCII.
        i += line[i..].chars().next().map_or(1, char::len_utf8);
    }
    out
}

impl Workspace {
    /// The workspace's list of files has been read again.
    pub(super) fn files_changed(&mut self, cx: &mut Context<Self>) {
        if !self.explorer.seen_firmware && self.files.iter().any(|f| f.path.starts_with("firmware/")) {
            self.explorer.seen_firmware = true;
            self.explorer.open.insert("firmware".into());
            // The firmware's own sources folder too, if it has one.
            for dir in ["firmware/src", "firmware/main"] {
                if self.files.iter().any(|f| f.path.starts_with(&format!("{dir}/"))) {
                    self.explorer.open.insert(dir.into());
                }
            }
        }
        // A file on show that has gone is put away, unless it is being edited.
        if let Some(file) = &self.explorer.file
            && !self.files.iter().any(|f| &f.path == file)
            && !self.explorer.dirty
        {
            (self.explorer.file, self.explorer.shown, self.explorer.editing) = (None, None, false);
        } else if let Some(file) = self.explorer.file.clone()
            && !self.explorer.editing
        {
            // It may have been rewritten by the agent: read it again.
            self.fetch_file(file, cx);
        }
    }

    /// Show a file of the workspace in the tree's viewer, opening the folders above it.
    pub(super) fn open_in_explorer(&mut self, path: String, cx: &mut Context<Self>) {
        let parts: Vec<&str> = path.split('/').collect();
        for n in 1..parts.len() {
            self.explorer.open.insert(parts[..n].join("/"));
        }
        if self.explorer.file.as_ref() != Some(&path) {
            (self.explorer.editing, self.explorer.dirty) = (false, false);
            self.explorer.shown = Some(Shown::Loading);
        }
        self.explorer.file = Some(path.clone());
        self.fetch_file(path, cx);
        self.touch(Column::Board, cx);
    }

    /// Read a file from the store, on another thread, into the viewer.
    fn fetch_file(&mut self, path: String, cx: &mut Context<Self>) {
        self.explorer.asked += 1;
        let (store, project, asked) = (self.store.clone(), self.project.clone(), self.explorer.asked);
        let work = cx.background_executor().spawn({
            let path = path.clone();
            async move { store.api.read_file(&project, &path) }
        });
        cx.spawn(async move |this, cx| {
            let read = work.await;
            let _ = this.update(cx, |this, cx| {
                if this.explorer.asked != asked || this.explorer.file.as_ref() != Some(&path) {
                    return;
                }
                this.explorer.shown = Some(match read {
                    // Text is what reads as UTF-8 and has no NUL in its first few kilobytes.
                    Ok(bytes) if !bytes.iter().take(8192).any(|b| *b == 0) && std::str::from_utf8(&bytes).is_ok() => Shown::Text(String::from_utf8(bytes).unwrap_or_default()),
                    Ok(bytes) => Shown::Binary(bytes.len() as u64),
                    Err(e) => Shown::Failed(format!("{e:#}")),
                });
                this.touch(Column::Board, cx);
            });
        })
        .detach();
    }

    fn begin_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Shown::Text(text)) = &self.explorer.shown else {
            return;
        };
        let text = text.clone();
        self.explorer.editor.update(cx, |input, cx| input.set_text(&text, cx));
        (self.explorer.editing, self.explorer.dirty) = (true, false);
        window.focus(&self.explorer.editor.focus_handle(cx));
        self.touch(Column::Board, cx);
    }

    /// The text in the editor changed.
    pub(super) fn edited_file(&mut self, cx: &mut Context<Self>) {
        if self.explorer.editing && !self.explorer.dirty {
            self.explorer.dirty = true;
            self.touch(Column::Board, cx);
        }
    }

    /// Keep what was edited, and go back to reading it.
    fn save_file(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.explorer.file.clone() else {
            return;
        };
        let text = self.explorer.editor.read(cx).text().to_string();
        self.explorer.shown = Some(Shown::Text(text.clone()));
        (self.explorer.editing, self.explorer.dirty) = (false, false);
        let project = self.project.clone();
        let kind = mantis_store::media_type_of(&path);
        self.store.writer.submit(Some(format!("file:{project}:{path}")), move |store| store.write_file(&project, &path, text.as_bytes(), kind).map(drop));
        self.refresh_workspace(cx);
        Toast::success("Saved").show(cx);
    }

    fn cancel_edit(&mut self, cx: &mut Context<Self>) {
        (self.explorer.editing, self.explorer.dirty) = (false, false);
        self.touch(Column::Board, cx);
    }

    fn delete_workspace_file(&mut self, path: String, cx: &mut Context<Self>) {
        let project = self.project.clone();
        self.files.retain(|f| f.path != path);
        if self.explorer.file.as_ref() == Some(&path) {
            (self.explorer.file, self.explorer.shown, self.explorer.editing, self.explorer.dirty) = (None, None, false, false);
        }
        self.store.writer.submit(None, move |store| store.delete_file(&project, &path).map(drop));
        self.refresh_workspace(cx);
    }

    /// The folder new and imported files go into: the one the file on show is in.
    fn current_folder(&self) -> String {
        self.explorer.file.as_deref().and_then(|f| f.rsplit_once('/')).map(|(dir, _)| dir.to_string()).unwrap_or_default()
    }

    fn begin_new_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let folder = self.current_folder();
        let start = if folder.is_empty() { "firmware/".to_string() } else { format!("{folder}/") };
        self.explorer.naming.update(cx, |input, cx| input.set_text(&start, cx));
        self.explorer.creating = true;
        window.focus(&self.explorer.naming.focus_handle(cx));
        self.touch(Column::Board, cx);
    }

    /// Make the file whose path was typed, empty, and open it to be written.
    pub(super) fn create_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let typed = self.explorer.naming.read(cx).text().trim().to_string();
        self.explorer.creating = false;
        let Ok(path) = mantis_store::clean_path(&typed) else {
            if !typed.is_empty() {
                Toast::error("Not a file name").description(typed).show(cx);
            }
            return;
        };
        if path.ends_with('/') || typed.ends_with('/') {
            return;
        }
        if !self.files.iter().any(|f| f.path == path) {
            let now = mantis_store::now_ms();
            self.files.push(FileInfo { path: path.clone(), size: 0, media_type: mantis_store::media_type_of(&path).into(), updated_at: now });
            let (project, file, kind) = (self.project.clone(), path.clone(), mantis_store::media_type_of(&path));
            self.store.writer.submit(None, move |store| store.write_file(&project, &file, b"", kind).map(drop));
        }
        self.open_in_explorer(path, cx);
        self.explorer.shown = Some(Shown::Text(String::new()));
        self.begin_edit(window, cx);
    }

    /// Copy files or folders from this Mac into the folder on show.
    fn import_into_workspace(&mut self, cx: &mut Context<Self>) {
        let asked = cx.prompt_for_paths(PathPromptOptions { files: true, directories: true, multiple: true, prompt: Some("Import".into()) });
        let (store, project, folder) = (self.store.clone(), self.project.clone(), self.current_folder());
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = asked.await else {
                return;
            };
            let work = cx.background_executor().spawn(async move { store.import_files(&project, &folder, &paths) });
            let (copied, failed) = work.await;
            let _ = this.update(cx, |this, cx| {
                let toast = if failed.is_empty() {
                    Toast::success(format!("Imported {copied} file{}", if copied == 1 { "" } else { "s" }))
                } else {
                    Toast::warning(format!("Imported {copied} files; {} could not be", failed.len())).description(failed.join("\n"))
                };
                toast.show(cx);
                this.refresh_workspace(cx);
            });
        })
        .detach();
    }

    /// Write the workspace, or the firmware folder when there is one, to a folder on this Mac.
    fn save_workspace_to_disk(&mut self, cx: &mut Context<Self>) {
        let asked = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some("Save here".into()) });
        let (store, project) = (self.store.clone(), self.project.clone());
        let firmware = self.files.iter().any(|f| f.path.starts_with("firmware/"));
        let paths: Vec<String> = self.files.iter().map(|f| f.path.clone()).filter(|p| !firmware || p.starts_with("firmware/")).collect();
        let name = projects::safe_title(&self.title());
        cx.spawn(async move |_, cx| {
            let Ok(Ok(Some(chosen))) = asked.await else {
                return;
            };
            let Some(dir) = chosen.into_iter().next() else {
                return;
            };
            let work = cx.background_executor().spawn(async move {
                // Into a folder named for the project, so nothing already there is mixed in with it.
                let root = dir.join(if firmware { format!("{name} firmware") } else { name });
                for path in &paths {
                    let bytes = store.api.read_file(&project, path)?;
                    let inside = if firmware { path.trim_start_matches("firmware/") } else { path.as_str() };
                    let to = root.join(inside);
                    if let Some(parent) = to.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::write(&to, bytes)?;
                }
                anyhow::Ok((root, paths.len()))
            });
            let saved = work.await;
            let _ = cx.update(|cx| match saved {
                Ok((root, n)) => {
                    let shown = root.display().to_string();
                    Toast::success(format!("Saved {n} file{}", if n == 1 { "" } else { "s" })).description(shown).show(cx);
                    cx.reveal_path(&root);
                }
                Err(e) => drop(Toast::error("Could not save the files").description(format!("{e:#}")).show(cx)),
            });
        })
        .detach();
    }

    /// The Files tab.
    pub(super) fn explorer_tab(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = Theme::of(cx);
        let ink = Ink::of(cx);
        let tools = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .px(px(12.))
            .pb(px(8.))
            .child(
                Button::new("files-new", "New file").icon_start("file-plus").variant(ButtonVariant::Ghost).size(ButtonSize::Xs).on_click(click(cx, |this, window, cx| this.begin_new_file(window, cx))),
            )
            .child(Button::new("files-import", "Import").icon_start("upload").variant(ButtonVariant::Ghost).size(ButtonSize::Xs).on_click(click(cx, |this, _, cx| this.import_into_workspace(cx))))
            .child(div().flex_1())
            .when(!self.files.is_empty(), |d| {
                let firmware = self.files.iter().any(|f| f.path.starts_with("firmware/"));
                d.child(
                    Button::new("files-save", if firmware { "Save firmware to folder" } else { "Save to folder" })
                        .icon_start("file-download")
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Xs)
                        .tooltip("Write the files out to build or flash them")
                        .on_click(click(cx, |this, _, cx| this.save_workspace_to_disk(cx))),
                )
            });

        // The tree.
        let mut rows = div().flex().flex_col().py(px(4.));
        if self.explorer.creating {
            rows = rows.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .mx(px(6.))
                    .px(px(6.))
                    .h(px(28.))
                    .rounded(px(6.))
                    .bg(ink.field)
                    .border_1()
                    .border_color(ink.ring)
                    .text_size(px(12.5))
                    .font_family(FONT_MONO)
                    .child(Icon::new("file-plus").size(px(14.)).color(ink.ink3))
                    .child(div().flex().flex_col().flex_1().min_w_0().child(self.explorer.naming.clone())),
            );
        }
        for (i, node) in tree(&self.files, &self.explorer.open).into_iter().enumerate() {
            let on = !node.folder && self.explorer.file.as_ref() == Some(&node.path);
            let open = node.folder && self.explorer.open.contains(&node.path);
            let path = node.path.clone();
            let icon = if node.folder { if open { "folder-open" } else { "folder" } } else { file_icon(&node.name) };
            let row = div()
                .id(("file-row", i))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .mx(px(6.))
                .pl(px(6. + 14. * node.depth as f32))
                .pr(px(8.))
                .h(px(26.))
                .rounded(px(6.))
                .cursor_pointer()
                .text_size(px(12.5))
                .text_color(if on { ink.ink } else { ink.ink2 })
                .when(on, |d| d.bg(ink.hover))
                .hover(|s| s.bg(ink.hover2))
                .child(div().flex().flex_none().w(px(10.)).text_color(ink.ink3).when(node.folder, |d| d.child(Icon::new(if open { "chevron-down" } else { "chevron-right" }).size(px(10.)))))
                .child(Icon::new(icon).size(px(14.)).color(if node.folder { ink.ink2 } else { ink.ink3 }))
                .child(div().flex().flex_col().flex_1().min_w_0().child(ChatText::new(node.name.clone()).truncate()))
                .when(!node.folder, |d| d.child(div().flex_none().text_size(px(11.)).text_color(ink.ink3).font_family(FONT_MONO).child(SharedString::from(size_label(node.size)))))
                .on_click(click(cx, move |this, _, cx| {
                    if node.folder {
                        if !this.explorer.open.remove(&path) {
                            this.explorer.open.insert(path.clone());
                        }
                    } else {
                        this.open_in_explorer(path.clone(), cx);
                    }
                }));
            rows = rows.child(row);
        }
        let tree_column = div().flex().flex_col().flex_none().w(px(230.)).h_full().border_r_1().border_color(ink.line).child(ScrollArea::new("files-tree").size_full().child(rows));

        let viewer = match (&self.explorer.file, &self.explorer.shown) {
            (Some(path), Some(shown)) => self.viewer(path, shown, cx),
            _ => div()
                .flex()
                .flex_col()
                .size_full()
                .items_center()
                .justify_center()
                .child(Empty::new(if self.files.is_empty() { "No files yet" } else { "No file open" }).icon(if self.files.is_empty() { "folder" } else { "file-code" }).description(
                    if self.files.is_empty() { "Firmware the agent writes goes under firmware/. Ask for it, or import a folder you have." } else { "Pick a file in the tree to read or edit it." },
                ))
                .into_any_element(),
        };
        let _ = t;
        div()
            .flex()
            .flex_col()
            .size_full()
            .child(tools)
            .child(div().flex().flex_1().min_h_0().border_t_1().border_color(ink.line).child(tree_column).child(div().flex().flex_col().flex_1().min_w_0().h_full().child(viewer)))
            .into_any_element()
    }

    /// The file on show: its path and what can be done with it, then what it holds.
    fn viewer(&self, path: &str, shown: &Shown, cx: &mut Context<Self>) -> AnyElement {
        let t = Theme::of(cx);
        let ink = Ink::of(cx);
        let editing = self.explorer.editing;
        let file = path.to_string();
        let (open_path, delete_path, ask_path) = (file.clone(), file.clone(), file.clone());
        let mut bar = div().flex().flex_none().items_center().gap(px(4.)).h(px(36.)).pl(px(12.)).pr(px(6.)).border_b_1().border_color(ink.line).child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .text_size(px(12.5))
                .font_family(FONT_MONO)
                .text_color(ink.ink2)
                .child(ChatText::new(format!("{path}{}", if self.explorer.dirty { " •" } else { "" })).truncate()),
        );
        if editing {
            bar = bar
                .child(Button::new("file-cancel", "Cancel").variant(ButtonVariant::Ghost).size(ButtonSize::Xs).on_click(click(cx, |this, _, cx| this.cancel_edit(cx))))
                .child(Button::new("file-save", "Save").size(ButtonSize::Xs).disabled(!self.explorer.dirty).on_click(click(cx, |this, _, cx| this.save_file(cx))));
        } else {
            let text = matches!(shown, Shown::Text(_));
            bar = bar
                .when(text, |d| {
                    d.child(
                        Button::icon("file-edit", "pencil").variant(ButtonVariant::Ghost).size(ButtonSize::IconXs).tooltip("Edit").on_click(click(cx, |this, window, cx| this.begin_edit(window, cx))),
                    )
                })
                .child(Button::icon("file-ask", "message-circle").variant(ButtonVariant::Ghost).size(ButtonSize::IconXs).tooltip("Ask about this file").on_click(click(cx, move |this, window, cx| {
                    let line = format!("About `{ask_path}`: ");
                    this.input.update(cx, |input, cx| input.set_text(&line, cx));
                    this.focus_input(window, cx);
                })))
                .child(
                    Button::icon("file-open", "arrow-up-right")
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::IconXs)
                        .tooltip("Open in another app")
                        .on_click(click(cx, move |this, _, cx| this.open_file(open_path.clone(), cx))),
                )
                .child(
                    Button::icon("file-delete", "trash")
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::IconXs)
                        .tooltip("Delete")
                        .on_click(click(cx, move |this, _, cx| this.delete_workspace_file(delete_path.clone(), cx))),
                );
        }

        let body = match shown {
            _ if editing => div()
                .flex()
                .flex_col()
                .size_full()
                .child(
                    ScrollArea::new(("file-edit-scroll", self.explorer.asked as usize))
                        .size_full()
                        .child(div().px(px(12.)).py(px(6.)).font_family(FONT_MONO).text_size(px(12.)).line_height(px(18.)).child(self.explorer.editor.clone())),
                )
                .into_any_element(),
            Shown::Loading => div().p(px(16.)).text_size(px(12.5)).text_color(ink.ink3).child("Reading…").into_any_element(),
            Shown::Failed(why) => div().p(px(16.)).text_size(px(12.5)).text_color(t.destructive).child(SharedString::from(why.clone())).into_any_element(),
            Shown::Binary(size) => div()
                .flex()
                .flex_col()
                .size_full()
                .items_center()
                .justify_center()
                .child(Empty::new("Not a text file").icon("file").description(format!("{}. Open it in another app to see it.", size_label(*size))))
                .into_any_element(),
            Shown::Text(text) => {
                let lang = lang_of(path);
                let mut in_block = false;
                let lines: Vec<&str> = text.split('\n').collect();
                let width = lines.len().to_string().len().max(2) as f32 * 7.5 + 12.;
                let (mut numbers, mut code) = (div().flex().flex_col().flex_none().w(px(width + 12.)).pl(px(12.)).pr(px(10.)).items_end().text_color(ink.ink3), div().flex().flex_col().flex_none());
                for (n, line) in lines.iter().enumerate().take(5000) {
                    let line = line.trim_end_matches('\r').replace('\t', "    ");
                    let marks = colour_line(&line, lang, &mut in_block, &t);
                    numbers = numbers.child(div().h(px(18.)).child(SharedString::from((n + 1).to_string())));
                    code = code.child(div().h(px(18.)).whitespace_nowrap().child(StyledText::new(SharedString::from(if line.is_empty() { " ".to_string() } else { line })).with_highlights(marks)));
                }
                let page = div().flex().py(px(8.)).pr(px(16.)).font_family(FONT_MONO).text_size(px(12.)).line_height(px(18.)).text_color(ink.ink).child(numbers).child(code);
                ScrollArea::new(("file-view", self.explorer.asked as usize)).horizontal().size_full().child(page).into_any_element()
            }
        };
        div().flex().flex_col().size_full().child(bar).child(div().flex().flex_col().flex_1().min_h_0().child(body)).into_any_element()
    }
}
