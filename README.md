# Labelize Studio

<img src="platform/icon.png" width="80" height="80" align="right" alt="Labelize Studio — folded label L logo">

**Design labels. Preview printer code. Export PDF or PNG.**

[![Build and package](https://github.com/GOODBOY008/labelize-studio/actions/workflows/build.yml/badge.svg?branch=main)](https://github.com/GOODBOY008/labelize-studio/actions/workflows/build.yml)

[Download](https://github.com/GOODBOY008/labelize-studio/releases) · [Changelog](CHANGELOG.md) · [Screenshots](#screenshots) · [Get started](#get-started) · [Designer guide](docs/designer.md) · [Build from source](docs/development.md) · [Report an issue](https://github.com/GOODBOY008/labelize-studio/issues/new/choose) · [Discussions](https://github.com/GOODBOY008/labelize-studio/discussions)

<p align="center">
  <a href="https://github.com/user-attachments/assets/ef557a6d-d07b-4256-b726-7cc90e041de8"><img src="docs/order-to-label.webp" alt="Watch Labelize and Labelize Studio turn two orders into barcode labels" width="860"/></a>
</p>

<p align="center">
  <a href="https://github.com/user-attachments/assets/ef557a6d-d07b-4256-b726-7cc90e041de8"><strong>Watch the 3:54 demo (MP4)</strong></a> · <a href="examples/parcel">Try the sample orders</a>
</p>

Labelize Studio (formerly Labelize Printer) is a desktop label workspace for **Windows, macOS, and Linux**. Create visual designs, open ZPL, EPL, TSPL/TSC, CPCL, and DPL files, preview labels side by side, and save the results as PDF or PNG. A multi-tab workspace keeps each document's edits, preview, and export settings together, with local drafts and session recovery.

The optional **local virtual printer** adds **Labelize Printer** to the system print dialog. It can capture a job as one multipage PDF or one PNG per page while the Studio window is closed. Label processing stays on your computer. Optional software update checks contact GitHub.

Built with **Rust + GPUI**, Studio manages the workspace, designs, printer registration and delivery of local files. The independent [Labelize engine](https://github.com/GOODBOY008/labelize) interprets printer commands, resolves page sizes and copies, reports approximations and renders each label. Its optional network server provides lightweight capture and preview. Studio works without running that server.

Use the same order number as printed text, a Code 128 barcode, and a QR code. Preview a record in Studio, then fill the exported template from your application. [Template guide and integration examples](docs/print-templates.md)

## Screenshots

**Visual designer:** add text, shapes and barcodes, organize layers, and preview the label before exporting.

![Labelize Studio designer with barcode tools, layers, a label canvas, and PDF export options](docs/screenshots/designer.jpg)

**Label-file workspace:** open multiple documents, inspect page thumbnails and dimensions, and choose PDF or PNG output for each tab.

![Labelize Studio previewing a two-page ZPL sample with independent export settings](docs/screenshots/workspace.jpg)

Try the sample labels shown in the macOS screenshots. [Designer showcase](examples/designer-showcase.labelize.json) · [Two-page ZPL example](examples/shipping-demo.zpl) · [Capture details](docs/screenshots/README.md)

## What you can do

| Workflow | Capabilities |
| --- | --- |
| Visual design | Arrange text, shapes, images, and ten barcode types. Adjust dimensions, text layout, rotation, image fit, fills, and layer order. |
| Label files | Open ZPL, EPL, TSPL/TSC, CPCL, and DPL files. Edit supported text files and preview each page. |
| Multi-tab workspace | Keep edits and export settings per tab, preview changes automatically, and recover local drafts after a restart. |
| PDF/PNG export | Save all pages as one PDF or one PNG per page. Vector PDF keeps supported text searchable. |
| Rendering quality | Smooth raster edges with antialiasing or render a vector scene to PNG at 1×–4× scale. |
| Portable designs | Save editable `.labelize.json` designs with embedded images and imported fonts. |
| ZPL design export | Export a fixed layout as a monochrome graphic at 8 or 12 dots/mm. |
| Fillable printer templates | Bind fields to text and barcodes, preview a JSON record in a design or an exported template, and fill native templates for all five printer languages. |
| Virtual printer | Select **Labelize Printer** in another application to capture jobs as PDF or PNG, even with the Studio window closed. |
| Job management | Choose an output folder, inspect results, open saved files, and retry failed jobs. |
| Software updates | Check for stable releases and verify installer downloads. Homebrew installations upgrade through Homebrew. |
| Interface languages | Follow the system language on first launch or choose English or Simplified Chinese in the sidebar. |

## Get started

After installing a release or [building from source](docs/development.md#build-and-run), open **Workspace** and choose a starting point:

- **Create a label:** choose **New design**, add objects, set the label dimensions, and edit properties in the inspector. The app includes a [showcase template](examples/designer-showcase.labelize.json) that demonstrates the expanded designer.
- **Work with printer code:** choose **Open file** to load a label file, switch between **Preview** and **Source**, and inspect its pages.
- **Export the result:** choose PDF or PNG and an output folder in the inspector, then select **Export PDF/PNG**. Check **Jobs** for the saved result.
- **Capture another app's print job:** follow [First system print](#first-system-print) to set up the virtual printer.

Editing and previewing use local files without a print service. A regular export starts a local worker on demand. Once Studio confirms acceptance, you can close the window. The worker finishes queued exports and exits, even if some jobs still need a decision. Only enable the optional system printer to receive jobs from other applications.

## Install

Download an installer and `SHA256SUMS` from [GitHub Releases](https://github.com/GOODBOY008/labelize-studio/releases). The release notes identify the source commit, tested environments, and known limitations.

| Platform target | Package | Validation status |
| --- | --- | --- |
| Windows 11 x64 | NSIS `.exe` | Installation, upgrades, desktop use, and direct RAW ZPL tested in a Windows 11 ARM64 VM using x64 emulation. Native x64 and ZDesigner system printing remain pending. |
| macOS 13+ Apple Silicon | ARM64 `.pkg` | Native system printing tested on a newer macOS host. macOS 13 compatibility remains pending. |
| macOS 13+ Intel | x86_64 `.pkg` | Background processing tested through Rosetta. Intel desktop and macOS 13 acceptance remain pending. |
| Debian 12 / Ubuntu 24.04 x64 | amd64 `.deb` | Installed-package CUPS printing tested in Debian 12 containers. Desktop and Ubuntu acceptance remain pending. |

Windows and macOS installers are unsigned. macOS app bundles use ad-hoc signatures; Developer ID signing and notarization are pending.

On macOS, Homebrew selects the package for your architecture:

```sh
brew install --cask goodboy008/labelize-studio/labelize-studio
```

Upgrading from Labelize Printer? Follow the [migration guide](docs/migration.md) to stop the old background service safely. See the [Homebrew tap](https://github.com/GOODBOY008/homebrew-labelize-studio) for upgrade instructions. For Debian or Ubuntu, use `sudo apt install ./<downloaded-package>.deb` to install the downloaded package with its dependencies.

### Software updates

Open **Settings → Software update** to check for stable releases or turn off automatic checks. Studio checks at startup at most once every 24 hours. You choose when to download and install. If your installation has no update control, upgrade using your usual installer or Homebrew. [Migration guide](docs/migration.md#upgrading-a-studio-workspace-and-print-history)

Direct installations download the matching full installer and verify its size and SHA256 against both `SHA256SUMS` and GitHub's asset digest. Homebrew installations keep using Homebrew. On Linux, a missing DEB handler falls back to the downloaded file and a safely quoted `apt` command.

Before installation, the app retains your workspace drafts, waits for file operations, and requires the print queue to be idle. **Quit and install** pauses printing and hands off to the system installer. Finish or cancel installation, then reopen the app to verify the installed components and restore your workspace. Trial packages remain unsigned. See [Software updates](docs/updates.md) for recovery and release requirements.

The **Labelize engine** section updates parsing, rendering, barcodes and templates independently of Studio. Studio checks for compatible stable engines automatically; choose **Update engine** to download and verify one. Current rendering finishes before the switch, previews refresh automatically, and the previous or bundled engine can be restored. The bundled engine also works offline.

### First system print

1. Open **Labelize Studio** and choose an output folder and format in **Settings → Output defaults**.
2. In **Settings → System printer**, configure the resolution and add the printer. Use the test-output action to confirm that files can be saved.
3. Select **Labelize Printer** in another application's system print dialog and submit a job.
4. Open **Jobs** to check its status and open the result. **Saved** means Studio verified the committed files or you explicitly confirmed an earlier delivery.

Defaults are PDF, the `Labelize` folder under Documents, a 102 × 152 mm label, and 8 dots/mm. Each job gets its own timestamp-and-ID directory containing a single PDF or numbered PNG files. On first launch Studio uses the first supported system language, with English as the fallback. Use the globe above **Settings** to choose English or 简体中文. Studio remembers your choice.

**Windows setup:** Install the official [ZDesigner driver](https://www.zebra.com/us/en/support-downloads/printers/printer-drivers.html) separately, then refresh detection and select the ZDesigner v10 **ZD421 ZPL 203 dpi** or **300 dpi** driver in **System printer**. Match the queue resolution to 8 or 12 dots/mm, respectively. In ZDesigner Driver Settings, set **Status checking → Status check type** to **Disabled**. The app does not emulate hardware status responses. End-to-end ZDesigner acceptance is still outstanding.

**macOS and Linux setup:** The app registers a local IPP queue using its bundled PAPPL adapter. Linux requires CUPS and a desktop PolicyKit agent; the Wayland file picker also needs a working XDG desktop portal. Queue setup requests elevation only when needed. Everyday processing runs as the current user.

## Open and design labels

### Open a label file

In **Workspace**, choose **Open file**, drop one or more files into the workspace, or pass a file path to the desktop executable. Supported extensions are `.zpl`, `.epl`, `.tspl`, `.tsc`, `.cpcl`, `.dpl`, and `.prn`. Known extensions select the language; ambiguous files use content detection. You can override the selection with the language buttons.

Each file opens in its own tab; opening the same path again selects the existing tab. Switch between **Preview** and **Source**, browse page thumbnails, and zoom or fit the label to the canvas. UTF-8 edits automatically refresh the preview after 500 ms of inactivity. A failed preview keeps the last successful image with a visible warning; it cannot replace a newer result. Files containing binary data or control bytes, and files larger than 1 MiB, remain read-only so their original bytes are preserved.

Choose PDF or PNG and an output folder in the right-hand inspector, then use the single **Export PDF/PNG** button. PDF combines all pages; PNG writes one image per page. These choices belong to the current tab and do not change system-queue defaults. Export captures the content and options at the time of submission. Once accepted, the job continues in the background while you edit or close the tab; **Jobs** reports success only after the files are committed.

### Rendering quality

The inspector's **Export → Rendering** controls apply to printer-language files and visual designs:

- **Raster** keeps the existing rendering behavior. **Antialias** retains gray edge pixels in PNG and raster PDF; it is off by default for black-and-white output.
- **Vector** keeps supported text, shapes, and barcode geometry in PDF. Text remains searchable; imported bitmaps and engine fallback content keep their original raster detail.
- With **Vector + PNG**, choose a **1×–4× pixel scale**. PNG is still a bitmap; the scene is rendered at the requested resolution, with matching resolution metadata so the physical label size does not change. Antialias applies to PNG and previews; a PDF viewer handles native vector edges itself.

Each tab restores these options with its draft. Changing them refreshes the preview without marking the source file as edited. **Settings → Output defaults** provides defaults for new tabs and incoming printer-language jobs. System raster jobs retain their original pixels, size, and resolution regardless of these options. Scaled PNG output still obeys the 16 Mi pixel / 32,000-pixel-per-axis limits.

### Create a design

Choose **New design** to start a template. Select an object on the canvas or in the object list, drag it to move, and edit its position and size in millimetres. Property edits update the preview automatically. Duplicate or delete the selected object, and use **Undo** and **Redo** to restore design changes. Each tab keeps its own design history.

The designer supports 15 object types, including text, rectangles, ellipses, lines, images, and ten barcode formats. The inspector offers rotation, text wrapping and alignment, fills and rounded corners, image fitting, barcode parameters, and layer naming, visibility, locking, and order. Drag the bottom-right handle to resize the selected object, or use the arrow keys to move it when the canvas has focus. [Designer guide and sample template](docs/designer.md)

**Save** writes back to the source file, asking for a path only for an untitled document. **Save as** is in the overflow menu. A design is saved as a portable `.labelize.json` template containing its objects, images, and imported font. Reopen the file to continue editing. For Chinese or other text outside the default font's coverage, import a compatible TrueType/OpenType font of up to 32 MiB. Missing glyphs, overflowing text, and undersized barcodes produce errors. Images are composited over white and rendered in monochrome.

Select the target printer's resolution under **Page settings**, choose **ZPL** in the inspector, then click **Export ZPL**. Open the saved `.zpl` from **Jobs** or reopen it in the workspace at the same resolution. The file embeds the design as a monochrome graphic. Keep the `.labelize.json` template to edit individual objects.

To print data from your application, bind a field such as `{{name}}` to text or barcodes in **New design**. Choose **ZPL**, **TSPL/TSC**, **EPL2**, **CPCL** or **DPL** and select **Parameter preview** to enter field values or paste a JSON record. **Export print template…** saves a reusable file that Studio can also reopen for parameter preview. Bundle the resulting file with your application and fill each record using Labelize’s CLI, HTTP API or SDK. The shipping example uses the same order number as text, Code 128 and QR. [Editable shipping label](examples/print-templates/shipping.labelize.json) · [Application integration and language support](docs/print-templates.md)

Opening an existing printer-language file shows its source and preview. The embedded Labelize engine determines which commands are supported. Labelize expands ZPL `^PQ` once. For EPL, TSPL, CPCL and DPL, **One per label** keeps the existing preview and export behavior. Choose **Job copies** under **Page settings** to expand declared quantities. For example, EPL `P2,3` produces six pages. The setting is saved with the document. The command-line equivalent is `submit --declared-copies`. System raster jobs keep their existing copy handling.

Under **Page settings**, choose **Follow job** to use each page's declared width and height. A missing dimension inherits the last declaration in that job or uses the configured default. New EPL files use this mode. At 8 dots/mm, `q384` and `Q256,24` give a 48 × 32 mm label (384 × 256 pixels at 1×). The 24-dot gap stays outside the image. When exporting an EPL template from a design, enter the measured **Label gap (dots)**. Zero selects continuous stock. Its preview uses the configured height and warns before export.

Choose **Fixed paper** for one size throughout the file. Content stays at its original coordinates. Review any clipping or media warnings before exporting. Existing drafts keep their saved paper behavior. A recent path without a draft opens as a new document. These choices never rewrite printer commands.

If the fixed sheet is smaller but the content fits, Studio shows both sizes and exports directly. A clipped or uncertain object needs review. If an entire barcode falls outside the printable area, check the affected pages and counts before choosing **Export with missing barcodes**. The decision covers this export only. The report checks clipping and cannot guarantee that a printed barcode will scan.

In a Studio build with v3 diagnostics, a ZPL PDF417 field that cannot fit its requested rows and columns is flagged on every affected copy. If other visible content remains on each affected page, Studio can show the result. Only **Export with missing barcodes** allows that export. If any affected page would be blank, Studio stops the entire job. Earlier Studio hosts paired with engine 1.16.2 or 1.16.3 reject either case. Check the affected pages and adjust the data or dimensions. For example, change `^B7N,5,2,3,3,Y` to `^B7N,5,2,,,Y` for automatic sizing. Confirm the page count and scan a sample before sending the corrected job.

With version 4 diagnostics, Studio checks the final printed dots when you
preview or export printer commands, including filled templates. If another
mark covers the bars, the review lists each affected page and copy, the
printer element and the affected region. Check the original label and
adjust its layout, or choose **Accept scan risk and export** for this job.
A mark inside a quiet zone or a missing caption calls for ordinary review.
If the batch also contains missing barcodes, confirm both risks together.
Unattended jobs wait for your decision while later jobs continue.

**Jobs → Needs attention** lists paused jobs independently of recent activity. Check the affected pages and dimensions, preview again, then accept the warning for that output or cancel the job. A missing engine requires an update or restoration. A truncated binary field cannot be approved.

| Shortcut | Action |
| --- | --- |
| Cmd/Ctrl+O | Open a label file or template |
| Cmd/Ctrl+N | Create a design |
| Cmd/Ctrl+S / Cmd/Ctrl+Shift+S | Save / Save as |
| Cmd/Ctrl+E | Export the active document |
| Cmd/Ctrl+Z / Cmd/Ctrl+Shift+Z | Undo / redo design changes outside text inputs |
| Arrow / Shift+Arrow | Move the selected object 0.1 / 1 mm with canvas focus |
| Delete / Backspace | Delete the selected unlocked object with canvas focus |
| Cmd/Ctrl+W | Close the active tab |
| Ctrl+Tab / Ctrl+Shift+Tab | Next / previous document |
| Cmd/Ctrl+1 / 2 / 3 | Workspace / Recent files / Jobs |
| Cmd/Ctrl+, | Settings |

Closing an edited tab offers **Save / Discard / Cancel**. Closing the window saves the workspace and leaves accepted output jobs running. On reopening, tabs, raw drafts (including incomplete fields), page selection, zoom, and export options are restored. Drafts autosave locally after one second; they do not overwrite source files or clear the unsaved indicator. If the source changes externally, saving offers a conflict prompt. Missing source files can be located again without losing the draft.

The interface uses a compact sidebar below 1000 logical pixels and an inspector drawer with an overflow toolbar below 700. **Jobs** filters the entire history by state and searches the current page by name or ID. **Recent files** keeps 20 paths. Preview runs in one cancellable child process at a time and is bounded to 128 Mi pixels; exports retain the [job resource limits](docs/architecture.md#resource-limits-and-retention).

### Interrupted exports

Open **Jobs → Needs attention** to see what happened. Studio resumes safe interrupted work with its original settings and engine. If the drive or engine is unavailable, restore it and choose **Resume original job**. **Retry with current engine** starts a new attempt and checks the warnings again.

If a receiving application may already have collected the files, verify the destination and that application's records. Choose **Confirm delivery** only after checking. **Export another copy** can create a duplicate. It records your decision and uses a separate output directory.

## How it works

| Input | Processing | Output |
| --- | --- | --- |
| Label file | Labelize language parser → renderer | Preview, PDF, or PNG |
| Design template | Compose styled objects as raster, or retain text, shapes, and barcode paths in a vector scene | Preview, PDF, or PNG |
| Windows system print job | ZDesigner generates ZPL → local RAW receiver → Labelize | PDF or PNG |
| macOS/Linux system print job | System generates PWG/Apple Raster → PAPPL → raster adapter | PDF or PNG |

The background service snapshots each job's settings, persists the input and status in private local storage, and commits output files before reporting success. System raster pages retain their dimensions and order without being converted to ZPL. LPrint is not a dependency.

See [Architecture](docs/architecture.md) for component responsibilities, task boundaries, recovery, and local communication.

## Development and support

- [Documentation](docs/README.md) covers using, developing, and verifying Studio.
- [Development guide](docs/development.md): build, run, CLI commands, tests, packaging, and troubleshooting.
- [Acceptance record](docs/acceptance.md): automated checks, native desktop evidence, and outstanding platform tests.
- Report reproducible Studio bugs and request features in [GitHub Issues](https://github.com/GOODBOY008/labelize-studio/issues/new/choose). Include the Studio version, OS and architecture, steps to reproduce, and a minimal sample with private data removed when possible.
- Ask for help, discuss ideas, and share label workflows in [Studio Discussions](https://github.com/GOODBOY008/labelize-studio/discussions).
- Report parser or renderer issues you can reproduce with the standalone Labelize CLI, API, or library in the [Labelize engine repository](https://github.com/GOODBOY008/labelize/issues).

The current scope is one user, one computer, and one local queue. Jobs must be self-contained; printer resources are not shared between jobs. Network sharing and multiple-user queues are outside the current scope.

Released under the [MIT license](LICENSE). See [Third-party notices](THIRD_PARTY_NOTICES.md) for bundled dependencies and assets.
