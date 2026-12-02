"""Preserve actual x86 memory access widths in native C and P-code."""

from __future__ import annotations

import subprocess
import unittest
import xml.etree.ElementTree as ET

BASE = 0x1000

# cdecl prologue, pointer argument, dispatch on width (1/2/otherwise 4).
READ = "5589e58b4508837d0c01740a837d0c0274098b00c9c30fb600c9c30fb700c9c3"
WRITE = "5589e58b4508837d0c01740d837d0c02740e8b4d108908c9c38a4d108808c9c3668b4d10668908c9c3"


def native_frames(code: str, commands: list[str]) -> list[str]:
    result = subprocess.run(
        [
            "r2",
            "-q0",
            "-N",
            "-a",
            "x86",
            "-b",
            "32",
            "-m",
            hex(BASE),
            "-e",
            "anal.cc=cdecl",
            "hex://" + code,
        ],
        input=("\n".join([*commands, "q"]) + "\n").encode(),
        capture_output=True,
        timeout=30,
        check=True,
    )
    frames = result.stdout.split(b"\0")
    if len(frames) < len(commands) + 1 or frames[0]:
        raise AssertionError("Invalid native output framing")
    return [frame.decode().strip() for frame in frames[1 : len(commands) + 1]]


def access_widths(xml: str, opcode: str, sites: dict[int, int]) -> dict[int, int]:
    root = ET.fromstring(xml)
    sizes = {
        node.attrib["ref"]: int(node.attrib["size"]) for node in root.findall(".//varnodes/addr")
    }
    result = {}
    for op in root.findall(".//op"):
        seq = op.find("seqnum")
        if op.get("code") != opcode or seq is None:
            continue
        address = int(seq.attrib["offset"], 16)
        if address not in sites:
            continue
        refs = op.findall("addr")
        # LOAD (2): output varnode. STORE (3): last input varnode.
        width = sizes[refs[0 if opcode == "2" else -1].attrib["ref"]]
        if address in result:
            raise AssertionError(f"Duplicate memory operation at {address:#x}")
        result[address] = width
    return result


class ExactMemoryAccessTests(unittest.TestCase):
    def check_function(
        self, code: str, signature: str, opcode: str, expected: dict[int, int]
    ) -> None:
        commands = [
            "af",
            "afn probe",
            f"'afs {signature}",
            "e r2ghidra.casts",
            "pdg",
            "pdgx",
            "e r2ghidra.deadcode=true",
            "pdgx",
        ]
        frames = native_frames(code, commands)
        self.assertEqual(frames[3], "true")
        c = frames[4]
        self.assertRegex(c, r"\*\((?:uint8_t|uchar|int8_t|char) \*\)")
        self.assertRegex(c, r"\*\((?:uint16_t|ushort|int16_t|short) \*\)")
        sites = {BASE + offset: size for offset, size in expected.items()}
        for xml in (frames[5], frames[7]):
            self.assertEqual(access_widths(xml, opcode, sites), sites)

    def test_exact_loads(self) -> None:
        self.check_function(
            READ,
            "uint32_t probe(uint32_t *address, uint32_t width)",
            "2",
            {0x12: 4, 0x16: 1, 0x1B: 2},
        )

    def test_exact_stores(self) -> None:
        self.check_function(
            WRITE,
            "void probe(uint32_t *address, uint32_t width, uint32_t value)",
            "3",
            {0x15: 4, 0x1C: 1, 0x24: 2},
        )


if __name__ == "__main__":
    unittest.main()
