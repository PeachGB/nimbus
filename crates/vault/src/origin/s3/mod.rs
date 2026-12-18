//! An [`Origin`] backed by an S3-compatible object store: AWS S3, Cloudflare R2, Backblaze B2,
//! MinIO, and anything else speaking the S3 API.
//!
//! # Virtual directories and the directory marker
//!
//! Object stores have no directories: a key is just a flat name, and `docs/notes.txt` looks like
//! it is inside `docs` only because of the `/` delimiter. `OriginS3` models a [`Object::Branch`]
//! as a key prefix, lists children with the delimiter `/`, and treats a prefix as existing when
//! it has children **or** a directory marker.
//!
//! An empty directory has no children, so creating one writes a zero-byte marker object at
//! `{branch_key}/.nimbus-dir`. The marker is hidden from listings and keeps an empty branch
//! visible. It is named `.nimbus-dir` rather than a trailing-slash key such as `docs/` because
//! `object_store::path::Path` strips leading and trailing `/`; it cannot address a key ending in
//! `/`. External prefixes whose children were written without a marker (for example by another
//! S3 tool) are still recognised as branches when they have descendants.
//!
//! A name can also be **ambiguous**: an object exists at exactly `key` while the same name is
//! also a branch (a marker exists, or `key/` has descendants). That is possible when another
//! tool writes both `docs` and `docs/report` or `docs/.nimbus-dir`. Because a file and a folder
//! cannot coexist in a vault (and deleting one must never remove the other), the private
//! `resolve` classifier treats such a name as a branch everywhere it is read:
//! `get` returns a `Branch` and `list` emits one branch entry, keeping its descendants browsable.
//! `delete`, `fetch`, and `put` refuse an ambiguous name with an `OriginError` without removing
//! or rewriting either side, and the user resolves it with another S3 tool. Writing applies the
//! same rules: `send` refuses a leaf id that is currently a branch or ambiguous, and `put`
//! refuses a destination id that is an existing leaf or ambiguous and a target name that is
//! already a file, branch or ambiguous. A direct `send` below an existing leaf is not rejected,
//! because doing so would need a HEAD per ancestor; normal `Vault`/core/daemon flows create and
//! validate branches before sending. The marker name `.nimbus-dir` is reserved and is refused
//! as a user object name/id.
//!
//! Kind checks use a HEAD of the exact key plus a lazy one-page list probe under `key/` (which
//! also sees the marker), run concurrently: two requests in one round trip for `delete` and a
//! `put` target, or three with a marker HEAD for `get` to read a branch's metadata. `fetch` runs
//! its GET alongside the probe (two requests, one round trip; a missing GET covers a pure
//! branch), and `send` probes descendants alone, HEADing the key only on the refusal path to
//! choose between "directory" and "ambiguous". A `put` destination is HEADed first and probed
//! only when an object exists there, so putting into an existing directory costs one request for
//! that check. `list` still does one delimiter listing for the directory plus one marker HEAD per
//! branch entry.
//!
//! # Modification times and content types
//!
//! S3 sets `LastModified` itself on upload and offers no way to set it. Sync relies on copies
//! keeping their source's modification time, so `send` stores the object's `modified` timestamp
//! in user metadata as `x-amz-meta-nimbus-modified` (RFC 3339 UTC with nanoseconds) and `get`
//! and `list` read it back, falling back to the server's `LastModified` for objects written by
//! other tools. S3 also always gives an object a content type: when an object has no content
//! type, `application/octet-stream` is written without a marker and maps back to `None` on read,
//! keeping metadata round-trips equal to a filesystem origin's. An explicitly set content type
//! also records `x-amz-meta-nimbus-content-type`, so an explicit
//! `Some("application/octet-stream")` (or any other value) round-trips as that exact value.
//!
//! # Content hashes
//!
//! A file's SHA-256 (64 lowercase hex characters) is stored in user metadata as
//! `x-amz-meta-nimbus-content-sha256` and read back by `get` and `list` into
//! `Metadata::content_hash`. Single-part uploads compute the hash over the payload and store the
//! actual value; zero-byte placeholder leaves created by `put` store the SHA-256 of empty bytes.
//! Multipart uploads pass a source-provided content hash in the metadata at upload initiation
//! and verify the streamed bytes against it before completing (a mismatch aborts the upload so
//! a stale hash is never stored). S3 cannot change metadata after a multipart upload starts, so
//! a multipart payload sent without a supplied content hash stores none and reports `None`
//! until rewritten; sync copies normally supply the source's hash. Only a real SHA-256 is ever
//! reported: MD5 single-part ETags and opaque multipart ETags (with a `-N` suffix) are ignored,
//! while a server-provided value that is exactly 64 hex characters is accepted as a fallback.
//!
//! # Streaming and multipart uploads
//!
//! `fetch` streams the GET response body as a [`ByteStream`]. `send` never buffers a whole
//! payload: it reads at most one part (5 MiB by default, S3's minimum non-final multipart part
//! size) into memory and uses a single `PutObject` for payloads that fit in one part, or a
//! multipart upload with sequential parts for larger ones. A stream or store failure aborts the
//! multipart upload, so no partial object becomes visible and the previous object is untouched.
//! Zero-byte objects are created with a conditional put where the store supports it; older
//! S3-compatible stores fall back to a re-checked HEAD followed by an unconditional put (with a
//! narrow race that those stores cannot close).
//!
//! # Rename
//!
//! S3 has no rename or atomic move operation. [`Origin::rename`] keeps the trait's default
//! implementation, returning [`VaultError::Unsupported`], and `Vault`/core fall back to
//! copy-then-delete.
//!
//! # Credentials, endpoint and TLS
//!
//! Credentials come from the standard `AWS_*` environment variables or the shared AWS profile
//! files (`AWS_SHARED_CREDENTIALS_FILE` / `AWS_CONFIG_FILE`, defaulting to `~/.aws/credentials`
//! and `~/.aws/config`); see the README. Empty environment values behave as unset, environment
//! credentials win over profile credentials, and a session token is only used with the
//! credential source it came from. If neither environment nor profile supplies static
//! credentials, object_store's instance credential provider (IMDS) is left in place. A custom
//! `endpoint` selects R2/B2/MinIO/other S3-compatible providers, and is explicit about plain
//! HTTP: setting an `http://` endpoint allows HTTP but sends data and signing credentials
//! unencrypted. `[origin_config.tls]` (`ca_file` / `pin_sha256`) uses the same trust settings as
//! the HTTP origin and refuses plain HTTP.
//!
//! Bucket, region, endpoint, profile and resolved credential values are validated while the
//! origin opens (and on every `with_*` rebuild), returning a config-style `VaultError` instead
//! of letting malformed values reach a URL/header builder and panic later.

mod connector;
mod credentials;
#[cfg(test)]
#[path = "../tests/s3.rs"]
mod tests;
mod validate;

use std::{borrow::Cow, collections::BTreeSet, fmt, sync::Arc};

use bytes::Bytes;
use chrono::{DateTime, SecondsFormat, Utc};
use futures::{StreamExt, TryStreamExt};
use object_store::{
    Attribute, Attributes, GetOptions, ObjectMeta, ObjectStore, ObjectStoreExt, PutMode,
    PutMultipartOptions, PutOptions, PutPayload, aws::AmazonS3Builder, path::Path as StorePath,
};

use crate::{
    VaultResult,
    content_hash::{self, ContentHasher, EMPTY_SHA256},
    error::VaultError,
    object::{Metadata, Object, ObjectId, validate_name},
    origin::{ByteStream, Origin, StorageLocation, http_client::ClientSettings, tls::HttpTls},
};

use connector::ReqwestConnector;

