# Anchor Protocol Specification

This is the public copy of the protocol specification. Code comments and older text may refer to
`docs/protocol.md`; this file is that document. References to internal design notes (ADRs) are
kept for provenance; those notes are not part of this repository.

Version: 1
Transport: Local Named Pipe (`\\.\pipe\anchor-<user>`) on Windows, Unix Domain Socket (`~/.anchor/anchor.sock`) on macOS/Linux.
Framing: Line-delimited JSON (`\n`).

## 1. Message Structure

Every message sent across the IPC channel is a UTF-8 JSON object ending with a newline character (`\n`).

### 1.1 Request Envelope
```json
{
  "v": 1,
  "id": "req-123",
  "action": { "type": "<action>", ... }
}
```
`id` is chosen by the client and echoed by the host; `action` is the internally tagged action
object (`type` plus that action's fields) — §2 spells each one out in full.

### 1.2 Response Envelope
```json
{
  "v": 1,
  "id": "req-123",
  "status": "ok",
  "type": "<result>",
  ...
}
```
On failure only the error form is sent:
```json
{
  "v": 1,
  "id": "req-123",
  "status": "error",
  "error": "Optional error description string"
}
```
On success the result is flattened beside `status`: `type` names it (`hello`, `job_added`,
`job_list`, `settings`, `target_check`, …) and its fields follow at the same level. There is no
`data` wrapper. A result with nothing else to say is `"type": "empty"` — pause, resume, cancel,
`remove_job`, `pause_all`, `resume_all` and `set_job_speed_limit` all answer that way.

**Answers are correlated by `id`, never by order.** A connection's requests are served
concurrently, so a slow one (`probe` is the real case) does not hold up the ones behind it, and a
client must match each answer by its `id` rather than assume replies come back in request order.
The host writes a connection's answers one at a time, so the bytes on the pipe never interleave.

**A subscribed connection also receives event frames** (§2.15): same framing, same writer, but no
`id` and no `status` — an `event` name instead. They are not answers to anything, they can arrive
between any two replies, and a client must never treat one as a response to a request.

### 1.3 Client bootstrap and authentication

- **Endpoint.** Windows: `\\.\pipe\anchor-<USERNAME>`. macOS/Linux: `~/.anchor/anchor.sock`.
- **Token.** `<data-dir>/auth_token`. The default data dir is `%LOCALAPPDATA%\anchor` on Windows
  and `~/.anchor` elsewhere. The host creates the file on first run; clients read it and send its
  trimmed contents in `hello`. A client that finds no token should start `anchor-host.exe` and
  retry rather than create one itself.
- **First request.** Every connection must send `hello` before any other action; the host rejects
  everything else until the connection is authenticated.
- **`client_version` is an identifier, not a version string.** The host compares it exactly.
  `anchor-qt` is the value the Qt GUI sends and the only identifier the host counts as a
  connected GUI, for browser-prompt delivery and for suppressing auto-spawn while the app is
  running. The retired egui GUI (`anchor-app`, binary `anchor-egui`) does not exist anymore:
  its identifier is no longer recognized. Any other value is a non-GUI client and does not
  suppress auto-spawn. Do not append a version number.

## 2. Core Protocol Actions

### 2.1 `hello` (Handshake & Authentication)
- **Request**:
  ```json
  {
    "v": 1,
    "id": "h1",
    "action": {
      "type": "hello",
      "token": "secret-auth-token-string",
      "client_version": "anchor-qt"
    }
  }
  ```
- **Response**:
  ```json
  {
    "v": 1,
    "id": "h1",
    "status": "ok",
    "type": "hello",
    "host_version": "0.1.0",
    "uptime_secs": 42
  }
  ```
- **Notes**: `token` must equal the contents of `<data-dir>/auth_token`; a mismatch returns an
  error and the connection stays unauthenticated. `client_version` is the exact identifier from
  §1.3. `host_version` and `uptime_secs` are informational.

### 2.2 `add_job` (Enqueue Download)
- **Request**:
  ```json
  {
    "v": 1,
    "id": "a1",
    "action": {
      "type": "add_job",
      "url": "https://example.com/file.iso",
      "dest_dir": "/path/to/downloads",
      "file_name": "file.iso",
      "priority": 1,
      "paused": false,
      "headers": { "Referer": "https://example.com" },
      "cookies": "session=abc",
      "origin_page": "https://example.com/releases/tag/v1",
      "checksum": ["sha256", "abcdef..."],
      "dialog_cap": 536870912,
      "segment_urls": [
        "https://cdn.example.com/stream/segment-01.ts",
        "https://cdn.example.com/stream/segment-02.ts"
      ],
      "segment_durations": [6.0, 6.0],
      "post_data": "token=abc&export=csv",
      "post_content_type": "application/x-www-form-urlencoded",
      "prior_post_data": "token=abc&export=csv",
      "prior_post_content_type": "application/x-www-form-urlencoded",
      "facts": {
        "url": "https://example.com/file.iso",
        "final_url": "https://cdn.example.com/file.iso",
        "file_name": "file.iso",
        "total_len": 10485760,
        "ranges_honoured": true,
        "content_type": "application/octet-stream",
        "content_disposition": "attachment; filename=\"file.iso\"",
        "etag": "\"abc123\"",
        "last_modified": "Wed, 21 Oct 2026 07:28:00 GMT",
        "error": null
      }
    }
  }
  ```
- **Response**:
  ```json
  {
    "v": 1,
    "id": "a1",
    "status": "ok",
    "type": "job_added",
    "job_id": "job-uuid-1234",
    "job": {
      "id": "job-uuid-1234",
      "file_name": "file.iso",
      "dest_dir": "/path/to/downloads",
      "downloaded": 0,
      "total": 10485760,
      "state": "Downloading"
    }
  }
  ```
- **Notes**: only `url` is required; `dest_dir` falls back to the persisted default. `file_name`
  overrides the name the engine would resolve, and `paused: true` creates the job in `Paused`
  without starting it. `checksum` is the two-element `[algorithm, hex]` array the engine verifies
  against after the last byte is published, and `headers` is an object of header name → value.
  `exists_policy` is §2.9. `origin_page` is the page the download was started from: it is stored
  with the job and is what "Refresh download address" reopens, ahead of the Referer. It is never
  fetched, and it is absent for a typed URL. `facts` is the add dialog's own `probe` answer
  (§2.12): when present the job starts from it and does not probe again, so a link whose server
  allows one stream is asked once. Omit it and the job probes for itself.
  `dialog_cap` says the file-info dialog that created this job is still on screen (P-37): write
  at full speed up to that many bytes, then trickle, until `adopt_job` (§2.3c) lifts the budget.
  It is absent for every ordinary add. `segment_urls` is an optional ordered list of HLS segment
  URLs resolved by the browser extension from an `.m3u8` media playlist; when present (or when
  `url` itself is an `.m3u8` playlist or sequential `.ts` stream), the engine downloads and
  assembles the stream segments in order. `segment_durations` is an optional parallel array of
  per-segment `#EXTINF` durations (in seconds) captured alongside `segment_urls`, letting the
  engine report duration progress immediately even when the `.m3u8` manifest cannot be re-fetched
  from the engine. `post_data` / `post_content_type` replay a form-submitted `POST` request
  when present; `prior_post_data` / `prior_post_content_type` preserve the original form submission
  across a `301`/`302`/`303` downgrade to `GET` so the engine can re-submit `original_url` if the
  redirected target expires. The response's `job` is the row as the engine has it
  then, so a dialog can show the name and size without a second call; it is absent from hosts that
  predate the field.

### 2.3c `adopt_job` (Start applies the dialog's choices)
- **Request**:
  ```json
  {
    "v": 1,
    "id": "ad1",
    "action": {
      "type": "adopt_job",
      "job_id": "job-uuid-1234",
      "dest_dir": "/path/to/downloads/video",
      "file_name": "renamed.iso",
      "checksum": null,
      "paused": false
    }
  }
  ```
- **Response**: `{"status": "ok", "type": "empty"}`, or an error string.
- **Notes**: the job already exists — the file-info dialog created it when it opened — and may
  already be downloading. `adopt_job` applies the name, folder and checksum the user chose without
  restarting the transfer: a folder change moves the part file **under the live connection** (a
  rename on the same volume, a copy of the arrived bytes across volumes), so a single-use link is
  never asked again. `paused: true` (Download Later) pauses after the move; `paused: false`
  (Start) resumes a job that paused or failed while the dialog was open. A job that already
  completed keeps the file it published.

### 2.3 `pause_job` / `resume_job` / `cancel_job`
- **Request**:
  ```json
  {
    "v": 1,
    "id": "p1",
    "action": {
      "type": "pause_job",
      "job_id": "job-uuid-1234"
    }
  }
  ```
  `resume_job` and `cancel_job` carry the same single `job_id`.
- **Response**:
  ```json
  {
    "v": 1,
    "id": "p1",
    "status": "ok",
    "type": "empty"
  }
  ```
- **Notes**: `pause_job` is lossless: the segment table and the part file stay, and `resume_job`
  continues where it stopped. **`cancel_job` is destructive**: it marks the job `Cancelled` and
  deletes its temporary part file. It is not a pause: a GUI that offers pause sends `pause_job`
  and closes the window. Permanent removal is `remove_job` (§2.10).
  `resume_job` also accepts a `Paused`, `Queued` or `Failed` job. A failed job clears its
  sentence and retries at once, with no prompt and no separate probe: if the address is live again
  it continues from its bytes, and if the reply is still not the file the attempt ends the same way
  (ADR-0064, ADR-0071). A source result is never a state of its own.

### 2.3b `set_job_speed_limit` (ADR-0015)
- **Request**:
  ```json
  {
    "v": 1,
    "id": "sl1",
    "action": {
      "type": "set_job_speed_limit",
      "job_id": "job-uuid-1234",
      "bytes_per_sec": 524288
    }
  }
  ```
- **Response**:
  ```json
  {
    "v": 1,
    "id": "sl1",
    "status": "ok",
    "type": "empty"
  }
  ```
- **Notes**: the runtime per-download limit, in bytes per second; `0` clears it. It applies to a
  running download within one in-flight wait and is persisted on the job row, so it survives
  pause → resume and a restart, and is already in place when a paused or queued job next starts.
  An unknown `job_id` is an error. It is never part of `add_job`: the UI sets a limit only on a
  download that already exists.

### 2.3c `restart_job`
- **Request**:
  ```json
  {
    "v": 1,
    "id": "rz1",
    "action": {
      "type": "restart_job",
      "job_id": "job-uuid-1234",
      "restart": true
    }
  }
  ```
- **Response**: the usual `empty` answer.
- **Notes**: the answer to the "Do you want to download this file from the beginning?" prompt. The
  job enters `NeedsRestart` when a resume asking `bytes=<offset>-` is answered with `200` (the
  server ignored `Range`); the checkpoint is kept while the box is up. `restart: true` resets the
  segment plan and starts a plain `GET` from byte 0; `restart: false` leaves the job `Paused` with
  its bytes, and a later resume asks again. A job not in `NeedsRestart` is an idempotent no-op.
  `resume_job` deliberately does not accept `NeedsRestart`.

### 2.4 `refresh_job` (URL Refresh)
- **Request**:
  ```json
  {
    "v": 1,
    "id": "r1",
    "action": {
      "type": "refresh_job",
      "job_id": "job-uuid-1234",
      "new_url": "https://example.com/new-signed-link",
      "headers": { "User-Agent": "..." },
      "cookies": "new_session=xyz"
    }
  }
  ```
- **Response**:
  ```json
  {
    "v": 1,
    "id": "r1",
    "status": "ok",
    "type": "empty"
  }
  ```
- **Notes**: `headers` and `cookies` are optional. Any header or cookie supplied replaces the job's
  existing header of the same name (case-insensitively); headers that are omitted are preserved from
  the job's stored request context so a manual URL-only refresh does not drop captured browser
  cookies or `Referer`.

### 2.5 `pause_all` / `resume_all`
- **Request**:
  ```json
  {
    "v": 1,
    "id": "pa1",
    "action": {
      "type": "pause_all"
    }
  }
  ```
  `resume_all` carries nothing but its own `type`.
- **Response**:
  ```json
  {
    "v": 1,
    "id": "pa1",
    "status": "ok",
    "type": "empty"
  }
  ```

### 2.6 `list_jobs`
- **Request**:
  ```json
  {
    "v": 1,
    "id": "l1",
    "action": {
      "type": "list_jobs"
    }
  }
  ```
- **Response**:
  ```json
  {
    "v": 1,
    "id": "l1",
    "status": "ok",
    "type": "job_list",
    "jobs": [
      {
        "id": "job-1",
        "url": "https://cdn.example.com/file.zip",
        "original_url": "https://example.com/file.zip",
        "file_name": "file.zip",
        "server_file_name": null,
        "dest_dir": "/downloads",
        "downloaded": 1048576,
        "total": 10485760,
        "estimated_total": null,
        "duration_secs": null,
        "downloaded_duration_secs": null,
        "state": "Downloading",
        "state_detail": null,
        "fail_kind": null,
        "restart_reason": null,
        "notice": null,
        "speed": 0,
        "priority": 1,
        "created_at": 1700000000,
        "last_activated": 1700000060,
        "started_at": 1700000060,
        "completed_at": null,
        "speed_limit": 524288,
        "referer": "https://example.com/downloads",
        "origin_page": "https://example.com/releases/tag/v1",
        "segments": [
          { "start": 0, "end": 5242879, "done": 5242880, "state": "complete" },
          { "start": 5242880, "end": 10485759, "done": 2621440, "state": "active" }
        ],
        "connections": [
          { "id": 1, "downloaded": 5242880, "status": "Completed." },
          { "id": 2, "downloaded": 2621440, "status": "Receiving data..." }
        ]
      }
    ]
  }
  ```
  `segments` is the bounded per-range telemetry the Connections tab draws (ADR-0017): inclusive
  offsets that tile the file exactly, `done` values summing to the job's `downloaded`, and a state
  of `idle`, `partial`, `active`, `complete` or `failed`. Ranges with a worker on them are never
  merged, so the number of `active` ranges is the live connection count; the list is capped at 64
  ranges per job, with the non-worker ranges folded into contiguous buckets when a run has
  more segments than that. A host built before the field existed sends none.

  `connections` is the per-connection slot telemetry for the connection table (P-35): each entry
  has a 1-based slot `id` (`1..=N`), cumulative `downloaded` bytes across all slices handled by that
  connection slot, and a `status` string (`"Connecting..."`, `"Receiving data..."`, `"Completed."`,
  `"Disconnect."`).

  For segmented `.m3u8` downloads whose exact final byte total is not yet known, `total` stays `null` until completion while optional `estimated_total` (bytes), `duration_secs`, and `downloaded_duration_secs` are omitted when `null` (`#[serde(default, skip_serializing_if = "Option::is_none")]`) so clients can render `Duration` + `(~size)` and duration-based progress without fabricating a known `total`.

`state` is the host's `JobState` name: `Queued`, `Probing`, `Downloading`, `Pausing`, `Paused`,
`Verifying`, `NeedsRestart`, `Completed`, `Failed` or `Cancelled`. `state_detail` carries the
optional human-readable reason (`NeedsRestart`, failure text). `fail_kind` is present only when
`state` is `Failed` and names the kind: `network`, `disk`, `http`, `source_changed`, `io` or
`checksum`. `source_changed` is a **source result** — the attempt ended because the reply was not
the file (expired address, sign-in page); it is a result, not a state, and a job carrying it is
still a `Failed` job that `resume_job` retries (ADR-0071). A host built before the field existed
sends nothing, and a client then has no failure kind to render.
`restart_reason` is present only when `state` is `NeedsRestart`: `ranges` when a resume was
answered with the whole file, `last_modified` when the reply's date differs from the one the job
recorded, or `corruption` when the 64-byte resume-seam check failed three times (ADR-0078). They
share the same answer — Yes restarts from zero, No keeps the bytes — but carry different wording,
and the client picks it from this field. A split-seam mismatch is not a question: the download
collapses to one connection and keeps its bytes (ADR-0077).

`notice` is an optional one-shot informational code for the client. `single_stream` follows a
64-byte seam mismatch that collapsed the download to one connection (ADR-0077); the client shows
one informational box and asks nothing. Absent for every ordinary job. A host built before the
field existed sends nothing.
`created_at` is Unix seconds. `total` is `null` until the probe knows the size.

`original_url` is the address the user added, before any redirect; `url` is the address the
transfer is using now. The duplicate-link lookup keys on the post-redirect address whose headers
arrived, which for a browser handoff is the handoff's resolved address, and it also accepts
`original_url` (ADR-0031 decision 1, superseded by ADR-0145). The transfer address is what the
download dialogs display. A host built before the field existed sends nothing, and the client
falls back to `url`.

`server_file_name` is the sanitized `Content-Disposition` name the server sent when it differs from
`file_name`, while the transfer is still running. It is what the late-name question asks about;
Yes applies it with `adopt_job` and No leaves `file_name`. It is `null` for a job whose name was
settled before it started, and on a host built before the field existed.

`speed` is the job's transfer-rate figure in bytes per second, measured by the engine from the
bytes its file writes have confirmed (ADR-0039, ADR-0117). It is the previous 2.5 s window plus
the current one (a 2.5–5 s average) and it is **the measured figure, not a capped one** (ADR-0118):
a reported number is not lowered to the active speed limit; the meter is a measurement. The dialog
marks an active per-job limit with `(Limited)`. The figure reads `0` once both windows are empty —
about 5 s after the last byte — and whenever the job is not running.

A client that has ever received a nonzero `speed` must trust it, including a later `0`: the host's
window has already decayed the figure. The downloaded-delta fallback exists only for a host that has
never sent a rate; a host built before the field carried a rate always sends `0`. Per-range rates
are still derived by the client from `segments[].done` deltas between frames (ADR-0017 decision 5).

`last_activated` is the most recent start or resume, and it is the default sort key; `started_at`
is the first time the job began transferring, and `completed_at` is when it reached `Completed`.
All are Unix seconds; `started_at` and `completed_at` are `null` until they happen, and a paused job
that has never run has no `started_at`.

### 2.7 `get_settings` / `set_settings` (ADR-0013)
- **Request** (`get_settings`):
  ```json
  {
    "v": 1,
    "id": "gs1",
    "action": {
      "type": "get_settings"
    }
  }
  ```
- **Request** (`set_settings`):
  ```json
  {
    "v": 1,
    "id": "ss1",
    "action": {
      "type": "set_settings",
      "settings": {
        "max_conns_per_file": 8,
        "max_concurrent_jobs": 3,
        "default_download_dir": "C:\\Users\\me\\Downloads",
        "speed_limit_global": 4194304,
        "debug_mode": false
      }
    }
  }
  ```
- **Response** (both actions; the effective values after any clamping/applying):
  ```json
  {
    "v": 1,
    "id": "gs1",
    "status": "ok",
    "type": "settings",
    "settings": {
      "max_conns_per_file": 8,
      "max_concurrent_jobs": 3,
      "default_download_dir": "C:\\Users\\me\\Downloads",
      "speed_limit_global": 4194304,
      "debug_mode": false,
      "start_immediately": true
    }
  }
  ```
- **Notes**: the host owns these values in the SQLite `settings` table; `anchor-qt` keeps no
  local preferences file. Every field is optional on the wire and falls back to the engine's
  default (`8`, `3`, none, `0`, `false`, `true`), so clients built against another revision
  interoperate.
  Numeric values apply to a running engine immediately: `max_conns_per_file` caps a job's
  connections, `max_concurrent_jobs` gates new and resumed jobs, and `speed_limit_global` is the
  aggregate cap every download shares, in bytes per second (`0` = unlimited; ADR-0015). Lowering
  `max_concurrent_jobs` stops the newest active downloads losslessly — they wait as `Queued`
  while the earliest-added downloads keep their slots (ADR-0014). `default_download_dir` is used
  for jobs that name no destination, and `debug_mode` is read by the Qt GUI at startup, before
  its window opens, so it takes effect from the next launch; it decides the debug console only —
  both processes keep a log file under `logs/` whether or not it is set. `start_immediately` defaults
  to on: the add dialog's request is also the transfer; with it off, a browser capture makes no
  request until Start.
  Authentication: like every action
  except `hello`.

### 2.8 `check_target` (ADR-0018)

The add flow asks what is at the destination before it enqueues anything: this is the read-only
half of the file-exists policy and of the disk preflight.

- **Request**:
  ```json
  {
    "v": 1,
    "id": "ct1",
    "action": {
      "type": "check_target",
      "dest_dir": "C:\\Users\\me\\Downloads",
      "file_name": "file.iso",
      "job_id": "job-uuid-1234"
    }
  }
  ```
  `dest_dir` is optional and falls back to the persisted default exactly as `add_job` does.
  `job_id` is optional and names the dialog's own job (the one created when the window opened),
  so the answer can say how much of that job's declared length is still to be written.
- **Response**:
  ```json
  {
    "v": 1,
    "id": "ct1",
    "status": "ok",
    "type": "target_check",
    "result": {
      "dest_dir": "C:\\Users\\me\\Downloads",
      "file_name": "file.iso",
      "exists": true,
      "existing_size": 5242880,
      "suggested_name": "file_2.iso",
      "resumable_job_id": "job-uuid-1234",
      "free_space": 107374182400,
      "part_remaining": 5242880,
      "resumable_remaining": 0
    }
  }
  ```
- **Notes**: strictly read-only — it creates, deletes and touches nothing, and it is safe to call
  on a destination that does not exist yet. `suggested_name` is the first free `name_N.ext` the
  publish step would pick (`file.iso` itself when it is free, case-insensitive like the publisher;
  the numbering starts at `_2`, and skips the targets unfinished jobs have reserved).
  `resumable_job_id` is the persisted job that owns `dest_dir/file_name`, if one exists, so the
  dialog can offer to resume it instead of starting a duplicate. `free_space` is the
  bytes available to this user on the volume holding the destination, or `null` when it cannot be
  read; the client compares it with the bytes still to be written and warns, and it never blocks
  the download (`null` means "no advice", and a job that runs out of room still fails as
  `Failed(Disk)` with a readable reason). `part_remaining` is `total - allocated` for the job
  named by `job_id`, and `resumable_remaining` is the same for `resumable_job_id`: the part
  file's real holding on the volume is subtracted, so a sparse part file reports only the ranges
  written, a filesystem without sparse support reports the reserved length, and a folder the job
  has not moved to yet reports the whole total (ADR-0097). `null` when no job was named or its
  size is unknown.

### 2.9 `add_job` file-exists policy (ADR-0018)

`add_job` accepts one optional field, `exists_policy`, alongside the fields in §2.2:

| value | meaning |
| --- | --- |
| absent / `null` | today's behaviour: publish without clobbering, bumping to `name (N).ext` when the name is taken |
| `"rename"` | resolve the first free `name (N).ext` while creating the job, so the name shown at add time is the published one; publication still bumps if the name is taken meanwhile |
| `"overwrite"` | remove the existing target and the part file of the job that owned it, then publish under the original name |
| `"resume"` | hand the download to what exists: a persisted job that owns the target is resumed (same job id, no duplicate), or a target already complete at the probed size becomes a job that is `Completed` with no body byte fetched. When neither applies the request fails with a readable error and nothing is created or deleted |

The policy governs; it is not advice. A client that only wants the numbers sends `check_target` and
leaves `exists_policy` absent.

### 2.10 `remove_job`

- **Request**:
  ```json
  {
    "v": 1,
    "id": "rm1",
    "action": {
      "type": "remove_job",
      "job_id": "job-uuid-1234",
      "delete_file": true
    }
  }
  ```
- **Response**: `"type": "empty"`.
- **Notes**: removes the job from the list and from persistent storage, cancelling it first if it
  is running. With `delete_file: true` it also deletes the `.anchor` part file of an unfinished job
  or the completed output file of a finished one. With `false` the row disappears and the file
  stays on disk. Removing an unknown id is a no-op. This is the permanent removal action; it is not
  a pause (see §2.3).

### 2.11 `get_job`

- **Request**:
  ```json
  {
    "v": 1,
    "id": "gj1",
    "action": {
      "type": "get_job",
      "job_id": "job-uuid-1234"
    }
  }
  ```
- **Response**:
  ```json
  {
    "v": 1,
    "id": "gj1",
    "status": "ok",
    "type": "job_detail",
    "job": {
      "id": "job-uuid-1234",
      "url": "https://example.com/file.zip",
      "file_name": "file.zip",
      "dest_dir": "C:\\Users\\me\\Downloads",
      "downloaded": 1048576,
      "total": 10485760,
      "state": "Downloading",
      "state_detail": null,
      "fail_kind": null,
      "restart_reason": null,
      "notice": null,
      "speed": 0,
      "priority": 1,
      "created_at": 1700000000,
      "last_activated": 1700000060,
      "started_at": 1700000060,
      "completed_at": null,
      "speed_limit": null,
      "segments": []
    }
  }
  ```
  An unknown id still returns `status: "ok"` with `"job": null`; it is not an error.
- **Notes**: the `job` object has the same shape as one entry of `list_jobs` (§2.6). The null form
  lets an open download window close when its job was deleted elsewhere.

### 2.12 `probe`

- **Request**:
  ```json
  {
    "v": 1,
    "id": "pr1",
    "action": {
      "type": "probe",
      "url": "https://example.com/file.iso",
      "headers": { "Referer": "https://example.com" },
      "cookies": "session=abc",
      "post_data": "token=abc&export=csv",
      "post_content_type": "application/x-www-form-urlencoded"
    }
  }
  ```
- **Response**:
  ```json
  {
    "v": 1,
    "id": "pr1",
    "status": "ok",
    "type": "probe_result",
    "result": {
      "url": "https://example.com/file.iso",
      "final_url": "https://cdn.example.com/file.iso",
      "file_name": "file.iso",
      "total_len": 10485760,
      "ranges_honoured": true,
      "content_type": "application/octet-stream",
      "content_disposition": "attachment; filename=\"file.iso\"",
      "etag": "\"abc123\"",
      "last_modified": "Wed, 21 Oct 2026 07:28:00 GMT",
      "error": null
  }
  ```
- **Notes**: read-only, and never a failure response for a bad URL. A malformed or unreachable URL
  still returns `status: "ok"` with `result.error` set and `file_name` filled with the best
  fallback, so the add dialog can show the reason and keep editing. `final_url` is the redirect
  target when the probe followed one. `total_len` is `null` when the server sends no length.
  `ranges_honoured` is what the engine observed for `Range` support; `false` means one connection,
  not a failure. `content_disposition`, `etag` and `last_modified` are the raw evidence the add
  can replay to `add_job` (see 2.2's `facts`), so the job does not ask the server a second time.

### 2.13 `enqueue_prompt` / `pop_prompt` / `list_prompts` / `remove_prompt`

The browser handoff queue. The GUI drains it with `pop_prompt`; `enqueue_prompt` is normally sent
by the Native Messaging bridge, not by the GUI.

- **`enqueue_prompt`** request:
  ```json
  {
    "v": 1,
    "id": "ep1",
    "action": {
      "type": "enqueue_prompt",
      "prompt": {
        "id": "prompt-uuid-1234",
        "url": "https://example.com/file.zip",
        "file_name": "file.zip",
        "dest_dir": "C:\\Users\\me\\Downloads",
        "headers": { "Referer": "https://example.com" },
        "cookies": "session=abc",
        "origin_page": "https://example.com/releases/tag/v1",
        "final_url": "https://cdn.example.com/file.zip",
        "size": 10485760,
        "mime": "application/zip",
        "segment_urls": [
          "https://cdn.example.com/stream/segment-01.ts"
        ],
        "segment_durations": [6.0],
        "post_data": "token=abc&export=csv",
        "post_content_type": "application/x-www-form-urlencoded",
        "prior_post_data": "token=abc&export=csv",
        "prior_post_content_type": "application/x-www-form-urlencoded"
      }
    }
  }
  ```
  `final_url` is where the browser's redirect chain ended, when the extension saw it: the
  file-info dialog starts its job there, so a one-hop handoff (a yt1s tunnel answers `302`) is
  not walked again (P-37). `size` is Chrome's decoded download total
  (`DownloadItem.totalBytes`), not the response `Content-Length`: the header can describe a gzip
  or Brotli body and would make the job stop early. `0` or an absent value means unknown; the
  host probes, or the transfer's first response supplies the size. `mime` is the type the browser
  observed. All three are optional and absent from older senders.
  Response: `job_added` with `job_id` set to the prompt id. If a prompt with the same URL is
  already queued, the existing prompt id is returned and nothing is added. The native-messaging
  bridge does not treat this answer as acceptance by itself: it waits until the GUI has taken the
  prompt (ADR-0116) before it tells the extension the handoff is accepted.
- **`no_app` refusal (ADR-0024).** A daemon with **no GUI client attached** refuses the prompt with
  an error whose message is exactly `no_app`, and queues nothing:
  ```json
  { "v": 1, "id": "ep1", "status": "error", "error": "no_app" }
  ```
  Queueing into a daemon no window is attached to would let the browser cancel its download for a
  dialog nothing can ever show, so the bridge starts the app and retries until a window takes the
  prompt. The host itself never opens a window; a GUI client is a connection whose `hello` names
  `anchor-qt`. A client that reconnects as a GUI client — even on the
  same connection — makes the very next enqueue succeed.
- **`pop_prompt`** carries no fields. Response:
  ```json
  {
    "v": 1,
    "id": "pp1",
    "status": "ok",
    "type": "prompt",
    "prompt": { "id": "prompt-uuid-1234", "url": "https://example.com/file.zip" }
  }
  ```
  `prompt` is `null` when the queue is empty. Popping removes it: the caller owns it from then on.
- **`list_prompts`** returns `"type": "prompt_list"` and `prompts`, the queue in arrival order,
  without removing anything.
- **`remove_prompt`** drops one queued prompt by id and returns `"type": "empty"`:
  ```json
  { "v": 1, "id": "rp1", "action": { "type": "remove_prompt", "prompt_id": "prompt-uuid-1234" } }
  ```
  The native-messaging bridge uses it when its five-second handoff wait expires: the browser keeps
  the download and no duplicate dialog can appear later. It never dispatches the prompt and never
  creates a job. Removing a prompt the GUI already popped is a no-op.
- **Notes**: `file_name` and `dest_dir` are optional prefill hints from the browser. `headers` and
  `cookies` must be forwarded unchanged to `probe` / `add_job`; they are never logged.
  `origin_page` is the page the capture came from; it must be forwarded to `add_job` unchanged so
  the download can reopen it later. `extension_version` is the product version the extension
  reported, for logs. `extension_api` is the handoff contract it implements (missing means
  contract 1); `extension_ok` is false when the host judged that contract too old. The app uses
  the pair to offer the extension reload instructions once per session (ADR-0151, ADR-0162).

### 2.14 `shutdown` (ADR-0023)

Asks the daemon to stop. The window's Exit is the whole application leaving and the daemon is part
of the application, so Exit sends this and the daemon goes with it: no download keeps running with
no window on screen to stop or watch it. Closing the window to the tray does **not** send it — that
is the same rule read the other way, and the downloads continue in the background.

```json
{ "v": 1, "id": "sd1", "action": { "type": "shutdown" } }
```

Response: `"status": "ok"`, `"type": "empty"`. The answer is written before the daemon begins to
stop, so a client that is already tearing its own side down still sees what its request did. The
daemon then exits; bytes already checkpointed are what a later start resumes from.

### 2.15 `subscribe` (change feed)

Asks **this connection** to receive job and prompt frames. Per connection and opt-in: a client
that never subscribes sees exactly the request/reply stream it saw before — which is what the
Native Messaging bridge and the CLI rely on.

- **Request**:
  ```json
  { "v": 1, "id": "sub1", "action": { "type": "subscribe" } }
  ```
  Response: `"status": "ok"`, `"type": "empty"`. Asking again is harmless: the newest registration
  wins. The registration ends with the connection.
- **Then the connection receives event frames** — the same one-line JSON framing and the same
  writer as replies, but with no `id`:
  ```json
  { "v": 1, "event": "jobs_changed", "jobs": [ … exactly the shape `list_jobs` answers with … ] }
  { "v": 1, "event": "prompt_available" }
  ```
- **`jobs_changed` is a whole-list snapshot, never a delta.** A client replaces what it held; a
  frame that is dropped or coalesced cannot desync it, because the next frame restates everything.
  The host leans on that: a connection that falls behind loses intermediate frames instead of
  queueing them. One frame is sent right after `subscribe`, so a client can paint from the feed
  alone.
- **When frames arrive.** A job's own progress paces the feed: the engine publishes a snapshot
  every 256 KiB written and on every state change, and each publish produces a `jobs_changed`
  frame (ADR-0032), but never more often than **once per 100 ms**: an update inside the window
  waits for the next frame. A fast transfer therefore updates about ten times a second, a slow one
  a few times, and a stalled one stops producing frames at all — its last figures freeze, and the
  client's own stall rule reads that as `0 B/s` after its timeout. Commands that change jobs (add,
  pause, resume, remove, settings) also produce a frame, driven by the command that caused it,
  under the same ceiling.
  A 300 ms liveness tick remains, but it is **catch-up, not the refresh rate**: it sends the first
  frame to a new subscriber, re-sends a frame a slow connection could not take, and keeps a job
  that can still move from going silent while it publishes nothing. When nothing can move
  (everything paused, completed, failed, cancelled) and no frame is owed, the feed is silent; with
  no subscribed connection it does not sample at all.
- **`prompt_available` is a nudge, not a delivery.** The prompt is still taken with `pop_prompt`
  (§2.13), so cookies and headers never ride a frame. The nudge is driven by the queue's **count of
  prompts ever added**, not by its length: every new prompt is announced once, even when a pop and
  an add between two samples leave the length unchanged (P-23). A nudge that could not be queued to
  every subscriber repeats at the next sample. A client should answer a nudge by draining
  `pop_prompt` until it answers with no prompt, so a burst opens every dialog.
- **Ordering.** Frames can arrive between any two replies; match replies by `id` and treat frames as
  unsolicited state updates. A reply is queued before the change it caused is announced, so the
  answer to a `pop_prompt` cannot be overtaken by the `prompt_available` for the same pop.
- `list_jobs`, `get_job` and `list_prompts` all remain valid: the first paint and a manual refresh
  simply ask.

## 3. Chrome / Brave Native Messaging Protocol

Transport: Standard Input / Standard Output (`stdin` / `stdout`).
Framing: 4-byte little-endian unsigned integer message length prefix, followed by UTF-8 encoded JSON.
Maximum Message Size: 1,048,576 bytes (1 MB, enforced by Chrome).

### 3.1 Extension -> Host Messages

#### Handshake (`hello`)
```json
{
  "v": 1,
  "id": "nm-hello-1",
  "type": "hello",
  "ext_version": "0.1.0"
}
```

#### Add Download (`add_download`)
```json
{
  "v": 1,
  "id": "nm-add-1",
  "type": "add_download",
  "ext_version": "0.2.4",
  "ext_api": 1,
  "url": "https://example.com/file.iso",
  "final_url": "https://cdn.example.com/file.iso",
  "referrer": "https://example.com/download.html",
  "origin_page": "https://example.com/downloads",
  "filename": "file.iso",
  "mime": "application/octet-stream",
  "size": 104857600,
  "user_agent": "Mozilla/5.0 ...",
  "headers": {
    "User-Agent": "Mozilla/5.0 ...",
    "Referer": "https://example.com/download.html"
  },
  "cookies": "OSID=target",
  "prior_cookies": "SID=initial; HSID=initial",
  "post_data": "token=abc&export=csv",
  "post_content_type": "application/x-www-form-urlencoded",
  "prior_post_data": "token=abc&export=csv",
  "prior_post_content_type": "application/x-www-form-urlencoded",
  "origin": "downloads_api"
}
```

`size` is the browser's decoded download total (`DownloadItem.totalBytes`), not the response
`Content-Length`; `0` means unknown. The captured `response_headers` still carry the wire headers
for diagnostics, but the encoded length is never used as the job's total. See ADR-0033.

`user_agent` is the browser User-Agent. The Chrome downloads path sends it explicitly and omits
`request_headers`/`response_headers` on the standard handoff; the host fills `User-Agent` from
`user_agent` when no request-header map carries one. The Firefox path still sends the captured
request headers.

`prior_cookies` is present only when the browser moved from the initial `url` to a different
`final_url`. The host merges it before `cookies`, name-based and first occurrence wins; the target
host fills only names the initial hop did not have. The merged header is used for the handoff's
first request; an engine-handled cross-origin redirect still strips cookies.

### 3.2 Host -> Extension Responses

#### Accepted

Only upon receiving this message is the extension permitted to cancel/erase the browser's download.
`accepted` means the GUI has taken the handoff (popped the prompt) and, when
`start_immediately` is on, the provisional job is normally present; the bridge waits up to one
second for it but does not reject the handoff if the dialog owns the add without a job yet. It is
not sent merely because a prompt was queued (ADR-0116). `handoff_id` names the queued prompt;
`job_id` is the provisional or duplicate job when one is visible, otherwise the prompt id (the
option is off or the dialog owns the add).
```json
{
  "v": 1,
  "id": "nm-add-1",
  "type": "accepted",
  "job_id": "job-uuid-123",
  "handoff_id": "prompt-uuid-1234",
  "action": "new"
}
```
Or if duplicate:
```json
{
  "v": 1,
  "id": "nm-add-1",
  "type": "accepted",
  "job_id": "job-uuid-123",
  "handoff_id": "prompt-uuid-1234",
  "action": "duplicate"
}
```

#### Rejected

The host refuses the handoff and the extension lets the browser download proceed.
`reason` is one of `app_unavailable`, `missing_url`, `unsupported_scheme` (only `http(s)`
URLs are accepted; `file://` and every other scheme can never be fetched by the engine), and
`app_busy` (the GUI did not take the prompt within five seconds; the prompt was removed).
```json
{
  "v": 1,
  "id": "nm-add-1",
  "type": "rejected",
  "reason": "app_unavailable"
}
```
`app_unavailable` also covers the start bound: nothing was running, the bridge started the app, and
no window had taken the prompt when the bound passed (20 s, `APP_START_TIMEOUT`). The browser's
paused download then resumes; the extension never cancels anything without an `accepted`.

#### Refresh Candidate
```json
{
  "v": 1,
  "id": "nm-add-1",
  "type": "refresh_candidate",
  "job_id": "job-uuid-123",
  "needs_user_confirm": true
}
```

### 3.3 The handoff with Anchor closed (`app_unavailable` is the fallback, not the answer)

The bridge never becomes a downloader. With no daemon answering it **starts the app** — the
sibling `anchor` executable, stdio detached from Chrome's pipes, `ANCHOR_DATA_DIR` / `ANCHOR_IPC`
set from its own config when those are isolated — and waits, bounded, for the daemon to answer.
With a daemon that answers but no window attached, it starts the app and retries the queue until a
window takes the prompt. With the app closed, a browser download starts the app and its dialog.

- One launch per bridge process: a burst of handoffs on one Chrome port opens one window.
- Past the bound the answer is `rejected` / `app_unavailable` and the browser keeps the download.
- The app owns its daemon (`--lifeline-stdin`), so the app that this starts is also what keeps the
  daemon alive; nothing here can leave a headless downloader behind.

