# Architecture

[README](../README.md) · [Development guide](development.md) · [Acceptance record](acceptance.md)

Labelize Studio separates input acquisition, job management, rendering, and file output. Printer-language files use Labelize; system raster pages are already laid out and go directly through raster adaptation and file encoding. LPrint is not a dependency.

## Data flow

```mermaid
flowchart TD
  F[Open a file] --> E[Workspace and preview]
  E -->|Export| I[Freeze input and options]
  I -->|Submit once by ID| J[Durable local queue]
  W[Optional Windows queue] --> Z[ZDesigner ZPL over local RAW]
  M[Optional CUPS queue] --> R[PAPPL system raster]
  Z --> J
  R --> J
  J -->|Printer commands| P[Labelize job preparation]
  P -->|Needs approval| H[Held for review]
  H -->|Approved| J
  P -->|Ready| L[Labelize rendering]
  J -->|Design| D[Designer raster or vector scene]
  J -->|Received raster| A[Raster adapter]
  L --> O[Stage PDF or PNG with receipt]
  D --> O
  A --> O
  O --> C[Record commit intent]
  C --> V[Publish and verify]
  V -->|Verified| S[Saved]
  V -->|Uncertain| U[Operator verification]
```

## Component responsibilities

| Component | Responsibility |
| --- | --- |
| `crates/desktop` | GPUI setup, output settings, recent jobs, file editing, visual design, and preview controls. |
| `crates/daemon` | RAW reception, authenticated local IPC, job scheduling, isolated render workers, and the PAPPL process lifecycle. |
| `crates/updater` | Release verification, download, and installer handoff using shared paths, state, and IPC. |
| `crates/core` | Settings, SQLite persistence, input snapshots, typed job boundaries, platform integration, portable design schema, engine client, and output commits. |
| `native/ipp` | PAPPL job/page callbacks, raster validation and normalization, copy expansion, and reporting completion after files are saved. |
| `crates/engine` | Independently packaged Labelize parser, renderer, barcode encoders, template filling and native template export. Its [manifest](../crates/engine/Cargo.toml) pins the bundled Labelize version. |
| `platform` | System queue and login-service integration, icons, and installer definitions. |
| [`scripts/build`](../scripts/build) | Native dependencies, Linux build image, and icon generation. |
| [`scripts/package`](../scripts/package) | Installers, version metadata, and license collection. |
| [`scripts/test`](../scripts/test) | Background smoke tests, system printing checks, and migration tests. |

Core's default `render` feature provides the portable schema, isolated engine client and output encoding. It has no Labelize dependency. The desktop and daemon share those host APIs; only `crates/engine` links the native Labelize implementation. Pure design models, validation and editing helpers have one source compiled on both sides of the JSON boundary. Rust parser ASTs and database handles never cross that boundary.

The engine protocol provides detection, page rendering, vector PDF, parameter previews, static ZPL and printer-template export. It operates on input snapshots and temporary output files. The host validates output manifests and retains the existing atomic directory/receipt commit. System raster pages continue through the host's raster adapter and output encoder.

