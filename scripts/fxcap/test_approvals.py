#!/usr/bin/env python3
"""Every difference approved for the newest fx, and one word past it.

An approval must cover the row it was written for and no other: a sweep that
finds one word changed in the same row of the same screen has to fail. So each
approval of `parity-ledger.toml` for the newest pin has here a row of each side
from a capture it approves (`approvals.json`), and each of these changes of
that row must be an unresolved difference again, whatever else is approved.

An approval without a row here fails the test, so a new one brings its own.
"""

import json
import os
import re
import sys
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(os.path.dirname(HERE))
sys.path.insert(0, HERE)

import ledger as ledgermod  # noqa: E402

PIN = "v0.0.21"
# Approved whole, because nothing on the screen is shared: said in its reason.
WHOLE = {"left-out-doctor-areas", "own-command-line-help"}


def changes(text):
    """The row with one word more at its end and at its start, with its last
    letter gone, and with one letter of each of its words another one."""
    yield text + " more"
    yield text[: len(text) - len(text.lstrip())] + "not " + text.lstrip()
    short = text.rstrip()[:-1]
    # A run of one letter (`wwww`, a rule) is as long as its screen is wide.
    if short.strip() and short[-1:] != text.rstrip()[-1:]:
        yield short
    for word in re.finditer(r"[A-Za-z]{3,}", text):
        other = "q" if word[0][-1] != "q" else "z"
        yield text[: word.end() - 1] + other + text[word.end() :]


class Approvals(unittest.TestCase):
    def setUp(self):
        self.led = ledgermod.load(os.path.join(HERE, "parity-ledger.toml"), REPO)
        self.active = ledgermod.active(self.led, PIN)
        with open(os.path.join(HERE, "approvals.json"), encoding="utf-8") as f:
            self.rows = json.load(f)

    def verdict(self, row, fx, xfx, entries):
        return ledgermod.classify(False, [(row["row"] - 1, fx, xfx)], row["scenario"], row["snap"], entries)[0]

    def test_every_approval_has_a_row_from_a_capture(self):
        self.assertEqual(PIN, self.led["pins"][-1]["name"], "a new fx starts with nothing approved")
        self.assertEqual({d["id"] for d in self.active} - WHOLE, set(self.rows))
        for d in self.active:
            with self.subTest(d["id"]):
                self.assertEqual(d["pins"], [PIN])
                self.assertEqual(d["whole_snap"], d["id"] in WHOLE)

    def test_the_parity_file_gives_the_same_reason_on_the_line_that_is_cited(self):
        with open(os.path.join(REPO, "docs", "parity.md"), encoding="utf-8") as f:
            lines = f.read().split("\n")
        rows = {m[1]: (at, m[2]) for at, line in enumerate(lines, 1) if (m := re.match(r"\| `([a-z0-9-]+)` \| (.*) \|$", line))}
        for d in self.active:
            if d["id"] not in rows:
                continue
            with self.subTest(d["id"]):
                at, reason = rows[d["id"]]
                self.assertEqual(d["reason"], reason)
                self.assertIn("docs/parity.md:%d" % at, d["source"])

    def test_each_covers_its_row_and_nothing_with_a_word_changed(self):
        by_id = {d["id"]: d for d in self.active}
        for name, row in self.rows.items():
            fx, xfx = row["fx"], row["xfx"]
            with self.subTest(name, row="as captured"):
                self.assertEqual(self.verdict(row, fx, xfx, [by_id[name]]), "approved-divergence")
            for changed in changes(xfx) if xfx else ():
                with self.subTest(name, xfx=changed):
                    self.assertEqual(self.verdict(row, fx, changed, self.active), "unresolved-defect")
            # `.` for fx: a screen of something xfx has not, held by xfx's rows.
            if fx and by_id[name].get("fx_row") != ".":
                for changed in changes(fx):
                    with self.subTest(name, fx=changed):
                        self.assertEqual(self.verdict(row, changed, xfx, self.active), "unresolved-defect")

    def test_none_covers_its_row_on_a_screen_of_another_kind(self):
        for d in self.active:
            if d["scenarios"] == ["*"]:
                continue
            with self.subTest(d["id"]):
                row = self.rows.get(d["id"], {"row": 5, "fx": "words", "xfx": "words"})
                for side in ("fx", "xfx"):
                    self.assertEqual(ledgermod.covering([d], "startup", "start", row["row"], side, row[side] or "words"), [])


if __name__ == "__main__":
    unittest.main()
