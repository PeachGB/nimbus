use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
};

use chrono::{DateTime, Utc};

use crate::{VaultResult, error::VaultError};

/// Checks that `name` is safe to use as one path component on any origin: not empty, not `.` or
/// `..`, and free of `/`, `\` and NUL. Every origin's `put` calls this, because a name is the
/// one piece of a transfer the *other* side controls — without it, a remote listing an object
/// named `../../.bashrc` could have `pull` write outside the destination vault.
///
/// # Examples
///
/// ```
/// use nimbus_vault::object::validate_name;
///
/// assert!(validate_name("notes.txt").is_ok());
/// assert!(validate_name("a#b ?.txt").is_ok());
/// assert!(validate_name("../escape").is_err());
/// assert!(validate_name("/etc/passwd").is_err());
/// assert!(validate_name("..").is_err());
/// assert!(validate_name("").is_err());
/// ```
pub fn validate_name(name: &str) -> VaultResult<()> {
    let bad = name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', '\0']);
    match bad {
        true => Err(VaultError::InvalidName(name.to_string())),
        false => Ok(()),
    }
}

/// Identifies an `Object` within a `Vault`'s origin. Meaning is origin-specific
/// (a relative path for `OriginFileSystem`, an opaque id for `OriginHTTP`, etc).
///
/// # Examples
///
/// ```
/// use nimbus_vault::object::ObjectId;
///
/// let id = ObjectId::from("photos/2024/summer.jpg");
/// assert_eq!(id.as_str(), "photos/2024/summer.jpg");
/// assert!(!id.is_root());
///
/// let root = ObjectId::default();
/// assert_eq!(root.as_str(), "/");
/// assert!(root.is_root());
///
/// // Vault methods accept anything that converts into an ObjectId:
/// let from_string: ObjectId = String::from("notes.txt").into();
/// let from_str: ObjectId = "notes.txt".into();
/// assert_eq!(from_string, from_str);
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
pub struct ObjectId(String);
impl ObjectId {
    /// Borrows the id's underlying string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
    /// Whether this id refers to the vault's root (`"/"`), the `ObjectId::default()` value.
    pub fn is_root(&self) -> bool {
        self.0.as_str() == crate::ROOT_ID
    }
}
impl From<&ObjectId> for ObjectId {
    fn from(id: &ObjectId) -> Self {
        id.clone()
    }
}

impl Default for ObjectId {
    /// Defaults to `"/"`, the conventional root id used when a `VaultConfig` omits `root_id`.
    fn default() -> Self {
        ObjectId(String::from(crate::ROOT_ID))
    }
}
impl std::fmt::Display for ObjectId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl AsRef<str> for ObjectId {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}
impl From<String> for ObjectId {
    fn from(s: String) -> Self {
        ObjectId(s)
    }
}
impl From<&str> for ObjectId {
    fn from(s: &str) -> Self {
        ObjectId(s.to_string())
    }
}
impl From<ObjectId> for String {
    fn from(id: ObjectId) -> Self {
        id.0
    }
}

/// The [`Metadata::extra`] key an origin sets to `"true"` when the object it describes is a
/// symbolic link, so callers can tell a link apart from the entry it points at even when `get`
/// follows the link to report its target's kind and size.
///
/// `OriginFileSystem` sets it for every link, whether or not `get` followed it. A move's source
/// removal checks it and deletes a link as a single entry instead of walking through it, because
/// deleting through an in-root link would remove files outside the moved tree that the link
/// merely points at. Origins that don't set the key are unaffected: its absence means "not known
/// to be a link".
///
/// The key describes the local directory entry, not the object's content: [`Object::compare`]
/// ignores it when falling back to metadata (so pushing an fs vault with a link to an origin
/// that doesn't report the key, such as `crypt`, still sees the file as unchanged), and copies
/// clear it before writing metadata to a destination.
pub const META_SYMLINK: &str = "symlink";

