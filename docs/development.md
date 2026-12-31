# Development guide

[README](../README.md) · [Architecture](architecture.md) · [Acceptance record](acceptance.md)

Run the commands below from the repository root. Build instructions describe the current source tree; published installers may contain an earlier feature set.

The product is **Labelize Studio**. Existing crate, executable, environment-variable,
service, and data-directory names retain `labelize-printer` compatibility identifiers.
See [Migration](migration.md) for the boundary between branding and persistent identity.

## Prerequisites

- Rust 1.99 or later. CI pins Rust 1.99.1; use `--locked` to keep dependency versions reproducible.
- A native C/C++ toolchain and Python 3.11 or later.
- macOS: Xcode Command Line Tools and `pkg-config`. GPUI uses runtime Metal shader compilation, so an offline shader build is not required.
- Linux: CUPS, Vulkan, X11/Wayland, font, and other native development libraries listed in [scripts/build/linux.Dockerfile](../scripts/build/linux.Dockerfile). The supplied build image uses Debian 12.
- Windows: the x64 MSVC toolchain and a Windows SDK with `fxc.exe` for release builds. NSIS is required for packaging.

OpenSSL and PAPPL are built by the supplied scripts on macOS and Linux. Their versions and checksums are pinned there. Windows uses the RAW receiver and does not require the PAPPL adapter.

## Build and run

### macOS and Linux

```sh
cargo build --workspace --locked
bash scripts/build/openssl.sh
bash scripts/build/native.sh
target/debug/labelize-printer
```

The native build writes `labelize-printer-ipp` beside the desktop, daemon, `labelize-printer-updater`, and `labelize-studio-engine` binaries. Keep those binaries together when running or packaging the app.

### Windows

Run in a PowerShell environment with the MSVC toolchain available:

```powershell
cargo build --workspace --locked
.\target\debug\labelize-printer.exe
```

On Windows, GPUI debug builds compile shaders at startup from the source checkout used for the build. Debug builds accept `LABELIZE_PRINTER_WINDOW_SIZE=1000x720` (or `1440x900`, `480x360`) for reproducible layout checks. This override is not compiled into release builds. Use a dedicated `LABELIZE_PRINTER_HOME` when checking recovery or failure cases.

Opening the desktop needs no background service for ordinary editing, previews, settings, history, or upgrades. Local exports start the worker on demand. A previously enabled system queue resumes only after verifying its registered endpoint. Configure that queue through **Settings → System printer**.

### Isolate development data

Use an absolute data path to keep development settings, job history, sockets, and inputs separate from an installed copy:

```sh
LABELIZE_PRINTER_HOME="$PWD/.cache/dev-state" target/debug/labelize-printer
```

```powershell
$env:LABELIZE_PRINTER_HOME = Join-Path $PWD '.cache\dev-state'
.\target\debug\labelize-printer.exe
```

The daemon also accepts `--data-dir /absolute/path`. Use the same data directory for the desktop, daemon, and CLI commands that should communicate. The setting does not isolate OS printer names or login-service registration; avoid installing a second system queue during ordinary development.

## Command-line use

For a manual loopback printer session, run the following command and leave the terminal open. Ordinary file submissions do not need this step.

```sh
target/debug/labelize-printer-daemon serve
```

Use a second terminal for control commands. On Windows, use the corresponding `.exe` path.

```sh
target/debug/labelize-printer-daemon submit /absolute/path/to/label.zpl --wait
target/debug/labelize-printer-daemon submit examples/designer-showcase.labelize.json --format zpl --wait
target/debug/labelize-printer-daemon status
target/debug/labelize-printer-daemon history
target/debug/labelize-printer-daemon submit /absolute/path/to/stock.epl --paper follow --wait
target/debug/labelize-printer-daemon held --offset 0
target/debug/labelize-printer-daemon test-print --wait
target/debug/labelize-printer-daemon job TASK_UUID
target/debug/labelize-printer-daemon retry TASK_UUID --wait
```

Use `history`, `held`, `job` and `settings` offline. For a profile without a printer, opening **Settings → System printer** or running `refresh` explicitly detects system queues and drivers. The `status` command checks for a running service. The profile-aware `run` command handles pending jobs and exits when idle unless its system queue is enabled. Use `--paper follow` or `--paper fixed` to opt into the new media policy from the CLI. Omitting it preserves CLI compatibility.

