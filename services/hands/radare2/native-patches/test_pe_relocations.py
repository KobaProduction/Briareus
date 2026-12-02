"""Native PE relocation and static project loader regressions; no target execution."""

import itertools
import json
import struct
import subprocess
import tempfile
import unittest
from pathlib import Path

HEADER = 0x400
RAW_DATA = 0x600
RAW_RELOCS = 0x800
RAW_IMPORTS = 0xA00
SITES = (0x2020, 0x2040)
ALTERNATE_BASE = 0x10000000


def make_pe(bits: int, preferred: int, *, imports: bool = False) -> bytearray:
    width = bits // 8
    optional_size = 0xE0 if bits == 32 else 0xF0
    machine = 0x14C if bits == 32 else 0x8664
    optional = 0x98
    data = bytearray(0xC00)
    data[:2] = b"MZ"
    struct.pack_into("<I", data, 0x3C, 0x80)
    data[0x80:0x84] = b"PE\0\0"
    struct.pack_into("<HHIIIHH", data, 0x84, machine, 4, 0, 0, 0, optional_size, 0x2022)
    struct.pack_into("<H", data, optional, 0x10B if bits == 32 else 0x20B)
    struct.pack_into("<IIII", data, optional + 4, 0x200, 0x600, 0, 0x1000)
    struct.pack_into("<I", data, optional + 20, 0x1000)
    if bits == 32:
        struct.pack_into("<II", data, optional + 24, 0x2000, preferred)
    else:
        struct.pack_into("<Q", data, optional + 24, preferred)
    struct.pack_into("<II", data, optional + 32, 0x1000, 0x200)
    struct.pack_into("<II", data, optional + 56, 0x5000, HEADER)
    struct.pack_into("<H", data, optional + 68, 10)
    directories = optional + (96 if bits == 32 else 112)
    struct.pack_into("<I", data, directories - 4, 16)
    struct.pack_into("<II", data, directories + 5 * 8, 0x3000, 12)
    if imports:
        struct.pack_into("<II", data, directories + 8, 0x4000, 40)
        struct.pack_into("<II", data, directories + 12 * 8, 0x4060, 2 * width)
    sections = (
        (b".text", 0x1000, HEADER, 0x60000020),
        (b".data", 0x2000, RAW_DATA, 0xC0000040),
        (b".reloc", 0x3000, RAW_RELOCS, 0x42000040),
        (b".idata", 0x4000, RAW_IMPORTS, 0xC0000040),
    )
    for index, (name, rva, offset, flags) in enumerate(sections):
        struct.pack_into(
            "<8sIIIIIIHHI",
            data,
            optional + optional_size + index * 40,
            name,
            0x200,
            rva,
            0x200,
            offset,
            0,
            0,
            0,
            0,
            flags,
        )
    data[HEADER : HEADER + 6] = bytes.fromhex("b807000000c3")
    for site, value in zip(SITES, (preferred + 0x1000, preferred + 0x2040), strict=True):
        offset = RAW_DATA + site - 0x2000
        data[offset : offset + width] = value.to_bytes(width, "little")
    kind = 3 if bits == 32 else 10
    struct.pack_into(
        "<IIHH", data, RAW_RELOCS, 0x2000, 12, (kind << 12) | 0x20, (kind << 12) | 0x40
    )
    if imports:
        struct.pack_into("<IIIII", data, RAW_IMPORTS, 0x4040, 0, 0, 0x4080, 0x4060)
        for offset in (0x40, 0x60):
            data[RAW_IMPORTS + offset : RAW_IMPORTS + offset + width] = (0x4090).to_bytes(
                width, "little"
            )
        data[RAW_IMPORTS + 0x80 : RAW_IMPORTS + 0x8C] = b"fixture.dll\0"
        data[RAW_IMPORTS + 0x92 : RAW_IMPORTS + 0xA4] = b"fixture_transform\0"
    return data


