//! The app's assets: gpui-kit's (fonts, the components' default icons) plus
//! the Lucide icons our views use that aren't among those defaults. An icon
//! missing from both renders blank, so `ICONS` lists every icon a view names
//! and a test loads each one.

use std::borrow::Cow;

use gpui_kit::assets::IconName;
use gpui_kit::{AssetSource, SharedString};

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        Link,
        KeyRound,
        ShieldCheck,
        Table2,
        SquareFunction,
        FileCode,
        Database,
        Zap,
        Lock,
        Stamp,
        ListVideo,
        CircleStop
    ]
);

/// Every icon the views use.
pub const ICONS: [IconName; 31] = [
    IconName::User,
    IconName::Network,
    IconName::Table2,
    IconName::SquareFunction,
    IconName::FileCode,
    IconName::Database,
    IconName::Eye,
    IconName::Close,
    IconName::CircleCheck,
    IconName::Search,
    IconName::Plus,
    IconName::TriangleAlert,
    IconName::Check,
    IconName::ChevronsUpDown,
    IconName::Link,
    IconName::KeyRound,
    IconName::ShieldCheck,
    IconName::Zap,
    IconName::Lock,
    IconName::Stamp,
    IconName::ListVideo,
    IconName::CircleStop,
    IconName::ArrowDown,
    IconName::ArrowUp,
    IconName::Calendar,
    IconName::ChevronLeft,
    IconName::ChevronRight,
    IconName::Copy,
    IconName::Maximize,
    IconName::PanelRight,
    IconName::Play,
];

pub struct AppAssets;

/// The app icon, as the About window shows it (`scripts/make-icon.py`).
pub const APP_ICON: &str = "icon/rust-table.png";

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> gpui_kit::Result<Option<Cow<'static, [u8]>>> {
        if path == APP_ICON {
            return Ok(Some(Cow::Borrowed(include_bytes!(
                "../../assets/icon/rust-table.png"
            ))));
        }
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> gpui_kit::Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        if APP_ICON.starts_with(path) {
            paths.push(APP_ICON.into());
        }
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_we_use_is_bundled() {
        for icon in ICONS {
            let path = icon.path();
            let bytes = AppAssets.load(&path).unwrap();
            assert!(bytes.is_some_and(|b| !b.is_empty()), "{path} isn't bundled");
        }
    }

    /// `ICONS` is kept by hand: every `IconName::…` the sources name must be
    /// in it, or the test above can't catch one rendering blank.
    #[test]
    fn every_icon_named_in_the_sources_is_listed() {
        fn walk(dir: &std::path::Path, out: &mut Vec<String>) {
            for e in std::fs::read_dir(dir).unwrap() {
                let path = e.unwrap().path();
                if path.is_dir() {
                    walk(&path, out);
                } else if path.extension().is_some_and(|x| x == "rs") {
                    out.push(std::fs::read_to_string(&path).unwrap());
                }
            }
        }
        let mut sources = Vec::new();
        walk(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut sources,
        );
        let listed: Vec<String> = ICONS.iter().map(|i| format!("{i:?}")).collect();
        let marker = ["Icon", "Name::"].concat();
        let mut named = std::collections::BTreeSet::new();
        for text in &sources {
            for (at, _) in text.match_indices(&marker) {
                let name: String = text[at + marker.len()..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric())
                    .collect();
                if name.starts_with(|c: char| c.is_ascii_uppercase()) {
                    named.insert(name);
                }
            }
        }
        assert!(named.len() > 20, "the scan found the sources' icons");
        let missing: Vec<_> = named.iter().filter(|n| !listed.contains(n)).collect();
        assert!(missing.is_empty(), "not in ICONS: {missing:?}");
    }
}
