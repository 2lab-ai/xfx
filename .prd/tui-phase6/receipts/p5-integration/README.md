# Phase 5 public preview and CI evidence

[#106](https://github.com/2lab-ai/xfx/pull/106) changed the preview epoch to
`p5-integration`. Candidate `96b28ff5` passed six checks after remeasurement of
the Intel macOS job. The performance threshold was unchanged.

[Run 50475774857](https://github.com/2lab-ai/xfx/actions/runs/50475774857)
published [the preview](https://github.com/2lab-ai/xfx/releases/tag/preview-2026-12-19-102225-50475774857-1-774bf1c6ddca)
on 2026-12-19 from `774bf1c6ddcafe6cff3b3ca455a0be8cd7963691` with Rust 1.99.1.
The release lists four archives. Their SHA-256 values match the published sums.

The [CI sweep](sweep.md) and [counts](sweep.json) cover the debug binary at that
merge. All 444 scenarios ran. Of 2,468 pairs, 745 remained unresolved. The
v0.0.20 subset uses different scenarios and normalizations, so the rates cannot
be compared directly.
