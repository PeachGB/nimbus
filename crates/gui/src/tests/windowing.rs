use super::*;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

const CHILD_ENV: &str = "NIMBUS_GUI_WINDOWING_CHILD";
const MISSING_WAYLAND_DISPLAY: &str = "nimbus-test-no-such-wayland-display";
const CHILD_FAILURE_EXIT_CODE: i32 = 1;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);

const MISSING_DESKTOP_MESSAGE: &str = "Nimbus couldn't find a desktop to open its window on: neither WAYLAND_DISPLAY nor \
     DISPLAY is set. Start it from inside a graphical session.";
const CONNECTION_FAILED_PREFIX: &str = "Nimbus couldn't connect to your desktop, so it can't open a window. Check that you're \
     running it inside a graphical session. Details: ";

fn environment(wayland_display: Option<&str>, x11_display: Option<&str>) -> GraphicalEnvironment {
    GraphicalEnvironment {
        wayland_display: wayland_display.map(OsString::from),
        x11_display: x11_display.map(OsString::from),
        ..Default::default()
    }
}

#[test]
fn a_named_display_failure_mentions_the_desktop_and_the_error_details() {
    let error =
        anyhow::anyhow!("failed to connect to Wayland compositor at /run/user/1000/wayland-0");
    let message = startup_failure_message(&environment(Some("wayland-0"), None), &error);
    assert_eq!(message, format!("{CONNECTION_FAILED_PREFIX}{error:#}"));
    let x11 = startup_failure_message(&environment(None, Some(":0")), &error);
    assert_eq!(x11, format!("{CONNECTION_FAILED_PREFIX}{error:#}"));
}

#[test]
fn no_display_failure_names_the_missing_variables_without_upstream_debug_wording() {
    let error = anyhow::anyhow!(
        "the environment names no display server that WindowingModes(WAYLAND | X11) allows"
    );
    for environment in [
        environment(None, None),
        environment(Some(""), None),
        environment(None, Some("")),
        environment(Some(""), Some("")),
    ] {
        assert_eq!(
            startup_failure_message(&environment, &error),
            MISSING_DESKTOP_MESSAGE
        );
    }
}

#[test]
fn an_unreachable_wayland_socket_reports_the_connection_failure_and_exits_failure() {
    if in_child() {
        run_child_scenario();
    }
    let output = run_child(
        "an_unreachable_wayland_socket_reports_the_connection_failure_and_exits_failure",
        |command, runtime_dir| {
            command
                .env("WAYLAND_DISPLAY", MISSING_WAYLAND_DISPLAY)
                .env("DISPLAY", "")
                .env("XDG_RUNTIME_DIR", runtime_dir);
        },
    );
    assert_failed_with_message(&output, CONNECTION_FAILED_PREFIX);
}

#[test]
fn an_unreachable_x11_display_reports_the_connection_failure_and_exits_failure() {
    if in_child() {
        run_child_scenario();
    }
    let output = run_child(
        "an_unreachable_x11_display_reports_the_connection_failure_and_exits_failure",
        |command, _runtime_dir| {
            command
                .env_remove("WAYLAND_DISPLAY")
                .env("DISPLAY", ":65000");
        },
    );
    assert_failed_with_message(&output, CONNECTION_FAILED_PREFIX);
}

#[test]
fn neither_display_variable_set_reports_the_missing_desktop_and_exits_failure() {
    if in_child() {
        run_child_scenario();
    }
    let output = run_child(
        "neither_display_variable_set_reports_the_missing_desktop_and_exits_failure",
        |command, _runtime_dir| {
            command.env_remove("WAYLAND_DISPLAY").env_remove("DISPLAY");
        },
    );
    assert_failed_with_message(&output, MISSING_DESKTOP_MESSAGE);
}

fn in_child() -> bool {
    std::env::var_os(CHILD_ENV).is_some()
}

fn run_child_scenario() -> ! {
    let connected = connect_and_run(|_| panic!("must not connect"));
    std::process::exit(if connected {
        0
    } else {
        CHILD_FAILURE_EXIT_CODE
    });
}

fn run_child(test_name: &str, configure: impl FnOnce(&mut Command, &Path)) -> Output {
    let module = module_path!()
        .split_once("::")
        .map_or(module_path!(), |(_, module)| module);
    let exact_test = format!("{module}::{test_name}");
    let tempdir = tempfile::tempdir().expect("create a temporary home for the child");
    let mut command = Command::new(std::env::current_exe().expect("current test executable"));
    command
        .args(["--exact", &exact_test, "--nocapture"])
        .env(CHILD_ENV, "1")
        .env_remove("GPUI_HEADLESS")
        .env_remove("WAYLAND_SOCKET")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .env("HOME", tempdir.path())
        .env("XDG_RUNTIME_DIR", tempdir.path())
        .env("XDG_CONFIG_HOME", tempdir.path())
        .env("XDG_DATA_HOME", tempdir.path())
        .env("XDG_STATE_HOME", tempdir.path())
        .env("XDG_CACHE_HOME", tempdir.path());
    configure(&mut command, tempdir.path());
    wait_with_timeout(command, STARTUP_TIMEOUT)
}

fn wait_with_timeout(mut command: Command, timeout: Duration) -> Output {
    use std::io::Read as _;

    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn the windowing child test");
    let mut stdout = child.stdout.take().expect("child stdout is piped");
    let mut stderr = child.stderr.take().expect("child stderr is piped");
    let stdout_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout
            .read_to_end(&mut bytes)
            .expect("read the child's stdout");
        bytes
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr
            .read_to_end(&mut bytes)
            .expect("read the child's stderr");
        bytes
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait for the windowing child") {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the windowing child did not exit within {timeout:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let stdout = stdout_reader.join().expect("join stdout reader");
    let stderr = stderr_reader.join().expect("join stderr reader");
    Output {
        status,
        stdout,
        stderr,
    }
}

fn assert_failed_with_message(output: &Output, expected: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        output.status.code(),
        Some(CHILD_FAILURE_EXIT_CODE),
        "expected the child to exit with failure status\nstdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        stderr.contains(expected),
        "stderr missing {expected:?}:\n{stderr}"
    );
    assert!(
        !stderr.contains("panicked"),
        "the child panicked instead of reporting failure:\n{stderr}"
    );
}