Use `job TASK_UUID --report` to read per-page findings, including the
number of missing barcodes on each page. The v4 report distinguishes
`integrity.capacity_barcodes` from `integrity.outside_barcodes`. A smaller
fixed sheet with all content intact needs no confirmation. An engine without v4 checks
pauses that export. After restoring a compatible engine, use
`retry-current` to inspect the original job again.

For a rejected job, the same command returns `status: "rejected"`,
`failure.code`, the original `failure.bytes` and available
`failure.integrity` details. For example, check `missing_pages` for lost
copies or `expected_terminator` for an open format. Byte ranges are
zero-based and end-exclusive. Text line and column numbers start at one.
The location for a filled template belongs to the exact job bytes the
engine checked.

Review the latest job details and use its current `lifecycle.revision` for one decision. Commands reject a stale revision.

```sh
labelize-printer-daemon job TASK_UUID --report
labelize-printer-daemon approve TASK_UUID --revision REVISION
labelize-printer-daemon cancel TASK_UUID --revision REVISION
labelize-printer-daemon resolve TASK_UUID --revision REVISION --decision resume-original
labelize-printer-daemon resolve TASK_UUID --revision REVISION --decision retry-current
```

If a whole barcode is outside the printable area or a PDF417 could not
fit on a page with other visible content, ordinary approval returns the report and leaves the job paused. After reviewing the affected
pages, add `--accept-missing-barcodes` to the approval command only if those
symbols may be absent from this output.

Check `quality.pages[].findings` for a damaged symbol, a quiet zone
intrusion, lost caption or approximated command. A damaged or partially cut
barcode may no longer scan. Accept this risk with
`--accept-damaged-barcodes` only after checking the affected pages and
copies. Use both flags when the same job also has missing barcodes.
Each decision applies once to the current revision. Neither flag can
override malformed input, an incomplete report or an uncertain delivery.

An uncertain delivery requires manual checks. Only after confirming the outcome, use `resolve` with `--decision delivered` or `--decision reissue --allow-duplicate`. Reissuing may deliver an extra copy.

The diagnostics contract runs the real host and engine under a temporary
profile. Use the same SDK version for the optional loopback comparison.
For upgrade testing, provide the previous daemon and its diagnostics v1
engine in a separate directory. The script copies the executables into four
isolated pairs, then checks paper sizes, output gating and downgrade refusal.
It also migrates a held job, verifies the backup and tests the old decision
against the current host. To test low disk space in a disposable Linux
container, mount an empty tmpfs with `--tmpfs /migration:rw,size=8m` and add
`--migration-tmpfs /migration` to the command with `--legacy-bin-dir`.

```sh
python3 scripts/test/diagnostics-contract.py --bin-dir target/debug
python3 scripts/test/diagnostics-contract.py --bin-dir target/debug \
  --labelize /path/to/labelize --legacy-bin-dir /path/to/v1/binaries
```

The desktop and `--wait` clients wait up to 330 seconds for a result. If
the scheduler exits or the queue is slow, reaching this limit leaves the
accepted job intact. Check `job TASK_UUID` using the ID in the CLI error
before submitting another copy.

Since v0.2.0, the daemon accepts ZPL, EPL, TSPL/TSC, CPCL, DPL, and `.labelize.json` templates through `submit`. The desktop executable can also take a label file as its first argument.

Use `submit order.epl --paper follow --declared-copies --format pdf --wait` to follow the media and quantity declarations in a printer job. The default keeps one page per format outside ZPL. ZPL `^PQ` expands once either way. A rejected batch writes no partial file.

Since v0.6.0, `submit --format` overrides the output format for one job. Choose `pdf` or `png` for any label document, or `zpl` for a design template. The job uses the configured output directory and resolution.

To export a host-filled template, run `target/debug/labelize-printer-daemon export-template examples/print-templates/shipping.labelize.json --language tspl --dpmm 8 --output shipping.tpl.tspl`. The accepted languages are `zpl` (default), `tspl` (`tsc`), `epl` (`epl2`), `cpcl` and `dpl`. The desktop uses the same exporter in an isolated worker. The bundled engine pins [an exact Labelize version](../crates/engine/Cargo.toml). Compatible engine packages update independently of Studio. Run `cargo test -p labelize-studio-engine --locked --test zpl_templates --test print_templates` for fixed native jobs, pixel comparisons and independent barcode decoding. Set `LABELIZE_CLI` to the 1.16.0 executable to compare all 20 parameter previews against the CLI. [Application integration](print-templates.md)