/// Free-form metadata attached to an `Object`, used e.g. by `Object::changed` and
/// `Object::compare` to detect drift between a local and remote copy.
///
/// `content_hash` is an optional SHA-256 of the payload, in 64 lowercase hex characters (see
/// [`crate::content_hash`]). It is part of metadata equality and hashing like every other field,
/// but `Object::compare` gives two equal hashes priority over differing timestamps and sizes.
///
/// # Examples
///
/// ```
/// use nimbus_vault::object::Metadata;
///
/// let mut meta = Metadata::new();
/// meta.set_size(1024)
///     .set_content_type("text/plain".to_string())
///     .set_content_hash("ab".repeat(32))
///     .add_extra("checksum".to_string(), "abc123".to_string());
///
/// assert_eq!(meta.size, Some(1024));
/// assert_eq!(meta.content_type.as_deref(), Some("text/plain"));
/// assert_eq!(meta.content_hash, Some("ab".repeat(32)));
/// assert_eq!(meta.extra.get("checksum").map(String::as_str), Some("abc123"));
/// ```
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Metadata {
    /// Payload size in bytes, if known.
    pub size: Option<u64>,
    /// MIME type of the payload, if known.
    pub content_type: Option<String>,
    /// Last-modified timestamp, if known.
    pub modified: Option<DateTime<Utc>>,
    /// SHA-256 of the payload in 64 lowercase hex characters, if known. Omitted from serialized
    /// JSON when absent so older JSON and fixtures without it keep working.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
    /// Free-form, origin-specific key/value pairs not covered by the fields above.
    pub extra: HashMap<String, String>,
}
impl Metadata {
    /// Builds an empty `Metadata` with every field unset.
    pub fn new() -> Self {
        Metadata {
            size: None,
            content_type: None,
            modified: None,
            content_hash: None,
            extra: HashMap::new(),
        }
    }
    /// Sets `size` and returns `self` for chaining.
    pub fn set_size(&mut self, size: u64) -> &mut Self {
        self.size = Some(size);
        self
    }
    /// Sets `content_type` and returns `self` for chaining.
    pub fn set_content_type(&mut self, ct: String) -> &mut Self {
        self.content_type = Some(ct);
        self
    }
    /// Sets `modified` and returns `self` for chaining.
    pub fn set_modified(&mut self, dt: DateTime<Utc>) -> &mut Self {
        self.modified = Some(dt);
        self
    }
    /// Sets `content_hash` (SHA-256, lowercase hex) and returns `self` for chaining.
    pub fn set_content_hash(&mut self, hash: String) -> &mut Self {
        self.content_hash = Some(hash);
        self
    }
    /// Clears `content_hash` and returns `self` for chaining.
    pub fn clear_content_hash(&mut self) -> &mut Self {
        self.content_hash = None;
        self
    }
    /// Removes the [`META_SYMLINK`] marker from `extra` and returns `self` for chaining.
    ///
    /// The marker describes the source origin's local directory entry, not the object's payload,
    /// so a copy clears it before writing the metadata to another origin. [`Object::compare`]
    /// also ignores it, so a synced file doesn't look changed merely because one side carries it.
    ///
    /// # Examples
    ///
    /// ```
    /// use nimbus_vault::object::{META_SYMLINK, Metadata};
    ///
    /// let mut meta = Metadata::new();
    /// meta.add_extra(META_SYMLINK.to_string(), "true".to_string());
    /// meta.clear_symlink_marker();
    /// assert!(!meta.extra.contains_key(META_SYMLINK));
    /// ```
    pub fn clear_symlink_marker(&mut self) -> &mut Self {
        self.extra.remove(META_SYMLINK);
        self
    }
    /// Inserts a key/value pair into `extra` and returns `self` for chaining.
    pub fn add_extra(&mut self, key: String, val: String) -> &mut Self {
        self.extra.insert(key, val);
        self
    }
    /// Hashes all **metadata** fields (with `extra` sorted by key for stable ordering) for
    /// equality checks.
    ///
    /// Despite the name, this is a hash of the metadata, not of the object's contents. For the
    /// payload's SHA-256, read [`Metadata::content_hash`] (see [`crate::content_hash`]). The
    /// metadata hash includes `content_hash` when present, so two objects whose content hashes
    /// differ also have different metadata hashes.
    pub fn hash_value(&self) -> u64 {
        let mut h = DefaultHasher::new();
        self.hash(&mut h);
        h.finish()
    }

