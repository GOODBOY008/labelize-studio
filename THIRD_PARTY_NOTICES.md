# Third-party notices

Labelize Studio uses Labelize (MIT AND BSD-3-Clause), GPUI, gpui-component and gpui-component-assets (Apache-2.0),
PAPPL 1.4.12 (Apache-2.0 with LLVM exception), and OpenSSL 3.5.9 (Apache-2.0).
Native vector PDF uses krilla (MIT / Apache-2.0); scene rasterization uses
tiny-skia (BSD-3-Clause). Their dependencies and notices are included by the
same license collection step used for every package.
The desktop interface includes Latin subsets of Instrument Sans (400, 500,
600), Red Hat Display (600) and Red Hat Mono (400). Static TrueType faces
were generated from the Stitch design's variable web fonts using fontTools.
See the [SIL Open Font License 1.1](crates/desktop/fonts/OFL.txt), included
in application packages as `licenses/Studio-fonts-OFL.txt`.

Labelize's Chinese device-font preview uses a GNU Unifont subset.
Its OFL notice is bundled with the Labelize 1.16.8 licenses. [Unifont notice](https://github.com/GOODBOY008/labelize/blob/v1.16.8/licenses/Unifont-OFL.txt)
Native packages link CUPS and operating-system frameworks as system libraries.
The native build patches PAPPL to preserve client raster headers and accept
sRGB input for grayscale conversion. See [the native build script](scripts/build/native.sh).
The legacy xattr 0.2.3 dependency has a Linux/Android libc compatibility patch;
see [the xattr patch notes](vendor/xattr/PATCH.md) (MIT / Apache-2.0).
GPUI 0.2.2 includes application-local patches for X11 visual selection and
Metal image-atlas eviction; see [the GPUI patch notes](vendor/gpui/PATCH.md).

[The license collection script](scripts/package/collect-licenses.py) creates the `licenses/` directory and an index from
the pinned Cargo.lock and locally built sources. All installation packages
include that directory. Labelize's embedded font and asset notices are also
included. ZDesigner is downloaded separately from Zebra, and is not redistributed.
