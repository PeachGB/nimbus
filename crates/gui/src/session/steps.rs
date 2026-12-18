//! Planning and running the changes [`crate::transfer`] describes, each through one
//! nimbus-core call.

use futures::channel::mpsc::UnboundedSender;
use nimbus_core::app::{AppHandle, TransferMode, VaultRef};
use nimbus_core::progress::{Progress, TransferEvent};
use nimbus_core::queue::ConfirmedKind;
use nimbus_vault::object::Object;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as SyncMutex};
use std::time::{Duration, Instant};

use super::{Session, item_binding};
use crate::browser::{EntryKind, Location};
use crate::editing::{OpenedFile, Seen};
use crate::notice::Failure;
use crate::transfer::{Dest, Existing, FOLD_CASE, Kind, Op, Plan, Source, Step, unique_name};

/// How often byte counts are passed on to the window at most. nimbus-core reports every chunk;
/// redrawing for each would cost more than the transfer.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);

/// Progress events on their way to the window, with byte counts batched to one message per
/// [`PROGRESS_EVERY`]. Anything else (the totals, a new file) is passed on at once, after
/// whatever was batched for the file before; [`Self::flush`] passes on the rest when the step
/// ends, so the last file's bar isn't left short.
#[derive(Clone)]
pub struct ProgressBatch {
    sender: UnboundedSender<TransferEvent>,
    /// When the last byte count went out, and the bytes counted since.
    pending: Arc<SyncMutex<(Instant, u64)>>,
}

impl ProgressBatch {
    pub fn new(sender: UnboundedSender<TransferEvent>) -> Self {
        ProgressBatch {
            sender,
            pending: Arc::new(SyncMutex::new((Instant::now(), 0))),
        }
    }

    /// The [`Progress`] to hand nimbus-core.
    pub fn progress(&self) -> Progress {
        let batch = self.clone();
        Progress::new(move |event| batch.report(event))
    }

    fn report(&self, event: TransferEvent) {
        let Ok(mut pending) = self.pending.lock() else {
            return;
        };
        match event {
            TransferEvent::Bytes(n) => {
                pending.1 += n;
                if pending.0.elapsed() >= PROGRESS_EVERY {
                    Self::send_pending(&self.sender, &mut pending);
                }
            }
            other => {
                Self::send_pending(&self.sender, &mut pending);
                let _ = self.sender.unbounded_send(other);
            }
        }
    }

    /// Passes on the bytes still batched.
    pub fn flush(&self) {
        if let Ok(mut pending) = self.pending.lock() {
            Self::send_pending(&self.sender, &mut pending);
        }
    }

    fn send_pending(sender: &UnboundedSender<TransferEvent>, pending: &mut (Instant, u64)) {
        if pending.1 > 0 {
            let _ = sender.unbounded_send(TransferEvent::Bytes(pending.1));
        }
        *pending = (Instant::now(), 0);
    }
}

/// Most steps only change a listing. Saving an edited copy also returns the version that
/// received its contents so the watcher can follow that vault object from now on.
#[derive(Debug)]
pub enum StepOutput {
    Done,
    EditSaved { baseline: Box<Object>, seen: Seen },
}

impl Session {
    /// Plans a transfer of `sources` to `dest` against what `dest` holds now. Vault items and
    /// destinations must already carry the registration they were listed against: an unbound
    /// one is refused instead of being bound by name to whatever registration now owns it.
    pub async fn plan(self, kind: Kind, sources: Vec<Source>, dest: Dest) -> Result<Plan, Failure> {
        let app = self.app();
        let dest = match dest {
            Dest::Vault(location) => {
                location_binding(&location).map_err(|e| Failure::plain(e.to_string()))?;
                Dest::Vault(location)
            }
            Dest::Local(path) => Dest::Local(path),
        };
        let mut bound = Vec::with_capacity(sources.len());
        for source in sources {
            bound.push(match source {
                Source::Vault(item) => {
                    item_binding(&item).map_err(|e| Failure::plain(e.to_string()))?;
                    Source::Vault(item)
                }
                local => local,
            });
        }
        let existing = self.existing(&app, &dest).await?;
        Ok(Plan::new(kind, bound, dest, existing))
    }

