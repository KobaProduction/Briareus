"""Preserve native memory access widths and consistent variable imports."""

from __future__ import annotations

import json
import subprocess
import tempfile
import unittest
import xml.etree.ElementTree as ET
from pathlib import Path

import test_pe_relocations as pe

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


class StackVariableImportTests(unittest.TestCase):
    # LEA of a local buffer, 17 byte stores, and a call reading its second byte.
    # The initial LEA produces a default dword local overlapping later byte locals.
    CODE = (
        "5589e583ec148d45ec50c645ec01c645ed02c645ee03c645ef04"
        "c645f005c645f106c645f207c645f308c645f409c645f50a"
        "c645f60bc645f70cc645f80dc645f90ec645fa0fc645fb10"
        "c645fc11e80500000083c404c9c38b4424040fb64001c3"
    )

    def check_stack_import(self, *, named: bool) -> None:
        prep = ["af", "af @ 0x1058"]
        if named:
            prep += ["afvn selected_byte var_13h", "afvt selected_byte uint8_t"]
        frames = native_frames(
            self.CODE,
            [
                *prep,
                "afvj",
                "e r2ghidra.verbose=true",
                "pdgj",
                "pdgd",
                "afvj",
            ],
        )
        self.assertEqual(frames[-5], frames[-1])
        variables = {var["name"]: var for var in json.loads(frames[-1])["bp"]}
        self.assertEqual(variables["var_14h"]["type"], "int32_t")
        byte_name = "selected_byte" if named else "var_13h"
        self.assertEqual(variables[byte_name]["type"], "uint8_t" if named else "int8_t")
        c = json.loads(frames[-3])["code"]
        self.assertIn("return;", c)
        self.assertIn("fcn.00001058(&", c)
        self.assertIn("var_4h = 0x11;", c)
        skipped = "var_14h" if named else "var_13h"
        self.assertIn(f"Not importing overlapping variable {skipped}", c)
        # Native save_state exposes the actual symbol maps, not just C formatting.
        root = ET.fromstring(frames[-2])
        symbols = {
            node.attrib["name"]: node.attrib
            for node in root.findall(".//localdb/scope/symbollist/mapsym/symbol")
        }
        self.assertNotIn(skipped, symbols)
        retained = byte_name if named else "var_14h"
        self.assertEqual(symbols[retained]["typelock"], "true")
        if named:
            self.assertIn("selected_byte = 2;", c)
        else:
            self.assertIn("var_14h._1_1_ = 2;", c)

    def test_conflicting_automatic_locals(self) -> None:
        self.check_stack_import(named=False)

    def test_named_local_has_priority(self) -> None:
        self.check_stack_import(named=True)


class NarrowStackAliasTests(unittest.TestCase):
    # push ecx reserves a word. The high byte is initialized, passed by
    # address to a helper that increments it, then read as the return value.
    CODE = "5589e5518a45088845ff8d45ff50e80900000083c4040fb645ffc9c38b442404fe00c3"

    def test_narrow_stack_hint_does_not_lock_extent(self) -> None:
        prep = [
            "af",
            "af @ 0x101c",
            "afn byte_helper @ 0x101c",
            "'afs void byte_helper(uint8_t *p) @ 0x101c",
            "afn probe",
            "'afs uint32_t probe(uint8_t input)",
        ]
        frames = native_frames(self.CODE, [*prep, "afvj", "pdgj", "pdgx", "pdgd", "afvj"])
        self.assertEqual(frames[-5], frames[-1])
        variables = {var["name"]: var for var in json.loads(frames[-1])["bp"]}
        self.assertEqual(variables["var_1h"]["type"], "int8_t")
        c = json.loads(frames[-4])["code"]
        self.assertIn("var_1h = input;", c)
        self.assertIn("byte_helper(&var_1h);", c)
        self.assertIn("return (uint32_t)var_1h;", c)
        root = ET.fromstring(frames[-2])
        symbols = {
            node.attrib["name"]: node.attrib
            for node in root.findall(".//localdb/scope/symbollist/mapsym/symbol")
        }
        self.assertEqual(symbols["input"]["typelock"], "true")
        self.assertEqual(symbols["var_1h"]["namelock"], "true")
        self.assertNotEqual(symbols["var_1h"].get("typelock"), "true")
        # Confirm actual P-code writes and reads use the same byte of the stack.
        graph = ET.fromstring(frames[-3])
        nodes = {node.attrib["ref"]: node.attrib for node in graph.findall(".//varnodes/addr")}
        stack_sites = {}
        for op in graph.findall(".//op"):
            seq = op.find("seqnum")
            if seq is None:
                continue
            address = int(seq.attrib["offset"], 16)
            if address not in (0x1007, 0x1016):
                continue
            for ref in op.findall("addr"):
                node = nodes[ref.attrib["ref"]]
                if node["space"] == "stack" and node["offset"] == "0xfffffffb":
                    stack_sites[address] = node["size"]
        self.assertEqual(stack_sites, {0x1007: "1", 0x1016: "1"})


class CompilerProfileTests(unittest.TestCase):
    def test_auto_compiler_survives_pe_project_restore(self) -> None:
        for bits in (32, 64):
            with (
                self.subTest(bits=bits),
                tempfile.TemporaryDirectory(prefix="briareus-compiler-profile-") as directory,
            ):
                self.check_profile(Path(directory), bits)

    def check_profile(self, root: Path, bits: int) -> None:
        native = pe.NativeProjectRoundtripTests()
        binary = root / "probe.exe"
        project = root / "probe.prj"
        explicit = root / "explicit.prj"
        data = pe.make_pe(bits, 0x400000)
        binary.write_bytes(data)
        query = ["e r2ghidra.compiler", "pdgss"]
        auto = ["default", f"x86:LE:{bits}:default:windows"]
        gcc = ["gcc", f"x86:LE:{bits}:default:gcc"]
        before, _ = native.run_commands(
            [*query, f"prj save {project}"],
            "-B",
            "0x10000000",
            str(binary),
        )
        self.assertEqual(before[:2], auto)
        after, diagnostic = native.run_commands(
            [
                f"prj open {project}",
                *query,
                "e r2ghidra.compiler=gcc",
                *query,
                f"prj save {explicit}",
                "e r2ghidra.compiler=default",
                *query,
            ],
            "-",
            apply=False,
        )
        self.assertNotIn("Cannot restore", diagnostic)
        self.assertEqual(after[1:3], auto)
        self.assertEqual(after[4:6], gcc)
        self.assertEqual(after[8:10], auto)
        after, diagnostic = native.run_commands(
            [f"prj open {explicit}", *query],
            "-",
            apply=False,
        )
        self.assertNotIn("Cannot restore", diagnostic)
        self.assertEqual(after[1:], gcc)
        self.assertEqual(binary.read_bytes(), data)


if __name__ == "__main__":
    unittest.main()