Engine identity includes the Labelize version, adapter revision, platform, protocol, capabilities and supported design versions. Per-user selection is shared by desktop, daemon and CLI through cross-process render leases. A writer gate prevents starvation during activation; accepting/spooling jobs remains separate. See [independent engine updates](updates.md#independent-labelize-engines).

## Input boundaries and copies

### Windows RAW

The official ZDesigner driver produces ZPL and sends it through the system queue's local TCP port. The daemon commits a complete job only after a normal connection EOF. Network packets, newlines, and individual `^XZ` commands do not define job boundaries.

Timeouts, connection resets, empty connections, and oversized input fail the job. Received input is retained for diagnosis; incomplete jobs are not rendered.

### macOS and Linux IPP

The system queue sends PWG or Apple Raster to PAPPL, which handles IPP lifecycle and raster-protocol decoding. The C adapter validates page dimensions, row counts, and formats, then normalizes 1/8-bit K/W/SW and 8-bit-per-channel sRGB into grayscale PGM. It preserves pixel dimensions, physical size, orientation, and page order without further layout, scaling, or rotation.

The bundled PAPPL patch preserves client raster headers and accepts sRGB input that CUPS can produce for a monochrome queue.

If `job-pages-per-set` indicates that the client already expanded copies, the adapter validates the complete page count and keeps that order. Otherwise it expands IPP `copies` once, supporting collated and uncollated output. Labelize handles ZPL `^PQ` expansion. The output module has no copy-count parameter.

### Direct documents

The desktop freezes the input, settings and engine under a UUID before sending `SubmitDocumentV2`. After any lost response it checks that UUID. A matching fingerprint returns the existing task. The original `SubmitDocument` remains available for command-line callers. The daemon durably stores the entire input before acknowledging it.

For parameter previews, the isolated renderer exports the current design snapshot or reads the original template bytes. The Labelize SDK returns the field list and per-object validation problems. A valid record produces a native job in the private preview directory. The preview and subsequent PNG/PDF export use that job. Each tab keeps its preview record separate from the design and recovery snapshot.


The legacy `Zpl` input representation remains supported for RAW and previously stored jobs. Other printer-language copy semantics follow the selected Labelize engine; the integration does not add its own expansion for those languages.

## Persistence and recovery

```mermaid
stateDiagram-v2
  Receiving --> Queued: Complete input persisted
  Receiving --> Failed: Interrupted or invalid reception
  Queued --> Processing: Claim an attempt
  Processing --> Held: Warning or missing dependency
  Processing --> Committing: Validated receipt and intent
  Committing --> Saved: Verify published files
  Committing --> Held: Uncertain delivery
  Held --> Saved: Operator verifies delivery
  Held --> Queued: Approve, restore or reissue
  Held --> Cancelled: Cancel an unpublished job
  Processing --> Failed: Definite pre-commit failure
  Processing --> Queued: Safe recovery
  Failed --> Queued: Explicit retry of complete input
```

With the optional `device_feedback_v1` capability, the host requests
`device_feedback: 1` on the protocol envelope. The capability response adds
per-symbol margin policies. Design coverage adds a physical inspection to
each symbol. Diagnostic identifiers and numbers survive locale changes.
The engine supplies optional `device_issues` alongside an error. A successful
response cannot contain failures. The adapter adds source locations while
the desktop translates facts. Omitting the request preserves the original
reply shape. Inspection data is part of the frozen design report.

A `JobRecord` and settings snapshot are created when a RAW connection opens or an IPP raster job begins. IPP first calls `begin-raster` to obtain a UUID, then submits a manifest with that UUID. Settings changed during a long reception do not affect the job already being received.

SQLite uses WAL mode and FULL synchronization. Input is written to private application storage and synced before the job is queued. The database records state, source, settings, page count, output files, errors, and retry attempts. Receiving all bytes is distinct from saving the output.

A child process with a 300-second deadline renders one attempt under an exclusive job lock. It writes a hidden directory on the output volume, checks the files and records the receipt both there and in the private spool. The receipt includes the attempt UUID, input and settings digests, engine identity, ordered file sizes and SHA-256 digests. The scheduler rechecks ownership and persists the intent in SQLite before an exclusive same-volume rename. It verifies the published directory before recording success. The output remains private to this attempt until the rename.

Startup, timeout and unexpected worker termination use the same evidence. Interrupted reception fails. The scheduler waits for a live job lock. A complete, unchanged pre-commit snapshot can resume once automatically. Another interruption pauses it. A matching published receipt only needs accounting. A missing directory after intent, damaged receipt or changed output requires verification. A saved job stays saved even if the files move. Studio cannot prove that another system consumed the output only once.

For designs, the host counts visible barcodes in the frozen source.
The engine captures the modules before drawing and checks the completed
output through Labelize. Protocol 1 negotiates `design_output_v1`,
`bound_output_v1` and `template_export_v1` separately. Report version 5
includes a result for every expected object. The independent inventory,
native field locations and barcode evidence must agree. A raw stream has
only native coverage. IPP raster pages have no source-level barcode check.

Job version 7 binds the evidence to one delivery generation. A bound
design keeps a private version 2 map with a digest of the packed masks
(up to 16 MiB per job). The version 3 fixed proof is for inspection only.
The database upgrades to schema 6 with an exclusive owner and a verified
backup. Existing delivery receipts retain their original versions.
If evidence is missing, restore the matching input and engine or reopen
the original design. Downgrading to plain printer bytes is never a retry.

For new printer-language jobs the host requires `job_diagnostics_v4`
before creating destination files. The adapter calls the Labelize quality
API once per operation and supplies layout, integrity and composition facts
through `render_job_v4` on protocol 1. An older host that cannot describe a
new risk receives an error before the adapter creates an output file.
Studio validates counts, page and copy order, required details, input
ranges and report identity. A damaged barcode and a missing barcode require
separate decisions. A batch with both requires explicit acceptance of both
risks. Each report is stored separately
in `job_reports` alongside a compact reference on the job. SQLite commits
the reference, details and notice together. The host checks the current
revision and report ID before accepting a decision and verifies the binding
again before committing the delivery. Legacy records keep their original
receipt identity and engine.

A warning binds one decision to a task, input digest, settings, clock, engine, policy, affected pages, diagnostic codes and substitute geometry. Display translations do not enter this comparison. An unapproved warning releases the worker slot. A manual retry clears previous approval. Operator decisions preserve the previous attempt and intent. An explicit reissue creates a separate destination. The UI groups recovery notices and acknowledges only the events it displayed.

PAPPL's end-job callback waits for actual output success. It returns success only after the output files are committed; failures report an aborted IPP job. When PAPPL exits unexpectedly, the daemon marks all incomplete IPP receptions as failed and sends a recovery notice before starting a replacement. A live RAW transfer can continue through an interrupted system call without extending its idle deadline. A parent-process check terminates the adapter when its daemon exits.

If staging fails before an error manifest can be written, the adapter also reports the failure over IPC. A completely full database disk can prevent even the failure state from being recorded; logs are retained, and restart recovery applies after space is freed.

## Internal types

| Type | Boundary |
| --- | --- |
| `PrintJobInput::Zpl` | Private ZPL input file; resolution and fallback dimensions come from the job's settings snapshot. |
| `PrintJobInput::LabelFile` | File language or design-template type, private input snapshot, and independent job settings. |
| `PrintJobInput::RasterPages` | Final page order, with per-page file, physical size, and resolution. |
| `RenderedPage` | Grayscale pixels, pixel dimensions, physical dimensions, and X/Y resolution. |
| `JobRecord` | UUID, settings snapshot, input, state, output locations, and diagnostics. |
| `OutputReceipt` | Committed files and page count used to recover completion. |

Only the standalone engine links Labelize. Its optional protocol-1 job operation uses Labelize’s shared Rust preparation API for all five languages. Each axis records a declaration, inherited value, fallback or fixed size. Geometry, page order, copy expansion and printer-specific completeness checks stay in Labelize. New EPL files follow the job, and existing drafts retain compatibility. Older engines can handle legacy documents. An explicit paper policy requires the new capabilities.

## Desktop previews and designs

The host validates versioned reports from the isolated engine. Preview, raster export and vector PDF use the same job preparation. The renderer never sees the final destination during preview. Legacy protocol operations remain for design and template work and for old hosts. Already-expanded system raster pages bypass printer-language parsing.

`preview_images` keeps decoded images in a shared 64 MiB CPU LRU cache, keyed by the render's unique temporary directory and page number. Switching back to a cached page displays it synchronously, without reading PNGs or starting a renderer. New revisions and closed documents remove their old entries. Cache misses retain the last successful image and its dimensions until a replacement is ready; the updating indicator overlays the canvas without changing its size. Inactive and closed tabs still evict GPU textures at the next frame boundary, rebuilding that frame to avoid presenting a scene with freed textures. Ancestor notifications are consolidated into the required root invalidation. Temporary preview directories are owned by the desktop and cleaned up when their handles are dropped.

`desktop::workbench` owns independent `Studio` document entities. Editors, selected objects, undo history, revisions, page selection, and export options belong to a document, while queue setup and defaults remain application-level settings. File loading, saving, preview rendering, and job submission have separate states.

Text/property changes debounce for 500 ms. `preview_queue` runs at most one child, kills and reaps cancelled renderers, and prioritizes the active document. Request IDs are separate from content revisions, so a cancelled callback cannot invalidate a new preview at the same revision. Rendering and callbacks never reset input focus. Exports use a fresh payload/settings snapshot and return to editing after `SubmitDocumentV2` durably accepts the job. Completion polling is independent of preview caches.

`session` stores a versioned workspace manifest and immutable, SHA-256-addressed draft/source blobs under the user's private `workspace-v2` directory. The original `workspace` remains readable until the first complete v2 snapshot. Raw input fields are captured without requiring successful rendering or validation. After one second of inactivity, drafts are written before the manifest is atomically replaced. The previous complete generation remains available for recovery; unreferenced blobs are then collected. Monotonic save sequences and a mutex serialize autosaves with the close-time flush. Corrupt manifests fall back to the previous generation, and a damaged draft does not discard other valid tabs. Recovery warnings require acknowledgement and archive the original workspace before replacement. Disk write failures keep the window open with a retry action.

Source files are separate from local drafts. Save checks the digest of the last loaded/saved source before replacement, prompts on external modification or removal, and clears the unsaved indicator only if the saved revision is still current. Save cancellation retains the tab. UI settings (`desktop.json`) stay compatible with existing language-only preferences.

Designs store up to 100 objects with geometry in millimetres, text and barcode content, optional images and fonts, and per-object style. Static saves use version 2 and retain version 1 rendering defaults. Version 3 adds an explicit per-object `variable` flag, document-wide `samples`, and an optional `printer_font` device path. Version 4 adds a per-language device font and encoding in `printer_profiles`. Version 5 records a positive `epl_gap_dots` on the EPL profile. Drafts remember the selected export language per tab and default to ZPL when reading an older session. The renderer resolves shared samples for ordinary output. Template export uses the same optical layout to choose fixed module sizes and writes native fields plus static graphics in an isolated renderer process. Images and local proofing fonts are embedded as base64. Undo history includes binding edits and shared samples. The draft reader accepts snapshots from before the printer font and label gap fields were added.

The engine adapter maps Studio objects to `labelize::native`. Labelize resolves module widths, printer anchors, guard bars, resident fonts, device charsets, binary backgrounds and variable-field offsets. Template export and binding use the same field encoder. Studio chooses visible layers, alignment, fixed artwork, variable expressions, printer profiles and sample values.

`design::symbols` adapts ten existing Labelize barcode encoders to integer-dot modules and bounded quiet zones. `design::render` lays out text and images, draws shapes, rotates each object, and composites visible objects in layer order onto one bounded grayscale canvas. Transparent layers add ink; white and black backgrounds replace the exact object rectangle. The default raster path retains the existing monochrome graphic/IR representation; antialiased raster output retains grayscale before bit packing. No printer-language round trip or vendored parser changes are involved.

`design::scene` shares text wrapping, alignment and barcode module layout with the raster backend. Its text, shape and module paths feed both tiny-skia PNG rendering and krilla PDF encoding. PDF embeds font subsets and Unicode mappings; imported images remain bitmap objects. Per-object transforms, clipping and background operations retain layer order and quarter-turn rotations. Printer-language vector scenes come from Labelize's existing optional `vector` feature.

`Settings` adds backward-compatible defaults for `render_mode` (raster), `antialias` (false), and `png_scale` (1). These fields travel in immutable job snapshots and per-tab drafts. Raster mode ignores pixel scale; vector PNG permits 1–4× rendering, updating resolution metadata without changing physical dimensions. PDF never applies PNG scale. The scaled canvas is checked against the existing pixel limits before allocation. Render-setting edits increment the document revision and cancel obsolete previews without setting the source-file dirty flag. IPP raster pages bypass these controls and retain their received samples and resolution.

Missing font glyphs, overflowing text, invalid geometry or barcode data, and symbols that cannot fit are rejected. Preview and export apply the same rules; hidden objects are omitted from both. Locking is an editor constraint and does not suppress output. Rotation is clockwise in quarter turns; stored width/height are unrotated, while placement and label alignment use the rotated bounds. See [Designer](designer.md) for properties and input constraints. Importing printer-language source does not reconstruct visual objects.

## Local communication and lifecycle

Application storage and Unix IPC parent directories use mode `0700`; socket and token files use `0600`. Windows named pipes have an explicit DACL for the current user's SID. IPC requests also carry a token from private storage.

RAW and IPP listen only on IPv4 loopback. RAW itself has no user authentication, which is a limitation of the current local, single-user scope. Network sharing is not supported.

Queue setup first attempts the user's existing permissions, then requests macOS authorization or Linux PolicyKit elevation if needed. Windows queue scripts elevate when required. Routine processing is not elevated. Setup refuses to replace an unrelated printer or port with the same name.

A fresh workspace needs no daemon or print ports. A local submission starts the existing background executable with `run`. A startup lock spans admission and the last idle check. A separate data-directory lock permits one scheduler. Pending approvals and uncertain deliveries do not keep the process alive. A verified printer profile keeps only its system input active. The explicit `serve` command supports local RAW and IPP diagnostics.

Login startup uses a Windows scheduled task, macOS LaunchAgent or Linux user service. Queue setup verifies the profile and endpoint before changing a previous registration. A busy port on startup leaves the registered endpoint unchanged. The runner retries that port while the printer is enabled. A persistent conflict requires repair. Removing the queue stops reception and retains local history and files.

## Resource limits and retention

| Resource | Limit |
| --- | --- |
| Job input | 64 MiB; raster input is counted after normalization and copy expansion. |
| Pages per job | 1,000 |
| Page canvas | 16 Mi pixels, at most 32,000 dots on either axis. |
| Worker time | 300 seconds |
| Preview cache | 128 Mi pixels across all pages. |
| Design objects | 100 per template. |
| Embedded assets | 8 MiB per image and 32 MiB per font; the complete document also obeys the input limit. |
| Concurrent reception | 4 RAW connections and 16 IPC handlers. |
| Output workers | One at a time. |

Dimensions and resolutions must be finite and valid. Jobs must be self-contained; fonts, graphics, and stored formats are not cached across tasks. Inputs, diagnostics, and completed history are retained locally, and user output is not automatically deleted. Disk quotas and history cleanup are future work; monitor data-directory usage during trials.

## References

- [PAPPL raster printing callbacks](https://www.msweet.org/pappl/pappl.html#the-raster-printing-callbacks)
- [PAPPL 1.4.12 source](https://github.com/michaelrsweet/pappl/releases/tag/v1.4.12)
- [Zebra ZPL Programming Guide](https://www.zebra.com/content/dam/support-dam/en/documentation/unrestricted/guide/software/zpl-zbi2-pg-en.pdf)
- [OpenSSL source releases](https://www.openssl-library.org/source/)

## Application updates

The independent `crates/updater` library and helper handle stable-release discovery, installer verification and platform handoff. Desktop checks/downloads run independently from print-status polling and label previews. The helper has no GPUI dependency and executes from private storage outside the installation directory.

An authenticated, expiring admission lease coordinates `PrepareUpdate`, `CancelUpdate` and `CommitUpdate` with RAW sockets, IPP task creation, local submissions and retries. A durable pending record blocks supervisor restarts while installation is incomplete. Reopening verifies component versions and the system package receipt before resuming printing and workspace recovery. See [Software updates](updates.md) for the platform routes, failure behavior and release-asset contract.