/// Name of the hidden zero-byte marker object inside every directory-like prefix. See the
/// module docs for why a marker object is needed instead of a trailing-slash key.
pub(crate) const DIRECTORY_MARKER: &str = ".nimbus-dir";
/// The content type written when an object has no content type of its own. On read this exact
/// value maps back to `None`, so an fs object with no content type round-trips unchanged.
const DEFAULT_CONTENT_TYPE: &str = "application/octet-stream";
/// User metadata key (sent as `x-amz-meta-nimbus-modified`) holding the object's modification
/// time, because S3 does not allow a client to set `LastModified`.
const MODIFIED_METADATA_KEY: &str = "nimbus-modified";
/// User metadata key (sent as `x-amz-meta-nimbus-content-type`) marking an explicitly stored
/// content type, so an explicit `application/octet-stream` is distinguishable from the
/// canonical default written when the object has no content type.
const CONTENT_TYPE_METADATA_KEY: &str = "nimbus-content-type";
/// User metadata key (sent as `x-amz-meta-nimbus-content-sha256`) holding the object's SHA-256
/// content hash in lowercase hex.
const CONTENT_HASH_METADATA_KEY: &str = "nimbus-content-sha256";
/// How many per-object HEAD requests a listing runs at once: enough to hide latency without
/// opening hundreds of connections for a large directory.
const LIST_HEAD_CONCURRENCY: usize = 16;
/// Default multipart part size: S3 requires every part except the last to be at least 5 MiB.
const DEFAULT_PART_SIZE: usize = 5 * 1024 * 1024;

/// Options for [`OriginS3::open`]. Build it with [`S3Options::new`] and the `with_*` methods;
/// all fields are optional except the bucket.
///
/// # Examples
///
/// ```no_run
/// use nimbus_vault::origin::s3::{OriginS3, S3Options};
///
/// # fn example() -> nimbus_vault::VaultResult<()> {
/// let origin = OriginS3::open(
///     S3Options::new("my-bucket")
///         .with_region("eu-west-1")
///         .with_endpoint("https://s3.eu-west-1.amazonaws.com")
///         .with_prefix("backups/nimbus"),
/// )?;
/// # let _ = origin;
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone, Default)]
pub struct S3Options {
    /// Bucket name. Required and non-empty. Validated at open: at most 63 characters of ASCII
    /// letters, digits, `.`, `-` or `_`, not starting or ending with `.` or `-`.
    pub bucket: String,
    /// AWS region. Omitted means `AWS_REGION`/`AWS_DEFAULT_REGION`, then the profile's `region`,
    /// then `us-east-1`. Validated at open when set: non-empty hyphen-separated ASCII
    /// letter/digit labels (for example `us-east-1`, `cn-north-1`, or R2's `auto`).
    pub region: Option<String>,
    /// Custom endpoint URL for an S3-compatible provider (R2, B2, MinIO, …). Must parse as an
    /// `http://` or `https://` URL with a host, no userinfo, query or fragment; an `http://`
    /// endpoint is allowed only when written explicitly here (or supplied by an AWS endpoint
    /// environment variable) and sends data and credentials unencrypted.
    pub endpoint: Option<String>,
    /// Optional key prefix scoping the whole vault to one subtree of the bucket. Leading and
    /// trailing `/` are stripped; empty, `.` and `..` segments are refused.
    pub prefix: Option<String>,
    /// Shared AWS profile name. Omitted means `AWS_PROFILE`, `AWS_DEFAULT_PROFILE`, then
    /// `default`. An explicitly named profile (here or via an environment selection) that is
    /// missing or unreadable is an error when the origin opens; a missing default profile is
    /// not.
    pub profile: Option<String>,
    /// How to trust an https endpoint no public CA vouches for; the same `[origin_config.tls]`
    /// table the HTTP origin uses. Refuses a plain `http://` endpoint.
    pub tls: Option<HttpTls>,
}

impl S3Options {
    /// Starts options for `bucket`; every other field defaults to unset.
    pub fn new(bucket: impl Into<String>) -> Self {
        S3Options {
            bucket: bucket.into(),
            ..Default::default()
        }
    }

    /// Sets the AWS region.
    pub fn with_region(mut self, region: impl Into<String>) -> Self {
        self.region = Some(region.into());
        self
    }

    /// Sets a custom S3-compatible endpoint URL.
    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = Some(endpoint.into());
        self
    }

    /// Scopes the origin to a key prefix inside the bucket.
    pub fn with_prefix(mut self, prefix: impl Into<String>) -> Self {
        self.prefix = Some(prefix.into());
        self
    }

    /// Selects a shared AWS profile.
    pub fn with_profile(mut self, profile: impl Into<String>) -> Self {
        self.profile = Some(profile.into());
        self
    }

    /// Applies `[origin_config.tls]` trust settings.
    pub fn with_tls(mut self, tls: HttpTls) -> Self {
        self.tls = Some(tls);
        self
    }
}

/// An [`Origin`] backed by an S3-compatible object store. See the module docs for the virtual
/// directory model, the `.nimbus-dir` marker, metadata mapping, multipart uploads and limits.
///
/// # Examples
///
/// ```
/// use nimbus_vault::{
///     object::{Metadata, Object, ObjectId},
///     origin::{Origin, s3::{OriginS3, S3Options}},
/// };
///
/// # async fn example() -> nimbus_vault::VaultResult<()> {
/// // Usually built from a vault's `[origin_config]`, which uses the same options.
/// let origin = OriginS3::open(S3Options::new("my-bucket").with_prefix("nimbus"))?;
/// let mut notes = Object::Leaf {
///     name: "notes.txt".to_string(),
///     id: ObjectId::from("notes.txt"),
///     meta: Metadata::new(),
/// };
/// let stored = origin.put(&mut notes, &ObjectId::from("")).await?;
/// # let _ = stored;
/// # Ok(())
/// # }
/// ```
///
/// Declaratively, via `[origin_config]` in a vault's TOML config:
///
/// ```toml
/// [origin_config]
/// type = "s3"
/// bucket = "my-bucket"
/// region = "eu-west-1"
/// prefix = "backups/nimbus"   # optional
/// endpoint = "https://…"      # optional: R2, B2, MinIO; http:// is unencrypted
/// profile = "work"            # optional: AWS_PROFILE/AWS_DEFAULT_PROFILE/default
/// ```
pub struct OriginS3 {
    store: Arc<dyn ObjectStore>,
    prefix: StorePath,
    /// Stable identity of the backing bucket, shared by every origin addressing it, for overlap
    /// checks; see [`store_identity`].
    store_identity: String,
    multipart_part_size: usize,
    options: S3Options,
}

impl fmt::Debug for OriginS3 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never print the `Arc<dyn ObjectStore>`/credential provider details: only the bucket,
        // prefix and store display name (which contains no credentials).
        f.debug_struct("OriginS3")
            .field("bucket", &self.options.bucket)
            .field("prefix", &self.prefix.as_ref())
            .field("store", &self.store.to_string())
            .field("store_identity", &self.store_identity)
            .field("multipart_part_size", &self.multipart_part_size)
            .finish()
    }
}

impl OriginS3 {
    /// Builds an `OriginS3` from `options`, resolving credentials and the HTTP client when the
    /// vault opens (so a bad profile or TLS table fails here, not halfway through a sync).
    pub fn open(options: S3Options) -> VaultResult<Self> {
        let BuiltBackend {
            store,
            prefix,
            store_identity,
        } = build_backend(&options)?;
        Ok(OriginS3 {
            store,
            prefix,
            store_identity,
            multipart_part_size: DEFAULT_PART_SIZE,
            options,
        })
    }

    /// Builds an `OriginS3` for `bucket` with default options.
    pub fn new(bucket: impl Into<String>) -> VaultResult<Self> {
        Self::open(S3Options::new(bucket))
    }

