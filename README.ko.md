# xfx

[English README](README.md)

**[`vercel-labs/fx`](https://github.com/vercel-labs/fx)를 Rust로 옮긴 비공식 실험 버전입니다.**
Vercel과 관계가 없으며 Vercel이 승인한 프로젝트도 아닙니다. 라이선스는 원본과 같은 Apache-2.0입니다.

xfx는 터미널에서 쓰는 작은 코딩 에이전트입니다. 질문을 하면 작업 폴더의 파일을 읽고,
고른 권한 모드에 따라 파일을 고치거나 명령을 실행하면서 답합니다. 모델은 기본으로
Vercel AI Gateway에 연결합니다. 내 컴퓨터에서 실행하는 llmux로 바꿀 수도 있지만 필수는
아닙니다. 대화는 기록으로 남아 나중에 이어서 할 수 있습니다.

아래 내용은 2026-12-21에 나온 [v0.3.0](https://github.com/2lab-ai/xfx/releases/tag/v0.3.0) 기준입니다.
영어 문서와 내용이 다르면 영어 문서를 따르세요.

| | |
|---|---|
| **지원 환경** | macOS(Apple Silicon, Intel)와 Linux(arm64, x86_64). Windows용은 없습니다. Linux arm64용은 glibc 2.39 이상이 필요합니다(예: Ubuntu 24.04, Debian 13). |
| **바꾸기 전에 묻기** | `ask` 모드에서는 파일을 바꾸거나 명령을 실행하기 전에 매번 묻습니다. 기본 모드는 `auto`이므로 직접 켜야 합니다. [권한 모드](#권한-모드)를 보세요. |
| **모델 연결** | 두 가지입니다. 기본은 클라우드의 Vercel AI Gateway이고, 내 컴퓨터에서 실행하는 [llmux](https://github.com/2lab-ai/llmux) 프록시로 바꿀 수 있습니다. llmux는 없어도 됩니다. |
| **JSON 출력** | `xfx ask --json "..."`는 한 줄에 JSON 이벤트 하나씩(JSONL) 출력합니다. |
| **이어서 하기** | `xfx ask --resume last "..."`는 이 작업 폴더의 가장 최근 대화를 이어 갑니다. |
| **크기** | Rust로 만든 실행 파일 하나입니다. 플랫폼에 따라 12.0~13.6MB이고, 내려받는 압축 파일은 5.7~6.1MB입니다. |
| **비용** | 설치는 무료입니다. 모델 사용료는 연결한 모델 제공자가 청구합니다. |

## 설치

macOS와 Linux 모두 Homebrew로 설치합니다.

```bash
brew install 2lab-ai/tap/xfx
xfx --version
```

Homebrew 없이 설치하려면 [릴리스 페이지](https://github.com/2lab-ai/xfx/releases/tag/v0.3.0)에서
플랫폼에 맞는 압축 파일을 받습니다. 다음은 Apple Silicon Mac의 예입니다.

```bash
curl -LO https://github.com/2lab-ai/xfx/releases/download/v0.3.0/xfx-aarch64-apple-darwin.tar.gz
curl -LO https://github.com/2lab-ai/xfx/releases/download/v0.3.0/xfx-aarch64-apple-darwin.tar.gz.sha256
shasum -a 256 -c xfx-aarch64-apple-darwin.tar.gz.sha256
tar -xzf xfx-aarch64-apple-darwin.tar.gz
mkdir -p ~/.local/bin
install -m 0755 xfx-aarch64-apple-darwin/xfx ~/.local/bin/xfx
```

`~/.local/bin`이 `PATH`에 있어야 `xfx`로 실행됩니다. 프리뷰 버전과 소스 빌드는 영어 README의
[Install](README.md#install)과 [Build](README.md#build)에 있습니다.

## 처음 실행하기

먼저 모델을 연결합니다. 둘 중 하나만 하면 됩니다.

```bash
# Vercel AI Gateway (기본)
export AI_GATEWAY_API_KEY=...

# 또는 내 컴퓨터에서 실행 중인 llmux
xfx setup llmux
```

`xfx setup llmux`는 llmux가 실행 중인지 확인하고 설정을 저장합니다. 이때 모델을 호출하지 않으므로
비용이 들지 않습니다. xfx는 다른 컴퓨터에 있는 llmux에는 연결하지 않습니다. Gateway로 돌아가려면
`xfx setup gateway`를 실행합니다.

작업할 폴더로 가서 설정을 점검하고 질문합니다.

```bash
xfx doctor
xfx ask "이 프로젝트의 구조를 설명해 줘"
```

`xfx`만 입력하면 전체 화면 인터페이스가 열립니다.

결과를 다른 프로그램에서 쓰려면 `--json`을 붙입니다. 마지막 줄은 성공하면 `final`, 실패하면
`error` 이벤트입니다.

```bash
xfx ask --json "README의 오타를 찾아 줘" > result.jsonl
```

## 권한 모드

| 모드 | 파일 변경 | 명령 실행 |
|---|---|---|
| `ask` | 매번 묻습니다. | 매번 묻습니다. |
| `auto` (기본) | 작업 폴더의 일반 파일은 묻지 않고 바꿉니다. `.zshrc`나 `~/.gitconfig`처럼 나중에 실행될 내용을 정하는 파일은 먼저 묻습니다. | 정보를 보여 주기만 하는 명령은 묻지 않고 실행하고, 테스트 실행 같은 나머지는 먼저 묻습니다. |
| `yolo` | 묻지 않고 바꿉니다. 작업 폴더 밖의 파일도 엽니다. | 권한을 확인하지 않습니다. |

바꾸기 전에 항상 확인받으려면 `ask`를 켭니다.

```bash
XFX_PERMISSION_MODE=ask xfx ask "src/main.rs에 설명 주석을 달아 줘"
```

xfx 안에서 `/permissions ask`를 입력하면 설정에 저장되어 다음에도 `ask`로 시작합니다.

- 허용하거나 거부하는 규칙을 직접 저장했다면 `ask`와 `auto`에서는 그 규칙을 먼저 따릅니다.
- 물음에 '항상'으로 답하면 같은 대화에서는 같은 대상을 다시 묻지 않습니다.
- 파일을 읽을 때는 묻지 않습니다. 읽기 전에 물으라는 규칙을 저장했다면 `ask`와 `auto`에서는 묻습니다.
- 물어볼 터미널이 없으면 `ask`와 `auto`는 묻는 대신 거부합니다. 스크립트나 CI에서 실행할 때 그렇습니다.
- `--json`은 터미널에서도 묻지 않고 거부합니다. `ask` 모드로 실행했을 때만 묻습니다.
- `yolo`에서도 파일 도구는 저장해 둔 거부 규칙을 지킵니다. 나머지 규칙은 보지 않습니다.
- 파일 도구는 어느 모드에서도 `.git`과 `.xfx` 안에 쓰지 않습니다. 아래 세 파일만 물어보고 바꿉니다.
- **xfx의 설정을 정하는 파일을 바꾸려면 어느 모드에서나 매번 묻습니다.** `~/.xfx`의 `settings.json`,
  `mcp.json`, `AGENTS.md`와 프로젝트의 `.xfx.json`, `.mcp.json`입니다. 물어볼 터미널이 없으면 바꾸지 않습니다.
  명령에는 적용되지 않습니다. 실행된 명령은 이 파일들도 바꿀 수 있습니다.
- **OS 샌드박스는 없습니다.** 실행된 명령은 내 계정의 권한으로 동작합니다.
- 모델이 읽은 파일 내용과 명령 출력은 `~/.xfx/sessions/` 아래에 암호화 없이 저장됩니다.
  기록을 남기지 않으려면 `xfx ask --no-save`를 씁니다.

`auto`나 `yolo`를 중요한 저장소에서 쓰기 전에 영어 README의
[Safety, in plain terms](README.md#safety-in-plain-terms)를 읽어 보세요.

## fx와 비교한 한계

xfx는 fx의 핵심 동작만 옮겼고 fx보다 기능이 적습니다. 다음 기능은 없습니다.

- 서브에이전트, ACP 서버, 웹 도구, 백그라운드 터미널
- Vercel 로그인, ChatGPT나 xAI 구독 로그인
- 자동 업데이트

전체 화면 인터페이스는 있지만 fx보다 기능이 적습니다. 기능별 상태는
[`docs/parity.md`](docs/parity.md)에 있습니다.

xfx를 설치해도 fx에는 영향이 없습니다. 실행 파일은 `xfx`, 설정 폴더는 `~/.xfx`, 프로젝트 설정
파일은 `.xfx.json`으로 fx와 이름이 다릅니다.

## 더 읽을 문서 (영어)

- [README](README.md): 전체 기능, 설정, 빌드 방법
- [`docs/parity.md`](docs/parity.md): fx의 기능별 구현 상태
- [`docs/architecture.md`](docs/architecture.md): 내부 구조
- [`CHANGELOG.md`](CHANGELOG.md): 버전별 변경 사항
- [`UPSTREAM.md`](UPSTREAM.md): 출처와 fx와 다르게 만든 부분
- [`CONTRIBUTING.md`](CONTRIBUTING.md): 기여 방법
