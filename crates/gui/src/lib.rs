//! A desktop file manager for nimbus vaults, for people who'd rather not use a terminal: the
//! registered vaults down the side, browser tabs on the folders and files inside them, and the
//! panels around them (details, transfers and activity, sync) in a layout the user can rearrange,
//! as in a code editor.
//!
//! Like `nimbus-tui`, it is a frontend over `nimbus_core::App` with no vault logic of its own.
//! The window is drawn with gpui and gpui-component's docking layout; the state behind it is
//! kept in plain modules (`browser`, `transfer`, `jobs`, `dialog`, `editing`, `activity`,
//! `layout`, `closing`, `sync`, `crypt_tools`) that know nothing of either and are tested on
//! their own. [`session`] is
//! every async call into nimbus-core, run on tokio through [`runtime`], never on the UI thread.
//! See `README.md` for what it does.

pub mod action;
pub mod activity;
pub mod assets;
pub mod browser;
pub mod closing;
pub mod crypt_tools;
pub mod diagnostic;
pub mod dialog;
pub mod editing;
pub mod format;
pub mod icons;
pub mod jobs;
pub mod layout;
pub mod notice;
pub mod opener;
pub mod panels;
pub mod runtime;
pub mod session;
pub mod startup;
pub mod sync;
pub mod transfer;
pub mod windowing;
pub mod workspace;

#[cfg(test)]
#[path = "tests/support.rs"]
mod support;