    /// Replaces the region, rebuilding the object store from the current options.
    pub fn with_region(mut self, region: impl Into<String>) -> VaultResult<Self> {
        self.options.region = Some(region.into());
        self.rebuild()
    }

    /// Replaces the custom endpoint, rebuilding the object store from the current options.
    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> VaultResult<Self> {
        self.options.endpoint = Some(endpoint.into());
        self.rebuild()
    }

    /// Replaces the key prefix. Unlike the connection options this needs no rebuild.
    pub fn with_prefix(mut self, prefix: impl Into<String>) -> VaultResult<Self> {
        let raw = prefix.into();
        self.prefix = parse_prefix(Some(&raw))?;
        self.options.prefix = Some(raw);
        Ok(self)
    }

    /// Replaces the AWS profile, rebuilding the object store from the current options.
    pub fn with_profile(mut self, profile: impl Into<String>) -> VaultResult<Self> {
        self.options.profile = Some(profile.into());
        self.rebuild()
    }

    /// Applies `[origin_config.tls]` trust settings, rebuilding the object store from the current
    /// options. Checked here, when the origin opens, like the HTTP origin's `with_tls`.
    pub fn with_tls(mut self, tls: &HttpTls) -> VaultResult<Self> {
        self.options.tls = Some(tls.clone());
        self.rebuild()
    }

    fn rebuild(mut self) -> VaultResult<Self> {
        let BuiltBackend {
            store,
            prefix,
            store_identity,
        } = build_backend(&self.options)?;
        self.store = store;
        self.prefix = prefix;
        self.store_identity = store_identity;
        Ok(self)
    }

    /// Test constructor for an existing object store (e.g. `object_store::memory::InMemory` or an
    /// `AmazonS3` built by a test to exercise the real protocol path).
    #[cfg(test)]
    fn from_store(
        store: Arc<dyn ObjectStore>,
        prefix: Option<&str>,
        multipart_part_size: usize,
    ) -> VaultResult<Self> {
        let prefix_path = parse_prefix(prefix)?;
        // Identity follows the Arc allocation, so test origins sharing one store compare equal
        // while origins over separate stores do not.
        let store_identity = format!("memory:{:p}", Arc::as_ptr(&store) as *const ());
        Ok(OriginS3 {
            store,
            prefix: prefix_path,
            store_identity,
            multipart_part_size,
            options: S3Options {
                bucket: "test-bucket".to_string(),
                prefix: prefix.map(str::to_string),
                ..Default::default()
            },
        })
    }

    /// The full object key for a normalized vault-relative id.
    fn key_for(&self, rel: &str) -> VaultResult<StorePath> {
        let prefix = self.prefix.as_ref();
        let joined = match (prefix.is_empty(), rel.is_empty()) {
            (true, true) => String::new(),
            (true, false) => rel.to_string(),
            (false, true) => prefix.to_string(),
            (false, false) => format!("{prefix}/{rel}"),
        };
        StorePath::parse(&joined).map_err(|_| VaultError::InvalidId(rel.to_string()))
    }

    /// The marker key for a branch id: `{branch_key}/.nimbus-dir`.
    fn marker_key_for(&self, rel: &str) -> VaultResult<StorePath> {
        let marker_rel = if rel.is_empty() {
            DIRECTORY_MARKER.to_string()
        } else {
            format!("{rel}/{DIRECTORY_MARKER}")
        };
        self.key_for(&marker_rel)
            .map_err(|_| VaultError::InvalidId(rel.to_string()))
    }

    /// HEADs `key` for its metadata and attributes; `NotFound` is `None`.
    async fn head(&self, key: &StorePath) -> VaultResult<Option<HeadInfo>> {
        match self
            .store
            .get_opts(key, GetOptions::new().with_head(true))
            .await
        {
            Ok(result) => Ok(Some(HeadInfo {
                meta: result.meta,
                attributes: result.attributes,
            })),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(error) => Err(map_store_error(error)),
        }
    }

    /// Whether anything (a child object or the directory marker) lives under `key`. Lists keys
    /// under `key/` lazily and stops at the first result, so probing a large directory costs one
    /// LIST request rather than draining every page; a missing key is an empty branch (false).
    async fn has_descendant(&self, key: &StorePath) -> VaultResult<bool> {
        // `ObjectStore::list` matches prefixes on path segments and appends `/` to a non-empty
        // prefix, so an object at exactly `key` is not returned while `key/.nimbus-dir` and any
        // child are.
        match self.store.list(Some(key)).next().await {
            None => Ok(false),
            Some(Ok(_)) => Ok(true),
            Some(Err(object_store::Error::NotFound { .. })) => Ok(false),
            Some(Err(error)) => Err(map_store_error(error)),
        }
    }

    /// Classifies a non-root normalized id as missing, a plain leaf, a branch, or ambiguous: an
    /// object exists at exactly `key` *and* the same name is also a branch (the descendant probe
    /// finds a marker under `key/` or any child). `get`, `delete` and `put`'s target check call
    /// it directly; `fetch`, `send` and `put`'s destination check apply the same
    /// object-plus-descendant rule with fewer requests. Either way every operation agrees that an
    /// ambiguous name is presented as a branch and never treated as a plain file.
    ///
    /// The object HEAD and the lazy descendant probe are independent, so they run concurrently:
    /// two requests in one round trip, with no marker HEAD. `get` additionally HEADs the marker
    /// concurrently because a branch's metadata comes from it; `fetch` and `send` use the probe
    /// directly to stay cheaper on plain files.
    async fn resolve(&self, rel: &str) -> VaultResult<Resolved> {
        let key = self.key_for(rel)?;
        let (object, has_descendant) =
            futures::try_join!(self.head(&key), self.has_descendant(&key))?;
        Ok(match (object, has_descendant) {
            (Some(head), false) => Resolved::Leaf(head),
            (Some(_), true) => Resolved::Ambiguous,
            (None, true) => Resolved::Branch,
            (None, false) => Resolved::Missing,
        })
    }

    /// Writes a zero-byte object (used for both the directory marker and a newly created leaf)
    /// only when `key` is absent.
    ///
    /// The conditional put (`If-None-Match: *`) is atomic where the store supports it. Older
    /// S3-compatible stores that report `NotImplemented`/`NotSupported` fall back to an
    /// unconditional put, but first re-check with a HEAD so an object created since the caller
    /// looked is preserved rather than overwritten; that fallback still has a narrow race
    /// between the HEAD and the put because such stores cannot create conditionally.
    async fn create_zero_byte_if_absent(
        &self,
        key: &StorePath,
        attributes: Attributes,
    ) -> VaultResult<()> {
        let payload = PutPayload::new();
        let options = PutOptions {
            mode: PutMode::Create,
            attributes: attributes.clone(),
            ..Default::default()
        };
        match self.store.put_opts(key, payload.clone(), options).await {
            Ok(_) => Ok(()),
            Err(object_store::Error::AlreadyExists { .. })
            | Err(object_store::Error::Precondition { .. })
            | Err(object_store::Error::NotModified { .. }) => Ok(()),
            Err(object_store::Error::NotImplemented { .. })
            | Err(object_store::Error::NotSupported { .. }) => {
                if self.head(key).await?.is_some() {
                    return Ok(());
                }
                let options = PutOptions {
                    attributes,
                    ..Default::default()
                };
                self.store
                    .put_opts(key, payload, options)
                    .await
                    .map(|_| ())
                    .map_err(map_store_error)
            }
            Err(error) => Err(map_store_error(error)),
        }
    }