| Command | Behavior |
| --- | --- |
| `settings` | Print settings as JSON. |
| `settings --file config.json` | Validate and save settings for new jobs. |
| `watch` | Stream snapshots from a running service. A local runner sends a final snapshot on drain and closes the stream. An offline profile returns one stored snapshot without starting a runner. |
| `refresh` | Detect installed drivers, queues, and platform state again. |
| `install` | Register or repair the local printer and configured login service. |
| `uninstall` | Remove the queue and the current user's login service. |
| `stop` | Stop the service when its queue is idle. |

Removing the queue or application does not delete saved output, job history, or retained failed inputs. Retrying a failed job reuses its original ID and settings snapshot.

### Check device feedback

After building the engine and daemon together, run
`python3 scripts/test/device-feedback.py --bin-dir target/release`.
This uses disposable settings and checks both generations of the response,
a rejected binding, a background failure and successful follow-up jobs.

On a device constraint failure the CLI writes a JSON line containing
`status: rejected` and `device_issues` to standard error before the display
message. The exit status is nonzero. A submitted background job retains
the issues in `job UUID --report`. Use the nested `issue.code` and numeric
arguments, with one-based object and field numbers when present. Unknown
issues block delivery. Their details remain available for troubleshooting.

## Desktop language packs

Studio embeds its interface languages at build time. The sidebar globe lists the native name of every shipped pack. On first launch Studio checks the operating system’s preferred languages in order, matches regional variants, and falls back to English. A saved manual choice takes priority. Switching languages refreshes the current window, open tabs and validation messages while retaining entered values.

To add a language, copy the [English pack](../crates/desktop/locales/en.json) into the same directory and name it after its BCP 47 tag, for example `de.json`. Set a unique Rust enum variant such as `German`, the language’s native name, and any additional locale aliases. Translate the values under `messages` and keep their keys and named placeholders such as `%{count}`. Literal printer expressions like `{{order_no}}` are displayed verbatim. The desktop build checks every pack against English and lists new packs automatically. The macOS packaging step also generates the native language declarations and localized Documents-folder prompt.

Printer fields, filenames and job data retain their original contents. Studio translates recognized renderer diagnostics when displaying them and preserves the original detail for unrecognized system or driver errors. [Chinese pack](../crates/desktop/locales/zh-CN.json)

## Checks

### Rust checks

Build the engine before the core tests. They exercise an actual worker in the same Cargo profile. Use the same target directory and profile for the build and tests.

```sh
cargo fmt --all --check
cargo build -p labelize-studio-engine --locked
cargo test -p labelize-printer-updater --locked
cargo test -p labelize-printer-core --no-default-features --locked
cargo test -p labelize-printer-core --locked
cargo test -p labelize-printer-daemon --locked
cargo test -p labelize-studio-engine --locked
cargo test -p labelize-printer --lib --bins --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```

The desktop library tests cover draft recovery (including extended styles and incomplete property input), write failures, source conflicts, stale preview callbacks, cancellation/priority scheduling, and preview-cache reuse, revision isolation, cancellation, and byte-budget eviction without a GPU. The desktop binary tests use the sibling engine to compare preview and export reports for both source and filled templates. Both groups run in each package CI job. The core tests cover job persistence, output commits, raster metadata, file-language previews, and portable designs. Consult the [acceptance record](acceptance.md) for what has actually been run on each platform.

`cargo test -p labelize-studio-engine --test designer --locked` exercises all ten barcode formats through an independent decoder at 8/12 dots/mm and four rotations (80 combinations). It also checks style-dependent pixels, strict barcode validation, rotated geometry and locking, template serialization, PNG/PDF embedded-pixel equality, and a version-1 fixture captured from the previous implementation. Barcode decoding uses the object rectangle, including its quiet zone and optional caption. See [fixture provenance](../crates/engine/tests/fixtures/README.md); do not regenerate the compatibility image to conceal a rendering regression.

On a Mac with an available Metal device, the vendored atlas regression exercises repeated eviction and reuse while a neighboring image stays live. It is ignored by default because headless CI runners may not expose a GPU. Runtime shader compilation avoids requiring the optional offline Metal toolchain:

```sh
CARGO_TARGET_DIR=target/gpui-metal-test cargo test --manifest-path vendor/gpui/Cargo.toml \
  --features runtime_shaders --lib \
  evicted_image_can_be_reused_without_freeing_its_neighbor -- --ignored
```

### Rendering quality checks

The source enables Labelize's existing `vector` feature. `render_modes` tests
native PDF text/path content, multipage dimensions and copies, grayscale raster
PDF, PNG resolution metadata and preview equality, designer barcode decoding,
legacy settings, and atomic failure at the scaled canvas limit:

