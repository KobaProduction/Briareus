# Briareus V1 / radare2

The radare2 Hand owns the Rust MCP adapter and the runtime lifecycle of the installed engine, independently deployed with the shared Server workspace. The separate radare2 repository owns engine compilation and release. Analyzer-R owns the separate proxy surface.

The native engine requires `open_file` before `list_files` and other file-dependent
operations. Its `-32611` rejection on `list_files` is a caller-state warning,
not a process failure. Other engine/transport failures remain errors.

## Installed decompiler backends

The engine image builds r2ghidra 6.2.6 from source against the exact installed
radare2 headers/libraries (6.2.6, ABI 176). Its native Ghidra C++ decompiler
and SLEIGH compiler do not require Java, a Ghidra installation or the separate
Analyzer-G/Ghidra MCP service. System-wide plugin installation is independent
of the runtime user's home directory.

The released engine also includes r2dec 6.2.0 with QuickJS-NG 0.8.0 statically embedded
in its native plugin. The JavaScript modules are compiled into bytecode at
build time. It does not need Node.js, a browser or another runtime service.

The Hand Dockerfile consumes a checksummed, immutable Linux/amd64 Bookworm
engine bundle published by the separate
[KobaProduction/radare2](https://github.com/KobaProduction/radare2/tree/briareus/dist/briareus-engine)
repository. Its release includes the accepted radare2 6.2.6 ABI, r2mcp,
r2ghidra, r2dec and matching plugin data. The Hand compiles only its own Rust
adapter, with configurable `CARGO_BUILD_JOBS` (default 8). Docker BuildKit
retains owner-scoped Cargo registry and target caches with locked sharing;
the verified engine archive is mounted only during unpacking. Engine and plugin
updates require independent native acceptance and an explicit new release pin.
The installed revision is recorded in the image for diagnosis.

The official `r2pm` source packages for r2mcp, r2ghidra and r2dec still use
the tested package database and source revisions. The build stages those
checkouts in an isolated package cache and uses `R2PM_OFFLINE=1` to prevent
r2pm from updating them. Upstream subproject pins are retained at their
resolved commits. Meson 1.10.0 is a pinned build-only tool.

The pinned database's r2ghidra-sleigh dependency refers to older 6.1.4
processor data. The build adjusts that recipe to compile and install the
matching SLEIGH data with r2ghidra instead. The r2dec recipe builds in
release mode with no wrap downloads. The r2mcp user-install recipe is
used for the existing executables without exposing its extra core plugin.
The temporary package cache is removed after installation. No package
updates occur at service startup.

Linux release binaries for these decompilers require a newer glibc
than the current Bookworm base, so the packages are built against the
installed engine and system libraries rather than changing the base
image. License texts are installed under
`/usr/local/share/licenses/r2ghidra` and `/usr/local/share/licenses/r2dec`;
the package source revisions are recorded in
`/usr/local/share/licenses/radare2-package-revisions.txt`.

The existing tool catalog and arguments are unchanged. Open and analyze a
file, then discover installed backends with `list_decompilers`.

| Selector for `use_decompiler(name=...)` | Registered command | Role |
| --- | --- | --- |
| `ghidra` | `pdg` | Primary C++ high-level decompiler |
| `r2dec` | `pdd` | Alternative JavaScript/QuickJS decompiler |
| `pdc` | `pdc` | Built-in low-level pseudocode (upstream default) |

Confirm that the selection returns `ok`, then use the same
`decompile_function(address=...)` call. Backends can be switched on the
currently open, analyzed file without reopening it. Start pagination again
when changing backend, and explicitly select the intended backend before
decompiling: selection belongs to the shared engine session, not the caller.
Concurrent agents must coordinate selection and calls. An unavailable
selector is rejected; it does not change the previous backend. No automatic
fallback is introduced. Use `ghidra` for the primary high-level view and
`r2dec` for an independent comparison, checking results against machine code.

The maintained native decompiler profile retains type casts and disables
Ghidra-native's `expandload` optimization. Narrow machine-code memory
accesses must not become wider reads merely to match a pointer's type:
this can change observable MMIO behavior. Build-time regression tests
compare actual P-code LOAD/STORE varnode widths at known instruction
addresses (including the dead-code export pass). Inferred scalar stack
argument widths incorporate wider reads of the same slot instead of
depending on discovery order. Previously saved inferred types are not
silently rewritten; validate them against instructions before retyping.

Overlapping variable maps must not enter the native Ghidra scope together,
even when the later type is unlocked. The import prioritizes arguments and
meaningfully named/typed variables before default-shaped scalar stack locals.
Conflicting later mappings are omitted from this decompilation, with a
diagnostic in verbose mode; the original radare2 variables and saved projects
are unchanged. This is a conservative import rule, not aggregate-type
inference or proof that the retained type is semantically correct.

Narrow default-shaped scalar stack locals without comments are imported as
name recommendations rather than locked extents, so the native decompiler
can recover a wider aliased stack slot or a proven byte access. Named,
and non-default typed locals retain priority; commented locals retain
their type lock when imported. The default-shape test is a heuristic; it is not provenance of a user-declared scalar type.
No saved variables are retyped or deleted by decompilation.

The native signature getter uses `?` for an unknown return type and
`afsj` uses JSON null. An explicitly declared `void` stays distinct.
Read-only signature output does not silently persist a guessed return
type, and incomplete signatures are not exported as concrete zignature
type declarations. The existing MCP tool schema is unchanged.

The automatic compiler profile (`r2ghidra.compiler=default`) remains
automatic across project restore. It must not be resolved to a fallback
compiler in the configuration callback. The native PE regression checks
both automatic and explicit compiler selections.

Managed static analysis uses the private, environment-specific
`analysis-state` volume. The runtime user owns its checkpoint directory
(mode 0700); it is not part of the shared Server workspace. Managed
`open_file` accepts regular files inside that workspace, and saves analysis
data by canonical path, SHA-256, requested loader profile and actual mapping.
After switching files or restarting the backend, open the same file with the
same loader parameters to recover saved functions and annotations. Explicit
analysis and supported metadata mutations commit a checkpoint before
acknowledging success. Checkpoint restore does not execute project scripts.
Different file bytes or loader parameters select separate checkpoints.
Non-file IO URIs and live debugger state are not part of managed static
persistence. The native catalog is serialized with one selected
file; independent concurrent logical projects are not yet exposed.

The native `prj save` / `prj open` format also preserves static file-backed
PE and ELF loader profiles, descriptor identities (including repeated opens
of one file), map priorities, applied relocation state and extended function,
block and variable metadata. ELF replay reuses its saved synthetic GOT slots.
The project retains SHA-256 identities, not duplicate source binaries.
Preflight rejects missing or changed sources, malformed record envelopes
and disallowed IO handlers before discarding the active session. This is not
a fully transactional restore of arbitrary loader failures. Legacy projects
remain readable; unsupported container/slice, non-file and live debugger
loader state is not guaranteed by this static round-trip contract.
`prj load` retains its existing metadata-merge semantics. The private
managed checkpoint format and public MCP catalog are unchanged.

A backend restart replaces the engine process and its transient selected-file
state. Coordinate restarts with authorized analysis users; persistence does not preserve the transient selected-file context. Validate the installed plugin and actual decompilation
independently of container health; a listed backend alone is not functional
acceptance. Decompilation is not Ghidra project migration or proof of
semantic equivalence for all processor models.

## Runtime and validation

The Hand uses the Rust private MCP runtime, native audit/discovery and one
persistent stdio r2mcp worker. The worker's state, native checkpoint directory,
UID/GID 1000, package versions and existing public MCP path are preserved.
Known completed caller rejections and completed tool errors retain the worker.
A cancelled or failed dispatched request invalidates the worker; it is reaped
before another starts. Only the exact native verified-checkpoint handoff for
an unexecuted open_file may replay once. Selection is restored after a successful
open, without changing the engine checkpoint format or storing parallel projects.
Analyzer-R continues to own invocation audit for proxied calls.

Run adapter contracts and lints from the owner directory:

```sh
cargo test --locked --features test-fixture
cargo clippy --locked --all-targets --features test-fixture -- -D warnings
cargo build --locked --bin briareus-radare2
```

The runtime executable is `briareus-radare2`; the native worker is `r2mcp`.
The deployed image contains no Python, uv or FastMCP. The optional upstream
r2pipe example is excluded from installation; the runtime contains no Python
source or bytecode under /usr/local. Adapter tests remain Rust. The independent engine release owns the native
loader, decompiler and checkpoint regression runner (15 scenarios), its
build-only toolchain, upstream patches and package recipes. It executes those
contracts under UID/GID 1000 before publishing an archive and SHA-256 checksum.
The Hand build verifies the pinned archive checksum and installed revision;
it never compiles C/C++ engine code, builds native plugins or downloads source
repositories. Its CI validates adapter contracts and the assembled runtime.
No production analysis volume is used by engine or adapter tests.
