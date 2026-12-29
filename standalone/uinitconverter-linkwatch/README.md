# uinitconverter-linkwatch

[English](README-us.md) | **한국어**

`s6-rc-update`(daemon-reload)와 `s6-svlink`가 새 감독자(supervisor)의 시작
이벤트를 기다리는데, 그 이벤트가 수신 대기 전에 발생해 대기가 끝나지 않는 경우
이를 해제합니다. `s6-svc -u`가 감독자에 닿지 못한 시작(`s6-rc change`)도 풀어 줍니다.

uinitconverter 프로젝트에서 분리한 독립 도구입니다. 설정을 읽지 않으며, 다른 uinitconverter
구성 요소 없이 빌드·설치·실행됩니다. 의존성은 rustix뿐이고, 감시 대상은 s6입니다.

## 필요한 이유

두 프로그램이 쓰는 `s6_supervise_link_names()`(s6 2.15)는 먼저 어느 서비스
디렉터리에 이미 감독자가 있는지 확인하고, 나머지의 `event/` fifodir를 구독한 뒤
스캔 디렉터리에 링크하고, 각각의 `s` 이벤트를 기다립니다. 그 사이에 s6-svscan이
감독자를 시작하면(s6-rc-update가 방금 멈춘 이전 감독자를 s6-svscan이 다시 시작하다가
새 링크를 찾는 경우) `s`는 아무도 받지 못합니다. 대기는 끝나지 않습니다.
s6-rc-update는 `-t`를 주지 않으면 시간 제한이 없고, s6-rc의 잠금을 보유하고 있으므로
그 뒤의 모든 s6-rc 명령도 기다리게 됩니다.

## 동작 방식

`--interval`초마다 `/proc`에서 부모가 `s6-rc-update`나 `s6-svlink`이고
`--after`초 이상 실행된 `s6-ftrigrd`를 찾습니다(구독은 몇 밀리초면 끝나므로 그런
프로세스는 기다리는 중입니다). 그 s6-ftrigrd가 보유한 `event/ftrig1:*` fifo마다, 서비스
디렉터리의 `supervise/lock`이 잠겨 있으면(감독자가 실행 중이므로 시작 이벤트는 이미
보내졌습니다) 그 fifo에 `s`를 한 번 씁니다. 이미 이벤트를 받은 fifo는 중복
이벤트를 받지만 대기하는 쪽은 더 이상 그것을 읽지 않습니다.

같은 틈에서 시작도 막힐 수 있습니다. `s6-rc change`는
`s6-svlisten ... DIR s6-svc -u -- DIR`을 실행하는데, 그 순간 DIR의 감독자가 실행 중이
아니면(s6-rc-update 뒤에 s6-svscan이 감독자를 바꾸는 중) s6-svc는 경고만
내고("supervisor not listening"), s6-svlisten은 아무도 올리라고 하지 않은 서비스의 up
이벤트를 타임아웃(유닛의 시작 타임아웃)까지 기다리며 s6-rc의 잠금을 잡고 있습니다.
그래서 부모가 `s6-svc -u`를 보낸 `s6-svlisten`이고 `--after`초 이상 기다린
`s6-ftrigrd`도 찾습니다. 서비스의 감독자가 실행 중이고 `s6-svstat`이 그 서비스가 한
번도 시작되지 않았고 올리라는 요청도 없다고 하면 `s6-svc -u -- DIR`의 명령을 한 번
다시 보냅니다. 실행됐다가 내려간 서비스나 이미 올리라는 요청이 있는 서비스는 그대로
둡니다. 그 밖에는 변경하지 않습니다. 다른 프로그램의 대기(s6-svwait, 정지를 기다리는
s6-svlisten)는 그대로입니다. 이 부분은 s6의 `s6-svstat`을 실행합니다(`PATH`에서).
`s6-svc`는 경로를 받아 심볼릭 링크를 따라가므로 `u`는 `supervise/control`에 직접 씁니다.
기다리는 프로세스 자신의 fifo가 있는 디렉터리의 FIFO에만 쓰며, `supervise`나 `control`이
심볼릭 링크이면 쓰지 않습니다.

기다리는 프로세스의 `/proc/PID/fd`를 읽어야 하므로 그 프로세스와 같은 사용자로
실행하세요(실제 시스템에서는 root). 프로세스 이름은 누구나 붙일 수 있으므로,
기다리는 프로세스나 그 부모가 완전히 그 사용자로(real, effective, saved, fs uid
모두) 실행되지 않으면 무시합니다. `s`는 경로가 아니라 기다리는 프로세스 자신의
디스크립터(`/proc/PID/fd/N`)를 통해 쓰며, 그 사용자 소유의 FIFO이고 경로가
가리키는 파일과 같은 파일일 때만 씁니다.

시작의 경우에는 `s6-svlisten`이나 그 `s6-ftrigrd`가 자신과 다른 mount, PID, user
네임스페이스에 있어도 무시합니다. 컨테이너나 샌드박스 서비스 안의 root도 uid는 같기
때문입니다. `s6-rc`를 실행하는 네임스페이스에서 실행하세요. 별도의 mount
네임스페이스(`PrivateTmp=`, pam_namespace, `unshare -m`)에서 한 시작이 `s6-svc -u`를
잃으면 타임아웃까지(타임아웃이 있다면) 기다립니다. `s6-rc-update`와 `s6-svlink`의 대기는
그런 곳에서도 해제합니다.

## 빌드

```sh
cargo build --release
cargo test
```

## 설치

```sh
sudo install -Dm0755 target/release/initconvert-linkwatch /usr/libexec/uinitconverter/initconvert-linkwatch
```

RPM: `./build-rpm.sh [OUTDIR]`가 `uinitconverter-linkwatch.spec`을 `~/rpmbuild-uinitconverter-standalone/rpms`에
빌드합니다(sudo 불필요. 빌드할 때마다 릴리스 번호가 갱신되어 `sudo dnf upgrade`로
업그레이드할 수 있습니다). 설치는 `sudo dnf install ~/rpmbuild-uinitconverter-standalone/rpms/uinitconverter-linkwatch-*.rpm`입니다. `./build-rpm.sh --srpm`은
다른 곳에서 다시 빌드할(`rpmbuild --rebuild`, mock) 소스 RPM만 만듭니다. `OUTDIR`은 상위 디렉터리까지
자신과 root만 쓸 수 있는 디렉터리여야 합니다(`/tmp` 아래는 안 됩니다). cargo가 그 모든 디렉터리에서 설정을
읽기 때문입니다.
uinitconverter는 이것을 s6 서비스 `uinitconverter-linkwatch`로 실행합니다(도구가 설치되지
않았으면 아무 일도 하지 않습니다).

## 실행

```sh
initconvert-linkwatch [--after 초] [--interval 초] [--under 디렉터리] [--once]
```

| 옵션 | 설명 |
|---|---|
| `--after 초` | 대기가 이 시간을 넘기면 해제합니다(기본 10) |
| `--interval 초` | 확인 주기(기본 2) |
| `--under 디렉터리` | 이 디렉터리 아래의 서비스 디렉터리만(테스트용 s6 트리) |
| `--once` | 한 번 확인하고 종료합니다 |

보낸 이벤트마다 stderr에 기록합니다:
`initconvert-linkwatch: s6-rc-update (pid N) waited 12 s for DIR, whose supervisor runs: sent its start event`.

## 라이선스

`LGPL-2.1-or-later`([LICENSE](LICENSE)). RPM의 `THIRD-PARTY-LICENSES`에 프로그램에 들어가는 Rust
크레이트의 라이선스가 있습니다.
