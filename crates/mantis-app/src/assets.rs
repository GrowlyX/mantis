//! The app's own icons, in front of the design kit's.

use gpui::{AssetSource, SharedString};
use std::borrow::Cow;

macro_rules! icons {
    ($($name:literal),* $(,)?) => {
        const ICONS: &[(&str, &[u8])] = &[
            $((concat!("icons/", $name, ".svg"), include_bytes!(concat!("../assets/icons/", $name, ".svg")))),*
        ];
    };
}

// Tabler Icons (MIT), and three marks drawn as the conversation draws them: the
// spark beside a stretch of thinking, its chevron, and the arc of a running call.
icons![
    "arc",
    "arrows-maximize",
    "arrows-minimize",
    "caret",
    "folder-plus",
    "gauge",
    "layout-sidebar-left-collapse",
    "layout-sidebar-left-expand",
    "layout-sidebar-right",
    "markdown",
    "pencil",
    "player-stop-filled",
    // The model picker: each provider's mark, from T3 Code.
    "provider-anthropic",
    "provider-claude",
    "provider-muse",
    "provider-openai",
    "star",
    "star-filled",
    "spark",
    // The design browser: one for each kind of feature, joint and part of the tree.
    "arrow-bar-to-right",
    "arrows-horizontal",
    "arrows-move",
    "axis-x",
    "border-corners",
    "border-radius",
    "box",
    "box-multiple",
    "chart-dots-3",
    "circle-dashed",
    "circle-dot",
    "circle-x",
    "circles-relation",
    "components",
    "cone",
    "cube-plus",
    "cylinder",
    "eye",
    "eye-off",
    "fold",
    "git-commit",
    "hierarchy-2",
    "history",
    "infinity",
    "link",
    "math-function",
    "rotate",
    "rotate-360",
    "ruler-2",
    "settings",
    "spiral",
    "square-toggle",
    "timeline",
    "variable",
    "vector-bezier-2",
    "wave-sine",
    // Projects and their chats in the sidebar, and what a project can be marked with.
    "message-circle",
    "message-plus",
    "edit",
    "palette",
    "antenna",
    "battery-charging",
    "bulb",
    "camera",
    "car",
    "device-desktop",
    "device-gamepad-2",
    "device-watch",
    "drone",
    "heart-rate-monitor",
    "home",
    "keyboard",
    "microphone",
    "music",
    "plant",
    "plug-connected",
    "radar",
    "robot",
    "rocket",
    "temperature",
    "tool",
    "wifi",
    // The workspace's files.
    "file",
    "file-download",
    "file-plus",
    "folder",
    "folder-open",
    "folder-up",
    "upload",
];

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<Cow<'static, [u8]>>> {
        match ICONS.iter().find(|(p, _)| *p == path) {
            Some((_, bytes)) => Ok(Some(Cow::Borrowed(*bytes))),
            None => mantis_ui::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        let mut all: Vec<SharedString> = ICONS.iter().filter(|(p, _)| p.starts_with(path)).map(|(p, _)| SharedString::from(*p)).collect();
        all.extend(mantis_ui::Assets.list(path)?);
        Ok(all)
    }
}
