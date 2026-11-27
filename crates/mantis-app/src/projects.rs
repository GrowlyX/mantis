//! The designs on disk: every `*.mantis` folder in `~/Mantis` is a project.

use anyhow::{Context, Result, bail};
use mantis_core::Board;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// One row of the sidebar.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub path: PathBuf,
    pub title: String,
    /// When the design or its conversation last changed.
    pub modified: SystemTime,
}

/// Where projects are kept.
pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default().join("Mantis")
}

/// A project's name: its folder's, without the extension.
pub fn title_of(path: &Path) -> String {
    path.file_stem().and_then(|s| s.to_str()).unwrap_or("Untitled").to_string()
}

fn modified(path: &Path) -> Option<SystemTime> {
    let of = |name: &str| std::fs::metadata(path.join(name)).and_then(|m| m.modified()).ok();
    let board = of("board.json")?;
    Some(of("chat.json").map_or(board, |chat| chat.max(board)))
}

/// Every project in `dir`, the most recently changed first.
pub fn list(dir: &Path) -> Vec<Entry> {
    let mut found: Vec<Entry> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "mantis"))
        .filter_map(|path| Some(Entry { title: title_of(&path), modified: modified(&path)?, path }))
        .collect();
    found.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| a.title.cmp(&b.title)));
    found
}

/// A name that can be a folder's: no separators or control characters, at most 48 characters,
/// which is as much of a first message as names a project.
pub fn safe_title(text: &str) -> String {
    let flat: String = text.chars().map(|c| if c.is_control() || matches!(c, '/' | ':' | '\\') { ' ' } else { c }).collect();
    let words = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut cut: String = words.chars().take(48).collect();
    // A name that had to be cut ends on a whole word.
    if cut.len() < words.len()
        && !words[cut.len()..].starts_with(' ')
        && let Some(space) = cut.rfind(' ')
    {
        cut.truncate(space);
    }
    cut.trim().trim_matches('.').trim().to_string()
}

/// The first folder for `title` in `dir` that is not taken: `Title`, `Title 2`, `Title 3`.
fn free_path(dir: &Path, title: &str, except: Option<&Path>) -> PathBuf {
    (1..)
        .map(|n| dir.join(if n == 1 { format!("{title}.mantis") } else { format!("{title} {n}.mantis") }))
        .find(|p| !p.exists() || except == Some(p.as_path()))
        .expect("some number is free")
}

/// Start an empty project and return its folder.
pub fn create(dir: &Path, title: &str) -> Result<PathBuf> {
    let title = Some(safe_title(title)).filter(|t| !t.is_empty()).unwrap_or_else(|| "Untitled".into());
    std::fs::create_dir_all(dir)?;
    let path = free_path(dir, &title, None);
    Board::new(&title_of(&path), 50.0, 40.0).save(&path)?;
    Ok(path)
}

/// Rename a project's folder. Returns where it is now; the same path if the name did not change.
pub fn rename(path: &Path, title: &str) -> Result<PathBuf> {
    let title = safe_title(title);
    if title.is_empty() {
        bail!("A project needs a name");
    }
    if title == title_of(path) {
        return Ok(path.to_path_buf());
    }
    let dir = path.parent().context("the project has no folder")?;
    let to = free_path(dir, &title, Some(path));
    std::fs::rename(path, &to).with_context(|| format!("could not rename {}", path.display()))?;
    // The package it was exported to keeps the project's name.
    let package = |p: &Path| p.with_file_name(format!("{}-pcbway", title_of(p)));
    if package(path).is_dir() && !package(&to).exists() {
        let _ = std::fs::rename(package(path), package(&to));
    }
    Ok(to)
}

/// Move a project to the Trash.
pub fn trash(path: &Path) -> Result<()> {
    let bin = std::env::var_os("HOME").map(PathBuf::from).context("no home directory")?.join(".Trash");
    std::fs::create_dir_all(&bin)?;
    let to = free_path(&bin, &title_of(path), None);
    std::fs::rename(path, &to).with_context(|| format!("could not move {} to the Trash", path.display()))
}

/// Days since the epoch in this machine's time zone, and the date's (year, month, day).
fn local_day(at: SystemTime) -> (i64, i32, u32, u32) {
    let secs = at.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs() as libc::time_t).unwrap_or(0);
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: both pointers are to live values of the types localtime_r expects.
    unsafe { libc::localtime_r(&secs, &mut tm) };
    ((secs + tm.tm_gmtoff).div_euclid(86_400), tm.tm_year + 1900, tm.tm_mon as u32, tm.tm_mday as u32)
}

/// The heading a project is listed under: Today, Yesterday, or its date.
pub fn day_label(at: SystemTime, now: SystemTime) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let ((day, year, month, date), (today, this_year, ..)) = (local_day(at), local_day(now));
    match today - day {
        d if d <= 0 => "Today".into(),
        1 => "Yesterday".into(),
        _ if year == this_year => format!("{} {date}", MONTHS[month as usize % 12]),
        _ => format!("{} {date}, {year}", MONTHS[month as usize % 12]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("mantis-projects-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn names_are_made_safe_for_a_folder() {
        assert_eq!(safe_title("  A USB-C / LiPo charger:\n3.3 V rail  "), "A USB-C LiPo charger 3.3 V rail");
        assert_eq!(safe_title(&"word ".repeat(40)), "word word word word word word word word word");
        assert_eq!(safe_title("..."), "");
    }

    #[test]
    fn creating_twice_gives_two_projects() {
        let dir = scratch("create");
        let first = create(&dir, "Untitled").unwrap();
        let second = create(&dir, "Untitled").unwrap();
        assert_eq!((title_of(&first).as_str(), title_of(&second).as_str()), ("Untitled", "Untitled 2"));
        assert_eq!(Board::load(&second).unwrap().name, "Untitled 2");
        let titles: Vec<String> = list(&dir).into_iter().map(|e| e.title).collect();
        assert_eq!(titles.len(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn renaming_moves_the_folder_and_its_export() {
        let dir = scratch("rename");
        let path = create(&dir, "Sensor").unwrap();
        std::fs::create_dir(dir.join("Sensor-pcbway")).unwrap();
        let other = create(&dir, "Taken").unwrap();
        let moved = rename(&path, "Sensor node").unwrap();
        assert!(moved.join("board.json").exists() && !path.exists());
        assert!(dir.join("Sensor node-pcbway").is_dir());
        // A name in use gets a number rather than replacing the other project.
        assert_eq!(title_of(&rename(&moved, "Taken").unwrap()), "Taken 2");
        assert!(other.join("board.json").exists());
        assert!(rename(&other, " / ").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn days_are_named_from_today_back() {
        let now = SystemTime::now();
        assert_eq!(day_label(now, now), "Today");
        assert_eq!(day_label(now + Duration::from_secs(3600), now), "Today");
        let long_ago = day_label(now - Duration::from_secs(86_400 * 400), now);
        assert!(long_ago.contains(", "), "{long_ago}");
    }
}
