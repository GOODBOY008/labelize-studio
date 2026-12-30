# Acceptance record

Updated 2026-12-31. [README](../README.md) · [Development guide](development.md) · [Architecture](architecture.md)

This record separates builds, automated protocol checks, system printing, and native desktop acceptance. Cross-compilation, a configured CI job, or a container test does not establish desktop compatibility on the corresponding target platform. Results below identify the version or development milestone to which they apply.

## Fixed symbols and variable overlays

[Known-symbol fixtures](../scripts/test/known-symbols.py) exercise a 100 × 40 mm
design at 8 dots/mm. The left Code 128 is fixed. A black rectangle sits
beside, below, partly over or completely over it. Each case has an independent
risk expectation. Five printer languages, the DPL ellipse fallback and direct
designs each have four outputs (raster and vector PNG and PDF). A second set
changes a text value without changing the sample used to lay out its template.

Run `python3 scripts/test/known-symbols.py --bin-dir target/release` to
compare six visibility pairs against the saved printer bytes. A fully
obscured symbol and an intentionally hidden one yield identical bitmap
backgrounds. Only native DPL preserves the distinction in the commands.
An unmodified printer file cannot establish the original object's visibility.

For a historical comparison only, append `--reference` with the original
1.16.6 revision 3 binaries. The old host received just the filled commands
for template jobs. Of the 56 covered cases, 48 saved without confirmation and
eight waited. All 56 controls saved. The optional reference run also covers
eight order records and five bitmap ZPL exports.

With the design-aware adapter, run
`python3 scripts/test/check-design-outputs.py --bin-dir target/release`.
The [delivery checks](../scripts/test/check-design-outputs.py) require all
56 risky cases to wait for explicit consent and all 56 controls to save
directly. Four long records and two bitmap ZPL exports need explicit review.
The other seven cases save directly. Each approved job delivers once.
The suite also reopens the five bitmaps without source-level claims and
exercises cancellation and combined missing and damaged barcode consent.

The [record tests](../crates/engine/tests/bound_records.rs) exercise the
same short-to-long transition in all five printer languages, including the
fixed DPL bitmap fallback. The [template checks](../scripts/test/known-symbols.py)
also retry one review ID from concurrent processes and after file removal.
Use the version 5 report to inspect changed dots. A reader that happens to
decode the remaining bars cannot establish that the symbol is intact.

## Template fields and device constraints (development checks, 2026-12-30)

The macOS arm64 candidate used the published Labelize 1.16.6 crate and
adapter revision 3.
These checks used temporary profiles, printer files and synthetic orders.

- The [field tests](../crates/engine/tests/template_origins.rs) cover the
  five languages, three object arrangements and two input sources. Empty
  barcode values produced no printable job in all 30 cases. A second pass
  with the key omitted also produced no job. When the rectangle came first,
  the design kept object 2 for both the barcode and its caption. The same
  ZPL file opened independently reported only fields 1 and 2.
- In 90 paired records, the 180 previews matched the original filled bytes
  and quality evidence. At 8 dots/mm, a barcode reached dot 413 beyond
  the box ending at 320. The adjacent mark overlapped it by 77 dots.
  Removing the mark preserved the same position and allowed direct export.
  The 35 records with intact ink outside the design box needed no additional
  approval. The 35 previously missed collisions all had measured ink damage.
- The [device tests](../crates/engine/tests/device_constraints.rs) compared
  the adapter with the SDK across five languages and both resolutions.
  Repeated queries reused the same data. Engine selection, rollback and a
  missing operation invalidate earlier advice. English and Chinese warnings
  use the same reason codes even when the engine's fallback text changes.
- Both archived sets of shipping templates bound the original job bytes.
  All 80 symbols in 40 rendered labels decoded correctly. The four CPCL
  margin warnings on the second record and the EPL media warnings remained.
  These scans check rendered images. Physical printer tests remain separate.

## Printed barcode quality (development checks, 2026-12-30)

The source build used Labelize 1.16.5 and diagnostic operation 4 under
protocol 1. These checks used temporary profiles and synthetic records.

- On macOS arm64, compared 120 design and saved-template previews with
  CLI-filled bytes across ZPL, EPL, TSPL, CPCL and DPL. In the 60 raster
  and vector PNG/PDF jobs, 20 long records put bars under adjacent artwork.
  All 20 waited without publishing a file. Generic approval failed. Explicit
  approval saved one batch each and a repeated decision failed. The 40
  controls saved directly and decoded correctly. The 20 approved damaged
  outputs still failed to decode. PDF checks used PDFium and Poppler,
  with ZXing and ZBar for the barcode readings.
