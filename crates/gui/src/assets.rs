//! The files gpui loads by path: nimbus-gui's own icons ([`crate::icons`]) and the icons
//! gpui-component's controls draw (close buttons, menu checkmarks, chevrons). Both are embedded
//! in the binary, so the app needs no asset files at run time.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

/// nimbus-gui's icons first, then gpui-component's bundle.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match crate::icons::load(path) {
            Some(bytes) => Ok(Some(Cow::Borrowed(bytes))),
            None => gpui_kit_assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut found: Vec<SharedString> = crate::icons::Icon::ALL
            .iter()
            .map(|icon| icon.path())
            .filter(|own| own.starts_with(path))
            .map(SharedString::from)
            .collect();
        found.extend(gpui_kit_assets::Assets.list(path)?);
        Ok(found)
    }
}
