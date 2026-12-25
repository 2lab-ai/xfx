# xfx

xfx는 터미널에서 쓰는 코딩 에이전트입니다. 할 일을 평소 말로 적으면, 실행한 폴더의
파일을 읽고 고치고 명령을 실행하면서 일을 끝까지 진행합니다. 기본 설정에서는 그 폴더의
파일을 [묻지 않고 고칩니다](#묻지-않고-하는-일).

모델은 직접 연결합니다. [Vercel AI Gateway](https://vercel.com/ai-gateway)의 모델이나,
내 컴퓨터에서 도는 모델 프록시 [llmux](https://github.com/2lab-ai/llmux)의 모델을 씁니다.

[English README](README.md) · 무료, [Apache-2.0](LICENSE) ·
[fx](https://github.com/vercel-labs/fx)를 Rust로 옮긴 비공식 버전이며, Vercel과 관계가
없고 Vercel이 승인한 프로젝트도 아닙니다

## 시작하기

macOS나 Linux, 그리고 모델이 필요합니다. 모델은 Vercel AI Gateway 키가 있거나 같은
컴퓨터에서 llmux가 돌고 있으면 됩니다. 모델 사용료는 모델 제공자가 청구합니다.

1. Homebrew로 설치합니다. [Homebrew 없이](#homebrew-없이-설치하기) 설치할 수도 있습니다.

   ```bash
   brew install 2lab-ai/tap/xfx
   ```

2. 모델을 연결합니다. Gateway 키가 있으면 이렇게 합니다.

   ```bash
   export AI_GATEWAY_API_KEY=...
   ```

   llmux를 쓰면 이렇게 합니다.

   ```bash
   xfx setup llmux
   ```

   고른 모델의 이름이 출력됩니다. Claude 모델이면 [모델 연결](#llmux)을 먼저 읽어 주세요.
   Claude 요금제는 Anthropic의 앱에서 쓰도록 만든 것입니다.

3. 작업할 폴더로 가서 설정을 점검하고 시작합니다.

   ```bash
   cd your-project
   xfx doctor
   xfx
   ```

할 일을 적고 Enter를 누르세요. `/help`는 명령 목록을 보여 주고 `/quit`은 xfx를 끝냅니다.
한 가지만 물어볼 때는 `xfx ask "이 프로젝트는 무슨 일을 해?"`처럼 씁니다.

### 묻지 않고 하는 일

- **읽기.** 실행한 폴더의 파일을 읽습니다. 읽은 내용은 연결한 모델로 전송되고,
  `~/.xfx/sessions`에 암호화 없이 저장됩니다.
- **파일 고치기.** 그 폴더의 파일을 고칩니다. 테스트, 빌드 스크립트, CI 워크플로도
  포함됩니다. 바뀐 내용을 확인하고 되돌릴 수 있게 Git 저장소에서 쓰세요.
- **몇 가지 명령.** `git status`처럼 정보만 보여 주는 명령을 실행합니다.

그 밖의 명령은 먼저 묻습니다. 테스트, 빌드, 삭제, 네트워크를 쓰는 명령이 그렇습니다.
샌드박스는 없습니다. 허락한 명령은 내가 할 수 있는 일을 모두 할 수 있습니다.

여기까지가 기본 모드인 `auto`입니다. 파일을 고치거나 명령을 실행할 때마다 확인하고
싶으면 xfx 안에서 `/permissions ask`를 입력하세요. Shift+Tab으로도 모드가 바뀌는데,
`auto`에서 한 번 누르면 더 묻지 않는 full access가 됩니다. 고른 모드는 저장됩니다.
자세한 내용은 [안전에 대해 알아 둘 것](#안전에-대해-알아-둘-것)에 있습니다.

## 할 수 있는 일

### 전체 화면에서 일하기

`xfx`만 입력하면 열립니다. 대화는 터미널의 스크롤백에 그대로 쌓이고, 입력하는 줄은
화면 아래에 있습니다.

- `/`를 입력하면 명령 목록이, `@`를 입력하면 파일 목록이 나옵니다.
- xfx가 일하는 동안에도 입력할 수 있습니다. 보낸 말은 진행 중인 작업에 전달됩니다.
- Ctrl+C는 진행 중인 작업을 멈춥니다. Ctrl+O는 모든 호출을 포함한 전체 대화를 보여 줍니다.
- 위쪽 화살표로 전에 보낸 말을 다시 불러옵니다.
- 창을 닫거나 xfx가 비정상 종료되어도, 보내지 않은 글은 다음에 열 때 다시 나타납니다.
  Ctrl+C를 누르면 지워집니다.

### 명령줄에서 물어보기

```bash
xfx ask "src/main.rs가 하는 일을 설명해 줘"
xfx ask "main 함수에 설명 주석을 달아 줘"
```

답은 나오는 대로 출력됩니다. 터미널에서 실행하면 전체 화면에서와 똑같이 묻고, 물어볼
터미널이 없으면 묻는 대신 거부합니다. 결과를 프로그램에서 쓰려면 `--json`을 붙입니다
([JSON 출력](#json-출력과-종료-코드)).

### 끝날 때까지 맡기기

`/goal 실패하는 테스트를 고쳐 줘`를 입력하거나 명령줄에서 `xfx goal "..."`을 실행하면,
모델이 일이 끝났다고 하거나 사용자가 필요하다고 할 때까지 계속합니다. 새로 한 일이
없는 답이 세 번 이어져도 멈추고, 멈춘 이유를 알려 줍니다. 목표를 맡겨도 권한은 늘지
않습니다. 물어야 할 일은 똑같이 묻습니다. 명령줄에서 실행한 목표는 `max_agent_steps`를
정하지 않으면 200단계에서 멈춥니다.

### 오래 걸리는 명령 돌리기

모델이 제한 시간을 정하지 않았다면 명령은 스스로 끝날 때까지 돕니다. 모델은 명령을 켜 둔
채 다른 일을 하거나, 기다리거나, 멈출 수 있습니다. 서버를 켜 두고 테스트를 돌릴 수
있습니다. 명령은 xfx가 끝날 때 함께 끝납니다. 별도의 세션이나 프로세스 그룹으로 옮겨 간
프로세스만 남습니다. 실행 중인 명령에 모델이 글자를 입력할 수는 없습니다.

### 나중에 이어 가거나 다른 방법을 시도하기

- `xfx --resume last`는 이 폴더의 가장 최근 대화를 엽니다. 명령줄에서는
  `xfx ask --resume last "..."`로 이어 갑니다. 둘 다 그 대화가 마지막에 쓴 제공자로
  계속합니다.
- `/resume`과 `xfx sessions`는 저장된 대화 목록을 보여 줍니다.
- 다른 폴더의 대화를 말없이 열지는 않습니다. 전체 화면에서는 그 폴더에서 다시
  시작할지 묻고, `xfx ask`는 두 폴더의 이름을 알려 주며 거부합니다.
- `/undo`는 이 대화에서 파일 도구가 마지막으로 바꾼 것을 되돌립니다. 명령이 바꾼 것은
  되돌리지 못합니다.
- `/fork`는 지금 상태에서, 또는 전에 보낸 말의 바로 앞에서 새 대화를 시작합니다. 원래
  대화와 파일은 그대로 둡니다.

### 일하는 방식 알려 주기

- 프로젝트의 `AGENTS.md`에 그 프로젝트의 지침을 적습니다. xfx는 디스크의 맨 위 폴더부터
  작업 폴더까지 있는 `AGENTS.md`를 말을 보낼 때마다 새로 읽습니다. `CLAUDE.md`는 읽지
  않습니다.
- 작업 폴더보다 위에 있는 `AGENTS.md`와 `skills/`는 다른 사용자의 것이면 읽지 않습니다.
  `/tmp`처럼 함께 쓰는 폴더에는 누구나 파일을 둘 수 있기 때문입니다.
- `~/.xfx/AGENTS.md`에는 모든 프로젝트에 쓸 내 지침을 적습니다.
- xfx는 사용자가 부탁할 때만 커밋, 푸시, 풀 리퀘스트를 하라고 모델에 지시합니다. 부탁은
  대화나 내 `AGENTS.md`로만 할 수 있고, 프로젝트의 파일로는 할 수 없습니다.
- 스킬은 프로젝트의 `.xfx/skills`와 `skills/`, 그리고 `~/.xfx/skills`에서 읽습니다.
  `/skills`로 보고 관리합니다.

### MCP 서버 연결하기

`/mcp`는 서버 목록을 보여 줍니다. `/mcp add`는 서버를 `~/.xfx/mcp.json`에 추가하고,
`--project`를 붙이면 프로젝트의 `.mcp.json`에 추가합니다. 프로젝트가 정한 서버는 내가
승인해야 시작되고, 그 항목이 바뀌면 다시 승인을 기다립니다. MCP 서버는 전체 화면에서만
쓸 수 있습니다. 로그인이 필요한 서버에는 로그인할 수 없습니다.

### 모델과 화면 고르기

- `/model`은 연결한 제공자의 모델을 보여 주고, `/model <이름>`은 그 모델로 바꿉니다.
  `/effort`와 `/fast`는 지원하는 모델에서 쓸 수 있습니다.
- `/provider`는 Gateway와 llmux를 바꿉니다.
- `/image <경로>`는 그림을 첨부합니다. Ctrl+V는 클립보드의 그림을 붙이고, 그림이 없으면
  글을 붙입니다.
- `/copy`는 마지막 답을 복사합니다. `/copy` 뒤에 빈칸을 넣으면 답에 있는 명령, 코드 블록,
  표를 골라 복사할 수 있습니다.
- `/theme`는 색을 고릅니다. 직접 만든 테마는 `~/.xfx/themes`에 둡니다. `NO_COLOR`는 색을
  끕니다.
- 나머지는 `/settings`에 있습니다.

### 문제가 생겼을 때

- `xfx doctor`는 설정을 점검합니다. 실패한 항목이 있으면 종료 코드가 1입니다.
- 제공자가 바쁘거나 연결이 끊기면 xfx가 요청을 다시 보내고 이유를 알려 줍니다.
- `/trace`는 버그를 알릴 때 쓸 대화 보고서를 파일로 만듭니다. 보낸 말, 경로, 명령 출력이
  들어 있으니 남에게 주기 전에 읽어 보세요.
- xfx가 비정상 종료되면 `~/.xfx/diagnostics`에 남긴 파일의 이름을 알려 줍니다. 이 파일에는
  사용자, 모델, 명령이 쓴 내용이 들어가지 않습니다.

### 모델에 도구를 하나만 주기

`xfx --bash-only`나 `xfx ask --bash-only "..."`로 실행하면 모델은 터미널 도구만 씁니다.
권한은 그대로입니다.

## 할 수 없는 일

다음은 xfx에 없습니다. 숨겨 둔 옵션도 없고, 해당하는 명령을 입력하면 오류가 납니다.

- 서브에이전트, ACP 서버, 웹 도구, 훅, 자동 업데이트
- Vercel, ChatGPT, Claude, Grok 로그인. OpenAI, xAI, Anthropic에 직접 연결하지 않으며, 이런
  모델은 Gateway나 llmux로 씁니다.
- 실행 중인 명령에 글자 입력하기
- OS 샌드박스
- Windows

fx에는 기능이 더 많습니다. xfx는 같은 기능이 있으면 fx의 동작을 따르지만, fx를 모두
옮겼다고 주장하지 않습니다. fx의 기능이 xfx에서 어떤 상태인지는
[`docs/parity.md`](docs/parity.md)에 있습니다(영어). xfx를 설치해도 fx에는 영향이 없습니다.
명령은 `xfx`, 설정 폴더는 `~/.xfx`, 프로젝트 설정 파일은 `.xfx.json`입니다.

## 1.0부터 바뀌지 않는 것

버전 번호는 [유의적 버전](https://semver.org/lang/ko/)을 따릅니다. 2.0 전까지 다음을 지킵니다.

- 이전 버전이 쓴 대화 기록과 설정을 읽습니다.
- JSON 이벤트와 필드의 뜻이 바뀌지 않습니다. 새로 추가될 수는 있으니 모르는 것은 무시하세요.
- 종료 코드의 뜻이 바뀌지 않습니다.

화면의 모양, 메시지의 문구, 일반 텍스트 출력, Rust 라이브러리로서의 크레이트는 약속하지
않습니다. 새 버전에서 이어 간 대화를 이전 버전이 열지 못할 수 있습니다. 버전 번호는 fx와
얼마나 비슷한지와 관계가 없습니다.

## 모델 연결

제공자는 한 번에 하나만 씁니다. `xfx setup gateway`와 `xfx setup llmux`로 바꾸며, 고른 것은
저장됩니다.

### Vercel AI Gateway

기본 제공자입니다. 키는 환경 변수에서 읽습니다. `VERCEL_OIDC_TOKEN`에 값이 있으면 그것을,
없으면 `AI_GATEWAY_API_KEY`를 씁니다. 키를 만드는 방법은 Vercel의
[Authentication](https://vercel.com/docs/ai-gateway/authentication-and-byok) 문서에 있습니다.

### llmux

```bash
xfx setup llmux            # 또는: xfx setup llmux --url http://127.0.0.1:3456
```

지난번에 저장한 주소, `http://127.0.0.1:3456`, llmux 설정에 적힌 포트 순서로 llmux를 찾습니다.
llmux가 모델 목록을 돌려줄 때만 주소를 저장합니다. 모델에 아무것도 보내지 않으므로 비용이
들지 않습니다. 고른 모델이 없으면 목록의 첫 모델을 쓰고 그 이름을 알려 줍니다. Claude 모델일
때가 많습니다. 다른 모델을 쓰려면 xfx 안에서 `/model <이름>`을 입력하거나, 한 번만 바꿀 때는
환경 변수 `XFX_MODEL`을 씁니다.

쓸 수 있는 모델은 llmux가 제공하는 모델입니다. `gpt-`와 `grok-` 모델도 있을 수 있습니다. 어떤
계정이 xfx의 요청에 답하는지는 모델 제공자가 정합니다.

- **Claude.** Anthropic API 키를 넣은 계정을 쓰세요. Anthropic은 Claude 요금제 로그인이
  [Claude Code와 Anthropic의 다른 앱](https://code.claude.com/docs/en/legal-and-compliance)을 평소처럼
  쓰기 위한 것이라고 설명합니다.
- **다른 구독.** 제공자의 약관에 따르며, 약관은 바뀔 수 있습니다.

계정이 요청을 거부하면 xfx는 제공자의 답을 그대로 보여 줍니다. `/model`로 다른 모델을
고르세요.

xfx는 llmux에 키를 보내지 않고, llmux의 키를 읽거나 전달하지도 않습니다. 요청이 이 컴퓨터를
벗어나지 않아야 안전하므로 xfx가 다음을 지킵니다.

- 주소는 `127.0.0.1`이나 `[::1]`이어야 합니다. 포트가 있어야 하고 경로는 없어야 합니다.
- 다른 컴퓨터의 주소는 `https`라도 거부합니다.
- llmux에 연결할 때는 `HTTP_PROXY`와 `ALL_PROXY`의 프록시를 쓰지 않습니다.

## 안전에 대해 알아 둘 것

중요한 저장소에서 full access를 쓰기 전에 읽어 주세요.

| 모드 | 파일 | 명령 |
|---|---|---|
| `ask` | 고칠 때마다 묻습니다. | 실행할 때마다 묻습니다. |
| `auto` (기본) | 작업 폴더의 파일을 묻지 않고 고칩니다. [나중에 실행될 내용을 정하는 파일](#auto가-묻는-파일)은 묻습니다. | 정보만 보여 주는 명령은 바로 실행하고 나머지는 묻습니다. |
| full access | 내 계정으로 고칠 수 있는 파일을 모두 고칩니다. [예외](#모든-모드에서-지키는-것)가 있습니다. | 모든 명령을 실행합니다. |

읽을 때는 어느 모드에서도 묻지 않습니다. 물으라는 규칙을 직접 저장했을 때만 묻습니다.

**모드 고르기.** `/permissions`와 Shift+Tab으로 바꾸면 저장됩니다. 한 번만 바꾸려면
`XFX_PERMISSION_MODE=ask xfx`처럼 환경 변수를 씁니다. `xfx ask`와 `xfx goal`에는 `--auto`와
`--full-access`를 붙일 수 있습니다. `--yolo`는 `--full-access`의 다른 이름입니다. 설정, JSON 출력,
경고문 하나에서는 이 모드를 `yolo`라고 부릅니다.

**샌드박스가 없습니다.** `xfx status`가 `sandbox=none`이라고 하는 것은 사실 그대로입니다. 모드는
xfx가 무엇을 시작할지만 정합니다. 시작된 프로그램이 하는 일은 막지 못합니다. 명령은 내 권한과
내 네트워크로 돕니다. 내 환경 변수 가운데 `PATH`와 `HOME`만 명령에 전달되므로 Gateway 키는
전달되지 않습니다. xfx가 아는 읽기 전용 명령은 셸 없이 실행하고, 나머지는 `/bin/bash`로
실행합니다. Bash가 없으면 `/bin/sh`를 씁니다.

**물어볼 사람이 없으면 거부합니다.** 파이프나 CI에서 실행할 때 그렇습니다. `--json`은 터미널에서
실행해도 거부하며, `ask` 모드일 때만 묻습니다. 거부된 일이 있어도 모델이 답을 마쳤으면
`xfx ask`의 종료 코드는 0입니다.

### auto가 스스로 하는 일

`auto`는 내가 저장한 규칙을 먼저 따르고, 그다음 세 가지를 묻지 않고 합니다.

- 파일을 읽습니다.
- 경로가 어디로 이어지는지 확인한 뒤 작업 폴더에 파일을 씁니다.
- 정보를 보여 주는 짧은 목록의 명령을 실행합니다. 프로젝트의 코드를 빌드하거나 실행하는 명령,
  `&&`로 이은 명령, 패키지 관리자의 빌드·테스트 명령은 이 목록에 없습니다.

나머지는 모두 이유를 한 줄로 알려 주며 묻습니다. 다른 모델이 명령을 검토하지 않으니, 허락하기
전에 직접 읽어 보세요.

`--add-dir`나 `/workspace add`로 추가한 폴더는 작업 폴더와 똑같이 다룹니다. `auto`는 그곳에도
파일을 씁니다. `ask`와 `auto`에서 파일 도구는 이 폴더들을 벗어나지 못합니다. full access에서는
어떤 경로든 엽니다.

### auto가 묻는 파일

나중에 실행될 내용을 정하는 파일은 어느 폴더에 있든 고치기 전에 묻습니다.

- `.zshrc`, `.zshenv` 등 zsh, Bash, fish의 시작 파일
- `.ssh` 안의 모든 파일
- macOS의 launch agent, Linux의 systemd 사용자 유닛과 자동 시작 항목
- `~/.gitconfig`, `~/.config/git`, 그리고 이 파일들이 불러오는 모든 파일
- vim, neovim, emacs, tmux의 시작 파일
- `~/.aws/config`, `~/.kube/config`, Claude Code의 설정 파일

대소문자를 바꾸거나 링크를 거쳐도 알아봅니다. 링크를 끝까지 확인하지 못하면 묻습니다.

프로젝트에 있는 파일은 묻지 않습니다. `Makefile`, 테스트, CI 워크플로, `AGENTS.md`처럼 나중에
실행되거나 읽히는 파일도 마찬가지입니다.

### 모든 모드에서 지키는 것

full access에도 다음 제한이 있습니다.

- **파일 도구는 `.git`과 `.xfx` 안에 쓰지 않습니다.** 나중에 실행될 명령을 정하는 내용이 있기
  때문입니다. 바로 아래에 나오는 `~/.xfx`의 세 파일만 예외입니다.
- **xfx의 동작을 정하는 파일은 고칠 때마다 묻습니다.** `~/.xfx`의 `settings.json`, `mcp.json`,
  `AGENTS.md`, 저장된 대화에서 허락한 내용, 그리고 모든 `.xfx.json`과 `.mcp.json`입니다. 다른
  이름이나 링크로 접근해도 같습니다. 저장한 규칙이나 '항상' 답변이 대신 답하지 않습니다.
  물어볼 사람이 없으면 거부합니다. 이 파일을 지정한 MCP 호출도 묻습니다.
- **내가 거부하도록 정한 파일**은 파일 도구가 건드리지 않습니다.

**명령에는 하나도 적용되지 않습니다.** 실행된 명령은 위의 파일을 포함해 내가 쓸 수 있는 파일에
모두 쓸 수 있습니다. MCP 서버도 그렇습니다. full access로 `xfx ask`나 `xfx goal`을 실행하면 매번
경고가 나옵니다. 컨테이너처럼 모두 잃어도 되는 곳에서만 쓰세요.

### 내 규칙과 답변

`ask`와 `auto`에서는 전에 정한 것이 모드보다 먼저입니다.

- 허용하는 규칙이 있으면 묻지 않고 실행합니다.
- 거부하는 규칙이 있으면 거부합니다.
- 물으라는 규칙이 있으면 `auto`에서도 묻습니다.

`/allowlist`는 규칙을 설정 파일에 저장하고, `/permissions remember`는 저장된 대화에 규칙을 남깁니다.
프로젝트는 규칙을 추가할 수 없습니다. `.xfx.json`에 적힌 `permission`은 무시합니다.

'항상'이라고 답하면 그 대화에서 도구 하나와 대상 하나를 허락합니다. 대화를 이어 갈 때도
유지됩니다. 대상은 파일의 전체 경로이거나, 폴더와 셸까지 같은 바로 그 명령입니다. 허락한 목록은
`xfx session <id>`로 볼 수 있습니다.

질문이 나온 뒤에 직접 입력한 줄만 답으로 받습니다. 붙여 넣은 줄은 답으로 치지 않습니다.

### 내 컴퓨터에 저장되는 것

- **모델이 읽은 것까지 포함한 대화 전체.** 파일 내용과 명령 출력 같은 도구 결과를 받은 그대로
  `~/.xfx/sessions/<id>/events.jsonl`에 씁니다. 내가 보낸 말, 모델의 답, llmux를 쓸 때는 모델의
  추론도 함께 저장합니다. 암호화하지 않은 파일이며 내 계정만 읽을 수 있습니다(`0600`). 모델이
  비밀번호가 든 파일을 읽으면, 그 대화의 폴더를 지울 때까지 비밀번호가 기록에 남습니다.
- **Gateway 키는 저장하지 않습니다.** 환경 변수에서 읽어 Gateway에만 보냅니다.
- **전체 화면에서 입력한 것.** 보낸 줄은 모두 `~/.xfx/history.jsonl`에 저장하고, 보내지 않은 글도
  저장합니다. `/settings`의 `Prompt history`를 끄면 보낸 줄을 더 저장하지 않습니다. 이미 저장된
  줄은 파일을 지울 때까지 남습니다.

`xfx ask --no-save`로 실행하면 아무것도 저장하지 않습니다.

## 설정

같은 설정이 여러 곳에 있으면 아래쪽에 있는 것을 따릅니다.

1. 프로젝트의 `.xfx.json`
2. `~/.xfx/settings.json`
3. 그 파일에서 이 폴더를 위한 항목, `workspaces["<전체 경로>"]`
4. 환경 변수
5. 명령에 붙인 옵션

**프로젝트가 정할 수 있는 것은 `max_agent_steps` 하나입니다.** `.xfx.json`의 나머지 설정은
무시하고 `xfx doctor`가 알려 줍니다. 저장소는 여러 사람이 함께 쓰는 것이라, 내려받은 저장소가 내
모델이나 권한, 내 말을 보낼 곳을 정하게 두지 않습니다.

xfx 안에서 `/settings`, `/model`, `/permissions`, `/theme` 등을 쓰면 `~/.xfx/settings.json`이 바뀝니다.
직접 고칠 때 알아 둘 키는 다음과 같습니다.

| 키 | 정하는 것 |
|---|---|
| `provider` | `gateway`나 `llmux`. `backend`는 예전 이름입니다. 한곳에 둘 다 있으면 `provider`를 따릅니다. |
| `models`, `model` | 제공자마다 쓸 모델과 지금 쓰는 모델. `/model`이 둘을 맞춰 둡니다. |
| `llmux_url` | llmux의 주소. |
| `permission_mode` | `ask`, `auto`, `yolo`(full access). |
| `permission` | `/allowlist`가 쓰는 규칙. |
| `max_agent_steps` | 한 번에 모델이 거칠 수 있는 최대 단계 수. 기본값 `0`은 제한이 없습니다. |
| `skill_symlink_authorities` | 스킬 폴더의 링크가 가리켜도 되는 프로젝트 밖의 폴더. 기본값은 없음이고, 목록을 읽지 못해도 없음으로 봅니다. |

| 환경 변수 | 하는 일 |
|---|---|
| `AI_GATEWAY_API_KEY`, `VERCEL_OIDC_TOKEN` | Gateway 키. |
| `XFX_MODEL`, `XFX_PERMISSION_MODE`, `XFX_MAX_AGENT_STEPS` | 각각 `model`, `permission_mode`, `max_agent_steps`와 같습니다. |
| `XFX_THEME` | 이번에만 쓸 테마. |
| `XFX_SOUND` | `off`면 작업이 끝나거나 물을 때 울리는 벨을 끕니다. 기본으로는 macOS에서만 울립니다. |
| `XFX_SKILL_SYMLINK_AUTHORITIES` | 같은 이름의 키와 같습니다. 경로 사이에 `:`를 넣습니다. |
| `XFX_TUI` | `0`이면 `xfx`가 전체 화면 대신 한 줄씩 입력하는 셸을 엽니다. 전체 화면이 필요한 명령은 그렇다고 알려 줍니다. `TERM`이 `dumb`인 곳에서는 이것이나 `xfx ask`를 쓰세요. |
| `NO_COLOR` | 값이 있으면 색을 끕니다. |

읽을 수 없는 설정을 xfx가 짐작해서 쓰지는 않습니다.

- `~/.xfx/settings.json`이 올바른 JSON이 아니면 시작하지 않습니다. `xfx doctor`가 그 파일을 알려
  줍니다.
- xfx를 쓰는 동안 파일이 망가지면 full access가 아닌 모드에서는 모든 도구를 거부합니다. 거부 규칙이
  들어 있을 수 있는 파일이기 때문입니다.
- `provider`나 `backend`의 값이 xfx가 모르는 것이면 보내는 말을 모두 거부합니다. 짐작해서
  고르면 원하지 않는 곳으로 보낼 수 있기 때문입니다.

## xfx가 쓰는 파일

모두 `~/.xfx`에 있고 내 계정만 읽을 수 있습니다. 필요할 때만 만들며, `xfx status`와 `xfx doctor`는
아무것도 쓰지 않습니다.

| 경로 | 내용 |
|---|---|
| `settings.json`, `mcp.json` | 설정과 MCP 서버. |
| `sessions/<id>/` | 대화 하나. 기록, 보내지 않은 글, 첨부한 그림, 저장한 권한이 있습니다. 대화를 지우려면 이 폴더를 지웁니다. |
| `index.jsonl` | 제목이 있는 대화 목록. |
| `history.jsonl` | 전체 화면에서 보낸 줄. |
| `drafts/` | 대화를 시작하기 전에 입력한 글. |
| `skills/` | `/skills`로 만들거나 추가한 스킬. |
| `diagnostics/`, `last-tui-error.json` | 마지막 비정상 종료와 마지막 화면 오류. |
| `usage-cache/` | `/usage`가 Gateway에서 읽은 내용. |

`AGENTS.md`와 `themes/`는 직접 만듭니다. 프로젝트에는 `/mcp add --project`를 썼을 때 `.mcp.json`을
쓰고, 그 밖에는 맡긴 일에 필요한 파일만 고칩니다. `/trace`의 보고서는 `$TMPDIR`에, 없으면 `/tmp`에
씁니다.

## JSON 출력과 종료 코드

`xfx ask --json "..."`과 `xfx goal --json "..."`은 한 줄에 JSON 객체를 하나씩 출력합니다.

```json
{"kind":"tool_start","call_id":"c1","tool":"write_file"}
{"kind":"tool_result","call_id":"c1","tool":"write_file","ok":true,"detail":"wrote new.txt (4 bytes)"}
{"kind":"assistant_delta","text":"done"}
{"kind":"final","output":"done"}
```

| `kind` | 필드 | 뜻 |
|---|---|---|
| `assistant_delta` | `text` | 답의 한 조각. |
| `assistant_restarted` | `discarded` | 답이 끊겨 처음부터 다시 시작합니다. 이 글은 버리세요. |
| `tool_start` | `call_id`, `tool` | 도구 호출을 시작합니다. |
| `tool_result` | `call_id`, `tool`, `ok`, `detail` | 호출이 끝났습니다. 거부되거나 실패하면 `ok`가 `false`입니다. |
| `tool_feedback` | `call_id`, `text` | 질문에 답하면서 함께 적은 말. |
| `final` | `output`, `finish_reason` | 답 전체. `finish_reason`은 답이 모델의 길이 제한에 걸렸을 때만 `length`로 나옵니다. |
| `error` | `message` | 실패했습니다. |

마지막 줄은 `final` 하나이거나 `error` 하나입니다. Ctrl+C를 두 번 눌러 멈추면 둘 다 나오지 않습니다.
`status`, `doctor`, `sessions`, `session`, `setup`에도 `--json`을 붙일 수 있고, 이때는 객체 하나를
출력합니다.

| 종료 코드 | 언제 |
|---|---|
| 0 | 명령이 할 일을 마쳤습니다. `ask`는 모델이 답을 마쳤을 때, `goal`은 목표를 이뤘을 때입니다. |
| 1 | 실패했거나, 멈췄거나, 명령을 잘못 썼습니다. `goal`은 목표를 이루지 못했을 때, `doctor`는 실패한 항목이 있을 때입니다. |
| 130 | Ctrl+C를 두 번 눌렀습니다. |

## 설치

Homebrew는 가장 최근 릴리스를 설치합니다. `brew upgrade xfx`로 업데이트합니다.

```bash
brew install 2lab-ai/tap/xfx
```

macOS(Apple Silicon, Intel)와 Linux(arm64, x86_64)에서 실행됩니다. Linux에는 glibc가 필요합니다.
arm64는 Ubuntu 24.04나 Debian 13에 있는 2.39 이상, x86_64는 2.34 이상입니다.

### Homebrew 없이 설치하기

[릴리스](https://github.com/2lab-ai/xfx/releases/latest)마다 플랫폼별 압축 파일과 체크섬이 있습니다.
아래 두 값을 내 컴퓨터에 맞게 바꾸세요. 태그는 릴리스 페이지에 있고, 플랫폼은
`aarch64-apple-darwin`, `x86_64-apple-darwin`, `aarch64-unknown-linux-gnu`,
`x86_64-unknown-linux-gnu` 가운데 하나입니다.

```bash
tag=v1.0.0
platform=aarch64-apple-darwin

curl -LO "https://github.com/2lab-ai/xfx/releases/download/$tag/xfx-$platform.tar.gz"
curl -LO "https://github.com/2lab-ai/xfx/releases/download/$tag/xfx-$platform.tar.gz.sha256"
shasum -a 256 -c "xfx-$platform.tar.gz.sha256"
tar -xzf "xfx-$platform.tar.gz"
mkdir -p ~/.local/bin
install -m 0755 "xfx-$platform/xfx" ~/.local/bin/xfx
```

`~/.local/bin`이 `PATH`에 있어야 합니다.

### 프리뷰

프리뷰는 두 릴리스 사이에 나오는 빌드입니다. 둘 다 `xfx`라는 명령을 설치하므로 하나만 쓸 수
있습니다. 먼저 `brew uninstall xfx`로 릴리스를 지우고 설치하세요.

```bash
brew install 2lab-ai/tap/xfx-preview
```

탭을 이미 추가했다면 `brew install xfx-preview`와 `brew upgrade xfx-preview`로 충분합니다. 릴리스로
돌아가려면 `brew uninstall xfx-preview`를 실행하고 릴리스를 설치합니다. 프리뷰는
[GitHub의 사전 릴리스](https://github.com/2lab-ai/xfx/releases)에도 플랫폼별 실행 파일과
`SHA256SUMS` 파일로 올라옵니다.

`xfx --version`은 어떤 빌드인지 알려 줍니다. 버전, `release`나 `preview`, UTC 시각과 커밋 순서로
나옵니다. `xfx status --json`에서는 `build_channel`이 `release`나 `preview`이고 `build_revision`이
커밋입니다.

## 빌드

Rust 1.96 이상이 필요합니다.

```bash
git clone https://github.com/2lab-ai/xfx
cd xfx
cargo build --locked --release
./target/release/xfx --version
```

`./scripts/smoke.sh target/release/xfx`는 키와 네트워크 없이 가짜 Gateway로 빌드한 프로그램을
처음부터 끝까지 실행해 봅니다. 변경이 통과해야 하는 검사 목록은
[`CONTRIBUTING.md`](CONTRIBUTING.md#the-gate)에 있습니다.

## 기여와 문서

[`CONTRIBUTING.md`](CONTRIBUTING.md)부터 읽어 주세요. 이 페이지를 뺀 문서는 모두 영어이고, 이
페이지가 영어 README와 다르면 영어 README가 맞습니다. 특별한 규칙이 하나 있습니다. **이름을 올리면 약속한 것입니다.** `--help`, `/help`, 도구 설명에 이름을 올리려면 같은
변경에 실제 동작과 테스트, 그리고 [`docs/parity.md`](docs/parity.md)의 `implemented` 행이 있어야
합니다.

이 문서와 `docs/parity.md`가 다르면 `docs/parity.md`가 맞습니다. `docs/parity.md`와 코드가 다르면
코드가 맞고 두 문서가 틀린 것입니다.

- [`docs/architecture.md`](docs/architecture.md): 보낸 말이 코드에서 처리되는 순서
- [`docs/parity-sweep.md`](docs/parity-sweep.md): CI가 fx와 화면을 비교하는 방법
- [`CHANGELOG.md`](CHANGELOG.md): 버전별 변경 사항
- [`UPSTREAM.md`](UPSTREAM.md): fx에서 가져온 것과 일부러 다르게 만든 것

## 라이선스

xfx는 Apache-2.0이며 Copyright 2026 2lab.ai입니다. fx는 Apache-2.0이며 Copyright 2025 Vercel, Inc.입니다.
xfx는 fx의 동작을 보고 새로 작성했고 Zig 소스를 복사하지 않았습니다. 테마 네 개의 색은 fx의
것입니다([자세히](UPSTREAM.md#values-reused)). 모든 릴리스 압축 파일에 `LICENSE`와 `NOTICE`가
들어 있습니다.
