//! Nimbus owns its imported palettes so moving or deleting the original download cannot
//! change the appearance. The layout stores a palette name, independent of the dock tree.

use anyhow::{Context as _, Result, bail, ensure};
use gpui_component::{ThemeConfig, ThemeMode, ThemeSet, try_parse_background, try_parse_color};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use crate::layout::ThemeChoice;

const MAX_PALETTE_BYTES: u64 = 1024 * 1024;
const BUILT_INS: [(ThemeChoice, &str); 5] = [
    (ThemeChoice::System, "System"),
    (ThemeChoice::Light, "Light"),
    (ThemeChoice::Dark, "Dark"),
    (ThemeChoice::Nord, "Nord"),
    (ThemeChoice::TokyoNight, "Tokyo Night"),
];

pub(super) fn default_dir() -> PathBuf {
    nimbus_vault::config_home().join("themes")
}

#[derive(Default)]
pub(super) struct Catalog(BTreeMap<String, ThemeConfig>);

impl Catalog {
    /// Re-read the installed files on startup so a missing or damaged palette can be
    /// detected without disturbing the rest of a saved layout.
    pub(super) fn load(dir: &Path) -> Self {
        let mut catalog = Self::default();
        let mut paths: Vec<_> = fs::read_dir(dir)
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
            .collect();
        paths.sort();
        for path in paths {
            if let Ok((_, palettes)) = read(&path)
                && catalog.check_names(&palettes).is_ok()
            {
                catalog.extend(palettes);
            }
        }
        catalog
    }

    pub(super) fn choices(&self) -> impl Iterator<Item = (ThemeChoice, &str)> {
        BUILT_INS.into_iter().chain(self.0.values().map(|theme| {
            (
                ThemeChoice::Custom(theme.name.to_string()),
                theme.name.as_ref(),
            )
        }))
    }

    pub(super) fn get(&self, name: &str) -> Option<&ThemeConfig> {
        self.0.get(&name.to_lowercase())
    }

    /// Validate every palette in a file before writing any of it. A file containing several
    /// color modes is a single import, with each mode offered by name in the menu.
    pub(super) fn install(dir: &Path, source: &Path) -> Result<(Self, String)> {
        let (bytes, palettes) = read(source)?;
        fs::create_dir_all(dir).with_context(|| format!("Couldn't create {}.", dir.display()))?;
        // Two Nimbus windows can import at the same time. Hold the directory's install
        // lock from the name check through publication so exactly one gets each name.
        let lock = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.join(".install-lock"))?;
        lock.lock()?;
        let mut catalog = Self::load(dir);
        catalog.check_names(&palettes)?;
        let first = palettes[0].name.to_string();

        let mut temp = tempfile::Builder::new()
            .prefix("palette-")
            .tempfile_in(dir)?;
        temp.write_all(&bytes)?;
        temp.as_file().sync_all()?;
        let installed = temp.path().with_extension("json");
        temp.persist_noclobber(installed)?;
        catalog.extend(palettes);
        Ok((catalog, first))
    }

    fn check_names(&self, palettes: &[ThemeConfig]) -> Result<()> {
        let mut names = BTreeSet::new();
        for palette in palettes {
            let name = palette.name.to_lowercase();
            let reserved = BUILT_INS
                .iter()
                .map(|(_, label)| *label)
                .chain(["Default Light", "Default Dark"])
                .any(|label| label.eq_ignore_ascii_case(&name));
            ensure!(
                !reserved && !self.0.contains_key(&name) && names.insert(name),
                "A theme called “{}” already exists. Choose a different name in the theme file.",
                palette.name
            );
        }
        Ok(())
    }

    fn extend(&mut self, palettes: Vec<ThemeConfig>) {
        self.0.extend(
            palettes
                .into_iter()
                .map(|palette| (palette.name.to_lowercase(), palette)),
        );
    }
}

fn read(path: &Path) -> Result<(Vec<u8>, Vec<ThemeConfig>)> {
    let metadata =
        fs::metadata(path).with_context(|| format!("Couldn't open {}.", path.display()))?;
    ensure!(metadata.is_file(), "Choose a JSON theme file.");
    let file =
        fs::File::open(path).with_context(|| format!("Couldn't open {}.", path.display()))?;
    let mut bytes = Vec::new();
    file.take(MAX_PALETTE_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_PALETTE_BYTES,
        "Theme files must be at most 1 MiB."
    );
    let document: Value = serde_json::from_slice(&bytes).context("This theme isn't valid JSON.")?;
    let palettes = if let Some(raw_palettes) = document.get("themes") {
        let set: ThemeSet = serde_json::from_value(document.clone())
            .context("This file doesn't contain a gpui-component theme set.")?;
        let Some(raw_palettes) = raw_palettes.as_array() else {
            bail!("A theme set must contain a list of palettes.");
        };
        set.themes
            .into_iter()
            .zip(raw_palettes)
            .map(|(theme, raw)| validate(theme, raw))
            .collect::<Result<Vec<_>>>()?
    } else {
        let theme = serde_json::from_value(document.clone())
            .context("This file doesn't contain a gpui-component palette.")?;
        vec![validate(theme, &document)?]
    };
    ensure!(!palettes.is_empty(), "The theme set has no palettes.");
    Ok((bytes, palettes))
}

fn validate(theme: ThemeConfig, raw: &Value) -> Result<ThemeConfig> {
    let name = theme.name.trim();
    ensure!(
        !name.is_empty() && !name.chars().any(char::is_control),
        "Every palette needs a name."
    );
    let colors = raw
        .get("colors")
        .and_then(Value::as_object)
        .filter(|colors| !colors.is_empty())
        .with_context(|| format!("The “{name}” palette has no colors."))?;
    let recognized = serde_json::to_value(&theme.colors)?;
    for (key, color) in colors {
        if color.is_null() && recognized.get(key).is_some() {
            continue;
        }
        let color = color
            .as_str()
            .filter(|_| recognized.get(key).is_some_and(|value| !value.is_null()))
            .with_context(|| format!("“{key}” is not a recognized color in “{name}”."))?;
        // GPUI Kit supports gradients for background tokens. Foreground tokens are
        // solid colors, so accepting a gradient there would silently use a fallback.
        let valid = if key == "background" || key.ends_with(".background") {
            try_parse_background(color).is_ok()
        } else {
            try_parse_color(color).is_ok()
        };
        ensure!(
            valid,
            "“{color}” isn't a valid value for “{key}” in “{name}”."
        );
    }

    // The file supplies colors. Keep Nimbus's normal type, metrics and motion so users
    // can switch freely between palettes even when a file names a font they don't have.
    let mut palette = ThemeConfig::default();
    palette.name = name.to_owned().into();
    palette.mode = theme.mode;
    palette.colors = theme.colors;
    Ok(palette)
}

pub(super) fn builtin(choice: &ThemeChoice, system_mode: ThemeMode) -> Option<ThemeConfig> {
    let json = match (choice, system_mode) {
        (ThemeChoice::Dark, _) | (ThemeChoice::System, ThemeMode::Dark) => {
            include_str!("../../assets/themes/dark.json")
        }
        (ThemeChoice::Nord, _) => include_str!("../../assets/themes/nord.json"),
        (ThemeChoice::TokyoNight, _) => include_str!("../../assets/themes/tokyo-night.json"),
        _ => return None,
    };
    Some(serde_json::from_str(json).expect("bundled palette has valid JSON"))
}

#[cfg(test)]
#[path = "../tests/palette.rs"]
mod tests;
