"""Native loader regression with synthetic PE images; no target execution."""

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


if __name__ == "__main__":
    unittest.main()
