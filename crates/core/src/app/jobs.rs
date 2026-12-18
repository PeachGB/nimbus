//! Planning a mutating operation while the session still holds the vault and folder the user
//! meant, and running that resolved [`JobOperation`] on an [`AppHandle`].
//!
//! Every command method on [`App`] resolves its paths here and then runs the same operation
//! through [`AppHandle::execute_job_operation`] that a background [`crate::queue::JobQueue`]
//! runs, so the CLI, TUI and GUI cannot drift apart. Resolution happens before a job is queued:
//! navigating elsewhere afterwards can no longer retarget it, and each vault endpoint is captured
//! as a [`VaultRef`] bound to its current registration so forgetting and replacing a vault under
//! the same name refuses the job instead of applying it to the replacement.

use super::*;
use crate::queue::{ConfirmedKind, JobOperation};

/// What a successful [`JobOperation`] did, for `App`'s direct methods and the queue outcome.
pub(crate) struct OperationDone {
    /// Past-tense label shown by frontends ("copied", "moved", "created", …).
    pub verb: &'static str,
    /// The sync report for a `push`/`pull`.
    pub sync: Option<SyncReport>,
}

fn check_cancel(progress: Option<&Progress>) -> Result<()> {
    match progress {
        Some(progress) => progress.check_cancelled(),
        None => Ok(()),
    }
}

impl App {
    /// Binds `LOCAL` to its current registration, or reports the existing plain error when no
    /// local vault is configured.
    fn bind_local(&self) -> Result<VaultRef> {
        if !self.shared.contains_vault(LOCAL_VAULT_NAME) {
            return Err(anyhow!("NO LOCAL VAULT CONFIGURED"));
        }
        self.bind(LOCAL_VAULT_NAME)
    }

    /// Binds `vault`, or the session's current vault when no explicit vault was named.
    fn bind_selected_vault(&self, vault: Option<String>) -> Result<VaultRef> {
        match vault {
            Some(vault) => self.bind(&vault),
            None => {
                let vault = self
                    .current_vault
                    .as_deref()
                    .ok_or_else(|| anyhow!("NO VAULT SPECIFIED AND NO CURRENT VAULT SELECTED"))?;
                self.bind(vault)
            }
        }
    }

    /// Resolves `put`'s arguments against the session now: the local path is checked through
    /// the local-vault root, and the destination vault and folder are fixed. [`App::put`] runs
    /// the result immediately; a frontend queues it with [`crate::queue::JobQueue`].
    pub fn plan_put(
        &self,
        path: String,
        vault: Option<String>,
        dest: Option<String>,
        force: bool,
    ) -> Result<JobOperation> {
        let local = self.shared.bind_local_with_root()?;
        let local_path = Self::resolve_local_path_in(&local.root, &path)?;
        let vault = self.bind_selected_vault(vault)?;
        let dest = match dest {
            Some(dest) => Self::resolve_relative(&self.cwd_path, &dest),
            None => self.cwd_path.clone(),
        };
        Ok(JobOperation::Put {
            local: local.binding,
            local_path,
            vault,
            dest,
            force,
        })
    }

    /// Resolves `get`'s arguments against the session now, including the local-vault root
    /// boundary and the root default when no destination is given.
    pub fn plan_get(
        &self,
        path: String,
        vault: Option<String>,
        dest: Option<String>,
        force: bool,
    ) -> Result<JobOperation> {
        let vault = self.bind_selected_vault(vault)?;
        let source = Self::resolve_relative(&self.cwd_path, &path);
        let (local, dest) = match dest {
            Some(dest) => {
                let local = self.shared.bind_local_with_root()?;
                let dest = Self::resolve_local_path_in(&local.root, &dest)?;
                (local.binding, dest)
            }
            None => (self.bind_local()?, PathBuf::from("/")),
        };
        Ok(JobOperation::Get {
            vault,
            source,
            local,
            dest,
            force,
        })
    }

    /// Resolves a `mkdir` path against the session now.
    pub fn plan_mkdir(&self, path: String, vault: Option<String>) -> Result<JobOperation> {
        let (vault, path) = self.resolve_spec(&path, vault.as_deref())?;
        Ok(JobOperation::Mkdir { vault, path })
    }

    /// Resolves a `touch` path against the session now.
    pub fn plan_touch(&self, path: String, vault: Option<String>) -> Result<JobOperation> {
        let (vault, path) = self.resolve_spec(&path, vault.as_deref())?;
        Ok(JobOperation::Touch { vault, path })
    }

