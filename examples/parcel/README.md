# From order to label

[Watch the walkthrough (MP4)](https://github.com/user-attachments/assets/ef557a6d-d07b-4256-b726-7cc90e041de8) · [Get Labelize Studio](https://github.com/GOODBOY008/labelize-studio/releases) · [Install the Labelize CLI](https://github.com/GOODBOY008/labelize#-quick-start)

Use two sample orders to check that the printed number, Code 128 and QR code agree. The example uses Labelize Studio 0.7.0 and Labelize 1.16.8 at **100 × 60 mm, 8 dots/mm**. All names and orders are fictional.

| Record | Product | Expected text and both scan results |
| --- | --- | --- |
| [1042.json](1042.json) | Thermal labels | `1042` |
| [1043.json](1043.json) | Printer ribbon | `1043` |

Download subtitles for the video in [English](Labelize-demo.en.srt) or [Simplified Chinese](Labelize-demo.zh-Hans.srt).

## Open a label

- **Already using ZPL?** Open [quick.zpl](quick.zpl) in Studio or in the [Playground](https://labelize.764629910.workers.dev/playground/). Use the dimensions above. This short, hand-written example draws order 1043 directly, with printer text for the fixed captions.
- **Editing the design?** Open [parcel.labelize.json](parcel.labelize.json) in Studio. Select the barcode to see `{{order_no}}`. The heading and QR code use the same field. Open **Parameter preview** and replace the record with the contents of `1043.json`.
- **Integrating an app?** Choose **ZPL** and **Export print template…** in the design. The [exported template](parcel.tpl.zpl) is included so you can start with the CLI. Static artwork is embedded. Keep the editable design for layout changes and for reviewing new records against the original objects.

## Fill the template and preview the printer bytes

Run these commands in this directory. Keep identifiers as JSON strings to preserve leading zeros.

```sh
labelize template fill parcel.tpl.zpl --data 1042.json -o 1042.zpl
labelize template fill parcel.tpl.zpl --data 1043.json -o 1043.zpl
labelize convert 1043.zpl --width 100 --height 60 --no-antialias -o 1043.png
```

The PNG should be **800 × 480 pixels**. Both symbols should decode to `1043`. To combine the two complete ZPL jobs in order, use a shell with `cat` and a Labelize build with vector output.

```sh
cat 1042.zpl 1043.zpl > orders.zpl
labelize convert orders.zpl --width 100 --height 60 --mode vector --all-pages -t pdf -o orders.pdf
```

Open `orders.zpl` in Studio. **Follow job** uses the declared width. Select **Fixed paper** and set the width to 110 mm to see the extra space without stretching the artwork.

## Reproduce the warning

Make a copy of `1043.zpl`. Insert the following field on its own line immediately before `^XZ`. The rectangle covers part of the Code 128 symbol.

```text
^FO171,296^GB46,136,46,B,0^FS
```

Open the copy in Studio and try exporting it. Choose **Cancel**, remove that field in **Source**, and check the preview again. Export the corrected PDF and scan both symbols. Test a physical label on the intended printer and stock before shipping.

## Capture a job on this computer

For a local test, start a Labelize build with the `serve` feature in another terminal. Choose an unused port if 9100 already belongs to a printer.

```sh
labelize serve --host 127.0.0.1 --port 8080 --printer-port 9100 --printer-width 100 --printer-height 60
```

Open `http://127.0.0.1:8080/printer`. Send the printer bytes from the first terminal, using the same port.

```sh
python3 -c "import socket, pathlib; s = socket.create_connection(('127.0.0.1', 9100)); s.sendall(pathlib.Path('1043.zpl').read_bytes()); s.close()"
```

The server keeps temporary previews. Stop it with Ctrl+C after the test. For local file delivery, Studio has its own job history and optional system print queue. Raster pages from a system print dialog arrive as pixels, so check the resulting file separately.

For [HTTP, Rust and other printer languages](../../docs/print-templates.md), use this design's 100 × 60 mm dimensions when adapting the separate shipping examples. [WebAssembly usage](https://github.com/GOODBOY008/labelize/blob/v1.16.8/wasm/npm/README.md) · [Image to code](https://github.com/GOODBOY008/labelize/blob/v1.16.8/docs/PLAYGROUND.md)