    /// Rejects putting under a destination id that names an existing leaf or ambiguous object.
    /// A destination that is the root, a branch (marked or implicit), or not created yet is
    /// allowed. The root costs no requests; otherwise the parent key is HEADed first and
    /// descendants are probed only when an object exists there, so putting into an existing
    /// directory costs one request.
    async fn reject_leaf_destination(&self, parent_rel: &str) -> VaultResult<()> {
        if parent_rel.is_empty() {
            return Ok(());
        }
        let key = self.key_for(parent_rel)?;
        if self.head(&key).await?.is_none() {
            return Ok(());
        }
        if self.has_descendant(&key).await? {
            Err(ambiguous_name_error(parent_rel, "put inside it"))
        } else {
            Err(VaultError::OriginError(format!(
                "cannot put inside '{parent_rel}': it is a file"
            )))
        }
    }

    /// Builds a leaf object for `listed`'s listing metadata, HEADing it to recover the user
    /// metadata (modified timestamp) and content type that list responses do not carry.
    async fn leaf_from_listing(&self, parent_rel: &str, listed: ObjectMeta) -> VaultResult<Object> {
        let name = last_segment(listed.location.as_ref()).to_string();
        let child_rel = child_relative(parent_rel, &name);
        let meta = match self.head(&listed.location).await? {
            Some(head) => metadata_from_head(&head),
            // The object vanished between the list and the HEAD: keep the listing data rather
            // than failing the whole directory on a concurrent delete.
            None => metadata_from_listing(&listed),
        };
        Ok(leaf_object(&child_rel, name, meta))
    }

    /// Builds a branch object for a common prefix, reading its marker's metadata when present.
    async fn branch_from_prefix(
        &self,
        parent_rel: &str,
        prefix: &StorePath,
    ) -> VaultResult<Object> {
        let name = last_segment(prefix.as_ref()).to_string();
        let child_rel = child_relative(parent_rel, &name);
        let marker = self.marker_key_for(&child_rel)?;
        let meta = match self.head(&marker).await? {
            Some(head) => metadata_from_head(&head),
            None => Metadata::new(),
        };
        Ok(branch_object(&child_rel, name, meta))
    }
}

#[async_trait::async_trait]
impl Origin for OriginS3 {
    async fn get(&self, id: &ObjectId) -> VaultResult<Object> {
        let rel = normalize_id(id)?;
        if rel.is_empty() {
            let marker = self.marker_key_for("")?;
            let mut meta = match self.head(&marker).await? {
                Some(head) => metadata_from_head(&head),
                None => Metadata::new(),
            };
            meta.content_hash = None;
            return Ok(Object::Branch {
                name: crate::ROOT_NAME.to_string(),
                id: ObjectId::default(),
                meta,
                children: None,
            });
        }
        let name = last_segment(&rel).to_string();
        let marker_key = self.marker_key_for(&rel)?;
        // `resolve` runs the key HEAD and descendant probe concurrently; adding the marker HEAD
        // to the same join keeps this one round trip (three requests) because a branch's metadata
        // comes from the marker.
        let (resolved, marker) = futures::try_join!(self.resolve(&rel), self.head(&marker_key))?;
        match resolved {
            Resolved::Missing => Err(VaultError::NotFound(id.to_string())),
            Resolved::Leaf(head) => Ok(leaf_object(&rel, name, metadata_from_head(&head))),
            // A branch, marked or implicit; an ambiguous name is presented the same way so its
            // descendants stay browsable, while delete/fetch/put refuse to pick one side.
            Resolved::Branch | Resolved::Ambiguous => {
                let meta = match marker {
                    Some(head) => metadata_from_head(&head),
                    None => Metadata::new(),
                };
                Ok(branch_object(&rel, name, meta))
            }
        }
    }

    async fn list(&self, id: &ObjectId) -> VaultResult<Vec<Object>> {
        let rel = normalize_id(id)?;
        let branch_key = self.key_for(&rel)?;
        let listing = match self.store.list_with_delimiter(Some(&branch_key)).await {
            Ok(listing) => listing,
            Err(object_store::Error::NotFound { .. }) => {
                return Err(VaultError::NotFound(id.to_string()));
            }
            Err(error) => return Err(map_store_error(error)),
        };

        // Existence is decided before filtering: a branch's own marker shows up in its listing,
        // and an empty directory created with a marker must still exist. The virtual root always
        // exists and lists as empty before its first object.
        let exists = !listing.objects.is_empty() || !listing.common_prefixes.is_empty();
        if !exists && !rel.is_empty() {
            return Err(VaultError::NotFound(id.to_string()));
        }

        let marker = self.marker_key_for(&rel)?;
        let branch_names: BTreeSet<String> = listing
            .common_prefixes
            .iter()
            .filter_map(|prefix| direct_child_name(&branch_key, prefix))
            .collect();
        let objects = dedupe_listing_leaves(listing.objects, &branch_key, &marker, &branch_names);

        let this = self;
        let parent = rel.as_str();
        let branch_key_ref = &branch_key;
        let leaves = futures::stream::iter(objects)
            .map(move |meta| this.leaf_from_listing(parent, meta))
            .buffered(LIST_HEAD_CONCURRENCY)
            .try_collect::<Vec<_>>();

        let branches = futures::stream::iter(listing.common_prefixes)
            .map(move |prefix| {
                let this = this;
                async move {
                    if direct_child_name(branch_key_ref, &prefix).is_none() {
                        return Ok(None);
                    }
                    this.branch_from_prefix(parent, &prefix).await.map(Some)
                }
            })
            .buffered(LIST_HEAD_CONCURRENCY)
            .try_collect::<Vec<_>>();

        let (mut leaves, branches) = futures::future::try_join(leaves, branches).await?;
        leaves.extend(branches.into_iter().flatten());
        Ok(leaves)
    }

    async fn fetch(&self, id: &ObjectId) -> VaultResult<ByteStream> {
        let rel = normalize_id(id)?;
        if rel.is_empty() {
            return Err(VaultError::NotFound(id.to_string()));
        }
        // Run the GET alongside the descendant probe so a plain file streams after one round
        // trip (two requests) instead of a classification pass before the GET. A missing GET is
        // `NotFound` (covering a pure branch), and a GET that exists while `key/` has descendants
        // is ambiguous; drop that unread result rather than streaming either side.
        let key = self.key_for(&rel)?;
        let (result, has_descendant) = futures::try_join!(
            async {
                self.store
                    .get_opts(&key, GetOptions::default())
                    .await
                    .map_err(|error| map_store_error_for_id(id, error))
            },
            self.has_descendant(&key),
        )?;
        if has_descendant {
            return Err(ambiguous_name_error(&rel, "fetch it"));
        }
        let stream_id = id.clone();
        Ok(Box::pin(result.into_stream().map(move |chunk| {
            chunk.map_err(|error| map_store_error_for_id(&stream_id, error))
        })))
    }

