use futures::stream::BoxStream;
use std::path::PathBuf;

use crate::{
    VaultResult,
    error::VaultError,
    object::{Object, ObjectId},
};
use bytes::Bytes;

/// [`command::OriginCommand`]: an origin backed by a shell command per operation.
pub mod command;
/// [`crypt::OriginCrypt`]: another origin's objects, encrypted at rest.
pub mod crypt;
/// [`fs::OriginFileSystem`]: an origin backed by a directory on disk.
pub mod fs;
/// [`http::OriginHTTP`]: an origin backed by a REST-ish HTTP API.
pub mod http;
/// Shared `reqwest` client construction (timeouts and `[origin_config.tls]` trust) for the
/// HTTP and S3 origins.
pub(crate) mod http_client;
/// [`s3::OriginS3`]: an origin backed by an S3-compatible object store.
pub mod s3;
/// Server trust for the HTTP and S3 origins: `[origin_config.tls]` parsing and certificate
/// pinning.
pub mod tls;
/// [`vault::OriginVault`]: an origin backed by another `Vault`.
pub mod vault;

/// A boxed, pinned stream of `VaultResult<Bytes>`, used for both reading (`fetch`) and
/// writing (`send`) object payloads without buffering the whole thing in memory.
pub type ByteStream = BoxStream<'static, VaultResult<Bytes>>;

/// Where an [`ObjectId`] lives in a flat, shared backing store such as an S3 bucket, for
/// checking whether two vaults can overwrite or delete each other's objects. A local filesystem
/// uses [`Origin::local_path`] instead because paths have symlinks, case folding and mount
/// aliases; an S3 bucket is one namespace of slash-separated keys where two vault prefixes can
/// nest, overlap exactly, or sit side by side.
///
/// `store` identifies the backing bucket or object store, independent of credentials, region or
/// the vault's own prefix: two origins that address the same bucket share a `store`. `key` is
/// the full key of the object inside that store, without a leading or trailing `/`; an empty
/// key is the root of an unprefixed bucket.
///
/// [`StorageLocation::contains`] is segment-aware: `docs` contains `docs`, `docs/report` and
/// `docs/report/2026`, but not `docs2/report` or the root of a different store. The true result
/// for an empty `self.key` means the bucket root contains every key in that store.
///
/// # Examples
///
/// ```
/// use nimbus_vault::origin::StorageLocation;
///
/// let docs = StorageLocation {
///     store: "s3:aws|bucket".to_string(),
///     key: "docs".to_string(),
/// };
/// let report = StorageLocation {
///     store: "s3:aws|bucket".to_string(),
///     key: "docs/report".to_string(),
/// };
/// let sibling = StorageLocation {
///     store: "s3:aws|bucket".to_string(),
///     key: "docs2/report".to_string(),
/// };
/// let root = StorageLocation {
///     store: "s3:aws|bucket".to_string(),
///     key: String::new(),
/// };
/// assert!(docs.contains(&report));
/// assert!(docs.contains(&docs));
/// assert!(!docs.contains(&sibling));
/// assert!(root.contains(&report));
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageLocation {
    /// Identity of the backing bucket or store, shared by every origin that addresses it.
    pub store: String,
    /// Full key inside `store`, without leading or trailing `/`; empty for an unprefixed root.
    pub key: String,
}

impl StorageLocation {
    /// Whether `other` is this location itself or lies below it in the same store. Keys are
    /// compared by `/`-separated components, so `docs` does not contain `docs2/report`.
    pub fn contains(&self, other: &StorageLocation) -> bool {
        self.store == other.store
            && (self.key.is_empty()
                || self.key == other.key
                || other
                    .key
                    .strip_prefix(&self.key)
                    .is_some_and(|rest| rest.starts_with('/')))
    }
}