    /// Plans uploading the files and folders at `paths` into `dest`. A path that went away
    /// doesn't prevent uploading the rest of the batch, and the user sees which one to retry.
    pub async fn plan_upload(self, paths: Vec<PathBuf>, dest: Location) -> Result<Plan, Failure> {
        let mut sources = Vec::with_capacity(paths.len());
        let mut failures = Vec::new();
        for path in paths {
            match tokio::fs::metadata(&path).await {
                Ok(metadata) => sources.push(Source::Local {
                    path,
                    is_folder: metadata.is_dir(),
                }),
                Err(error) => failures.push(Failure::new(
                    format!("Couldn't read “{}” on this computer.", path.display()),
                    &error.into(),
                )),
            }
        }
        let mut plan = self.plan(Kind::Upload, sources, Dest::Vault(dest)).await?;
        plan.preparation_failures = failures;
        Ok(plan)
    }

    /// What's in `dest` now, for the plan's clash checks.
    async fn existing(&self, app: &AppHandle, dest: &Dest) -> Result<Vec<Existing>, Failure> {
        match dest {
            Dest::Vault(location) => {
                let Some(binding) = location.binding.as_ref() else {
                    return Err(Failure::plain("Open a vault first."));
                };
                let objects = app.list_at(binding, &location.path).await.map_err(|e| {
                    Failure::operation("Couldn't look inside the destination folder.", &e)
                })?;
                Ok(objects
                    .iter()
                    .map(|o| Existing {
                        name: o.get_name(),
                        is_folder: !matches!(o, nimbus_vault::object::Object::Leaf { .. }),
                    })
                    .collect())
            }
            Dest::Local(dir) => {
                let failed = |e: std::io::Error| {
                    Failure::new(
                        format!("Couldn't look inside “{}” on this computer.", dir.display()),
                        &e.into(),
                    )
                };
                let mut entries = tokio::fs::read_dir(dir).await.map_err(failed)?;
                let mut existing = Vec::new();
                while let Some(entry) = entries.next_entry().await.map_err(failed)? {
                    let kind = entry.file_type().await.map_err(failed)?;
                    let is_folder = kind.is_dir()
                        || kind.is_symlink()
                            && tokio::fs::metadata(entry.path())
                                .await
                                .is_ok_and(|target| target.is_dir());
                    existing.push(Existing {
                        name: entry.file_name().to_string_lossy().into_owned(),
                        is_folder,
                    });
                }
                Ok(existing)
            }
        }
    }

    /// Reserves a sibling name for Keep Both. The original name stays reserved even if the
    /// original was deleted since the conflict appeared. An opened copy whose item has no
    /// captured registration is refused instead of being bound by name to a replacement.
    pub async fn plan_keep_edit(self, file: OpenedFile) -> Result<Step, Failure> {
        let app = self.app();
        item_binding(&file.item).map_err(|e| Failure::plain(e.to_string()))?;
        let dest = file.item.parent();
        let existing = self.existing(&app, &Dest::Vault(dest.clone())).await?;
        let names = existing
            .iter()
            .map(|entry| entry.name.as_str())
            .collect::<Vec<_>>();
        Ok(Step {
            name: unique_name(&file.item.name, &names, FOLD_CASE),
            force: false,
            op: Op::KeepEdit {
                local: file.path,
                dest,
            },
        })
    }

    /// Runs one step, reporting transfer progress to `batch`, flushed once the step ends.
    /// Runs through the lock-free [`Session::app`] handle, so navigation in a tab never waits
    /// behind a transfer step (steps are still serialised per user by the core handle).
    pub async fn run(self, step: Step, batch: ProgressBatch) -> Result<StepOutput, Failure> {
        let progress = batch.progress();
        let app = self.app();
        let result = run_step(&app, &step, &progress).await;
        batch.flush();
        result.map_err(|e| Failure::operation(failed(&step), &e))
    }
}