    async fn put(&self, object: &mut Object, destination: &ObjectId) -> VaultResult<Object> {
        let name = object.get_name();
        validate_s3_name(&name)?;
        let parent_rel = normalize_id(destination)?;
        if !matches!(object, Object::Root { .. }) {
            // A destination id that names a leaf file would otherwise silently create keys
            // under `a.txt/`, which `get` of the file and `list` would describe differently.
            self.reject_leaf_destination(&parent_rel).await?;
        }
        match object {
            Object::Root { .. } => Err(VaultError::OriginError(
                "Cannot put root object".to_string(),
            )),
            Object::Branch { meta, .. } => {
                let rel = child_relative(&parent_rel, &name);
                match self.resolve(&rel).await? {
                    Resolved::Ambiguous => {
                        return Err(ambiguous_name_error(&rel, "overwrite it"));
                    }
                    Resolved::Leaf(_) => {
                        return Err(VaultError::OriginError(format!(
                            "'{name}' already exists as a file"
                        )));
                    }
                    Resolved::Missing | Resolved::Branch => {}
                }
                let marker = self.marker_key_for(&rel)?;
                self.create_zero_byte_if_absent(&marker, attributes_for(Some(meta), None))
                    .await?;
                let head = self
                    .head(&marker)
                    .await?
                    .ok_or_else(|| VaultError::NotFound(rel.clone()))?;
                Ok(branch_object(&rel, name, metadata_from_head(&head)))
            }
            Object::Leaf { meta, .. } => {
                let rel = child_relative(&parent_rel, &name);
                match self.resolve(&rel).await? {
                    Resolved::Ambiguous => {
                        return Err(ambiguous_name_error(&rel, "overwrite it"));
                    }
                    Resolved::Leaf(head) => {
                        // Never truncate or overwrite existing contents: send replaces them.
                        return Ok(leaf_object(&rel, name, metadata_from_head(&head)));
                    }
                    Resolved::Branch => {
                        return Err(VaultError::OriginError(format!(
                            "'{name}' already exists as a directory"
                        )));
                    }
                    Resolved::Missing => {}
                }
                let key = self.key_for(&rel)?;
                // A `put` creates a zero-byte placeholder; its content hash is the SHA-256 of
                // empty bytes, not any hash the caller attached for the content a later `send`
                // will supply.
                self.create_zero_byte_if_absent(
                    &key,
                    attributes_for(Some(meta), Some(EMPTY_SHA256)),
                )
                .await?;
                let head = self
                    .head(&key)
                    .await?
                    .ok_or_else(|| VaultError::NotFound(rel.clone()))?;
                Ok(leaf_object(&rel, name, metadata_from_head(&head)))
            }
        }
    }

    async fn send(&self, object: &Object, mut payload: ByteStream) -> VaultResult<()> {
        if !matches!(object, Object::Leaf { .. }) {
            return Err(VaultError::OriginError(
                "send: only a leaf object can have its contents written".to_string(),
            ));
        }
        let id = object.get_id();
        let rel = normalize_id(&id)?;
        if rel.is_empty() {
            return Err(VaultError::OriginError(
                "send: cannot write contents to the vault root".to_string(),
            ));
        }
        let key = self.key_for(&rel)?;
        // A plain leaf or a new name has no descendants and can be written after one probe. Only
        // a name with descendants can be refused as a directory/ambiguous, so HEAD the key then
        // just to choose the message (an object at the key plus descendants is ambiguous).
        if self.has_descendant(&key).await? {
            return Err(match self.head(&key).await? {
                Some(_) => ambiguous_name_error(&rel, "write to either"),
                None => VaultError::OriginError(format!(
                    "cannot send contents to '{id}': it is a directory"
                )),
            });
        }
        let meta = object.get_meta();
        // A source-supplied hash can be written before a multipart upload starts because S3
        // fixes metadata then. Invalid values are ignored rather than stored or trusted.
        let supplied_hash = meta
            .as_ref()
            .and_then(|meta| meta.content_hash.as_deref())
            .and_then(content_hash::normalize)
            // A `put` placeholder's hash describes its zero-byte contents; a multipart payload
            // is never empty, so that value is not a claim about this upload. Treat it as
            // absent rather than rejecting a normal `put`-then-`send(&stored)` upload.
            .filter(|hash| hash != EMPTY_SHA256);
        let mut carry: Option<Bytes> = None;
        let first = read_part(&mut payload, &mut carry, self.multipart_part_size).await?;
        let Some(first) = first else {
            // An empty payload is a normal zero-byte object.
            let attributes = attributes_for(meta.as_ref(), Some(EMPTY_SHA256));
            self.store
                .put_opts(
                    &key,
                    PutPayload::new(),
                    PutOptions {
                        attributes,
                        ..Default::default()
                    },
                )
                .await
                .map_err(|error| map_store_error_for_id(&id, error))?;
            return Ok(());
        };

        if !peek_more(&mut payload, &mut carry).await? {
            // The whole payload is already in memory as one part, so hash it before the single
            // put and store the actual value (never a stale supplied one).
            let actual_hash = payload_hash(&first);
            let attributes = attributes_for(meta.as_ref(), Some(&actual_hash));
            self.store
                .put_opts(
                    &key,
                    first,
                    PutOptions {
                        attributes,
                        ..Default::default()
                    },
                )
                .await
                .map_err(|error| map_store_error_for_id(&id, error))?;
            return Ok(());
        }

        let attributes = attributes_for(meta.as_ref(), supplied_hash.as_deref());
        let mut upload = self
            .store
            .put_multipart_opts(
                &key,
                PutMultipartOptions {
                    attributes,
                    ..Default::default()
                },
            )
            .await
            .map_err(|error| map_store_error_for_id(&id, error))?;

        let mut hasher = ContentHasher::new();
        let result: VaultResult<()> = async {
            update_hash(&mut hasher, &first);
            upload
                .put_part(first)
                .await
                .map_err(|error| map_store_error_for_id(&id, error))?;
            loop {
                let Some(part) =
                    read_part(&mut payload, &mut carry, self.multipart_part_size).await?
                else {
                    break;
                };
                update_hash(&mut hasher, &part);
                upload
                    .put_part(part)
                    .await
                    .map_err(|error| map_store_error_for_id(&id, error))?;
            }
            let actual = hasher.finish();
            if let Some(expected) = &supplied_hash
                && &actual != expected
            {
                return Err(VaultError::OriginError(format!(
                    "content hash mismatch for '{id}': metadata says {expected}, \
                     streamed bytes hash to {actual}"
                )));
            }
            upload
                .complete()
                .await
                .map_err(|error| map_store_error_for_id(&id, error))?;
            Ok(())
        }
        .await;

        if result.is_err() {
            // Best effort: the original error is the actionable one, and S3 may reject an abort
            // after a transport failure. Leaving parts behind would cost storage, so try.
            let _ = upload.abort().await;
        }
        result
    }

    async fn storage_location(&self, id: &ObjectId) -> VaultResult<Option<StorageLocation>> {
        let rel = normalize_id(id)?;
        let key = self.key_for(&rel)?;
        Ok(Some(StorageLocation {
            store: self.store_identity.clone(),
            key: key.as_ref().to_string(),
        }))
    }

    async fn delete(&self, id: &ObjectId) -> VaultResult<()> {
        let rel = normalize_id(id)?;
        if rel.is_empty() {
            return Err(VaultError::Reserved("the vault root".to_string()));
        }
        let key = self.key_for(&rel)?;
        match self.resolve(&rel).await? {
            Resolved::Missing => Err(VaultError::NotFound(id.to_string())),
            Resolved::Leaf(_) => self
                .store
                .delete(&key)
                .await
                .map_err(|error| map_store_error_for_id(id, error)),
            Resolved::Branch => {
                let locations = self
                    .store
                    .list(Some(&key))
                    .map(|item| item.map(|meta| meta.location));
                let mut deleted = self.store.delete_stream(locations.boxed());
                while let Some(item) = deleted.next().await {
                    item.map_err(|error| map_store_error_for_id(id, error))?;
                }
                Ok(())
            }
            // Refuse regardless of the caller's view of the kind (including a forced delete):
            // removing either side must never remove the other.
            Resolved::Ambiguous => Err(ambiguous_name_error(&rel, "delete either")),
        }
    }
}

/// The result of classifying one normalized, non-root id. See `OriginS3::resolve`.
enum Resolved {
    /// Nothing exists at the key, its marker, or below its prefix.
    Missing,
    /// Exactly one object exists at the key and the name is not a branch.
    Leaf(HeadInfo),
    /// A branch (marked or implicit) with no object at exactly the key.
    Branch,
    /// An object exists at the key *and* the name is also a branch (a marker exists or the
    /// prefix has descendants).
    Ambiguous,
}

/// The `HEAD` metadata and parsed attributes of one object.
struct HeadInfo {
    meta: ObjectMeta,
    attributes: Attributes,
}

