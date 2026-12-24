# Threat model: GG
<!-- threat-model-format: 1 -->

Reviewed by an owner on 2026-12-24.

## System
GG is a desktop GUI for the Jujutsu (jj) version control system. It runs on a developer's machine as that
developer, typically with no sandbox, and embeds pinned `jj-lib`, `jj-cli` and `gix`; it also drives the `git` binary.
The backend is Rust (`src/`), the frontend Svelte/TypeScript (`app/`). Two modes share one worker and one frontend:
`gg gui` opens Tauri webview windows that call IPC commands; `gg web` serves the frontend and a JSON API from an
Axum server on `127.0.0.1` (random port by default) to the developer's browser. The binary also re-executes itself
as the askpass helper of git and ssh. It ships as platform bundles and as the `gg-cli` crate.
Not shipped: `e2e/`, `app/**/*.test.ts`, `app/mocks.ts`, `src/**/tests*`, `res/test-repo.zip`, `.github/`, `doc/`.
jj 0.48 loads repo-level config through its secure-config store, outside the workspace directory.
Deployment: a single-developer workstation, whose operator is the party to protect. The machine may hold untrusted
filesystem content and receive untrusted internet content; other processes on the same host are outside the model.

## Principals
- P1 Remote repository author: wrote content that the developer clones or fetches. Controls: commit descriptions,
  author names and emails, timestamps, bookmark, tag and remote-ref names, tree paths, file contents (text,
  binary, symlink targets, submodule entries), conflicts, the size and shape of history. Trusted for: nothing.
- P2 Git remote server: answers a fetch, push or clone (may be P1). Controls: sideband text, the text of
  credential prompts (HTTP user and host, ssh keyboard-interactive prompts), advertised refs. Trusted for: nothing.
- P3 Author of a workspace directory that the developer received as files (archive, copied or shared folder), not
  by clone or fetch. Controls: everything P1 controls, plus what never travels through Git: the on-disk `.jj/` and
  `.git/` state (operation log, views, workspace-store paths, working-copy state, `.git/config` with remotes and
  `core.excludesFile`) and untracked working-copy files. Trusted for: nothing. Far fewer developers meet P3 (V3).
- P4 Remote host reaching web mode: a different machine that connects to the web-mode port, or a website whose
  page makes the developer's browser send requests to that port (cross-site request, DNS rebinding, framing).
  Controls: method, path, body and the headers that its position allows, while `gg web` runs. Trusted for: nothing.
- P5 Developer: the operator of the workstation. Operates the UI, chooses the workspace, the command line, the
  user-level jj config, clone URLs and credentials. Every other process on the same host, under any OS user, is
  treated as P5 (N4). Trusted for: everything.

## Assets
- A1 Code execution as the developer: every process GG starts (external diff and merge tools, git, ssh, its own
  askpass helper, the browser).
- A2 Git credentials: passwords, tokens and passphrases typed into the input dialog and relayed to git or ssh.
- A3 Files outside the opened workspace, GG's temporary directories and GG's state directory.
- A4 Repository integrity and intent (low priority): a mutation changes only the revisions, refs and remotes that
  the developer chose. It matters when the effect leaves a hostile repository (a push, another workspace).
- A5 Truthful display: descriptions, paths, diffs, ref names, prompts and errors show what the repository holds.
- A6 Local data served by GG: contents of other workspaces, the recent-workspace list, saved presets.

## Wanted
- W1 Repository data makes GG start a program, or pass an argument, that the developer's config did not name.
  Where: S1, S3, S4. Why: A1, the worst result for a developer tool.
- W2 A repository-controlled path (tree entry, workspace-store path, symlink, `core.excludesFile`) makes GG read or
  write outside the workspace or its temporary directory. Where: S2, S3. Why: A3.
- W3 A repository string runs as script or markup in the webview or browser page, where it can call the IPC
  commands or the HTTP API. Where: S5, S6, S7. Why: leads to A1 and A2.
- W4 A credential reaches a party the developer did not intend: released to a different prompt or remote than the
  one shown, or typed into a prompt that P2 or P3 shaped to mislead (spoofed text, unmasked field).
  Where: S4, S7. Why: A2.