    /// Whether two metadata snapshots agree wherever both carry a value: `size`, `modified`
    /// and `content_hash` are each compared only when both sides have one. A field absent on
    /// either side is treated as unknown, not as a difference.
    ///
    /// [`Object::refreshed`] uses this to decide whether a later `get` can safely fill fields
    /// it omitted from an earlier `list` without mixing the listing's stale timestamp with
    /// fresh bytes. Source-removal checks also use it to decide a leaf is still the one
    /// that was copied when an origin omits a field on one of the two reads.
    ///
    /// # Examples
    ///
    /// ```
    /// use chrono::{TimeZone, Utc};
    /// use nimbus_vault::object::Metadata;
    ///
    /// let mut listed = Metadata::new();
    /// listed.set_size(5).set_modified(Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap());
    /// let mut fresh = Metadata::new();
    /// fresh.set_size(5); // `get` left the modification time out
    /// assert!(listed.agrees_with(&fresh));
    ///
    /// fresh.set_size(6);
    /// assert!(!listed.agrees_with(&fresh));
    /// ```
    pub fn agrees_with(&self, other: &Metadata) -> bool {
        let size_same = match (self.size, other.size) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        };
        let modified_same = match (self.modified, other.modified) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        };
        let hash_same = match (self.content_hash.as_deref(), other.content_hash.as_deref()) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        };
        size_same && modified_same && hash_same
    }
}
impl Hash for Metadata {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.size.hash(state);
        self.content_type.hash(state);
        self.modified.hash(state);
        self.content_hash.hash(state);
        let mut entries: Vec<_> = self.extra.iter().collect();
        entries.sort_by_key(|(k, _)| k.to_string());
        entries.hash(state);
    }
}

/// A node in a `Vault`'s tree: a file-like `Leaf`, a directory-like `Branch`, or the `Root`.
///
/// # Examples
///
/// Objects returned by an origin are typically matched by variant:
///
/// ```
/// use nimbus_vault::object::{Metadata, Object, ObjectId};
///
/// let object = Object::Leaf {
///     name: "notes.txt".to_string(),
///     id: ObjectId::from("notes.txt"),
///     meta: Metadata::new(),
/// };
///
/// match &object {
///     Object::Leaf { name, .. } => println!("file: {name}"),
///     Object::Branch { name, .. } => println!("directory: {name}"),
///     Object::Root { .. } => println!("root"),
/// }
///
/// // or via the variant-agnostic accessors:
/// assert_eq!(object.get_name(), "notes.txt");
/// assert_eq!(object.get_id().as_str(), "notes.txt");
/// assert!(object.get_meta().is_some());
/// ```
#[derive(Serialize, Deserialize, Clone, Debug)]
pub enum Object {
    /// A file-like node with content but no children.
    Leaf {
        /// The leaf's display name (typically the last path component).
        name: String,
        /// The leaf's id within its origin.
        id: ObjectId,
        /// The leaf's metadata.
        meta: Metadata,
    },
    /// A directory-like node with children but no content of its own.
    Branch {
        /// The branch's display name (typically the last path component).
        name: String,
        /// The branch's id within its origin.
        id: ObjectId,
        /// The branch's metadata.
        meta: Metadata,
        /// The branch's children, once known (populated by `Vault::list`).
        children: Option<Vec<ObjectId>>,
    },
    /// The vault's root node; has children but no name/metadata of its own.
    Root {
        /// The root's id (conventionally `ObjectId::default()`, i.e. `"/"`).
        id: ObjectId,
        /// The root's children, once known (populated by `Vault::list`).
        children: Option<Vec<ObjectId>>,
    },
}