```sh
cargo test -p labelize-studio-engine --test render_modes --locked
```

Per-job settings accept `render_mode: "raster" | "vector"`, `antialias: true | false`,
and `png_scale: 1..4`. Missing fields retain the legacy raster/false/1 defaults.
PNG scale applies only to vector PNG, not PDF or received system raster pages.
Use `pdftotext`, `pdfimages -list`, and a PDF viewer to independently check
native PDF text, image fallbacks and appearance; a PNG comparison alone cannot
prove that PDF text and paths remain native.

### Background smoke tests

Build the binaries and, on macOS/Linux, the native adapter first:

```sh
python3 scripts/test/smoke.py
```

On Windows:

```powershell
python scripts/test/smoke.py --skip-ipp
./scripts/test/windows-queue.ps1
```

The PowerShell check substitutes printer cmdlets in memory and verifies that
setup, repair and removal respect the saved endpoint. It also exercises cleanup
after failed setup. It never invokes elevation or a real driver.

Add `--profile release` to test release binaries. These tests start a real daemon in a temporary directory and exercise RAW TCP, job recovery, file submission, and IPP where available. They do not register a system queue or login service.

`--disk-full-dir /path/to/test-tmpfs` exercises real `ENOSPC` handling. It requires a dedicated, empty, small test filesystem that the test can deliberately fill. The ordinary smoke suite does not fill the host disk.

### Upgrade a disposable profile

With an existing v0.6.1 build available, run the two generations from separate
binary directories. Each directory needs the daemon and its matching engine.
The test creates a temporary profile, generates real legacy jobs, simulates
two interrupted deliveries and verifies retry dimensions and downgrade refusal.
It leaves installed printers and login items alone.

```sh
python3 scripts/test/profile-upgrade.py --previous-bin-dir /path/to/v0.6.1/bin --bin-dir target/debug
```

### Desktop smoke test

From a desktop session, run the native preview checks with the debug binaries.

```sh
python3 scripts/test/desktop-smoke.py --bin-dir target/debug
```

