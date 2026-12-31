# Moving to Labelize Studio

Labelize Studio v0.4.0 is the next version of Labelize Printer. It combines the
label workspace, visual designer, PDF/PNG export, and local virtual printer
under one application name. The system print dialog still lists **Labelize Printer**.

## Upgrading a Studio workspace and print history

Studio v0.7.0 uses database schema 6. Before upgrading, finish active
exports, quit all old Studio windows and stop the old background process.
The local control socket is versioned so an old service cannot silently
ignore new print settings. The explicit `stop` command can still ask a
previous service to shut down when idle.

Schema 6 preserves older jobs, per-page reports, engine pins and delivery
receipts. A newly accepted design keeps its original source or its verified
binding and private barcode evidence. Keep the complete job directory. If
those files are missing or changed, Studio cannot safely repeat the job from
printer commands alone.

New printer-language exports and explicit retries with the current
engine require version 4 job diagnostics. If you roll the engine back, you
can still edit and preview compatible files. New command exports wait for
an engine with the required checks. Restoring the original engine lets
existing jobs resume under their own policy. Direct and filled design
exports require the corresponding design checks. If an earlier task has
no verifiable original, inspect its delivery status before submitting a
fresh copy from the editable design.

The control socket uses `labelize-v5`. A fresh export requires a new
decision for any missing or damaged barcodes.
The independent engine remains on protocol 1. Older applications cannot
open an upgraded database. After new jobs have been accepted, keep the
current profile and use a compatible application to recover it. Restoring
a pre-upgrade database at that point would lose the new job evidence.

Keep the original profile, including its job folders, draft blobs and engine
packages. Allow room for a complete database backup. If an old worker,
installation lock or insufficient free space prevents migration, resolve that
condition and reopen Studio.

On first use Studio takes an exclusive ownership lock, copies a database
from schemas 1 through 5 including committed WAL data into a new
`printer-v<previous-schema>-<uuid>.sqlite3` file and checks the copy before
applying a transaction. If the upgrade fails, the original database stays at
its previous version. Reopen it after resolving the issue. The existing `workspace/`
drafts remain in place. New saves use `workspace-v2/` with the preceding
manifest retained for recovery. Keep both generations until the new session,
output files and job history have been checked.

For a pending warning from an earlier engine, choose **Retry with current engine**
to repeat the inspection. The previous generic approval cannot authorize
an export with a missing barcode. Jobs already in the commit phase use
the original delivery evidence before any retry is considered.

Older documents retain their paper settings. A v1 receipt has no file
digests. Studio decodes the original grayscale PNG pages, or parses the PDF,
checks its page count and verifies its page contents. An interrupted delivery
with inconclusive evidence requires manual verification before any reissue.
This includes a damaged or missing file, a legacy source export, a file over
64 MiB or a migration performed without the rendering feature. Files that
were already marked saved are unaffected.

A backup is a snapshot of the upgrade point. Once new work has been accepted,
use a compatible build to recover it. Never reset the schema version or
replace the live profile with the old snapshot. Doing so may lose jobs or
repeat an export that another system already consumed.

## Upgrade

The steps below describe the v0.4.0 rename. For a job-aware build, also follow the workspace and print history instructions above.

Wait for accepted print jobs to finish and quit the desktop so its workspace is
saved. Versions through v0.3.0 have no in-app updater; use an installer or Homebrew
for this first upgrade. Keep using the same installation method.

### macOS

After quitting the old app, stop its background service:

```sh
"/Applications/Labelize Printer.app/Contents/MacOS/labelize-printer-daemon" stop
```

If this reports active jobs, let them finish and retry. Do not remove the system
queue or delete application data. Then install the matching Studio PKG, or, for
an existing Homebrew installation, run:

```sh
brew tap goodboy008/labelize-studio
brew update
brew upgrade --cask goodboy008/labelize-studio/labelize-studio
```

The tap supplies `cask_renames.json` so Homebrew can migrate the installed
`labelize-printer` cask to `labelize-studio`. Existing clones of the old tap can
continue fetching through GitHub's repository redirect.

Open **/Applications/Labelize Studio.app** once after installation. The PKG installs
at the new path, then removes the old default-location bundle only if it belongs
to this application. The first Studio launch updates an existing LaunchAgent
that points to the old default app and the same user's data directory. This
does not enable autostart for users who had it disabled. Open Studio before the
next login to refresh that path. Re-pin the new app if an old Dock shortcut no
longer resolves.

Copies installed outside `/Applications` are left alone. Quit those copies and
open the new canonical application; remove an extra copy only after checking
that your data and queue are available. Custom login scripts must use the new
application path.

### Windows

Quit the desktop and run the Studio EXE using the existing installation directory.
The installer stops the idle background service, replaces the programs, updates
the existing uninstall entry, and replaces the old Start menu shortcut. The
default folder remains `%LOCALAPPDATA%\Programs\Labelize Printer` for compatibility.
Open Labelize Studio afterward; the existing ZDesigner queue is retained.

### Debian / Ubuntu

Quit the desktop and stop the idle service before installing:

```sh
/opt/labelize-printer/labelize-printer-daemon stop
sudo apt install ./labelize-studio_0.4.0_amd64.deb
```

The DEB still uses the package ID `labelize-printer`. Apt upgrades the existing
package instead of installing a second copy. The application launcher displays
**Labelize Studio**. Existing systemd and CUPS registrations keep their paths.

## What the v0.4.0 rename preserved

| Item | Retained behavior |
| --- | --- |
| User data | Same `LabelizePrinter` directory, SQLite database, settings, history, drafts, and session files. Studio v0.7.0 upgrades the database to schema 6 after verifying a backup. |
| Output | Existing output folder and saved PDF/PNG files remain in place. |
| System printer | Same queue identifier `LabelizePrinter` and display name **Labelize Printer**. |
| Templates | Existing `.labelize.json` files, printer-language files, and embedded assets remain readable. |
| Integration | Executable names, `LABELIZE_PRINTER_HOME` and service identifiers stay valid. Job-aware builds use a separate IPC endpoint and retain the old endpoint for explicit shutdown only. |
| OS identity | `com.labelize.printer` bundle/receipt, Windows `LabelizePrinter` uninstall key, and Debian `labelize-printer` package ID are retained. |
| Downloads | Old release tags and assets keep their original names. GitHub redirects the former repository URLs. |

The public repositories are now [labelize-studio](https://github.com/GOODBOY008/labelize-studio)
and [homebrew-labelize-studio](https://github.com/GOODBOY008/homebrew-labelize-studio).
Update a development checkout with
`git remote set-url origin https://github.com/GOODBOY008/labelize-studio.git`.
Local checkout folder names do not affect the product.

## Release filenames and updates

From v0.4.0, releases contain these four installers and `SHA256SUMS`:

- `LabelizeStudio-<version>-macos-arm64-release.pkg`
- `LabelizeStudio-<version>-macos-x86_64-release.pkg`
- `LabelizeStudio-<version>-windows-x64.exe`
- `labelize-studio_<version>_amd64.deb`

The updater uses the Studio repository and recognizes installed Homebrew records
under either cask name. Historical releases before v0.4.0 retain the Printer
asset naming scheme. New releases require Studio asset names and verified
checksums. Installers remain unsigned; see [Software updates](updates.md) and
[Acceptance](acceptance.md) for verification boundaries.
