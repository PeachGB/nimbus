//! The shared, lock-free vault surface behind [`App`] and its cloneable [`AppHandle`].
//!
//! [`App`] owns one user's session: the vault registry, the current vault and folder, and the
//! session file. Most things a frontend does to a vault — listing, previewing, opening, copying,
//! uploading, deleting — depend only on the opened vaults and the local-vault roots, not on where
//! the session currently is. Keeping those behind a separate [`AppHandle`] lets a frontend do
//! them without taking the session's single lock, so browsing in one tab does not wait behind a
//! transfer running in another. Mutating calls on a handle are serialised among themselves per
//! App — one write gate is shared by the `App` and every handle it made — while reads never
//! wait for the gate.
//!
//! The handle is cheap to clone and points at the same vaults as the [`App`] that made it.
//! Registry changes made through [`App`] (adding or forgetting a vault) are visible to every
//! handle it handed out.
//!
//! Each opened vault also carries a registration id, unique for the lifetime of this [`Shared`]
//! and reissued whenever a vault is inserted under a name. A [`VaultRef`] captures a name and
//! that id when an operation is planned; [`Shared::vault_bound`] resolves it only while the
//! registration is still the same one. Forgetting a vault and registering a different one under
//! the same name therefore makes older plans fail as stale instead of acting on the replacement.

use super::*;
use crate::queue::ConfirmedKind;
use std::{
    fmt,
    sync::{
        RwLock, RwLockReadGuard,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::sync::Mutex as AsyncMutex;

/// Hidden marker inside a [`StaleRegistration`] error so [`is_stale_registration`] can tell the
/// refusal apart from ordinary lookup failures.
#[derive(Debug)]
struct StaleRegistration {
    name: String,
}

impl fmt::Display for StaleRegistration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "vault '{}' was forgotten or replaced after this was planned — nothing was changed",
            self.name
        )
    }
}

impl std::error::Error for StaleRegistration {}

/// Whether `error` is the refusal returned when an operation's captured [`VaultRef`] no longer
/// matches the vault currently registered under that name.
///
/// A frontend can use this to distinguish "the vault was forgotten or replaced since planning"
/// from a vault that has gone missing for some other reason, though the error text is already
/// plain-language enough to show directly.
pub fn is_stale_registration(error: &anyhow::Error) -> bool {
    error.downcast_ref::<StaleRegistration>().is_some()
}

/// The vault name whose registration went stale, when `error` is the refusal returned for a
/// stale [`VaultRef`]. Frontends should use this instead of parsing the Display message, since
/// vault names may themselves contain quotes or apostrophes.
pub fn stale_registration_name(error: &anyhow::Error) -> Option<&str> {
    error
        .downcast_ref::<StaleRegistration>()
        .map(|stale| stale.name.as_str())
}

/// Opaque identity for one registration of a vault name. A fresh id is issued every time a
/// vault is inserted, so forgetting and re-registering the same name (or reloading an existing
/// registration) never revives bindings captured against the old one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RegistrationId(u64);

/// A binding to the vault registration an operation was planned against.
///
/// Operations capture a [`VaultRef`] for each vault endpoint rather than a bare name. Names can
/// be reused after [`App::forget_vault`], so resolving a name at run time could silently act on
/// a different vault; resolving this binding instead fails plainly if the registration is no
/// longer the one that was planned against. Frontends get bindings from [`App::bind`] or
/// [`AppHandle::bind`], and plans from `App::plan_*` already carry them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultRef {
    name: String,
    registration: RegistrationId,
}

impl VaultRef {
    /// The vault name this binding was captured for, for messages and display.
    pub fn name(&self) -> &str {
        &self.name
    }
}

/// Cloneable access to an [`App`]'s opened vaults and local-vault roots, without the session's
/// position. See the module docs for why this exists.
#[derive(Clone, Debug)]
pub struct AppHandle {
    pub(super) shared: Arc<Shared>,
}

/// A held write gate for one user: while it exists no other write on the same [`App`] or any of
/// its [`AppHandle`]s can start, while reads continue freely. [`AppHandle::lock_writes`] returns
/// one, so a frontend about to exit can wait for a transfer or sync that is still writing.
pub struct WriteGate<'a> {
    _guard: tokio::sync::MutexGuard<'a, ()>,
}

/// The outcome of deriving the canonical folder for a registration: `Ok(Some)` is a usable local
/// folder, `Ok(None)` is an origin without a local filesystem root, and `Err` remembers why a
/// configured local root could not be mapped safely or canonicalised, so path operations report
/// it instead of silently treating it as absent.
type StoredLocalRoot = Result<Option<PathBuf>, String>;

/// One opened vault together with the registration id it was inserted under. Only the `LOCAL`
/// registration carries a local folder root, derived from its fs origin and vault root id when it
/// is inserted so path resolution always uses the root of the same registration it binds.
#[derive(Debug)]
struct Registered {
    id: RegistrationId,
    vault: Arc<Vault>,
    local_root: StoredLocalRoot,
}

/// The current `LOCAL` registration together with its canonical folder root, captured under one
/// registry lock so path resolution and the vault binding can never come from different
/// registrations.
#[derive(Debug, Clone)]
pub(super) struct LocalBinding {
    pub(super) binding: VaultRef,
    pub(super) root: PathBuf,
}

/// The effective canonical directory behind the `LOCAL` registration named `name`: the origin's
/// local root combined with the outer vault's root id, validated by the origin's own path and
/// containment rules. Non-`LOCAL` names and origins without a local filesystem root yield
/// `Ok(None)`; a local origin whose effective root cannot be mapped or resolved returns the
/// error so it stays visible.
fn local_root_for(name: &str, vault: &Vault) -> Result<Option<PathBuf>> {
    if name != LOCAL_VAULT_NAME {
        return Ok(None);
    }
    Ok(vault.get_origin().local_root(&vault.get_id())?)
}

