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
    "arc", "arrows-maximize", "arrows-minimize", "caret", "folder-plus", "gauge", "layout-sidebar-left-collapse", "layout-sidebar-left-expand", "layout-sidebar-right", "markdown", "pencil",
    "player-stop-filled", "spark",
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