/// Validates an `ObjectId` and normalizes it to a vault-relative path without a leading or
/// trailing `/` (empty for the root). `..`, `.`, empty segments and control characters are
/// refused so an id can never escape the configured key prefix.
fn normalize_id(id: &ObjectId) -> VaultResult<String> {
    let raw = id.as_str();
    let raw = raw.strip_prefix('/').unwrap_or(raw);
    let raw = raw.trim_end_matches('/');
    if raw.is_empty() {
        return Ok(String::new());
    }
    if !valid_segments(raw) {
        return Err(VaultError::InvalidId(id.to_string()));
    }
    if raw.split('/').any(|segment| segment == DIRECTORY_MARKER) {
        // The marker name is internal and filtered from listings; addressing it as a vault
        // object would misread a branch marker as a leaf or escape the intended key.
        return Err(VaultError::InvalidId(id.to_string()));
    }
    Ok(raw.to_string())
}

/// Rejects empty, `.`, `..` and control-character segments. Used for ids and prefixes after
/// their surrounding `/` delimiters have been stripped.
fn valid_segments(value: &str) -> bool {
    value.split('/').all(|segment| {
        !segment.is_empty()
            && segment != "."
            && segment != ".."
            && !segment.chars().any(|c| c.is_ascii_control())
    })
}

/// Normalizes and validates an optional configured prefix into an `object_store` [`StorePath`].
fn parse_prefix(prefix: Option<&str>) -> VaultResult<StorePath> {
    let Some(raw) = prefix else {
        return Ok(StorePath::ROOT);
    };
    if raw.trim().is_empty() {
        return Err(invalid("prefix must not be empty"));
    }
    let normalized = raw.trim_matches('/');
    if normalized.is_empty() {
        return Err(invalid("prefix must not be empty"));
    }
    if !valid_segments(normalized) {
        return Err(invalid(format!(
            "prefix {raw:?} must not contain empty, '.' or '..' segments or control characters"
        )));
    }
    StorePath::parse(normalized)
        .map_err(|error| invalid(format!("prefix {raw:?} is not a valid key prefix: {error}")))
}

/// Validates an object name, adding the object_store key restriction on ASCII control
/// characters and reserving the directory marker name.
fn validate_s3_name(name: &str) -> VaultResult<()> {
    validate_name(name)?;
    if name.chars().any(|c| c.is_ascii_control()) {
        return Err(VaultError::InvalidName(name.to_string()));
    }
    if name == DIRECTORY_MARKER {
        return Err(VaultError::Reserved(format!(
            "the object name {DIRECTORY_MARKER:?} is reserved for S3 directory markers"
        )));
    }
    Ok(())
}

/// Joins a normalized parent id and one child name.
fn child_relative(parent_rel: &str, name: &str) -> String {
    if parent_rel.is_empty() {
        name.to_string()
    } else {
        format!("{parent_rel}/{name}")
    }
}

fn last_segment(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The direct child name of `parent` if `location` is exactly one key segment below it.
fn direct_child_name(parent: &StorePath, location: &StorePath) -> Option<String> {
    let parent = parent.as_ref();
    let raw = location.as_ref();
    let rest = if parent.is_empty() {
        raw
    } else {
        raw.strip_prefix(parent)?.strip_prefix('/')?
    };
    if rest.is_empty() || rest.contains('/') {
        return None;
    }
    Some(rest.to_string())
}

/// Filters a delimiter listing's objects down to its visible direct leaves: hides the branch's
/// own marker and any object whose key is the branch prefix itself, and drops a leaf whose name
/// is also in `branch_names` (the listing's common prefixes). That last rule makes an ambiguous
/// name appear once, as a branch, matching `get`.
fn dedupe_listing_leaves(
    objects: impl IntoIterator<Item = ObjectMeta>,
    branch_key: &StorePath,
    marker: &StorePath,
    branch_names: &BTreeSet<String>,
) -> Vec<ObjectMeta> {
    objects
        .into_iter()
        .filter(|meta| {
            meta.location.as_ref() != marker.as_ref()
                && direct_child_name(branch_key, &meta.location)
                    .is_some_and(|name| !branch_names.contains(&name))
        })
        .collect()
}

fn invalid(message: impl fmt::Display) -> VaultError {
    VaultError::Generic(format!("s3: {message}"))
}

/// Error for an ambiguous name: an object at the key and a branch under the same name. The
/// message uses the vault-relative id, never the internal prefixed key, and tells the user how
/// to resolve it outside nimbus.
fn ambiguous_name_error(rel: &str, operation: &str) -> VaultError {
    VaultError::OriginError(format!(
        "'{rel}' is both a file and a folder in the bucket; nimbus will not {operation}. \
         Remove one of them with another S3 tool."
    ))
}

/// Maps an `object_store` error into the crate's `VaultError`, turning permission/authentication
/// failures into a message that points at credentials and bucket permissions.
///
/// `object_store`/thiserror displays already interpolate their sources into the outer text, so
/// [`error_chain`] adds only causes that are not already visible, once. Note that object_store's
/// retry wrapper still prints the request URI even though the connector strips the inner reqwest
/// URL; that URI contains only the endpoint, bucket and key/query, never credentials or the
/// Authorization header. Credential values never enter these errors.
fn map_store_error(error: object_store::Error) -> VaultError {
    match error {
        object_store::Error::NotFound { path, .. } => VaultError::NotFound(path),
        object_store::Error::InvalidPath { source } => VaultError::InvalidId(source.to_string()),
        object_store::Error::NotSupported { source } => VaultError::Unsupported(source.to_string()),
        object_store::Error::NotImplemented {
            operation,
            implementer,
        } => VaultError::Unsupported(format!("{operation} is not supported by {implementer}")),
        object_store::Error::PermissionDenied { path, .. }
        | object_store::Error::Unauthenticated { path, .. } => VaultError::OriginError(format!(
            "S3 access to {path} was refused — check the AWS credentials and the bucket's \
             permissions"
        )),
        other => VaultError::OriginError(format!("S3 error: {}", error_chain(&other))),
    }
}

/// Maps a store error for an operation keyed by a vault `ObjectId`: a store `NotFound` reports
/// the caller's id rather than the internal prefixed key, while every other error keeps its
/// usual mapping.
fn map_store_error_for_id(id: &ObjectId, error: object_store::Error) -> VaultError {
    match error {
        object_store::Error::NotFound { .. } => VaultError::NotFound(id.to_string()),
        other => map_store_error(other),
    }
}

/// Formats an error chain without repeating text a parent display already contains.
///
/// `object_store`'s wrappers are thiserror enums whose `Display` includes their source, so a
/// naive source walk repeats the retry/HTTP text several times. Append a cause only when its
/// display is not already present in the accumulated text, which keeps the useful inner cause
/// (such as a TLS pin mismatch) exactly once.
fn error_chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        let cause_text = cause.to_string();
        if !cause_text.is_empty() && !text.contains(&cause_text) {
            text.push_str(": ");
            text.push_str(&cause_text);
        }
        source = cause.source();
    }
    text
}

fn leaf_object(rel: &str, name: String, meta: Metadata) -> Object {
    Object::Leaf {
        name,
        id: ObjectId::from(rel.to_string()),
        meta,
    }
}

fn branch_object(rel: &str, name: String, mut meta: Metadata) -> Object {
    // Directories have no payload, so they never carry a content hash even if a marker object
    // acquired one externally.
    meta.content_hash = None;
    Object::Branch {
        name,
        id: ObjectId::from(rel.to_string()),
        meta,
        children: None,
    }
}

/// Adds every chunk of `payload` to `hasher`.
fn update_hash(hasher: &mut ContentHasher, payload: &PutPayload) {
    for chunk in payload.iter() {
        hasher.update(chunk);
    }
}