Run it once from an X11 session and once from a Wayland session when testing both Linux backends. The test uses temporary application data. The platform-specific printing and login checks are listed in the [acceptance record](acceptance.md#remaining-acceptance-work).

The test checks a new EPL file, a recent path without a draft and a restored v1 tab. It opens the two-page ZPL example and exports the showcase design at 12 dots/mm. After a restart the ZPL preview must retain the saved resolution and the design's physical dimensions.

Linux CI runs this test under Xvfb/Openbox and nested Weston using software Vulkan.
The separate X11 export check closes the last window during an accepted 20-page
job and verifies a clean exit, one attempt, one complete PDF and no idle service.
It also exercises cancellation and export in English and Simplified Chinese for
missing barcodes, damaged barcodes and both risks together. The delivered
report must identify the same changed dots as the preview.

### Installed-package CUPS test

This test installs a DEB, registers a queue, submits a PDF through CUPS, checks the resulting two-page output, and removes the queue and package. The script only runs inside a container.

First build the package in Debian 12:

```sh
docker build --platform linux/amd64 -f scripts/build/linux.Dockerfile -t labelize-printer-build .
docker run --rm --platform linux/amd64 -v "$PWD:/build" labelize-printer-build bash -ec '
  cargo build -p labelize-printer -p labelize-printer-daemon -p labelize-studio-engine --release --locked
  cargo build -p labelize-printer-updater --release --locked
  bash scripts/build/openssl.sh
  bash scripts/build/native.sh release
  python3 scripts/package/collect-licenses.py
  bash scripts/package/linux.sh
'
```

Then test the installed package in a separate container:

```sh
docker build --platform linux/amd64 -f scripts/test/linux-system.Dockerfile -t labelize-printer-system-test .
docker run --rm --platform linux/amd64 -v "$PWD:/build" labelize-printer-system-test bash scripts/test/linux-system-smoke.sh
```

Use a dedicated checkout for container builds: they write build artifacts into the mounted repository. Container results do not replace desktop, input-method, GPU, or login-service acceptance.

## Package installers

The package recipes build the updater separately with its shared state and IPC dependencies.

Installer versions come from the workspace version in `Cargo.toml`. Output goes to `dist/`. License collection must run before packaging.

### macOS

```sh
cargo build -p labelize-printer -p labelize-printer-daemon -p labelize-studio-engine --release --locked
cargo build -p labelize-printer-updater --release --locked
bash scripts/build/openssl.sh
bash scripts/build/native.sh release
python3 scripts/package/collect-licenses.py
bash scripts/package/macos.sh
```

This produces a PKG for the build host's architecture. The script signs the app bundle ad hoc, checks its icon resource, and rejects dependencies on build-machine library paths. The PKG has no public distribution signature or notarization.

### Linux

Build on Debian 12 x64, either natively or using the container recipe above:

```sh
cargo build -p labelize-printer -p labelize-printer-daemon -p labelize-studio-engine --release --locked
cargo build -p labelize-printer-updater --release --locked
bash scripts/build/openssl.sh
bash scripts/build/native.sh release
python3 scripts/package/collect-licenses.py
bash scripts/package/linux.sh
```

### Windows

Build Windows installers from the release profile. Run the commands below from PowerShell with MSVC, the Windows SDK and `makensis` available. Set `GPUI_FXC_PATH` to the full SDK path to `fxc.exe` if GPUI cannot find it.

```powershell
cargo build -p labelize-printer -p labelize-printer-daemon -p labelize-studio-engine --release --locked
cargo build -p labelize-printer-updater --release --locked
python scripts/package/collect-licenses.py
New-Item -ItemType Directory -Force dist | Out-Null
$version = python scripts/package/version.py
makensis "/DAPP_VERSION=$version" platform\windows\installer.nsi
```

The repository configures a static MSVC C runtime. CI checks the desktop, daemon and updater for unintended dynamic Visual C++ runtime dependencies before packaging. For local GNU cross-builds, MinGW `gcc` links the executable and `windres` embeds the icon and application manifest. The upstream GPUI release shader build runs on a Windows host.

### Icons and bundled patches

The logo master is `platform/branding/labelize-studio.png`. See the [brand asset notes](../platform/branding/README.md) for its design and generation prompt. After replacing the master, run `bash scripts/build/icons.sh` on macOS with ImageMagick installed to regenerate the desktop PNG, Linux PNG, Windows ICO, and macOS ICNS. Commit the master and all generated icons together. Linux packages install the 256 px and 512 px icons into the standard `hicolor` theme.

Keep the provenance of bundled sources intact:

- [GPUI patches](../vendor/gpui/PATCH.md): X11 visual selection and Metal image-atlas eviction.
- [xattr patch](../vendor/xattr/PATCH.md): Linux/Android compatibility.
- [Third-party notices](../THIRD_PARTY_NOTICES.md): licenses and packaged notices.

Parser fixes belong upstream in Labelize and require its rendering regression suite before updating the version in the [engine manifest](../crates/engine/Cargo.toml). Platform integration and job management belong in this repository.

## Upgrades and diagnostics

Before replacing an installed build, let jobs finish, close the desktop, and run the installed daemon's `stop` command. Keep desktop, daemon, and native adapter versions matched. Upgrades preserve settings, input snapshots, and output. Before manually removing an application bundle, remove its queue and login service through **Settings → System printer** or the daemon's `uninstall` command.

Set `LABELIZE_PRINTER_DEBUG=1` and launch the desktop from a terminal to send startup diagnostics to stderr. For job failures, inspect **Jobs** or `job TASK_UUID`; inputs and diagnostics are retained for retry. Include the OS, architecture, source commit or installer version, and input route in an issue.

The [build workflow](../.github/workflows/build.yml) produces Windows x64, macOS ARM64/x86_64, and Debian 12 amd64 installers. Its build and protocol checks are separate from the [remaining native acceptance work](acceptance.md#remaining-acceptance-work).

## Update checks and installer handoff

See [Software updates](updates.md) for the protocol and recovery contract. The updater is a separate crate and binary without GPUI. The CI package matrix includes it in all four installers and runs its tests plus the real-service handoff smoke test:

```sh
python3 scripts/test/update-smoke.py --profile debug
cargo test -p labelize-printer-updater live_release_integrity -- --ignored --nocapture
```

The smoke test uses an isolated data directory and a manual handoff; it never executes Homebrew or installs a package. It checks admission across RAW/IPP/local imports/retry, cancellation, desktop-exit ordering, durable restart protection, and history/output preservation. The ignored live test contacts the official public release, downloads the host installer into a temporary directory, verifies both published hashes, and exercises cache reuse; it does not execute it.

For Linux builds using a separate target directory, add `--target-dir target/linux-workbench` to `update-smoke.py`. Keep native IPP and all Rust binaries in the same profile directory. Do not treat package builds or protocol smoke tests as native installer or ZDesigner acceptance.
