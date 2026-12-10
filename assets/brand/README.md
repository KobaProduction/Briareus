# Briareus brand assets

All 14 MCP icons retain the **complete original Briareus frame** from
`base/frame.svg`: four corner heads and eighteen hands, with their original
vector paths and approved copper `#E87516` and dark `#0A1928` colors.
The frame crop is defined once in the canonical SVG `viewBox`, not in an
output-size-specific crop or hardcoded build override. The vector paths of the
ornament are never replaced, clipped or simplified. SVG artwork can be scaled
for other resolutions and exported formats without rewriting its geometry. The original copper ornament
occupies pixels 1..253 horizontally and 6..249 vertically (measured on 256 px PNGs). The background is opaque.
The composed SVG has three explicit paint layers: opaque navy frame background
**below**, centered service symbol and optional analysis badge **in the middle**,
and the original complete copper frame silhouette **above**. This prevents
logos from obscuring corner heads. Coolify is scaled to 90% to leave clearance.
The red Ghidra/Analyzer-G dragon is positioned from its visible nose/back bounds
with equal horizontal margins, and the optional dark outer `cls-28` ring is
omitted from the composition without modifying the upstream source SVG. Server
has a cobalt/blue/cyan palette; Skills Manager has a distinct cream/burgundy
open book. Central symbols remain legible at small sizes.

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
The native builder reads the tightly fitted `viewBox` directly from
`base/frame.svg` (and `base/frame-marble.svg`). There is no separate frame
crop in `build.json` or Rust. Sharp only rasterizes the resulting combined SVG
to produce the ChatGPT PNG upload. It first tries lossless RGB and preserves the service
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

Rerun the build after changing a service source or the frame viewport in
`base/frame-marble.svg` and `base/frame.svg`. Palette regeneration uses the
marble SVG as the source for the bronze SVG and retains that viewport.
Use `currentColor: true` for a generic monochrome source; optional `viewBox`
trims transparent margins. PNG budget and palette options are configurable; the ChatGPT size is fixed to 256.
The Briareus main mark and the complete decorative frame geometry remain
unchanged in `base/`; only the frame SVG viewport is tighter. There is no
secondary compact frame.
Generated files are ready for manual upload; the builder does not deploy them.

The optional `cargo run --locked --manifest-path scripts/brand-native/Cargo.toml -- palettes` command rebuilds the copper base SVGs from `base/*-marble.svg`. If master geometry changes, update the native Rust contour definitions in `scripts/brand-native` before using that command.

## Source attribution

`provenance.json` is the single source record for all service SVGs: URLs, hashes
and transformations. Ghidra uses the original vector by Ryan Kurtz published
in the upstream Ghidra discussion, with Apache-2.0 attribution retained in
`LICENSES.txt`. Sources are necessary to regenerate combined icons after a
frame change. Analyzer-G combines the original Ghidra SVG with a repository-authored program-analysis badge (code brackets and a directional arrow). Server and Skills Manager use repository-authored vectors. The proposed Skills Manager emblem is a straightforward open book with burgundy binding and cream pages, pending operator review. Ghidra and Analyzer-G use a slightly larger source scale with the frame retained; SigNoz uses a widened eye composition. The optional `overlay` service setting combines source SVGs in memory; no intermediate SVG is written.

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