/// SHA-256 of an in-memory payload's chunks and nothing else.
fn payload_hash(payload: &PutPayload) -> String {
    let mut hasher = ContentHasher::new();
    update_hash(&mut hasher, payload);
    hasher.finish()
}

/// Builds the `object_store` attributes written with an object: content type, the stored
/// modification time and the content hash when present.
///
/// A missing content type is written as the canonical default (`application/octet-stream`)
/// **without** the explicit-content-type metadata marker, so reading it maps back to `None`.
/// An explicitly set content type — including the same spelling — also records
/// `x-amz-meta-nimbus-content-type`, letting the read side return the exact value and preserve
/// a round-trip of `Some("application/octet-stream")`.
fn attributes_for(meta: Option<&Metadata>, content_hash: Option<&str>) -> Attributes {
    let mut attributes = Attributes::new();
    let content_type = meta.and_then(|meta| meta.content_type.clone());
    if let Some(content_type) = &content_type {
        attributes.insert(Attribute::ContentType, content_type.clone().into());
        attributes.insert(
            Attribute::Metadata(Cow::Borrowed(CONTENT_TYPE_METADATA_KEY)),
            content_type.clone().into(),
        );
    } else {
        attributes.insert(
            Attribute::ContentType,
            DEFAULT_CONTENT_TYPE.to_string().into(),
        );
    }
    if let Some(modified) = meta.and_then(|meta| meta.modified) {
        attributes.insert(
            Attribute::Metadata(Cow::Borrowed(MODIFIED_METADATA_KEY)),
            modified.to_rfc3339_opts(SecondsFormat::Nanos, true).into(),
        );
    }
    if let Some(normalized) = content_hash.and_then(crate::content_hash::normalize) {
        attributes.insert(
            Attribute::Metadata(Cow::Borrowed(CONTENT_HASH_METADATA_KEY)),
            normalized.into(),
        );
    }
    attributes
}

/// Reads `x-amz-meta-nimbus-content-sha256`, falling back to a server value that is genuinely
/// SHA-256-shaped (64 hex characters). An MD5 ETag or a multipart ETag with a `-N` suffix is
/// never mistaken for a content hash.
fn content_hash_on_read(attributes: &Attributes, e_tag: Option<&str>) -> Option<String> {
    for (key, value) in attributes {
        if let Attribute::Metadata(name) = key
            && name.eq_ignore_ascii_case(CONTENT_HASH_METADATA_KEY)
            && let Some(hash) = crate::content_hash::normalize(value.as_ref())
        {
            return Some(hash);
        }
    }
    e_tag.and_then(content_hash_from_etag)
}

/// A valid 64-hex ETag (quoted, weak, or `sha256:`-prefixed) as a lowercase SHA-256, otherwise
/// `None`.
fn content_hash_from_etag(e_tag: &str) -> Option<String> {
    let raw = e_tag.trim();
    let raw = raw.strip_prefix("W/").unwrap_or(raw);
    let raw = raw.trim_matches('"');
    let raw = raw.strip_prefix("sha256:").unwrap_or(raw);
    crate::content_hash::normalize(raw)
}

