# nimbus-vault

Library crate for the Nimbus CLI/TUI. Abstracts a remote or local "origin" — a filesystem, a shell command, an HTTP API — behind a single tree-like `Vault` structure, similar to a filesystem, regardless of where the underlying objects actually live.

```bash
cargo add nimbus-vault
```

It's usable on its own: nothing here depends on the frontends, and a `Vault` can be opened from a `vault.toml` (or an `Origin` built without a vault at all, see [Building an origin without a vault](#building-an-origin-without-a-vault)) in a few lines.

[`nimbus-tui`](https://github.com/PeachGB/nimbus/tree/main/crates/tui) (`cargo install nimbus-tui`) is a file manager built on this crate (and [`nimbus-gui`](https://github.com/PeachGB/nimbus/tree/main/crates/gui) the same as a desktop app), and the fastest way to watch every origin type below behave identically from the outside. Between the two sits [`nimbus-core`](https://github.com/PeachGB/nimbus/tree/main/crates/core), the shared core of the frontends: it turns what's here into an application, with a vault registry, a current directory and sessions on top.

> New in 0.4.0 (unreleased): `nimbus-gui`. Until then, build from a checkout: `cargo install --path crates/gui`

> New in 0.4.0 (unreleased): the `s3` and `crypt` origins, `[origin_config.tls]`, optional SHA-256 content hashes in `Metadata` and content-hash conflict detection in `Object::compare`. Until then, depend on the checkout: `cargo add nimbus-vault --path <checkout>/crates/vault`, or `nimbus-vault = { path = "<checkout>/crates/vault" }` in Cargo.toml.

## What's here

- **`vault.rs`** — `Vault`: holds a name, an `Arc<dyn Origin>`, a local `Object` cache (`Mutex<HashMap<ObjectId, Object>>`), and a single root `ObjectId`. `Vault::new(path)` reads a `VaultConfig` from a TOML file at `path` and bootstraps the origin and root id from it. `find(path)` walks a filesystem-style `PathBuf` component by component, calling `list` at each level and matching child names, to resolve it to an `ObjectId` starting from the root. `get` serves from the cache when present, falling back to the origin and caching the result; `list` always hits the origin but caches every child it returns (and updates the parent's cached child-id list, if the parent is itself cached as a `Branch`/`Root`); `delete` evicts an id from the cache. A cache invalidation generation is bumped on every write or eviction (`send`, `delete`, `put`, `rename`, `pull`), so an in-flight `get`, `get_fresh` or `list` that started before a write cannot reinstall stale metadata after it evicted or refreshed it. Reads also take increasing per-entry tickets: an older pending read finishing first cannot overwrite a newer fresh read's result, while read installs (unrelated lists or gets) do not bump the write generation and cannot discard a fresh read's install. `fetch`/`send` stream payloads straight through the origin and are never cached. `advisories()` returns what was worth telling the user when the vault was opened from its config, nested vault configs included (`ConfigAdvisory`: encrypted at rest, a key file readable by others); each frontend decides which to show. `put(object, destination)` writes `object` under `destination` and caches (and returns) the `Object` the origin reports back — not the input — since an origin isn't required to rename `object` in place (see [The `put` contract](#the-put-contract)); on failure, nothing is cached. `pull(id, remote)`/`push(id, remote)` recursively sync `id`'s subtree between this vault's origin and an arbitrary `&dyn Origin`, threading `put`'s returned `Object` through to the following `send` — see [Syncing between origins](#syncing-between-origins) below.
- **`config.rs`** — `VaultConfig`: the on-disk shape of a vault (`name`, an optional `root_id` defaulting to `"/"`, plus an `origin_config`), and `OriginConfig`, a tagged enum (`type = "fs" | "command" | "http" | "s3" | "vault" | "crypt"`, marked `#[non_exhaustive]`, as is `VaultError`) describing how to build the origin declaratively — the `http` variant carries the optional `auth` (`HttpAuth`) and `tls` (`HttpTls`) tables, and the `s3` variant carries an optional `tls` table too; that's why those tables are the variants' last fields: they're the only ones that serialize as TOML tables, and a table has to come after every plain value in the same struct or `VaultConfig::save` fails on a config it just built. `VaultConfig::build(path)` reads and parses the TOML file, resolves its relative paths against the file's directory (`OriginConfig::relative_to`, see [Relative paths in a config](#relative-paths-in-a-config)), and returns the vault's name, root id, and the matching `Box<dyn Origin>`. `OriginConfig::from_file(path)` builds just the `Box<dyn Origin>` from a TOML file containing only the `origin_config` shape (no `name`/`root_id`), for callers that want to talk to an origin directly without opening a `Vault` — see [Building an origin without a vault](#building-an-origin-without-a-vault). `OriginConfig::build(self)` takes `self` by value rather than `&self`, so it moves each variant's fields straight into the `Origin` it constructs instead of cloning them. `VaultConfig::save(path)` writes the config out, creating the parent directory if needed; `VaultConfig::default_dir()`/`default_path(name)` give the conventional location for a new vault's config (see [Where configs live](#where-configs-live)).
- **`object.rs`** — `Object` (`Leaf` / `Branch` / `Root` variants), `ObjectId` (newtype around `String`, defaults to `ROOT_ID` (`"/"`), with `is_root()`), `Metadata` (size, content type, modified time, optional `content_hash` — SHA-256 of the payload in 64 lowercase hex characters — and a free-form `extra` map; `hash_value()` hashes **metadata**, not the payload contents). `content_hash` is omitted from serialized JSON when absent so existing metadata and fixtures without it still deserialize; the hashing/normalizing/streaming helpers live in `content_hash.rs`. `META_SYMLINK` (`"symlink"`) is the public `Metadata::extra` key an origin sets to `"true"` when the object described is a symbolic link even though `get` followed it; `OriginFileSystem` sets it so a move can remove the link itself instead of its target. Sync ignores it when comparing metadata (it describes the source's local entry, not the content), and copies strip it with `Metadata::clear_symlink_marker` before writing metadata to a destination. `Object::push` appends a child id onto a `Branch`/`Root`; `Object::with_id` overwrites an object's id in place (used by origins that rename an object on `put`, e.g. `OriginFileSystem`); `Object::with_name` does the same for the name, which is what turns a copy into a rename — `Origin::put` writes an object under its own `get_name()`, so setting the name before `put` is the only rename primitive there is (both are no-ops for `Root`). `Object::get_name()` returns `ROOT_NAME` (`"##ROOT##"`) for `Root`, which has no real name. `Metadata::agrees_with` compares size, modification time and content hash only when both sides carry each field; `Object::refreshed(self, fresh)` combines a listed leaf with a later `get` (taking fresh metadata when they disagree, filling fields `get` omitted from the listing when they agree, except the content hash and `META_SYMLINK`, which are never taken from a listing; a kind change returns the fresh object under the listed name). `Object::changed(remote)` compares `hash_value()` on both sides' metadata to detect drift between a local and remote copy of the same object, returning `false` if either side has no metadata (e.g. `Root`); because `hash_value()` includes `content_hash`, a hash present on only one side counts as a difference there, unlike `Object::compare`'s one-sided fallback.
- **`origin/mod.rs`** — the `Origin` trait (`fetch`, `list`, `get`, `put`, `send`, `delete`, the optional `rename`, `local_root`, `local_path` and `storage_location`, plus `Send + Sync`) that every backend implements, plus `StorageLocation` for overlap checks between vaults in one flat backing store.
- **`origin/fs.rs`** — `OriginFileSystem`: origin backed by a directory on disk. `ObjectId`s are relative paths under `root`. `put` resolves the object's path as `{destination}/{name}`, renames the object in place (via `Object::with_id`) to that path, and creates the file/directory (`put` creates, `send` fills in). Names are validated and every id is resolved inside `root`, symlinks included (see [Symlinks](#symlinks-in-fs-vaults)). `put` creates a missing file but **never truncates** an existing one. `send` replaces contents **atomically**: it writes a hidden sibling temp file (`.nimbus-tmp.*`, which `list` hides), fsyncs it, gives it the object's `modified` time if there is one, renames it over the destination, and fsyncs the directory. Readers see the old contents or the complete new ones, never a mix, and a failed or interrupted transfer leaves the destination untouched. `fsutil::atomic_write` is the same pattern for small files: configs and the session state. `get`/`list` expose each file's SHA-256 as `Metadata::content_hash` (directories and unfollowed links have none), and flag every symlink with `META_SYMLINK` in `Metadata::extra` whether or not `get` followed it; `send` computes the hash while bytes stream through. The hash is cached in a hidden sibling `.nimbus-hash.<name>` JSON file keyed to the file's stat identity (Unix dev/ino/size/mtime/ctime, so an external edit that restores size and mtime still invalidates it; Windows creation time/size/mtime, so a replacement is detected even with the same size and mtime; elsewhere size+mtime, with that portable limitation; an in-place edit preserving size and mtime on Windows remains a limitation). Sidecar names are reserved and hidden case-insensitively from `list` (using the platform's path component rules, so `\` counts on Windows), and sidecars are recognized by content, not by name alone: only a small regular file holding exactly the sidecar JSON shape counts as cache. Anything else at a sidecar name, such as a user file that predates the cache, is left untouched (never overwritten, renamed over or removed) — that file simply gets no cached hash and is hashed on every `get`/`list`, though the name stays reserved and hidden. New sidecars are published with a no-replace move (a no-replace rename, or a hard link where that is unavailable), so a crash never leaves a half-written one behind. Recognized sidecars are never followed as symlinks, are removed on delete and re-keyed on rename, and are replaced only after a successful `send` whose destination still matches the post-rename file's identity and ctime (a concurrent replacement or in-place edit leaves no stale sidecar; Windows uses a weaker creation-time+length+mtime fallback because stable file indices are unavailable there). On Unix, a narrow TOCTOU window remains between the rename and the immediate post-rename stat: an in-place same-length/same-mtime edit during that single call could be captured into the new stamp. A missing or stale cache entry is recomputed lazily.
- **`origin/command.rs`** — `OriginCommand`: origin backed by shell commands, one per operation (`fetch_cmd`, `list_cmd`, `get_cmd`, `put_cmd`, `send_cmd`, `delete_cmd`). Every command runs under `sh -c` (so on Windows it needs a POSIX `sh` on `PATH`, for example Git Bash's) and is `{placeholder}`-templated with the object id, name, metadata and kind, plus arbitrary `extra_vars` (guarded by an internal `futures::lock::Mutex`, since `put` needs to set a `destination` var without requiring `&mut self`); `list`/`get` expect the command's stdout to be JSON matching `Object`, whose `Metadata` may include an optional `content_hash` that round-trips through serde (there is no content-hash template placeholder). `put` runs `put_cmd`, then re-`get`s `"{destination}/{name}"` to return the stored `Object` — it does **not** rename the input object in place, unlike `OriginFileSystem`. See [Command templating](#command-templating) for which placeholders reach which template.
- **`origin/http.rs`** — `OriginHTTP`: origin backed by a REST-ish HTTP API. `base_url` plus a `{id}`-templated path per operation (`fetch_url`, `list_url`, `get_url`, `put_url`, `send_url`, `delete_url`). Every URL is `base_url` (trailing `/` trimmed) followed by that operation's template with `{id}` substituted. `get`/`list` are `GET`s deserialized as JSON; `fetch` streams the response body; `put` `PUT`s the `Object` as JSON to `put_url` — with `{id}` filled in from the **destination**, not the object — then re-`get`s `"{destination}/{name}"` to return the stored `Object` (again, without mutating the input); `send` `PUT`s the payload stream as the request body of `send_url` (templated with the object's own id), with optional `x-nimbus-modified` and `x-nimbus-content-hash` headers; `delete` is a `DELETE`. `get` also fills a missing `content_hash` from `x-nimbus-content-hash` or a valid 64-hex `ETag` (an MD5 ETag is ignored; a list response's ETag is never applied to every entry). `rename` normalizes its returned object's content hash the same way as `get`, including header/ETag sources and clearing a directory's hash. Any non-2xx response becomes a `VaultError`, with 404 mapped to `NotFound` and 401/403 to an error naming `[origin_config.auth]`, since that's where the cause is. Credentials come from `HttpAuth` (`with_auth`, or an `[auth]` table inside `[origin_config]`) and are attached in the one place every request passes through, so an operation added later can't forget to authenticate — see [Authenticating an HTTP origin](#authenticating-an-http-origin). An `https://` server no public CA vouches for is trusted through `[origin_config.tls]` (see [TLS](#tls-origin_configtls)), and an optional `rename_url` enables native moves (see [Moving and renaming](#moving-and-renaming)).
- **`origin/s3/`** — `OriginS3`: origin backed by an S3-compatible object store (AWS S3, Cloudflare R2, Backblaze B2, MinIO) through the `object_store` crate's S3 protocol and SigV4 signer. Directories are virtual key prefixes listed with the `/` delimiter; an empty directory is a zero-byte `.nimbus-dir` marker object hidden from listings (see [S3-compatible storage](#s3-compatible-storage-type--s3)). Modification times are stored in `x-amz-meta-nimbus-modified` and SHA-256 content hashes in `x-amz-meta-nimbus-content-sha256`, both read back by `get` and `list`, and a missing content type round-trips as a canonical default that reads back as `None`. `send` streams in bounded parts (5 MiB by default): one `PutObject` for a small payload, a multipart upload for a larger one, aborting the upload on error without touching the old object. Single-part and zero-byte writes compute and store the actual SHA-256; multipart writes take a source-provided hash in the upload metadata and verify the streamed bytes against it before completing (a mismatch aborts), and store no hash when none was supplied because S3 cannot change metadata after initiation. Credentials come from the standard `AWS_*` environment variables or the shared profile files, and `endpoint` selects R2/B2/MinIO/another S3-compatible service; `tls` uses the same trust settings as `http`. S3 has no rename, so `Origin::rename` keeps the default `Unsupported`. `storage_location` reports a bucket identity built once at open from the bucket name and resolved endpoint, with all AWS S3 endpoints (`*.amazonaws.com` / `*.amazonaws.com.cn`) treated as one AWS identity and region and credentials excluded, plus the full key including the vault's configured prefix. Other aliases of one non-AWS endpoint (a different scheme, IP versus hostname, or a DNS alias) remain distinct, so overlap checks can miss them. The module's private helper split is `s3/connector.rs` (an `object_store` `HttpConnector` over the same `reqwest` client as `http`, without `object_store`'s `reqwest`/`aws-lc-rs` feature) and `s3/credentials.rs` (profile INI parsing and precedence).
- **`origin/http_client.rs`** — the shared `reqwest` client settings (connect/read timeouts and `[origin_config.tls]` trust) used by both `OriginHTTP` and `OriginS3`, so there is one TLS stack and one set of timeout rules.
- **`origin/vault.rs`** — `OriginVault`: origin backed by another `Vault` (held as `Arc<Vault>`). Every trait method forwards to the wrapped vault, except `get`, which calls the wrapped vault's `get_fresh` so an origin's `get` returns authoritative current metadata rather than a snapshot-time cache entry filled by an earlier `list` — see [Using a vault as an origin](#using-a-vault-as-an-origin).
- **`origin/crypt.rs`** — `OriginCrypt`: another origin's objects encrypted at rest with the `crypt` core. `send` encrypts (a fresh object key every time), `fetch` decrypts, `list`/`get` turn stored sizes into plaintext sizes without reading anything, and a leaf `put` stores an encrypted empty payload straight away; deletes and moves pass through. Content hashes never pass through: `get`/`list`/`put`/`rename` clear `Metadata::content_hash` (and `send` strips any supplied one), because the inner origin hashes ciphertext while this origin exposes plaintext; crypt compares fall back to the metadata/mtime rule. A marker object, `.nimbus-crypt` at the inner root, holds an encrypted known value: it is checked before the first operation and written by the first write, so a different key is refused (`WrongKey`) before anything is read or written. Listings hide it. See [Encrypted vaults](#encrypted-vaults-type--crypt).
- **`error.rs`** — `VaultError` (`thiserror`-based) / `VaultResult<T>`, the error type used across the crate. `NotFound` carries the id/url/name that wasn't found; `Io`, `Json`, `Toml`, and `HTTP` wrap the corresponding std/serde/toml/reqwest errors via `#[from]`.
- **`secret.rs`** — `Secret`: a string for credentials (the daemon's bearer token, an `http` origin's inline `token` and the header built from it). Its `Debug` prints `<redacted>`, it serializes as the plain string so configs are unchanged, and it has no `==`: `Secret::matches` compares in constant time, and `expose()` hands out the value where it's needed.
- **`parse.rs`** — `parse_toml(raw, path)`, used by every config loader in the workspace (vault configs, `cli_config.toml`, the session file, `daemon_config.toml`). A file that doesn't parse becomes a `ConfigParseError` (`<path>: <kind> at line L, column C`) naming the file, line, column and the kind of mistake (syntax error, wrong type, …). The only name it ever carries is a missing field's, which comes from the schema, never from the file; it never copies a key, a value or a source line (an unknown key is the user's text, and a token pasted on its own line parses as one): the TOML parser's message quotes the offending line and serde's quotes the offending value, and a config can hold a token. For a mistake inside a sub-table, the line and column point at the header of the enclosing table serde reads as a whole (for a vault config, `[origin_config]`), because that is the span toml reports. `VaultError::Toml` carries it.
- **`crypt/`** — encryption at rest, used by `origin/crypt.rs`: `CryptKey` (a 32-byte master key with a `nimbus-crypt-key-1:` text form, wiped on drop, redacted in `Debug`), streaming `encrypt`/`decrypt` and in-memory `encrypt_bytes`/`decrypt_bytes`, and `plaintext_len`/`ciphertext_len`, which convert sizes without reading an object. ChaCha20-Poly1305 and HKDF-SHA256 come from `ring`, already in the tree for TLS. The normative format spec (byte layout, key derivation, chunking, sizes, what stays visible) is in the module docs of `crypt/mod.rs`, so an object can be decrypted without nimbus. Frozen test vectors are cross-checked against an independent RustCrypto implementation.

## Origin trait

```rust
#[async_trait::async_trait]
pub trait Origin: Send + Sync {
    async fn fetch(&self, id: &ObjectId) -> VaultResult<ByteStream>;
    async fn list(&self, id: &ObjectId) -> VaultResult<Vec<Object>>;
    async fn get(&self, id: &ObjectId) -> VaultResult<Object>;
    async fn put(&self, object: &mut Object, destination: &ObjectId) -> VaultResult<Object>;
    async fn send(&self, object: &Object, payload: ByteStream) -> VaultResult<()>;
    async fn delete(&self, id: &ObjectId) -> VaultResult<()>;
    // Optional: the default answers `Unsupported`, and callers fall back to copy + delete.
    async fn rename(
        &self,
        id: &ObjectId,
        new_parent: &ObjectId,
        new_name: &str,
    ) -> VaultResult<Object>;
    // Optional: the effective canonical local folder for an id such as a vault root, validated
    // with the origin's own path/containment rules. The default is `None`; `OriginFileSystem`
    // resolves its configured root plus the id, and wrapped origins (`OriginVault`/`OriginCrypt`)
    // delegate the outer id.
    fn local_root(&self, id: &ObjectId) -> VaultResult<Option<PathBuf>>;
    // Optional: the backing store and full key for overlap checks. The default is `None`;
    // `OriginS3` reports it, and wrapped origins (`OriginVault`/`OriginCrypt`) delegate it.
    async fn storage_location(&self, id: &ObjectId) -> VaultResult<Option<StorageLocation>>;
}
```

`ByteStream` is a boxed, pinned stream of `VaultResult<Bytes>` — used for both reading (`fetch`) and writing (`send`) object payloads without buffering the whole thing in memory.

`StorageLocation` pairs a backing-store identity with the full key of an object, for checking whether two vaults over one flat storage space overlap. `OriginS3` reports the bucket identity and the full key including its configured prefix, while local origins use `Origin::local_path` instead. `StorageLocation::contains` is segment-aware: `docs` contains `docs` and `docs/report`, but not `docs2/report`, and an empty key is the bucket root. `OriginVault` and `OriginCrypt` delegate `local_root`, `local_path` and `storage_location` to their wrapped origin; `OriginCrypt` keeps object ids and names one-to-one with its inner origin.

## The `put` contract

`put(object, destination)` writes `object` under the directory-like `destination`, and returns the `Object` as it now exists at the origin. Callers should always use **the returned `Object`**, not `object` itself, for anything downstream (caching, choosing where to `send` a leaf's payload, etc.) — an origin is allowed, but not required, to rename `object` in place via `Object::with_id`:

- `OriginFileSystem` renames `object` in place to `"{destination}/{name}"` (so `object.get_id()` is accurate after the call) *and* returns a matching clone.
- `OriginHTTP`/`OriginCommand`/`OriginS3` leave the input `object` untouched and instead compute `"{destination}/{name}"`, re-fetch it (via `get` or a HEAD), and return that.

`Vault::put` and `Vault::pull`/`Vault::push` follow this contract: they cache and act on `put`'s return value, and only cache on success. Passing the stale input object to a later `send`/cache-insert (instead of the value `put` returned) is the most likely bug to reintroduce if this file changes again — the `RenamingOrigin` test mock in `vault.rs` (used by `put_caches_under_the_returned_id_not_the_input_id`, `put_does_not_cache_when_origin_put_fails`, and the `pull`/`push` "sends to the id put actually returned" tests) exists specifically to catch it, by mimicking `OriginHTTP`/`OriginCommand`'s no-mutation behavior.

## Syncing between origins

`Vault::pull(id, remote)` and `Vault::push(id, remote)` recursively sync the subtree rooted at `id` between this vault's own origin and any other `&dyn Origin`:

```rust
// bring the vault's local origin up to date with `remote`, starting at the vault's root
vault.pull(&root_id, remote.as_ref()).await?;

// push the vault's local subtree out to `remote`
vault.push(&root_id, remote.as_ref()).await?;
```

Both run the same walk (`sync_tree`) with the roles swapped: `pull` reads from `remote` and writes to `self`, `push` the other way round. For every child of the source, one `list` level at a time:

1. Validate its name (`object::validate_name`), so a hostile listing can't write outside the destination.
2. Look up the same id on the destination, **uncached**. `NotFound` means it doesn't exist there yet. Any other error aborts the sync.
3. Decide with `Object::compare(source, destination)`. If the source is a leaf and that decision is not `Same`, re-read it with `src.get`, combine it with the listing via `Object::refreshed` (fresh metadata alone when the two disagree; when they agree, fields `get` omitted are filled from the listing, except the content hash, which is never taken from a listing), clear its symlink marker, and decide **again** from the refreshed object (a `Same` reached only because `get` omitted a content hash the listing had doesn't count, so differing content is still copied) before any conflict is recorded or any bytes are fetched. Unchanged files cost no extra request; every other source leaf costs one extra `get` per sync. A leaf that became a directory follows the directory path below with its kind recomputed, and a `get` error propagates like `fetch`'s (`InvalidId` for a link leaving the vault becomes the existing skipped conflict). Then:
   - **missing** or `SourceNewer`/`Unknown`: copy. `put`, then `fetch` from the source and `send` to **the `Object` `put` returned** (see [The `put` contract](#the-put-contract)), carrying the **refreshed source's metadata** so the copy keeps its content hash and modification time;
   - `Same`: skip, counted as unchanged;
   - `DestNewer`: skip and record a conflict, because the destination was edited after the source. `SyncOptions { force: true }` (`pull_with`/`push_with`) overwrites instead;
   - `KindMismatch` (a file on one side, a directory on the other): always a conflict, even when forced.
4. Directories are created if missing and recursed into.

`Object::compare` uses the optional `Metadata::content_hash` when both leaves have one: equal hashes are `Same` regardless of differing mtime, size, content type or `extra` (so a re-touched or re-copied file is not a false conflict or wasted copy); different hashes are never `Same` and fall through to the old mtime rule (`SourceNewer`/`DestNewer`, or `Unknown` when times are equal/missing), so a content change that kept size and mtime is still copied or reported as a conflict. If either side lacks a hash (e.g. a `crypt` origin or an old command origin), compare uses the previous metadata rule (size, content type, modification time and `extra`, ignoring the optional hash field) and then mtime. Directories and `KindMismatch` are unchanged, and sync never overwrites silently.

Both return a `SyncReport { copied, unchanged, conflicts }` (its `Display` is the one-line summary the CLI prints). Because copies keep the source's modification time and content hash (`OriginFileSystem::send` applies the time and computes/caches the plaintext SHA-256; `OriginHTTP` passes both as the `x-nimbus-modified` and `x-nimbus-content-hash` headers, which `nimbus-daemon` honours; `OriginS3::send` stores them in `x-amz-meta-nimbus-modified` and `x-amz-meta-nimbus-content-sha256`), running the same `push` or `pull` twice transfers nothing the second time.

A failed copy removes the empty placeholder it created. When a destination file was missing before the sync, sync records what `put` created (an empty file, object or sealed payload on the fs, crypt, S3 and daemon-backed HTTP origins) and, if `send` then fails, deletes it only if it is still an untouched zero-byte leaf whose size and modification time match that snapshot. An existing destination file is never deleted (its old bytes stay in place because `send` is atomic), and a placeholder another writer filled in is left alone. This lets a retry or a later pull copy the file instead of treating the placeholder as a newer destination conflict. The cleanup is best effort: a process killed mid-copy, or a placeholder left by an earlier version, still shows up as "newer at the destination" and needs a forced sync or deleting the empty file by hand.

`Object::changed` (any metadata difference, no direction) is still there for callers that want it, but sync no longer uses it.

## Moving and renaming

`Origin::rename(id, new_parent, new_name)` moves an object in one step. The default implementation returns `VaultError::Unsupported`. `OriginFileSystem` implements it as a single `rename(2)`, which is atomic and instant for a tree of any size. `OriginVault` delegates. `OriginHTTP` and `OriginCommand` support it only when configured with an optional `rename_url` (`POST`, body `{"destination", "name"}`, served by `nimbus-daemon` at `/rename/{id}`; a `501` answer means unsupported) or `rename_cmd` (`{id}`, `{destination}`, `{name}`). `OriginS3` has no native rename and always returns `Unsupported`. Callers (`nimbus-core`'s `mv`/`rename`) try native rename before copying, preferring `rename_no_replace` when replacement isn't allowed, and fall back to copying and then removing only the copied source items (guided by the copy's snapshot, which refreshes each child leaf with one extra `get` per file before placing it, keeping items added after the listing or changed after their own refresh and reporting partial completion) only on `Unsupported`. That fallback deletes its partial copy if it fails partway.

`Origin::rename_no_replace` is the separate atomic operation used first by the App's `rename`
and same-vault moves that aren't allowed to replace a file.
`fs` uses the platform's exclusive rename on Linux, Windows and macOS, and maps cross-filesystem
moves and unsupported rename/no-replace errors (`EXDEV`, `ENOSYS`, `EOPNOTSUPP`/`ENOTSUP`, or
`EINVAL` from the no-replace syscall on an unsupported filesystem) to `VaultError::Unsupported`,
so callers take their copy fallback instead of failing; collisions still fail as `OriginError`. The vault and crypt wrappers delegate
the capability. Custom and remote origins that don't implement it still have a race between
checking and writing. On Windows, the `fs` origin also refuses device names such as `CON.txt`,
alternate-stream names such as `a:b`, and other invalid Win32 path components.

An implementation must never replace a directory, or replace anything with a directory. Replacing a file with a file is allowed, and callers decide whether they want that. On a case-insensitive filesystem (macOS and Windows), a rename that changes only the case of a directory's name finds the source itself at the new spelling; that is the same entry, not a clash, and is allowed.

## Symlinks in `fs` vaults

`OriginFileSystem` resolves symlinks before acting and refuses (`VaultError::InvalidId`) any operation whose real path leaves the root. Reading, listing or creating *through* a link (`docs -> /etc`, then `docs/passwd`) is refused. A dangling link is never written through. Links themselves still show up in listings and can be described, deleted (the link, never its target) or renamed. Links that point elsewhere inside the vault work as before.

## HTTP timeouts

`OriginHTTP` gives up connecting after 10 s, and fails a request that receives nothing for 60 s. The second is an idle timeout, not a total one, so a large transfer that keeps moving is never cut off. `OriginS3` shares the same client settings (including `[origin_config.tls]`) through `origin::http_client`.

## Command templating

`OriginCommand` substitutes `{placeholder}`s into each template before running it under `sh -c`
(on Windows, `sh` must be on `PATH`). Which placeholders are available depends on the operation,
because `put`/`send` are handed an `Object` while everything else is handed only an id:

| Template | Gets |
|----------|------|
| `list_cmd`, `fetch_cmd`, `get_cmd`, `delete_cmd` | `{id}` + configured `extras` + `{config_dir}` |
| `put_cmd`, `send_cmd` | `{id}`, `{name}`, `{size}`, `{content_type}`, `{modified}`, `{kind}`, `{destination}`, the object's own `meta.extra`, + configured `extras` + `{config_dir}` |

`{config_dir}` is the absolute directory of the config file the origin was loaded from, set
when the file is read (`VaultConfig::build`, `OriginConfig::from_file`). It is the one
placeholder also expanded **inside** `extras` values, so `root = "{config_dir}/data"` keeps a
command vault's data next to its config wherever nimbus runs. Nothing else in `extras` is
interpreted: they're plain strings, and nimbus can't know which ones are paths. `config_dir`
is reserved, so an extra with that name is an error. Like every placeholder it is shell-quoted
where a template uses it (see [Values are shell-quoted](#values-are-shell-quoted)). A config
built in code with `OriginConfig::build` has no file, so no `{config_dir}`.

`{kind}` is `leaf` or `branch`. Without it a `put_cmd` has no way to tell whether it is being
asked to create a file or a directory, which makes `mkdir` impossible to implement against a
command origin.

`{destination}` is the parent id `put` was called with, and is **refreshed on every call**.
`extra_vars` outlives the operation, so recording it once and reusing it would silently send every
later `put` to wherever the first one happened to go. That it reaches `send_cmd` at all is a
side effect of the same lifetime — `send` never sets it, so it holds whatever the last `put` left
behind, and a `send_cmd` run before any `put` finds the literal `{destination}` still in the
string. `send_cmd` templates are better written against `{id}`, which is always the object's own.

The object's own `meta.extra` is applied before the configured `extras`, so a per-object value
beats a config default.

### Values are shell-quoted

Every substituted value is inserted as **one literal shell word**. Values made only of
`[A-Za-z0-9_@%+:,./-]` go in as they are; anything else is wrapped in single quotes (an empty value
becomes `''`). Ids and names come from the other side of a transfer, and before this a file
named `x'; touch INJECTED; echo '` ran `touch INJECTED`.

Adjacent quoted pieces join into one word, so placeholders still compose inside paths:

```toml
fetch_cmd = "cat {root}/data/{id}"   # root = "/my data", id = "a b.txt"
                                     # → cat '/my data'/data/'a b.txt'
```

**Don't put quotes around a placeholder in the template.** `"{name}"` would pass the quote
characters through literally (`"'a b'"`). Write `{name}` on its own. A placeholder inside a
single-quoted string, as in `echo '{"id":"{id}"}'`, works only for plain values like
`file.txt`. For anything else, build the string in a script that takes the value as an argument.

Breaking change in 0.3.0: templates that wrapped placeholders in quotes need those quotes removed.

### `fetch_cmd` failures

`fetch` checks `fetch_cmd`'s exit status once its output ends. If the command exits non-zero, the
stream ends with an error carrying its stderr, so a half-finished fetch is never taken for the
whole object. (Destinations written through `OriginFileSystem::send` then discard the partial
data and keep their old contents.)

## Object names and ids

Every origin's `put` calls `object::validate_name` on the object's name. A name must be exactly
one path component: not empty, not `.` or `..`, and free of `/`, `\` and NUL. Otherwise `put`
fails with `VaultError::InvalidName`. `OriginFileSystem` also refuses any id that resolves outside
its root (`..` segments, absolute paths, NUL) with `VaultError::InvalidId`; `OriginS3` refuses the
same shapes (and empty segments, so nothing escapes its configured key prefix) before building a
key. Without these checks a remote listing an object named `../../.bashrc` could make `pull`
write outside the vault.

`OriginHTTP` percent-encodes ids in URLs (`a#b` → `a%23b`), so `#`, `?`, `%` and spaces reach the
server intact. Servers must percent-decode the path, as `nimbus-daemon` and the test `server.py`
do.

## Where configs live

`config_home()` returns `.nimbus` under the platform config directory (`$XDG_CONFIG_HOME` on
Linux), falling back to the temp directory. It's defined here rather than in each binary so the
CLI's own config and the vault configs written by the creator wizard can't drift apart —
[`nimbus-core`](https://github.com/PeachGB/nimbus/tree/main/crates/core)'s `CliConfig::path()` calls it too.

- `VaultConfig::default_dir()` — `<config_home>/vaults`, where new vault configs go.
- `VaultConfig::default_path(name)` — `<config_home>/vaults/<name>.toml`.

`VaultConfig::save` creates the parent directory as needed, since that directory doesn't exist
until the first vault is created. It writes through, so **callers are responsible for refusing to
overwrite** anything they didn't mean to — the creator wizard checks before saving, because its
default path is derived from the vault name and reusing a name would otherwise destroy the
existing config.

## Relative paths in a config

A relative path in a config file resolves against **the directory of the file that contains
it**, not the current directory, so a config means the same thing wherever the program
starts. Absolute paths are used as they are, and `~` is not expanded. The fields:

- `fs`: `root`
- `vault`: `path` (the inner config then resolves its own paths against *its* directory, so a
  chain of nested vaults works however the files are laid out)
- `http`: `[origin_config.auth]` `token_file` and `[origin_config.tls]` `ca_file`
- `s3`: `[origin_config.tls]` `ca_file`
- `crypt`: `key_file`, and the `[origin_config.inner]` origin's own paths, against the same
  directory
- `command`: none, since `extras` are plain strings; use `{config_dir}` (see
  [Command templating](#command-templating))

Resolution happens once, when the file is read: `VaultConfig::build` and
`OriginConfig::from_file` call `OriginConfig::relative_to(fsutil::config_dir(path))` before
building. Only that resolved copy is built, so `VaultConfig::save` writes paths exactly as they
were given and never turns a relative path into an absolute one. `OriginConfig::build` on its
own resolves nothing: a config built in code keeps the meaning its paths have for the current
directory, and `relative_to` is there for a caller that wants the file behaviour.
`fsutil::config_dir` and `fsutil::resolve_against` are the two helpers behind it, shared with
the CLI and the daemon for their own config files. `fsutil::same_entry_no_follow` and
`fsutil::open_directory_nofollow` provide entry identity and symlink-safe directory opening
(using per-architecture flags on Linux/macOS via `rustix`) for alias checks and private
directories.

> New in 0.4.0 (unreleased): before it, relative paths resolved against the current directory, so an existing config that relied on that now means something else; make those paths absolute or relative to the config file. Until then, clone the repo and depend on the checkout: `cargo add nimbus-vault --path <checkout>/crates/vault`, or `nimbus-vault = { path = "<checkout>/crates/vault" }` in Cargo.toml

## Building an origin without a vault

`OriginConfig::from_file(path)` reads just the `origin_config` shape from a TOML file and constructs the matching `Box<dyn Origin>` — no `name`, `root_id`, or `Vault` required:

```toml
# origin.toml
type = "fs"
root = "/srv/data"
```

```rust
let origin: Box<dyn Origin> = OriginConfig::from_file("origin.toml".into())?;
```

This is useful for tooling that talks to an origin directly (e.g. syncing two origins with `push`/`pull` without needing a `Vault` on either side) or for building an `Origin` to pass as the `remote` argument to `Vault::pull`/`Vault::push`.

## Authenticating an HTTP origin

An `http` origin sends no credentials unless it's given some. `HttpAuth` is a tagged enum, so a
new scheme is an added variant rather than a breaking change to existing configs; today it's
`none` (the default) or `bearer`:

```toml
[origin_config]
type = "http"
base_url = "http://server:8080/v/photos"
# … the six url templates …

[origin_config.auth]
type = "bearer"
token_env = "NIMBUS_TOKEN"
```

The secret comes from exactly one of `token` (written in the config), `token_env` (an
environment variable) or `token_file` (a file, whose trailing newline isn't part of the token).
On Unix, a token file must have no group or other permissions; `chmod 600` is sufficient.
Two at once is an error rather than a precedence rule — silently preferring one would let a
stale `token` override the `token_env` someone added to replace it.

Reach for `token_env`. A vault config is a file people copy between machines and commit, which
is no place for a password; `~/.config/.nimbus/vaults/` is not a secret store. The wizard in
[`nimbus-creator`](https://github.com/PeachGB/nimbus/tree/main/crates/creator) and the desktop app's **Advanced…** form only offer the environment-variable
form for the same reason.

The secret is resolved when the origin is built, not per request, so a missing variable or an
unreadable file surfaces as the vault is opened rather than as a 401 halfway through a sync.
A vault that fails to open this way stays *registered* — an unset variable in one shell doesn't
unregister it (see [`nimbus-core`](https://github.com/PeachGB/nimbus/tree/main/crates/core)).

In code, an inline `token` is a `secret::Secret` (`HttpAuth::Bearer { token: Some("…".into()), .. }`,
read back with `.expose()`), and `HttpAuth::header_value` returns the `Authorization` value as a
`Secret` too, so `{:?}` on an `HttpAuth`, the header, or a `Vault` holding one never prints the
token. `Secret` has no `==` (comparing secrets is what a timing attack measures), and so
neither does `HttpAuth`: match on the variant instead.

> New in 0.4.0 (unreleased): `HttpAuth::Bearer.token` was an `Option<String>`, and `HttpAuth` implemented `PartialEq`/`Eq`. Until then, clone the repo and depend on the checkout: `cargo add nimbus-vault --path <checkout>/crates/vault`, or `nimbus-vault = { path = "<checkout>/crates/vault" }` in Cargo.toml

### TLS: `[origin_config.tls]`

An `https://` `base_url` is verified against the public roots by default. For a server no public CA vouches for (a daemon with its own certificate), set exactly one of:

> New in 0.4.0 (unreleased). Until then, clone the repo and depend on the checkout: `cargo add nimbus-vault --path <checkout>/crates/vault`, or `nimbus-vault = { path = "<checkout>/crates/vault" }` in Cargo.toml

```toml
[origin_config.tls]
ca_file = "/etc/nimbus/ca.pem"   # trust only this CA (bundle); the public roots are then NOT trusted
# or
pin_sha256 = "AB:CD:…"           # trust exactly this certificate, like an SSH host key
```

- `ca_file` is a PEM bundle; the hostname in `base_url` must match the certificate. `~` is not expanded (nor is it for `token_file`).
- `pin_sha256` is the certificate's SHA-256, 64 hex characters, colons and either case allowed: `openssl x509 -in cert.pem -noout -fingerprint -sha256`. Issuer, hostname and dates are not checked, but the server must still prove it holds the certificate's private key.
- Both at once, neither, any plain `http://` request URL (`base_url`, a full-URL template, or `rename_url`, whichever order it is set in), an unreadable or certificate-less `ca_file`, or a malformed pin is an error when the vault opens. An empty `base_url` is fine when the templates themselves are full `https://` URLs.
- There is no option to skip verification: TLS without authentication is defeated by anyone in the middle.

## S3-compatible storage (`type = "s3"`)

> New in 0.4.0 (unreleased). Until then, clone the repo and depend on the checkout: `cargo add nimbus-vault --path <checkout>/crates/vault`, or `nimbus-vault = { path = "<checkout>/crates/vault" }` in Cargo.toml

An `s3` origin stores a vault in an S3-compatible bucket — AWS S3, Cloudflare R2, Backblaze B2,
MinIO, or anything else speaking the S3 API:

```toml
name = "backup"

[origin_config]
type = "s3"
bucket = "my-bucket"
region = "eu-west-1"             # optional: AWS_REGION/AWS_DEFAULT_REGION, profile, then us-east-1
prefix = "backups/nimbus"        # optional: scope every key to one subtree
endpoint = "https://…"           # optional: R2/MinIO/other; omitted uses AWS's endpoint for the region
profile = "work"                 # optional: AWS_PROFILE/AWS_DEFAULT_PROFILE/default

[origin_config.tls]              # optional: same table as http; refuses a plain http:// endpoint
ca_file = "ca.pem"               # or pin_sha256 = "AB:CD:…"
```

- **Virtual directories.** S3 has no directories: a `Branch` is a key prefix, listed with the
  `/` delimiter. Creating an empty directory writes a zero-byte marker object at
  `{branch_key}/.nimbus-dir`, hidden from listings, so it still appears in its parent. The marker
  is an object rather than a trailing-slash key because `object_store`'s `Path` strips leading
  and trailing `/` and cannot address such a key. External prefixes written by other S3 tools
  without a marker are still recognised as branches when they have children; delete removes a
  branch recursively (its marker and every key under its prefix). Deleting the vault root is
  refused. The `.nimbus-dir` name is reserved for markers and refused for user objects.
- **Ambiguous names.** Another S3 tool can write both an object at `docs` and keys under `docs/`
  (or a marker there): `get` and `list` present it as a branch (one entry), keeping its
  descendants browsable, while `delete` (forced or not), `fetch`, `send`, and `put` refuse it
  with an error without changing either side; resolve it with another S3 tool. Moving or
  renaming an ambiguous name copies only the folder side and returns an error, leaving the file
  under the old name: reported as not copied, or, when the folder has a marker, as a failed
  removal carrying the refusal above. `put` also refuses a destination that is an
  existing file or ambiguous, a file over an existing branch
  and a branch over an existing file (a file over an existing file returns that file untouched),
  and `send` refuses an id that itself names a branch/prefix or an ambiguous name. Normal vault/core/daemon flows create and validate branches before writing, so
  they keep `a.txt` and `a.txt/…` from coexisting; a direct `Origin::send` with an id below an
  existing leaf is not rejected (see Limits).
- **Overlap checks.** `Origin::storage_location` reports the backing bucket identity (bucket
  plus resolved endpoint, with every AWS endpoint treated as one and region and credentials
  excluded) and the full key including the vault prefix. Two S3 vaults scoped to overlapping
  prefixes of the same bucket are therefore refused by core transfers when the destination is
  the source, below it, or an ancestor of it, before anything is written; sibling prefixes such
  as `docs` and `docs2` remain disjoint. A different scheme, IP versus hostname, or DNS alias
  for one non-AWS endpoint is not recognised as the same bucket.
- **Modification times and content types.** S3 sets `LastModified` itself and does not let a
  client set it. Sync needs copies to keep the source's mtime, so `send` stores it in user
  metadata `x-amz-meta-nimbus-modified` (RFC 3339 UTC with nanoseconds); `get` and `list` read it
  back and fall back to the server's `LastModified` for objects written by other tools. A missing
  content type is written as `application/octet-stream` **without** a marker and maps back to
  `None` on read, so metadata round-trips match an fs origin. An explicitly set content type also
  records `x-amz-meta-nimbus-content-type`, so an explicit `application/octet-stream` (or
  `binary/octet-stream`, or any other value) reads back as exactly that value. List HEADs each
  object concurrently (16 at a time) to read these attributes, because S3 listings do not include
  user metadata.
- **Content hashes.** The SHA-256 of a file's payload is stored in user metadata
  `x-amz-meta-nimbus-content-sha256` and read back by `get`/`list` into
  `Metadata::content_hash`. `send` computes and stores the real hash for empty and single-part
  uploads (a zero-byte placeholder created by `put` stores SHA-256 of empty bytes). A multipart
  upload carries a source-provided hash in the metadata at initiation and verifies the streamed
  parts against it before completing; a mismatch aborts without touching the old object. Because
  S3 fixes metadata when a multipart upload starts, a multipart payload sent without a supplied
  hash stores none and reports `None` until rewritten (sync normally supplies the source's hash).
  MD5 single-part ETags, opaque multipart ETags (`<md5>-<n>`) and other non-SHA-256 values are
  never reported as content hashes; a server value that is exactly 64 hex characters is accepted
  as a fallback.
- **Streaming uploads.** `fetch` streams the GET body. `send` keeps at most one part in memory
  (5 MiB by default, S3's minimum for non-final multipart parts): payloads that fit are a single
  `PutObject`, larger ones a multipart upload with sequential parts, and an empty stream is a
  zero-byte object. A stream or store error aborts the multipart upload, so no partial object
  becomes visible and the old contents remain. `put` creates a zero-byte object only when absent
  and never truncates existing contents; `send` is what replaces them.
- **Credentials.** The supported standard variables are `AWS_ACCESS_KEY_ID`,
  `AWS_SECRET_ACCESS_KEY`, `AWS_SESSION_TOKEN`, `AWS_REGION`/`AWS_DEFAULT_REGION`,
  `AWS_ENDPOINT_URL_S3`/`AWS_ENDPOINT_URL`/`AWS_ENDPOINT`, and `AWS_ALLOW_HTTP` (which accepts
  `true/false`, `1/0`, `yes/no`, `on/off`), plus the profile-file paths
  `AWS_SHARED_CREDENTIALS_FILE` and `AWS_CONFIG_FILE`; the files default to
  `~/.aws/credentials` and `~/.aws/config`. The profile name comes from the config's `profile`,
  then `AWS_PROFILE`, then `AWS_DEFAULT_PROFILE`, then `default`; credentials are read from
  `[name]` in the credentials file and `region`/`endpoint_url` from `[default]` or
  `[profile name]` in the config file. Empty environment values behave exactly as unset.
  Environment credentials take precedence over the profile, and a session token is only used with
  the credential source it came from (a stale ambient `AWS_SESSION_TOKEN` is not attached to
  profile credentials). An explicitly selected profile that is missing or unreadable fails when
  the vault opens, while a missing default profile is ignored; without environment/profile
  credentials object_store's instance credential provider (IMDS) remains available. Other
  `AWS_*` variables for web-identity/container credential chains are not forwarded by nimbus.
  Credentials, region, endpoint and profile values are validated at open (and on every `with_*`
  rebuild): malformed values return a config-style `VaultError` instead of failing inside a
  URL/header builder later. Credentials and secrets never appear in `Debug` output or error
  messages; permission/authentication failures from requests become an `OriginError` mentioning
  credentials and bucket permissions.
- **Endpoint and TLS.** With no `endpoint` (and no AWS endpoint env var), requests go to AWS's
  default endpoint for the region. An endpoint must be a valid `http://`/`https://` URL with a
  host and no userinfo, query or fragment. An explicit `http://` endpoint is allowed only when
  written explicitly (or supplied by an AWS endpoint environment variable), and **sends data and
  signing credentials unencrypted**. The bucket is checked as a URL-safe name (at most 63 ASCII
  letters/digits/`.`/`-`/`_`, no leading/trailing `.` or `-`), and regions are checked as
  realistic hyphen-separated ASCII letter/digit labels (`us-east-1`, `cn-north-1`, R2's `auto`,
  …), so punctuation-only or whitespace values fail at open. Profile names are checked for
  control characters and brackets. `[origin_config.tls]` reuses the HTTP origin's
  `ca_file` / `pin_sha256` trust settings and refuses a plain `http://` endpoint; a relative
  `ca_file` resolves against the config file's directory like the HTTP table.
- **Rename is unsupported.** S3 has no rename operation, so `Origin::rename` returns
  `VaultError::Unsupported` and `mv`/`rename` fall back to copying (refreshing each child file
  with an extra `get` before placing it, so an edit after listing is copied with fresh metadata)
  and removing only the copied snapshot items (keeping and reporting source items added
  after the listing or changed after their own refresh). If removing a copied source item fails,
  the complete copy is kept and the error says the original could not be fully removed; an error such as a timeout can arrive after S3 really deleted the source, so
  the copy may be the only one left.
- **Limits.** A name containing a control character (including newline) is refused, as
  `object_store` paths do not allow them. S3 has no atomic multi-object operation, so a recursive
  branch delete and a copy-then-delete move are not atomic. Kind checks use a HEAD of the exact
  key plus a lazy one-page list probe under `key/` instead of listing a whole directory: `delete`
  and a `put` target run the two concurrently, `get` adds the marker HEAD in the same round trip,
  `fetch` runs its GET alongside the probe (a missing GET is `NotFound`, covering a pure branch),
  and `send` only probes descendants, HEADing the key solely on the refusal path to distinguish a
  directory from an ambiguous name. A `put` destination is HEADed first and descendants are
  probed only when an object exists at that key, so putting into an existing directory costs one
  request for that check. `list` still makes one delimiter listing for the directory plus one
  marker HEAD per branch. These probes need `ListBucket`/list permission, consistent with
  browsing and sync. A direct `Origin::send` whose id is nested under an existing leaf (for
  example `a.txt/b` while `a.txt` is a leaf) can create a colliding key; `Vault`/core/daemon
  flows avoid this, and checking every ancestor would add a HEAD per path component to every
  send. AWS, R2, B2 and MinIO are expected to support the conditional `If-None-Match` used when
  creating zero-byte objects; older stores without it re-check with a HEAD before a plain put,
  which narrows but cannot fully close the check-then-put race on those stores.

## Encrypted vaults (`type = "crypt"`)

A `crypt` origin wraps another origin and stores every object in it encrypted, with a key
that never leaves the machine running nimbus:

```toml
name = "notes"

[origin_config]
type = "crypt"
key_file = "notes.key"   # relative to this file; or key_env = "NIMBUS_NOTES_KEY"

[origin_config.inner]    # where the ciphertext goes: any origin type
type = "http"
base_url = "https://server:8443/v/notes"
# … the six url templates, [origin_config.inner.auth], [origin_config.inner.tls] …
```

- The key comes from exactly one of `key_file` (a file holding only the key's text form,
  `nimbus-crypt-key-1:…`; a trailing newline is fine) or `key_env` (an environment variable
  holding it). `nimbus-cli keygen <path>`, nimbus-gui's **Tools → New Key…**, the creator
  wizard (for a new encrypted vault) or `crypt::create_key_file` writes a new one. There is no inline key, so the config stays safe to copy around. A key file
  other users can read draws a warning when the vault is opened; `chmod 600` it. **Losing the
  key loses the data.**
- A config whose inner origin holds an inline token is still written `0600`.
- Point the inner origin at storage you don't trust; keep the crypt vault itself on the client.
  A `nimbus-daemon` serving a plain `fs` vault then only ever stores and serves ciphertext.
  A daemon whose own vault config is a `crypt` vault (directly or through a `vault` wrapper)
  holds the key and serves plaintext, and says so in a warning at startup.
- Names, the directory tree, exact sizes and modification times stay visible to whoever holds
  the storage, and sync works on them as with any origin. A crypt origin never exposes the inner
  origin's ciphertext content hash as a plaintext hash: `get`/`list`/`put`/`rename` clear
  `Metadata::content_hash` and `send` strips it, so compare uses the metadata/mtime fallback
  rather than comparing ciphertext hashes. Every object's header also carries
  a key id, the same for every object encrypted with one key, so it links objects (and vaults)
  that share a key; it reveals nothing about the key itself. The format and everything it does
  and doesn't protect against are specified in one place, the module docs of
  [`crypt/mod.rs`](https://github.com/PeachGB/nimbus/blob/main/crates/vault/src/crypt/mod.rs)
  (rendered on docs.rs as `nimbus_vault::crypt`): byte layout, key derivation, chunking,
  sizes. That spec is the source of truth; this README only summarizes it. With it, an object
  can be decrypted by any implementation of it; `nimbus-cli decrypt` or nimbus-gui's
  **Tools → Decrypt File…** does it for one file, with no vault involved.
- Every object in the inner store must be one of this vault's: a plain file reads as
  `NotEncrypted`, a damaged or cut one as `Corrupt` or `Truncated`, and a read through the
  wrong key as `WrongKey`. An object whose stored size can't be a ciphertext's lists with an
  unknown size (a single `get` of it is an error), so one damaged file doesn't break the
  listing of its directory. To change keys, push into a fresh crypt vault.
- The marker, `.nimbus-crypt` at the inner root, is reserved: creating, overwriting, moving
  or deleting it through the vault is refused. The first write creates it and reads it back,
  so two first writers with different keys can't both succeed. Two writers that create it at
  exactly the same moment can still race; the loser's next operation fails with `WrongKey`,
  and the object it wrote in that moment is readable only with its own key.

> New in 0.4.0 (unreleased). Until then, clone the repo and depend on the checkout: `cargo add nimbus-vault --path <checkout>/crates/vault`, or `nimbus-vault = { path = "<checkout>/crates/vault" }` in Cargo.toml

## Using a vault as an origin

`OriginVault` wraps an `Arc<Vault>` and implements `Origin` by forwarding calls to the wrapped vault, with `get` going through `get_fresh` so the origin never serves cached metadata: an edit made on disk after the wrapped vault cached a listing is visible to `get_fresh`, sync decisions, and move source removal, while the wrapped vault's own cache is refreshed and still serves its `get`. This lets one `Vault` act as the `remote` for another vault's `push`/`pull`, so two vaults can sync with each other directly without either one needing to know the other is a `Vault` rather than a plain origin:

```rust
let dest_vault = Arc::new(Vault::new("dest.toml".into())?);
let dest_as_origin = OriginVault::new(dest_vault);

source_vault.push(&root_id, &dest_as_origin).await?;
```

It's also reachable declaratively via `origin_config { type = "vault" }`, which points at another vault's own TOML config file:

```toml
# outer.toml
name = "outer-vault"

[origin_config]
type = "vault"
path = "inner.toml"
```

`OriginConfig::build`/`OriginConfig::from_file` open `inner.toml` (relative to `outer.toml`'s directory when loaded from a file) as a full `Vault` (via `Vault::new`) and wrap it in an `OriginVault`, so `outer-vault`'s origin is `inner-vault` in its entirety — any error opening `inner.toml` (missing file, invalid TOML, bad origin config) propagates out of the outer build.

## Constants

`lib.rs` centralizes the string literals shared across origin implementations, instead of duplicating them (they were previously hardcoded independently in `object.rs`/`origin/command.rs`/`origin/http.rs`):

- `ROOT_ID` (`"/"`) and `ROOT_NAME` (`"##ROOT##"`) — the conventional root id/display name, used by `ObjectId::default`/`Object::root`/`Object::get_name`.
- `PLACEHOLDER_ID`, `PLACEHOLDER_NAME`, `PLACEHOLDER_SIZE`, `PLACEHOLDER_CONTENT_TYPE`, `PLACEHOLDER_MODIFIED`, `PLACEHOLDER_DESTINATION`, `PLACEHOLDER_KIND` — the bare keys (`"id"`, `"name"`, ...) that `OriginCommand`/`OriginHTTP` substitute into `{key}`-templated strings.
- `OBJECT_KIND_LEAF` (`"leaf"`) / `OBJECT_KIND_BRANCH` (`"branch"`) — the values `{kind}` takes.
- `UNKNOWN_CONTENT_TYPE` (`"unknown"`) — `OriginCommand`'s fallback when an object has no content type.
- `FETCH_CMD_FIELD`, `LIST_CMD_FIELD`, `GET_CMD_FIELD`, `PUT_CMD_FIELD`, `SEND_CMD_FIELD`, `DELETE_CMD_FIELD` — the `OriginConfig::Command`/`CmdType` field names (`"fetch_cmd"`, ...).
- `MODIFIED_HEADER` (`"x-nimbus-modified"`) and `CONTENT_HASH_HEADER` (`"x-nimbus-content-hash"`) — the optional `send` headers `OriginHTTP` sends and `nimbus-daemon` validates (the content hash must be 64 hex characters, else `400`; absent clears any stored hash).

These are `pub`, so external code (e.g. a custom `Origin`) can reuse the same keys instead of re-hardcoding them.

## Status

Unit tests (plus doctests) cover `object` (including `ObjectId::default`/`is_root`, `Metadata::agrees_with`, `Object::refreshed`, `Object::changed`, and the content-hash `Object::compare` cases: equal hashes with differing mtime/size/content type/extra, unequal hashes falling back to mtime, one-sided hashes, directories and kind mismatches), `content_hash`, `error`, `config` (`VaultConfig::build` against real temp TOML files, one per origin variant including nested `vault` and `s3`, plus `root_id` default/override and inner-vault error propagation; `OriginConfig::from_file` building each origin variant standalone, without a vault), `vault` (via mock `Origin`s, `Vault::new` against a real config file, `find` path resolution, cache behavior for `get`/`list`/`delete`, `pull`/`push` against an in-memory tree `Origin` — copying missing/changed objects, skipping unchanged ones, recursing into branches, and propagating unexpected errors — plus sync tests for push and pull carrying fresh bytes and mtime of files edited after listing and skipping them on a second sync, unchanged files costing no source `get`, a stale destination-newer decision overcome by a newer refreshed source, and a sparse `get` keeping the listed mtime; an end-to-end `push` between two real fs-backed vaults via `OriginVault`, repeated `push`es through `OriginVault` that copy back a destination file changed behind the wrapped vault's cache and report a newer destination edit as a conflict unless forced, content-hash fs↔fs sync, a hashless crypt destination whose second push of a symlinked file copies nothing, and the `put`-contract regression tests described above), `origin::fs` (against real tempdirs, including sidecar hash recording, lazy hashing, external same-size/same-mtime edits, rename/delete sidecar handling, foreign files at sidecar names surviving `get`/`list`/`send`/`rename`/`delete` untouched, no-replace sidecar placement, identity/ctime guard against concurrent replacement and same-size/same-mtime in-place edits, case-insensitive reservation and platform path separators, hidden sidecars, and symlink metadata flags), `origin::command` (against real shell commands like `echo`/`true`/`false` on Unix, where `sh` is available, including a `tokio::time::timeout`-guarded regression test for the `extra_vars` mutex deadlock described below, and JSON `content_hash` round-trips), `origin::http` (against a mock server via `httpmock`, including `put`'s follow-up `get` and its failure/`NotFound` paths, content-hash JSON/header/ETag cases and the `send` header, plus authentication: every operation carrying the header — one mock per operation, so one that forgot would fail rather than pass unnoticed — no header at all when no credentials are configured, the 401 message, and each way a token can be resolved or refused), `origin::s3` (comprehensive `Origin` behavior against `object_store::memory::InMemory`: round-trips, marker-backed empty directories, implicit branches, listings, collisions, streaming/multipart uploads with a test part size and a spy store proving the abort on a mid-stream failure, content-hash single/multipart/empty/ETag cases, recursive deletes, prefix scoping, hostile ids/names, `Unsupported` rename, and fs↔S3 `push`/`pull` keeping mtimes and a second sync transferring nothing; plus open-time validation of endpoint/bucket/region/profile/credential values, environment sanitation including empty values and stale session tokens, collision guards for `send`/`put`, explicit content-type markers, caller-id `NotFound`, conditional-create fallback rechecks, a real HTTP fake-S3 test through `OriginS3::open` (including bulk delete) proving the custom `object_store` connector, ring SigV4 headers and request paths, TLS pin/trust reuse over a real TLS server, unit tests for profile INI parsing, credential precedence, explicit missing/unreadable profiles and secret-free `Debug`, and `storage_location` tests for root/prefix/nested keys, shared-store identity, vault/crypt delegation, AWS endpoint folding and custom endpoint differences), `origin` (`StorageLocation::contains` equal, descendant, sibling-prefix, root and cross-store cases in `origin/tests/origin.rs`), `origin::crypt` (including that ciphertext content hashes never leak through as plaintext hashes and crypt sync stays idempotent), and `origin::vault` (`OriginVault` delegating `get`/`list`/`fetch`/`put`/`send`/`delete` to a real `Vault` backed by `OriginFileSystem`, including `NotFound` propagation and `get` seeing an edit made after the wrapped vault cached the object).

Regression tests worth knowing about, all in `origin::command`: configured `extras` reaching `put_cmd`/`send_cmd`, `{kind}` distinguishing a leaf from a branch, per-object `meta.extra` beating a config default, and `{destination}` being refreshed rather than cached across two `put`s to different parents.

### `OriginCommand`'s `extra_vars` mutex

`extra_vars` moved from a plain field to a `futures::lock::Mutex<HashMap<String, String>>`, so `put` can record its `destination` argument without needing `&mut self` (the trait only gives it `&self`). The lock is **not** re-entrant: `put` used to hold its guard for its entire body, including a follow-up call to `self.get()` which itself locks `extra_vars` in `bootstrap_cmd_id` — a self-deadlock, since nothing else could ever release the outer guard. `put` now scopes its guard to just the `destination` insert, dropping it before doing anything else. `origin::command::tests::put_does_not_deadlock_on_extra_vars_mutex` wraps a `put` call in `tokio::time::timeout` to catch a regression as a test failure instead of a hung test run.

`bootstrap_cmd_object` (the `put`/`send` path) also has to lock it. It originally didn't, and interpolated only the *object's* `meta.extra` — so a config whose `put_cmd`/`send_cmd` referenced a shared `{root}` or `{helper}` ran with the literal braces still in the string. `bootstrap_cmd_id` did it correctly, which is why reads worked and only writes failed.

The creation wizards use `VaultConfig::save_new` to write a config only when
the destination path is free. `VaultConfig::save` remains available for updating a
config, using an atomic write.

## License

Licensed under either of [Apache License, Version 2.0](https://github.com/PeachGB/nimbus/blob/main/crates/vault/LICENSE-APACHE) or [MIT license](https://github.com/PeachGB/nimbus/blob/main/crates/vault/LICENSE-MIT) at your option.
