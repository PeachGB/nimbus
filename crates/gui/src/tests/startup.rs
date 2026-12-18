use super::*;

fn args(values: &[&str]) -> Vec<OsString> {
    values.iter().map(OsString::from).collect()
}

#[test]
fn no_arguments_keeps_the_restored_session() {
    let parsed = Args::parse(args(&[]));
    assert_eq!(parsed, Args::default());
}

#[test]
fn a_single_directory_is_the_folder_to_open() {
    let parsed = Args::parse(args(&["/home/me/Documents"]));
    assert_eq!(parsed.directory, Some(PathBuf::from("/home/me/Documents")));
    assert_eq!(parsed.notice, None);
}

#[test]
fn the_first_directory_wins_and_extra_arguments_are_noted() {
    let parsed = Args::parse(args(&["/home/me/one", "/home/me/two"]));
    assert_eq!(parsed.directory, Some(PathBuf::from("/home/me/one")));
    assert!(
        parsed
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("extra arguments")),
        "{:?}",
        parsed.notice
    );
}

#[test]
fn an_empty_first_argument_means_no_directory() {
    let parsed = Args::parse(args(&["", "/home/me/two"]));
    assert_eq!(parsed, Args::default());
}

#[cfg(unix)]
#[test]
fn a_non_utf8_path_is_kept_as_an_os_path() {
    use std::os::unix::ffi::OsStringExt as _;

    let raw = vec![b'/', b't', b'm', b'p', b'/', 0xff];
    let expected = PathBuf::from(OsString::from_vec(raw.clone()));
    let parsed = Args::parse([OsString::from_vec(raw)]);
    assert_eq!(parsed.directory, Some(expected));
}