async fn run_step(app: &AppHandle, step: &Step, progress: &Progress) -> anyhow::Result<StepOutput> {
    let Step { op, name, force } = step;
    match op {
        Op::Upload { local, dest } => {
            app.upload(
                local,
                location_binding(dest)?,
                &dest.path,
                Some(name),
                *force,
                Some(progress),
            )
            .await?;
        }
        Op::Download { item, dest } => {
            app.download(
                item_binding(item)?,
                &item.path,
                dest,
                Some(name),
                *force,
                Some(progress),
            )
            .await?;
        }
        Op::Copy { item, dest } | Op::Move { item, dest } => {
            let mode = if matches!(op, Op::Move { .. }) {
                TransferMode::Move
            } else {
                TransferMode::Copy
            };
            app.transfer_to(
                (item_binding(item)?, &item.path),
                (location_binding(dest)?, &dest.path, name),
                mode,
                *force,
                Some(progress),
            )
            .await?;
        }
        Op::Delete { item } => {
            let kind = confirmed_delete_kind(item.kind)?;
            app.delete_confirmed(item_binding(item)?, &item.path, kind, Some(progress))
                .await?;
        }
        Op::Rename { item } => {
            app.rename(item_binding(item)?, &item.path, name).await?;
        }
        Op::NewFolder { dest } => {
            app.mkdir(location_binding(dest)?, &dest.path.join(name))
                .await?
        }
        Op::NewFile { dest } => {
            app.touch(location_binding(dest)?, &dest.path.join(name))
                .await?
        }
        Op::KeepEdit { local, dest, .. } => {
            let vault = location_binding(dest)?;
            let (bytes, seen) = super::open::read_copy(local).await?;
            // The other app can keep writing the original local path while the upload runs.
            // Send a snapshot and remember precisely the bytes sent, so a later write is still
            // picked up by the watcher after it switches to the new vault object.
            let snapshot = tempfile::NamedTempFile::new()?;
            tokio::fs::write(snapshot.path(), bytes).await?;
            let baseline = app
                .upload(
                    snapshot.path(),
                    vault,
                    &dest.path,
                    Some(name),
                    false,
                    Some(progress),
                )
                .await?;
            return Ok(StepOutput::EditSaved {
                baseline: Box::new(baseline),
                seen,
            });
        }
    }
    Ok(StepOutput::Done)
}

/// The kind a GUI delete was confirmed against. A vault isn't deletable from the browser, so
/// a delete step that somehow names one fails plainly instead of touching its folder.
fn confirmed_delete_kind(kind: EntryKind) -> anyhow::Result<ConfirmedKind> {
    match kind {
        EntryKind::File => Ok(ConfirmedKind::File),
        EntryKind::Folder => Ok(ConfirmedKind::Folder),
        EntryKind::Vault => Err(anyhow::anyhow!("A vault can't be deleted.")),
    }
}

/// The binding carried by a planned destination. A step must never fall back to the current
/// registration of its name: a replacement vault is refused instead.
fn location_binding(location: &Location) -> anyhow::Result<&VaultRef> {
    location
        .binding
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("Open the folder again first."))
}

/// What to say when `step` fails.
fn failed(step: &Step) -> String {
    match &step.op {
        Op::Upload { .. } => format!("Couldn't upload “{}”.", step.name),
        Op::Download { .. } => format!("Couldn't download “{}”.", step.name),
        Op::Copy { item, .. } => format!("Couldn't copy “{}”.", item.name),
        Op::Move { item, .. } => format!("Couldn't move “{}”.", item.name),
        Op::Delete { item } => format!("Couldn't delete “{}”.", item.name),
        Op::Rename { item } => format!("Couldn't rename “{}”.", item.name),
        Op::NewFolder { .. } => format!("Couldn't create the folder “{}”.", step.name),
        Op::NewFile { .. } => format!("Couldn't create the file “{}”.", step.name),
        Op::KeepEdit { .. } => format!("Couldn't save your edit as “{}”.", step.name),
    }
}

#[cfg(test)]
#[path = "../tests/steps.rs"]
mod tests;
