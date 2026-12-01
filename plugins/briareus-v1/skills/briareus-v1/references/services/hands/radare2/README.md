# Briareus V1 / radare2

Direct native radare2 MCP engine, independently deployed with the shared Server workspace. Analyzer provides the separate proxy surface.

The native engine requires `open_file` before `list_files` and other file-dependent
operations. Its `-32611` rejection on `list_files` is a caller-state warning,
not a process failure. Other engine/transport failures remain errors.

## Installed decompiler backends

The engine image builds r2ghidra 6.2.6 from source against the exact installed
radare2 headers/libraries (6.2.6, ABI 176). Its native Ghidra C++ decompiler
and SLEIGH compiler do not require Java, a Ghidra installation or the separate
Analyzer-G/Ghidra MCP service. System-wide plugin installation is independent
of the runtime user's home directory.

The image also builds r2dec 6.2.0 with QuickJS-NG 0.8.0 statically embedded
in its native plugin. The JavaScript modules are compiled into bytecode at
build time. It does not need Node.js, a browser or another runtime service.

The owner Dockerfile pins radare2, r2mcp, r2ghidra, ghidra-native 0.7.2,
zlib 1.3.1, r2dec and QuickJS-NG to exact commits. The upstream native patch
stack is applied by its owned build; the upstream default SLEIGH processor
set is compiled. Meson 1.10.0 is a commit-pinned build-only tool. License
texts and source revisions are installed under
`/usr/local/share/licenses/r2ghidra` and `/usr/local/share/licenses/r2dec`.
The corresponding source and build instructions remain available at the
pinned upstream repositories and this owner Dockerfile.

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

A backend restart replaces the engine process and its transient selected-file
state. Do not restart the engine while another authorized analysis session
requires that state. Validate the installed plugin and actual decompilation
independently of container health; a listed backend alone is not functional
acceptance. Decompilation is not Ghidra project migration or proof of
semantic equivalence for all processor models.