/// Selects which `Object` variant to build in `Object::push`.
pub enum ObjectType {
    /// Build a `Object::Leaf`.
    Leaf,
    /// Build a `Object::Branch`.
    Branch,
    /// Build a `Object::Root`; always rejected by `Object::push` since a vault has exactly
    /// one root.
    Root,
}
impl Object {
    /// Builds the canonical root `Object`, with id `"/"` and no known children.
    ///
    /// # Examples
    ///
    /// ```
    /// use nimbus_vault::object::Object;
    ///
    /// let root = Object::root();
    /// assert_eq!(root.get_id().as_str(), "/");
    /// assert!(root.get_meta().is_none());
    /// ```
    pub fn root() -> Self {
        Object::Root {
            id: ObjectId::from(crate::ROOT_ID),
            children: None,
        }
    }
    fn leaf(name: String, id: ObjectId, meta: Metadata) -> Self {
        Object::Leaf { name, id, meta }
    }
    fn branch(name: String, id: ObjectId, meta: Metadata, children: Vec<ObjectId>) -> Self {
        Object::Branch {
            name,
            id,
            meta,
            children: Some(children),
        }
    }
    /// Returns this object's id, regardless of variant.
    pub fn get_id(&self) -> ObjectId {
        match self {
            Object::Root { id, .. } | Object::Leaf { id, .. } | Object::Branch { id, .. } => {
                id.clone()
            }
        }
    }
    /// Overwrites this object's id in place and returns `self` for chaining.
    pub fn with_id(&mut self, obj_id: ObjectId) -> &mut Self {
        match self {
            Object::Root { id, .. } | Object::Leaf { id, .. } | Object::Branch { id, .. } => {
                *id = obj_id;
            }
        }
        self
    }
    /// Overwrites this object's display name in place and returns `self` for chaining. A
    /// no-op for `Object::Root`, which has no name of its own. Since an origin's `put` writes
    /// an object under `get_name()` in the destination, setting a new name before a `put` is
    /// what turns a copy into a rename.
    ///
    /// # Examples
    ///
    /// ```
    /// use nimbus_vault::object::{Metadata, Object, ObjectId};
    ///
    /// let mut object = Object::Leaf {
    ///     name: "notes.txt".to_string(),
    ///     id: ObjectId::from("notes.txt"),
    ///     meta: Metadata::new(),
    /// };
    /// object.with_name("renamed.txt".to_string());
    /// assert_eq!(object.get_name(), "renamed.txt");
    ///
    /// // the root has no name to set
    /// let mut root = Object::root();
    /// root.with_name("ignored".to_string());
    /// assert_eq!(root.get_name(), nimbus_vault::ROOT_NAME);
    /// ```
    pub fn with_name(&mut self, obj_name: String) -> &mut Self {
        match self {
            Object::Leaf { name, .. } | Object::Branch { name, .. } => {
                *name = obj_name;
            }
            Object::Root { .. } => {}
        }
        self
    }
    /// Returns this object's display name, or [`crate::ROOT_NAME`] for `Object::Root`.
    pub fn get_name(&self) -> String {
        match self {
            Object::Leaf { name, .. } | Object::Branch { name, .. } => name.clone(),
            _ => String::from(crate::ROOT_NAME),
        }
    }
    /// Returns this object's metadata, or `None` for `Object::Root` (which has none).
    pub fn get_meta(&self) -> Option<Metadata> {
        match self {
            Object::Leaf { meta, .. } | Object::Branch { meta, .. } => Some(meta.clone()),
            _ => None,
        }
    }
    /// Appends a new child of `object_type` onto `self`, which must be a `Branch`/`Root`.
    ///
    /// # Examples
    ///
    /// ```
    /// use nimbus_vault::object::{Metadata, Object, ObjectId, ObjectType};
    ///
    /// let mut root = Object::root();
    /// root.push(
    ///     ObjectType::Leaf,
    ///     "notes.txt".to_string(),
    ///     ObjectId::from("notes.txt"),
    ///     Metadata::new(),
    ///     None,
    /// )?;
    ///
    /// let children = match &root {
    ///     Object::Root { children, .. } => children.as_ref().unwrap(),
    ///     _ => unreachable!(),
    /// };
    /// assert_eq!(children[0].as_str(), "notes.txt");
    /// # Ok::<(), nimbus_vault::error::VaultError>(())
    /// ```
    ///
    /// Pushing onto a `Leaf`, or pushing an `ObjectType::Root`, both fail with
    /// `VaultError::InvalidMethodCall`:
    ///
    /// ```
    /// use nimbus_vault::{error::VaultError, object::{Metadata, Object, ObjectId, ObjectType}};
    ///
    /// let mut leaf = Object::Leaf {
    ///     name: "notes.txt".to_string(),
    ///     id: ObjectId::from("notes.txt"),
    ///     meta: Metadata::new(),
    /// };
    /// let result = leaf.push(ObjectType::Leaf, "x".to_string(), ObjectId::from("x"), Metadata::new(), None);
    /// assert!(matches!(result, Err(VaultError::InvalidMethodCall)));
    /// ```
    pub fn push(
        &mut self,
        object_type: ObjectType,
        name: String,
        id: ObjectId,
        meta: Metadata,
        children: Option<Vec<ObjectId>>,
    ) -> VaultResult<()> {
        let object = match object_type {
            ObjectType::Leaf => Object::leaf(name, id, meta),

            ObjectType::Branch => Object::branch(name, id, meta, children.unwrap_or_default()),
            ObjectType::Root => {
                return Err(VaultError::InvalidMethodCall);
            }
        };

        match self {
            Object::Branch {
                children: child, ..
            }
            | Object::Root {
                children: child, ..
            } => {
                match child {
                    Some(c) => c.push(object.get_id()),
                    None => {
                        *child = Some(vec![object.get_id()]);
                    }
                }
                Ok(())
            }
            Object::Leaf { .. } => Err(VaultError::InvalidMethodCall),
        }
    }
    /// Compares metadata hashes to detect whether `remote` diverges from `self`.
    /// Returns `false` for objects with no metadata (e.g. `Root`).
    ///
    /// This hashes **all** metadata fields, including [`Metadata::content_hash`], so a content
    /// hash present on only one side is a difference. It is a directionless drift check, not a
    /// sync decision: [`Self::compare`] gives equal content hashes priority over timestamps and
    /// ignores the optional hash field when either side lacks one. Sync uses `compare`.
    ///
    /// # Examples
    ///
    /// ```
    /// use nimbus_vault::object::{Metadata, Object, ObjectId};
    ///
    /// let local = Object::Leaf {
    ///     name: "notes.txt".to_string(),
    ///     id: ObjectId::from("notes.txt"),
    ///     meta: Metadata::new(),
    /// };
    /// let identical = local.clone();
    /// assert!(!local.changed(&identical));
    ///
    /// let mut different_meta = Metadata::new();
    /// different_meta.set_size(42);
    /// let diverged = Object::Leaf {
    ///     name: "notes.txt".to_string(),
    ///     id: ObjectId::from("notes.txt"),
    ///     meta: different_meta,
    /// };
    /// assert!(local.changed(&diverged));
    /// ```
    pub fn changed(&self, remote: &Object) -> bool {
        let (Some(local_meta), Some(remote_meta)) = (self.get_meta(), remote.get_meta()) else {
            return false;
        };
        local_meta.hash_value() != remote_meta.hash_value()
    }

