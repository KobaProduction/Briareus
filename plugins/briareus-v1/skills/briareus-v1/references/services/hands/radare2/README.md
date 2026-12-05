# Briareus V1 / radare2

The radare2 Hand owns the native C/C++ engine and a Rust MCP adapter, independently deployed with the shared Server workspace. Analyzer-R owns the separate proxy surface.

The native engine requires `open_file` before `list_files` and other file-dependent
operations. Its `-32611` rejection on `list_files` is a caller-state warning,
not a process failure. Other engine/transport failures remain errors.

## Installed decompiler backends

The engine image builds r2ghidra 6.2.6 from source against the exact installed
radare2 headers/libraries (6.2.7, ABI 202). The maintained r2ghidra patch
includes upstream commit `a23c34ac6a5d2ae9bb4b48db6fd8c0f8e09d2164`
(function attributes on ABI 183 and newer). Its native Ghidra C++ decompiler
and SLEIGH compiler do not require Java, a Ghidra installation or the separate
Analyzer-G/Ghidra MCP service. System-wide plugin installation is independent
of the runtime user's home directory.

The image also builds r2dec 6.2.0 with QuickJS-NG 0.8.0 statically embedded
in its native plugin. The JavaScript modules are compiled into bytecode at
build time. It does not need Node.js, a browser or another runtime service.

The owner Dockerfile builds the current HEAD of the maintained
[KobaProduction/radare2](https://github.com/KobaProduction/radare2) fork
(`master` branch) directly, without replaying an engine patch or pinning
an engine commit. Docker BuildKit resolves the Git source on each build;
branch updates invalidate its source cache. The actual engine revision is
recorded in the image for diagnosis, not used as a build pin. A fork push
does not by itself trigger deployment of this separate service.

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
source or bytecode under /usr/local. All Briareus-owned
radare2 tests are Rust. The independent build-only crate
`tests/native-engine` runs all 15 PE/ELF, decompiler and checkpoint regression
scenarios against the installed engine. Its executable
`briareus-radare2-engine-contracts` is never installed in the runtime image.
`native-patches` contains only the maintained upstream patches.

Run the engine contracts on a disposable Linux environment with the pinned
engine, both decompiler plugins, r2mcp, cc and GNU timeout installed:

```sh
cargo run --locked --manifest-path tests/native-engine/Cargo.toml -- all
```

The Dockerfile runs the loader suite before plugin installation and the
decompiler/checkpoint suites afterwards, under UID/GID 1000. Upstream Meson
requires Python at build time for r2dec; this third-party build tool is not a
Hand runtime dependency. No production analysis volume is used by these tests.