    /// Resolves a `rename` target against the session now.
    pub fn plan_rename(
        &self,
        path: String,
        new_name: String,
        vault: Option<String>,
    ) -> Result<JobOperation> {
        if new_name.is_empty() || new_name.contains('/') {
            return Err(anyhow!(
                "INVALID NAME '{}': a name cannot be empty or contain '/'",
                new_name
            ));
        }
        let (vault, path) = self.resolve_spec(&path, vault.as_deref())?;
        Ok(JobOperation::Rename {
            vault,
            path,
            new_name,
        })
    }

    /// Resolves a `delete` path against the session now. The delete does not check the
    /// object's kind against what the user saw; frontends confirming a destructive delete use
    /// [`Self::plan_confirmed_delete`] instead.
    pub fn plan_delete(
        &self,
        path: String,
        vault: Option<String>,
        force: bool,
    ) -> Result<JobOperation> {
        let (vault, path) = self.resolve_spec(&path, vault.as_deref())?;
        Ok(JobOperation::Delete {
            vault,
            path,
            force,
            expect: None,
        })
    }

    /// Resolves a delete the user confirmed on an object of kind `kind`: a folder is deleted
    /// recursively, a file only as a file, and execution refuses if the object at the path has
    /// changed kind since confirmation.
    pub fn plan_confirmed_delete(
        &self,
        path: String,
        vault: Option<String>,
        kind: ConfirmedKind,
    ) -> Result<JobOperation> {
        let (vault, path) = self.resolve_spec(&path, vault.as_deref())?;
        Ok(JobOperation::Delete {
            vault,
            path,
            force: kind == ConfirmedKind::Folder,
            expect: Some(kind),
        })
    }

    /// Resolves a `cp` against the session now: both `vault:path` specs become absolute paths
    /// in an explicit vault binding, so a later `cd`, `select` or vault replacement can't move
    /// or retarget either end.
    pub fn plan_cp(
        &self,
        name: String,
        destination: String,
        vault: Option<String>,
        force: bool,
    ) -> Result<JobOperation> {
        self.plan_transfer(name, destination, vault, false, force)
    }

    /// Resolves an `mv` against the session now; see [`Self::plan_cp`].
    pub fn plan_mv(
        &self,
        name: String,
        destination: String,
        vault: Option<String>,
        force: bool,
    ) -> Result<JobOperation> {
        self.plan_transfer(name, destination, vault, true, force)
    }

    /// Plans a copy from a source that was bound earlier (for example when a frontend yanked it)
    /// rather than resolving a source spec now. `source` must be an absolute path inside
    /// `source_vault`, as returned by path resolution at capture time; the destination spec is
    /// resolved against the session now, with no explicit fallback vault.
    ///
    /// The source binding is checked before anything else: [`App::forget_vault`] frees a vault
    /// name, so resolving the name again would let a paste act on a different vault registered
    /// under the same name. A stale binding therefore fails with the plain stale-registration
    /// error at plan time, and the queue checks the binding again before execution.
    pub fn plan_cp_from(
        &self,
        source_vault: VaultRef,
        source: PathBuf,
        destination: String,
        force: bool,
    ) -> Result<JobOperation> {
        self.shared.vault_bound(&source_vault)?;
        self.plan_transfer_bound(source_vault, source, destination, None, false, force)
    }

    /// Plans a move from a source that was bound earlier; see [`Self::plan_cp_from`].
    pub fn plan_mv_from(
        &self,
        source_vault: VaultRef,
        source: PathBuf,
        destination: String,
        force: bool,
    ) -> Result<JobOperation> {
        self.shared.vault_bound(&source_vault)?;
        self.plan_transfer_bound(source_vault, source, destination, None, true, force)
    }

    /// Shared body of the transfer planners: an already-bound source and absolute source path are
    /// paired with the destination spec resolved now, then checked for an into-itself placement
    /// before the [`JobOperation::Copy`] or [`JobOperation::Move`] is built. `fallback_vault` is
    /// the explicit vault named by the command for an unqualified destination, or `None` for a
    /// bound-source plan.
    fn plan_transfer_bound(
        &self,
        source_vault: VaultRef,
        source: PathBuf,
        destination: String,
        fallback_vault: Option<&str>,
        delete_source: bool,
        force: bool,
    ) -> Result<JobOperation> {
        let (dest_vault, dest) = self.resolve_spec(&destination, fallback_vault)?;
        if source_vault == dest_vault && dest.starts_with(&source) {
            return Err(anyhow!(
                "'{}' is inside '{}' — cannot copy or move an object into itself",
                dest.display(),
                source.display()
            ));
        }
        if delete_source {
            Ok(JobOperation::Move {
                source_vault,
                source,
                dest_vault,
                dest,
                force,
            })
        } else {
            Ok(JobOperation::Copy {
                source_vault,
                source,
                dest_vault,
                dest,
                force,
            })
        }
    }