- On the [original CPCL sample](https://github.com/GOODBOY008/labelize/blob/v1.16.5/testdata/quality/README.md),
  the 303-dot symbol intersected a graphic over 46 dots horizontally.
  The report identified 1,680 changed symbol dots and a separate intrusion
  into the quiet zone. Removing the graphic restored the ABC123 scan.
  [Older host checks](../scripts/engine/compatibility.py) rejected an
  adapter that would have published the damaged sample. With the new
  adapter, both the 0.6.1 daemon and a v3 host refused the unsafe output,
  accepted later jobs and rolled back successfully.
- The [CLI contract](../scripts/test/diagnostics-contract.py) covered input
  drift, restart, cancellation, later work and single-use decisions.
  In the [loopback RAW test](../scripts/test/smoke.py), a job with two
  damaged copies and one missing symbol required both explicit decisions.
  A later clean job saved while the first waited. A separate restart check
  preserved the report and rejected a replay after delivery.
- Migrating a schema 4 profile preserved receipts and the previous
  database snapshot. In a disposable profile, we held a SQLite writer
  lock and stopped the upgrade process after the backup passed a read-only
  integrity check. A retry kept both backups, one saved file and one held
  job. An older application refused to write to schema 5.
  On a dedicated Linux tmpfs, insufficient space blocked a schema 2 backup
  before migration. Freeing space and retrying preserved the original rows.
  Filling a separate 8 MiB output volume caused a real `ENOSPC` failure
  before file publication. The same job ID succeeded after space was freed.
- In an isolated Linux x86-64 container, the
  [X11 desktop checks](../scripts/test/x11-export-smoke.py) exercised
  clean, missing, damaged and mixed-risk output in English and Simplified
  Chinese. At 640 × 480, both languages kept the action buttons visible
  while the details scrolled. Cancelling left no admitted job or file.
  Closing the last window during a 20-page export produced one complete
  PDF in one attempt and stopped the runner. The X11 and nested Wayland
  preview checks retained
  new, recent and legacy EPL sizes and copy settings.

These runs do not establish physical printer behavior or the native
installation and startup coverage listed under [remaining acceptance work](#remaining-acceptance-work).

## Native templates, output integrity and copies (development checks, 2026-12-29)

Built the host and independent engine from source on macOS arm64 against
the [Labelize candidate](https://github.com/GOODBOY008/labelize/pull/250).
All runs used disposable profiles and loopback listeners. No physical
printer or system queue was installed.

- [Template tests](../crates/engine/tests/print_templates.rs) checked 336
  supported object placements and independently decoded 200 filled fields
  across five languages at 8 and 12 dots/mm. The position check allows one
  dot for DPL's metric coordinates. Previous templates retained their fixed
  bytes. A separate 60-case sample compared ink bounds and scans in design
  previews and filled jobs. All matched exactly.
- Six bottom-edge ZPL retail examples retained their full height. Explicit
  EPL gap stock produced 480 × 320 and 720 × 480 for 60 × 40 mm designs
  with 100 × 60 mm fallback paper. Continuous stock kept its warning. A
  one-column PDF417 template rejected the mixed-case record during binding
  and identified its field.
- [Delivery checks](../scripts/test/native-contract.py) exercised middle-page
  and same-page CPCL omissions in raster and vector PNG/PDF. All eight bad
  jobs left the output directory unchanged and all eight corrected jobs
  delivered the expected pages and scans. The real daemon and TCP receiver
  agreed on expanded page counts and pixels for all five languages.
  Rolling back to engine 1.16.3 r1 held the opt-in copy job while the next
  compatible job saved normally.

The [desktop smoke test](../scripts/test/desktop-smoke.py) opened one
384 × 256 page for both a new EPL file and a recent path without a draft,
one 800 × 480 page for its old draft, and four 384 × 256 pages for a
draft that requested `P2,2`. The preview left the printer service idle.

Run `python3 scripts/test/native-contract.py --bin-dir target/debug` after
building the daemon and engine. Pass `--labelize /path/to/labelize --decode`
to compare a matching TCP server and independently open and scan files with
Pillow, pypdfium2 and zxing-cpp. Pass `--previous-engine /path/to/binary`
for the rollback check with an older v3 engine.

## Job integrity v3 (development checks, 2026-12-28)

These checks used disposable profiles on macOS. The baseline combined the
[previous host](https://github.com/GOODBOY008/labelize-studio/pull/24)
and the [1.16.2 r1 engine](https://github.com/GOODBOY008/labelize-studio/releases/tag/engine-p1-v1.16.2-r1).
The candidate used the new host and the 1.16.3 SDK with adapter revision 1.
These results describe the tested builds. Installing an engine alone
cannot add a new confirmation screen to an older Studio application.

| Check | Observed result |
| --- | --- |
| Page order and decoded data | Across 12 ZPL inputs and four outputs per engine, the candidate saved 16 jobs, held 12 for confirmation and rejected 20. The earlier pair saved 16, held 4 and rejected 28. All successful controls had matching dimensions, pixels and PDF417 values. |
| Missing copies | The 273-byte input requested four pages. The failure indicated pages 2 and 3 and bytes 72..140. Both PNG and PDF delivery produced no files. Automatic row and column selection restored four pages. With visible text, one source field affected two copies and required one explicit decision. |
| Framing and evidence | Both paper modes rejected truncated second formats at the expected byte offsets in all five languages. The 65th finding retained its missing barcode evidence. A page requiring 65 mandatory details failed. Retained images, stored formats, copy serialization and replacement images were checked separately. |
| Template compatibility | The new host previewed an EPL template and its design with an earlier v3 adapter that has no binding operation. With a binding-capable engine the host checked the filled bytes before delivery. |
| Only symbol outside the sheet | In all five languages the report kept one output page, recorded one outside barcode and no capacity loss. Ordinary approval failed. Explicit acceptance delivered one 480 × 320 PNG. |
| Confirmation and queue | Ordinary approval, repeated confirmation and stale revisions failed. Following work could finish before the decision. RAW, preview, filled ZPL and preflight used the same loss classification. Changing the record, input page, engine or copy count invalidated the original decision. |
| Updates and recovery | Migrating an actual schema 3 database kept historical reports readable and verified old receipts. A damaged output stayed on hold. A small isolated volume refused migration with insufficient space, retained the original rows and allowed an upgrade after space was freed. A previous writer could not open schema 4. |
| Desktop and listeners | The desktop showed a new or recent EPL file at 384 × 256 and a legacy draft at 800 × 480. Loopback RAW and IPP checks covered reset, truncated raster input, page order, restart and recovery. No system queue, physical printer or login service was installed. |

The [matrix runner](../scripts/test/job-integrity.py) needs Pillow,
pypdfium2 and zxing-cpp. Each directory supplies a daemon and its matching
engine. The previous pair must implement v2 and the current pair must
implement v3. It records only case identities, page hashes and symbol counts.

```sh
python3 scripts/test/job-integrity.py --previous-bin-dir /path/to/previous \
  --bin-dir target/debug --results /tmp/studio-integrity.json
python3 scripts/test/diagnostics-contract.py --bin-dir target/debug
```

## Job diagnostics v2 (development checks, 2026-12-25)

These checks used isolated development builds of Studio with the Labelize
1.16.0 SDK candidate and adapter revision 3. The comparison pair was the
[previous host](https://github.com/GOODBOY008/labelize-studio/commit/cf7921f194d2142e925162e53ba5c3c8e400fdbc)
with Labelize 1.15.0 and adapter revision 2. The engine protocol remains 1.
The installer version is unchanged. Use the [development guide](development.md)
to repeat the [contract tests](../scripts/test/diagnostics-contract.py).

| Input and expected behavior | Local evidence |
| --- | --- |
| D01–D04 · Preserve media history and reject incomplete jobs | EPL `q384`, `Q256,24` at 8 dots/mm produced 384 × 256 pixels and 1,920 black dots. Fixed paper preserved both invalid declarations with byte ranges, and required review. Follow mode rejected the same data. A missing final print and a short counted graphic each failed the entire job. [SDK regressions](https://github.com/GOODBOY008/labelize/pull/197) |
| D05–D10 · Distinguish paper differences from missing ink | Two 480 × 320 PNGs were byte-identical. The intact rectangle saved directly. Adding a fully off-sheet barcode held the job until explicit consent. A partially visible barcode also required review. [The contract test](../scripts/test/diagnostics-contract.py) withheld all 20 artifacts when the second sheet needed review. [SDK tests](https://github.com/GOODBOY008/labelize/pull/198) exercised transforms, uncertain bounds and a missing barcode beyond the detail limit. |
| D11–D13 · Preserve page order, copies and dimensions | On arm64, loopback capture and the Studio engine matched per-page reports and PNG bytes for EPL, ZPL, TSPL, CPCL and DPL. ZPL copies appeared once each. The final Studio EPL export added 203.2 dpi metadata and used different compression. It retained every pixel of the 384 × 256 preview. Two EPL pages at 2× measured 768 × 512 and 1,280 × 512. [PDF tests](../crates/engine/tests/job_v2.rs) found 48 × 32 and 80 × 32 mm for raster and vector output. New and recent-only EPL tabs opened at 384 × 256. Restored legacy tabs kept 800 × 480. Against 1.15.0, 24 native HTTP and 24 local Worker conversions of EPL matched byte for byte across valid, corrected and absent declarations, both rendering modes and all four width/height overrides. |
| J01–J03 · Admit once and let other work proceed | [Submission tests](../crates/core/tests/submissions.rs) exercised request replay and conflicting input. [A held job](../crates/daemon/tests/engine_updates.rs) remained accessible after 105 newer entries and a restart. Its ordinary approval failed, and the explicit approval produced one batch. [X11](../scripts/test/x11-export-smoke.py) closed the last window after admission. The runner saved one 20-page PDF in one attempt and exited. |
| J04–J07 · Recover or ask for verification | [Delivery tests](../crates/core/tests/delivery.rs) covered interrupted staging, intent, publication, accounting, changed input and replaced destinations. A 32-page interruption resumed with the original ID and settings. Intact output was reconciled once. Missing evidence paused the job. [Startup tests](../crates/daemon/tests/on_demand.rs) exercised long Unix endpoints, competing owners and child exits. |
| J06/J08 · Reject stale consent and incompatible writers | All four host/engine pairings preserved the 384 × 256 preview. Only the new pair exposed a v2 report. A new host with the previous engine held a new export. The previous host refused schema 3. After upgrading a held schema 2 job, a generic decision failed. Reinspection kept its ID and required explicit consent for the missing barcode. On an 8 MiB Debian tmpfs, low space prevented the backup. Releasing the reservation allowed the migration. The backup and upgraded rows matched the original. |
| J09/J10 · Keep system printing optional | [Transport tests](../scripts/test/smoke.py) covered fragmented RAW, EOF, reset, timeout, PWG and Apple Raster copies, and aborted delivery. A two-page RAW ZPL job was held for a completely missing symbol. The next job saved first and the original two pages saved together after explicit consent. The [Debian system test](../scripts/test/linux-system-smoke.sh) retained the configured ports through conflicts, refused a foreign queue and rolled back failed login registration. |

### Published engine and installer checks

The [1.16.0 crate](https://crates.io/crates/labelize/1.16.0) matched the
candidate built from the release tag byte for byte. We downloaded the
[four revision 3 engine packages](https://github.com/GOODBOY008/labelize-studio/releases/tag/engine-p1-v1.16.0-r3)
and checked their manifests, binary hashes, source commit and common build
lock. The public updater found, installed and activated the new engine in
an isolated profile. It offered no duplicate update, restored the original
engine and reactivated the new package. The latest application remained
v0.6.1.

The [application builds for PR #20](https://github.com/GOODBOY008/labelize-studio/actions/runs/51768178920)
were tested separately. The installed Debian package passed profile upgrade,
X11 confirmation and cancellation in both languages, nested Wayland preview,
and CUPS printing and removal. The Windows MSVC installer contained four
x64 executables. Its four PowerShell scripts matched the source with Windows
line endings. We did not install it on a Windows machine.

### Platform evidence for diagnostics v2

- **macOS arm64 and translated x86_64** · [Upgrade tests](../scripts/test/profile-upgrade.py) used binaries extracted from the corresponding v0.6.1 packages. The old process retained ownership until stopped. Intact and damaged receipts produced different outcomes. A retry kept the old paper and a new follow job used the declaration. Both architectures ran RAW and PAPPL smoke tests. The desktop checks ran on Apple Silicon.
- **Debian 12 amd64 container** · An installed debug DEB handled CUPS → PDF filter → PAPPL → two 101.6 × 152.4 mm pages. An enabled profile resumed after update and an ordinary profile stayed offline. Queue and package removal passed. A separate 24 MiB tmpfs produced a real out-of-space failure with no final output and a successful same-ID retry. The v0.6.1 upgrade and X11 and nested Wayland preview checks passed.
- **X11 review** · English and Simplified Chinese were inspected at 960 × 690 and 1280 × 900 display sizes with a long invalid declaration. Keyboard scrolling revealed the other page. Escape left no task or final directory. Confirming a fresh review saved exactly two files. A size-only notice saved directly in each language.
- **Windows x64** · The GNU cross-build and NSIS extraction check matched four executables and four PowerShell files byte for byte. [PowerShell tests](../scripts/test/windows-queue.ps1) used in-memory printer commands.

Native Windows installation and ZDesigner printing, physical Intel hardware,
macOS system queue and login changes, a persistent Linux login session,
physical media removal and power loss remain unverified for this milestone.
See [remaining acceptance work](#remaining-acceptance-work).

## Print lifecycle and optional printer (development checks, 2026-12-24)

These checks compare Studio `60e261f` with a development build using the
published [Labelize 1.15.0](https://github.com/GOODBOY008/labelize/releases/tag/v1.15.0)
SDK. The Studio installer version is unchanged.

| Check | Observation |
| --- | --- |
| Network and local media | The published arm64 server captured `q384` and `Q256,24` at 8 dots/mm as 384 × 256 pixels with 1,920 black pixels and byte-identical source. Studio followed the same job and matched both PNG pages after a second `q640`. Poppler reported 48 × 32 and 80 × 32 mm for both raster and vector PDF. The incomplete final page failed. Ordinary `/convert` retained its four size combinations in both rendering modes. |
| Compatibility | All four old and new host/engine combinations retained a 480 × 320 compatible EPL canvas. Sixteen raster/vector comparisons of five printer languages, counted bitmap data and designs kept identical legacy PNG output across removal of the adapter's parser rules. |
| Profile upgrade | [The two-build test](../scripts/test/profile-upgrade.py) used the published v0.6.1 binaries extracted from both macOS packages (arm64 and Intel via Rosetta) and the Debian 12 amd64 package. It verified blocked writes while a v1 owner was live, explicit shutdown, a consistent backup and four unchanged IDs. A matching receipt reconciled once. Truncated output stayed held. A legacy failure retried at 800 × 480, the explicit follow job at 384 × 256. The v1 process refused to reopen the upgraded database. |
| Recovery | Repeated the ten delivery fault tests ten times on macOS arm64. They cover altered inputs and manifests, a simulated volume identity change, a missing folder, a collision, failed database writes and operator decisions. Killing a real renderer resumed all 100 pages under the original ID. A dedicated Debian tmpfs exercised an actual disk-full error and successful same-ID retry. |
| Transport | The macOS and Debian smoke tests exercised normal RAW EOF, reset, timeout and non-retryable partial jobs, PWG and Apple raster copies, and a failed output. Get-Job-Attributes reported completion for successful jobs and abort for the failed delivery. Killing PAPPL with 1,001 newer history entries interrupted the old IPP reception while a concurrent RAW job completed. Occupying and releasing the initial IPP and RAW ports in the installed Debian test restored both original endpoints without a process restart. |
| Desktop | On X11, closing the last window during a 20-page export exited cleanly and left one complete PDF from one attempt. The runner then stopped. A local CLI watcher received the last saved state before exiting. A concurrent engine selection was applied once across idle shutdown. On macOS arm64, X11 and nested Wayland, new and recent-only EPL profiles opened at 384 × 256. Reopening the path of a restored v1 tab kept 800 × 480. English and Chinese warning details, approval, cancellation and long destinations were inspected with 510 × 580 and 1180 × 800 X11 windows. |
| Printer integration | An installed Debian 12 amd64 build verified its update receipt and resumed an enabled queue while keeping an ordinary profile offline. It refused to replace a same-name queue, rolled back a failed login registration, reconnected to its saved endpoint, processed two copies through CUPS and PAPPL, and retained history after removal. Windows GNU cross-build and NSIS extraction checks passed. PowerShell used in-memory printer cmdlets for ownership and rollback tests. |

The two debug builds opened `examples/shipping-demo.zpl` in fresh profiles.
We alternated build order and recorded medians on one Apple Silicon host.

| Observation | Studio `60e261f` | Job-aware build |
| --- | ---: | ---: |
| macOS arm64, launch to two-page preview manifest (5 runs) | 0.729 s | 0.498 s |
| macOS arm64, first CLI submission to saved PDF (5 runs) | 0.507 s | 0.680 s |
| Debian 12 amd64 in Docker, launch to visible source text (7 runs) | 2.015 s | 2.093 s |
| Same container, launch to first edit saved (7 runs) | 2.374 s | 2.438 s |

The desktop test used Xvfb and software rendering. After one warmup for each
build it waited for the source control, opened it, checked for visible text,
inserted one space and saved. The temporary file had to match that edit
byte for byte. The preview timing measures a file on disk, so it cannot
predict when the editor is ready. These figures include startup and local
I/O and are specific to the test environment.

The old profile had a runner and two listeners at idle. The new ordinary
profile had none, both before the first submission and two seconds after
completion. In English and Chinese X11 sessions, a probe recorded no system
queue lookup during launch, preview or output settings. Opening system
printer settings triggered one lookup without starting a print service.

Real Windows x64 ZDesigner printing, macOS login and system queue changes,
native Linux login integration, physical volume replacement and power loss
remain outside this development run. Earlier installer results below apply
only to their stated versions.

## Platform modules and standalone updater

- On macOS arm64, the workspace passed `cargo +1.99.0 check --workspace --all-targets --locked`. The normal Rust suite, the core tests with default features disabled, and the standalone updater tests passed with Rust 1.99.1. GPUI opened the two-page ZPL example. The RAW/IPP, update handoff, and installer migration checks passed, and the debug PKG included the separately built updater.
- In a Debian 12 amd64 container on an Apple Silicon host, the workspace tests passed. GPUI opened and rendered both pages under Xvfb/Openbox and nested Weston with software Vulkan. The installed debug DEB processed a two-copy CUPS print through PAPPL and removed its queue and package afterward.
- On macOS, the Windows x64 GNU release cross-build and NSIS packaging passed after removal of the Windows debug shader patch. Windows SDK FXC ran under Wine; all 16 compiled shaders were found in the desktop executable. Extraction confirmed that the desktop, daemon, and updater matched the release build outputs byte for byte. Native Windows MSVC build and installer execution were not part of this check. The [remaining acceptance work](#remaining-acceptance-work) tracks the native Windows ZDesigner and Linux desktop-session checks.

## Antialias and vector output (pre-release checks)

Verified locally on 2026-11-10 against the development tree based on v0.4.0 (`d8e2232`). These changes enable Labelize's existing vector feature and add a native designer scene; vendored parser and renderer sources are unchanged. Existing settings retain raster output with antialiasing off and PNG scale 1.

| Check | Evidence and result |
| --- | --- |
| Automated regression | All 29 core tests and 15 desktop library tests passed. Coverage includes legacy settings, per-tab restoration, grayscale raster PDF, native PDF fonts/text/paths, mixed media and copies, fractional dimensions, PNG scale/resolution metadata, preview/export equality, atomic recovery/failure, and IPP raster bypass. All ten designer barcode formats preserve the original modules at 8/12 dpmm and decode after rotation and scaled rendering. |
| Independent PDF verification | PDFium whole-string search and PDFium/Poppler Unicode extraction passed for ZPL, the designer showcase, and a design with an imported Chinese font. Native text/font/path operations were inspected; a raster PDF negative control was not searchable. PDFium renders and scene PNGs had matching dimensions at 1×/3×, with mean absolute normalized pixel differences below 0.003. QR, DataMatrix, EAN-13 and Code 128 decoded from the rendered PDFs. |
| Real background processing | The complete local daemon smoke suite passed, including native vector PDF with copies, scaled antialiased ZPL/design PNG, five printer languages, RAW boundaries, worker failure/retry, restart, PWG/Apple Raster and port conflicts. |
| Native desktop | On the current macOS Apple Silicon host, checked English/Chinese controls at 1000×720 and the properties drawer at 480×360. Switched rendering modes and antialiasing, exported a three-page ZPL PNG job, a native designer PDF and a 2× designer PNG. All jobs reached Saved with matching files. Restart restored each tab's independent options without marking clean source files modified. Global defaults were saved independently. |
| Build and lint | Native macOS ARM64 workspace build, workspace Clippy, formatting and diff checks passed. Workspace compile checks also passed for macOS Intel, Windows x64 GNU and Debian 12 amd64 in Docker. Existing vendored GPUI/xattr warnings remain; no new workspace lint warnings were introduced. |
| Release and platform limits | These local checks are separate from the exact-commit [CI build and package results](https://github.com/GOODBOY008/labelize-studio/actions/workflows/build.yml) and do not establish a new release. Windows/Linux native desktop, macOS Intel hardware and physical scanner/printed-label acceptance remain pending. |

Local evidence is retained in `.cache/vector-*.log`, `.cache/vector-qa/report.json` and `.cache/vector-preview/ui-evidence.json`. Representative PDFs, PNGs, inputs and the independent verification script are under `.cache/vector-qa/`. Native UI checks used separate preview bundles and a private data directory under `.cache/vector-preview/`; the installed app, user settings/drafts and `LabelizePrinter` queue were left intact.

## In-app updates (pre-release checks)

Implemented on `codex/in-app-updates`, based on `bff8edf` (v0.3.0). The local packages below use development profiles and retain the workspace's 0.3.0 version; they are QA artifacts, not a newly published release.

| Check | Evidence and result |
| --- | --- |
| Core and updater tests | 13 core tests (including 2 admission tests), 10 updater tests and 11 desktop library tests passed on macOS; the same suites passed in the Debian 12 amd64 build container. |
| Public-release download | The production HTTPS client downloaded the published macOS ARM64 v0.3.0 PKG into temporary storage, verified asset size, the checksum manifest and both SHA256 values, and reused the verified cache. No installer was executed. |
| Update handoff | Six real-service smoke groups passed on macOS and Debian: active RAW reception, admission across all inputs/retry, cancellation, desktop exit before authorization, desktop/daemon/IPP shutdown ordering, durable restart protection, preservation of output/history, and a lost commit response. The manual route does not execute a package manager. |
| Existing printing behavior | All 15 existing backend smoke groups passed on macOS and Debian, including mixed label media/copies, PNG/PDF output, RAW fragmentation, Apple/PWG raster, RGB normalization, truncated input, worker crash and restart. |
| Native desktop | macOS 27.2 Apple Silicon: keyboard navigation to Software update, live manual check, latest-version result, automatic-check toggle, language switching without losing preferences, and 1000×720 / 480×360 layouts were observed. The narrow page scrolls to all controls. |
| Installer builds | macOS ARM64 and Intel PKGs, Windows x64 NSIS EXE and Debian amd64 DEB built locally with the new helper. Both Mac app bundles passed strict ad-hoc signature verification. Windows uses a GNU cross-build locally; the configured CI job uses native MSVC. |
| Formatting and lint | `cargo fmt --all --check`, `git diff --check`, and workspace Clippy completed. Clippy reports existing warnings in vendored GPUI/xattr, with no new workspace warnings. |
| Remote CI | The existing four-target workflow now tests and packages the updater and runs handoff smoke tests. At the time of these local checks, the branch had not been pushed or run on GitHub Actions; prior release CI is not evidence for these changes. |

Local evidence is retained under `.cache/update-*.log`, with package hashes and environment details in `.cache/update-verification.json`. A final native preview bundle is available at `.cache/update-preview/Labelize Update Preview.app`, with an isolated data directory.

Native installer completion/cancellation, actual installed-version replacement and recovery, Homebrew upgrade, Linux desktop authorization/file handlers, macOS 13 and native Intel hardware, and native Windows 11 x64 remain pending. During this run, the available UTM Windows VM showed no desktop and its Guest Agent was unavailable, so no new Windows runtime result is claimed. It was returned to the stopped state. The Mac locked after the successful UI checks; the final preview bundle was refreshed on disk without claiming a second desktop run.

## Platform coverage

| Area | Recorded result | Environment and limits |
| --- | --- | --- |
| macOS Apple Silicon app and PKG | Built | Current Apple Silicon host; app signed ad hoc, PKG unsigned and not notarized. |
| macOS native system printing | Passed | Preview's print dialog selected Labelize Printer. With GPUI closed, two copies produced one two-page PDF. |
| macOS Intel app and PKG | Built; background checks passed | Earlier x86_64 cross-builds ran the daemon and PAPPL through Rosetta. Intel GPUI desktop acceptance remains pending. |
| Windows x64 app and NSIS installer | UTM trial passed | Windows 11 Pro ARM64, Build 26200, using x64 emulation. Desktop use, installation/upgrade/removal, login startup, and direct RAW output were checked. ZDesigner system printing remains pending. |
| Debian 12 amd64 app, PAPPL, and DEB | Built; background and installed-queue checks passed | Debian 12 amd64 container: DEB installation → CUPS PDF raster filter → PAPPL → two-page PDF, followed by queue and package removal. |
| Ubuntu 24.04 | Target acceptance pending | The same amd64 DEB is offered. Native dependency, login-service, and desktop-printing acceptance has not been established by this record. |
| GPUI input, file selection, and resizing | Partly verified on macOS | Chinese path pasting, native folder selection, settings persistence, resizing, job lists, and opening output. IME composition remains pending. |
| Linux Wayland | Container rendering passed | Nested Weston with Mesa software Vulkan displayed the Chinese interface and job results. Real desktop, portal, and IME checks remain pending. |
| Linux X11 | Container rendering passed | Xvfb/Openbox with Mesa software Vulkan displayed the interface on first launch. This uses the GPUI opaque-RGB visual patch and the application's deferred configure/restore handling. |

Early local trial packages used development builds, with debug symbols stripped from Windows/Linux binaries. Release-profile builds and package artifacts are available through [GitHub Actions](https://github.com/GOODBOY008/labelize-printer/actions/workflows/build.yml). A package must be matched to its source commit before applying these results to it.

## Published v0.1.2

The [v0.1.2 release](https://github.com/GOODBOY008/labelize-printer/releases/tag/v0.1.2) contains four installers built from `36d169d3787182a7c56b0d5e2b17c38afa82e01c`. Its [release build](https://github.com/GOODBOY008/labelize-printer/actions/runs/42347073744) passed core output tests and headless RAW/IPP checks on the applicable runners, plus installed-package CUPS printing in Debian 12.

The release notes record these additional desktop checks:

- macOS 27.2 Apple Silicon: switch English/Simplified Chinese in both directions, retain the preference after restart, preserve unsaved settings while switching, and use the 480 × 360 layout.
- Existing Windows 11 ARM64 VM with x64 emulation: upgrade the v0.1.2 installer, launch the desktop, switch languages, and retain the choice after restart.

The installers remain unsigned; macOS bundles use ad-hoc signatures. These results do not close the native Windows x64, ZDesigner, macOS 13, or Linux desktop acceptance items below.

## Labels workspace checks for v0.2.0

These local results cover the implementation committed as [`abe5220`](https://github.com/GOODBOY008/labelize-printer/commit/abe52203dbf88e96dcee3f626fb79993adb7e720). The workspace ships in v0.2.0 and was absent from v0.1.2. The following local checks are distinct from release CI; each release links its exact source commit and successful build in the release notes.

- **File opening and pagination:** On the current macOS Apple Silicon host, a native file dialog opened a multipage ZPL file. `^PQ2` produced two 50 × 30 mm / 400 × 240 px pages, followed by a 100 × 75 mm / 800 × 600 px page with its own dimensions.
- **Design editing:** An imported Chinese font, text, QR code, and Code 128 rendered correctly. Moving an object, saving the template, and reopening it preserved positions and the embedded font. Chinese content editing, preview refresh, undo/redo, and language switching were checked; language changes retained unsaved content.
- **Export:** PDF and PNG exports reached `Saved`. Actual output was one 102 × 152 mm PDF page and an 816 × 1216 px PNG. The tests used an isolated data directory and daemon, leaving the installed queue's settings unchanged.
- **Layout and document prompts:** Fields, actions, and pagination remained reachable by scrolling in the narrow layout. Property labels wrapping vertically and an undersized source editor were corrected. Cancel/discard behavior when replacing or closing an edited document was checked.
- **Core tests:** All 11 integration tests passed. The five new tests cover preview/output pixel equality for five file languages, per-job settings, binary TSPL, embedded-asset round trips, transparency and QR white modules, PDF dimensions, and invalid input. The original six job/raster tests still passed.
- **Background smoke:** The full local suite passed, including EPL/TSPL/CPCL/DPL submission and isolated preview processes, alongside RAW, crash/retry, restart recovery, PWG/URF, and port-conflict checks.
- **Build checks:** Local Clippy and Windows x64 GNU target checking passed. The new workspace has not been verified on Windows or Linux desktops. IME composition and file dropping are not counted as passed; OS file associations are not registered.

The vendored Labelize parsers and renderer were unchanged for this feature. Direct physical-printer submission, reconstructing design objects from printer-language source, and exporting designs as printer commands are outside this implementation milestone.

## Multi-tab workspace checks for v0.3.0

These local results cover the multi-tab workspace implemented in [`5b0189b`](https://github.com/GOODBOY008/labelize-printer/commit/5b0189bb42a6b5323c8bc3943e2ef62f10b9b139), which ships in v0.3.0 and was absent from v0.2.0. Testing used a separate app bundle and data directory under `.cache/workbench-a`, leaving the installed app and system queue unchanged. Each release links its exact package source commit and successful CI run in the release notes.

- **Automated desktop state checks:** Nine tests cover binary/raw and invalid-field recovery, independent per-tab options, close-time versus delayed autosave ordering, corrupt manifests and isolated damaged drafts, write failure, source conflict detection, path traversal rejection, recent-file deduplication/retention, preview cancellation/priority, and stale callbacks after restarting the same document revision.
- **Core and background checks:** All 11 core integration tests and all 15 local smoke checks passed. Coverage includes five printer languages, PDF/PNG dimensions and pixels, RAW job boundaries and copies, crash/retry, service restart, IPP failures, raster order/polarity, and port conflicts. No Labelize parser or renderer changes were made.
- **Native macOS documents and output:** On the current Apple Silicon host, opened ZPL and EPL alongside two separate designs. Reopening the same ZPL selected its existing tab. Design text editing retained focus, Ctrl+Tab switched documents, and per-document output folders and formats remained independent. A PDF contained three 102 × 152 mm pages, verified independently with a PDF parser. PNG export reached Saved and produced three 816 × 1216 px images with 203.2 dpi metadata. The queue's default output directory remained unchanged.
- **Save conflicts:** Modified an EPL draft, then changed its source externally. Save displayed Cancel / Save As / Overwrite. Cancel retained the draft; Save As wrote the edited content to a new path, cleared the unsaved indicator, and preserved the externally changed original. Overwrite and missing-file relocation were not exercised in this desktop pass.
- **Recovery and cancellation:** Normal restart restored tab order, active selection, independent draft content, unsaved indicators, and export settings. A controlled forced termination also recovered autosaved drafts. Closing a dirty design displayed Save / Discard / Cancel; Cancel retained it, and cancelling the subsequent native Save dialog retained the tab and allowed normal quit.
- **Layout and focus:** Inspected the blue/white shell at 1440 × 900, 1280 × 820, 1000 × 720, and 480 × 360 logical pixels. Short windows use numbered pages and reduced canvas padding. At 480 × 360, the user confirmed the properties button opened its drawer; Page Down reached export settings, Escape closed the drawer, and Cmd+O still opened the native dialog. Switching Source → Preview retained the Save As shortcut. English/Chinese switching (including the restored-workspace banner), bounded preview image loading, fit-to-canvas, and job-title filtering were also checked.
- **Local build evidence:** Native macOS ARM64, macOS Intel, Windows x64 GNU cross-builds, and Debian 12 amd64 container builds passed, as did workspace Clippy. Desktop session/scheduler tests also passed in the Linux container. These are local checks, not native Windows/Linux desktop acceptance or a GitHub Actions result. The build workflow includes the desktop library tests on every target. Consult [GitHub Actions](https://github.com/GOODBOY008/labelize-printer/actions/workflows/build.yml) for CI results tied to an exact source commit.

The implementation also passed all five jobs in [CI run 42617748064](https://github.com/GOODBOY008/labelize-printer/actions/runs/42617748064): formatting, macOS ARM64 and Intel, Windows x64, and Debian 12 x64. The four platform jobs included the desktop state tests and applicable backend smoke checks; Debian also passed installed-package CUPS printing. Release packages are rebuilt after the version update and have their own source-pinned CI evidence.

The Mac was unlocked for this follow-up pass. Coordinate mouse events from the automation tool remained intermittent in the narrow window; user confirmation and successful keyboard interactions are recorded separately above. Chinese IME composition, real system display scaling, missing-file relocation, and Windows/Linux desktop behavior still require native checks. Historical printing evidence below applies to the unchanged backend, not automatically to the new desktop interface.

## Tab preview responsiveness (pre-release checks)

Local checks on 2026-11-10 used the current macOS 27.2 Apple Silicon host and an isolated app/data directory under `.cache/tab-preview-qa`. These results apply to this source milestone, not to the installed app or a published package.

- **Cache and state tests:** All 14 desktop library tests passed on native macOS and in the Debian 12 amd64 build container. New tests cover 100 cache hits after deleting the source PNG, distinct page/revision keys, preserved dimensions and pixel channels, no display upscaling, cancellation, LRU byte limits, and cleanup of closed documents.
- **Native Metal regression:** The ignored atlas test passed on the host GPU, exercising 100 insertion/eviction cycles plus repeated removal while a neighboring texture tile remains live. It guards the macOS atlas reference-counting failure exposed by reusing cached images.
- **Tab switching:** At 1000 × 720 logical pixels, three tabs held a three-page ZPL label, an EPL label, and a 2400 × 3200 px ZPL label. After their first previews loaded, 60 rapid Ctrl+Tab switches preserved the same desktop process and the exact preview-manifest timestamps; no renderer outputs were regenerated. The final preview was visible without a loading placeholder. This is a functional stress check, not a frame-time benchmark.
- **Edited content and pagination:** Editing the large label changed its preview from `LARGE C` to `UPDATED C`; switching away and back retained the new content. Navigating the three-page label to page 2 and switching tabs preserved page 2 and its preview. Keyboard interactions were used because automated mouse clicks remained intermittent on this host.
- **Build checks:** Native macOS compilation, Windows x64 GNU target checking, Debian 12 amd64 desktop checking, workspace Clippy, and formatting checks passed. The vendored Labelize parsers, rendering, output encoding, and task processing were unchanged. No new GitHub Actions run or Windows/Linux desktop acceptance is claimed by these local checks.

## Expanded designer (pre-release checks)

### Desktop language packs

On 2026-11-26, macOS arm64 runs with English and Simplified Chinese system language preferences opened a shipping template in the corresponding language. Switching the running window updated both navigation and the existing missing-field diagnostics. Restarting with English system preferences retained a manually selected Chinese interface, and switching back restored English. Both languages were visually checked at 1200 × 760 and 480 × 360.

The desktop tests cover the language menu, preference round-tripping, locale fallback, live JSON validation and preserving field names. An isolated build registered a third language pack and rejected both a missing key and a missing named placeholder. The staged macOS resources exposed both languages and their localized Documents-folder prompts. The Windows x64 GNU desktop target passed its compile check. [Language-pack guide](development.md#desktop-language-packs)

### Host-filled printer templates

On 2026-11-26, Studio's macOS arm64 build used the crates.io release of Labelize 1.13.0. For five languages, two orders and two resolutions, the design snapshot, reopened print template and released CLI rendered identical PNG pixels. Code 128 and QR decoded to the supplied order in all 20 cases. At 8 dots/mm all ten native jobs matched the fixed upstream fixtures. The CLI, HTTP and Rust examples also produced identical jobs and PNG pixels for those ten orders.

The desktop field and JSON inputs were checked for whole-record replacement, field diagnostics, superseded requests, tab isolation and session restoration. A native GPUI run opened the DPL logo design and the exported binary template separately. Both exported the preview pixels to PNG and retained the order number and literal braces in a searchable vector PDF. The tests and examples ran without Java or javac on the executable search path. [Templates and reproduction commands](development.md#command-line-use)

During pre-release verification on macOS arm64, the Labelize SDK matched the original Java reference byte-for-byte for two records at 8 and 12 dots/mm across five languages and ten barcode types. Independent decoding verified all 200 symbols, including DPL Aztec values that start with four zeros. The suite also compares 262 symbol positions and rotations, allowing one dot for DPL metric placement. The separate ZPL regression checks 40 barcode cases.

The Studio export command fed the Labelize CLI and a local HTTP service. Their native jobs and Studio previews agreed across 28 records at 8 and 12 dots/mm. This covered two shipping records per language and resolution, DPL Logo jobs, and TSPL and CPCL jobs containing 保温杯. PNG pixels matched across the three render paths, and Poppler recovered the order and product text from vector PDFs. Both Labelize entry points reported missing fields, and the CLI preserved existing output on failure.

The GPUI workflow exercised variable binding, target and font profiles, undo/redo, session snapshots, and export, fill and preview workers for all five languages. The test suite also covers 16- and 24-dot Chinese fonts, GBK and GB18030 files, binary artwork, byte-counted payloads, GTIN captions and literal command delimiters.

All five exported resources had identical SHA-256 hashes after fresh checkouts on macOS, Debian amd64 and Git for Windows 2.56.1 with automatic CRLF conversion. The Windows Git executable ran under Wine. The six current resources, including the DPL logo example, also matched their byte hashes in fresh macOS checkouts with both line-ending settings and a Debian amd64 checkout. A native Windows guest check was unavailable because its guest agent did not start. The bundled-resource regression also runs in the existing Windows and Linux core test jobs.

The only available printer queue was the local virtual queue. Font coverage, physical positioning and paper scanner acceptance still require the target printer, media and firmware. [Reproduce the tests](development.md#command-line-use) · [Language support and upstream issues](print-templates.md#target-capabilities)

### Variable ZPL templates

Local checks on 2026-11-18 used macOS arm64 and JDK 17.0.14. The native workspace opened the shipping design and generated an 800 × 400 preview. A GPUI workflow check exercised binding, renaming, shared sample editing, undo, redo, serialization and the recovery snapshot. Poppler extracted the sample order number and Chinese product name from a vector PDF with a local proofing font.

The Java example filled two records for each of the ten native barcode types at 8 and 12 dots/mm. An independent decoder recovered the expected values in all 40 cases. The example and tests cover leading zeros, command characters, literal braces, missing fields and invalid GTIN digits. Physical printer font, paper quiet zones and scanner acceptance remain pending. The test host had only the local Labelize virtual queue. [Current template regression tests](development.md#command-line-use)

### Static designer

Local checks on 2026-11-10 used macOS 27.2 Apple Silicon and a separate app/data directory under `.cache/designer-qa`. This milestone is not yet in an installer or a GitHub Actions run. The installed application and system queue were left unchanged.

- **Core rendering:** All 20 core tests passed on native macOS and in the Debian 12 amd64 build container. Seven new integration tests include 80 barcode decoder round trips (ten formats × two resolutions × four rotations), strict content/check-digit validation, error correction and module settings, text layout, image fitting, shape pixels, opaque layering, visibility, rotated alignment, locking, and version-2 serialization. Decoder input is the rendered object rectangle, including quiet zones and captions, rather than a whole-page search. PNG pixels and the PDF's embedded image were compared with preview pixels.
- **Compatibility and recovery:** A version-1 fixture captured from the preceding implementation retained identical rendered pixels, including after saving as version 2. All 15 desktop state tests passed on macOS and in the Linux container. The added case restores names, rotation, Data Matrix shape, module width, visibility, locking, selection, and incomplete numeric input in the new property fields. The existing nine-field draft format remains accepted.
- **Native editing:** At 1440 × 900, the ten-format barcode catalog and styled showcase rendered successfully. Keyboard interaction added an ellipse and a line; Shift+Right moved an object by 1 mm, Cmd+Z restored its prior position, and Cmd+Shift+Z reapplied the move. Layer visibility removed an object from the preview, and locking disabled geometry/style controls. Saving wrote version 2 with the new flags; reopening retained those properties and the workspace. A desktop PDF export reached `Files saved`; SQLite recorded `saved`, and `pdfinfo` independently confirmed one 102 × 152 mm page with zero page rotation. The maintained example opened and rendered through the native file dialog.
- **Layout and localization:** Checked English and Chinese labels, widened the tools/layers panel to prevent barcode-name truncation, and inspected the Chinese layout at 480 × 360. The properties drawer opened by keyboard; Page Down reached geometry, rotation, layer actions, and export controls without horizontal overflow; Escape closed it. Automated mouse events remained intermittent on this host, so pointer dragging/resizing and physical scanner/printed-label acceptance are not marked as passed. Windows/Linux native desktop and IME checks remain outstanding.
- **Background and builds:** All 15 native background smoke checks passed, including file languages, RAW task boundaries, worker crash/retry, restart, raster order/polarity/copies, and port conflicts. Native workspace build, workspace Clippy, formatting, Windows x64 GNU target checking, and Debian 12 amd64 desktop checking passed. These local checks are separate from release CI and installer acceptance. Vendored Labelize code was unchanged.

See [Designer](designer.md) for the property inventory, input constraints, shortcuts, and template-version compatibility.

## Earlier desktop regression checks

- Windows 11 UTM at 800 × 600 showed the app, title-bar icon, and taskbar icon. Keyboard navigation selected PNG and submitted a test; the job became `Saved` and produced 816 × 1216 px output. Page Down scrolled settings while the bottom action remained available.
- An NSIS upgrade preserved the earlier four jobs, eight output files, and settings. Installed icon configuration and binary hashes were checked, and the daemon resumed listening.
- On macOS Apple Silicon, a native folder picker selected a path containing Chinese characters and spaces; saving settings and generating PNG succeeded. Bottom actions remained usable after shrinking the window. Invalid label width produced an error; reconnecting after a daemon interruption preserved unsaved form input.
- Debian 12 package checks rendered the navigation and bottom actions at 640 × 480 under both Xvfb/Openbox and nested Weston. The updated DEB also passed CUPS-to-two-page-PDF printing.

## Windows UTM evidence

- Interactive NSIS installation and upgrade succeeded. Fixes addressed a missing Common Controls v6 manifest in cross-builds and debug shaders that had depended on a build-machine source path. The corrected app displayed the Chinese setup page and a running background service at 800 × 600.
- The packaged script registered the current user's login task. After signing out and back in, the daemon listened on loopback RAW without GPUI running; named-pipe status queries worked and the two earlier jobs remained present.
- With GPUI closed, a two-label ZPL job was sent in TCP fragments. The first label used `^PQ2`. Separate jobs saved one three-page PDF and three PNGs. The first two pages were 812 × 1218 px (101.5 × 152.25 mm); the last was 600 × 400 px (75 × 50 mm). PNG `pHYs` values were 8,000 pixels/metre.
- NSIS uninstall removed application files, processes, and the login task. Reinstalling and opening GPUI started the daemon again and preserved the four jobs and their output.
- ZDesigner was not installed during this RAW validation. A temporary generic queue's submission failed at `OpenPrinter` with an invalid printer name; its queue and port were removed. The system-dialog-to-ZDesigner path remains unverified and requires installing the official driver under [Zebra's license](https://www.zebra.com/content/experience-fragments/zebra1/us/en/support/eula/end-user-license-agreement-unrestricted-software/master.html).

## macOS native system-printing evidence

1. Registered the local IPP queue as `LabelizePrinter`, displayed as **Labelize Printer**.
2. Saved a GPUI test page through ZPL → Labelize → PDF.
3. Opened the PDF in Preview and selected Labelize Printer, two copies, and 4 × 6 inch media in the native print dialog.
4. Closed GPUI and confirmed its process exited before submitting the print.
5. Background job `75d36d97-8730-42d5-b759-70663fd9777f` reached `Saved`, with output present on disk.
6. `pdfinfo` reported two pages of 288 × 432 pt (101.6 × 152.4 mm). `pdfimages -list` reported two grayscale images at 812 × 1218 px, 203 dpi.
7. Reopened GPUI and confirmed the job and its two-page output in **Recent jobs**.

This establishes system printing through PAPPL and raster output, including operation with the GUI closed, on that macOS host. It does not establish macOS 13 compatibility or coverage of every application and paper setting.

## Earlier automated checks

These are the recorded virtual-printer baseline checks. The workspace's additional tests are listed above.

- The original six core integration tests passed, covering multiple ZPL labels, `^PQ`, per-page dimensions, PDF page count and MediaBox, raster pixels and PNG `pHYs`, settings snapshots, output-commit recovery, same-ID retry, interrupted input, page/canvas limits, and path boundaries.
- `cargo clippy --workspace --all-targets --locked -- -D warnings` passed on macOS. Older indirect GPUI dependencies still emit deprecation/future-compatibility notices.
- Background smoke tests passed on ARM macOS, Intel binaries through Rosetta, and Debian 12 amd64. Coverage includes real RAW fragmentation/EOF, no early submission at `^XZ`, truncated ZPL failure, worker termination/retry, restart, IPP manifest errors, PWG 1/8-bit and Apple Raster, page order/polarity/dimensions, copy handling, truncated rasters, and first-start port conflicts.
- Debian's `--disk-full-dir /disk-full-test` used a dedicated 64 KiB tmpfs to trigger `ENOSPC`. No output was committed; after freeing space, retry saved the job under the same ID.
- The PAPPL C adapter built with Clang and GCC under `-Wall -Wextra -Werror`.
- The installed DEB completed queue creation, native CUPS PDF filtering for two copies, a two-page PDF save, queue removal, and package removal. [scripts/test/linux-system-smoke.sh](../scripts/test/linux-system-smoke.sh) reproduces this in a dedicated container.
- X11 and Wayland screenshots were inspected for the complete Chinese interface and saved-task state. These checks do not cover physical GPU drivers, IME composition, desktop portals, or user login services.
- The original Labelize snapshot passed 231 upstream checks, including 50 ZPL parser tests, five parser-option tests, three architecture tests, 170 golden tests, and three diff-report tests. Carrier, unit, and reverse reports were reviewed, with the golden images and reports unchanged. See the [original dependency provenance](https://github.com/GOODBOY008/labelize-studio/blob/c8ab574ae6595bb29053e8c51c481e5c3e577396/vendor/labelize/PROVENANCE.md).

The ordinary background smoke suite uses temporary data and does not create a system queue or login service. The installed-package test creates and removes those resources inside its dedicated container.

## Remaining acceptance work

Use all four installers from the same successful build. Record the source commit, workflow URL, package SHA-256, OS version, architecture, sample dimensions/page counts, and actual results. When the candidate changes, rerun affected checks. Publishing a trial does not mark unexecuted checks as passed.

| Environment | Required checks |
| --- | --- |
| Native Windows 11 x64 | Install and run the package; use official ZDesigner v10 ZD421 ZPL at 203 and 300 dpi from a system print dialog. For both resolutions and both PDF/PNG outputs, check RAW task count, normal connection closure, `^PW`/`^LL`, copies, page dimensions, Chinese graphics, barcodes, compressed graphics, and printing with GPUI closed. |
| macOS 13, Intel and Apple Silicon | PKG install, first authorization, next-login LaunchAgent startup, upgrade/removal, native print dialogs, IME composition, and display scaling. The current Apple Silicon host is newer than macOS 13. |
| Debian 12 X11 and Ubuntu 24.04 Wayland desktops | DEB install/upgrade/removal, Vulkan drivers, folder portal, Chinese input, user-level systemd startup, and native application print dialogs. |
| All desktop targets | Print two pages of different content with two collated copies to both PDF and PNG; verify four-page order, dimensions, output, Chinese-path selection, and login startup. Exercise queue repair and printing after closing the UI. |
| Upgrade and fault recovery | Preserve settings, history, and output when upgrading from earlier releases, including 0.1.0. Check unwritable folders, changed permissions, full disks, port conflicts, interrupted reception, renderer crashes, cancellation, daemon restart, and power loss during reception. Verify complete queue/login-service cleanup after repair/removal. |

Output failure and retry handling are implemented, but unexecuted fault scenarios are not marked as passed. If the database disk is completely full, failure recording may also fail; free space and restart to apply the recovery rules.


## Labelize Studio migration — 2026-11-10

The v0.4.0 product name is Labelize Studio; the system queue remains Labelize Printer.
The existing data directory, executable names, IPC, template formats, login-service
identifiers, and OS package identities are retained. See [Migration](migration.md).

Local validation on macOS 27.2 ARM64:

- Workspace build, formatting, and workspace/all-target Clippy passed.
- Core tests (21), desktop library tests (15), and updater tests (11; live release
  download separately exercised at publication) passed. Existing template pixels,
  multi-language PDF/PNG output, drafts, and independent tab settings are covered.
- All 15 backend smoke checks and six updater handoff smoke groups passed with
  isolated user data. No system queue was replaced during these checks.
- Four disposable-volume installer tests cover old-bundle cleanup, failed payload,
  foreign bundles/symlinks, and data preservation. The LaunchAgent regression only
  accepts the old canonical app path with the same user's data directory.
- The macOS package was built and expanded: it installs `Labelize Studio.app`,
  disables bundle relocation, retains receipt/bundle ID `com.labelize.printer`,
  and includes both migration scripts and all four executables.

Four-platform CI build evidence and downloadable installer hashes are recorded
with the [v0.4.0 release](https://github.com/GOODBOY008/labelize-studio/releases/tag/v0.4.0).
Fixture and CI checks do not establish a real Homebrew upgrade, system Installer
completion, native Windows x64/ZDesigner printing, Intel desktop, macOS 13, or
Ubuntu desktop acceptance. Those manual checks remain outstanding.
