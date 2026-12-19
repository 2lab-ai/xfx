"""Check the model rows and report all differing screen rows. No network."""
import json
from pathlib import Path
import runpy
import sys

HERE = Path(__file__).resolve().parent
PARSE = runpy.run_path(str(HERE.parents[3] / "scripts/fxcap/cells.py"))["parse"]


def read(name):
    return json.loads((HERE / (name + ".json")).read_text(encoding="utf-8"))


def rows(capture):
    parsed = PARSE(capture)
    assert len(parsed) == 41 and not parsed[-1], "expected 40 rows and a terminal newline"
    return parsed[:-1]


def text(row):
    return "".join(c for _, c, _ in row)


def models(screen):
    # Each ID occupies an entire row of this catalog. Preserve all cells
    # including the horizontal offset, foreground color and selection.
    return [(i, line) for i, line in enumerate(screen, 1)
            if text(line).strip().startswith(("openai/", "acme/", "azure/", "anthropic/"))]


def names(screen):
    return [text(line).strip() for _, line in models(screen)]


def compare(fx, impl):
    assert fx.keys() == impl.keys()
    for label in sorted(fx):
        a, b = rows(fx[label]), rows(impl[label])
        assert any(text(line).startswith("┃") for line in a)
        assert any(text(line).startswith("┃") for line in b)
        different = [i for i, (x, y) in enumerate(zip(a, b), 1) if x != y]
        print(label, "full screen differences at rows", different)
        if label == "slash":
            assert any(text(line).strip().startswith("/model ") for line in a)
            continue
        if label == "picked":
            for screen in (a, b):
                assert any(text(line).startswith("* Switched to openai/gpt-4o ") for line in screen)
            continue
        if label in ("menu-over", "menu-miss"):
            assert not models(a) and not models(b)
            assert any("no matching models" in text(line).lower() for line in a)
            assert any("No models found." in text(line) for line in b)
            continue
        x, y = models(a), models(b)
        assert x and [line for _, line in x] == [line for _, line in y], label
        print("  model rows", [i for i, _ in x], [i for i, _ in y], names(b))


if __name__ == "__main__":
    if len(sys.argv) == 3:
        def load(folder, product):
            prefix = product + "-m2-1-ranking-40x120-"
            files = Path(folder).glob(prefix + "*.ansi")
            frames = {f.stem[len(prefix):]: f.read_text(encoding="utf-8") for f in files}
            assert frames.keys() == read("xfx").keys()
            return frames
        compare(load(sys.argv[1], "fx"), load(sys.argv[2], "xfx"))
    else:
        compare(read("fx"), read("initial"))
        compare(read("fx-ranking"), read("xfx"))
        base, head = read("base"), read("xfx")
        assert len(base) == 15 and base.keys() == head.keys()
        for label in ("menu-exact", "inline-exact"):
            assert names(rows(base[label]))[0] == "acme/a-gpt-4o"
            assert names(rows(head[label])) == [
                "openai/gpt-4o", "openai/gpt-4o-mini", "azure/gpt-4o-mini-tts",
                "acme/a-gpt-4o", "acme/gpt4omni",
            ]
        assert "* Switched to acme/a-gpt-4o " in base["picked"]
        assert "* Switched to openai/gpt-4o " in head["picked"]
        sonnet = ["anthropic/claude-sonnet-4.5"]
        assert names(rows(base["menu-over"])) == sonnet
        assert names(rows(head["menu-limit"])) == sonnet
        assert not models(rows(head["menu-over"])) and "No models found." in head["menu-over"]
        print("control and candidate checks passed")
