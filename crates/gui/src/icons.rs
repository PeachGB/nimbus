//! The SVG icons the file browser draws, embedded in the binary so the GUI needs no asset files
//! at run time. The window layer serves them to the toolkit by [`Icon::path`], through
//! [`load`].
//!
//! The folder, file and vault icons are full colour; the toolbar glyphs (grid, list, refresh,
//! chevron, eye) are drawn in black so a theme can recolour them.

/// The asset path prefix every icon lives under, so [`load`] can tell our paths from others.
pub const PREFIX: &str = "nimbus/icons/";

/// Declares [`Icon`] with one variant per `assets/icons/<name>.svg`, so adding an icon is one
/// line and its name, path and bytes can't drift apart.
macro_rules! icons {
    ($($(#[$doc:meta])* $variant:ident => $name:literal, glyph: $glyph:literal;)*) => {
        /// One of the embedded icons.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Icon {
            $($(#[$doc])* $variant,)*
        }

        impl Icon {
            /// Every icon, in declaration order.
            pub const ALL: [Icon; [$(Icon::$variant),*].len()] = [$(Icon::$variant),*];

            /// The icon's file name without extension: "folder", "eye", ...
            pub fn name(self) -> &'static str {
                match self {
                    $(Icon::$variant => $name,)*
                }
            }

            /// The asset path the toolkit asks [`load`] for: "nimbus/icons/folder.svg", ...
            pub fn path(self) -> &'static str {
                match self {
                    $(Icon::$variant => concat!("nimbus/icons/", $name, ".svg"),)*
                }
            }

            /// The embedded SVG source.
            pub fn svg(self) -> &'static [u8] {
                match self {
                    $(Icon::$variant => include_bytes!(concat!("../assets/icons/", $name, ".svg")),)*
                }
            }

            /// Whether this is a toolbar glyph, drawn in black so a theme can recolour it, rather
            /// than a full-colour icon.
            pub fn is_glyph(self) -> bool {
                match self {
                    $(Icon::$variant => $glyph,)*
                }
            }
        }
    };
}

icons! {
    /// A folder, in warm amber, for directories in the file list.
    Folder => "folder", glyph: false;
    /// A document with a folded corner, for regular files in the file list.
    File => "file", glyph: false;
    /// A cloud, for a vault in the sidebar (nimbus being a cloud).
    Vault => "vault", glyph: false;
    /// Toolbar glyph that switches the file list to the icon grid.
    Grid => "grid", glyph: true;
    /// Toolbar glyph that switches the file list to detailed rows.
    List => "list", glyph: true;
    /// Toolbar glyph that reloads the current directory.
    Refresh => "refresh", glyph: true;
    /// Right-pointing separator between breadcrumb segments.
    Chevron => "chevron", glyph: true;
    /// Toolbar glyph that toggles showing hidden files.
    Eye => "eye", glyph: true;
}

/// The bytes for an asset path the toolkit asked for, if it's one of ours.
pub fn load(path: &str) -> Option<&'static [u8]> {
    if !path.starts_with(PREFIX) {
        return None;
    }
    Icon::ALL
        .into_iter()
        .find(|icon| icon.path() == path)
        .map(Icon::svg)
}

#[cfg(test)]
#[path = "tests/icons.rs"]
mod tests;