/// Turns a stored local-root result into the root path used by path operations, preserving the
/// precise reason when a registered `LOCAL` has no usable local folder.
fn local_root_path(local_root: &StoredLocalRoot) -> Result<PathBuf> {
    match local_root {
        Ok(Some(root)) => Ok(root.clone()),
        Ok(None) => Err(anyhow!("the LOCAL vault has no local folder root")),
        Err(error) => Err(anyhow!(
            "the LOCAL vault's folder root can't be used: {error}"
        )),
    }
}

/// Data shared between an [`App`] and every [`AppHandle`] cloned from it.
#[derive(Debug)]
pub(super) struct Shared {
    vaults: RwLock<HashMap<String, Registered>>,
    /// Serialises changes to vault contents for one user. Reads deliberately bypass it.
    writes: AsyncMutex<()>,
    /// Source of fresh [`RegistrationId`]s; `insert_vault` always takes the next one.
    next_registration: AtomicU64,
}

impl Default for Shared {
    fn default() -> Self {
        Shared {
            vaults: RwLock::new(HashMap::new()),
            writes: AsyncMutex::new(()),
            next_registration: AtomicU64::new(0),
        }
    }
}

impl Shared {
    pub(super) fn new(vaults: HashMap<String, Vault>) -> Self {
        let shared = Shared::default();
        for (name, vault) in vaults {
            shared.insert_vault(name, vault);
        }
        shared
    }

    /// The opened vaults, read-locked only long enough to clone the map entries consulted by
    /// the caller. Callers clone the `Arc<Vault>` they need rather than holding this lock across
    /// an await, so a vault lookup can never delay a registry write or another lookup.
    fn vaults(&self) -> RwLockReadGuard<'_, HashMap<String, Registered>> {
        self.vaults.read().unwrap_or_else(|e| e.into_inner())
    }

    fn vaults_mut(&self) -> std::sync::RwLockWriteGuard<'_, HashMap<String, Registered>> {
        self.vaults.write().unwrap_or_else(|e| e.into_inner())
    }

    fn next_registration_id(&self) -> RegistrationId {
        // `fetch_add` returns the old value; start ids at 1 so a zero id is never valid.
        RegistrationId(self.next_registration.fetch_add(1, Ordering::Relaxed) + 1)
    }

    /// Inserts `vault` under `name` with a fresh registration id, even if `name` is already
    /// registered. Any [`VaultRef`] captured from the previous registration becomes stale. The
    /// `LOCAL` registration's canonical folder root is derived from the vault's origin in the
    /// same locked update, so replacing `LOCAL` replaces its root atomically with it.
    pub(super) fn insert_vault(&self, name: String, vault: Vault) {
        let id = self.next_registration_id();
        let local_root = local_root_for(&name, &vault).map_err(|error| format!("{error:#}"));
        self.vaults_mut().insert(
            name,
            Registered {
                id,
                vault: Arc::new(vault),
                local_root,
            },
        );
    }

    /// Removes the registration for `name`, including the `LOCAL` registration's stored root.
    pub(super) fn remove_vault(&self, name: &str) {
        self.vaults_mut().remove(name);
    }

    pub(super) fn contains_vault(&self, name: &str) -> bool {
        self.vaults().contains_key(name)
    }

    pub(super) fn vault(&self, name: &str) -> Option<Arc<Vault>> {
        self.vaults()
            .get(name)
            .map(|registered| registered.vault.clone())
    }

    /// Captures the current registration of vault `name`, or returns the same plain error the
    /// command methods use when a vault isn't configured.
    pub(super) fn bind(&self, name: &str) -> Result<VaultRef> {
        let vaults = self.vaults();
        let Some(registered) = vaults.get(name) else {
            return Err(anyhow!("COULDN'T FIND CONFIGURATION FOR VAULT '{}'", name));
        };
        Ok(VaultRef {
            name: name.to_string(),
            registration: registered.id,
        })
    }

    /// Captures the current `LOCAL` registration as a binding plus the canonical folder root
    /// stored on that same registration. Both are read under one registry lock so path
    /// resolution cannot use a root from a different `LOCAL` registration than the one bound.
    pub(super) fn bind_local_with_root(&self) -> Result<LocalBinding> {
        let vaults = self.vaults();
        let Some(registered) = vaults.get(LOCAL_VAULT_NAME) else {
            return Err(anyhow!("NO LOCAL VAULT CONFIGURED"));
        };
        Ok(LocalBinding {
            binding: VaultRef {
                name: LOCAL_VAULT_NAME.to_string(),
                registration: registered.id,
            },
            root: local_root_path(&registered.local_root)?,
        })
    }

    /// The canonical folder root of the currently registered `LOCAL`. A missing `LOCAL`
    /// registration reports that the local vault is turned off; a registered one without a
    /// usable filesystem root reports that precisely.
    pub(super) fn local_root(&self) -> Result<PathBuf> {
        let vaults = self.vaults();
        let Some(registered) = vaults.get(LOCAL_VAULT_NAME) else {
            return Err(anyhow!(
                "the local vault is turned off in nimbus's settings"
            ));
        };
        local_root_path(&registered.local_root)
    }

    /// Resolves `binding` only if `name` still has the registration id it was captured with;
    /// otherwise refuses with the plain stale-registration error before the caller touches any
    /// vault.
    pub(super) fn vault_bound(&self, binding: &VaultRef) -> Result<Arc<Vault>> {
        let vaults = self.vaults();
        match vaults.get(&binding.name) {
            Some(registered) if registered.id == binding.registration => {
                Ok(registered.vault.clone())
            }
            _ => Err(StaleRegistration {
                name: binding.name.clone(),
            }
            .into()),
        }
    }

    pub(super) fn vault_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.vaults().keys().cloned().collect();
        names.sort();
        names
    }

    pub(super) async fn lock_writes(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.writes.lock().await
    }
}