    /// Replaces this object's metadata. A no-op for `Object::Root`, which has none.
    ///
    /// Used before a `send` to carry the *source's* metadata (above all its modification time)
    /// onto the object being written, so the copy ends up comparing equal to its source.
    pub fn set_meta(&mut self, new_meta: Metadata) -> &mut Self {
        if let Object::Leaf { meta, .. } | Object::Branch { meta, .. } = self {
            *meta = new_meta;
        }
        self
    }

    /// Combines this object from an earlier listing with `fresh`, read later from the same
    /// origin, for a copy or sync that lists a tree before fetching its files. A file can be
    /// edited after that listing and before its turn; copying new bytes with the listing's old
    /// metadata (especially its content hash or modification time) would mis-stamp the copy
    /// and make later syncs see it as changed or newer. The later `get` supplies current
    /// metadata, while the listing still owns the name and id the transfer is placing.
    ///
    /// - Two leaves keep the listed name and id and take `fresh` metadata. When they agree
    ///   ([`Metadata::agrees_with`], which compares each field only when both sides carry it),
    ///   fields missing from `fresh` (`size`, `content_type`, `modified` and missing `extra` keys
    ///   other than [`META_SYMLINK`]) are filled from the listing: some origins, such as a
    ///   command origin's `get_cmd`, report less from `get` than from `list`, and dropping the
    ///   modification time would make every later sync recopy the file. A listed `content_hash`
    ///   is never filled in, since `get` didn't confirm it: an origin that verifies uploads would
    ///   refuse new bytes sent under a stale hash, while a missing one only costs a comparison.
    ///   The `META_SYMLINK` marker is never filled from the listing because it describes the
    ///   source's local directory entry, not the copy. When the metadata disagrees, the fresh
    ///   metadata is used alone, so the old time isn't stamped on the new bytes. That needs a
    ///   field both reads carry: if `get` reports only a size, an edit that kept the size can't
    ///   be seen and the copy keeps the listed modification time.
    /// - Any other kind combination returns `fresh` under this object's listed name, so a
    ///   caller can see that a listed file became a folder (or the reverse).
    ///
    /// # Examples
    ///
    /// A changed file keeps its listed name and id but takes the fresh size and content hash:
    ///
    /// ```
    /// use nimbus_vault::object::{Metadata, Object, ObjectId};
    ///
    /// let leaf = |size: u64, hash: &str| {
    ///     let mut meta = Metadata::new();
    ///     meta.set_size(size).set_content_hash(hash.to_string());
    ///     Object::Leaf {
    ///         name: "note.txt".into(),
    ///         id: ObjectId::from("docs/note.txt"),
    ///         meta,
    ///     }
    /// };
    /// let listed = leaf(4, &"aa".repeat(32));
    /// let fresh = Object::Leaf {
    ///     name: "renamed-in-get.txt".into(),
    ///     id: ObjectId::from("other"),
    ///     meta: leaf(6, &"bb".repeat(32)).get_meta().unwrap(),
    /// };
    ///
    /// let refreshed = listed.refreshed(fresh);
    /// assert_eq!(refreshed.get_name(), "note.txt");
    /// assert_eq!(refreshed.get_id(), ObjectId::from("docs/note.txt"));
    /// let meta = refreshed.get_meta().unwrap();
    /// assert_eq!(meta.size, Some(6));
    /// assert_eq!(meta.content_hash, Some("bb".repeat(32)));
    /// ```
    ///
    /// A kind change returns the fresh object under the listed name:
    ///
    /// ```
    /// use nimbus_vault::object::{Metadata, Object, ObjectId};
    ///
    /// let listed = Object::Leaf {
    ///     name: "notes".into(),
    ///     id: ObjectId::from("notes"),
    ///     meta: Metadata::new(),
    /// };
    /// let fresh = Object::Branch {
    ///     name: "different".into(),
    ///     id: ObjectId::from("notes"),
    ///     meta: Metadata::new(),
    ///     children: None,
    /// };
    /// let refreshed = listed.refreshed(fresh);
    /// assert!(matches!(refreshed, Object::Branch { .. }));
    /// assert_eq!(refreshed.get_name(), "notes");
    /// ```
    pub fn refreshed(self, fresh: Object) -> Object {
        match (self, fresh) {
            (
                Object::Leaf {
                    name,
                    id,
                    meta: listed,
                },
                Object::Leaf {
                    meta: mut current, ..
                },
            ) => {
                if listed.agrees_with(&current) {
                    if current.size.is_none() {
                        current.size = listed.size;
                    }
                    if current.content_type.is_none() {
                        current.content_type = listed.content_type;
                    }
                    if current.modified.is_none() {
                        current.modified = listed.modified;
                    }
                    for (key, value) in listed.extra {
                        if key != META_SYMLINK && !current.extra.contains_key(&key) {
                            current.extra.insert(key, value);
                        }
                    }
                }
                Object::Leaf {
                    name,
                    id,
                    meta: current,
                }
            }
            (listed, mut fresh) => {
                fresh.with_name(listed.get_name());
                fresh
            }
        }
    }