class PeBaseRelocationTests(unittest.TestCase):
    def setUp(self) -> None:
        self.directory = tempfile.TemporaryDirectory(prefix="briareus-pe-loader-")
        self.addCleanup(self.directory.cleanup)
        self.path = Path(self.directory.name) / "probe.exe"

    def run_loader(
        self, data: bytearray, bits: int, mapped: int, *, apply: bool = True
    ) -> tuple[list[dict[str, object]], list[dict[str, object]], list[int], str]:
        self.path.write_bytes(data)
        width = bits // 8
        commands = ["irj", "iij", *[f"p8 {width} @ {mapped + site:#x}" for site in SITES], "q"]
        result = subprocess.run(
            [
                "r2",
                "-q0",
                "-N",
                "-B",
                hex(mapped),
                "-e",
                "scr.color=0",
                "-e",
                "bin.cache=false",
                "-e",
                f"bin.relocs.apply={'true' if apply else 'false'}",
                str(self.path),
            ],
            input=("\n".join(commands) + "\n").encode(),
            capture_output=True,
            timeout=30,
            check=True,
        )
        self.assertEqual(self.path.read_bytes(), data, "source PE changed")
        frames = result.stdout.split(b"\0")
        self.assertEqual(frames[0], b"")
        self.assertFalse(any(frames[5:]), result.stdout[-200:])
        return (
            json.loads(frames[1]),
            json.loads(frames[2]),
            [int.from_bytes(bytes.fromhex(f.decode().strip()), "little") for f in frames[3:5]],
            result.stderr.decode(errors="replace"),
        )

    def test_inventory_overlay_and_imports(self) -> None:
        for bits, preferred, with_imports in itertools.product(
            (32, 64), (0, 0x400000), (False, True)
        ):
            with self.subTest(bits=bits, preferred=preferred, imports=with_imports):
                data = make_pe(bits, preferred, imports=with_imports)
                for mapped in (preferred or 0x10000, ALTERNATE_BASE):
                    self.check_mapping(data, bits, preferred, mapped, with_imports)

    def check_mapping(
        self, data: bytearray, bits: int, preferred: int, mapped: int, with_imports: bool
    ) -> None:
        raw, raw_imports, unpatched, _ = self.run_loader(data, bits, mapped, apply=False)
        patched, imports, values, diagnostic = self.run_loader(data, bits, mapped)
        self.assertEqual(raw, patched)
        self.assertEqual(raw_imports, imports)
        self.assertEqual(len(imports), int(with_imports))
        self.assertEqual(len(patched), 2 + int(with_imports))
        base_sites = {x["vaddr"] for x in patched if not x.get("name")}
        self.assertEqual(base_sites, {mapped + site for site in SITES})
        self.assertEqual(unpatched, [preferred + 0x1000, preferred + 0x2040])
        self.assertEqual(values, [mapped + 0x1000, mapped + 0x2040])
        self.assertNotIn("PE base relocation", diagnostic)

    def test_invalid_directory_is_not_partially_applied(self) -> None:
        for bits in (32, 64):
            preferred = 0x400000
            kind = 3 if bits == 32 else 10
            cases = (
                ("short_block", RAW_RELOCS + 4, "<I", 7),
                ("unsupported_type", RAW_RELOCS + 10, "<H", 0x1040),
                ("overlap", RAW_RELOCS + 10, "<H", (kind << 12) | 0x22),
                ("outside_raw", RAW_RELOCS + 10, "<H", (kind << 12) | 0x900),
            )
            for name, offset, fmt, value in cases:
                with self.subTest(bits=bits, case=name):
                    data = make_pe(bits, preferred)
                    struct.pack_into(fmt, data, offset, value)
                    rows, imports, values, diagnostic = self.run_loader(data, bits, ALTERNATE_BASE)
                    self.assertEqual(rows, [])
                    self.assertEqual(imports, [])
                    self.assertEqual(values, [preferred + 0x1000, preferred + 0x2040])
                    self.assertIn("PE base relocation", diagnostic)