- W5 A remote host (P4) reads repository data or runs a mutation, clone, open or shutdown through the web-mode
  API, directly or through the developer's browser. Where: S6. Why: A6, and A1 and A3 through S2 and S3.
- W6 Low priority: a mutation acts on something other than what the UI showed, because repository-controlled names
  or ids confuse GG's own resolution, and the effect leaves the hostile repository (a push of the developer's
  commits to a remote that they did not choose). Where: S3, S7. Why: A4.
- W7 Repository data crashes GG through a memory-safety defect in GG's own code that can lead to code execution
  (`unsafe` blocks, FFI, an unchecked length or index). Where: S2, S3, S5. Why: A1.
- W8 Low priority: repository data makes GG hang or exhaust memory (an unbounded read, diff, revset or render).
  A crash with no path to code execution ranks the same. Where: S2, S3, S7. Why: availability of the tool.

## Not wanted
- N1 Defects in Jujutsu (`jj-lib`, `jj-cli`) or Git (`git`, `gix`) themselves: how they parse repositories and
  config, and the tools and hooks that they run by their own rules. GG's misuse of their APIs stays wanted.
  Reason: handled elsewhere (upstream). Source: owner statement, 2026-12-24.
- N2 Defects in Tauri, wry or the platform webview themselves. GG's configuration and use of them (capabilities,
  command handlers, window labels, events) stays wanted.
  Reason: GUI security is largely delegated to the framework. Source: owner statement, 2026-12-24.
- N3 RUSTSEC-2024-0429 (glib `VariantStrIter`). Reason: accepted risk, code path not used. Source: `.cargo/audit.toml`.
- N4 A result that needs another process on the developer's machine, under any OS user: a local client of the
  web-mode port, a reader of the askpass socket, of log files or of GG's state directory. A browser that carries
  a remote website's request is P4, not this entry. Reason: trusted principal. Source: owner statement, 2026-12-24.
- N5 A result that needs web mode to be served through a reverse proxy, such as access without authentication. A way
  past I32 with no proxy and an empty `gg.web.allowed-hosts` stays wanted. Reason: a proxy is not part of GG, and
  whoever sets one up is responsible for access to it. Source: owner statement, 2026-12-25.

## Validation
- V1 A finding names the principal (P1 to P4), the exact field or bytes that it controls, the gesture the developer
  performs (open, focus, select a revision, fetch, external diff), and the path through GG's code from entry to
  sink, with file and symbol.
- V2 The defective step is in GG's code (`src/`, `app/`, `Tauri.toml`). When the decisive behaviour is inside jj,
  git, gix, Tauri or the webview, the finding shows which documented contract of that component GG breaks;
  otherwise N1 or N2 applies.
- V3 A finding states whether a plain clone or fetch is enough (P1, P2) or attacker-written `.jj/` or `.git/`
  state is needed (P3), and whether it needs any gesture after the workspace opens. A finding that needs P3 is
  rated below the same result reached by P1 or P2, and is never reported as if a clone were enough.
- V4 A web-mode finding names the remote host and how its request reaches the listener: directly from another
  machine, or by the developer's browser (content type, preflight, rebinding, framing).
- V5 Check with `cargo test` (backend; fixtures from `res/test-repo.zip`, helpers in `src/worker/tests/mod.rs`,
  web handlers in `src/web/tests.rs`) and `npm run test` (frontend). Source: `AGENTS.md`.
- V6 A finding states what the attacker gains outside the hostile repository. A result confined to that
  repository's own commits, refs or working copy is low severity at most (A4).
- V7 A crash finding shows the input and the faulting operation, and says whether memory is corrupted (W7) or the
  process only stops (W8). A hang or exhaustion finding gives the size of input needed, the gesture that triggers
  it, and whether GG recovers after a restart or fails again each time the workspace opens.

## Surfaces
### S1 Launch, command line and configuration
- paths: `src/main.rs`, `src/config/**`, `src/state.rs`
- reached by: P5; P3 through the working directory and the `.jj` ancestor search
- input: arguments, environment (`OWD`, `GG_SPAWNED`, `GG_ASKPASS_SOCKET`), working directory, jj config layers,
  GG's state files (recent workspaces, presets)