    /// Removes the [`META_SYMLINK`] marker from this object's metadata, if any, and returns
    /// `self` for chaining. A no-op for `Object::Root`, which has no metadata.
    pub fn clear_symlink_marker(&mut self) -> &mut Self {
        if let Object::Leaf { meta, .. } | Object::Branch { meta, .. } = self {
            meta.clear_symlink_marker();
        }
        self
    }

    /// Decides what syncing `self` (the source) onto `dest` should do. Unlike
    /// [`Self::changed`], this knows which side is newer, so a sync never overwrites a
    /// destination that was edited after the source.
    ///
    /// - A file and a directory with the same id are a [`SyncDecision::KindMismatch`].
    /// - Two directories are always [`SyncDecision::Same`]: a directory has no content of its
    ///   own, and its children are compared one by one.
    /// - For two files that both carry a content hash ([`Metadata::content_hash`]):
    ///   - equal hashes are `Same`, regardless of differing timestamps, sizes, content types or
    ///     `extra` values;
    ///   - different hashes are **not** `Same`; the comparison falls through to the
    ///     modification times below, so content changed under an unchanged size and timestamp
    ///     is still copied (or reported as a conflict if the destination is newer).
    /// - Otherwise (one or both sides lack a content hash), the previous metadata-only rule
    ///   applies: two files whose other metadata fields (size, content type, modification time
    ///   and `extra`, ignoring [`META_SYMLINK`] because it describes the local entry rather than
    ///   the content) match are `Same`. An origin that strips content hashes, such as `crypt`,
    ///   still compares equal to a hash-bearing source when the rest of the metadata matches.
    ///   If the metadata differs, when both carry a modification time, the later one wins:
    ///   [`SyncDecision::SourceNewer`] or [`SyncDecision::DestNewer`]. Anything else (a missing
    ///   time, equal times with different metadata) is [`SyncDecision::Unknown`], which a sync
    ///   treats as "copy".
    ///
    /// # Examples
    ///
    /// ```
    /// use chrono::{TimeZone, Utc};
    /// use nimbus_vault::object::{Metadata, Object, ObjectId, SyncDecision};
    ///
    /// let file = |hour| {
    ///     let mut meta = Metadata::new();
    ///     meta.set_size(5).set_modified(Utc.with_ymd_and_hms(2026, 1, 1, hour, 0, 0).unwrap());
    ///     Object::Leaf { name: "a".into(), id: ObjectId::from("a"), meta }
    /// };
    /// assert_eq!(file(9).compare(&file(9)), SyncDecision::Same);
    /// assert_eq!(file(10).compare(&file(9)), SyncDecision::SourceNewer);
    /// assert_eq!(file(9).compare(&file(10)), SyncDecision::DestNewer);
    ///
    /// // Equal content hashes mean the same file even when timestamps differ.
    /// let hashed = |hour, hash: &str| {
    ///     let mut object = file(hour);
    ///     let mut meta = object.get_meta().unwrap();
    ///     meta.set_content_hash(hash.to_string());
    ///     object.set_meta(meta);
    ///     object
    /// };
    /// let same_content = "ab".repeat(32);
    /// let other_content = "cd".repeat(32);
    /// assert_eq!(
    ///     hashed(10, &same_content).compare(&hashed(9, &same_content)),
    ///     SyncDecision::Same
    /// );
    /// assert_eq!(
    ///     hashed(10, &other_content).compare(&hashed(9, &same_content)),
    ///     SyncDecision::SourceNewer
    /// );
    /// ```
    pub fn compare(&self, dest: &Object) -> SyncDecision {
        let is_leaf = |o: &Object| matches!(o, Object::Leaf { .. });
        match (is_leaf(self), is_leaf(dest)) {
            (false, false) => return SyncDecision::Same,
            (true, false) | (false, true) => return SyncDecision::KindMismatch,
            (true, true) => {}
        }
        let (Some(src), Some(dst)) = (self.get_meta(), dest.get_meta()) else {
            return SyncDecision::Unknown;
        };
        match (&src.content_hash, &dst.content_hash) {
            // Both sides know the payload hash: that is authoritative for equality.
            (Some(source), Some(destination)) if source == destination => {
                return SyncDecision::Same;
            }
            // Both hashes differ: never treat metadata equality as "same", and fall through to
            // the timestamps below. That catches an edit that kept size and mtime.
            (Some(_), Some(_)) => {}
            // Either side lacks a content hash: use the previous rule, comparing metadata as it
            // was before the optional content-hash field existed. Comparing hash_value() here
            // would make one-sided presence of the field itself look like changed metadata.
            _ => {
                if metadata_eq_without_content_hash(&src, &dst) {
                    return SyncDecision::Same;
                }
            }
        }
        match (src.modified, dst.modified) {
            (Some(s), Some(d)) if s > d => SyncDecision::SourceNewer,
            (Some(s), Some(d)) if s < d => SyncDecision::DestNewer,
            _ => SyncDecision::Unknown,
        }
    }
}

