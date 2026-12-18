//! Ask the desktop which app should open a private working copy. The session owns the copy;
//! a chooser only gets its local path and reports whether an app was launched.

use std::path::PathBuf;

use anyhow::{Result, anyhow};

pub(crate) const HAS_APP_CHOOSER: bool = cfg!(any(target_os = "linux", target_os = "windows"));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenIn {
    DefaultApp,
    ChooseApp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Launch {
    Opened,
    Cancelled,
}

impl OpenIn {
    pub(crate) async fn launch(self, path: PathBuf) -> Result<Launch> {
        match self {
            Self::DefaultApp => {
                tokio::task::spawn_blocking(move || {
                    if nimbus_core::opener::try_os_open(&path) {
                        Ok(Launch::Opened)
                    } else {
                        Err(anyhow!(
                            "There's no app on this computer set up to open this file."
                        ))
                    }
                })
                .await?
            }
            Self::ChooseApp => choose_app(path).await,
        }
    }
}

#[cfg(target_os = "linux")]
async fn choose_app(path: PathBuf) -> Result<Launch> {
    use ashpd::desktop::{ResponseError, open_uri::OpenFileRequest};

    // A sandboxed editor needs permission to write back to this copy too. `ask` shows
    // the desktop chooser even if the user already has a default app for this type.
    let file = tokio::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .await?;
    let result = OpenFileRequest::default()
        .ask(true)
        .writable(true)
        .send_file(&file)
        .await
        .and_then(|request| request.response());
    match result {
        Ok(()) => Ok(Launch::Opened),
        Err(ashpd::Error::Response(ResponseError::Cancelled)) => Ok(Launch::Cancelled),
        Err(error) => Err(error.into()),
    }
}

#[cfg(target_os = "windows")]
async fn choose_app(path: PathBuf) -> Result<Launch> {
    // A native modal can outlive the main window. Keep its thread off tokio's
    // blocking pool, which would wait for the dialog when the runtime shuts down.
    let (send, receive) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("nimbus-app-chooser".into())
        .spawn(move || {
            let _ = send.send(windows_chooser(path));
        })?;
    receive.await?
}

#[cfg(target_os = "windows")]
fn windows_chooser(path: PathBuf) -> Result<Launch> {
    use std::{os::windows::ffi::OsStrExt, ptr};
    use windows_sys::Win32::{
        Foundation::{E_ABORT, ERROR_CANCELLED},
        System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize},
        UI::Shell::{OAIF_EXEC, OPENASINFO, SHOpenWithDialog},
    };

    let file: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let info = OPENASINFO {
        pcszFile: file.as_ptr(),
        pcszClass: ptr::null(),
        oaifInFlags: OAIF_EXEC,
    };
    // SAFETY: all COM calls run on this same worker thread. The structure and
    // its NUL-terminated path live until the modal shell dialog returns.
    let result = unsafe {
        let initialized = CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32);
        if initialized < 0 {
            return Err(anyhow!(
                "Couldn't start the app chooser ({initialized:#010x})."
            ));
        }
        let result = SHOpenWithDialog(ptr::null_mut(), &info);
        CoUninitialize();
        result
    };
    const CANCELLED: i32 = (0x8007_0000 | ERROR_CANCELLED) as i32;
    match result {
        CANCELLED | E_ABORT => Ok(Launch::Cancelled),
        code if code >= 0 => Ok(Launch::Opened),
        code => Err(anyhow!("The Windows app chooser failed ({code:#010x}).")),
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
async fn choose_app(_: PathBuf) -> Result<Launch> {
    Err(anyhow!("This platform's app chooser is not supported yet."))
}
