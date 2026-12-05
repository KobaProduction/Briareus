from __future__ import annotations

import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from scripts import python_quality_checks as quality_gate


class QualityGateContracts(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.source = self.root / "service.py"
        self.source.write_text("def value() -> int:\n    return 1\n", encoding="utf-8")
        self.enterContext(patch.object(quality_gate, "ROOT", self.root))

    def test_cognitive_rejects_real_nested_production_function(self) -> None:
        lines = ["def complex_function(value: bool) -> int:"]
        lines.extend("    " * depth + "if value:" for depth in range(1, 7))
        lines.extend(["    " * 7 + "return 1", "    return 0"])
        self.source.write_text("\n".join(lines) + "\n", encoding="utf-8")
        with self.assertRaisesRegex(ValueError, r"service.py:1:.*complexity 21 > 15"):
            quality_gate.cognitive([self.source])

    def test_cognitive_allows_simple_production_function(self) -> None:
        quality_gate.cognitive([self.source])