/// Metadata equality as it behaved before the optional [`Metadata::content_hash`] field
/// existed: size, content type, modification time and `extra` (the fields [`Metadata::hash_value`]
/// hashes besides `content_hash`), excluding [`META_SYMLINK`] since it describes the source's
/// local directory entry and destinations may not report it. Used by [`Object::compare`]'s
/// fallback when either side lacks a content hash.
fn metadata_eq_without_content_hash(a: &Metadata, b: &Metadata) -> bool {
    a.size == b.size
        && a.content_type == b.content_type
        && a.modified == b.modified
        && extra_eq_ignoring_symlink(&a.extra, &b.extra)
}

/// Compares two `Metadata::extra` maps without allocating, ignoring [`META_SYMLINK`] on either
/// side. The maps only have to agree once that key is removed.
fn extra_eq_ignoring_symlink(a: &HashMap<String, String>, b: &HashMap<String, String>) -> bool {
    fn comparable_len(extra: &HashMap<String, String>) -> usize {
        extra.len() - usize::from(extra.contains_key(META_SYMLINK))
    }
    comparable_len(a) == comparable_len(b)
        && a.iter()
            .filter(|(key, _)| key.as_str() != META_SYMLINK)
            .all(|(key, value)| b.get(key) == Some(value))
}

/// The outcome of [`Object::compare`]: what syncing a source object onto its destination
/// counterpart should do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncDecision {
    /// Nothing to do: identical files, or two directories.
    Same,
    /// The source was modified after the destination; copy it.
    SourceNewer,
    /// The destination was modified after the source. Copying would lose that newer edit, so
    /// a sync reports a conflict instead (unless forced).
    DestNewer,
    /// Not enough metadata to tell which side is newer; a sync copies.
    Unknown,
    /// One side is a file and the other a directory. Never overwritten, even when forced.
    KindMismatch,
}

#[cfg(test)]
#[path = "tests/object.rs"]
mod tests;
