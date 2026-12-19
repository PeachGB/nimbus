# nimbus-daemon

Serves a directory of vault configs over HTTP or HTTPS, so another nimbus can mount them through the [`http` origin](https://github.com/PeachGB/nimbus/blob/main/crates/vault/README.md). It's the other half of `OriginHTTP`: one machine holds the data, the rest talk to it with the same `ls`/`get`/`put`/`push`/`pull` they'd use on a local folder.

It is a *server*, and an optional scheduler: with no `[[jobs]]` in its config it doesn't sync anything on its own, while `[[jobs]]` entries make it run `push` or `pull` on a cron schedule (see [Scheduled jobs](#scheduled-jobs)).

> New in 0.4.0 (unreleased): HTTPS, scheduled jobs, named users, per-vault access, and refusing bearer auth over plain HTTP on a network address. Until then, clone the repo and build from the checkout: `cargo install --path crates/daemon`

A daemon on its own has no client. [`nimbus-tui`](https://github.com/PeachGB/nimbus/tree/main/crates/tui) (`cargo install nimbus-tui`) is the quickest one to point at it: an `http` vault config aimed at `http://host:8080/v/<name>` and the served vault browses like a local directory.

## Running it

```bash
cargo install nimbus-daemon                    # from crates.io
cargo install --path crates/daemon             # or from a checkout of the workspace

nimbus-daemon                                  # config file only
nimbus-daemon --vaults ./vaults --bind 0.0.0.0:8080 --read-only
```

Settings come from three places, each overriding the one below it:

1. command-line flags
2. the config file (`~/.config/.nimbus/daemon_config.toml`, or `--config <file>`)
3. built-in defaults

A `--config` you type has to exist — a path that doesn't is far more likely a typo than a request to create one. The default path is allowed to be missing: the first run writes it, filled in with the built-in defaults and pointed at `~/.config/.nimbus/vaults` (where `nimbus-cli` saves vault configs), creating that directory too so the daemon comes up serving whatever is already there. A config home that can't be written to is only a warning; the defaults still run.

Unknown keys in the file are an error rather than being ignored, so a typo doesn't silently leave you on the default.

### `daemon_config.toml`

```toml
vaults_path = "/srv/nimbus/vaults"   # required (or --vaults)
bind = "127.0.0.1:8080"              # default: loopback
read_only = false                    # refuse writes from the HTTP API

[auth]                               # default: no authentication
type = "bearer"
token = "change-me"                  # keep this file private
```

> New in 0.4.0 (unreleased): the settings in the next block. The released daemon refuses
> to start with this block. Until then, clone the repo and build from the checkout: `cargo install --path crates/daemon`

```toml
[auth]                               # replaces the [auth] above
type = "bearer"                      # or type = "users" with [[auth.users]] (name + one token source)
name = "alice"                       # optional; default "bearer"
token_file = "/etc/nimbus/token"     # private on Unix; or token_env = "NIMBUS_TOKEN", or inline token

[access]                             # optional: per-identity vault grants
alice = ["photos"]                   # absent [access] = every identity may use every vault

[tls]                                # optional: serve HTTPS
cert_file = "/etc/nimbus/cert.pem"   # PEM chain, leaf first
key_file  = "/etc/nimbus/key.pem"

[[jobs]]                             # optional: periodic push/pull (repeatable)
name = "nightly-photos"              # unique, non-empty
vault = "photos"                     # a vault this daemon serves
remote = "/etc/nimbus/backup-origin.toml"
direction = "push"                   # or "pull"
schedule = "0 3 * * *"               # 5-field cron, host local time
force = false                        # conflicts are never overwritten unless true
```

| Key | Flag | Default |
|-----|------|---------|
| `vaults_path` | `--vaults <DIR>` | — (required) |
| `bind` | `--bind <ADDR>` | `127.0.0.1:8080` |
| `read_only` | `--read-only` | `false` |
| `[auth]` (`token`, `token_env`, or `token_file`; optional `name`, or `type = "users"` with `[[auth.users]]`) | `--token <TOKEN>` | `type = "none"` |
| `[access]` | — (file only) | absent: every identity may use every served vault |
| `[tls]` | `--tls-cert <FILE>` + `--tls-key <FILE>` (both or neither) | none: plain HTTP |
| `allow_insecure_http` | — (file only) | `false` |
| `[[jobs]]` | — (file only) | none: no scheduled syncs |

**Relative paths** in the file (`vaults_path`, `[tls]` `cert_file` and `key_file`, the `[auth]` `token_file` including each `[[auth.users]]` `token_file`, each `[[jobs]]` `remote`) resolve against the directory holding `daemon_config.toml`, so the daemon reads the same files whatever directory it was started from. The flags (`--vaults`, `--tls-cert`, `--tls-key`, `--config`) stay relative to the current directory, like any command-line path. Absolute paths are used as they are, and `~` is not expanded.

> New in 0.4.0 (unreleased): before it, relative paths in the file resolved against the current directory, so an existing config that relied on that now means something else. Until then, clone the repo and build from the checkout: `cargo install --path crates/daemon`

`--read-only` is a one-way switch: it can lock down a permissive config file, but no flag can unlock a file that asked to be read-only. It governs the HTTP API only; `[[jobs]]` are config-defined and still run when it is set (see [Scheduled jobs](#scheduled-jobs)). The default bind is loopback on purpose — putting a vault on the network should be something someone typed out.

### The vaults directory

Every `*.toml` under `vaults_path` is opened as a vault, exactly as `nimbus-cli`'s `new` would open it (see [`crates/vault/README.md`](https://github.com/PeachGB/nimbus/blob/main/crates/vault/README.md) for the `origin_config` shape). A `crypt` vault served from here draws a warning at startup: the daemon then holds its key and serves plaintext. For storage the server can't read, keep the crypt vault on the client and point its inner origin at a plain vault served here. Each vault config resolves its own relative paths (an `fs` `root`, say) against its own directory, as everywhere else. A vault is addressed in URLs by the `name` **inside** the config, not by its file name.

A config that fails to open is logged and skipped, so one bad file doesn't stop the rest from being served. A config that doesn't parse is logged by file, line and column, never by a value or a line, since it may hold a token; the same goes for `daemon_config.toml` itself. Two configs claiming the same name is fatal — serving one of them at random would silently hand out the wrong data.

Nothing stops a served vault from having an `http` origin of its own, which makes the daemon a proxy in front of another one.

## Scheduled jobs

`[[jobs]]` entries run `push` or `pull` on a cron schedule, using the same `Vault::push_with` / `Vault::pull_with` as `nimbus-cli push` and `pull` (from the vault's own root id, so a vault rooted at an opaque id works too). With no `[[jobs]]` the scheduler is off and the daemon serves only the HTTP API. A job's first run is the next scheduled time after startup, not immediately on startup.

| Field | Required | Meaning |
|-------|----------|---------|
| `name` | yes | Unique, non-empty job name used in logs and `GET /jobs`. |
| `vault` | yes | The `name` of a vault this daemon serves; an unknown name stops startup. |
| `remote` | yes | Path to an origin config TOML file — the same `type`/fields as `[origin_config]` in a vault config, without the `name` wrapper. Opened like `OriginConfig::from_file`; relative paths resolve against `daemon_config.toml`'s directory, and relative paths *inside* the remote config resolve against that file's own directory. |
| `direction` | yes | `"push"` (out of the served vault) or `"pull"` (into it). |
| `schedule` | yes | 5-field cron: `minute hour day-of-month month day-of-week`. |
| `force` | no | `false` by default. Passed as `SyncOptions { force }`; the only way a sync overwrites a newer destination file. |

```toml
# /etc/nimbus/backup-origin.toml — any origin type works
type = "fs"
root = "/mnt/backup/photos"
```

**Startup checks.** Everything about the jobs is validated before the daemon binds: duplicate or empty names, an invalid direction or schedule, an unknown vault name, and a missing or malformed `remote` config all stop startup. An empty or duplicate name, an invalid direction or schedule, and an unknown vault name are reported naming the job (and the field or vault); a missing or malformed `remote` names the job and the remote path. Mistakes the TOML parser itself catches — a syntax error, a wrong type, an unknown key — are reported by file, line and column (for example `daemon_config.toml: unknown field at line 12, column 1`) without echoing the key or value, the same config-security rule as every nimbus config. The remote origin is built once at startup, not per run, so anything it reads at build time stays as it was until the daemon restarts: `token_env`/`key_env` environment variables and `token_file`/`key_file` contents are read once (SIGHUP reloads only the TLS certificate). A crypt remote's key is likewise loaded once.

**Cron syntax and timezone.** Schedules use standard 5-field cron — `minute hour day-of-month month day-of-week` — with ranges, steps, lists and month/weekday names (`0 3 * * MON-FRI`). Seconds and year fields are not accepted: the smallest interval is once a minute. Times are evaluated in the **host's local time** (`chrono::Local`), like cron and systemd timers, so `0 3 * * *` is 03:00 where the daemon runs, DST included. Croner's DST rules apply: a fixed-time pattern such as `0 3 * * *` runs once on a fall-back repeated hour and at the first valid time after a spring-forward gap; interval patterns follow croner's standard rules. `GET /jobs` reports `next_run` as RFC 3339 with the local offset, e.g. `2026-12-16T03:00:00+01:00`.

**Retries and failures.** A failed sync is retried up to three attempts in total, with exponential backoff between attempts: 1 s after the first failure, then 2 s after the second. Each attempt and failure is logged, and every attempt is a fresh `push`/`pull`. A failed attempt removes any untouched empty placeholder its `put` created for a missing destination file, so the retry copies the file normally instead of reporting a newer-destination conflict. After the last failed attempt the job is marked `failed` with its error and stays that way until its next scheduled run; a later success clears the error. Conflicts are not failures and are never retried or resolved automatically: they appear in the job's report (`force = true` is the only way to overwrite, and only when configured).

**No overlap.** One scheduler task runs per job. If a firing arrives while that job's previous run is still in progress, the firing is skipped, logged at `warn`, and counted in `skipped_runs`; two runs for the same job never overlap. If the system is suspended or its clock jumps forward past several firings, the job runs at most once on waking and resumes at the next scheduled time; the missed firings are logged once and are not counted in `skipped_runs`. While waiting, the scheduler re-checks the wall clock at least every 30 s, so the catch-up starts within about 30 s of waking or of the jump instead of waiting out the rest of the original delay. If the wall clock moves backward while waiting, the scheduler waits for the original scheduled wall-clock time again instead of firing early. Two different jobs targeting the same vault are independent and can run at the same time (startup logs a warning naming both); avoid overlapping their schedules, especially with opposite directions on one vault.

**`read_only` and jobs.** `read_only` (and `--read-only`) refuses writes from the HTTP API. It does not stop scheduled jobs, which are operator-defined config: a `push` job still runs on a read-only daemon, and a `pull` job still writes into the served vault's files.

**Shutdown.** Ctrl-C stops scheduling new runs at once. A run already in progress is allowed to reach a safe point — its current sync finishes and it stops before another retry attempt — and the scheduler waits for it within the same 10 s `SHUTDOWN_GRACE` as the HTTP server's in-flight requests, sharing one deadline. If a sync overruns that grace period the daemon exits anyway and logs that a job was still running.

## The API

| Method | Path | What it does |
|--------|------|--------------|
| `GET` | `/health` | Liveness. The only route outside the auth layer. |
| `GET` | `/jobs` | Scheduled jobs' state, last report and errors, as JSON (behind the auth layer, like `/v`; filtered by `[access]` to jobs for the caller's granted vaults). `[]` when no `[[jobs]]` are configured or none are visible. |
| `GET` | `/v` | The vault names being served that the caller's identity may see (filtered by `[access]`; all served vaults when no `[access]` table is configured). |
| `GET` | `/v/{vault}/list/{id}` | The children of `id`, as JSON `Object`s. |
| `GET` | `/v/{vault}/get/{id}` | One object's metadata, as JSON. |
| `GET` | `/v/{vault}/fetch/{id}` | The object's payload, streamed. |
| `PUT` | `/v/{vault}/put/{id}` | Creates the JSON `Object` in the body under directory `id`. |
| `PUT` | `/v/{vault}/send/{id}` | Writes the request body as `id`'s payload (the object must exist). |
| `DELETE` | `/v/{vault}/delete/{id}` | Deletes `id`. |
| `POST` | `/v/{vault}/rename/{id}` | Moves `id` in one step; body `{"destination": "<parent id>", "name": "<new name>"}`, answers with the moved `Object`. Enable it on the client with `rename_url = "/rename/{id}"`. |

> New in 0.4.0 (unreleased): the optional `x-nimbus-content-hash` header on `send` and `content_hash` in `get`/`list` JSON. Until then, build from a checkout: `cargo install --path crates/daemon`

Ids arrive percent-encoded (`OriginHTTP` encodes `#`, `?`, `%`, spaces…) and are decoded before use. Object names in a `put` or `rename` body must be a single path component (`object::validate_name`), and anything else is a `400`, so a client can't create files outside the vault. `send` accepts an optional `x-nimbus-modified` header (RFC 3339): the stored file takes that modification time, which is how a `push` through the daemon ends up idempotent. It also accepts an optional `x-nimbus-content-hash` header (SHA-256, 64 hex characters): the stored object takes that content hash, and when the header is absent any previous hash is cleared so newly written bytes never keep a stale hash. A malformed value in either header is a `400`. `get` and `list` return the origin's `Metadata::content_hash` in their JSON (for example the SHA-256 the fs origin computes), and `OriginHTTP` reads a missing one from `x-nimbus-content-hash` or a valid 64-hex `ETag` on `get`.

Errors are `{"error": "..."}` with a status: `404` for an unknown vault or a missing object, `400` for a rejected id, name or header, `401` unauthenticated, `403` for a vault the caller's identity isn't granted (plain `{"error": "you don't have access to vault '<name>'"}`) or for a write on a read-only daemon, `501` when the vault's origin can't do the operation natively (clients then fall back), `409` when the operation would touch an encrypted vault's reserved `.nimbus-crypt` marker, `500` for an origin failure. With an `[access]` table, an ungranted name is refused with `403` before vault existence is checked, so the response doesn't reveal which vault names exist. The `404` matters — `OriginHTTP` turns it back into `VaultError::NotFound`, which is what `Vault::push`/`pull` match on to decide an object needs creating.

The `500` is the one case where the client isn't told what went wrong: the origin's own message can name a path on the serving host, or the upstream a proxying daemon sits in front of. That detail is logged at `error` level instead, so the operator has it and the caller doesn't.

Omitting `{id}` (`/v/photos/list`, `/v/photos/list/`, or `/v/photos/list//`) addresses the vault's **root**, taken from the vault's own config. That's what lets a client whose `root_id` is the default `/` talk to a vault rooted at some opaque origin-specific id.

### `GET /jobs`

Returns a JSON array of the configured jobs in `daemon_config.toml` order, omitting jobs whose vault the caller's identity isn't granted when `[access]` is configured (`[]` when there are none visible). Status and last run are in memory: a restart forgets last runs and errors, while the last run's summary is kept per job as the `report` shown below (`copied` count, `unchanged` count, and the full `conflicts` list). Times are RFC 3339 in local time, the timezone schedules use.

```json
[
  {
    "name": "nightly-photos",
    "vault": "photos",
    "direction": "push",
    "schedule": "0 3 * * *",
    "force": false,
    "state": "scheduled",
    "running": false,
    "skipped_runs": 0,
    "next_run": "2026-12-16T03:00:00+01:00",
    "last_started": "2026-12-15T03:00:00+01:00",
    "last_finished": "2026-12-15T03:00:01+01:00",
    "duration_ms": 1042,
    "error": null,
    "report": {
      "copied": 2,
      "unchanged": 17,
      "conflicts": [
        { "id": "notes.txt", "reason": "newer at the destination", "can_force": true }
      ]
    }
  }
]
```

`state` is `scheduled`, `running` or `failed`, with `running` a convenience boolean (always `state == "running"`). `next_run` is the next scheduled firing; `last_started`, `last_finished`, `duration_ms`, `error` and `report` describe the current or last run: they are reset when a new run starts, `last_finished`/`duration_ms`/`error`/`report` are `null` while it runs, `report` is `null` after a failed run, and a success leaves `error` `null`. `duration_ms` covers the whole run including retries and backoff. `skipped_runs` counts scheduled firings skipped because the previous run was still running. `report.copied` is a **count** (not the list of ids) to keep the response bounded; `unchanged` is a count; `conflicts` keeps each conflict's id, reason and whether `force = true` would overwrite it. Conflicts are surfaced here and never auto-resolved. It answers `401` without credentials when `[auth]` is not `none`, and has no other error responses; `/health` remains the only unauthenticated route. With `[access]`, the array omits jobs for vaults the caller isn't granted (an identity with no grants sees `[]`); scheduled jobs themselves are operator-defined config and run regardless of `[access]` grants (they use the unrestricted vault handle).

### Pointing a vault at it

```toml
# ~/.config/.nimbus/vaults/remote.toml
name = "remote"

[origin_config]
type = "http"
base_url   = "http://server:8080/v/photos"
list_url   = "/list/{id}"
fetch_url  = "/fetch/{id}"
get_url    = "/get/{id}"
put_url    = "/put/{id}"
send_url   = "/send/{id}"
delete_url = "/delete/{id}"

# only if the daemon runs with [auth]; a daemon off loopback then needs [tls], so use https:// (below)
[origin_config.auth]
type = "bearer"
token_env = "NIMBUS_TOKEN"
```

```
nimbus> new ~/.config/.nimbus/vaults/remote.toml
nimbus> cd remote
nimbus remote/>> ls
```

When the daemon serves HTTPS (see [TLS](#tls)), use an `https` base URL and tell the vault which CA signed the daemon's certificate:

```toml
[origin_config]
type = "http"
base_url   = "https://server:8443/v/photos"
# ... the same *_url templates as above

[origin_config.tls]
ca_file = "/etc/nimbus/ca.pem"
```

For a self-signed certificate, `pin_sha256` (the certificate's SHA-256 fingerprint) replaces `ca_file`; see [the vault README](https://github.com/PeachGB/nimbus/blob/main/crates/vault/README.md#tls-origin_configtls).

The client side of `[auth]` is [`HttpAuth`](https://github.com/PeachGB/nimbus/blob/main/crates/vault/README.md#authenticating-an-http-origin):
the daemon validates credentials, the vault presents them. Point the daemon at a token and the
vault at the same one, and keep the secret out of both config files with `token_env` or
`token_file` on each side. Named user tokens work the same way on the
client: the vault sends its token as `Authorization: Bearer <token>` and the daemon resolves it
to that user's identity, whose `[access]` grants then apply.

## Authentication

`[auth]` is an internally tagged enum, so adding a scheme is an added variant rather than a breaking change to every existing config. Today:

- `type = "none"` (default) — every request is served as the anonymous identity `anonymous`. The daemon warns at startup if this is combined with a non-loopback bind.
- `type = "bearer"` — a shared secret sent as `Authorization: Bearer <token>`, compared without short-circuiting so a wrong token doesn't leak its correct prefix through the response time. The optional `name` field names its identity; when omitted the identity is `bearer`, so existing single-bearer configs work unchanged.
- `type = "users"` — several named tokens, one per identity:

  ```toml
  [auth]
  type = "users"

  [[auth.users]]
  name = "alice"
  token_file = "/etc/nimbus/alice.token"

  [[auth.users]]
  name = "bob"
  token = "s3cr3t"           # inline secret; prefer token_file
  ```

> New in 0.4.0 (unreleased): named identities (`type = "users"`, optional `name` on `bearer`) and the `[access]` table below. Until then, clone the repo and build from the checkout: `cargo install --path crates/daemon`

Each token — the single bearer token or each `[[auth.users]]` entry — comes from exactly one of `token` (inline), `token_env` (the name of an environment variable), or `token_file`. Setting several or none stops startup. `token_env` and `token_file` keep the secret out of the config. File contents are used as written, with trailing newlines removed; paths do not expand `~`. On Unix, token files must have no group or other permissions (use `chmod 600`). The file mode is not checked on Windows. An empty or unavailable token stops startup and the error identifies its source without showing the token. Tokens are read once at startup: restart the daemon to change one (SIGHUP reloads only the TLS certificate). Tokens must be distinct: two `[[auth.users]]` entries sharing a token stop startup with an error naming both users and never printing the token, so a copy-paste or rotation mistake can't silently grant the wrong identity. `--token` replaces the whole `[auth]` table, including any named users.

Identity names become directory names for server-side sessions (`nimbus-core`'s `SessionManager`), so they are validated when the config resolves: ASCII letters, digits, `-`, `_` and `.`, starting with an ASCII letter or digit, no trailing `.`, 1–64 bytes, and not a Windows device name (`CON`, `NUL`, `COM1`, …). Path separators, `..`, NUL and non-ASCII bytes are refused with a message naming the bad user, not silently encoded. User names must be unique and a `users` list must not be empty. Identity names are matched case-sensitively, but names that differ only in ASCII case are refused as duplicate identities on every platform — in `[[auth.users]]`, across `[access]` keys, and against existing per-identity session directories — because they would share one directory on case-insensitive filesystems (Windows, default macOS). A `[access]` key must match its configured identity's exact spelling. The special `anonymous` (open auth) and `bearer` (single bearer without a `name`) identities keep their exact spelling, so existing configs work unchanged.

Whatever the scheme, it resolves to an `Identity` that the middleware puts in the request extensions. The handlers read it to enforce `[access]` (see below). `AuthConfig` is the table as written; `AuthConfig::resolve` reads the secret(s) once at startup into the `Auth` the middleware checks, and `AuthConfig::known_identities` lists the identity names without reading a secret so `[access]` can be validated before binding. Adding a scheme means: a variant in both, its arm in `resolve` and in `authenticate`, its label in `describe`, and its known identities for access validation.

## Access and named identities

`[access]` grants vaults to identities:

```toml
[access]
alice = ["photos", "notes"]
bob = ["shared"]
```

- **No `[access]` table:** every authenticated identity may use every served vault. That is the backward-compatible behaviour for configs written before named identities existed.
- **With `[access]`:** access is default-deny. An identity listed only sees its granted vaults; an identity not listed sees no vaults at all (`GET /v` returns `[]` and every `/v/<name>/…` request is `403`). An identity mapped to an empty array also sees none. With `type = "none"`, the identity to list is `anonymous`; with single bearer without a `name`, it is `bearer`.

**Enforcement.** `GET /v` returns only the caller's granted vaults. Any request to an ungranted vault answers `403` with `{"error": "you don't have access to vault '<name>'"}` before checking whether the vault exists, so it doesn't disclose which names are served. `GET /jobs` stays behind auth and, when `[access]` is configured, only lists jobs whose vault the caller is granted. Scheduled `[[jobs]]` are operator-defined config and keep running with the unrestricted vault handle, independent of `[access]`; `read_only` also refuses only HTTP writes, not jobs.

**Startup validation is fatal and clear.**

- A key in `[access]` that is not a safe identity name, differs only in case from another key or from a configured identity, or is not one `[auth]` can authenticate as (matching is exact case), stops config resolution with an error naming the identity and (for an unknown one) the configured identities.
- A grant naming an empty string stops config resolution, naming the identity.
- A grant naming a vault this daemon does not serve stops `AppState::load` before the daemon binds, naming the identity, the vault and the served vault names. A vault config that failed to open and was skipped counts as not served, so a stale or typo'd grant fails loudly instead of silently hiding data.

The daemon enforces access in its HTTP request layer because its API serves `Vault`s directly. A server built on [`nimbus-core`](https://github.com/PeachGB/nimbus/blob/main/crates/core/README.md#a-server-with-several-users) instead uses `SessionManager`, which opens only the vault configs granted to each identity into that identity's own `App` (with its own state file and private `LOCAL` root), so the same rule holds without a shared cwd.

## TLS

With a `[tls]` table (or `--tls-cert` and `--tls-key`) the daemon serves HTTPS with rustls (ring provider). Without one it serves plain HTTP. A missing, unreadable or mismatched certificate or key stops startup with an error naming the file.

> New in 0.4.0 (unreleased). Until then, clone the repo and build from the checkout: `cargo install --path crates/daemon`

**Safety rule.** The daemon refuses to start when the bind address is not loopback (`0.0.0.0` and `::` count as not loopback), `[auth]` is `bearer` or `users` (anything except `none`), and there is no `[tls]`: the token would cross the network readable by anyone on the path. Setting `allow_insecure_http = true` in the config file (there is no flag for it) starts anyway, with a warning. With no authentication on a non-loopback address it only warns.

**Shutting down.** Ctrl-C stops accepting and gives in-flight requests 10 s to finish. Scheduled jobs share that grace period: no new job run starts once shutdown begins, and a running sync gets the remaining time to reach a safe point before the daemon exits anyway.

**Renewing the certificate.** On Unix, `kill -HUP <pid>` re-reads both files. New connections get the new certificate, open ones keep theirs, and a reload that fails is logged while the old certificate stays in use.

Clients trust the certificate through `[origin_config.tls]` (a private CA file, or the certificate's SHA-256 pin; see the vault README).

### Behind a reverse proxy instead

Keep the daemon on loopback, where plain HTTP and a bearer token are allowed, and let the proxy terminate TLS. With Caddy:

```
nimbus.example.com {
    reverse_proxy 127.0.0.1:8080
}
```

```toml
bind = "127.0.0.1:8080"
[auth]
type = "bearer"
token_file = "/etc/nimbus/token"
```

## Object ids

Ids are origin-specific and mostly opaque, but the filesystem origin resolves them as paths under its root, so the daemon refuses any id with a `..` segment or a null byte before it reaches an origin. That check lives at the HTTP boundary because that's where an id stops being something local code chose and becomes whatever a client sent.

Repeated leading slashes are collapsed rather than refused: they all mean the same thing, and a client whose `root_id` is the default `/` really does send `//name`, because `OriginHTTP::put` joins the destination and the name with a slash. Only one may reach the origin — `OriginFileSystem` strips a single leading slash and would resolve whatever is left as an absolute path on the host.

## Caching

Handlers talk to the vault's `Origin` directly rather than through `Vault`'s own methods, bypassing its in-memory object cache. A daemon lives for weeks and its data changes underneath it; serving a cached `Object` would hand clients stale metadata — and stale metadata is exactly what `Object::compare` uses to decide a file doesn't need syncing.

## License

Licensed under either of [Apache License, Version 2.0](https://github.com/PeachGB/nimbus/blob/main/crates/daemon/LICENSE-APACHE) or
[MIT license](https://github.com/PeachGB/nimbus/blob/main/crates/daemon/LICENSE-MIT) at your option — the same terms as the rest of the workspace.