/// Reads the content type back. The explicit-content-type metadata marker wins (so an explicit
/// `application/octet-stream` survives); without it the canonical default written for a missing
/// content type maps to `None`, and any other header value (for example from an object written
/// by another S3 tool) is returned as-is.
fn content_type_on_read(attributes: &Attributes) -> Option<String> {
    for (key, value) in attributes {
        if let Attribute::Metadata(name) = key
            && name.eq_ignore_ascii_case(CONTENT_TYPE_METADATA_KEY)
        {
            let value = value.as_ref();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    let value = attributes.get(&Attribute::ContentType)?.as_ref();
    if value.is_empty() || value == DEFAULT_CONTENT_TYPE {
        None
    } else {
        Some(value.to_string())
    }
}

/// Reads `x-amz-meta-nimbus-modified` if present and valid, falling back to the server's
/// `LastModified`.
fn modified_on_read(attributes: &Attributes, fallback: DateTime<Utc>) -> DateTime<Utc> {
    for (key, value) in attributes {
        if let Attribute::Metadata(name) = key
            && name.eq_ignore_ascii_case(MODIFIED_METADATA_KEY)
            && let Ok(parsed) = DateTime::parse_from_rfc3339(value.as_ref())
        {
            return parsed.with_timezone(&Utc);
        }
    }
    fallback
}

/// Builds crate metadata from a HEAD response (the marker head for a branch, or an object head).
fn metadata_from_head(head: &HeadInfo) -> Metadata {
    Metadata {
        size: Some(head.meta.size),
        content_type: content_type_on_read(&head.attributes),
        modified: Some(modified_on_read(&head.attributes, head.meta.last_modified)),
        content_hash: content_hash_on_read(&head.attributes, head.meta.e_tag.as_deref()),
        extra: Default::default(),
    }
}

/// Fallback metadata from a listing entry whose HEAD failed with `NotFound`.
fn metadata_from_listing(listed: &ObjectMeta) -> Metadata {
    Metadata {
        size: Some(listed.size),
        content_type: None,
        modified: Some(listed.last_modified),
        content_hash: content_hash_on_read(&Attributes::new(), listed.e_tag.as_deref()),
        extra: Default::default(),
    }
}

/// Fills the next part (at most `part_size` bytes) from `stream`, reusing `carry` for bytes
/// already split off a larger chunk. `Ok(None)` means the stream ended with no more bytes.
async fn read_part(
    stream: &mut ByteStream,
    carry: &mut Option<Bytes>,
    part_size: usize,
) -> VaultResult<Option<PutPayload>> {
    debug_assert!(part_size > 0);
    let mut chunks: Vec<Bytes> = Vec::new();
    let mut len = 0usize;
    while len < part_size {
        let chunk = match carry.take() {
            Some(bytes) => bytes,
            None => match stream.next().await {
                None => break,
                Some(Err(error)) => return Err(error),
                Some(Ok(bytes)) => bytes,
            },
        };
        if chunk.is_empty() {
            continue;
        }
        let needed = part_size - len;
        if chunk.len() <= needed {
            len += chunk.len();
            chunks.push(chunk);
            if len == part_size {
                break;
            }
        } else {
            let mut chunk = chunk;
            let head = chunk.split_to(needed);
            chunks.push(head);
            *carry = Some(chunk);
            break;
        }
    }
    if chunks.is_empty() {
        Ok(None)
    } else {
        Ok(Some(PutPayload::from_iter(chunks)))
    }
}

/// Peeks whether the stream still has a non-empty chunk after the part just read, saving that
/// chunk in `carry` when it does. Used to choose a single put vs a multipart upload.
async fn peek_more(stream: &mut ByteStream, carry: &mut Option<Bytes>) -> VaultResult<bool> {
    if carry.as_ref().is_some_and(|bytes| !bytes.is_empty()) {
        return Ok(true);
    }
    *carry = None;
    loop {
        match stream.next().await {
            None => return Ok(false),
            Some(Err(error)) => return Err(error),
            Some(Ok(bytes)) if bytes.is_empty() => continue,
            Some(Ok(bytes)) => {
                *carry = Some(bytes);
                return Ok(true);
            }
        }
    }
}

/// The object store, normalized prefix and stable backing-bucket identity produced from an
/// [`S3Options`] configuration.
struct BuiltBackend {
    store: Arc<dyn ObjectStore>,
    prefix: StorePath,
    store_identity: String,
}

/// Whether `host` names an AWS S3 endpoint, covering the regional, dualstack, FIPS and
/// virtual-hosted (`<bucket>.s3...`) spellings in both the commercial and China partitions.
fn is_aws_s3_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    host == "amazonaws.com"
        || host.ends_with(".amazonaws.com")
        || host == "amazonaws.com.cn"
        || host.ends_with(".amazonaws.com.cn")
}

/// A stable identity for the backing bucket: the bucket name plus the resolved endpoint
/// (validated and normalized, trailing `/` trimmed), except that every AWS S3 endpoint is
/// folded into the same `aws` identity as no explicit endpoint. Different AWS endpoints can
/// name one bucket (region, dualstack/FIPS, virtual-hosted host), so treating them as equal is
/// the safe direction: it can only make overlap checks more conservative. Region and
/// credentials are deliberately excluded for the same reason: AWS bucket names are global, and
/// different credentials still address the same bucket. Other aliases of one non-AWS endpoint
/// (a different scheme, IP versus hostname, DNS alias) are not detected; see the README.
fn store_identity(bucket: &str, endpoint: Option<&reqwest::Url>) -> String {
    let endpoint = endpoint
        .filter(|url| !url.host_str().is_some_and(is_aws_s3_host))
        .map(|url| url.as_str().trim_end_matches('/'))
        .unwrap_or("aws");
    format!("s3:{endpoint}|{bucket}")
}

/// Validates `options` and builds the object store, normalized prefix and backing identity.
/// Credentials, region and endpoint are resolved once here from the process environment and
/// shared profile files.
fn build_backend(options: &S3Options) -> VaultResult<BuiltBackend> {
    let env = credentials::AwsEnv::from_process();
    let home = dirs::home_dir();
    build_backend_with_env(options, &env, home.as_deref())
}

/// The explicit-environment form of [`build_backend`], so tests can exercise the same
/// validation and resolution path with a controlled snapshot instead of mutating the process
/// environment (or racing other tests).
fn build_backend_with_env(
    options: &S3Options,
    env: &credentials::AwsEnv,
    home: Option<&std::path::Path>,
) -> VaultResult<BuiltBackend> {
    let bucket = validate::bucket(&options.bucket)?;
    let prefix = parse_prefix(options.prefix.as_deref())?;
    let option_region = validate::optional_region(options.region.as_deref(), "region")?;
    let option_endpoint = validate::optional_endpoint(options.endpoint.as_deref(), "endpoint")?;
    let option_profile = validate::optional_profile(options.profile.as_deref(), "profile")?;

    // Validate every environment candidate, not just the winning one: a malformed lower-priority
    // value is still a broken config, and catching it here avoids a panic later in reqwest or
    // object_store. Empty environment values were already dropped by `AwsEnv::from_process`.
    let env_region = validate::optional_region(env.region.as_deref(), "AWS_REGION")?.or(
        validate::optional_region(env.default_region.as_deref(), "AWS_DEFAULT_REGION")?,
    );
    let env_endpoint =
        validate::optional_endpoint(env.endpoint_url_s3.as_deref(), "AWS_ENDPOINT_URL_S3")?
            .or(validate::optional_endpoint(
                env.endpoint_url.as_deref(),
                "AWS_ENDPOINT_URL",
            )?)
            .or(validate::optional_endpoint(
                env.endpoint.as_deref(),
                "AWS_ENDPOINT",
            )?);
    let env_allow_http = validate::optional_bool(env.allow_http.as_deref(), "AWS_ALLOW_HTTP")?;

    let resolved = credentials::resolve(env, home, option_profile.as_deref())?;
    let profile_region = validate::optional_region(resolved.region.as_deref(), "profile region")?;
    let profile_endpoint =
        validate::optional_endpoint(resolved.endpoint.as_deref(), "profile endpoint")?;

    let region = option_region.or(env_region).or(profile_region);
    let effective_region = region.clone().unwrap_or_else(|| "us-east-1".to_string());
    let endpoint = option_endpoint.or(env_endpoint).or(profile_endpoint);
    let allow_http = env_allow_http.unwrap_or(false)
        || endpoint.as_ref().is_some_and(|url| url.scheme() == "http");
    let store_identity = store_identity(&bucket, endpoint.as_ref());

    // Build from scratch instead of `AmazonS3Builder::from_env()`: object_store's own reader
    // accepts empty strings as values and keeps unrelated ambient fields (a stray session token
    // or region) alive. Values resolved above are already sanitized and validated.
    let mut builder = AmazonS3Builder::new()
        .with_bucket_name(bucket)
        .with_region(effective_region.clone())
        .with_allow_http(allow_http);
    if let Some(endpoint) = &endpoint {
        builder = builder.with_endpoint(endpoint.as_str().to_string());
    }
    if let Some(creds) = &resolved.credentials {
        builder = builder
            .with_access_key_id(creds.access_key_id.clone())
            .with_secret_access_key(creds.secret_access_key.clone());
        if let Some(token) = &creds.session_token {
            builder = builder.with_token(token.clone());
        }
    }

    let settings = match &options.tls {
        Some(tls) => {
            let request_url = endpoint
                .as_ref()
                .map(|url| url.as_str().to_string())
                .unwrap_or_else(|| format!("https://s3.{effective_region}.amazonaws.com"));
            let trust = tls.resolve([request_url.as_str()])?;
            ClientSettings {
                trust: Some(trust),
                ..Default::default()
            }
        }
        None => ClientSettings::default(),
    };
    builder = builder.with_http_connector(ReqwestConnector::new(settings));
    let store = builder.build().map_err(map_store_error)?;
    Ok(BuiltBackend {
        store: Arc::new(store),
        prefix,
        store_identity,
    })
}

/// Serialised access to the process environment for tests that must exercise the real
/// `AwsEnv::from_process` path (including empty values and stale ambient variables).
#[cfg(test)]
pub(crate) mod test_env {
    use std::{collections::HashSet, ffi::OsString, sync::MutexGuard};

    /// Holds the environment lock, clears every `AWS_*` variable for the duration of a test, and
    /// restores the original values when dropped (including removing vars the test set).
    pub(crate) struct Guard {
        _lock: MutexGuard<'static, ()>,
        saved: Vec<(OsString, OsString)>,
    }

    impl Guard {
        pub(crate) fn set(&mut self, vars: &[(&str, &str)]) {
            for (name, value) in vars {
                // SAFETY: every test using AWS_* variables takes this lock first.
                unsafe { std::env::set_var(name, value) };
            }
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            let saved_keys: HashSet<OsString> =
                self.saved.iter().map(|(key, _)| key.clone()).collect();
            let current: Vec<OsString> = std::env::vars_os()
                .filter(|(key, _)| {
                    key.to_string_lossy().starts_with("AWS_") && !saved_keys.contains(&key.clone())
                })
                .map(|(key, _)| key)
                .collect();
            for key in current {
                // SAFETY: we still hold the lock until this guard drops.
                unsafe { std::env::remove_var(&key) };
            }
            for (key, value) in &self.saved {
                // SAFETY: we still hold the lock until this guard drops.
                unsafe { std::env::set_var(key, value) };
            }
        }
    }

    /// Takes the environment lock and removes all `AWS_*` variables for the test.
    pub(crate) fn lock_and_clear() -> Guard {
        let lock = crate::test_env::lock();
        let saved: Vec<(OsString, OsString)> = std::env::vars_os()
            .filter(|(key, _)| key.to_string_lossy().starts_with("AWS_"))
            .collect();
        for (key, _) in &saved {
            // SAFETY: every test using AWS_* variables takes this lock first.
            unsafe { std::env::remove_var(key) };
        }
        // Point the profile-file readers at a path that does not exist, so a developer's real
        // `~/.aws/credentials` or `~/.aws/config` can't make these tests non-deterministic.
        let missing = std::env::temp_dir().join(format!(
            "nimbus-test-no-such-aws-profile-{}",
            std::process::id()
        ));
        unsafe {
            std::env::set_var("AWS_SHARED_CREDENTIALS_FILE", &missing);
            std::env::set_var("AWS_CONFIG_FILE", &missing);
        }
        Guard { _lock: lock, saved }
    }
}
