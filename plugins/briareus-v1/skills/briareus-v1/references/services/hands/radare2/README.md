# Briareus V1 / radare2

Direct native radare2 MCP engine, independently deployed with the shared Server workspace. Analyzer provides the separate proxy surface.

The native engine requires `open_file` before `list_files` and other file-dependent
operations. Its `-32611` rejection on `list_files` is a caller-state warning,
not a process failure. Other engine/transport failures remain errors.

## Native C decompiler

The engine image builds r2ghidra 6.2.6 from source against the exact installed
radare2 headers/libraries (6.2.6, ABI 176). Its native Ghidra C++ decompiler
and SLEIGH compiler do not require Java, a Ghidra installation or the separate
Analyzer-G/Ghidra MCP service. System-wide plugin installation is independent
of the runtime user's home directory.

The owner Dockerfile pins radare2, r2mcp, r2ghidra, ghidra-native 0.7.2 and
zlib 1.3.1 to exact commits. The upstream native patch stack is applied by its
owned build; the upstream default processor set is compiled. License texts
(LGPL-3.0-only for r2ghidra, Apache-2.0 for ghidra-native and the zlib license)
and source revisions are installed under `/usr/local/share/licenses/r2ghidra`.
The corresponding source and build instructions remain available at the
pinned upstream repositories and this owner Dockerfile.

The existing tool catalog and arguments are unchanged. After opening and
analyzing a file, call `list_decompilers`, then `use_decompiler(name="ghidra")`
and `decompile_function(address=...)`. The upstream default remains `pdc`;
select the native backend explicitly for C decompilation. Backend selection
must be confirmed before treating the returned text as native decompiler
output. No automatic substitution of pdc for a failed native decompilation
is introduced.

A backend restart replaces the engine process and its transient selected-file
state. Do not restart the engine while another authorized analysis session
requires that state. Validate the installed plugin and actual decompilation
independently of container health; a listed backend alone is not functional
acceptance. Decompilation is not Ghidra project migration or proof of
semantic equivalence for all processor models.