- invariants:
  - I1 Repo-level config enters only through jj's `ConfigEnv::reload_repo_config`; GG reads no config file from
    inside the workspace. Enforced: `src/config/mod.rs` `read_config`.
  - I2 Only non-native `gg.*` keys of layers that jj loaded become jj overrides; keys of the bundled `gg.toml`,
    `EXTRA_NATIVE_KEYS` and `presets.*` never do. Enforced: `src/config/mod.rs` `extract_overrides`, `is_native_key`.
  - I3 State is written only into GG's state directory, through a temporary file, with repo presets keyed by the
    canonical repo path; an unreadable presets file is not overwritten. Enforced: `src/state.rs` `save_json`,
    `write_preset`, `repo_key`.
- sinks: re-execution of the current binary with forwarded arguments (`spawn_app`), config values that later
  select external tools (S3), state file writes

### S2 Workspace loading, snapshot and session
- paths: `src/worker/mod.rs`, `src/worker/session.rs`, `src/worker/gui_util.rs`
- reached by: P1 (fetched objects, tracked files); P3 (also the on-disk state); P4 through S6; P5 (gestures)
- input: fetched objects and working-copy files; `.jj/` and `.git/` state, workspace-store paths and `.git/config`
  (P3 only); revset strings (config, presets, typed); clone URL and destination
- invariants:
  - I4 Every repository path sent to the frontend passes jj's checked `RepoPath::to_fs_path`; an invalid component
    fails the query. Enforced: `src/worker/gui_util.rs` `WorkspaceSession::format_path`.
  - I5 Immutability is evaluated against the repository's immutable set, and the working-copy commit is checked
    again when a transaction finishes, unless the gesture is an explicit edit. Enforced: `src/worker/gui_util.rs`
    `check_immutable`, `finish_transaction_locked`.
  - I6 Clone needs an absent or empty destination; init refuses a directory that has `.jj`. Enforced:
    `src/worker/mod.rs` `clone_repository`, `init_repository`.
  - I7 A Git worktree is unlinked only when its path opens as a working directory of this repository's Git
    backend. Enforced: `src/worker/gui_util.rs` `unlink_git_worktree`.
  - I8 A workspace path from the store is canonicalized before a window or session opens it. Enforced:
    `src/worker/gui_util.rs` `absolute_workspace_path`, `reachable_workspace_path`.
- sinks: directory creation and `.jj/.gitignore` write, read of the `core.excludesFile` path (`base_ignores`), git
  subprocesses, opening a workspace at a stored path, revset evaluation, snapshot of the working copy on focus

### S3 Queries and mutations
- paths: `src/worker/queries.rs`, `src/worker/mutations/**`, `src/messages/**`
- reached by: P1, P3 (the objects operated on); P4 through S6; P5
- input: requests from the frontend (revision and commit ids, `TreePath.repo_path`, hunks, ref and remote names,
  descriptions, `MutationOptions`) and the repository objects that they resolve to
- invariants:
  - I9 A mutation that rewrites a commit the developer selected (abandon, describe, move, insert, adopt, checkout,
    move or copy of changes and hunks, external resolve) checks immutability right after it resolves that commit
    and refuses with `PreconditionError`. Enforced: `ws.check_immutable` and `resolve_change_set` calls in
    `src/worker/mutations/revision.rs`, `change.rs`, `mod.rs`; rule in `AGENTS.md`.
  - I10 A file with a NUL in its first 8000 bytes is shown as `(binary)`; a symlink is shown as its target text and
    a submodule as a placeholder, and neither is followed. Enforced: `src/worker/queries.rs` `get_value_contents`.
  - I11 The external diff and merge programs come from jj config (`ui.diff-formatter`, `merge-tools.*`), never from
    the request or from repository content, and the diff tool runs in a new temporary directory with paths
    relative to it. Enforced: `src/worker/mutations/mod.rs` `ExternalDiff::execute`, `ExternalResolve::execute`.
  - I12 Diff lines reach the frontend as lossily decoded UTF-8 strings in typed messages. Enforced:
    `src/worker/queries.rs` `get_unified_hunks`.
  - I30 A repository path in a mutation request passes the same check as I4 and is not the root, or the mutation
    fails; so it cannot contain `..` or leave the temporary directory of I11. Enforced: `src/messages/mod.rs`
    `TreePath::as_repo_path`, called by every mutation that takes a path.
