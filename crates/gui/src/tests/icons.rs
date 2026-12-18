use super::*;

/// An icon's SVG source as text.
fn source(icon: Icon) -> &'static str {
    std::str::from_utf8(icon.svg()).unwrap_or_else(|_| panic!("{} is not UTF-8", icon.name()))
}

#[test]
fn every_icon_is_a_single_24px_svg_element() {
    for icon in Icon::ALL {
        let name = icon.name();
        let source = source(icon).trim();
        assert!(
            source.starts_with("<svg "),
            "{name}.svg must start with <svg"
        );
        assert!(
            source.ends_with("</svg>"),
            "{name}.svg must end with </svg>"
        );
        assert_eq!(source.matches("<svg").count(), 1, "{name}.svg");
        assert!(
            source.contains(r#"xmlns="http://www.w3.org/2000/svg""#),
            "{name}.svg lacks the SVG namespace"
        );
        assert!(
            source.contains(r#"viewBox="0 0 24 24""#),
            "{name}.svg must use a 24x24 viewBox"
        );
        assert_eq!(
            source.matches('<').count(),
            source.matches('>').count(),
            "{name}.svg has unbalanced angle brackets"
        );
    }
}

#[test]
fn toolbar_glyphs_are_drawn_in_black_only() {
    for icon in Icon::ALL.into_iter().filter(|icon| icon.is_glyph()) {
        for colour in source(icon)
            .split('"')
            .filter(|value| value.starts_with('#'))
        {
            assert_eq!(colour, "#000", "{}.svg uses {colour}", icon.name());
        }
    }
}

#[test]
fn only_the_toolbar_glyphs_are_glyphs() {
    let glyphs: Vec<&str> = Icon::ALL
        .into_iter()
        .filter(|icon| icon.is_glyph())
        .map(Icon::name)
        .collect();
    assert_eq!(glyphs, ["grid", "list", "refresh", "chevron", "eye"]);
}

#[test]
fn every_path_is_unique_and_under_the_prefix() {
    let mut paths: Vec<&str> = Icon::ALL.into_iter().map(Icon::path).collect();
    for (icon, path) in Icon::ALL.into_iter().zip(&paths) {
        assert!(path.starts_with(PREFIX), "{path}");
        assert_eq!(*path, format!("{PREFIX}{}.svg", icon.name()));
    }
    paths.sort_unstable();
    paths.dedup();
    assert_eq!(paths.len(), Icon::ALL.len(), "two icons share a path");
}

#[test]
fn every_icon_has_its_own_svg() {
    let mut sources: Vec<&[u8]> = Icon::ALL.into_iter().map(Icon::svg).collect();
    sources.sort_unstable();
    sources.dedup();
    assert_eq!(
        sources.len(),
        Icon::ALL.len(),
        "two icons share the same SVG"
    );
}

#[test]
fn load_serves_each_icon_by_its_path() {
    for icon in Icon::ALL {
        let bytes = load(icon.path()).unwrap_or_else(|| panic!("{}", icon.path()));
        assert!(std::ptr::eq(bytes, icon.svg()), "{}", icon.path());
    }
}

#[test]
fn load_ignores_paths_that_are_not_ours() {
    assert_eq!(load(""), None);
    assert_eq!(load(PREFIX), None);
    assert_eq!(load("nimbus/icons/missing.svg"), None);
    assert_eq!(load("folder.svg"), None);
    assert_eq!(load("icons/folder.svg"), None);
    assert_eq!(load("other/nimbus/icons/folder.svg"), None);
    assert_eq!(load("nimbus/icons/folder.svg.bak"), None);
}
