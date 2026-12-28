# xfx 1.0

Status: shipped — v1.0.0

## Owner requests, 2026-12-21

> xfx 확인하고 지금까지 한일과 앞으로 남은일 확인하고 끝까지 작업해줘
>
> prd부터 다시 점검하고 업데이트해서 시작해줘 $zworkflow:using-dotprd

> /goal xfx 지금가지 작업 릴리즈해주고 남은 작업 끝까지 처리하고 최종 1.0버전까지 드라이브

> - 먼저 v0.3.0 안정 릴리스 진행

> /goal 1.0까지 드라이브해줘 fx 업데이트에서 필요한 피쳐 뽑고 다음까지 포함해서 1.0까지 릴리즈 진행ㄹ
>
> + goal 기능

> 내가 특히 재밌게 본게 최근 논문에 그냥 bash 툴만 주고 필요한 기능을 그 위에 빌드해서 쓰는게 가장 성능이 좋다는 논문 봤거든? 그거 논문 찾고 그 모드로 실행할수 있도록 해줘

> 내가 지난달에 읽은 내용은 이 논문 아니고 비슷한 내용이었음 더 찾아줘 그게 최근 모델까지 포함한 내용이었음

## Owner request, 2026-12-22

> /goal xfx 하던 작업 마저 prd에 있는 모든 내용 끝까지 완수
>
> 반드시 해야하는지에 대해 의문을 품고 작업할 것(의도를 항상 생각해)

## Intent

Ordered from the root. Each line names its source. *Inferred* marks a reading, not a quote.

- **I1.** A coding agent the owner can use every day, released as 1.0 (2026-12-21, "최종 1.0버전까지 드라이브").
- **I2.** The screen follows the latest fx. The features are the ones xfx *needs* from the fx update
  (2026-12-21, "fx 업데이트에서 필요한 피쳐 뽑고"). This narrows the 2026-11-03 "모든 기능".
- **I3.** Work that was started goes on until it is done. A goal that stops early is the defect
  (*inferred* from the owner's repeated "또 멈춤?" on 2026-12-21).
- **I4.** Every item is questioned before it is built (2026-12-22). An item ends in one of three ways:
  built with a receipt, removed with its reason, or held by a decision that was really asked.
  Nothing is parked in a follow-up issue.

The test for I2 is what the owner reaches: the TUI on the local llmux provider, in a repository with
long instructions and many skills. A surface that another tool of the owner already covers is removed
rather than ported.

## Scope

Start from [v0.3.0](https://github.com/2lab-ai/xfx/releases/tag/v0.3.0) at
`9de0d2c74`. The explicit 1.0 release request supersedes the preview-only
publication limit for this release. Keep the earlier [phase](../tui-phase6/ssot.md)
and its [open items](../tui-phase6/loop.md) visible. Preserve earlier evidence
against its original binary. Track [the new contract](../08-v1.md) separately.
Do not infer full UI equivalence or a general speedup from the version.
