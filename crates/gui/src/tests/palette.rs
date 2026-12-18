use super::*;

fn theme(name: &str, color: &str) -> serde_json::Value {
    serde_json::json!({"name": name, "mode": "dark", "colors": {"background": color}})
}

#[test]
fn the_bundled_palettes_use_valid_gpui_color_names() {
    for json in [
        include_str!("../../assets/themes/dark.json"),
        include_str!("../../assets/themes/nord.json"),
        include_str!("../../assets/themes/tokyo-night.json"),
    ] {
        let raw = serde_json::from_str(json).unwrap();
        let config = serde_json::from_value::<ThemeConfig>(raw).unwrap();
        let raw = serde_json::from_str(json).unwrap();
        validate(config, &raw).unwrap();
    }
}

#[test]
fn system_dark_uses_the_same_palette_as_dark() {
    let dark = builtin(&ThemeChoice::Dark, ThemeMode::Light).unwrap();
    let system = builtin(&ThemeChoice::System, ThemeMode::Dark).unwrap();
    assert_eq!(
        serde_json::to_value(system).unwrap(),
        serde_json::to_value(dark).unwrap()
    );
    assert!(builtin(&ThemeChoice::System, ThemeMode::Light).is_none());
}

#[test]
fn importing_a_theme_keeps_an_owned_copy_and_checks_names_case_insensitively() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.json");
    let store = dir.path().join("themes");
    fs::write(&source, theme("Ocean", "#112233").to_string()).unwrap();
    let (_, name) = Catalog::install(&store, &source).unwrap();
    assert_eq!(name, "Ocean");

    fs::write(&source, theme("ocean", "#FFFFFF").to_string()).unwrap();
    let error = Catalog::install(&store, &source).err().unwrap();
    assert!(error.to_string().contains("already exists"));
    fs::remove_file(&source).unwrap();

    let installed = Catalog::load(&store);
    let ocean = installed.get("Ocean").unwrap();
    assert_eq!(ocean.colors.background.as_deref(), Some("#112233"));
    assert_eq!(installed.0.len(), 1);
}

#[test]
fn a_bad_palette_leaves_the_entire_theme_set_uninstalled() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.json");
    let store = dir.path().join("themes");
    let set = serde_json::json!({
        "name": "Ocean",
        "themes": [theme("Ocean Light", "#FFFFFF"), theme("Ocean Dark", "blueish")]
    });
    fs::write(&source, set.to_string()).unwrap();
    let error = Catalog::install(&store, &source).err().unwrap();
    assert!(error.to_string().contains("blueish"));
    assert!(!store.exists());
}

#[test]
fn a_custom_palette_cannot_take_a_built_in_name() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.json");
    fs::write(&source, theme("Nord", "#FFFFFF").to_string()).unwrap();
    let error = Catalog::install(&dir.path().join("themes"), &source)
        .err()
        .unwrap();
    assert!(error.to_string().contains("already exists"));
}

#[test]
fn simultaneous_imports_cannot_install_two_palettes_with_the_same_name() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("source.json");
    let store = dir.path().join("themes");
    fs::write(&source, theme("Ocean", "#112233").to_string()).unwrap();
    let results = std::thread::scope(|scope| {
        let first = scope.spawn(|| Catalog::install(&store, &source));
        let second = scope.spawn(|| Catalog::install(&store, &source));
        [first.join().unwrap(), second.join().unwrap()]
    });
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    let error = results.into_iter().find_map(Result::err).unwrap();
    assert!(error.to_string().contains("already exists"));
}
