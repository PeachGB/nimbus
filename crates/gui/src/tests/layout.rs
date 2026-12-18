use super::*;

/// A dock dump as gpui-component writes it: one browser tab in the centre, vaults on the left.
const DOCK: &str = r#"{"version":1,"center":{"panel_name":"StackPanel","children":[{"panel_name":"TabPanel","children":[{"panel_name":"BrowserTab","children":[],"info":{"panel":{"vault":"docs","path":"/a/b","list":true,"show_hidden":false}}}],"info":{"tabs":{"active_index":0}}}],"info":{"stack":{"sizes":[100.0],"axis":0}}},"left_dock":{"panel":{"panel_name":"TabPanel","children":[{"panel_name":"VaultsPanel","children":[],"info":{"panel":null}}],"info":{"tabs":{"active_index":0}}},"placement":"left","size":220.0,"open":true}}"#;

fn file_json(version: usize, theme: &str) -> String {
    format!(r#"{{"version":{version},"theme":"{theme}","dock":{DOCK}}}"#)
}

#[test]
fn a_good_file_is_read_back() {
    let Loaded::Layout(file) = parse(&file_json(VERSION, "dark")) else {
        panic!("should parse");
    };
    assert_eq!(file.version, VERSION);
    assert_eq!(file.theme, ThemeChoice::Dark);
    let json = serde_json::to_string(&file.dock).unwrap();
    assert!(
        json.contains("BrowserTab") && json.contains("VaultsPanel"),
        "{json}"
    );
}

#[test]
fn a_file_without_a_theme_follows_the_system() {
    let text = format!(r#"{{"version":{VERSION},"dock":{DOCK}}}"#);
    let Loaded::Layout(file) = parse(&text) else {
        panic!("should parse");
    };
    assert_eq!(file.theme, ThemeChoice::System);
}

#[test]
fn a_damaged_file_falls_back_with_a_plain_reason() {
    for text in [
        "",
        "not json",
        "{\"version\": 1",
        r#"{"version":1,"dock":{"center":"nonsense"}}"#,
        r#"{"version":1}"#,
        "[1,2,3]",
    ] {
        let Loaded::Unusable(reason) = parse(text) else {
            panic!("{text:?} should be unusable");
        };
        assert_eq!(
            reason, "The saved window layout was damaged, so the default layout is back.",
            "{text:?}"
        );
    }
}

#[test]
fn a_file_from_another_version_says_so() {
    for text in [
        file_json(VERSION + 1, "light"),
        file_json(0, "light"),
        r#"{"dock":{"center":"whatever shape a future version uses"}}"#.to_string(),
    ] {
        let Loaded::Unusable(reason) = parse(&text) else {
            panic!("{text} should be unusable");
        };
        assert!(reason.contains("different version"), "{reason}");
    }
}

#[test]
fn a_missing_file_is_the_first_run_not_an_error() {
    let dir = tempfile::tempdir().unwrap();
    assert!(matches!(read(&dir.path().join(FILE_NAME)), Loaded::Missing));
}

#[test]
fn an_unreadable_file_falls_back_too() {
    let dir = tempfile::tempdir().unwrap();
    // A directory where the file should be: reading it fails, but not with NotFound.
    let path = dir.path().join(FILE_NAME);
    std::fs::create_dir(&path).unwrap();
    let Loaded::Unusable(reason) = read(&path) else {
        panic!("should be unusable");
    };
    assert!(reason.contains("couldn't be read"), "{reason}");
}

#[test]
fn write_then_read_round_trips_and_creates_the_directory() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state").join("nimbus").join(FILE_NAME);
    let Loaded::Layout(file) = parse(&file_json(VERSION, "light")) else {
        panic!("should parse");
    };
    write(&path, &file).unwrap();
    let Loaded::Layout(back) = read(&path) else {
        panic!("should read back");
    };
    assert_eq!(back.theme, ThemeChoice::Light);
    assert_eq!(
        serde_json::to_string(&back.dock).unwrap(),
        serde_json::to_string(&file.dock).unwrap()
    );
    // Only the file itself is left: the temporary one was renamed over it.
    let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, [std::ffi::OsString::from(FILE_NAME)]);
}

#[test]
fn the_layout_file_sits_next_to_the_session_file() {
    if let (Some(layout), Ok(session)) = (path(), nimbus_core::app::App::session_file()) {
        assert_eq!(layout.parent(), session.parent());
        assert!(layout.ends_with(FILE_NAME));
    }
}

#[test]
fn a_tab_state_round_trips_its_location_and_view() {
    let location = Location::vault_root("docs").child("a").child("b");
    let state = TabState::new(&location, ViewMode::List, true);
    let back = TabState::from_value(&state.to_value()).unwrap();
    assert_eq!(back, state);
    assert_eq!(back.location(), location);
    assert_eq!(back.view_mode(), ViewMode::List);
    assert!(back.show_hidden);

    let home = TabState::new(&Location::home(), ViewMode::Grid, false);
    assert_eq!(home.location(), Location::home());
    assert_eq!(home.view_mode(), ViewMode::Grid);
}

#[test]
fn a_hand_edited_tab_state_lands_somewhere_safe() {
    let relative = TabState {
        vault: Some("docs".into()),
        path: "a/b".into(),
        list: false,
        show_hidden: false,
    };
    assert_eq!(relative.location(), Location::vault_root("docs"));
    let stray_path = TabState {
        vault: None,
        path: "/somewhere".into(),
        list: false,
        show_hidden: false,
    };
    assert_eq!(stray_path.location(), Location::home());
    assert_eq!(TabState::from_value(&serde_json::Value::Null), None);
    assert_eq!(TabState::from_value(&serde_json::json!({"vault": 3})), None);
}

#[test]
fn structurally_valid_json_with_an_unusable_dock_restores_the_default() {
    let file = file_json(VERSION, "dark");
    for (from, to) in [
        ("BrowserTab", "MissingPanel"),
        ("VaultsPanel", "StackPanel"),
        (r#""active_index":0"#, r#""active_index":9"#),
        (r#""axis":0"#, r#""axis":42"#),
        (r#""sizes":[100.0]"#, r#""sizes":[]"#),
        (r#""placement":"left""#, r#""placement":"right""#),
        (r#""path":"/a/b""#, r#""path":false"#),
        ("220.0", "-220.0"),
    ] {
        assert!(
            matches!(parse(&file.replace(from, to)), Loaded::Unusable(_)),
            "{to}"
        );
    }
}

#[test]
fn a_tab_group_can_be_saved_with_every_panel_closed() {
    let file = file_json(VERSION, "system");
    let empty = file.replace(
        r#"{"panel_name":"VaultsPanel","children":[],"info":{"panel":null}}"#,
        "",
    );
    assert!(matches!(parse(&empty), Loaded::Layout(_)));
}
