# Software updates

[README](../README.md) · [Architecture](architecture.md) · [Development](development.md)

## Upgrading to Studio v0.7.0

The full installer includes Labelize 1.16.8. Installing an engine alone does
not upgrade Studio's workspace or job history. Before using the installer,
finish active exports and allow room for a full database backup. See the
[upgrade guide](migration.md#upgrading-a-studio-workspace-and-print-history)
for the backup location and recovery steps. Older Studio versions cannot open
the upgraded database.

## Independent Labelize engines

Starting with Studio v0.6.1, Settings → Software update contains separate application and **Labelize engine** sections. Engine checks use the automatic-check preference and their own 24-hour timestamp. Manual checks bypass the interval. Checking and downloading run in background workers. Labels and template values stay local.

**Update engine** downloads a compatible stable package from `GOODBOY008/labelize-studio`, verifies the GitHub asset digest and `SHA256SUMS`, safely extracts it into the private per-user `engines/` directory, verifies its binary and protocol metadata, and performs a bounded sample render. A package is staged before it is selected. Failed or cancelled downloads retain the current engine.

The running daemon coordinates activation. An idle desktop can instead hold the same data-directory lock and activate the engine locally. A cross-process gate pauses new rendering while existing usage leases finish; RAW/IPP/local admission continues and print jobs remain durable. The active package pointer changes atomically. Open documents invalidate their preview and image caches, including late callbacks. Exports submitted from Studio retain the exact engine identity, so an accepted export can finish using the engine that produced its preview. Retrying a failed job selects the current engine.

The previous package and the engine included in the installer remain available. **Restore previous engine** and **Restore bundled engine** use the same safe switch. A missing, damaged or incompatible selected engine falls back to the previous working engine, then the bundled engine; the update page shows the recovery detail. A damaged selection record is retained for diagnosis when restoring the bundled engine. Full application installation and engine activation share the installation lock.

The daemon CLI exposes `engine`, `engine --activate PACKAGE_ID`, `engine --rollback`, and `engine --bundled`; use the usual `--data-dir` to target an isolated instance. Engine information is also included in status snapshots and rendered job records.

### Optional job protocol

Protocol 1 keeps the original operations for compatible documents. An engine
offering both `job_media_v1` and `job_diagnostics_v1` also accepts
`render_job_v1`. It can inspect a printer job, prepare a preview, render PNG
pages or encode vector PDF into a private directory. The reply echoes the
paper policy, reference clock, output type and document kind. The host checks
the engine identity, page and copy order, dimensions and artifact paths
before consuming the result.

The additional `job_diagnostics_v2` capability enables `render_job_v2`.
It keeps protocol 1 and the v1 schemas intact. The request carries one
`settings.job_policy` with a frozen UTC clock. Inspection returns a report.
A clean render returns a report and files. A render with warnings returns
only the report until the caller supplies the matching `expected_report_id`.
A changed report withholds output again, even if its warnings disappeared.
Preview uses its own private directory and cannot authorize delivery.

The report binds the input digest, engine, output format, paper settings,
source and output sizes, page and copy order, and diagnostic evidence.
Changing display language or reordering findings cannot invalidate it.
The host separately checks the job, destination and user decision.
It rejects unknown diagnostics, inconsistent totals, unexpected files and
responses over 4 MiB. The activation probe tests a real missing barcode
and verifies that the engine withholds artifacts until the report matches.

The optional `job_declared_copies_v1` capability requires v3 diagnostics.
Activation verifies that a two-set, two-copy EPL job produces four ordered
pages. With `declared_copies` off, the key is omitted from the job policy
and prior approvals keep the same input. A host cannot silently fall back
to a single-copy engine for a job that requests expansion. Update the
engine and retry a paused job with a compatible version.

With `job_diagnostics_v3`, the host calls `render_job_v3`. The version 3
report adds input completeness, printable format and copy ranges, page
correspondence, and PDF417 capacity omissions. Its ID covers these facts.
Inspection, preview and delivery use the same strict preparation and frozen
clock. The activation check exercises two copies of a missing symbol as
well as the previous off-sheet and EPL probes.

Template binding has a separate protocol 1 capability, `bind_template_v3`.
Only engines that advertise it receive that operation. An earlier v3
engine can preview a supported template through the original preview
operation. Studio checks the filled bytes with the newest supported diagnostics.
The earlier preview may reject capacity loss before a review is possible.
A failed binding operation never falls back to a different renderer.

An engine advertising `bind_template_v4` can also check a bound job with
`render_bound_job_v4`. The binding returns a private field map. The checked
report includes its digest and the actual positions on each page. This
information is part of the report ID, so a raw printer file cannot reuse a
template confirmation even when the filled bytes match. Earlier operations
retain their original response shapes.

Studio stores the map alongside the queued input and checks it again before
resuming, retrying or delivering the job. If the map disappears, changes or
requires an unavailable engine, that job pauses. Other jobs can continue.
Reopening a standalone template requires no additional files.

Three independent protocol 1 operations protect new design exports.
`design_output_v1` checks the original visible objects, including bitmap
ZPL export. `bound_output_v1` associates fixed images and native fields with
the order being rendered. Both use version 5 reports. `template_export_v1`
checks a standalone template's fixed layer and available samples. A template
review applies to one file save. The actual order needs its own check.
The publisher requires all three capabilities before distributing this
adapter. A reopened printer file can describe only its native commands.

With `job_diagnostics_v4`, the host calls `render_job_v4` and validates a
version 4 report. Its `quality` section describes changes to printed barcode
dots, quiet zones, captions and approximated printer commands. The report
ID includes the complete evidence. The host binds each decision to a job
and delivery generation, including the template, values, destination and
engine. Activation must withhold a real barcode conflict before accepting
a matching report. A failed v4 check cannot fall back to an older operation.

When an engine advertises `device_capabilities_v1`, Studio asks for the
printer's limits at the selected language, dot density and page height.
It caches a bounded number of responses for that engine identity and
selection generation. Activation and rollback invalidate the cached hints.
An older engine can still open a design without these hints. The document
keeps saved values even when the current printer cannot use them. A temporary
failure triggers up to three retries in the same tab. The retry control is
available if those attempts fail. A changed selection discards late answers.

The `job_reasons_v1` extension selects `render_explained_job_v4` for new
host requests. Media explanations carry a reason code and parameters.
The language of the interface and fallback message can change without
changing approval. Earlier operations continue to use their existing wire
format. Studio uses a generic media warning for an older engine.

New update offers must support v4 diagnostics, template origins, printer
constraints, media reasons and their prerequisite operations. A previously installed engine can still be selected for
rollback. If it lacks v4, the host can show supported previews. It pauses
new printer-language exports, including documents with legacy paper settings.
After restoring a compatible engine, explicitly retry with that engine to
inspect the original input again. A rollback that lacks a needed design
operation allows compatible editing and preview. Restore a capable engine
before exporting from the original design. Raster IPP pages contain no
source objects to inspect.

An earlier Studio application continues using the operations it knows.
When an operation cannot express a new risk, the engine refuses output and
the operator can correct the source or upgrade Studio. An engine update
alone cannot add the new confirmation UI.

### Engine publishing

Before a scheduled or manually requested build can be published, the
Linux candidate must activate in the shipped 0.6.1 daemon and a pinned
version 3 host. Each must withhold the damaged legacy CPCL job, save the
next compatible job in both PNG and PDF, and switch back to its previous
engine. A failed pairing leaves the test packages available for inspection
without recommending them to existing installations.

The [engine workflow](../.github/workflows/engine.yml) checks upstream stable Labelize releases every six hours, waits for the crates.io version, and resolves one shared lockfile before building the exact pinned dependency from one workflow commit. Manual dispatch accepts a stable version and positive adapter revision. The Windows x64, macOS ARM64/x64 and Debian 12 amd64 jobs must pass the engine regression and protocol tests before publication.

The bundled engine and release discovery share the minimum revision in
[adapter-revisions.json](../crates/engine/adapter-revisions.json). For Labelize
1.15.0 the job protocol starts at revision 2. Revision 1 is reserved for
scheduled builds using the earlier adapter. Labelize 1.16.0 starts at
revision 3 with v2 diagnostics. Labelize 1.16.6 revision 1 shipped with
the previous adapter. Revision 2 identifies the field mapping adapter.
Revision 3 adds device queries and structured media reasons. Older packages
remain available for rollback. Other SDK versions start at
revision 1 unless listed. An explicit rebuild can use a higher revision.

Packages use `engine-p1-vX.Y.Z-rN` tags and contain the executable, `engine.json`, the build lockfile and dependency notices. Per-target manifests and `SHA256SUMS` accompany the archives. Every engine release is explicitly non-latest, keeping `/releases/latest` on the Studio installer channel. Studio's application updater ignores engine tags; engine discovery requires protocol 1, the running architecture, existing design versions and all required operations. An incompatible upstream change blocks engine publication until the adapter is fixed; it does not force an application release.

New Studio interface features and breaking host protocol changes still require an application update.

## Full application installers

The first updater-enabled version is **Labelize Studio v0.4.0**. To upgrade from v0.3.0 or earlier, install the current version through an installer or Homebrew. Follow [Migration](migration.md) to stop the old background service before installation and reopen Studio afterward.

## User flow

Settings → Software update shows the application version, last check time, release notes, download progress, and recovery actions. Startup checks are asynchronous, stable-only, and limited to one attempt per 24 hours. The setting defaults to enabled. Manual checks bypass that interval. Errors, rate limits, and offline operation do not block the workspace or daemon polling. No labels, settings, or job contents are uploaded to GitHub.

Downloads and installation require separate user actions. Downloads use the fixed `GOODBOY008/labelize-studio` repository over HTTPS and select a strictly newer semantic version. The updater rejects drafts, prereleases, missing/duplicate assets, invalid asset URLs, missing SHA256 digests, oversized metadata, truncated downloads, and hash mismatches. It verifies the checksum manifest's own GitHub digest, then requires the installer's GitHub digest and manifest entry to agree. These are integrity checks, not code signing; current installers remain unsigned.

Partial files use random names under the user's private `updates/` directory. A per-user download lock prevents simultaneous writers. Cancellation removes the partial file; startup removes orphaned UUID `.part` files only when no download owns the lock. Previously verified installers are hashed again before reuse and again by the installation helper.

## Platform routes

| Source | Handoff |
| --- | --- |
| Windows x64 | Launch the verified NSIS EXE after the desktop, previews, daemon and adapter have stopped. Preserve the current installation directory. Reopen after closing the installer. |
| macOS PKG | Query hardware support, choosing ARM64 on Apple Silicon even under Rosetta. Open a new system Installer instance and wait for it to close. |
| macOS Homebrew | Read installed cask inventory via `brew info --json=v2 --installed`, with automatic Homebrew updates disabled during discovery. Copy the specific tap's upgrade command, then quit before the user executes it. Never run Homebrew automatically. |
| Debian / Ubuntu | Open the verified DEB with the registered desktop handler. If no handler exists, show the containing directory and copy a shell-quoted `sudo apt install` command. |

Failed Homebrew detection asks the user to choose the installation source. The persisted choice is retained across language changes. A system installer opening successfully does not mean an update has completed. In particular, Linux desktop file handlers can return before their package transaction finishes.

## Admission and process boundaries

`crates/updater` contains discovery, verification, platform integration and the headless `labelize-printer-updater` helper. The desktop controller has its own worker threads and cancellation state; it does not occupy the print-status worker. Preferences are backward compatible with the original language-only `desktop.json`.

When no service is running, the helper holds the installation and data-directory locks, verifies there is no active work and records the handoff without starting the printer. A pending installation blocks new admissions and changes in both modes.

Authenticated IPC adds `prepare_update`, `cancel_update`, and `commit_update`, keyed by a request UUID. Preparation locks all admission paths and checks both persisted active jobs and RAW sockets reserved before database insertion. A pending TCP backlog connection is spooled and makes preparation fail as busy. Successful preparation closes the RAW listener and rejects new IPP/local/retry requests. Existing tasks are never killed for an update. Preparation expires after 120 seconds if not committed; cancellation resumes reception on the same port.

The desktop first flushes drafts and handles unsaved settings, then pauses and reaps previews. It copies the helper into a private handoff directory outside the installation tree. The helper acquires an update lock, prepares the daemon and persists `update-pending.json`. Only after readiness does the desktop flush the latest session again and authorize exit. Without that authorization, on timeout, or if preparation fails, the helper cancels the admission lease and removes its pending marker.

After authorization, the helper waits for the desktop process to exit, commits daemon shutdown and waits for the daemon lock to be released. The daemon reaps IPP before acknowledging shutdown. Login supervisors exit successfully without starting a service while a pending marker exists. A second desktop opened while the helper owns its lock shows a notice from the cached helper and exits instead of holding installed executable files open.

Normal RAW EOF semantics and IPP job completion semantics are unchanged. Printing is unavailable during the installation handoff; an application attempting to print then must retry through its system queue. Files already committed remain saved.

## Completion and recovery

After completing or cancelling the installer, reopen Labelize Studio. A matching target version is verified automatically; cancellation requires the explicit **Installation cancelled; resume current version** action. Verification checks the daemon, updater, Unix IPP component, and system package receipt against the running desktop version. Linux also checks dpkg's POSIX record locks before resuming. A mixed or partially configured installation remains blocked and instructs the user to rerun the full installer.

The handoff record is removed only after verification, then the existing service and workspace recovery paths resume. Settings, queue registration, job history and local drafts are retained. Handoff logs and requests are stored under `updates/<request UUID>/` for diagnosis. A damaged pending record is retained for diagnosis rather than silently bypassed.

## Release contract

From v0.4.0 use the Studio installer names in [Migration](migration.md): Windows x64 EXE, macOS ARM64 and x86_64 PKG, Linux amd64 DEB. Include the updater binary and matching `--version` output from every component. Upload all installers and `SHA256SUMS` before marking a stable release latest. Every asset, including `SHA256SUMS`, must have a GitHub `sha256:` digest. Update the Homebrew tap with the same PKG hashes.

The updater does not require a custom release server, delta packages, GitHub login, a background GUI, or an automatic rollback mechanism. Native installer success/cancellation, system authorization, and actual upgrades need platform acceptance in addition to CI builds and isolated handoff tests.