    /// Shared body of [`Self::plan_cp`] and [`Self::plan_mv`], also used by `App::cp`/`App::mv`:
    /// binds the source spec now, then hands it to [`Self::plan_transfer_bound`] with the
    /// command's explicit vault as the fallback for an unqualified destination.
    pub(super) fn plan_transfer(
        &self,
        name: String,
        destination: String,
        vault: Option<String>,
        delete_source: bool,
        force: bool,
    ) -> Result<JobOperation> {
        let (source_vault, source) = self.resolve_spec(&name, vault.as_deref())?;
        self.plan_transfer_bound(
            source_vault,
            source,
            destination,
            vault.as_deref(),
            delete_source,
            force,
        )
    }

    /// Resolves a `push` target against the session now, capturing both the peer and `LOCAL`.
    pub fn plan_push(&self, vault: Option<String>, force: bool) -> Result<JobOperation> {
        let vault = self.bind_selected_vault(vault)?;
        let local = self.bind_local()?;
        Ok(JobOperation::Push {
            vault,
            local,
            force,
        })
    }

    /// Resolves a `pull` source against the session now, capturing both the peer and `LOCAL`.
    pub fn plan_pull(&self, vault: Option<String>, force: bool) -> Result<JobOperation> {
        let vault = self.bind_selected_vault(vault)?;
        let local = self.bind_local()?;
        Ok(JobOperation::Pull {
            vault,
            local,
            force,
        })
    }
}

impl AppHandle {
    /// Runs one operation resolved by [`App::plan_put`] and its siblings. Called by `App`'s own
    /// command methods and by the background [`crate::queue::JobQueue`]; `progress` carries
    /// progress events and cooperative cancellation.
    pub(crate) async fn execute_job_operation(
        &self,
        operation: &JobOperation,
        progress: Option<&Progress>,
    ) -> Result<OperationDone> {
        check_cancel(progress)?;
        match operation {
            JobOperation::Put {
                local,
                local_path,
                vault,
                dest,
                force,
            } => {
                self.put_resolved(local_path, local, vault, dest, *force, progress)
                    .await?;
                Ok(OperationDone {
                    verb: "put",
                    sync: None,
                })
            }
            JobOperation::Get {
                vault,
                source,
                local,
                dest,
                force,
            } => {
                self.get_resolved(vault, source, local, dest, *force, progress)
                    .await?;
                Ok(OperationDone {
                    verb: "get",
                    sync: None,
                })
            }
            JobOperation::Mkdir { vault, path } => {
                self.mkdir_with_progress(vault, path, progress).await?;
                Ok(OperationDone {
                    verb: "created",
                    sync: None,
                })
            }
            JobOperation::Touch { vault, path } => {
                self.touch_with_progress(vault, path, progress).await?;
                Ok(OperationDone {
                    verb: "created",
                    sync: None,
                })
            }
            JobOperation::Rename {
                vault,
                path,
                new_name,
            } => {
                self.rename_with_progress(vault, path, new_name, progress)
                    .await?;
                Ok(OperationDone {
                    verb: "renamed",
                    sync: None,
                })
            }
            JobOperation::Delete {
                vault,
                path,
                force,
                expect,
            } => {
                self.delete_checked(vault, path, *force, *expect, progress)
                    .await?;
                Ok(OperationDone {
                    verb: "deleted",
                    sync: None,
                })
            }
            JobOperation::Copy {
                source_vault,
                source,
                dest_vault,
                dest,
                force,
            } => {
                self.transfer_paths(
                    source_vault,
                    source,
                    dest_vault,
                    dest,
                    false,
                    *force,
                    progress,
                )
                .await?;
                Ok(OperationDone {
                    verb: "copied",
                    sync: None,
                })
            }
            JobOperation::Move {
                source_vault,
                source,
                dest_vault,
                dest,
                force,
            } => {
                self.transfer_paths(
                    source_vault,
                    source,
                    dest_vault,
                    dest,
                    true,
                    *force,
                    progress,
                )
                .await?;
                Ok(OperationDone {
                    verb: "moved",
                    sync: None,
                })
            }
            JobOperation::Push {
                vault,
                local,
                force,
            } => {
                let report = self
                    .push_vault_with_progress(vault, local, *force, progress)
                    .await?;
                Ok(OperationDone {
                    verb: "pushed",
                    sync: Some(report),
                })
            }
            JobOperation::Pull {
                vault,
                local,
                force,
            } => {
                let report = self
                    .pull_vault_with_progress(vault, local, *force, progress)
                    .await?;
                Ok(OperationDone {
                    verb: "pulled",
                    sync: Some(report),
                })
            }
        }
    }
}