/// Refuses a confirmed delete when the object at `path` is no longer the kind the user saw,
/// naming both kinds so the plain error explains why nothing was deleted.
fn check_confirmed_kind(path: &Path, expect: ConfirmedKind, object: &Object) -> Result<()> {
    let (was, now) = match (expect, ConfirmedKind::of(object)) {
        (ConfirmedKind::File, ConfirmedKind::File)
        | (ConfirmedKind::Folder, ConfirmedKind::Folder) => return Ok(()),
        (ConfirmedKind::File, ConfirmedKind::Folder) => ("file", "folder"),
        (ConfirmedKind::Folder, ConfirmedKind::File) => ("folder", "file"),
    };
    Err(anyhow!(
        "'{}' was a {was} when you confirmed deleting it and is now a {now}; nothing was deleted",
        path.display()
    ))
}

impl AppHandle {
    pub(super) fn new(shared: Arc<Shared>) -> Self {
        AppHandle { shared }
    }

    /// Waits for any write in progress for this user to finish, then keeps the write gate closed
    /// until the returned guard is dropped. Reads never wait for it. A frontend uses this before
    /// it exits so an in-flight transfer or sync can finish, or be reported as still busy,
    /// instead of being cancelled mid-write when the process ends.
    pub async fn lock_writes(&self) -> WriteGate<'_> {
        WriteGate {
            _guard: self.shared.lock_writes().await,
        }
    }

    /// Captures the current registration of vault `name` for a later operation on this handle.
    /// Resolving that binding after the vault is forgotten or replaced fails instead of acting
    /// on whatever now owns the name.
    pub fn bind(&self, name: &str) -> Result<VaultRef> {
        self.shared.bind(name)
    }

    /// Takes the write gate first, then resolves every captured endpoint binding under it. All
    /// mutating calls share this sequence: a stale binding is refused before any vault is
    /// touched, and the resolved vaults are used for the rest of the operation.
    pub(super) async fn lock_bound<const N: usize>(
        &self,
        bindings: [&VaultRef; N],
    ) -> Result<(WriteGate<'_>, [Arc<Vault>; N])> {
        let gate = self.lock_writes().await;
        let mut resolved = Vec::with_capacity(N);
        for binding in bindings {
            resolved.push(self.shared.vault_bound(binding)?);
        }
        let resolved = resolved
            .try_into()
            .unwrap_or_else(|_| unreachable!("resolved exactly one vault for each binding"));
        Ok((gate, resolved))
    }

    /// Sorted names of every currently opened vault.
    pub fn vault_names(&self) -> Vec<String> {
        self.shared.vault_names()
    }

    /// Whether a vault called `name` is currently open.
    pub fn has_vault(&self, name: &str) -> bool {
        self.shared.contains_vault(name)
    }

    /// Lists the children of the directory at `dir` (absolute) in vault `vault`, which needn't
    /// be the session's current vault. Read-only and never waits for a transfer. A binding whose
    /// registration was forgotten or replaced is refused rather than listing the replacement.
    pub async fn list_at(&self, vault: &VaultRef, dir: &Path) -> Result<Vec<Object>> {
        let v = self.shared.vault_bound(vault)?;
        let id = v.find(dir.to_path_buf()).await?;
        Ok(v.list(id).await?)
    }

    /// Reads a file addressed by its absolute vault path, wherever the session is now.
    /// Returns `None` for directories and files larger than `limit`. The stream is checked even
    /// when metadata reports a smaller size, since the file can grow between the listing and
    /// the read, and some origins omit the size entirely.
    pub async fn read_file_at_most(
        &self,
        vault: &VaultRef,
        path: &Path,
        limit: usize,
    ) -> Result<Option<Vec<u8>>> {
        let vault = self.shared.vault_bound(vault)?;
        let id = vault.find(path.to_path_buf()).await?;
        let Object::Leaf { meta, .. } = vault.get_fresh(id.clone()).await? else {
            return Ok(None);
        };
        if meta.size.is_some_and(|size| size > limit as u64) {
            return Ok(None);
        }
        let mut stream = vault.fetch(id).await?;
        let mut bytes = Vec::new();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            if chunk.len() > limit - bytes.len() {
                return Ok(None);
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(Some(bytes))
    }

    /// `id` in vault `vault`, read from its origin rather than the cache.
    pub async fn fresh_object_in(&self, vault: &VaultRef, id: ObjectId) -> Result<Object> {
        Ok(self.shared.vault_bound(vault)?.get_fresh(id).await?)
    }

    /// Maps a path on this computer to a directory inside the `LOCAL` working vault, using the
    /// root stored on the current `LOCAL` registration.
    pub fn local_vault_directory(&self, path: &Path) -> Result<PathBuf> {
        let root_canonical = self.shared.local_root()?;
        let canonical = App::canonical_local_path(path)
            .map_err(|e| anyhow!("{} doesn't exist or can't be read: {e}", path.display()))?;
        let Some(vault_path) = App::path_in_local_root(&root_canonical, &canonical) else {
            return Err(anyhow!(
                "{} is outside the local vault ({})",
                path.display(),
                root_canonical.display()
            ));
        };
        if !canonical.is_dir() {
            return Err(anyhow!("{} is not a folder", path.display()));
        }
        Ok(vault_path)
    }

    /// Writes `local_path` (absolute inside the `LOCAL` vault) into `vault` at the existing
    /// directory `dest_path`, keeping its own name. This is [`App::put`] after the session has
    /// resolved the local path through the local-root boundary and fixed the destination vault
    /// and folder, so a queued job runs against what the user meant even if they navigate away.
    /// With `progress`, reports the file and its bytes, and cancellation returns [`crate::progress::Cancelled`]
    /// after removing an object this call created.
    pub async fn put_resolved(
        &self,
        local_path: &Path,
        local_binding: &VaultRef,
        vault: &VaultRef,
        dest_path: &Path,
        force: bool,
        progress: Option<&Progress>,
    ) -> Result<()> {
        let (_write, [local, target_vault]) = self.lock_bound([local_binding, vault]).await?;
        if let Some(progress) = progress {
            progress.check_cancelled()?;
        }
        let source_id = local.find(local_path.to_path_buf()).await?;
        // `find` walked here by listing, which left this object in the vault's cache. Ask the origin
        // again: the copy is stamped with this metadata, and an outdated mtime on newer bytes would
        // make a later sync treat the copy as unchanged or older.
        let mut source_obj = local.get_fresh(source_id.clone()).await?;
        let dest_path = App::normalize(dest_path);
        let dest_parent_id = target_vault.find(dest_path.clone()).await?;
        // The local marker describes the source entry; the copy at the destination is not a link.
        source_obj.clear_symlink_marker();
        let name = source_obj.get_name();
        let existed = App::check_placement(
            &target_vault,
            &dest_parent_id,
            &name,
            &source_obj,
            force,
            &dest_path.join(&name),
        )
        .await?;
        if let Some(progress) = progress {
            progress.check_cancelled()?;
        }
        let mut placed = target_vault.put(&mut source_obj, &dest_parent_id).await?;
        if let Some(meta) = source_obj.get_meta() {
            placed.set_meta(meta);
        }
        let placed_id = placed.get_id();
        if let Object::Leaf { .. } = placed {
            report_single_file(progress, &name, &source_obj);
            let result = match local.fetch(source_id).await {
                Ok(bytes) => {
                    let bytes = match progress {
                        Some(progress) => progress.count(bytes),
                        None => bytes,
                    };
                    target_vault
                        .send(&placed, bytes)
                        .await
                        .map_err(anyhow::Error::from)
                }
                Err(error) => Err(error.into()),
            };
            if let Err(error) = result {
                if !existed {
                    let _ = target_vault.delete(&placed_id).await;
                }
                return Err(crate::progress::cancelled_or(progress, error));
            }
        }
        if let Some(progress) = progress
            && let Err(error) = progress.check_cancelled()
        {
            if !existed {
                let _ = target_vault.delete(&placed_id).await;
            }
            return Err(error);
        }
        Ok(())
    }

    /// Writes the object at `source` (absolute, in `vault`) into `dest_path` (absolute inside
    /// the `LOCAL` vault), keeping its own name. The [`App::get`] body after the session has
    /// fixed both vaults and the local-root boundary, for a queued job. Progress and cleanup
    /// rules are [`Self::put_resolved`]'s.
    pub async fn get_resolved(
        &self,
        vault: &VaultRef,
        source: &Path,
        local_binding: &VaultRef,
        dest_path: &Path,
        force: bool,
        progress: Option<&Progress>,
    ) -> Result<()> {
        let (_write, [source_vault, local]) = self.lock_bound([vault, local_binding]).await?;
        if let Some(progress) = progress {
            progress.check_cancelled()?;
        }
        let source_path = App::normalize(source);
        let source_id = source_vault.find(source_path).await?;
        // Fresh for the same reason as in `put_resolved`: the copy is stamped with this metadata.
        let mut source_obj = source_vault.get_fresh(source_id.clone()).await?;
        let dest_path = App::normalize(dest_path);
        let dest_parent_id = local.find(dest_path.clone()).await?;
        // The source marker describes its own entry; the downloaded copy is not a link.
        source_obj.clear_symlink_marker();
        let name = source_obj.get_name();
        let existed = App::check_placement(
            &local,
            &dest_parent_id,
            &name,
            &source_obj,
            force,
            &dest_path.join(&name),
        )
        .await?;
        if let Some(progress) = progress {
            progress.check_cancelled()?;
        }
        let mut placed = local.put(&mut source_obj, &dest_parent_id).await?;
        if let Some(meta) = source_obj.get_meta() {
            placed.set_meta(meta);
        }
        let placed_id = placed.get_id();
        if let Object::Leaf { .. } = placed {
            report_single_file(progress, &name, &source_obj);
            let result = match source_vault.fetch(source_id).await {
                Ok(bytes) => {
                    let bytes = match progress {
                        Some(progress) => progress.count(bytes),
                        None => bytes,
                    };
                    local
                        .send(&placed, bytes)
                        .await
                        .map_err(anyhow::Error::from)
                }
                Err(error) => Err(error.into()),
            };
            if let Err(error) = result {
                if !existed {
                    let _ = local.delete(&placed_id).await;
                }
                return Err(crate::progress::cancelled_or(progress, error));
            }
        }
        if let Some(progress) = progress
            && let Err(error) = progress.check_cancelled()
        {
            if !existed {
                let _ = local.delete(&placed_id).await;
            }
            return Err(error);
        }
        Ok(())
    }

    /// Copies or moves the object at the absolute `source_path` in `source_vault` to the
    /// absolute `dest_path` in `dest_vault`. Both sides are already resolved by the session;
    /// the destination follows [`App::cp`]'s rules (an existing directory receives the object
    /// under its own name, a path that doesn't exist lands under that name). `delete_source`
    /// moves after a complete copy, and `progress` carries cancellation into the copy loops.
    #[allow(clippy::too_many_arguments)]
    pub async fn transfer_paths(
        &self,
        source_vault: &VaultRef,
        source_path: &Path,
        dest_vault: &VaultRef,
        dest_path: &Path,
        delete_source: bool,
        force: bool,
        progress: Option<&Progress>,
    ) -> Result<()> {
        let source_path = App::normalize(source_path);
        let dest_path = App::normalize(dest_path);
        let same_vault = source_vault == dest_vault;
        if same_vault && dest_path.starts_with(&source_path) {
            return Err(anyhow!(
                "'{}' is inside '{}' — cannot copy or move an object into itself",
                dest_path.display(),
                source_path.display()
            ));
        }

        let (_write, [source, dest]) = self.lock_bound([source_vault, dest_vault]).await?;
        if let Some(progress) = progress {
            progress.check_cancelled()?;
        }

        let target = App::resolve_destination(&dest, &dest_path, force).await?;
        if same_vault
            && matches!(target, Destination::Into(_))
            && source_path.parent() == Some(dest_path.as_path())
        {
            return Err(anyhow!(
                "'{}' is already in '{}'",
                source_path.display(),
                dest_path.display()
            ));
        }

        let source_id = source.find(source_path).await?;
        let source_obj = source.get_fresh(source_id.clone()).await?;
        let (dest_parent_id, final_name, shown) = match target {
            Destination::Into(id) => {
                let final_name = source_obj.get_name();
                let shown = dest_path.join(&final_name);
                (id, final_name, shown)
            }
            Destination::As(id, new_name) => (id, new_name, dest_path.clone()),
        };
        // Different vault configs (or symlinked paths, or S3 prefixes in one bucket) can
        // address the same backing storage, so the textual same-vault guard above cannot catch
        // a destination inside the source. Check local paths and storage locations before
        // placement: otherwise a move copies into the source tree and then deletes the source,
        // taking the new copy with it.
        App::check_overlap(&source, &source_obj, &dest, &dest_parent_id, &final_name).await?;
        let existed = App::check_placement(
            &dest,
            &dest_parent_id,
            &final_name,
            &source_obj,
            force,
            &shown,
        )
        .await?;

        if delete_source && existed && !matches!(source_obj, Object::Leaf { .. }) {
            return Err(anyhow!(
                "'{}' already exists and is a directory — mv can't replace a directory, even \
                 with --force; use cp --force to merge into it, or delete it first",
                shown.display()
            ));
        }

        App::transfer_placed(
            (&source, source_id),
            (&dest, &dest_parent_id, &final_name),
            if delete_source {
                TransferMode::Move
            } else {
                TransferMode::Copy
            },
            Placement::Resolved { existed },
            progress,
        )
        .await
    }

    /// Writes `bytes` back as the contents of `id` in vault `vault`, returning the object as it
    /// is after the write. The post-write read happens with the write gate still held, so no
    /// other writer can replace the object between the write and the read; this is the baseline
    /// for following an edited object.
    pub async fn write_object_bytes_in(
        &self,
        vault: &VaultRef,
        id: ObjectId,
        bytes: Vec<u8>,
    ) -> Result<Object> {
        let (_write, [vault]) = self.lock_bound([vault]).await?;
        self.write_object_bytes_in_unlocked(&vault, id, bytes).await
    }

    pub(super) async fn write_object_bytes_in_unlocked(
        &self,
        vault: &Vault,
        id: ObjectId,
        bytes: Vec<u8>,
    ) -> Result<Object> {
        let mut object = vault.get_fresh(id.clone()).await?;
        // New content, not a copy: clear the old modification time so the origin stamps the
        // write with the current one (see `Origin::send`), and clear the old content hash so a
        // stale one is never carried into `send` or compared against another copy. Keeping
        // either would make the edited file look unchanged — or older than a stale copy
        // elsewhere — to the next push/pull. Everything else (content type, the object's own
        // `extra` values a `send_cmd` may use) is kept; only the size changes with the content.
        if let Some(mut meta) = object.get_meta() {
            meta.modified = None;
            meta.content_hash = None;
            meta.set_size(bytes.len() as u64);
            object.set_meta(meta);
        }
        let payload: ByteStream =
            Box::pin(futures::stream::once(async move { Ok(Bytes::from(bytes)) }));
        vault.send(&object, payload).await?;
        Ok(vault.get_fresh(id).await?)
    }

    /// Saves an edited copy of `opened` back to vault `vault`, unless the object changed since.
    pub async fn save_edit_in(
        &self,
        vault: &VaultRef,
        opened: &Object,
        bytes: Vec<u8>,
    ) -> Result<SaveOutcome> {
        let (_write, [vault]) = self.lock_bound([vault]).await?;
        self.save_edit_in_unlocked(&vault, opened, bytes).await
    }

    pub(super) async fn save_edit_in_unlocked(
        &self,
        vault: &Vault,
        opened: &Object,
        bytes: Vec<u8>,
    ) -> Result<SaveOutcome> {
        let current = vault.get_fresh(opened.get_id()).await?;
        // Include the optional content hash when both sides have one, so a same-size,
        // same-mtime edit is still detected. When either side lacks a hash (an origin without
        // hashes, or a caller whose baseline was built without one), keep the old size+mtime
        // check rather than treating the field's absence as a change.
        let same_version = |a: &Object, b: &Object| match (a.get_meta(), b.get_meta()) {
            (Some(a), Some(b)) => {
                (a.size, a.modified) == (b.size, b.modified)
                    && match (a.content_hash.as_deref(), b.content_hash.as_deref()) {
                        (Some(a), Some(b)) => a == b,
                        _ => true,
                    }
            }
            (None, None) => true,
            _ => false,
        };
        if !same_version(&current, opened) {
            return Ok(SaveOutcome::ChangedMeanwhile);
        }
        let baseline = self
            .write_object_bytes_in_unlocked(vault, opened.get_id(), bytes)
            .await?;
        Ok(SaveOutcome::Saved { baseline })
    }

    /// Uploads the file or directory at `local` into the existing directory `dest_dir`
    /// (absolute) of vault `vault`, named `name` (`None` keeps its own name). Same rules as
    /// [`App::upload`]. Returns the top-level object as it is after the copy, read back with the
    /// write gate still held so a concurrent writer can't replace it before the caller sees it.
    #[allow(clippy::too_many_arguments)]
    pub async fn upload(
        &self,
        local: &Path,
        vault: &VaultRef,
        dest_dir: &Path,
        name: Option<&str>,
        force: bool,
        progress: Option<&Progress>,
    ) -> Result<Object> {
        let (_write, [dest]) = self.lock_bound([vault]).await?;
        self.upload_unlocked(local, &dest, dest_dir, name, force, progress)
            .await
    }

    pub(super) async fn upload_unlocked(
        &self,
        local: &Path,
        dest: &Vault,
        dest_dir: &Path,
        name: Option<&str>,
        force: bool,
        progress: Option<&Progress>,
    ) -> Result<Object> {
        let (source, source_id, own_name) = App::local_source(local)?;
        let final_name = App::target_name(name, &own_name)?;
        let dest_parent_id = dest.find(dest_dir.to_path_buf()).await.map_err(|e| {
            anyhow!(
                "'{}' in vault '{}' can't be found: {e}",
                dest_dir.display(),
                dest.get_name()
            )
        })?;
        let placed = App::place(
            &source,
            source_id,
            dest,
            &dest_parent_id,
            &final_name,
            &dest_dir.join(&final_name),
            force,
            progress,
        )
        .await?;
        Ok(dest.get_fresh(placed.get_id()).await?)
    }

    /// Downloads the object at `source` (absolute, in vault `vault`) into the existing local
    /// directory `dest_dir`, named `name` (`None` keeps its own name). Same rules as
    /// [`App::download`].
    #[allow(clippy::too_many_arguments)]
    pub async fn download(
        &self,
        vault: &VaultRef,
        source: &Path,
        dest_dir: &Path,
        name: Option<&str>,
        force: bool,
        progress: Option<&Progress>,
    ) -> Result<()> {
        let (_write, [from]) = self.lock_bound([vault]).await?;
        self.download_unlocked(&from, source, dest_dir, name, force, progress)
            .await
    }

    pub(super) async fn download_unlocked(
        &self,
        from: &Vault,
        source: &Path,
        dest_dir: &Path,
        name: Option<&str>,
        force: bool,
        progress: Option<&Progress>,
    ) -> Result<()> {
        let dest_dir = std::path::absolute(dest_dir)
            .map_err(|e| anyhow!("invalid destination '{}': {e}", dest_dir.display()))?;
        let meta = std::fs::metadata(&dest_dir).map_err(|e| {
            anyhow!(
                "'{}' doesn't exist or can't be read: {e}",
                dest_dir.display()
            )
        })?;
        if !meta.is_dir() {
            return Err(anyhow!("'{}' is not a directory", dest_dir.display()));
        }
        let dest = App::transient_fs_vault(dest_dir.clone())?;
        let source_id = from.find(source.to_path_buf()).await.map_err(|e| {
            anyhow!(
                "'{}' in vault '{}' can't be found: {e}",
                source.display(),
                from.get_name()
            )
        })?;
        let source_name = from.get_fresh(source_id.clone()).await?.get_name();
        let final_name = App::target_name(name, &source_name)?;
        App::place(
            from,
            source_id,
            &dest,
            &dest.get_id(),
            &final_name,
            &dest_dir.join(&final_name),
            force,
            progress,
        )
        .await?;
        Ok(())
    }

    /// Creates a directory at the absolute `path` in vault `vault`, failing rather than
    /// clobbering anything already there.
    pub async fn mkdir(&self, vault: &VaultRef, path: &Path) -> Result<()> {
        self.mkdir_with_progress(vault, path, None).await
    }

    /// [`Self::mkdir`] with a cancellation check after taking the write gate and before the
    /// object is created.
    pub async fn mkdir_with_progress(
        &self,
        vault: &VaultRef,
        path: &Path,
        progress: Option<&Progress>,
    ) -> Result<()> {
        let (_write, [v]) = self.lock_bound([vault]).await?;
        if let Some(progress) = progress {
            progress.check_cancelled()?;
        }
        self.create_unlocked(
            &v,
            App::normalize(path),
            |name| Object::Branch {
                name: name.to_string(),
                id: ObjectId::from(name),
                meta: Metadata::new(),
                children: None,
            },
            progress,
        )
        .await
    }

    /// Creates an empty file at the absolute `path` in vault `vault`, failing rather than
    /// clobbering anything already there.
    pub async fn touch(&self, vault: &VaultRef, path: &Path) -> Result<()> {
        self.touch_with_progress(vault, path, None).await
    }

    /// [`Self::touch`] with a cancellation check after taking the write gate and before the
    /// object is created.
    pub async fn touch_with_progress(
        &self,
        vault: &VaultRef,
        path: &Path,
        progress: Option<&Progress>,
    ) -> Result<()> {
        let (_write, [v]) = self.lock_bound([vault]).await?;
        if let Some(progress) = progress {
            progress.check_cancelled()?;
        }
        self.create_unlocked(
            &v,
            App::normalize(path),
            |name| Object::Leaf {
                name: name.to_string(),
                id: ObjectId::from(name),
                meta: Metadata::new(),
            },
            progress,
        )
        .await
    }

    pub(super) async fn create_unlocked(
        &self,
        v: &Vault,
        full_path: PathBuf,
        build: impl Fn(&str) -> Object,
        progress: Option<&Progress>,
    ) -> Result<()> {
        let name = full_path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| anyhow!("INVALID PATH '{}'", full_path.display()))?
            .to_string();
        let parent = full_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("/"));
        if v.find(full_path.clone()).await.is_ok() {
            return Err(anyhow!("'{}' already exists", full_path.display()));
        }
        let parent_id = v.find(parent).await?;
        if let Some(progress) = progress {
            progress.check_cancelled()?;
        }
        // The id is a placeholder: `Origin::put` assigns the real one from the destination
        // parent and this object's name.
        let mut object = build(&name);
        v.put(&mut object, &parent_id).await?;
        Ok(())
    }

    /// Deletes the object at the absolute `path` in vault `vault`. Without `force`, a
    /// directory with anything in it is refused. This does not check the object's kind against
    /// what a user confirmed; frontends confirming a destructive delete use
    /// [`Self::delete_confirmed`] instead.
    pub async fn delete(&self, vault: &VaultRef, path: &Path, force: bool) -> Result<()> {
        self.delete_with_progress(vault, path, force, None).await
    }

    /// [`Self::delete`] with a cancellation check after taking the write gate and checking the
    /// target, before the single origin call starts. An origin's delete is one operation, so it
    /// cannot be interrupted once that call is under way.
    pub async fn delete_with_progress(
        &self,
        vault: &VaultRef,
        path: &Path,
        force: bool,
        progress: Option<&Progress>,
    ) -> Result<()> {
        self.delete_checked(vault, path, force, None, progress)
            .await
    }

    /// Deletes the object at `path` that the user confirmed deleting as `kind`. A folder is
    /// deleted with its contents; a file is deleted as a file. Under the write gate, after
    /// resolving the path, the object's actual kind is checked against `kind`: if it changed
    /// since the user saw it (for example a file was replaced by a non-empty folder), nothing
    /// is deleted and the returned error says what changed.
    pub async fn delete_confirmed(
        &self,
        vault: &VaultRef,
        path: &Path,
        kind: ConfirmedKind,
        progress: Option<&Progress>,
    ) -> Result<()> {
        self.delete_checked(
            vault,
            path,
            kind == ConfirmedKind::Folder,
            Some(kind),
            progress,
        )
        .await
    }

    /// The one locked entry point every delete goes through: takes the write gate, checks for
    /// cancellation, then deletes with `force` and `expect` exactly as given. A queued
    /// [`JobOperation::Delete`](crate::queue::JobOperation::Delete) runs here with its own two
    /// fields, so a hand-built operation can't get recursion that its `force` didn't ask for.
    pub(super) async fn delete_checked(
        &self,
        vault: &VaultRef,
        path: &Path,
        force: bool,
        expect: Option<ConfirmedKind>,
        progress: Option<&Progress>,
    ) -> Result<()> {
        let (_write, [v]) = self.lock_bound([vault]).await?;
        if let Some(progress) = progress {
            progress.check_cancelled()?;
        }
        self.delete_unlocked(&v, App::normalize(path), force, expect, progress)
            .await
    }

    pub(super) async fn delete_unlocked(
        &self,
        v: &Vault,
        target_path: PathBuf,
        force: bool,
        expect: Option<ConfirmedKind>,
        progress: Option<&Progress>,
    ) -> Result<()> {
        if target_path == Path::new("/") {
            return Err(anyhow!("CANNOT DELETE THE VAULT ROOT"));
        }
        let target_id = v.find(target_path.clone()).await?;
        // Fetch the object when the emptiness guard needs it or when a confirmed delete must
        // check the kind. `get_fresh` rather than `get` so a stale cache entry from an earlier
        // listing can't hide a kind change on the origin.
        let object = if !force || expect.is_some() {
            Some(v.get_fresh(target_id.clone()).await?)
        } else {
            None
        };
        if let (Some(expected), Some(object)) = (expect, object.as_ref()) {
            check_confirmed_kind(&target_path, expected, object)?;
        }
        if !force
            && object
                .as_ref()
                .is_some_and(|object| ConfirmedKind::of(object) == ConfirmedKind::Folder)
            && !v.list(target_id.clone()).await?.is_empty()
        {
            return Err(anyhow!(
                "'{}' is not empty — use --force to delete recursively",
                target_path.display()
            ));
        }
        if let Some(progress) = progress {
            progress.check_cancelled()?;
        }
        v.delete(&target_id).await?;
        Ok(())
    }

    /// Renames the object at the absolute `source_path` in vault `vault` to `new_name`, in
    /// place. The new name must be one path component, non-empty and not containing `/`.
    pub async fn rename(&self, vault: &VaultRef, source_path: &Path, new_name: &str) -> Result<()> {
        self.rename_with_progress(vault, source_path, new_name, None)
            .await
    }

    /// [`Self::rename`] with progress and cooperative cancellation for the copy-and-delete
    /// fallback used by origins without a native rename. A copied folder refreshes each child
    /// leaf with one extra `get` per file before placing it, so an edit made after listing is
    /// stamped with its fresh metadata; only items added after the listing, or changed after
    /// their own refresh, are kept under the old name. A cancelled fallback removes its partial
    /// copy and leaves the source name untouched.
    pub async fn rename_with_progress(
        &self,
        vault: &VaultRef,
        source_path: &Path,
        new_name: &str,
        progress: Option<&Progress>,
    ) -> Result<()> {
        if new_name.is_empty() || new_name.contains('/') {
            return Err(anyhow!(
                "INVALID NAME '{}': a name cannot be empty or contain '/'",
                new_name
            ));
        }
        let (_write, [v]) = self.lock_bound([vault]).await?;
        if let Some(progress) = progress {
            progress.check_cancelled()?;
        }
        self.rename_unlocked(&v, App::normalize(source_path), new_name, progress)
            .await
    }

    pub(super) async fn rename_unlocked(
        &self,
        v: &Vault,
        source_path: PathBuf,
        new_name: &str,
        progress: Option<&Progress>,
    ) -> Result<()> {
        let parent = source_path
            .parent()
            .map(Path::to_path_buf)
            .ok_or_else(|| anyhow!("CANNOT RENAME THE VAULT ROOT"))?;
        let source_id = v.find(source_path).await?;
        let parent_id = v.find(parent.clone()).await?;
        let source_object = v.get_fresh(source_id.clone()).await?;
        let target_path = parent.join(new_name);
        // Keep the old refusal for a literal no-op rename; a case-only spelling change is a
        // real rename and continues below, with the source ignored so it doesn't clash.
        if new_name == source_object.get_name() {
            return Err(anyhow!("'{}' already exists", target_path.display()));
        }
        App::check_exact_placement(
            v,
            &parent_id,
            new_name,
            &source_object,
            false,
            &target_path,
            Some(&source_id),
        )
        .await?;
        if let Some(progress) = progress {
            progress.check_cancelled()?;
        }
        match v.rename_no_replace(&source_id, &parent_id, new_name).await {
            Ok(_) => return Ok(()),
            Err(VaultError::Unsupported(_)) => {}
            Err(e) => return Err(e.into()),
        }
        // Remote and custom origins can still expose their original native rename API.
        match v.rename(&source_id, &parent_id, new_name).await {
            Ok(_) => return Ok(()),
            Err(VaultError::Unsupported(_)) => {}
            Err(e) => return Err(e.into()),
        }
        let copied = App::copy_or_clean_up(
            (v, source_id.clone()),
            (v, &parent_id, new_name),
            Placement::Verify {
                replace_file: false,
                shown: &target_path,
                ignore_source: true,
            },
            progress,
        )
        .await?;
        if let Some(progress) = progress
            && let Err(error) = progress.check_cancelled()
        {
            if !copied.existed {
                let _ = v.delete(&copied.object.get_id()).await;
            }
            return Err(error);
        }
        // Cancellation was checked above, before any removal began; don't check it inside the
        // walk, or a cancel could leave the old name half-removed after the new copy exists.
        match remove_copied(v, &copied.snapshot).await {
            Ok(leftovers) if leftovers.is_empty() => {}
            Ok(leftovers) => return Err(leftovers.into_rename_error()),
            Err(error) => return Err(rename_removal_failed(error)),
        }
        Ok(())
    }

    /// [`App::push_with`] for an explicitly bound pair of vaults: `vault` is the peer to push
    /// into, and `local` is the `LOCAL` vault whose contents are pushed.
    pub async fn push_vault_with(
        &self,
        vault: &VaultRef,
        local: &VaultRef,
        force: bool,
    ) -> Result<SyncReport> {
        self.push_vault_with_progress(vault, local, force, None)
            .await
    }

    /// [`Self::push_vault_with`] with a cancellation check after taking the write gate, so a
    /// queued sync cancelled while it waited for another write doesn't start. A sync already in
    /// progress isn't interrupted: `Vault::push_with` has no progress or cancellation hook.
    pub async fn push_vault_with_progress(
        &self,
        vault: &VaultRef,
        local: &VaultRef,
        force: bool,
        progress: Option<&Progress>,
    ) -> Result<SyncReport> {
        let (_write, [target, local]) = self.lock_bound([vault, local]).await?;
        if let Some(progress) = progress {
            progress.check_cancelled()?;
        }
        self.push_vault_with_unlocked(&target, &local, force).await
    }

    pub(super) async fn push_vault_with_unlocked(
        &self,
        target: &Vault,
        local: &Vault,
        force: bool,
    ) -> Result<SyncReport> {
        let target_origin = target.get_origin();
        let root = local.get_id();
        Ok(local
            .push_with(&root, target_origin.as_ref(), SyncOptions { force })
            .await?)
    }

    /// [`App::pull_with`] for an explicitly bound pair of vaults: `vault` is the peer to pull
    /// from, and `local` is the `LOCAL` vault that receives its contents.
    pub async fn pull_vault_with(
        &self,
        vault: &VaultRef,
        local: &VaultRef,
        force: bool,
    ) -> Result<SyncReport> {
        self.pull_vault_with_progress(vault, local, force, None)
            .await
    }

    /// [`Self::pull_vault_with`] with the same pre-start cancellation check as
    /// [`Self::push_vault_with_progress`].
    pub async fn pull_vault_with_progress(
        &self,
        vault: &VaultRef,
        local: &VaultRef,
        force: bool,
        progress: Option<&Progress>,
    ) -> Result<SyncReport> {
        let (_write, [source, local]) = self.lock_bound([vault, local]).await?;
        if let Some(progress) = progress {
            progress.check_cancelled()?;
        }
        self.pull_vault_with_unlocked(&source, &local, force).await
    }

    pub(super) async fn pull_vault_with_unlocked(
        &self,
        source: &Vault,
        local: &Vault,
        force: bool,
    ) -> Result<SyncReport> {
        let source_origin = source.get_origin();
        let root = local.get_id();
        Ok(local
            .pull_with(&root, source_origin.as_ref(), SyncOptions { force })
            .await?)
    }
}

/// Reports the single file a `put`/`get` copies, so a queued job's progress bar still knows the
/// total and byte count while its stream is counted chunk by chunk.
fn report_single_file(progress: Option<&Progress>, name: &str, object: &Object) {
    let Some(progress) = progress else {
        return;
    };
    let size = object.get_meta().and_then(|meta| meta.size);
    progress.report(TransferEvent::Total {
        files: 1,
        bytes: size,
    });
    progress.report(TransferEvent::File {
        path: PathBuf::from(name),
        size,
    });
}

impl App {
    /// A cheap handle on this app's vaults and local-vault roots that can be used from another
    /// task without taking the session's lock. See [`AppHandle`].
    pub fn handle(&self) -> AppHandle {
        AppHandle::new(self.shared.clone())
    }
}