class NativeProjectRoundtripTests(unittest.TestCase):
    def run_commands(
        self, commands: list[str], *args: str, apply: bool = True
    ) -> tuple[list[str], str]:
        result = subprocess.run(
            [
                "r2",
                "-q0",
                "-N",
                "-e",
                "scr.color=0",
                "-e",
                "bin.cache=false",
                "-e",
                f"bin.relocs.apply={str(apply).lower()}",
                *args,
            ],
            input=("\n".join([*commands, "q"]) + "\n").encode(),
            capture_output=True,
            timeout=30,
            check=True,
        )
        frames = result.stdout.split(b"\0")
        self.assertEqual(frames[0], b"")
        self.assertFalse(any(frames[len(commands) + 1 :]))
        self.assertGreaterEqual(len(frames), len(commands) + 1)
        return (
            [frame.decode().strip() for frame in frames[1 : len(commands) + 1]],
            result.stderr.decode(errors="replace"),
        )

    @staticmethod
    def normalized(rows: str) -> list[dict[str, object]]:
        return [
            {key: value for key, value in row.items() if key not in ("fd", "iofd", "bfid", "map")}
            for row in json.loads(rows)
        ]

    def test_multi_pe_projects(self) -> None:
        for bits, same, patched in itertools.product((32, 64), (False, True), (False, True)):
            with (
                self.subTest(bits=bits, same_file=same, second_patched=patched),
                tempfile.TemporaryDirectory(prefix="briareus-native-prj-") as directory,
            ):
                self.check_roundtrip(Path(directory), bits, same, patched)

    def check_roundtrip(self, root: Path, bits: int, same: bool, patched: bool) -> None:
        a = root / "a.exe"
        b = a if same else root / "b.exe"
        project = root / "pair.prj"
        data_a = make_pe(bits, 0x400000)
        data_b = bytearray(data_a)
        data_b[HEADER + 1] = 12
        a.write_bytes(data_a)
        if not same:
            b.write_bytes(data_b)
        prep = [
            f"e bin.relocs.apply={str(patched).lower()}",
            f"o {b} 0x20000000",
            "af @ 0x10001000",
            "af @ 0x20001000",
            "afn probe_a @ 0x10001000",
            "afn probe_b @ 0x20001000",
            "CC confirmed_a @ 0x10001000",
            "CC confirmed_b @ 0x20001000",
            "axd 0x20002080 0x10002080",
        ]
        width = bits // 8
        query = [
            "obj",
            "omj",
            "aflj",
            "s 0x10001000",
            "afbj~{[0].instrs}",
            "s 0x20001000",
            "afbj~{[0].instrs}",
            *[
                f"p8 {width} @ {base + site:#x}"
                for base in (0x10000000, 0x20000000)
                for site in SITES
            ],
            "CC. @ 0x10001000",
            "CC. @ 0x20001000",
            "axf @ 0x10002080",
        ]
        saved, diagnostic = self.run_commands(
            [*prep, *query, f"prj save {project}"],
            "-B",
            "0x10000000",
            str(a),
        )
        self.assertNotIn("Cannot capture", diagnostic)
        before = saved[len(prep) : len(prep) + len(query)]
        reopened, diagnostic = self.run_commands(
            [f"prj open {project}", *query],
            "-",
            apply=False,
        )
        self.assertNotIn("Cannot restore", diagnostic)
        after = reopened[1:]
        objects = json.loads(after[0])
        self.assertEqual(len(objects), 2)
        self.assertEqual(len({obj["iofd"] for obj in objects}), 2)
        self.assertEqual(self.normalized(before[0]), self.normalized(after[0]))
        self.assertEqual(self.normalized(before[1]), self.normalized(after[1]))
        self.assertEqual(before[2:], after[2:])
        self.assertEqual(json.loads(after[4]), [0x10001000, 0x10001005])
        self.assertEqual(json.loads(after[6]), [0x20001000, 0x20001005])
        expected = [0x10001000, 0x10002040]
        base_b = 0x20000000 if patched else 0x400000
        expected.extend((base_b + 0x1000, base_b + 0x2040))
        self.assertEqual(
            [int.from_bytes(bytes.fromhex(value), "little") for value in after[7:11]],
            expected,
        )
        self.assertIn("confirmed_a", after[11])
        self.assertIn("confirmed_b", after[12])
        self.assertIn("0x20002080", after[13])
        self.assertEqual(a.read_bytes(), data_a)
        self.assertEqual(b.read_bytes(), data_a if same else data_b)

    def test_elf_projects(self) -> None:
        with tempfile.TemporaryDirectory(prefix="briareus-native-elf-") as directory:
            root = Path(directory)
            source = root / "probe.c"
            source.write_text("int data = 7; int main(void) { return data; }\n")
            profiles = (
                ("exec", ["-no-pie"]),
                ("pie", ["-pie", "-fPIE"]),
                ("shared", ["-shared", "-fPIC"]),
            )
            for profile, flags in profiles:
                binary = root / f"{profile}.elf"
                subprocess.run(
                    ["cc", "-O0", *flags, "-o", str(binary), str(source)],
                    check=True,
                    timeout=30,
                )
                for patched in (False, True):
                    with self.subTest(profile=profile, patched=patched):
                        self.check_elf_roundtrip(root, binary, patched)
            a = root / "pie.elf"
            b = root / "second.elf"
            source.write_text("int data = 12; int main(void) { return data; }\n")
            subprocess.run(
                ["cc", "-O0", "-pie", "-fPIE", "-o", str(b), str(source)],
                check=True,
                timeout=30,
            )
            for second in (a, b):
                with self.subTest(second=second.name):
                    self.check_elf_roundtrip(root, a, True, second)

    def check_elf_roundtrip(
        self, root: Path, binary: Path, patched: bool, second: Path | None = None
    ) -> None:
        project = root / "elf.prj"
        binaries = [(binary, 0x10000000)]
        if second is not None:
            binaries.append((second, 0x20000000))
        sources = {path: path.read_bytes() for path, _ in binaries}
        sites = []
        for path, base in binaries:
            frames, _ = self.run_commands(["irj"], "-B", hex(base), str(path), apply=patched)
            sites.extend(row["vaddr"] for row in json.loads(frames[0]) if row["vaddr"])
        self.assertTrue(sites)
        prep = [f"o {second} 0x20000000"] if second is not None else []
        prep.append("aaa")
        queries = [
            "obj",
            "omj",
            "aflj",
            *[f"p8 8 @ {address:#x}" for address in sites],
            "irj",
        ]
        frames, diagnostic = self.run_commands(
            [*prep, *queries, f"prj save {project}"],
            "-B",
            "0x10000000",
            str(binary),
            apply=patched,
        )
        self.assertNotIn("Cannot capture", diagnostic)
        before = frames[len(prep) : -1]
        frames, diagnostic = self.run_commands(
            [f"prj open {project}", *queries],
            "-",
            apply=False,
        )
        self.assertNotIn("Cannot restore", diagnostic)
        self.assertNotIn("preflight failed", diagnostic)
        after = frames[1:]
        self.assertEqual(len(json.loads(after[0])), len(binaries))
        self.assertEqual(self.normalized(before[0]), self.normalized(after[0]))
        self.assertEqual(self.normalized(before[1]), self.normalized(after[1]))
        self.assertEqual(before[2:], after[2:])
        if second is not None:
            got = [row for row in json.loads(after[1]) if row["name"] == ".got.r2"]
            self.assertEqual(len(got), 2)
            self.assertEqual(len({row["from"] for row in got}), 2)
        for path, data in sources.items():
            self.assertEqual(path.read_bytes(), data)

    def test_reject_invalid_project_preserves_session(self) -> None:
        for failure in ("changed", "missing", "truncated", "duplicate", "uri"):
            with (
                self.subTest(failure=failure),
                tempfile.TemporaryDirectory(prefix="briareus-native-prj-") as directory,
            ):
                self.check_failed_open(Path(directory), failure)

    def invalid_project(self, project: Path, binary: Path, data: bytearray, failure: str) -> Path:
        previous = project.read_bytes()
        candidate = project
        if failure == "changed":
            data[HEADER + 1] = 12
            binary.write_bytes(data)
        elif failure == "missing":
            binary.unlink()
        else:
            candidate = project.with_name("invalid.prj")
            if failure == "truncated":
                candidate.write_bytes(previous + b"\x01")
            elif failure == "duplicate":
                at = 8
                while at < len(previous):
                    size, kind = struct.unpack_from("<II", previous, at)
                    if kind == 0:  # Maps
                        break
                    at += size
                self.assertLess(at, len(previous))
                candidate.write_bytes(previous + previous[at : at + size])
            else:
                uri = str(binary).encode()
                self.assertIn(uri + b"\x00", previous)
                invalid_uri = b"invalid://" + b"a" * (len(uri) - len(b"invalid://"))
                candidate.write_bytes(previous.replace(uri + b"\x00", invalid_uri + b"\x00"))
        return candidate

    def check_failed_open(self, root: Path, failure: str) -> None:
        binary = root / "a.exe"
        project = root / "saved.prj"
        data = make_pe(64, 0x400000)
        binary.write_bytes(data)
        self.run_commands(
            ["af @ 0x10001000", "afn saved_name @ 0x10001000", f"prj save {project}"],
            "-B",
            "0x10000000",
            str(binary),
        )
        previous = project.read_bytes()
        candidate = self.invalid_project(project, binary, data, failure)
        prep = ["af @ 0x7000", "afn current_session @ 0x7000", "CC retained @ 0x7000"]
        queries = ["omj", "aflj", "p8 6 @ 0x7000", "CC. @ 0x7000"]
        frames, diagnostic = self.run_commands(
            [*prep, *queries, f"prj open {candidate}", *queries],
            "-a",
            "x86",
            "-b",
            "64",
            "-m",
            "0x7000",
            "hex://b807000000c3",
            apply=False,
        )
        self.assertIn("Project preflight failed; current session retained", diagnostic)
        if failure == "changed":
            self.assertIn("Project binary contents changed", diagnostic)
        elif failure == "missing":
            self.assertIn("Missing project map file", diagnostic)
        elif failure == "uri":
            self.assertIn("Disallowed project map URI handler", diagnostic)
        before = frames[len(prep) : len(prep) + len(queries)]
        after = frames[len(prep) + len(queries) + 1 :]
        self.assertEqual(before, after)
        self.assertIn("current_session", after[1])
        self.assertNotIn("saved_name", after[1])
        self.assertEqual(project.read_bytes(), previous)


if __name__ == "__main__":
    unittest.main()