- sinks: `merge_tools::invoke_external_diff`, `MergeEditor::edit_files`, file writes under the temporary directory,
  commit rewrites, `git push` and `git fetch`

### S4 Git remotes and credential relay
- paths: `src/askpass.rs`, `src/worker/git_util.rs`
- reached by: P2 (prompt and sideband text), P3 (remote names and URLs in `.git/config`), P5 (credentials)
- input: the prompt in the helper's first argument, relayed over a local socket; sideband bytes; `InputResponse` fields
- invariants:
  - I13 The binary acts as the helper only when `GG_ASKPASS_SOCKET` is set, and GG sets it only in the environment
    of a git subprocess. Enforced: `src/askpass.rs` `run_askpass`, `serve_askpass`.
  - I14 The socket name holds a random UUID, the listener lives only while GG contacts one remote, and the socket
    file is removed afterwards. Enforced: `src/askpass.rs` `serve_askpass`, `Drop for AskpassThread`.
  - I15 A credential is released only to the remote whose prompt the developer answered, and only for the same full
    text, all lines included; the dialog shows that text and the remote's name. Any other prompt is refused and
    queued for the dialog, and so is one already answered 10 times during the same contact. Answers are kept only
    for the retries of one mutation. Enforced: `src/askpass.rs` `handle_askpass_request`, `MAX_RELEASES`;
    `src/worker/git_util.rs` `AuthContext::with_callbacks`; `app/ipc.ts` `mutate`.
  - I16 Git and ssh cannot fall back to a terminal prompt (`GIT_TERMINAL_PROMPT=0`, `SSH_ASKPASS_REQUIRE=force`).
    Enforced: `src/askpass.rs` `serve_askpass`.
- sinks: the credential on the helper's standard output, log lines, the prompt and sideband text shown in dialogs

### S5 Native GUI shell
- paths: `src/gui/**`, `src/macos.rs`, `src/windows.rs`, `Tauri.toml`, `build.rs`
- reached by: P1, P3 (strings in titles, menus, events); P5
- input: IPC command arguments from the webview, forwarded launches of a second instance (arguments, working
  directory), macOS open-file URLs, files and links dropped on a window, workspace paths, the recent list
- invariants:
  - I17 A window loads the bundled `index.html`, and refuses to navigate away from the frontend's own origin (the dev
    server's in a dev build), for example to a dropped file or link. Tested on macOS only; WebKitGTK may not report
    a file drop as a navigation. Enforced: `src/gui/mod.rs` `try_create_window`, `app_url`, `is_same_origin`.
  - I18 Windows get only core path, event, window, app, resources, menu and tray permissions; no shell, filesystem
    or HTTP plugin is registered. Enforced: `Tauri.toml` `app.security.capabilities`, `src/gui/mod.rs` `run_gui`.
  - I19 A window label is `repo-` plus a hash of the canonical path, and holds no repository text. Enforced:
    `src/gui/mod.rs` `label_for_path`.
  - I20 A command reaches only the worker session of the window that called it. Enforced: `src/gui/mod.rs`
    `AppState::get_session` with `window.label()`.
  - I21 An OS open event creates a window only for a `file:` URL. Enforced: `src/gui/recent_items.rs` `init`.
  - I31 A page from any other origin cannot call GG's commands, even if a window loads one. Tauri refuses such calls
    from 2.11.1 on, as long as no capability names a remote origin. I17 is still needed: the page would go on
    receiving the window's events, which can hold the workspace path and remote names. Enforced: `Cargo.toml`
    minimum `tauri` version, `Tauri.toml` `app.security.capabilities`.
- sinks: window creation for a path, native title and menu text, Windows jump-list links (path as argument),
  `unsafe` FFI in `src/macos.rs` and `src/windows.rs`, events emitted to the webview

