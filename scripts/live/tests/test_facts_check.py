"""Tests of facts-check.sh: python3 scripts/live/tests/test_facts_check.py"""
import pathlib
import subprocess
import tempfile
import unittest

SCRIPT = pathlib.Path(__file__).resolve().parents[1] / "facts-check.sh"
FACTS = SCRIPT.parents[2] / "docs" / "live-facts.md"


class FactsCheck(unittest.TestCase):
    def check(self, rows, section="04.10"):
        with tempfile.TemporaryDirectory() as place:
            facts = pathlib.Path(place, "docs", "live-facts.md")
            facts.parent.mkdir()
            facts.write_text(f"## {section} Recorded run\n" + "\n".join(rows) + "\n")
            done = subprocess.run(["sh", str(SCRIPT), section], cwd=place, capture_output=True, text=True)
        return done.returncode, done.stdout + done.stderr

    ROWS = [f"| R{n} | Question? | How | an answer | 2026-12-30 |" for n in range(1, 15)]

    def test_a_full_table_is_good(self):
        self.assertEqual(self.check(self.ROWS), (0, "14 facts for 04.10\n"))

    def test_a_lost_row_is_red(self):
        for lost in (0, 6, 13):
            code, text = self.check(self.ROWS[:lost] + self.ROWS[lost + 1:])
            self.assertEqual(code, 1, text)
            self.assertIn(f"no row: R{lost + 1}\n", text)

    def test_an_open_fact_and_another_form_of_date_are_red(self):
        for wrong in ("| R7 | Question? | How | open | |", "| R7 | Question? | How | an answer | 30.12.2026 |"):
            code, text = self.check([*self.ROWS[:6], wrong, *self.ROWS[7:]])
            self.assertEqual((code, text), (1, "open: R7\n14 facts for 04.10\n"))

    def test_a_private_value_is_red(self):
        code, text = self.check([*self.ROWS[:-1], self.ROWS[-1].replace("an answer", "a@box.example.org")])
        self.assertEqual(code, 1)
        self.assertIn("private value", text)

    def test_every_section_of_the_real_file_has_all_its_rows(self):
        for section in ("00.1", "00.2", "00.3", "00.4", "00.5", "04.10"):
            done = subprocess.run(["sh", str(SCRIPT), section], cwd=FACTS.parents[1], capture_output=True, text=True)
            self.assertNotIn("no row", done.stdout)
            self.assertIn(f"facts for {section}\n", done.stdout)


if __name__ == "__main__":
    unittest.main()