/// The trait every storage backend implements. A `Vault` holds one `Origin` and delegates all
/// of its own I/O to it; `push`/`pull` operate between two arbitrary `Origin`s.
///
/// # Examples
///
/// Six implementations ship with this crate — [`fs::OriginFileSystem`], [`http::OriginHTTP`],
/// [`s3::OriginS3`], [`command::OriginCommand`], [`vault::OriginVault`], and
/// [`crypt::OriginCrypt`] — so you rarely need to implement `Origin` yourself. A minimal custom
/// origin (e.g. backed by an in-memory `HashMap`, a database, or an object store SDK) looks like
/// this:
///
/// ```no_run
/// use nimbus_vault::{
///     VaultResult,
///     error::VaultError,
///     object::{Object, ObjectId},
///     origin::{ByteStream, Origin},
/// };
///
/// struct MyOrigin;
///
/// #[async_trait::async_trait]
/// impl Origin for MyOrigin {
///     async fn fetch(&self, id: &ObjectId) -> VaultResult<ByteStream> {
///         Err(VaultError::NotFound(id.to_string()))
///     }
///     async fn list(&self, _id: &ObjectId) -> VaultResult<Vec<Object>> {
///         Ok(vec![])
///     }
///     async fn get(&self, id: &ObjectId) -> VaultResult<Object> {
///         Err(VaultError::NotFound(id.to_string()))
///     }
///     async fn put(&self, object: &mut Object, _destination: &ObjectId) -> VaultResult<Object> {
///         Ok(object.clone())
///     }
///     async fn send(&self, _object: &Object, _payload: ByteStream) -> VaultResult<()> {
///         Ok(())
///     }
///     async fn delete(&self, _id: &ObjectId) -> VaultResult<()> {
///         Ok(())
///     }
/// }
/// ```
///
/// Since `Vault`/`push`/`pull` all take `&dyn Origin` (or `Box<dyn Origin>`), a `MyOrigin` can
/// be dropped in anywhere an existing origin is used — for instance as the `remote` argument to
/// [`crate::vault::Vault::pull`].
#[async_trait::async_trait]
pub trait Origin: Send + Sync {
    /// Streams `id`'s payload.
    async fn fetch(&self, id: &ObjectId) -> VaultResult<ByteStream>;
    /// Lists `id`'s children (for a `Branch`/`Root` id).
    async fn list(&self, id: &ObjectId) -> VaultResult<Vec<Object>>;
    /// Fetches `id`'s metadata as an `Object`.
    async fn get(&self, id: &ObjectId) -> VaultResult<Object>;
    /// Writes `object`'s metadata (without payload) to the origin.
    async fn put(&self, object: &mut Object, destination: &ObjectId) -> VaultResult<Object>;
    /// Streams `payload` to the origin as `object`'s contents.
    ///
    /// When `object`'s metadata has a `modified` time, an origin that can store one should give
    /// it to the written object. Copies pass their source's time this way, so a synced file
    /// compares equal to its source afterwards. A caller writing *new* content (an edit, not a
    /// copy) should clear `modified` instead, so the object gets the current time.
    async fn send(&self, object: &Object, payload: ByteStream) -> VaultResult<()>;
    /// Deletes `id` from the origin.
    async fn delete(&self, id: &ObjectId) -> VaultResult<()>;
    /// The effective canonical local folder for an id such as a vault's root, when this origin
    /// is (or wraps) a local filesystem vault. `id` is validated with the same path and
    /// containment rules as every other operation, then resolved on disk, so an id with `..` or
    /// a link leaving the configured root is refused rather than joined lexically. Remote
    /// origins leave it as `None`. Wrapped origins (`OriginVault`/`OriginCrypt`) delegate with
    /// the id their caller supplied (the outer vault's root id). `nimbus-core` uses this to
    /// couple the `LOCAL` vault's path-containment root to the same vault registration.
    fn local_root(&self, _id: &ObjectId) -> VaultResult<Option<PathBuf>> {
        Ok(None)
    }
    /// The canonical on-disk entry this id addresses, for checking whether two local vaults
    /// overlap. When `follow_final` is false the path identifies a symlink entry itself, just
    /// as rename and delete do. Wrapped local origins can delegate this, while remote origins
    /// leave it unavailable. The path is for identity checks. I/O still goes through this origin.
    async fn local_path(
        &self,
        _id: &ObjectId,
        _follow_final: bool,
    ) -> VaultResult<Option<PathBuf>> {
        Ok(None)
    }
    /// The backing storage location this id addresses, for checking whether two vaults over one
    /// object store (for example S3 with overlapping key prefixes) can overwrite or delete each
    /// other's objects. Wrapped origins delegate this, while origins without a comparable flat
    /// key space leave it unavailable with the default `Ok(None)`. The location is for identity
    /// checks; I/O still goes through this origin.
    async fn storage_location(&self, _id: &ObjectId) -> VaultResult<Option<StorageLocation>> {
        Ok(None)
    }
    /// Moves `id` under `new_parent` as `new_name` in one step, returning the moved object.
    /// Origins that can should make this atomic: afterwards the object exists at exactly one
    /// of the two places, never both and never half-copied.
    ///
    /// Implementations must refuse to replace a directory, or to replace anything with a
    /// directory. Replacing a file with a file is allowed; callers decide whether they want
    /// that.
    ///
    /// The default returns [`VaultError::Unsupported`], and callers fall back to copying and
    /// then deleting.
    async fn rename(
        &self,
        id: &ObjectId,
        new_parent: &ObjectId,
        new_name: &str,
    ) -> VaultResult<Object> {
        let _ = (id, new_parent, new_name);
        Err(VaultError::Unsupported("rename".to_string()))
    }

    /// Moves an object atomically and fails if the destination already exists. Origins
    /// without this capability return `Unsupported`; a check followed by `rename` does not
    /// implement this contract.
    async fn rename_no_replace(
        &self,
        _id: &ObjectId,
        _new_parent: &ObjectId,
        _new_name: &str,
    ) -> VaultResult<Object> {
        Err(VaultError::Unsupported("rename without replacement".into()))
    }
}

#[cfg(test)]
#[path = "tests/origin.rs"]
mod tests;