### S6 Web mode HTTP API
- paths: `src/web/**`
- reached by: P4; P5 (own tab); P1, P3 (data served)
- input: requests to `/api/query/*`, `/api/mutate/{command}`, `/api/trigger/*`, `/api/events`, and asset paths; the
  `Host` and `Origin` headers; `gg.web.allowed-hosts` and `gg.web.content-security-policy` (P5)
- invariants:
  - I22 The listener binds `127.0.0.1` only, on a random port unless configured. Enforced: `src/web/mod.rs`
    `run_web`; `src/config/gg.toml` `gg.web.default-port`.
  - I23 API handlers read the body only through axum's `Json` extractor, and a mutation name outside the fixed list
    is rejected. Enforced: `src/web/mod.rs` `handle_mutate`, `execute_mutation`; `src/web/queries.rs`,
    `src/web/triggers.rs` handler signatures.
  - I24 A release build serves assets only from the embedded bundle, by key; the proxy to `localhost:6973` exists
    only without the `custom-protocol` feature. Enforced: `src/web/state.rs` `load_asset`, `load_embedded`.
  - I25 The server stops when no client has sent a heartbeat within `gg.web.client-timeout`. Enforced:
    `src/web/state.rs` `AppState::is_dead`, `last_rites`.
  - I32 Every request, for pages and assets too, needs a `Host` that is `localhost`, an IP address or listed in
    `gg.web.allowed-hosts`, which a DNS rebinding page cannot send; its port is not checked (ssh forwarding). An
    `Origin`, when present, must match `Host` or be listed. A request without one is accepted, which is safe because
    browsers send `Origin` with every cross-site POST, and the GET routes (pages, assets, `/api/events`) change
    nothing and cannot be read cross-site without it. This does not stop another site from linking to `/log` and
    `/revision`. Enforced: `src/web/same_origin.rs` `check_source`, `validate`; layered over all routes in `create_app`.
  - I33 Another site cannot frame the UI: every response has a `Content-Security-Policy`, `frame-ancestors 'none'`
    unless configured. Enforced: `src/web/mod.rs` `create_app`, `set_content_security_policy`.
- sinks: everything in S2 and S3 through `worker_tx` (`query_workspace` opens the path in the body; `git_push`,
  `external_diff`), shutdown triggers, preset writes, the event stream, the recent-workspace list

### S7 Frontend rendering and transport
- paths: `app/**`, `index.html`
- reached by: P1, P2, P3 (strings displayed); P5
- input: JSON messages from the backend: descriptions, authors, emails, ref names, paths, diff lines, errors,
  credential prompts, progress text
- invariants:
  - I26 Repository strings are rendered through Svelte text and attribute bindings; no component uses `{@html}`,
    `innerHTML` or `eval`. Enforced: `app/**/*.svelte` (property of all components).
  - I27 No link, image or other remote resource is built from repository data. Enforced: `app/**/*.svelte`.
  - I28 Requests go to Tauri `invoke` or to same-origin relative `/api/` paths. Enforced: `app/ipc.ts` `call`.
  - I29 Drag-and-drop policy is decided in one place, and the backend checks immutability again (I9). Enforced:
    `app/mutators/BinaryMutator.ts` `canDrag`, `canDrop`.
- sinks: the DOM, element ids built from prompt labels, the input type chosen from the label text
  (`app/shell/InputDialog.svelte` `getType`), mutation calls

## Global invariants
- G1 One worker thread owns all jj state of a window or of the web server; frontends reach it only through
  `SessionEvent` messages. Enforced: `src/worker/session.rs` `SessionEvent`, `Session::handle_events`.
- G2 GG starts no program that repository content names: only its own binary, git as jj config names it, the
  tools of jj config, and the system browser on GG's own loopback URL. Enforced: `src/main.rs` `spawn_app`,
  `src/askpass.rs` `serve_askpass`, `src/worker/mutations/mod.rs` `ExternalDiff`, `src/web/mod.rs` `run_web`.
- G3 Repository data crosses to a frontend only as the serialized message types of `src/messages/`. Enforced:
  `src/messages/mod.rs`, `src/worker/mod.rs` `EventSinkExt::send_typed`.
