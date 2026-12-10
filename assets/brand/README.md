# Briareus brand assets

All 14 MCP icons retain the **complete original Briareus frame** from
`base/frame.svg`: four corner heads and eighteen hands, with their original
vector paths and approved copper `#E87516` and dark `#0A1928` colors.
Only the frame *viewport* is fitted tightly to the 256×256 canvas; the vector
geometry is never replaced, clipped or simplified. The background is opaque.
The inner service slot is larger than in the old layout, without covering the
frame. Server has a cobalt/blue/cyan palette; Skills Manager has a separate
gold/green/coral palette. The central symbols remain distinct at small sizes.

- `base/`: four SVGs in one folder: main logo and frame in copper and monochrome (`*-marble.svg`). No PNGs or subfolders.
- `sources/`: service source SVGs; no duplicate frame source.
- `services/`: finished framed service icons, SVG + upload PNG.
- `build.json`: source paths, frame slot, service scales and PNG size limit.

For user-facing names, descriptions and downloads, see the
[MCP connection guide](../../docs/mcp-connections.md).

## Rebuild

From the repository root, install the renderer once:

```sh
npm ci --prefix scripts/brand
```

Then regenerate all service SVGs and all service upload PNGs:

```sh
cargo run --locked --manifest-path scripts/brand-native/Cargo.toml -- build
```

Requires Rust 1.95 and Node.js 20.9+ for the pinned Sharp renderer. Each PNG
is **exactly 256 × 256 pixels**, fully opaque, and at most **10,000 bytes**.
The native builder uses the untouched original frame with a configured tight
`viewBox`. Sharp first tries lossless RGB and otherwise preserves the service
symbol colors by quantizing only the copper/navy antialiasing of the outer
frame, searching from eight down to three tone levels before accepting a
lower-color whole-image fallback. Resolution never drops below 256 px and
image content is not cropped. An output that cannot meet the budget fails.
Actual dimensions and byte counts are printed; no manifests, archives or
intermediate SVGs are written. Source margins and SigNoz's unwanted black
tile and shadows are removed in memory; the original eye paths use the original orange gradient over transparency. The source SVG is unchanged.

To add a service, put its SVG in `sources/` and add an entry to `services`
in `build.json`:

```json
"my-mcp": { "source": "sources/my-mcp.svg", "scale": 1.0 }
```

Rerun the build after changing a service source, its frame viewport or `base/frame.svg`.
Use `currentColor: true` for a generic monochrome source; optional `viewBox`
trims transparent margins. PNG budget and palette options are configurable; the ChatGPT size is fixed to 256.
The Briareus main mark and the complete decorative frame remain unchanged in `base/`;
there is no secondary compact frame.
Generated files are ready for manual upload; the builder does not deploy them.

The optional `cargo run --locked --manifest-path scripts/brand-native/Cargo.toml -- palettes` command rebuilds the copper base SVGs from `base/*-marble.svg`. If master geometry changes, update the native Rust contour definitions in `scripts/brand-native` before using that command.

## Source attribution

`provenance.json` is the single source record for all service SVGs: URLs, hashes
and transformations. Ghidra uses the original vector by Ryan Kurtz published
in the upstream Ghidra discussion, with Apache-2.0 attribution retained in
`LICENSES.txt`. Sources are necessary to regenerate combined icons after a
frame change. Analyzer-G combines the original Ghidra SVG with a repository-authored program-analysis badge (code brackets and a directional arrow). Server and Skills Manager use repository-authored vectors. Skills Manager combines an open instruction book with a branching workflow symbol. The optional `overlay` service setting combines source SVGs in memory; no intermediate SVG is written.

The build also copies the approved main SVG to the control-panel UI public directory
(`frontendLogo` in `build.json`). The web app uses this SVG for its brand mark. The builder also exports a
trimmed SVG for the browser tab (`frontendFavicon`); Vite fingerprints its URL
so updated artwork gets a new cache key, including under `/admin/`.

The builder also exports all finished service SVGs to the self-contained UI
source tree (`frontendServices` in `build.json`). These are byte-identical
generated copies, not a second artwork owner. Refresh or verify them without
the PNG renderer using `cargo run --locked --manifest-path scripts/brand-native/Cargo.toml -- frontend` or
`cargo run --locked --manifest-path scripts/brand-native/Cargo.toml -- frontend --check`. The UI uses Vite-fingerprinted
URLs and keeps unknown discovered providers usable with a generic icon.

radare2 uses its upstream emblem; Analyzer-R adds the repository program-analysis badge. Its finished icon files are named `analysis-r.svg` and `analysis-r.png`. Serena uses the portrait from its upstream vector logo. The builder crops wordmarks in memory; source vectors and attribution are retained.
