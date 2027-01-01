# uinitconverter: 기술 참고 문서

[English](etc-us.md) | **한국어**

처음 설치할 때는 필요 없는 내용을 모았습니다. 동작 방식, 구현된 기능과 구현되지 않은 기능, `initconvert init`이 하는 일, 설정, 소스 구조를 다룹니다. 설치는 [README](../README.md)부터 보세요.

## 구조

```
 systemctl / dnf 스크립틀릿 / libsystemd 클라이언트 / dbus-daemon 활성화
              │ org.freedesktop.systemd1 (시스템 버스 + /run/systemd/private)
              ▼
   initconvertd ── 작업(job), 유닛 상태, enable/disable/preset, scope
              │ s6-rc -u/-d, s6-svc, supervise/status
              ▼
   s6-rc 데이터베이스  ◄── initconvert-gen reload: 유닛 파일 → s6-rc 스토어 →
              │          저장소 세트 "current" (s6 set ...) → 커밋, 설치
              │
   s6-supervise ── run/finish 스크립트가 `initconvert-runner run|finish|up|down`,
                   `initconvert-timers timer-run|path-run` 호출
                   (User=, Environment=, 소켓, NOTIFY_SOCKET, Restart= 등)
```

라이브러리를 대체하는 방식이 아니라 프로토콜 수준에서 동작합니다. 실제
`systemctl`과 `libsystemd`가 systemd와 통신할 때와 같은 방식으로 uinitconverter와 통신합니다.

## 범위

프로젝트의 규칙은 다음과 같고, 이 순서대로 적용합니다.

1. s6와 그 생태계의 기능을 먼저 씁니다.
2. 다른 패키지로 대체할 수 있는 systemd 기능은 그 패키지로 대체합니다(systemd-oomd 대신 earlyoom,
   journald 없는 로깅에 rsyslog와 s6-log, systemd-rfkill 대신 util-linux `rfkill`).
3. systemd만 할 수 있는 일만 systemd 자신이 합니다(logind, `systemd --user`, journald, udevd를
   s6 서비스로 실행).
4. s6가 PID 1입니다.
5. 유닉스 철학을 따릅니다. 한 가지 일을 하는 작은 도구들을 조합합니다.
6. Rust로 대체할 수 있는 셸 코드는 Rust로 대체합니다(서비스의 `run`처럼 s6 자체가 스크립트로 기대하는
   것은 스크립트로 남깁니다).

uinitconverter는 systemd 유닛을 s6로 잇는 다리이지, 두 번째 systemd가 아닙니다.
다음 두 가지만 구현합니다.

1. 계속 실행되는 실제 systemd 프로그램(systemd-logind, `systemd --user`,
   systemd-journald)이 PID 1에 요구하는 것: 그 프로그램들이 호출하는
   `org.freedesktop.systemd1` 메서드, transient slice와 scope, 필요할 때 만드는
   `user@UID.service`, cgroup 위임, 종료 target
2. Fedora의 유닛 파일을 s6-rc 아래에서 실행하는 데 필요한 것

나머지는 추가하기 쉬워도 범위 밖입니다. "systemd도 이렇게 한다"는 이유가 되지
않습니다. 기능은 실제로 필요로 하는 쪽(프로그램이나 Fedora 유닛)이 있을 때만
추가하고, 그 쪽을 `work_history.md`에 적습니다. s6 사용자 매니저를 삭제한 것도
이 때문입니다([아래](#s6-사용자-매니저-삭제됨) 참고). 그것은 `systemd --user`
자체를 다시 구현한 것이었고, 그것을 필요로 하는 쪽은 없었습니다.

systemd를 닮은 큰 두 부분은 지금 하는 일에서 동결합니다(2026-11-11 점검,
`work_history.md` 216부).

- **D-Bus 인터페이스**(`org.freedesktop.systemd1`): 호출하는 프로그램이 없으면 메서드나 속성을
  추가하지 않습니다. VM(GNOME 세션, 로그아웃과 로그인, 사용자 전환, linger, RPM 트랜잭션)에서 본
  호출은 다음과 같습니다.

  | 호출하는 쪽 | 호출 |
  |---|---|
  | systemd-logind | `StartTransientUnit`, `Scope.Abandon`, `StartUnit`, `StopUnit`, `Subscribe`; `ActiveState`, `LoadState`, `Job.State` |
  | polkitd | `GetUnitByPIDFD`; `Service.NoNewPrivileges` |
  | uresourced | `SetUnitProperties` |
  | gsd-power | `Manager.Virtualization` |
  | RPM 스크립틀릿(`systemd-update-helper`, systemctl을 통한 `%systemd_*`) | `Reload`, `ReloadUnit`, `EnqueueMarkedJobs`, `SetUnitProperties`, `ListUnitsByPatterns`, `PresetUnitFiles`, `EnableUnitFiles`, `DisableUnitFilesWithFlagsAndInstallInfo`, `GetUnit`, `NeedDaemonReload` |
  | systemd-run(logind와 GNOME의 scope, `--pipe`) | `StartTransientUnit`, `GetAll`, `InvocationID` |
  | uinitconverter의 러너와 타이머 | `LoadUnit`, `StartUnit`, `ActiveState` |
  | `systemd --user` | `AttachProcessesToUnit` |
  | systemd-sleep | `FreezeUnit`, `ThawUnit` |

  나머지 메서드는 관리자가 쓰는 systemctl 명령용입니다. 호출되지만 일부러 구현하지 않은 메서드가 하나
  있습니다. `EnqueueUnitJobMany`(systemd-update-helper의 systemctl)이며, 없어도 계속 동작합니다.
  `FreezeUnit`과 `ThawUnit`은 `NotSupported`로 답합니다. 그러면 systemd-sleep은 `user.slice`를 얼리지 않고
  절전합니다.
  Fedora의 `/usr`에서 이름을 가진 파일이 하나도 없는 메서드는 지웠습니다(217부: `Manager.AbandonScope`,
  `GetJob`, `UnrefUnit`, `Unit.TryRestart`, `ReloadOrRestart`, `ReloadOrTryRestart`).
  `systemctl show`만 출력하는 속성은 남깁니다. 관리자가 유닛 설정을 읽는 방법이기 때문입니다.
- **샌드박스**(`uinitconverter-exec`): Fedora 자체 서비스가 사용하고(systemd가 아닌 서비스 248개 중
  `ProtectSystem=` 47개, `SystemCallFilter=` 32개, `IPAddressDeny=` 15개, `DeviceAllow=` 13개),
  PID 1 밖에서 이것을 적용할 수 있는 systemd 프로그램이 없으므로 유지합니다. 필요로 하는 Fedora 유닛이
  없으면 지시어를 추가하지 않고, 모르는 지시어는 무시하고 보고서에 적습니다.

## systemd 부팅과 비교

**주된 이점은 제어권입니다.** s6를 PID 1로 두고 s6의 도구로 관리하면서 Fedora와 GNOME을 쓸 수
있습니다. 부팅은 몇 초 빠르고, 종료는 몇 초 느리며, 메모리 사용량은 거의 같습니다. s6를 특별히
원하는 경우가 아니라면 systemd를 그대로 쓰는 편이 낫습니다. 아래 수치는 2026-12-29에 릴리스
0.6.0으로 잰 것이고, 대부분 VM에서 쟀습니다([벤치마크](#벤치마크) 참고).

**실제 이점**

- **s6가 init이자 관리 도구입니다.** PID 1은 systemd가 아니라 s6-linux-init/s6-svscan이고,
  서비스는 `s6 set`, `s6 live`, s6-rc 저장소로 관리합니다.
- **부팅이 예측 가능합니다.** 컴파일된 s6-rc 데이터베이스를 그대로 실행하고, 부팅 때 아무것도
  다시 생성하지 않습니다. 변경이 잘못되면 `uinitconverter.db=previous`로 마지막 설치 이전의
  데이터베이스로 부팅합니다.
- **부팅이 더 빠릅니다.** VM에서 커널이 시작한 뒤 GNOME이 준비될 때까지 4.5초로, systemd의 8.6초보다
  짧습니다. 줄어든 4초 중 약 3초는 uinitconverter 자체의 initramfs 덕분이며, Fedora의
  initramfs를 쓰면 7.6초입니다. 실제 컴퓨터에서는 어느 init으로도 줄일 수 없는 시간(펌웨어, 디스크 암호
  입력, 느린 장치)이 더해집니다.
- **systemd를 더 많이 대체할 수 있습니다.** 루트를 부팅할 수 있으면 uinitconverter 자체의 initramfs가(`--boot-only-s6=auto`, 기본값) initramfs에서 systemd를
  없애고, journald는 rsyslog와 s6-log의 일반 텍스트 로그로 대체되며(기본값, `--journal=yes`이면 journald 실행),
  DNS는 NetworkManager가 혼자 처리합니다(기본값, `--resolved=yes`이면 systemd-resolved를 실행합니다). 시스템 버스는 기본값인 `--bus=daemon`이면
  dbus-daemon입니다.
- **일반 Fedora가 그대로 동작합니다.** dnf, SELinux enforcing, GNOME, 실제 `systemctl`이 계속
  동작합니다. Artix 같은 비-systemd 배포판과 달리 Fedora를 그대로 쓸 수 있다는 점이 이점입니다.

**이점이 없는 항목**

| 항목 | systemd와 비교한 s6의 결과 |
|---|---|
| 메모리 | 거의 같습니다. 아무것도 열지 않은 GNOME 데스크톱에서 1219 대 1214 MiB를 씁니다. s6 부팅은 자체 프로세스 때문에 약 87 MiB를 더 쓰고, systemd 부팅은 initramfs 약 94 MiB가 메모리에 남습니다. |
| 보안 | 전체적으로 낫지 않습니다. PID 1은 작아지지만 `initconvertd`와 도우미 프로세스가 root로 실행됩니다. 로거, 저널 릴레이, fd 저장소는 예외입니다([root로 실행되는 것](#root로-실행되는-것)). 두 부팅에서 모두 실행되는 서비스 27개를 비교하면 s6가 더 약한 설정이 하나 있습니다. `uresourced`가 `/run`에 쓸 수 있습니다(systemd에서는 읽기 전용). 두 부팅에서 모두 모든 권한(capability)을 가진 root로 실행되므로 큰 차이는 아닙니다. 다른 78개는 다르지만 더 약하지는 않으며, 그중 26개는 부팅 때 남은 메모리에 따라 정해지는 프로세스 수 한도입니다. |
| systemd 줄이기 | 일부만 줄어듭니다. udevd, logind, `systemd --user`는 계속 실행되고(GNOME에 logind와 사용자 매니저가 필요합니다), `systemd` 패키지도 설치된 채로 남습니다. uinitconverter는 `systemd --user`를 대체하지 않습니다([범위](#범위) 참고). |

**systemd와 비교한 비용**

- **빠진 기능:** generator, 실제 autofs(automount는 부팅 시 즉시 마운트됩니다),
  watchdog, credential, initramfs가 열지 않는 `/etc/crypttab`의 암호화 볼륨.
  자세한 내용은 [아직 구현되지 않은 기능](#아직-구현되지-않은-기능)에 있습니다.
- **느린 종료:** VM에서 `systemctl poweroff`부터 끝날 때까지 5.1초로, systemd의 2.4초보다 깁니다.
- **제한된 검증:** 릴리스마다 Fedora 45 VM에서 확인하지만, 실제 컴퓨터의 부팅은 한 대에서만
  확인했습니다.
- **알려진 문제:** 2026-10-31에 종료 순서를 바꾸기 전에는 s6 부팅의 종료 28번 중 4번에서
  gnome-shell이 종료 도중 충돌했습니다(systemd에서는 34번 중 0번). 그 뒤로 이런 충돌은
  보이지 않았지만, 세션이 끝날 때 gnome-shell이 멈춰 5초 뒤 강제 종료된 일이 두 번 있었습니다(2026-11-01,
  2026-11-20. systemd에서는 61번 중 0번). 원인은 모릅니다. 두 번째는 개발 머신에서 2026-11-20부터
  2026-12-28까지 끝난 세션 30번 중 유일한 경우입니다. 0.5.3과 0.6.0의 벤치마크에서 s6로 VM을 종료한 99번에서는 어느
  쪽도 코어 파일을 남기지 않았습니다.
  재적재 중에 s6-svscan이 supervisor를 다시 시작하면
  `s6-ftrigrd`가 충돌할 수 있는데, 업스트림의 동작입니다. 재적재는 꺼져 있는 서비스의 supervisor를 먼저 치워 다시
  시작될 것을 없앱니다. 그래도 충돌하면 대부분 다시 시도해 복구하고(새 서비스의 로거 파이프 포함) 코어 파일이 남으며,
  최악의 경우 모든 서비스가 멈춥니다. `JOURNAL=no`일 때
  `/var/log/uinitconverter`의 서비스 로그는 root와 `wheel` 그룹이 읽을 수 있습니다.
- **유지 보수 부담:** Rust 코드가 약 52,200줄이고(테스트 포함) 그중 상당 부분이 root로 실행되며, skarnet
  패키지는 직접 빌드해야 합니다.

### 벤치마크

릴리스 0.6.0과 순정 Fedora Workstation 45(systemd 262, 커널 7.2.11)를 2026-12-29에
메모리 3 GiB, CPU 4개의 VM에서 비교했습니다. 모두 같은 기본 이미지에서 만들었습니다. 중앙값
뒤의 괄호는 최솟값과 최댓값입니다.

| | systemd | s6 기본 설정 | s6, Fedora의 데몬 | s6, Fedora의 initramfs |
|---|---|---|---|---|
| **부팅:** 커널 시작부터 GNOME Shell 준비까지, 초 | **8.6** (8.2-8.7) | **4.5** (4.4-4.6) | **4.2** (4.1-4.3) | **7.6** (7.5-7.7) |
| 커널 시작부터 GDM 시작까지, 초 | 7.4 (6.9-7.5) | 2.4 (2.3-2.5) | 2.2 (2.1-2.2) | 5.5 (5.5-5.6) |
| **종료:** `systemctl poweroff`부터 VM이 꺼질 때까지, 초 | **2.4** (1.9-2.5) | **5.1** (4.6-5.4) | **4.8** (4.4-5.5) | **4.7** (4.6-5.2) |
| **사용 중인 메모리**(total - available), MiB | **1214** (1207-1234) | **1219** (1210-1227) | **1183** (1165-1198) | **1337** (1319-1359) |
| 캐시를 모두 뺀 사용량(total - free - cache), MiB | 952 (943-972) | 1038 (1029-1046) | 1005 (987-1020) | 1052 (1033-1074) |
| 해제되지 않고 남은 initramfs, MiB | 95 | 2 | 2 | 97 |
| init과 감독(PSS), MiB | 12 | 69 | 55 | 69 |
| 로그(PSS), MiB | 14 | 10 | 16 | 11 |
| 커널: 회수할 수 없는 slab, 스택, 페이지 테이블, MiB | 119 | 163 | 143 | 163 |
| 프로세스 수 | 114 | 483 | 314 | 483 |

"Fedora의 데몬"은 `--journal=yes --resolved=yes --bus=broker`, "Fedora의 initramfs"는
`--boot-only-s6=no`입니다. 시간은 VM을 한 대씩만 켜고 네 구성을 번갈아 각각 10번 부팅하고 종료해
쟀으며, 펌웨어와 부트 로더는 뺀 값입니다. 노트북에 전원을 연결하고 쟀습니다. 메모리는 아무것도 열지 않은
GNOME 데스크톱을 부팅 420초 뒤에 쟀고, VM을 세 대씩 동시에 켜서 각각 6번 부팅했습니다. 모든 이미지에는
내려받은 데이터(Fedora의 업데이트 목록, 앱 평점)가 똑같이 들어 있습니다. GNOME 소프트웨어가 이것을 메모리에
두기 때문에, 더 새로운 목록 하나만으로 90 MiB가 차이 났습니다.

**시간**

- **빨라진 부팅의 대부분은 initramfs 덕분입니다.** systemd와 udev를 먼저 실행하는 Fedora의
  initramfs를 쓰면 s6 부팅은 systemd보다 4초가 아니라 약 1초 빠릅니다.
- 이 VM에는 디스크 암호가 없고 하드웨어도 적습니다. 개발 머신의 수치는 날짜와 빌드가 서로 다른 옛
  로그(2026년 11월까지)뿐이며, 로그인 화면의 세션이 열릴 때까지 s6가 약 19초, systemd가 약
  28초였습니다.
- 같은 날 배터리로 쟀을 때는 Fedora의 initramfs를 쓰는 두 구성의 부팅이 1.0~1.4초 더 걸렸고(systemd 10.0초,
  s6 8.6초), 나머지 둘은 거의 같았습니다(4.5초, 4.3초). 종료는 0.5~1.1초 더 걸렸습니다(systemd 2.9초,
  s6 5.7~5.8초).
- **종료는 s6가 약 3초 더 걸립니다.** 어디에서 시간이 걸리는지는 조사하지 않았습니다.

**메모리**

- **uinitconverter가 systemd보다 가볍지는 않습니다.** 서비스와 로거마다 하나씩 있는
  `s6-supervise`, 서비스마다 있는 러너, `initconvertd`가 systemd의 PID 1보다 57 MiB를 더
  쓰고(기본 설정), 늘어난 프로세스 때문에 커널도 44 MiB를 더 씁니다. 캐시를 빼면 s6 부팅이
  87 MiB를 더 씁니다.
- **전체가 같은 것은 initramfs 때문입니다.** Fedora의 initramfs는 풀었을 때의 크기(94.7 MiB)만큼
  해제할 수 없는 상태로 메모리에 남고, 캐시를 비워도 줄지 않습니다. 왜 남는지는 조사하지
  않았습니다. uinitconverter 자체의 initramfs(풀었을 때 38 MiB)는 해제됩니다.
- **그래서 Fedora의 initramfs를 쓰는 s6 부팅은 systemd보다 더 씁니다.** 1337 MiB이고,
  uinitconverter의 initramfs를 쓰면 1219, systemd는 1214 MiB입니다.
- **Fedora의 데몬을 쓰면 기본 설정보다 적게 씁니다**(여기서는 36 MiB). journald를 쓰면
  서비스마다 `s6-log`와 그것을 감독하는 `s6-supervise`가 필요 없기 때문입니다.
- **s6 부팅은 실행하는 것이 조금 적습니다.** systemd-oomd, -homed, -machined, -userdbd와
  여기서는 gssproxy가 실행되지 않으며, 모두 합해 약 9 MiB입니다.
- systemd와 s6 기본 설정의 차이는 둘 중 한 구성을 두 번 부팅했을 때의 차이(최대 28 MiB)보다 작습니다.
  절대 수치는 이 VM의 것이라 실제 하드웨어와 사용하는 앱에 따라 다릅니다. 이전에 개발
  머신에서 잰 값(2026년 11월, 옛 빌드, 로그인 화면)은 s6 1154, systemd 1176이었습니다.

다시 실행하려면 `tests/vm-bench.sh`를 쓰세요. [TESTING.md](../TESTING.md)에 설명이 있습니다.

## 구성 요소

uinitconverter는 역할별로 나뉘어 있습니다. **본체**는 Cargo 작업공간 하나(`crates/`)로,
서로 함께 동작하며 서로에게 의존할 수 있습니다. **독립 도구**(`standalone/`)는
각각 별도의 프로젝트로, 독립적으로 빌드·설치·실행됩니다. `initconvert init`에는 fd 저장소가 필요하고, 기본값인
`JOURNAL=no`이면 journal relay도 필요합니다.

**본체 도구** (`/usr/libexec/uinitconverter`에 설치):

| 도구 | 명령 | 역할 |
|---|---|---|
| `initconvert-gen` | `reload`, `plan` | 모든 유닛을 s6-rc 스토어로 변환하고, 그것과 직접 작성한 스토어(`EXTRA_SOURCE`)로 s6-rc 저장소를 동기화한 뒤, 세트 `current`를 커밋해 부팅 및 live 데이터베이스로 설치합니다(`s6-rc-set-install`, `s6-rc-update`). 변환 보고서를 남깁니다. s6로 부팅된 상태에서는 `systemctl daemon-reload`처럼 `reload`를 initconvertd에 요청합니다. initconvertd는 잠금을 잡고 작업을 붙잡아 둔 채 `initconvert-gen reload --direct`를 프로그램으로 실행하고 그 출력을 읽습니다(생성기를 품고 있지 않습니다). [`s6` 명령](#s6-명령-s6-frontend) 참고. |
| | `enable/disable/mask/unmask/preset/is-enabled` | 오프라인 유닛 파일 관리입니다. |
| `initconvertd` | `daemon` | 시스템 버스 **그리고** `/run/systemd/private`에서 `org.freedesktop.systemd1`을 제공합니다(systemd 259 이상의 `systemctl`은 root로 실행될 때 이 소켓만 사용합니다). |
| `initconvert-runner` | `run/finish/up/down`, `stop-exec`, `reload-exec`, `stop-atom`, `confine`, `accept/accept-finish`, `connection` | 생성된 s6 스크립트와 데몬이 호출합니다. systemd가 `fork()`와 `exec()` 사이에서 하는 일을 합니다. `stop-atom`은 longrun의 `UNIT.stop` oneshot의 `down`(그 `ExecStop=`)입니다. `confine UNIT -- COMMAND`는 s6가 직접 시작하는 프로그램에 유닛의 cgroup, 제한, 샌드박스를 적용합니다(`--bus=broker`의 시스템 버스). `accept`/`accept-finish`는 `Accept=yes` 소켓의 `run`/`finish`이고(s6-ipcserverd나 s6-tcpserverd를 exec합니다), 그 서버가 클라이언트마다 `connection`을 실행합니다. |
| `initconvert-timers` | `timer-run`, `path-run` | `.timer`(다음 실행 시각 계산)나 `.path` 유닛(inotify 감시) 하나를 s6 longrun으로 실행하고, 데몬에 유닛 시작을 요청합니다. |
| `initconvert-devices` | (없음) | s6 longrun `uinitconverter-devices`입니다. udev 데이터베이스와 udevd 이벤트를 읽고, 장치가 요청하는 유닛(`SYSTEMD_WANTS`)을 시작하라고 데몬에 요청합니다. uinitconverter 자체 D-Bus 인터페이스의 `StartWanted`(reload를 일으키지 않는 시작)를 씁니다. 데몬은 장치를 직접 감시하지 않습니다. |
| `initconvert` | 위의 모든 명령(`stop-atom`/`confine`/`accept`/`accept-finish`/`connection` 제외) | 사용자가 쓰는 명령(`/usr/bin/initconvert`)입니다. 해당 명령을 처리하는 도구를 실행하므로 `initconvert reload`도 그대로 동작합니다. `fdstore`와 `journal-relay`는 설치되어 있으면 독립 도구를 실행합니다. |
| | `log UNIT [-f]` | 서비스 로그를 보여 줍니다. 이 설치가 로그를 두는 곳에 따라 `journalctl -u`이거나, `JOURNAL=no`이면 s6-log 디렉터리에 대한 `tail`입니다. 유닛을 시작하거나 멈출 때는 `systemctl`이나 `s6-rc`를 씁니다. `initconvertd`는 데몬 역할만 합니다. |
| | `rc stop-starts` | `rc.shutdown`이 가장 먼저 하는 일입니다. 서비스를 시작하고 있는 `s6-rc` 변경(부팅의 것이나 데몬의 것)과 그 변경이 실행 중인 oneshot을 끝냅니다. 그동안 시작된 서비스는 s6-rc에 기록해 순서대로 `ExecStop=`과 함께 멈추게 하고, 준비되지 않은 것은 바로 멈춥니다. `--live DIR`는 다른 live 디렉터리용입니다(테스트). |
| | `rc start-before-network RUNLEVEL LIMIT_MS` | `rc.init`이 런레벨 변경보다 먼저 하는 일입니다. `network-pre.target`보다 먼저 시작할 서비스 가운데 RUNLEVEL에 있는 것을 올립니다([구현된 기능](#구현된-기능) 참고). `--live DIR`는 위와 같습니다(테스트). |
| | `rc stop-services` | `rc.shutdown`의 마지막 단계입니다. 모든 s6-rc 서비스를 3분 안에 멈추며, initconvertd와 그것이 필요로 하는 것(버스 포함)은 나머지가 모두 멈춘 뒤에 멈춥니다. `--live DIR`는 위와 같습니다. |
| | `rc stop-instances` | `rc.shutdown`(`initconvert rc shutdown`)이 그다음에 하는 일입니다. `dbus-send` 호출 하나로, s6-rc가 서비스를 멈추기 전에 그 서비스들 뒤에 순서가 잡힌 요청 시 인스턴스(`user@UID` 등)를 멈추라고 데몬에 요청합니다. |
| | `init` | s6 부팅 항목을 설정합니다([`initconvert init`이 하는 일](#initconvert-init이-하는-일) 참고). |
| | `--version` | 자신의 빌드와 설치된 각 도구의 빌드를 보여 줍니다. 본체 도구가 서로 다른 빌드이면 그 사실을 표시하고 종료 상태 1로 끝납니다. 도구마다 `--version`도 있습니다. |

본체 도구는 각각 RPM 패키지가 되고, 패키지끼리 `Requires`로 의존합니다. 소스는 작업공간
하나에 그대로 있으며, 라이브러리 크레이트(`uinitconverter-base`, `-install`, `-exec`, `-client`, `-version`)는
빌드할 때만 쓰이고 패키지가 되지 않습니다. 패키지 구성과 빌드 방법:
[packages/README.md](../packages/README.md).

**독립 도구** (각각 별도 프로젝트와 RPM):

| 프로젝트 | 역할 | 없으면 |
|---|---|---|
| `initconvert-fdstore` | `FDSTORE=` fd와 리스닝 소켓을 별도 프로세스에서 보관합니다. 설정 파일과 유닛 파일을 읽지 않습니다. | `initconvert init`이 진행하지 않습니다. [fd 저장소 규약](fdstore-protocol.md)을 지키는 다른 서버로 바꿀 수 있습니다. |
| `initconvert-journal-relay` | `JOURNAL=no`일 때 journald의 클라이언트 소켓(`/run/systemd/journal/socket`과 `stdout`)을 열고 받은 내용을 rsyslog로 전달합니다. `systemd --user`의 세션 버스인 dbus-broker는 이 소켓이 없으면 시작하지 않습니다. `journal-relay` 서비스가 소켓을 바인드하고 복사본을 fd 저장소에 두므로, 릴레이가 재시작해도 `socket`에 연결한 프로그램은 연결을 유지합니다. `stdout`에 열려 있던 스트림은 여전히 끊깁니다. 릴레이를 실행할 수 없는 동안(의도한 재시작을 포함해 10초 안에 3번 종료했거나 설치되어 있지 않을 때)에는 로그를 보내는 프로그램이 멈추지 않도록 서비스가 `socket`을 읽어서 버립니다. 계속 종료한 릴레이는 1분 뒤에 다시 시도합니다. | `JOURNAL=no`(기본값)에는 꼭 필요합니다. `JOURNAL=yes`에서는 영향이 없습니다. |

각각의 빌드·설치·실행 방법: [standalone/uinitconverter-fdstore](../standalone/uinitconverter-fdstore/README.md),
[standalone/uinitconverter-journal-relay](../standalone/uinitconverter-journal-relay/README.md).

### root로 실행되는 것

root가 필요 없는 프로세스는 각자의 전용 사용자로, 권한(capability) 없이 실행됩니다. 사용자는 패키지가
만듭니다(`/usr/lib/sysusers.d/uinitconverter*.conf`).

| 프로세스 | 사용자 | |
|---|---|---|
| `s6-log`: 서비스마다 하나와 s6의 통합 로거 | `uinitconverter-log`(`LOG_USER`) | 서비스가 출력하는 모든 내용을 읽습니다. `LOG_DIR` 아래의 디렉터리들을 소유하며, `LOG_DIR` 자체는 소유하지 않습니다. |
| `initconvert-journal-relay` | `uinitconverter-relay` | 모든 로컬 사용자가 보내는 내용을 읽습니다. root로 시작해서 소켓을 설정한 뒤 사용자를 바꿉니다. 릴레이를 대신해 읽는 프로세스도 같은 사용자로 실행됩니다. |
| `initconvert-fdstore` | `uinitconverter-fdstore` | 위와 같습니다. 소켓은 root만 쓸 수 있습니다. |

사용자가 없으면 그 프로세스는 root로 실행되고 로그에 그 사실을 남깁니다. 로거가 없으면 그 서비스도 시작하지
못하기 때문입니다. 업데이트하면 로거는 다음에 시작할 때, 통합 로거는 `initconvert init`을 실행하고 다시 부팅한
뒤에 바뀝니다.

나머지는 root로 실행됩니다.

| 프로세스 | 이유 |
|---|---|
| `s6-svscan`, `s6-supervise`, s6-rc와 s6-linux-init 자체의 서비스 | 모든 사용자의 프로세스를 시작하고 시그널을 보내며, s6-rc 변경을 실행합니다. |
| `initconvertd` | 서비스를 시작하고 멈추며 cgroup을 만듭니다. |
| `initconvert-runner run` | 스스로 서비스가 되거나, 그때를 기다립니다. cgroup과 샌드박스를 준비하고 `User=`로 바꿉니다. `user@UID`에서는 PAM 세션도 닫습니다. |
| `initconvert-runner notify-helper` | initconvertd가 믿는 유닛 상태(예: 시그널을 보낼 주 프로세스)를 기록하고, 너무 오래 걸리는 시작을 끝내며, `ExecStartPost=`를 실행합니다. 서비스가 보내는 내용을 읽으므로, 다른 사용자의 프로세스를 끝내는 데 필요한 `CAP_KILL`만 남깁니다. `ExecStartPost=`가 있으면 그 명령들이 끝난 뒤에 버립니다. |
| `initconvert-timers`, `initconvert-devices` | initconvertd에 유닛 시작을 요청하는데, 이것은 root만 할 수 있습니다. 다른 사용자로 실행하려면 initconvertd에 그 사용자를 위한 권한을 따로 만들어야 하지만, 이 프로그램들은 사용자의 입력을 읽지 않습니다. 시작한 뒤에는 권한(capability)을 모두 버립니다. `path-run`은 닫힌 디렉터리도 감시하므로 `CAP_DAC_READ_SEARCH`만 남깁니다. 여전히 root이므로 initconvertd에는 무엇이든 요청할 수 있습니다. |

udevd, rsyslog, earlyoom과 변환된 서비스는 Fedora의 유닛이 정한 사용자로 실행됩니다.

## 구현된 기능

**변환** (`.service` → longrun/oneshot, `.target` → bundle, `.timer`/`.path` → longrun, `.mount`/`.swap` → oneshot)
- `Requires=`, `Requisite=`, `BindsTo=`, 그리고 `After=`/`Before=`와 함께 쓰인 `Wants=`는 s6-rc 의존성이 됩니다. 타깃은 `Wants=` 대상을 모두 포함합니다.
- `.wants/`, `.requires/`, `.upholds/` 디렉터리, 별칭, 템플릿/인스턴스, 마스킹, 드롭인, 지정자(specifier). 드롭인과 이 디렉터리들은 유닛의 모든 이름에 대해 읽으며, 별칭도 포함합니다(`graphical.target`의 `default.target.wants/`, `gdm.service`의 `display-manager.service.d/`). 같은 이름의 파일이 여럿이면 systemd가 고르는 것을 씁니다. 유닛 자신의 이름이 별칭보다, `/etc`가 `/usr/lib`보다, 전체 이름이 템플릿과 `foo-.service.d/`보다 앞섭니다.
- 암묵적 의존성: `DefaultDependencies=` → `sysinit.target`, `Type=dbus` → `dbus.socket`. `DefaultDependencies=no`인 유닛도 부팅 때는 의존성 없이 `mount-api` 초기 단계(API 파일 시스템, `/run` 레이블 재지정) 다음에 시작합니다. rc.init이 부팅 변경보다 먼저 `mount-api`만 따로 s6-rc 변경으로 올리기 때문입니다. systemd의 PID 1이 어느 유닛보다 먼저 이것들을 준비하는 것과 같습니다. `BusName=`이 있는(다른 `Type=`의) 서비스도 `dbus.socket` 다음에 시작합니다. systemd는 이런 서비스를 버스 활성화로 시작하지만, 여기서는 소켓 유닛이 부팅 때 시작할 수 있기 때문입니다.
- 요구 관계가 없는 `After=`/`Before=`는 s6-rc 의존성이 되지 않습니다. 의존성으로 만들면 앞 유닛을 멈출 때 뒤 유닛도 멈추기 때문입니다. 부팅 때는 이런 순서 가운데 하나, 네트워크보다 먼저 시작하는 방화벽을 지킵니다. 생성기가 `network-pre.target` 바로 앞에 순서가 잡힌 서비스와, 그 서비스들보다 앞에 순서가 잡힌 서비스(`iptables`보다 먼저인 `ipset`)를 번호가 붙은 번들(`uinitconverter-before-network-000`, ...)로 씁니다. rc.init은 `sysinit.target` 다음, 부팅 변경 전에 그중 런레벨에 있는 것을 번들 순서대로 하나씩 올립니다. 비활성화된 것은 시작하지 않으며, 오프라인 업데이트에서는 이 단계가 없습니다. 한계:
  - 어떤 서비스든(`cloud-init-local`도) 모두 합쳐 30초를 받습니다. 넘으면 rc.init이 로그를 남기고 그것들 없이 부팅을 계속하므로, 네트워크가 필터 없이 올라옵니다. 멈춰 버린 시작을 끝내는 데 10초가 더 걸릴 수 있고, 부팅 변경이 그것을 다시 시작합니다.
  - 방화벽은 시작에 실패했더라도 그 유닛이 올라오면 올라온 것으로 봅니다. Fedora 45의 `firewalld.service`에는 `Type=`이 없어서 systemd에서와 같이 규칙을 읽기 전, 프로그램이 시작된 때 올라온 것이 됩니다.
  - `sysinit.target`은 시간제한 없이 올라오므로, 그 아래에서 멈춰 버린 유닛은 이제 그 유닛에 의존하지 않는 것(dbus, `sshd.socket`, `debug-shell` 등)도 붙잡습니다. tty9의 로그인은 그대로입니다.
  - initconvertd가 필요한 것은 부팅 변경에 맡깁니다(로그를 남깁니다). 모든 `.path`와 `.timer`에는 initconvertd가 필요하므로, `sysinit.target` 아래에 하나라도 있으면(clevis의 `clevis-luks-askpass.path`) 이 단계 전체가 빠집니다. `initconvert plan`이 이를 경고합니다.
  - reload 없이 `s6 set`으로 바꾸면, 그렇게 활성화한 방화벽은 여전히 먼저 시작하지만 그보다 앞에 순서가 잡힌 서비스보다 먼저일 수 있습니다. 그렇게 비활성화한 방화벽보다 앞에 순서가 잡힌 서비스는 여전히 일찍 시작합니다. 하나를 mask하면 그 번들 전체가 빠지므로 같은 번들의 나머지도 먼저 시작하지 않으며, unmask한 것도 먼저 시작하지 않습니다.
  - 다루지 않는 것: 나중의 시작, 네트워크 관리자 자체보다만 앞서거나(`Before=NetworkManager.service`) 자기 타깃을 통해 순서가 잡힌 방화벽, 그리고 `WantedBy=`나 `RequiredBy=network-pre.target`은 있지만 `Before=`가 없는 방화벽(systemd는 이런 유닛을 스스로 타깃 앞에 둡니다). 그 자체가 네트워크를 필요로 하거나 네트워크 뒤에 순서가 잡힌 서비스는 부팅 변경에 맡기고, 방화벽도 그것을 기다리지 않습니다(`initconvert plan`이 경고합니다). `.mount` 유닛과 `/etc/s6/sources`에 직접 둔 서비스도 기다리지 않습니다. 거기에 둔 방화벽은 먼저 시작하지 않고, 거기에 둔 네트워크 관리자는 네트워크 관리자로 알아보지 못합니다.
- 의존성 순환은 컴파일을 실패시키는 대신 끊고 보고합니다.
- `DEP_MAP`은 systemd 유닛을 직접 작성한 s6 서비스에 대응시킵니다. 예: `dbus.service` → `dbus`.
- 활성화된 `.socket`은 자신의 서비스도 함께 포함합니다. 소켓은 러너가 바인드하며, 이름 또는 `Service=`로 짝을 찾습니다. 부팅에서 소켓을 통해서만 포함되는 서비스(sockets.target이 `virtlogd.socket`을 요구하고 `virtlogd.service`를 요구하는 유닛은 없음)는 요청 시(on-demand) 서비스입니다. 러너는 소켓만 바인드하고 기다립니다(`run --on-demand`, `initconvert plan`의 "on demand").
- `Conflicts=`: 두 유닛이 모두 부팅 시 시작될 경우, 충돌 대상은 타깃에서 빠집니다(예: `getty@tty1.service`보다 `gdm.service`). 실행 중에는 유닛을 시작하거나 재시작할 때 충돌하는 유닛과, 자기 `Conflicts=`에 그 유닛을 적은 유닛을 멈춥니다.
- systemd와 같은 작업 부수 효과: 유닛을 멈추면 `PartOf=`, `BindsTo=`, `Requires=`로 그 유닛을 가리키는 실행 중인 유닛도 멈추고(데이터베이스 유닛과 요청 시 인스턴스 모두), 재시작하면 `PartOf=`로 가리키는 유닛도 재시작합니다. `StopWhenUnneeded=yes`인 실행 중 유닛은 그것을 필요로 하는(`Requires=`, `Requisite=`, `Wants=`, `BindsTo=`) 실행 중 유닛이 없어지면 멈추며, 작업으로 직접 시작한 직후에도 마찬가지입니다. 타깃의 상태는 타깃 자신의 것입니다. 멈춘 타깃은 그것이 불러온 유닛이 아직 실행 중이어도 비활성이고, 다시 시작하면 더 이상 활성이 아닌 원하는 유닛(이미 실행된 oneshot)을 다시 시작합니다. `STOPPING=1`을 보낸 `Type=notify` 서비스는 거기에 묶인 유닛과 함께 멈춥니다(gnome-session의 monitor가 세션을 이렇게 끝냅니다). `NotifyAccess=all`인 `Type=notify` 서비스는 podman의 quadlet 유닛처럼 `MAINPID=`로 주 프로세스를 넘길 수 있습니다(`podman run -d`는 conmon이 컨테이너를 실행하면 끝납니다). 이때 러너가 s6의 프로세스로 남아 현재 주 프로세스에 시그널을 전달하고, 그 프로세스가 끝나면 서비스도 끝납니다. 어떤 유닛의 시작이 대기 중일 때 같은 유닛을 또 시작하면 systemd처럼 그 작업에 합쳐져서, 다시 실행하지 않고 같은 결과를 받습니다(GNOME 리더와 `gnome-session-ctl` 둘이 `gnome-session-shutdown.target`을 동시에 시작합니다). systemd와 달리 재시작은 `Requires=`를 따라 전파되지 않습니다(dbus를 재시작하면 그것이 필요한 모든 것이 재시작되기 때문입니다).
- `s6-rc` 변경(부팅의 것이나 다른 유닛의 시작)이 기다리고 있는 유닛을 멈추면 systemd처럼 그 시작을 끝냅니다. `ExecStopPost=`은 실행하고 `ExecStop=`은 실행하지 않습니다. 계속 실행되는 서비스는 `inactive`, oneshot은 결과가 `signal`인 `failed`가 됩니다. 변경은 계속됩니다. 순서만 그 뒤인 유닛은 시작하고, 그 유닛을 요구하는 유닛은 시작하지 않습니다. 조건이 맞지 않은 유닛처럼, 멈춘 유닛은 다음 정지나 시작까지 s6-rc에 up으로 남습니다. 변경이 아직 시작하지 않은 유닛은 이 방법으로 멈출 수 없습니다.

**마운트, 스왑, path 유닛**
- `.mount`와 `.swap` 유닛은 `mount(8)`/`swapon(8)`을 실행합니다. 상태는 커널(`mountinfo`, `/proc/swaps`)에서 읽으므로, 누가 마운트했든 `systemctl status tmp.mount`가 정확합니다. `RequiresMountsFor=`는 해당 경로를 덮는 마운트 유닛에 대한 의존성이 됩니다. 그중 하나가 실패해서 아직 마운트되어 있지 않으면 `Requires=`처럼 유닛을 시작하지 않으며, 그 유닛을 시작하면 마운트를 다시 시도합니다.
- `.mount` 유닛의 `Where=`는 실제 경로여야 합니다. systemd처럼 경로의 구성 요소 중 하나라도 심볼릭 링크이면, root가 만든 링크라도 시작이 실패합니다(`/var/run/NAME`은 `/run/NAME`으로 쓰세요). 없는 디렉터리는 만들고, 마지막 디렉터리에는 `DirectoryMode=`를 적용합니다. `Where=`가 다른 사용자가 제어하는 디렉터리(홈 디렉터리, 서비스의 상태 디렉터리) 안에 있으면 확인한 바로 그 디렉터리에 마운트하므로, 그 사이에 그 사용자가 경로를 바꿔도 다른 곳에 마운트되지 않습니다. 이때 `mount(8)`은 root의 임시 위치(`/run/uinitconverter/mount.NAME`)에 마운트하고, 거기서 그 디렉터리로 연결합니다. 이런 디렉터리에서 마운트를 내릴 때도 확인한 디렉터리를 기준으로 커널에 직접 요청하며, 그래서 `umount.nfs` 같은 `umount.TYPE` 프로그램은 실행하지 않습니다.
- `.automount` 유닛은 부팅 시 바로 마운트됩니다(autofs는 지원하지 않습니다).
- `/etc/fstab`은 여전히 초기 부팅 서비스 `mount-fs`가 마운트하며, `local-fs.target`이 이를 포함합니다. 마운트 지점의 심볼릭 링크는 root의 것이고 root만 바꿀 수 있는 디렉터리에 있을 때만 따라갑니다. 다른 심볼릭 링크를 지나는 줄은 마운트하지 않고 로그에 남깁니다. 홈 디렉터리 안처럼 다른 사용자가 바꿀 수 있는 경로라면 확인한 바로 그 디렉터리에 마운트하므로, 그 사이에 경로를 바꿔도 다른 곳에 마운트되지 않습니다. 이런 경로는 미리 있어야 합니다(`X-mount.mkdir`로 만들지 않습니다).
- fstab의 네트워크 파일 시스템(NFS, CIFS, `_netdev`가 있는 줄)은 마운트하지 않습니다. `mount-fs`는 네트워크보다 먼저 실행되고, 이후에 fstab을 다시 읽는 것이 없습니다. `initconvert init`과 부팅 로그가 그런 줄을 알려 줍니다. 대신 `.mount` 유닛을 쓰고 `systemctl enable`로 켜십시오.
  ```ini
  # /etc/systemd/system/srv-nas.mount
  [Unit]
  Wants=network-online.target
  After=network-online.target
  [Mount]
  What=nas.example:/export
  Where=/srv/nas
  Type=nfs
  [Install]
  WantedBy=multi-user.target
  ```
- `.path` 유닛: `PathExists=`, `PathExistsGlob=`, `DirectoryNotEmpty=`(유닛이 비활성인 동안 다시 확인), `PathChanged=`, `PathModified=`(inotify), `MakeDirectory=`, `TriggerLimitBurst=`.

**타이머**
- `systemd.time(7)` 문법 전체를 지원하는 `OnCalendar=`: 요일, 목록, 범위, `/step` 반복, `~`(월말 기준 날짜), 축약형, `UTC` 또는 IANA 시간대. DST 변경 전후에는 systemd와 똑같이 동작합니다(건너뛴 시각은 실행하지 않고, 반복되는 시각은 한 번만 실행).
- `OnBootSec=`, `OnStartupSec=`, `OnActiveSec=`, `OnUnitActiveSec=`, `OnUnitInactiveSec=`.
- `Persistent=`(놓친 실행을 보충. systemd처럼 첫 시작 때부터 셉니다. 놓친 실행은 타이머가 시작할 때 바로 하며 `RandomizedDelaySec=`로 늦추지 않습니다), `RandomizedDelaySec=`, `FixedRandomDelay=`, `Unit=`.
- `systemctl list-timers`와 `systemctl status x.timer`가 다음/마지막 실행 시각을 보여줍니다. 부팅한 뒤 `Persistent=yes`인 타이머의 `LAST`는 부팅 전의 마지막 실행이고, 나머지는 systemd처럼 한 번 돌 때까지 비어 있습니다.

**실패 처리 방식.** s6-rc에는 약한(soft) 의존성이 없습니다. 번들에 의존한다는 것은
그 안의 모든 서비스에 의존한다는 뜻이므로, 요구 수준이 약한(wanted) 유닛 하나가 실패해도
그 뒤의 모든 것이 멈춥니다. 그래서 uinitconverter는 s6-rc를 순서 결정에만 씁니다.
- 모든 시작은 s6-rc에 성공으로 보고하고, 실제 결과(`failed`, `timeout` 등)는 따로 기록합니다.
- `Requires=`, `BindsTo=`, `Requisite=` 대상이 실패한 유닛은 시작하지 않으며, systemd처럼 작업 결과는 `dependency`가 됩니다.
- 유닛을 시작하면 실패했던 필수 유닛을 다시 시도하고, 이전에 조건 때문에 건너뛴 유닛은 조건을 다시 확인합니다.

**실행** (러너)
- `Type=simple|exec|notify|notify-reload|dbus|forking|oneshot|idle`. 유형마다 준비 완료(readiness) 신호를 s6의 notification fd에 연결합니다.
  systemd처럼 `$NOTIFY_SOCKET`에는 모든 사용자가 보낼 수 있고(데몬이 자신의 사용자로 바꾼 뒤에 `READY=1`을 보내기도 합니다), 다른 프로세스의 메시지는 받은 뒤에야 거부됩니다. 그래서 소켓 경로에는 시작할 때마다 새로 정하는 임의의 이름이 들어가며, uinitconverter는 이 경로를 다른 사용자에게 보여 주지 않습니다. 경로는 서비스의 환경 변수와 root만 읽을 수 있는 상태 파일에만 있습니다.
  경로를 아는 프로세스(서비스와 같은 사용자의 프로세스, 서비스의 환경 변수를 넘겨받은 프로세스)는 여전히 그 서비스 하나의 메시지 처리를 막을 수 있습니다(시작 제한 시간은 그대로 지켜집니다). 경로를 다른 사용자에게 드러내는 프로그램도 있습니다. podman은 컨테이너의 `conmon` 명령줄에 경로를 넣는데 이것은 모든 사용자가 읽을 수 있고(`Type=notify` 유닛에서 root로 실행하는 컨테이너), `JOURNAL=yes`에서는 코어 덤프의 저널 항목에 종료된 프로세스의 환경 변수가 들어가 시스템 저널을 읽을 수 있는 사용자가 볼 수 있습니다. `RUN_DIR`이 길어서 경로가 100바이트 이상이 되면 추상 소켓을 쓰는데, 그 이름은 모든 사용자가 `/proc/net/unix`에서 읽을 수 있습니다(기본값 `/run/uinitconverter`에서는 해당하지 않습니다).
- `ExecStartPre/Post`, `ExecCondition`, `ExecStop`, `ExecStopPost`, `ExecReload`와 `-@+!:` 접두사, `$VAR`/`${VAR}` 확장(`$VAR`은 systemd처럼 값 안의 따옴표와 백슬래시를 지켜 단어로 나눕니다).
- `User=`, `Group=`, `SupplementaryGroups=`. `DynamicUser=`는 영구 시스템 사용자로 근사하고, systemd에서 함께 적용되는 보호(`NoNewPrivileges=`, `RestrictSUIDSGID=`, `ProtectSystem=strict`, `ProtectHome=read-only`, `PrivateTmp=`)도 적용합니다. 상태, 캐시, 로그 디렉터리는 0700입니다.
  systemd처럼 시작할 때 사용자를 확인합니다. 정지할 때 이미 사라진 사용자(GDM의 greeter 사용자)는
  그 사용자로 실행할 ExecStop*= 명령만 실패시키고(217/USER) 정지 자체는 막지 않습니다.
- `PAMName=`: systemd처럼 PAM 세션을 열고 자식 프로세스에서 서비스를 실행한 뒤, 종료되면 세션을 닫습니다. libpam은 실행 시점에 불러옵니다. `Type=forking`, `Type=oneshot`, `Accept=yes` 연결에서는 효과가 없으며, 보고서에 나옵니다.
- 서비스 옆에서 실행되는 명령(`ExecReload=`, `ExecStop=`)은 systemd처럼 서비스 cgroup 아래의 `.control`에서 실행되고, 서비스와 함께 끝납니다. cgroup을 만들거나 들어갈 수 없는 서비스는 시작하지 않습니다.
- `Delegate=`와 `DelegateSubgroup=`: 유닛의 cgroup을 서비스 사용자에게 위임합니다(`systemd --user`에 필요).
- `Environment=`, `EnvironmentFile=`(와일드카드 제외), `PassEnvironment=`, `UnsetEnvironment=`, `WorkingDirectory=`, `RootDirectory=`, `UMask=`, `Nice=`, `OOMScoreAdjust=`, `Limit*=`.
  root만 바꿀 수 있는 `EnvironmentFile=`은 명령마다 샌드박스, `RootDirectory=`, 사용자 전환 전에 root로 읽습니다. 그래서 서비스 사용자가 읽을 수 없는 파일(`root:root` 0600)이어도 됩니다.
  root만 바꿀 수 있는 파일이란 다른 사용자가 (ACL로도) 쓸 수 없는 root 소유의 일반 파일로, 경로의 모든 디렉터리도 그렇고 심볼릭 링크는 모두 root의 것인 파일입니다. `RootDirectory=`가 있으면 호스트의 파일을 씁니다.
  systemd와 달리 그 밖의 파일은 샌드박스와 `RootDirectory=` 안에서 서비스 사용자로 읽습니다.
  선택적 파일(`-`)이 있지만 읽거나 해석할 수 없으면 건너뛰고, 러너가 명령마다 한 줄을 로그에 남깁니다(`EnvironmentFile=-PATH skipped: ERROR`). 파일이 없으면 로그 없이 건너뜁니다.
  따라서 파일이나 경로의 디렉터리, 심볼릭 링크를 root가 아닌 사용자도 바꿀 수 있고(`/var/tmp`, 서비스의 `StateDirectory=`) 서비스 사용자가 그 파일을 읽을 수 없으면, 서비스는 여전히 선택적 파일의 옵션 없이 시작될 수 있습니다. 그런 파일을 `InaccessiblePaths=`가 가리면, root로 남는 서비스는 로그 없이 빈 파일로 읽습니다.
- `Runtime/State/Cache/Logs/ConfigurationDirectory=`. 경로 중간의 심볼릭 링크는 링크와 그 디렉터리가 root의 것이고 다른 사용자가 그 디렉터리에 쓸 수 없을 때만 따라갑니다. 그 링크가 다시 거쳐 가는 링크도 모두 그래야 하며, 아니면 시작이 실패합니다. `ConfigurationDirectoryMode=`는 시작이 새로 만든 디렉터리에만 적용합니다.
- `RootDirectory=`: `ProtectSystem=` 같은 설정과 `+` 경로는 그 안의 경로가 아니라 호스트의 경로에 적용되며, 보고서에 나옵니다.
- `StandardInput/Output/Error=`(null, tty, file:, append:, truncate:. systemd와 달리 파일 경로의 심볼릭 링크는 링크와 그 디렉터리가 root의 것이고 다른 사용자가 그 디렉터리에 쓸 수 없을 때만 따라가며, 아니면 시작이 실패합니다), `TTYPath=`, 그리고 getty 계열 유닛(`getty@`, `serial-getty@`, `kmsconvt@`, `console-getty`, `container-getty@`)의 콘솔 설정을 systemd처럼 지원합니다. `TTYVHangup=`, `TTYReset=`(프로그램 시작 전과 종료 뒤에 줄 설정을 정상값으로 돌리고, 배타 모드를 풀고, VT를 텍스트 모드로 돌립니다), `TTYVTDisallocate=`(프로그램이 끝나면 VT를 스크롤백과 함께 해제하고, 화면에 보이는 VT라면 화면과 스크롤백을 지웁니다), `UtmpIdentifier=`/`UtmpMode=`(시작할 때 `/run/utmp`와 `/var/log/wtmp`에 `INIT_PROCESS` 기록을, 프로그램이 끝날 때 `DEAD_PROCESS` 로그아웃 기록을 씁니다. 그래서 `last`에 텍스트 콘솔 로그아웃이 나옵니다). 하지 않는 것: 프로그램이 끝난 뒤 tty 소유권을 root:tty로 돌리는 일(agetty가 다시 시작할 때 합니다).
- `Accept=no` 소켓 활성화: `ListenStream/Datagram/SequentialPacket/FIFO/Special`와 `LISTEN_FDS`, `LISTEN_PID`, `LISTEN_FDNAMES`. 소켓이 있는 서비스가 정상 종료하면 systemd처럼 소켓에 다음 활동이 있을 때 다시 시작됩니다(systemd-rfkill은 할 일이 없으면 종료합니다). `.socket`을 시작하면(`systemctl start`, udev의 `SYSTEMD_WANTS`) 그 서비스가 소켓과 함께 시작됩니다. `RemoveOnStop=`은 재시작이 아니라 정지할 때만 소켓 파일을 지웁니다. systemd와 달리 유닉스 소켓, `ListenFIFO=`, `ListenSpecial=`의 상위 경로에 있는 심볼릭 링크는 링크와 그 디렉터리가 root의 것이고 다른 사용자가 그 디렉터리에 쓸 수 없을 때만 따라가며, 아니면 시작이 실패합니다. `Symlinks=`도 같지만, 이때는 로그에 남기고 그 링크만 만들지 않습니다.
- `BindToDevice=`는 소켓 유닛의 IP 소켓을 한 인터페이스로 제한합니다(`Accept=no`와 `Accept=yes` 모두). systemd가 인터페이스의 device 유닛을 기다리듯 시작할 때 인터페이스를 기다립니다(최대 45초, `TimeoutStartSec=`를 넘지 않음). 그때까지 없거나 커널이 거부하면 시작이 실패하고 아무것도 열리지 않습니다. 인터페이스 이름이 될 수 없는 값도 시작이 실패합니다(systemd는 그 값을 무시하고 모든 인터페이스에서 엽니다). 서비스의 소켓 유닛 중 하나라도 이 설정이 있으면, 재시작 후에도 유지되는 IP 소켓은 지금 유닛들이 정한 것(이름, 종류, 주소, 인터페이스)과 같아야 합니다. `BindToDevice=`가 설정되거나 바뀌었거나 포트가 다른 유닛으로 옮겨져 하나라도 다르면 그 서비스의 소켓을 모두 새로 엽니다. 이 설정이 있는 마지막 유닛에서 설정을 빼면 서비스를 멈췄다가 다시 시작해야 적용됩니다. 인터페이스를 지웠다가 다시 만들면(`wg-quick down`과 `up`) 서비스를 재시작해야 합니다(`Accept=yes`는 소켓을).
- `.socket` 유닛의 `IPAddressDeny=`, `IPAddressAllow=`, `RestrictNetworkInterfaces=`, `IPIngressFilterPath=`, `IPEgressFilterPath=`(드롭인 포함. 빈 값을 지정하면 취소됩니다)는 강제되지 않습니다. 그래서 이 중 하나가 있고 IP 주소나 포트를 하나라도 여는 유닛은 유닉스 소켓까지 포함해 아예 열지 않습니다. `initconvert plan`은 그 유닛을 설정 이름과 함께 건너뛴 유닛으로 보여 주며, 나머지 유닛은 평소대로 생성되고 시작됩니다. `Accept=no`이면 그 소켓을 받을 서비스(소켓을 `Requires=` 등으로 요구하거나, 소켓이 활성화되었거나, 직접 시작된 경우)는 소켓 없이 실행되지 않고 같은 메시지와 함께 시작에 실패하며, 소켓에 대한 `systemctl start`는 오류가 됩니다. 서비스의 `Sockets=`에만 이름이 있는 소켓은 이 설정이 없어도 열리지 않으며, 그 서비스는 소켓 없이 시작됩니다. `Accept=yes`이면 그 소켓의 s6 서비스가 없습니다. 그 소켓을 요구하는 다른 유닛은 건너뛴 다른 소켓과 마찬가지로 소켓 없이 시작됩니다. 설정을 추가할 때 이미 열려 있던 소켓은 바로 닫히지 않습니다. `Accept=no`이면 `systemctl daemon-reload`를 실행한 다음 소켓을 재시작하세요. 포트가 닫히고 그 서비스는 `failed`가 됩니다. `Accept=yes`이면 소켓을 멈춘 다음 `systemctl daemon-reload`를 실행하세요. 실행 중인 것을 멈추게 될 reload는 실행 중인 시스템에 적용되지 않습니다(아래 "reload는 실행 중인 서비스를 재시작하지 않습니다" 참고). 여기서는 이 설정이 있는 `Accept=yes` 소켓이나, 소켓만이 불러오는 인스턴스 서비스(`NAME@x.service`)가 실행 중인 경우입니다. 그러면 이런 소켓은 모두 재시작해도 다음 부팅까지 모든 주소에 열려 있으니, reload가 로그에 적은 것을 멈추고 `systemctl daemon-reload`를 다시 실행하세요. 접속할 수 있는 주소를 제한하려면 방화벽을 쓰거나, 서비스가 포트를 직접 열면 서비스에 이 설정을 넣으세요. 유닉스 소켓, FIFO 등만 여는 유닛은 그대로 엽니다. 거기서는 이 설정이 효과가 없으며, `initconvert plan`이 무시된다고 알려 줍니다.
- `ListenStream=` 하나인 `Accept=yes`, 유닉스 경로(예: `polkit-agent-helper.socket`)나 IP 포트(예: `sshd.socket`): 소켓이 따로 s6 서비스가 되어 `s6-ipcserverd`(유닉스)나 `s6-tcpserverd`(TCP, 선택 패키지 s6-networking)가 연결을 받고, 연결마다 템플릿의 인스턴스를 systemd와 같은 이름(`NAME@N-PID-UID.service` 또는 `NAME@N-LOCALIP:PORT-REMOTEIP:PORT.service`)으로 하나씩 시작합니다. TCP 인스턴스는 `REMOTE_ADDR`와 `REMOTE_PORT`도 받습니다. 인스턴스는 연결을 fd 3(`LISTEN_FDS=1`, `LISTEN_FDNAMES=`는 소켓의 `FileDescriptorName=`이거나 `connection`. `journalctl` 같은 systemd의 varlink 서비스는 이름이 `varlink`인 fd에서만 응답합니다)으로 받고, `StandardInput=`/`StandardOutput=socket`이면 표준 입출력으로도 받습니다. 템플릿의 사용자, 샌드박스, cgroup으로 `ExecStartPre=`, `ExecStart=`, `ExecStartPost=`, `ExecStop=`, `ExecStopPost=`를 실행합니다. 템플릿은 `Type=simple`, `exec`, `oneshot`만 됩니다. `MaxConnections=`(기본 64)와 `MaxConnectionsPerSource=`는 서버의 `-c`/`-C`가 되며 최대값은 유닉스 소켓이 1000, TCP가 16384입니다. `s6-tcpserverd`가 없으면 TCP 소켓은 생성되지 않고 `initconvert plan`이 그렇게 알려 줍니다. `systemctl status`에 `Accepted:`와 `Connected:`가 나옵니다. 연결이 실행되는 동안 그 인스턴스는 다른 유닛과 같습니다. `systemctl list-units`에 나오고, `systemctl status`에 주 프로세스가 보이며, `systemctl stop`은 `KillSignal=`을 보내고(`TimeoutStopSec=` 뒤에는 SIGKILL) `ExecStopPost=`를 실행합니다. systemd처럼 SIGTERM, SIGHUP, SIGINT, SIGPIPE로 끝난 주 프로세스는 성공으로 칩니다. 소켓을 멈춰도 systemd처럼 실행 중인 연결은 그대로 둡니다. 바인드할 수 없는 소켓(`sshd.service`가 22번 포트를 잡고 있을 때의 `sshd.socket`. `Conflicts=`는 강제되지 않습니다)은 `failed`가 되며, 다시 시작할 때까지 재시도하지 않습니다.
- 부팅 때의 요청 시 활성화: 요청 시 서비스는 systemd에서처럼 소켓에 첫 활동이 있을 때까지 `inactive`입니다(iscsid, libvirt 데몬들, cupsd, dmeventd, hostnamed). 그때 자신이 요구하는(`Requires=`/`BindsTo=`/`Wants=`) 요청 시 서비스 중 아직 기다리는 것도 시작합니다. 작업으로 시작하면(`systemctl start`, 의존성, D-Bus 활성화, `.path` 유닛) 바로 실행되고, 한 번 실행된 서비스를 s6가 다시 시작할 때(`Restart=`, `systemctl restart`)도 기다리지 않습니다. `systemctl stop` 뒤에는 이전처럼 소켓이 닫힙니다. 소켓은 fd 저장소가 보관합니다.
- `Restart=`(모든 모드), `RestartSec=`, `SuccessExitStatus=`, `RestartPrevent/ForceExitStatus=`, `StartLimitBurst/IntervalSec=`(`[Unit]`에서는 Fedora의 intel_lpmd.service처럼 옛 이름 `StartLimitInterval=`도 됩니다). 시작 제한은 s6-supervise가 직접 남기는 기록인 서비스의 death tally를 셉니다(`s6-svdt`로 볼 수 있고, `systemctl reset-failed`가 `s6-svdt-clear`로 지웁니다). 원인과 상관없이 간격 안에 burst보다 많이 죽으면 서비스를 포기합니다. systemd가 모든 시작을 세는 것과 같습니다. `systemctl start`는 systemd처럼 첫 시도의 결과로 끝나고, `RestartSec=`을 기다리는 서비스를 정지하거나 시작하면 바로 처리됩니다.
- gen이 s6용으로 쓰는 스크립트(`run`, `finish`, s6-log 로거)는 직접 작성한 스크립트처럼 execline입니다. 서비스를 시작할 때 셸이 실행되지 않습니다.
- `OnFailure=`, `OnSuccess=`, `SuccessAction=`, `FailureAction=`(reboot/poweroff/halt).
- `FDSTORE=1` / `FileDescriptorStoreMax=`: 저장된 fd를 보관했다가 재시작 후 돌려줍니다(journald와 logind가 사용). 리스닝 소켓도 같은 방식으로 보관하므로 서비스를 재시작해도 열린 채로 유지됩니다. 저장소는 별도의 s6 서비스(`initconvert-fdstore`나 [규약](fdstore-protocol.md)을 지키는 다른 서버)이므로 initconvertd를 다시 시작해도 fd가 남습니다. `FileDescriptorStoreMax=`가 있는 서비스는 이 서비스 다음에 시작됩니다. 저장된 fd 때문에 저장소가 응답하지 못할 수 있지만(`close()`가 막히는 경우) initconvertd는 멈추지 않습니다. 중지는 유닛의 fd가 버려지기를 최대 5초(저장소가 요청 하나에 응답하지 않은 뒤로는 0.2초) 기다리고, 그 안에 버려지지 않은 fd는 저장소가 다시 동작할 때, 유닛의 다음 시작이 fd를 받기 전에 버려집니다. 저장소가 필요한 시작은 `TimeoutStartSec=`이 지나면 실패합니다.
- `TimeoutStartSec=`는 러너가 직접 적용합니다. 제한 시간을 넘기면 시작이 실패하고 서비스는 종료됩니다. 서비스가 시간을 계속 늘리면(`EXTEND_TIMEOUT_USEC=`) 시작은 이어질 수 있지만, s6-rc는 `TimeoutStartSec=`보다 10분 넘게 기다리지 않습니다. 그 뒤에는 시작과 별개로 변경이 계속됩니다.
- `TimeoutStartSec=`와 `TimeoutStopSec=`의 기본값은 Fedora의 systemd와 같은 45초입니다(`.mount`와 `.swap`은 90초). `system.conf`의 `DefaultTimeout*Sec=`는 읽지 않으므로, 더 긴 시간이 필요하면 유닛이나 드롭인에 적으십시오. `TimeoutStopSec=`는 `ExecStop=`의 명령 전체, 주 프로세스의 종료, `ExecStopPost=`의 명령 전체에 각각 적용됩니다(systemd는 명령마다). 시간이 지나면 그 목록의 남은 명령은 `-`가 붙었어도 실행하지 않습니다. 남은 프로세스는 `ExecStopPost=` 앞뒤로 2초를 기다린 뒤 강제로 끝냅니다. 그래도 멈추지 않는 인스턴스는 정지 작업의 결과가 `timeout`이 되고 실행 중으로 남습니다.
- `RemainAfterExit=yes`는 `Type=simple`, `exec`, `idle`, `forking`에서도 동작합니다. 주 프로세스가 정상으로 끝나면 `active (exited)`로 남고, `ExecStop=`은 정지할 때 `$MAINPID` 없이 실행됩니다(libvirt-guests, rpc-statd-notify). `Type=notify`, `dbus`나 `PAMName=`이 있는 서비스에는 적용되지 않습니다.
- 출력은 서비스마다 있는 s6-log 디렉터리로 보냅니다(기본값인 `JOURNAL=no`. `initconvert log UNIT`으로 봅니다). `JOURNAL=yes`이면 stdout 스트림 프로토콜을 통해 **systemd-journald**로 보냅니다(PID 1이 하는 방식 그대로). 이때는 journald가 cgroup으로 유닛을 식별하므로 `journalctl -u UNIT`과 `systemctl status`의 로그 줄이 동작합니다.
- 조건과 단언: 경로, 커널 명령줄, 가상화, 보안 등에 대한 `Condition*=`/`Assert*=`.
- `systemctl set-property`(`SetUnitProperties`): 실행 중인 유닛의 `CPUWeight=`, `IOWeight=`, `MemoryMin=`, `MemoryLow=`를 그 유닛의 cgroup에 바로 적용합니다. uresourced가 이 방법으로 활성 사용자의 세션에 더 높은 CPU, I/O 가중치를 주고 메모리 250 MB를 지켜 줍니다. `--runtime` 없이도 유닛이 멈출 때까지만 유지됩니다. `/etc/systemd/system.control`에 쓰지 않고, 거기 있는 것도 읽지 않습니다(uresourced는 시작할 때마다 값을 다시 설정합니다). `Markers=`를 뺀 다른 설정은 거부하므로 drop-in을 쓰세요.
- systemd와 같은 경로(`system.slice/<unit>`)의 cgroup v2, `KillMode=`, `MemoryMax/High`, `CPUQuota/Weight`, `TasksMax`, `IOWeight`. `Slice=`로 지정한 슬라이스의 유닛 파일과 드롭인에 적은 제한도 적용하며(Fedora의 `user-.slice.d`는 모든 사용자에게 `TasksMax=33%`를 줍니다), 그 위의 슬라이스도 같습니다. 슬라이스의 제한은 cgroup을 만들 때 적용합니다. 따라서 바꾼 제한은 슬라이스가 없어졌다가 다시 만들어진 뒤에, `system.slice`라면 재부팅 뒤에 효과가 있습니다. 슬라이스의 `DevicePolicy=`, `DeviceAllow=`, `IPAddressDeny=`, `MemorySwapMax=`는 적용하지 않으며, 변환 보고서에 경고로 남깁니다(템플릿의 인스턴스는 보고서에 없습니다). `MemoryPressureWatch=`/`MemoryPressureThresholdSec=`에 따라 systemd처럼 서비스에 `MEMORY_PRESSURE_WATCH`/`MEMORY_PRESSURE_WRITE`를 줍니다(cgroup의 `memory.pressure`, `off`이면 `/dev/null`). 이 변수가 없으면 sd-event를 쓰는 데몬이 /proc/pressure를 찾는데, 일부(systemd-hostnamed)는 SELinux가 이를 거부합니다.
- 샌드박스: `PrivateTmp`, `ProtectSystem`, `ProtectHome`, `Read{Write,Only}Paths`, `InaccessiblePaths`, `NoNewPrivileges`, `CapabilityBoundingSet`, `AmbientCapabilities`, `PrivateDevices`, `PrivateNetwork`, `PrivateIPC`, `PrivateMounts`, `ProtectKernelTunables`, `ProtectKernelModules`, `ProtectKernelLogs`, `ProtectControlGroups`, `ProtectClock`, `ProtectHostname`, `ProtectProc`, `ProcSubset`, `PrivateUsers`(`self`, `identity`, `full`. `managed`는 systemd-nsresourced가 필요하므로 `self` 매핑을 씁니다. 네임스페이스를 만들 수 없으면 유닛이 시작되지 않으며, 사용자 네임스페이스가 없는 커널만 예외입니다). 마운트(리눅스 5.12 이상), capability 제거, 시스템 콜 필터, 암묵적인 `NoNewPrivileges=`는 systemd와 같습니다. `PrivateNetwork=`는 꺼 두지 않는 한 `PrivateMounts=`도 함께 적용하고, 새 네트워크 네임스페이스에 맞춰 `/sys`를 다시 마운트하며 그 아래의 마운트는 유지합니다. 다시 마운트하지 못해도 서비스는 시작하고 그 사실을 로그에 남깁니다. 차이점: 유닛의 각 프로세스(`ExecStartPre=`, 주 프로세스, `ExecStop=`)가 네트워크/IPC/UTS 네임스페이스를 따로 받습니다(systemd는 유닛마다 하나를 공유). `ProtectControlGroups=private|strict`는 cgroup 트리를 읽기 전용으로만 만듭니다(cgroup 네임스페이스 없음). 나머지 지시어는 보고서에 "ignored"로 표시됩니다.
- seccomp: `SystemCallFilter=`, `SystemCallErrorNumber=`, `SystemCallArchitectures=`. systemd의 시스템 콜 그룹(`@system-service` 등, `systemd-analyze syscall-filter`에서 만든 `crates/uinitconverter-exec/src/syscall-groups.txt`)을 씁니다. 또한 `RestrictAddressFamilies=`, `RestrictNamespaces=`, `MemoryDenyWriteExecute=`(커널에 `PR_SET_MDWE`가 있으면 systemd처럼 그것을 사용), `LockPersonality=`, `RestrictRealtime=`, `RestrictSUIDSGID=`를 systemd와 같은 규칙과 errno로 적용합니다. systemd와 마찬가지로 `RestrictAddressFamilies=`는 i386 ABI에는 적용되지 않습니다(`socket()`이 `socketcall()`을 거침). libseccomp는 실행 중에 불러옵니다.
- cgroup BPF: `DevicePolicy=`, `DeviceAllow=`(`/dev/` 노드, 그리고 /proc/devices의 `char-`/`block-` 분류, 글롭 포함. `PrivateDevices=`는 `DevicePolicy=closed`를 뜻함), `IPAddressDeny=`, `IPAddressAllow=`(주소, 프리픽스, `any`, `localhost`, `link-local`, `multicast`). systemd처럼 러너가 직접 조립한 eBPF 프로그램(`sd_devices`, `sd_fw_ingress`, `sd_fw_egress`)을 유닛의 cgroup에서 아무것도 실행되기 전에 붙입니다. 커널이 거부한 프로그램은 시작을 실패시키지 않고 로그만 남깁니다(`... not enforced: ...`). 차이점: 주소 목록을 BPF 맵 대신 프로그램 안에 넣어 컴파일하고, 슬라이스에 설정한 목록은 적용하지 않습니다. `.socket` 유닛의 목록은 위 소켓 활성화 부분의 `IPAddressDeny=`를 보세요.
- SELinux는 systemd에서와 같습니다. s6 트리 전체가 `init_t`로 실행되므로(정책 모듈 `dist/selinux/uinitconverter.cil`) 서비스는 각자의 도메인(`chronyd_t`, `xdm_t` 등)으로 들어가고, `user@.service`는 `systemd --user`를 사용자 도메인에서 시작할 수 있습니다. `RuntimeDirectory=` 등의 디렉터리와 소켓 파일은 file_contexts의 레이블을 받고, 소켓 유닛의 소켓은 그것을 쓰는 서비스의 레이블을 가집니다.

**D-Bus API** (`systemctl`과 라이브러리가 호출하는 것)
- 작업: `Start/Stop/Restart/TryRestart/Reload/ReloadOrRestart…Unit`, `JobNew`/`JobRemoved` 시그널, systemd의 작업 결과(`done`, `failed`, `dependency`, `timeout`). isolate도 지원합니다. `AllowIsolate=yes`인 타깃만 isolate할 수 있고(아니면 systemd처럼 `NoIsolation`), `IgnoreOnIsolate=yes`이면서 올라가 있는 유닛은 그대로 둡니다(예: `rpc-statd.service`). isolate는 그런 유닛을 선택에 넣고 `s6-rc -p -u change`를 실행합니다.
- 조회: `GetUnit`, `LoadUnit`, `GetUnitByPID`, `GetUnitByPIDFD`(polkitd가 호출자마다 묻습니다), `ListUnits*`, `ListJobs`, `GetUnitProcesses`. Unit, Service, Target, Scope, Job 속성을 제공하며 `GetAll("")`도 지원합니다. 순서는 systemd 262와 같습니다(Unit 인터페이스가 먼저, 그다음 각 인터페이스의 순서. `systemctl show -p A,B`는 이 순서로 출력합니다). 상태가 바뀌는 모든 유닛에 대해 `PropertiesChanged`(`ActiveState`, `SubState`)를 1초 안팎에 보내며, 그 유닛에 작업이 없을 때(종료한 서비스, `Conflicts=`나 `PartOf=`로 멈춘 유닛)도 마찬가지입니다. 목록을 받는 조회 메서드는 이름, 패턴, 상태가 4096개를 넘는 목록, 255바이트를 넘는 패턴이나 상태, 합쳐서 4096바이트를 넘는 `[`가 든 패턴(비교가 가장 느립니다)을 거부합니다(`LimitsExceeded`). `ListUnitsByNames`는 두 번 준 이름을 한 번만 보여 줍니다. 다른 메서드와 마찬가지로, 동시에 많이 호출하면 여전히 데몬이 느려질 수 있습니다. root가 아닌 사용자는 256개까지 동시에 호출할 수 있습니다. `Conditions`와 `Asserts`는 마지막 시작 때의 결과를 보여 주며(시작한 적이 없으면 0), 읽을 때 검사하지 않습니다. 호출자의 `/proc`가 다른 사용자의 프로세스를 숨기면(`hidepid=`, `ProtectProc=`) `GetUnitProcesses`도 그 명령줄을 빼고 답합니다.
- 유닛 파일: `Enable/Disable/Reenable/Mask/Unmask/Preset*UnitFiles`, `GetUnitFileState`, `ListUnitFiles*`, `Get/SetDefaultTarget`.
- 매니저: `Reload`/`Reexecute`(s6 데이터베이스 재생성 및 갱신), `KillUnit`, `ResetFailed*`, `Set/UnsetEnvironment`, `PowerOff/Reboot/Halt`.
- 서비스가 실행하는 유닛은 그 s6-rc 데이터베이스를 만들 때 쓴 유닛입니다. systemd가 `daemon-reload` 전까지 읽어 둔 유닛을 실행하는 것과 같습니다. gen이 각 유닛을 데이터베이스에 쓰고(longrun은 자기 `data/unit`, 나머지 유닛과 인덱스는 세트에서 `usable`이고 실행되지 않는 `uinitconverter-units` 서비스의 `data/`), 러너, 타이머, initconvertd가 라이브 데이터베이스에서 읽습니다. `systemctl daemon-reload` 없이 고친 유닛 파일은 다음 시작에도, `systemctl show`가 보여 주는 것에도 영향을 주지 않으며, `systemctl status`는 유닛 파일이 디스크에서 바뀌었다고 경고합니다(`NeedDaemonReload`, 읽은 파일의 경로와 수정 시각으로 판단). 데이터베이스에 없는 유닛은 systemd가 아무 유닛이나 읽듯 필요할 때 디스크에서 읽고, 다음 reload까지 유지합니다. 되돌린 부팅(`uinitconverter.db=previous`)은 이전 데이터베이스의 유닛을 실행하고 그 인덱스를 읽습니다. 데몬이 데이터베이스 밖에서 시작하는 유닛(`user@UID.service` 같은 템플릿 인스턴스, `systemd-run` 유닛, 손으로 시작한 소켓)은 시작할 때 `RUN_DIR/units/ID/snapshot`에 쓰고, reload할 때마다 다시 읽습니다. 손으로 쓴 s6 서비스(`dist/s6`)의 `confine` 명령은 데이터베이스에 없는 유닛이라 유닛 파일을 읽습니다. 라이브 데이터베이스가 없거나 옛 버전이 만든 것이면 전처럼 유닛 파일을 읽습니다.
- 패키지 설치와 업데이트: systemd RPM의 파일 트리거가 `systemctl daemon-reload`를 실행하고, 이것이 s6 데이터베이스를 재생성하므로 새로 설치된 유닛은 바로 s6 서비스가 됩니다(dnf, GNOME 소프트웨어, PackageKit 모두 같습니다). 새 서비스는 systemd의 preset이 정한 대로 s6 세트에서 활성 또는 비활성으로 시작합니다. 업데이트 때는 패키지 스크립틀릿이 유닛에 `Markers=+needs-restart`/`+needs-reload`를 표시하고(`SetUnitProperties`), 이어서 `systemctl enqueue-marked`(`EnqueueMarkedJobs`)가 실행 중인 유닛을 systemd처럼 재시작하거나 다시 읽게 합니다. 이때 그 유닛들 사이의 `After=`/`Before=` 순서를 따릅니다(tuned-ppd는 tuned 다음). 서비스의 러너가 바인딩하는 소켓(cups.socket, cockpit.socket)이 표시되면 그 서비스를 재시작하며, 서비스도 표시되어 있어도 한 번만 재시작합니다. 사용자 유닛의 경우 파일 트리거가 `user@*.service`를 reload하고(사용자 매니저가 `ReloadSignal=`을 받아 다시 실행됩니다. 모든 `Type=notify-reload`와 마찬가지로 reload는 `RELOADING=1`/`READY=1`을 기다립니다), 각 사용자 매니저에서 `systemctl --user -M UID@ enqueue-marked`를 실행합니다. 이것은 `systemd-run --pipe`(표준 입출력을 파일 디스크립터로 전달)와 `systemd-stdio-bridge`를 거칩니다.
- 임시(transient) 유닛: `.scope`와 `.slice` 유닛에 대한 `StartTransientUnit`(`PIDs` 또는 `PIDFDs`; logind, podman, flatpak이 사용). `AttachProcessesToUnit`, `Scope.Abandon`, 참조 카운트 호출(수락만 함)도 지원합니다. scope와 slice는 `/run/uinitconverter/units`에 기록되므로 다시 시작한 데몬이 인계받습니다(세션 scope가 계속 동작합니다). scope나 slice를 제한하는 설정(`DevicePolicy=`, `DeviceAllow=`, `IPAddressDeny=`, `MemoryMax=`, `TasksMax=` 등)은 적용하지 않습니다. machined, libvirt, 컨테이너 도구가 이런 설정을 보내고 성공을 기대하므로 설정 없이 시작하고, initconvertd가 어떤 설정인지 로그에 남깁니다(`... not applied to a scope: ...`).
- **`systemd-run`**: 보조 유닛을 포함한 임시 `.service`, `.timer`, `.path` 유닛(`--on-calendar`/`--on-active`는 타이머와 서비스를 함께 보냅니다). 속성은 `/run/systemd/transient/`의 유닛 파일이 됩니다. 서비스를 제한하는 설정인데 적용되지 않을 것이 있으면 호출이 실패하고 아무것도 시작하지 않습니다: `SystemCallFilter=`, `RestrictAddressFamilies=`, `RestrictNamespaces=`, `IPAddressDeny=`, `DeviceAllow=`, `PrivateTmp=disconnected`, `PrivateUsers=self` 등(적용되는 유닛 파일을 쓰세요), `--root-directory=`와 `--same-root-dir`(`-p RootDirectory=`를 쓰세요), `RootDirectory=`와 함께 쓴 `+` 경로, 옛 이름인 `InaccessibleDirectories=`, `ReadOnlyDirectories=`, `ReadWriteDirectories=`, 러너가 전혀 적용하지 않는 설정(`PrivatePIDs=`, `KeyringMode=private`, `TemporaryFileSystem=`, `BindReadOnlyPaths=`, `RootImage=`, `SELinuxContext=` 등). 그 밖의 지원하지 않는 설정은 빼고 시작합니다: `MemoryMax=`, `MemoryHigh=`, `TasksMax=`, `CPUQuota=` 이외의 자원 제한(메모리나 태스크를 백분율로 준 것도), `MountFlags=`, `BindPaths=`, `MountImages=`, 읽기 전용(`:ro`)이거나 링크가 있는(`이름:링크`, 디렉터리도 만들지 않습니다) `StateDirectory=` 등. `CapabilityBoundingSet=`과 `AmbientCapabilities=`는 무엇을 적든 서비스에 그 capability를 하나도 남기지 않습니다. `InaccessiblePaths=`, `ReadOnlyPaths=`, `ReadWritePaths=`는 절대 경로를 글자 그대로 받습니다(지정자 없음). `DynamicUser=yes`는 `NoNewPrivileges=yes`, `RestrictSUIDSGID=yes`, `ProtectSystem=strict`, `ProtectHome=read-only`, `PrivateTmp=yes`도 함께 켭니다. 유닛 파일에서도 같습니다. `RootDirectory=`를 쓰면 `Protect*=` 설정과 `PrivateTmp=`는 새 루트 안이 아니라 호스트의 디렉터리에 적용됩니다. `systemd-run --wait`는 `PropertiesChanged`와 종료 상태를 받습니다. 끝난 임시 유닛은 언로드됩니다.
- 템플릿 인스턴스는 데이터베이스를 다시 컴파일하지 않고 필요할 때 만들어집니다(예: `user@1000.service`, `user-runtime-dir@1000.service`). 의존성이 먼저 시작되고, 멈춘 유닛을 필요로 하는 유닛은 함께 멈춥니다. 종료할 때 활성 상태인 인스턴스를 s6-rc의 서비스보다 먼저 멈추므로 `ExecStop=`이 실행됩니다(systemd-backlight@가 밝기를 저장합니다). 멈추는 데 모두 합쳐 110초까지 주고, 남은 것은 마지막에 강제로 끝냅니다. `ExecStop=`이 없고 `DefaultDependencies=no`이면서 `Conflicts=shutdown.target`도 없는 인스턴스는 systemd처럼 끝까지 둡니다(mdmon@은 자기 RAID에 쓰는 서비스보다 오래 살아 있어야 합니다). oneshot 인스턴스는 `/run/uinitconverter/dyn-oneshot`에 기록되므로 데몬을 다시 시작한 뒤에도 마찬가지입니다. 다시 시작한 데몬은 실행 중인 인스턴스(`/run/uinitconverter/dyn`의 서비스 디렉터리)도 인계받아 이전처럼 상태를 보고하고 멈춥니다. 서비스가 자체적으로 종료된(`Restart=`에 의한 재시작도 끝난) 인스턴스는 10초 뒤 `s6-supervise`와 로거를 정리합니다. 결과(`inactive`/`failed`)는 그대로 보이고, 그 인스턴스를 필요로 하는 유닛은 systemd처럼 계속 실행되며, 다음 시작 때 다시 만들어집니다.
- 오래 실행되는 서비스의 `ExecStop=`은 s6-rc가 서비스를 직접 멈출 때도 실행됩니다: 종료 시, `s6 live stop`, `s6 live reset`, 패키지 업데이트로 서비스가 없어질 때. 이런 서비스마다 그 서비스에 의존하는 s6-rc oneshot `UNIT.stop`이 생기고(그래서 s6-rc가 이것을 먼저 중지합니다), 그 `down`이 `TimeoutStopSec=` 안에서 `$MAINPID`와 함께 `ExecStop=`을 실행합니다. 데몬은 s6-rc가 서비스를 시작해 두었으면 `UNIT.stop`도 시작하고, `systemctl stop`은 `ExecStop=`을 이것에 맡깁니다(한 번만 실행). `RemainAfterExit=yes`인 oneshot은 원래부터 자신의 `down`에서 실행했습니다. 차이점: 그 서비스에 의존하는 유닛은 `ExecStop=`보다 먼저가 아니라 동시에 멈춥니다(`UNIT.stop`에는 아무것도 의존하지 않습니다. 그렇게 하면 업그레이드 때 s6-rc-update가 새 서비스에 대한 의존성이 생긴 유닛을 모두 다시 시작합니다). 또 `s6 process restart`/`s6-svc`는 프로세스에만 작용하므로 그때는 `ExecStop=`이 실행되지 않습니다. 요청 시 인스턴스는 종료할 때 데몬이 멈춥니다.
- `poweroff.target`, `reboot.target`, `halt.target`을 시작하면(logind가 전원을 끄는 방식) 설정된 종료 명령을 실행합니다.
- D-Bus 활성화: dbus-daemon의 `ActivationRequest`에 응답하고, 시작이 실패하면 `ActivationFailure`로 응답합니다. `--bus=broker`이면 systemd에서처럼 dbus-broker-launch가 `StartUnit`(`SystemdService=`가 있을 때)이나 `StartTransientUnit`(그 밖에는 transient `dbus-:1.N-NAME@K.service`)으로 서비스를 시작하고, `JobRemoved`와 유닛의 `ActiveState`를 감시합니다.
- 권한: 상태를 바꾸는 호출에는 root, `ALLOW_UIDS`에 있는 uid, 또는 systemd의 action ID(`manage-units`, `manage-unit-files`, `reload-daemon`, `set-environment`; 정책 파일은 systemd에 포함)에 대한 polkit 허가가 필요합니다. polkit이 없으면 root가 아닌 호출자는 거부됩니다. `ALLOW_UIDS`는 root와 같은 권한입니다. 시스템 버스가 root가 아닌 사용자의 호출 중 무엇을 전달할지는 systemd의 버스 정책 파일이 systemd 부팅과 똑같이 정하며, uinitconverter의 정책 파일은 없습니다. 목록에 없는 호출(`systemctl reload-or-restart --marked`, uinitconverter 자체 인터페이스)은 `ALLOW_UIDS`의 사용자라도 버스가 거부합니다. 유닛 하나에 대한 호출은 systemd처럼 polkit에 `unit`과 `verb` 세부 정보를 넘기므로, 그것으로 판단하는 규칙이 동작합니다. systemd와 같이 `AttachProcessesToUnit`의 유닛 이름이 비어 있으면 호출자 자신의 유닛이며, 위임된 유닛(`Delegate=yes`나 컨트롤러 목록)이 호출자로 실행 중이고 호출자가 그 안에 있으면, 권한 없는 호출자도 자기 프로세스를 그 유닛으로, 밖에서도 옮길 수 있습니다(사용자 매니저가 ssh 로그인에서 시작된 앱을 앱 scope로 옮길 때).
- SELinux 접근 검사를 systemd 262와 같이 polkit보다 먼저, root에게도 합니다. 호출자의 레이블(버스에서, 또는 private 소켓의 `SO_PEERSEC`)이 유닛 파일 레이블에 대해 클래스 `service`의 해당 권한(`start`, `stop`, `reload`, `status`)을, 매니저 호출과 유닛 파일이 없는 유닛은 initconvertd 자신의 레이블에 대해 클래스 `system`의 권한(`reload`, `status`, `halt`, `reboot`, `enable`, `start`)을 가져야 합니다. `ListUnits`는 호출자가 볼 수 없는 유닛을 빼고 보여 줍니다. permissive 모드와 permissive 도메인에서는 거부를 기록만 합니다(initconvertd의 stderr).
- D-Bus 활성화 요청은 버스 데몬 자신이 보낸 것만 받아들이며, 활성화 때문에 데이터베이스를 다시 만들지 않습니다.
- 같은 유닛의 작업은 차례로 실행됩니다. 대기 중인 작업은 취소할 수 있고, 정지는 실행 중인 시작을 끝냅니다.
- 장치가 요청하는 유닛(udev의 `SYSTEMD_WANTS`, 예: 블루투스 어댑터의 `bluetooth.target`,
  `sound.target`, `bolt.service`)은 장치가 나타나면 시작됩니다. `initconvert-devices`(별도의 s6 서비스)가
  udevd의 이벤트와, 시작할 때는 udev 데이터베이스를 읽고 데몬에 시작을 요청합니다. 그중 제외된 유닛(`systemd-backlight@`,
  `systemd-rfkill`, `systemd-vconsole-setup`)은 건너뜁니다.

## 아직 구현되지 않은 기능

- initramfs가 열지 않는 `/etc/crypttab`의 암호화 볼륨(systemd는 `systemd-cryptsetup@` 유닛으로 엽니다). LUKS 루트 디스크는 initramfs가 열기 때문에 동작하며, 나머지는 `initconvert init`이 경고합니다.
- 리스너가 둘 이상이거나 `ListenStream=`이 아닌(또는 `vsock:`인) `Accept=yes`, 그리고 템플릿이 `Type=notify`, `forking`, `dbus`인 경우: 소켓을 건너뛰며 이유는 `initconvert plan`에 나옵니다. 인스턴스는 연결이 끝나면 실패했어도 사라집니다. systemd는 실패한 인스턴스를 `systemctl reset-failed`까지 남겨 두지만 여기서는 `systemctl --failed`에 들어가지 않습니다(결과는 소켓의 로그와 `ExecStopPost=`에 남습니다). 실행 중인 연결의 재시작이나 다시 읽기는 실패합니다. 템플릿의 `Wants=`와 `Requires=`는 연결마다가 아니라 소켓과 함께 시작됩니다.
- `Accept=no`: 실행 중에 `.socket`을 시작하면 여전히 그 서비스가 바로 시작되고, 요청 시 서비스가 요구하는 유닛 중 요청 시 서비스가 아닌 것은 부팅 때 시작됩니다(s6-rc 의존성).
- autofs: `.automount` 유닛은 바로 마운트됩니다.
- `INCLUDE`에 없는 systemd 자체의 서비스는 실행되지 않으며, 시작하면 "excluded by uinitconverter configuration" 오류로 실패합니다. systemd-homed(`homectl`), systemd-machined(`machinectl`), systemd-userdbd, systemd-networkd, systemd-timesyncd, systemd-oomd 등입니다. 뒤의 셋은 NetworkManager, chrony, earlyoom이 대신합니다. `userdbctl`은 `/etc/passwd`에 있는 사용자는 그대로 보여 줍니다.
- systemd generator: 시스템의 generator는 s6 부팅에서 하나도 실행되지 않습니다(사용자 generator는 `systemd --user`가 실행합니다). `/etc/fstab`은 s6 서비스 `mount-fs`가 마운트하고, zram 스왑은 `zram` 서비스가 만듭니다. 다른 generator가 만들 유닛(예: `systemd-gpt-auto-generator`, `rc-local`)은 s6 부팅에 없습니다.
- `AccuracySec=`(타이머를 묶지 않고 정시에 실행), `WakeSystem=`, `OnClockChange=`, `OnTimezoneChange=`. 이 타이머 키들은 허용되지만 효과가 없으며, 보고서에 무시됨(ignored)으로 나오지 않습니다.
- `.mount` 유닛의 `ReadWriteOnly=`. 허용되지만 효과가 없으며, 보고서에 무시됨(ignored)으로 나오지 않습니다. 읽기·쓰기로 마운트할 수 없으면 util-linux `mount`의 기본 동작대로 읽기 전용으로 마운트합니다(systemd의 `ReadWriteOnly=no`). 이 키를 쓰는 Fedora 유닛은 없습니다.
- `RestartMode=`(Fedora의 malcontent 서비스가 `RestartMode=debug`를 씁니다), `SyslogFacility=`, `TimeoutAbortSec=`. 허용되지만 효과가 없습니다.
- `TimeoutStopFailureMode=`. 제때 멈추지 않는 서비스는 systemd 자체의 기본값 `terminate`처럼 SIGKILL로 끝냅니다. Fedora의 `service.d/10-timeout-abort.conf`는 모든 서비스에 `abort`를 설정하는데, 이는 SIGABRT로 끝내고 코어 덤프를 남깁니다. 보고서는 이 설정을 유닛마다 적지 않고 맨 위에 유닛 수와 함께 한 번만 적으며, "services without warnings"는 이것을 경고로 세지 않습니다.
- 유닛 얼리기(`systemctl freeze`): systemd-sleep은 사용자 세션을 얼리지 않고 절전합니다.
- 워치독, 자격 증명(`LoadCredential=`, `ImportCredential=`), `PrivatePIDs=`, `RemoveIPC=`, `KeyringMode=`, `RestrictFileSystems=`(systemd에서는 BPF LSM 프로그램), IP 사용량 집계(`IPAccounting=`).
- 이미 실행 중인 작업의 취소(`systemctl cancel`). 정지로 실행 중인 시작을 끝내는 것은 됩니다(다음 항목).
- 작업 모드: 한 유닛의 작업은 차례로 실행되므로 `replace`는 아직 기다리는 충돌 작업을 취소하고, 정지는 systemd처럼 실행 중인 시작도 취소합니다. 그 밖의 실행 중인 작업은 끝나기를 기다립니다. `ignore-dependencies`와 `ignore-requirements`는 s6-rc 밖에서 실행되는 유닛(인스턴스, 임시 유닛, 사용자 유닛)만 의존성 없이 시작합니다. s6-rc 데이터베이스의 유닛은 s6-rc에 컴파일된 의존성을 여전히 따릅니다.
- `[Socket]`의 `PrivateNetwork=`, `JoinsNamespaceOf=`, `NetworkNamespacePath=`.
- `.mount`와 `.swap` 유닛의 `TimeoutSec=`: 값과 상관없이 s6-rc의 제한 시간(시작 105초, 정지 90초)이 적용됩니다.
- `PathChanged=`, `PathModified=`는 그 경로 자체 대신 상위 디렉터리에서 생긴 일로도 유닛을 시작할 수 있습니다. 놓치지는 않고, 시작이 한 번 더 있을 수 있습니다.
- `LISTEN_PID`는 `Type=forking`이나 `PAMName=`이 있는 서비스에서 서비스가 아니라 러너의 PID입니다. `sd_listen_fds()`는 그런 서비스에서 소켓을 찾지 못합니다.
- 유닛에서 뺀 `CPUWeight=`, `IOWeight=`, `MemoryMin=`, `MemoryLow=`는 이미 있는 cgroup에 재부팅할 때까지 남습니다(uresourced가 쓴 값일 수 있어 지우지 않습니다). 뺀 `MemoryMax=`, `MemoryHigh=`, `CPUQuota=`, `TasksMax=`는 다음 시작 때 풀립니다.
- 마스크되었거나, 없거나, 읽을 수 없는 유닛을 `Requires=`, `Requisite=`, `BindsTo=`로 요구하는 서비스: 그 유닛 없이 시작합니다. systemd는 시작을 거부합니다. `initconvert plan`이 하나하나 경고합니다(없는 장치, 마운트, 스왑은 유닛 파일 없이도 있을 수 있어서 알리지 않습니다). 서비스가 시작하지 않게 하려면 그 서비스 자체를 비활성화하거나 마스크하세요. 마스크된 마운트를 `RequiresMountsFor=`로 요구하면 둘 다 시작합니다.
- initconvertd가 재시작하면(`s6 process restart uinitconverterd`, 또는 끝난 뒤 s6-supervise가 다시 시작) 서비스, 스코프, 타이머는 계속 실행되고 새 데몬이 넘겨받습니다. 다만 진행 중이던 작업(시작 자체는 계속되지만 `systemctl start`는 실패합니다), 업데이트가 표시했지만 아직 처리하지 않은 `Markers=`, `systemctl set-environment`로 넣은 값, 타깃을 멈췄다는 사실은 잊습니다. 그런 타깃은 그 유닛들이 실행 중이면 다시 활성으로 보입니다.
- `RuntimeDirectory=이름:링크`: 디렉터리는 만들고, 링크는 만들지 않는다고 로그에 남깁니다(`StateDirectory=`, `CacheDirectory=`, `LogsDirectory=`의 링크는 만듭니다). 셋째 칸(`:ro`)은 효과가 없습니다.
- s6 부팅의 종료 때의 `KillMode=control-group`: 이때는 s6-rc가 데이터베이스의 서비스를 직접 멈추므로, 서비스의 나머지 프로세스는 주 프로세스가 끝난 뒤에야 시그널을 받습니다(데몬을 거치는 정지는 systemd처럼 함께 보냅니다).
- `dist/s6`에 자체 스크립트가 있는 서비스(`dbus`, `udevd`, `earlyoom`, `syslog`, `coredump`)의 유닛 설정: cgroup, 제한, 샌드박스, 사용자는 유닛에서 가져오지만 명령줄과 재시작, 정지 동작은 스크립트에 있습니다. 그래서 `ExecStart=`, `Restart=`, `KillMode=`, `TimeoutStopSec=`, `Type=`을 바꾸는 드롭인은 적용되지 않습니다.

## 오프라인 업데이트와 커널 업데이트

- **`dnf system-upgrade` / `dnf offline`:** `/system-update`를 만들고 재부팅합니다. 그러면 rc.init이
  `default` 대신 `system-update` 번들로 부팅합니다. 초기 부팅, D-Bus, uinitconverter, logind,
  그리고 `system-update.target`이 포함되며, 이 타깃이 요구하는 유닛들이 트랜잭션을
  실행합니다. systemd의 system-update generator가 하는 전환과 같습니다. 이 유닛들의
  `OnFailure=`/`SuccessAction=`도 따르며, 마지막 재부팅은 uinitconverter의 `Reboot`을 거칩니다.
- **새 커널:** kernel-install 플러그인 `/usr/lib/kernel/install.d/90-uinitconverter.install`이 Fedora의 grub 플러그인이 커널마다
  만드는 BLS 항목을 복사하고 `/etc/uinitconverter/boot-options`의 s6 옵션을 추가합니다. s6 항목은
  커널 업데이트를 따라가고, 제거된 커널의 항목은 함께 지워집니다.

## 의존성

**필수** (`uinitconverter` 패키지들이 요구하므로 dnf가 설치합니다):

| 패키지 | 용도 |
|---|---|
| skalibs, execline, s6, s6-rc, s6-linux-init | PID 1, 서비스 감독, 서비스 데이터베이스. Fedora에 패키지가 없고 uinitconverter 릴리스에도 들어 있지 않으므로 `dist/rpm/build-skarnet-rpms.sh`로 빌드합니다 |
| s6-frontend (권장) | `s6` 명령([`s6` 명령](#s6-명령-s6-frontend) 참고). 나머지와 함께 빌드됩니다 |
| mdevd (권장) | s6 initramfs(`--boot-only-s6=yes`)에서 드라이버를 로드합니다. 나머지와 함께 빌드됩니다 |
| s6-networking, s6-dns (권장) | IP 포트를 여는 `Accept=yes` 소켓(`sshd.socket`)의 `s6-tcpserverd`. 나머지와 함께 빌드됩니다 |
| systemd | 패키지 의존성은 아니지만(Fedora 기본 시스템에 있습니다) 설치된 채로 두어야 합니다: systemctl, udevd, journald, logind, `systemd --user`, tmpfiles, sysusers, libsystemd |
| dbus-daemon | 시스템 버스(`--systemd-activation`), `--bus=broker`이면 dbus-broker. 사용자 버스는 dbus-broker가 계속 맡습니다 |
| dbus-tools | 종료 과정의 `dbus-send`, `/etc/machine-id`가 없을 때의 `dbus-uuidgen` |
| util-linux | 마운트 유닛과 초기 부팅의 `mount`, `swapon`, `mountpoint`, 무선 상태의 `rfkill` |
| shadow-utils | `DynamicUser=` 대신 쓰는 시스템 사용자를 만드는 `useradd` |
| policycoreutils, policycoreutils-python-utils | SELinux 모듈용 `restorecon`, `semodule`. `initconvert init`용 `semanage` |
| grubby | 부팅 항목(`initconvert init`) |
| rsyslog 또는 syslog-ng | 기본값인 `JOURNAL=no`일 때의 syslog 데몬 |

**실행 중에 불러오는 라이브러리 (권장).** uinitconverter가 `dlopen()`으로 불러오므로
빌드에는 필요 없습니다. 없으면 해당 기능만 빠집니다:

| 라이브러리 (Fedora 패키지) | 없을 때 |
|---|---|
| `libpam.so.0` (pam) | `PAMName=`이 있는 유닛이 실패(exit 224)하므로 `user@.service`와 GNOME이 시작되지 않습니다 |
| `libselinux.so.1` (libselinux) | `RuntimeDirectory=` 등, 소켓 파일, 소켓 유닛의 소켓에 레이블을 붙이지 않습니다. 서비스가 잘못된 레이블을 받을 수 있습니다. D-Bus 호출자에 대한 SELinux 접근 검사를 하지 않습니다 |
| `libseccomp.so.2` (libseccomp) | systemd가 seccomp 없이 빌드됐을 때처럼 `SystemCallFilter=`를 메시지와 함께 건너뜁니다. fwupd는 시작을 거부합니다 |

**권장 패키지:** earlyoom(systemd-oomd 대신), kbd(콘솔 키맵과 글꼴), chrony,
NetworkManager.

**빌드:** cargo와 rust. 본체는 zbus, tokio, futures-util, libc, rustix, jiff, serde를, 독립 도구는 libc와 rustix를 씁니다
(`Cargo.toml`).

## Fedora에서 테스트하기

새로 클론하는 것부터 s6 위의 GNOME 세션까지, 확인할 것과 문제를 보고하는 방법을 단계별로
정리한 안내서: [TESTING.md](../TESTING.md).

## root 없이 테스트하기

s6, s6-rc, execline, dbus-daemon, busctl, python3가 필요합니다(Fedora에서는 먼저
skarnet RPM을 빌드하세요. [README](../README.md#설치) 참고). root로 실행되는 것은 없으며 호스트의 init
시스템은 변경하지 않습니다.

```sh
cargo build                           # 본체. 독립 도구는 sandbox.sh가 빌드합니다
tests/sandbox.sh ~/sdc-sandbox        # 별도의 s6-svscan, s6-rc, D-Bus 버스
tests/check.sh ~/sdc-sandbox          # 시나리오 검사 약 860개, 마지막은 비특권 호출자 단계 (샌드박스마다 한 번)
tests/systemctl.sh status hello.service   # 네임스페이스 안에서 실제 systemctl 실행
tests/systemctl.sh list-units --all
tests/sandbox.sh ~/sdc-sandbox stop
```

`tests/systemctl.sh`는 호스트의 `systemctl`을 씁니다. systemctl이 없는 배포판에서는
압축을 푼 Fedora `systemd` + `systemd-shared` + `systemd-libs` RPM 경로를
`SYSTEMD_ROOT=`로 지정하세요. 이 구성은 Artix에서 Fedora 44의 systemctl 259.5로 테스트했습니다.

## `initconvert init`이 하는 일

이 프로젝트의 예전 이름은 **sdcompat**입니다. sdcompat 설치를 uinitconverter로 이전하려면(제거한 뒤
새로 설치) [packages/README.md](../packages/README.md#sdcompat에서-이전하기)의 "sdcompat에서
이전하기"를 보세요.

`initconvert init`은 GRUB 항목 "Fedora (s6 + uinitconverter)"를 **추가**하고, `--default-s6`을 주지
않으면 일반 systemd 부팅을 기본값으로 둡니다. 아무것도 설치하지 않습니다. 설정에 필요한 패키지가
없으면 중단하고 `dnf install` 명령을 알려 줍니다. fd 저장소 서버도 시험해 보고, 동작하는 것이 없으면
중단합니다. 둘 다 확인을 받거나 무엇을 바꾸기 전에 합니다. 덮어쓰는 파일은 `/var/lib/uinitconverter/setup-backup/`에
백업합니다. 계획을 보여 주고 확인을 받은 뒤 다음을 수행합니다.

1. 설치된 빌드를 보여 줍니다(`initconvert --version`). 본체 패키지들은 한 빌드에서 나온 것이어야 합니다.
2. `/etc/uinitconverter/`의 설정(`uinitconverter.conf`의 `JOURNAL=`, `RESOLVED=`, `uinitconverter-sysinit` 번들의
   s6 서비스)과 `s6` 명령용 `/etc/s6.conf`를 씁니다. s6 서비스(초기 부팅, dbus-daemon, 데몬,
   earlyoom)는 패키지가 설치합니다. 기본값(`JOURNAL=no`)이면 systemd-journald 대신 s6 전용 rsyslog
   설정을 쓰므로, journald가 `/dev/log`를 쓰는 systemd 부팅에는 영향이
   없습니다. 이때 s6 서비스 `journal-relay`가 journald의 클라이언트 소켓을 대신 열고 rsyslog로
   전달합니다(MESSAGE, 우선순위, facility, 식별자, PID만 남습니다).
3. chronyd와 NetworkManager가 설치되어 있으면 활성화하고(없으면 경고만 합니다), gdm이
   설치되어 있으면 gdm을 활성화하고 `graphical.target`을 기본값으로 설정합니다.
4. `initconvert reload --no-update`를 실행해 s6-rc 저장소와 세트 `current`(systemd의 활성화 상태에서 시작)를 만들고 부팅 데이터베이스를 설치한 뒤, 변환 요약을 출력합니다. 직접 작성할 s6-rc 서비스용 `/etc/s6/sources`도 만듭니다.
5. tty9에 복구용 getty가 있는 `/etc/s6-linux-init/current`를 생성합니다.
6. SELinux: `bin/init`에 `init_exec_t` 레이블을 붙이고 정책 모듈
   (`/usr/share/uinitconverter/selinux/uinitconverter.cil`, 원본은 `dist/selinux/`)을 불러옵니다. 이 모듈은 s6, s6-rc, s6-linux-init,
   execline 프로그램과 uinitconverter 바이너리를 `init_exec_t`로 표시해서, systemd처럼
   s6 트리 전체가 `init_t`에 머물게 합니다. 또 systemd에는 없고 s6만 하는 몇 가지
   동작(catch-all 로거의 fifo, `/run/service`의 링크, /run/uinitconverter에 있는
   `user@UID.service`의 run 스크립트)을 허용합니다. 모듈은 패키지를 설치할 때 불러오고 제거할 때 지웁니다.
7. s6 부팅 중이면 initconvertd를 다시 시작해 설치된 빌드로 바꿉니다.
8. 설치된 커널마다 패키지의 kernel-install 플러그인을 실행해 부팅 항목을 복사하면서
   `init=/usr/sbin/init-selinux`를 추가합니다. plymouth의 종료 유닛은 systemd 전용이라
   스플래시를 제거합니다(`rhgb quiet`, `plymouth.enable=0`). 처음 실행할 때는 `enforcing=0`도
   추가하며, `--selinux=enforcing`을 주면 빠집니다.

옵션:

| 옵션 | 효과 |
|---|---|
| `--dry-run` | 모든 명령을 출력만 하고 아무것도 바꾸지 않습니다(root 불필요). 끝에 적용할 명령(같은 옵션에서 `--dry-run`만 뺀 `sudo initconvert init ...`)을 보여줍니다 |
| `-y`, `--yes` | 시작 전에 확인을 받지 않습니다 |
| `--journal=yes\|no` | `no`: systemd-journald 없이 syslog 데몬과 서비스별 s6-log 디렉터리를 씁니다(`--syslog`의 패키지와 `uinitconverter-journal-relay` 필요) / `yes`: journald로 되돌립니다 |
| `--syslog=rsyslog\|syslog-ng` | `--journal=no`일 때 쓸 syslog 데몬(기본값 rsyslog). 설정은 `/etc/uinitconverter/rsyslog.conf` 또는 `syslog-ng.conf`에 쓰이고 배포판의 설정은 그대로 둡니다. 두 설정 모두 Fedora rsyslog 기본값과 같은 파일(`/var/log/messages`, `secure`, `maillog`, `cron` 등)에 기록합니다 |
| `--resolved=yes\|no` | `no`: s6 부팅에서 systemd-resolved 없이 NetworkManager가 DNS를 직접 처리합니다 / `yes`: resolved로 되돌립니다 |
| `--bus=daemon\|broker` | s6 부팅의 시스템 버스: dbus-daemon(기본값) 또는 systemd 부팅과 같은 dbus-broker. dbus-daemon은 설치된 채로 둡니다. dbus-broker가 설치되어 있지 않거나, 10초 뒤에도 journald의 소켓(journald, `JOURNAL=no`이면 journal-relay)이 없거나, 이번 부팅에서 `dbus-broker-launch`가 세 번 종료했으면 dbus-daemon으로 대신합니다 |
| `--selinux=enforcing\|permissive` | s6 항목의 SELinux 모드(`permissive`이면 `enforcing=0` 추가). 처음 실행할 때는 permissive. 항목을 바꾸지 않는 `--grub=no`와는 함께 쓸 수 없음 |
| `--boot-only-s6=yes\|no\|auto` | `yes`: s6 항목을 Fedora의 initramfs 대신 uinitconverter의 initramfs로 부팅해 systemd가 전혀 실행되지 않게 합니다(아래 참고, `mdevd` 필요) / `no`: Fedora의 것 / `auto`(기본값, 규칙 2-4): 루트가 그 initramfs가 못 하는 것(LVM, MD, multipath, 네트워크 루트, 별도 `/usr`, `resume=`, TPM2/FIDO2/PKCS#11 LUKS 키, `mdevd` 없음)을 요구하지 않으면 `yes`. Fedora의 것을 쓸 때는 이유를 알려 줍니다 |
| `--default-s6` / `--default-systemd` | s6 항목을 기본 부팅 항목으로 합니다(나중에 설치되는 커널에도) / systemd 항목을 다시 기본값으로 합니다. 어느 쪽이든 systemd 항목은 메뉴에 남습니다 |
| `--grub=yes\|no` | `no`: 부팅 항목을 추가하거나 수정하지 않습니다(다음 실행에 이어지지 않습니다) |
| `--uninstall` | 부팅 항목, s6 initramfs 이미지, `/etc/s6-linux-init/current`, (init이 썼다면) `/etc/s6.conf`, 부팅 설정을 지웁니다. `/etc/uinitconverter`는 남깁니다. 그다음 패키지를 `dnf remove`하세요 |

빠진 옵션은 지난 실행의 선택을 유지합니다. `/etc/uinitconverter/uinitconverter.conf`의
`JOURNAL=`/`RESOLVED=`, `/etc/uinitconverter/boot-options`의 SELinux 모드,
`/etc/uinitconverter/boot-only-s6`(명시적 `no`이면 `boot-only-s6.off`, 둘 다 없으면 `auto`), `/etc/uinitconverter/boot-default`를 읽습니다. 그래서 패키지를
업그레이드한 뒤 `sudo initconvert init`만 실행하면 같은 선택으로 설정을 다시 적용합니다. init은 `JOURNAL=`과 `RESOLVED=`를 값이 기본값인 `no`여도 항상 씁니다.

journal과 resolved 옵션은 이미 설치된 시스템도 전환합니다. `--resolved=no`이면 s6 oneshot `resolv`가 부팅 때 `/run/NetworkManager/conf.d/99-uinitconverter-no-resolved.conf`(`dns=default`, `rc-manager=symlink`)를 쓰고, `/etc/resolv.conf`가 가리키는 resolved의 stub 파일을 `/run/NetworkManager/resolv.conf`로 연결합니다. 모두 `/run`에 있으므로 systemd 부팅은 계속 resolved를 씁니다. `/etc/NetworkManager`에 `dns=` 설정이 있으면 그것이 우선합니다(NetworkManager는 `/run`을 먼저 읽습니다). `/etc/nsswitch.conf`의 nss-resolve는 resolved가 없으면 `dns`로 넘어갑니다.

kernel-install 플러그인이 새 커널마다 s6 항목을 추가합니다. `--default-s6`이면 s6 항목을
기본값으로도 유지합니다. 커널을 업데이트하면 Fedora의 `20-grub.install`이 새 systemd 항목을
다음 기본값(`tmp_saved_entry`)으로 정하고 `95-set-boot-entry.install`이 그것을 저장하는데,
플러그인이 그 사이에 실행되어 새 s6 항목으로 바꿉니다. 기본 s6 항목의 커널이 제거되면 남은 s6
항목 중 가장 새 것을 고릅니다. `--uninstall`과 `--default-systemd`는 저장된 s6 기본값을 같은
커널의 systemd 항목으로 되돌립니다. 메뉴가 숨겨져 있을 때 systemd 항목을 고르려면 GRUB이
시작할 때 Shift를 누르고 있거나 Esc를 누르세요.

**`--boot-only-s6=yes`: systemd 없이 부팅.** Fedora의 initramfs는 dracut이 만들며, 루트로 전환할
때까지 systemd를 PID 1로 실행합니다. 이 옵션을 주면 s6 항목은 uinitconverter의 initramfs로
부팅합니다(`/boot/initramfs-KVER-s6.img`. kernel-install 플러그인이 커널마다
`/usr/libexec/uinitconverter/mkinitramfs`(`initconvert`의 링크, 규칙 6)로 만들고, uinitconverter 패키지를 업데이트하면 이미지가 있는
커널마다 다시 만듭니다. systemd 항목은 Fedora의 것을 그대로 씁니다). 그
`/init`(execline)은 **s6-svscan을 PID 1로** 실행하고, s6-svscan은 **mdevd**(skarnet의 uevent
데몬. `mdevd-coldplug`로 발견된 하드웨어의 드라이버를 장치의 modalias에 따라 로드합니다)와
`rootfs` 서비스를 감독합니다. 이 서비스는 커널 명령줄의 `root=`, `rootflags=`, `rootfstype=`,
`ro`/`rw`, `init=`, `rd.luks.uuid=`, `rd.luks.name=`, `rd.luks=0`을 읽고, 명령줄에 지정된 LUKS 볼륨이 있으면 콘솔에서 암호를 요청하고(3회,
`/etc/crypttab`의 `discard`를 따릅니다), 루트를 `/sysroot`에 마운트한 뒤 s6-svscan을 멈춥니다.
그러면 s6-svscan의 `.s6-svscan/finish`가 `/dev`, `/proc`, `/sys`, `/run`을 옮기고 `init=`
(`/usr/sbin/init-selinux`)로 `switch_root`합니다. `rootfs` 서비스와 finish의 일은
`initconvert initramfs root|switch`가 합니다. 이미지에 `initconvert`가 들어 있고, bash는 복구
셸에만 쓰입니다. 실패하면 복구 셸을 열고, 셸을 나가면 다시
시도합니다. 주의: 이 셸은 암호를 묻지 않는 root 셸입니다. 암호화된 루트는 잠긴 채로 남지만, 콘솔 앞에 있는
사람은 `/boot`처럼 암호화하지 않은 부분과 디스크 원본을 읽고 쓸 수 있습니다. 틀린 암호를 세 번 입력하면 열리므로,
펌웨어와 GRUB을 암호로 잠근 컴퓨터에서도 s6 항목을 고를 수 있는 사람은 이 셸을 얻습니다. `rd.break`는 전환 직전에 셸을 열고, `uinitconverter.initrd.timeout=초`는 디스크를 기다리는
시간(기본 30초)을 정합니다. dracut은 이미지를 만들 때 도구로만 쓰이며(`dracut-install`이
프로그램을 라이브러리와 함께, 모듈을 의존 모듈과 함께 복사합니다) 부팅 때는 아무것도 실행되지
않습니다. 암호화하지 않은 루트는 그대로 마운트합니다(QEMU에서 ext4, xfs, btrfs로 확인). `cryptsetup`은 LUKS에만
필요합니다. 없으면 LUKS를 지원하지 않는 이미지를 만들지만, `/etc/crypttab`에 항목이 있거나 명령줄에
`rd.luks.uuid=`, `rd.luks.name=`이 있으면 빌드가 실패합니다. 제한: 암호화된 루트는 입력한 암호로 열어야 하고
(TPM2/FIDO2/PKCS#11 잠금 해제 없음), LVM이나 MD 위의 루트는 조립할 수 없으며(`initconvert init`이 경고합니다.
`--boot-only-s6=no`를 쓰세요), plymouth가
없으며(s6 항목은 원래 없음), 최대 절전 모드 복귀가 없고, 암호 입력에 US가 아닌 키맵을 쓰지
않습니다. 추가 모듈은 `/etc/uinitconverter/initramfs-modules`에 적습니다(한 줄에 이름 또는 `=DIR`
하나). initramfs에서는 udev가 실행되지 않으므로, systemd initramfs가 하듯 LUKS 매핑의 udev 활성화
기록을 `/run/udev/data`에 남겨 실제 시스템의 coldplug가 `/dev/disk/by-*` 링크를 만들게 합니다.

어떤 systemd 구성 요소를 대체하는지, 그리고 logind와 `systemd --user`를 왜 남기는지
(GNOME에 필요합니다. 다음 절 참고):

| 역할 | s6 + uinitconverter에서 |
|---|---|
| Initramfs | 루트를 부팅할 수 있으면 uinitconverter의 것(`--boot-only-s6=auto`): s6-svscan, mdevd, 설치되어 있으면 cryptsetup. 아니면 Fedora의 것(dracut, systemd가 PID 1) |
| PID 1 / 서비스 | s6-linux-init, s6-rc, uinitconverter |
| 시스템 버스 | dbus-daemon, `--bus=broker`이면 dbus-broker (사용자 버스용으로 dbus-broker는 유지) |
| 로그 | rsyslog + s6-log (`--journal=yes`: s6 서비스로 실행되는 systemd-journald) |
| 네트워크 / DNS / 시간 | NetworkManager(DNS 포함, `--resolved=yes`: systemd-resolved), chrony |
| OOM 처리 | systemd-oomd 대신 earlyoom |
| 무선 상태(rfkill) | systemd-rfkill 대신 s6 oneshot에서 util-linux `rfkill` |
| 콘솔 키맵과 글꼴 | systemd-vconsole-setup 대신 `vconsole` s6 oneshot에서 kbd의 `loadkeys`/`setfont` |
| 부팅 사이 밝기 | systemd-backlight@ 대신 `backlight` s6 oneshot |
| 로그인 차단(`/run/nologin`) | systemd-user-sessions 대신 tmpfiles 단계와 `rc.shutdown` |
| 머신 ID | systemd-machine-id-setup 대신 dbus의 `dbus-uuidgen` |
| 압축 스왑(zram) | systemd generator 대신 s6 oneshot `zram`이 Fedora의 zram-generator를 실행(같은 `zram-generator.conf`, 크기, 우선순위) |
| 장치 | 일반 서비스로 실행되는 systemd-udevd |
| 로그인, 사용자 매니저 | 감독(supervised) 서비스로 실행되는 systemd-logind와 `systemd --user` |

2단계(stage 2)가 실패하면 tty9(Ctrl+Alt+F9)에서 로그인해 `/run/uncaught-logs/current`를
읽으세요. 마지막 설치 이전의 s6 데이터베이스로 부팅하려면 커널 명령줄에
`uinitconverter.db=previous`를 추가하세요. 부팅 때는 아무것도 다시 만들지 않습니다.
`uinitconverter.bus=daemon`(또는 `=broker`)은 `BUS=`보다 우선해 이번 부팅의 시스템 버스를 정합니다.
udevd는 `systemd-udevd.service`의 샌드박스로 실행됩니다. `uinitconverter.udev=plain`을 주면 이번 부팅만
샌드박스 없이 실행하고, 2분 안에 세 번 종료해도 스스로 샌드박스 없이 실행합니다. rsyslog(또는 syslog-ng)와 earlyoom도
각자 유닛의 샌드박스로 실행되지만 대체 경로는 없습니다. 샌드박스를 적용할 수 없으면 서비스가 시작되지 않고
s6가 계속 다시 시도합니다.

`JOURNAL=no`일 때 서비스 출력은 `/var/log/uinitconverter`에 있고, 저널처럼 root와 `wheel` 그룹만
읽을 수 있습니다(0750).

코어 덤프는 systemd에서처럼 보관됩니다. `coredump` s6 서비스가 `systemd-coredump --manager`를 유닛의
샌드박스로 실행하고 `kernel.core_pattern`을 그 소켓으로 지정하며, 서비스는 무제한 소프트
`RLIMIT_CORE`로 시작합니다. 파일은 `/var/lib/systemd/coredump`에 있습니다. `JOURNAL=no`이면
`coredumpctl`은 저널을 읽으므로 아무것도 보여주지 않고, 요약은 syslog로 갑니다.

s6 종료 때 콘솔에 나온 내용은 다음 부팅에서 `/var/log/uinitconverter/last-shutdown-console.log`
(s6의 catch-all 로그)와 `last-shutdown-kernel.log`(종료가 시작된 뒤의 커널 로그, auditd가 멈춘 뒤의
SELinux 거부 포함)로 볼 수 있습니다(root 전용). 종료가 시작되면 initconvertd는 새 유닛 시작과 D-Bus
활성화를 systemd처럼 바로 거부합니다. 아직 진행 중인 시작은 systemd가 시작 작업을 취소하듯 끝냅니다(`rc stop-starts`).
s6-rc의 잠금을 잡고 있어서 나머지 서비스의 정지가 그 시작을 기다리게 되기 때문입니다. 진행 중인 마운트는 끝날 때까지 둡니다.
initconvertd는 먼저 디스플레이 관리자(`display-manager.service`)에 멈추라고 요청해 세션이 끝날 때 새 그리터를 시작하지 않게 하고, 스코프(logind의 세션)를 멈춘 뒤 최대 11초까지 기다립니다. 그래서
systemd에서처럼 데스크톱 세션이 사용자 매니저가 멈추기 전에 자체 종료합니다. 그다음 요청 시 시작된 인스턴스(user@UID, user-runtime-dir@UID,
systemd-backlight@ 등)를 logind와 D-Bus가 아직 실행 중일 때 `After=`에 맞게 멈추고, 그다음에
s6-rc가 서비스를 멈춥니다(이 첫 단계에는 따로 2분 제한이 있습니다). 멈추는 데 1초 이상 걸린 인스턴스는 콘솔 로그에
이름이 남습니다(`initconvertd: stopping user@1000.service took 2.1 s`). 디스크가 바쁠 때 `user@UID`가 몇 초 걸리는 것은
GNOME의 파일 색인기(`localsearch-3`)가 데이터베이스를 디스크에 쓰고 끝나기를 기다리는 경우가 많으며, systemd에서도 같습니다. s6-rc는 initconvertd에 필요 없는 것을
먼저 모두 멈추고(`rc stop-services`, `s6-rc -u -p change uinitconverterd`), 그다음에 initconvertd와 버스, 초기 서비스를
멈춥니다. 그래서 NetworkManager처럼 멈추는 동안 D-Bus로 다른 서비스를 호출하는 서비스는 25초 뒤가 아니라 바로 답을 받습니다.
s6-rc가 시작하고 3분이 지나도
멈추지 않은 서비스는 강제로 종료되므로, 정지가 끝나지 않아 머신의 전원이 꺼지지 않는 일은 없습니다.

skarnet 버전과 타르볼의 SHA-256 값(각 고정 시점의 릴리스 기준, 마지막 변경은 s6-dns와 s6-networking을 추가한 2026-11-02)은 RPM 빌드 스크립트가 읽는
파일 하나, `dist/skarnet.versions`에 고정되어 있습니다. 새 릴리스로 옮길 때는 그 파일만 수정하면
됩니다. execline은 multicall 바이너리 하나(`/usr/bin/execline`)로 빌드하므로 SELinux 모듈에
명령 목록이 없습니다. 서비스마다 하나씩 실행되는 `s6-supervise`와 `s6-log`에는 skalibs를 넣어 빌드합니다. 프로세스마다
메모리가 약 20 kB씩 줄어듭니다. skalibs만 새로 설치하면 이 두 프로그램에는 옛 코드가 남으므로 s6도 함께 빌드해서
설치하세요(스크립트는 언제나 모두 빌드합니다). glibc는 지금처럼 Fedora의 것을 함께 씁니다.

### Fedora에서 테스트 실행하기

모든 테스트는 Fedora에서도 호스트의 `systemctl`과 `systemd-run`으로 그대로 동작합니다.
systemd로 부팅한 호스트에서도 네임스페이스 안에서 실행되므로 실제 systemd에는 영향을 주지 않습니다.

```sh
dist/rpm/build-skarnet-rpms.sh && sudo dnf install ~/rpmbuild-skarnet/rpms/*.rpm   # 타르볼: README.md 참고
sudo dnf install dbus-daemon python3 cargo
cargo build && tests/sandbox.sh ~/sdc && tests/check.sh ~/sdc
tests/systemctl.sh status notifier.service
```

비특권 샌드박스로는 테스트할 수 없는 부분(`User=`, cgroup, 샌드박스, 임시 scope)을
확인하려면 root 소유의 VM에서 설정 파일을 지정해 `initconvert reload`를 실행하세요. 보고서와
`initconvert plan`은 아무것도 시작하지 않고 Fedora 자체 유닛이 어떻게 변환되는지 보여줍니다.

```sh
sudo initconvert --config /etc/uinitconverter/uinitconverter.conf plan | less
```

## GNOME과 사용자 매니저

Fedora 45의 GNOME 51은 (49부터 그랬듯이) 세션 전체를 사용자 서비스 매니저를 통해
시작하고, gnome-shell은 그 안의 임시 scope에 애플리케이션을 배치합니다. 그래서 uinitconverter는 `systemd --user`를 다시
구현하지 않습니다. **실제 사용자 매니저를 일반 감독 서비스로 실행**하고, logind와
사용자 매니저가 쓰는 PID 1 API를 제공합니다. systemd는 여전히 PID 1이 아닙니다.
로그인할 때 일어나는 일:

1. GDM(또는 `login`)이 PAM 스택을 실행합니다. `pam_systemd`가 **systemd-logind**(Fedora 유닛에서 생성)에게 세션 생성을 요청합니다.
2. logind가 PID 1, 즉 uinitconverter에게 `user-1000.slice`와 `session-N.scope` 생성(`PIDFDs`를 쓰는 `StartTransientUnit`)을 요청한 뒤, `user@1000.service` 시작을 요청합니다.
3. uinitconverter가 `user@1000.service`를 그때 만듭니다. `BindsTo=user-runtime-dir@1000.service` 의존성이 먼저 실행됩니다. 러너가 `systemd-user` PAM 세션을 열고(`PAMName=`), `user.slice/user-1000.slice/user@1000.service`를 UID 1000에게 위임한 상태로 프로세스를 `init.scope`에 두며(`Delegate=`, `DelegateSubgroup=`), `/usr/lib/systemd/systemd --user`를 실행합니다. 준비 완료 신호는 `Type=notify-reload`로 받습니다.
4. 사용자 매니저가 세션 버스(dbus-broker 사용자 유닛)와 GNOME의 사용자 타깃을 시작합니다. 이 부분은 실제 systemd이므로 세션 안에서 `systemctl --user`, `systemd-run --user`, 앱 scope가 모두 동작합니다.
5. 로그아웃하면 logind가 scope를, 이어서 `user@1000.service`를 멈춥니다. GNOME 메뉴의 전원 끄기와 재시작은 logind를 거쳐 `poweroff.target` 또는 `reboot.target`을 시작하며, uinitconverter가 이에 맞는 종료 명령을 실행합니다.

[설치 단계](../README.md#설치)에 더해 할 설정:

```sh
dnf install gdm gnome-shell gnome-session   # Workstation에는 이미 있습니다. 사용자 버스용 dbus-broker는 지우지 마세요
systemctl enable gdm.service                 # display-manager.service 별칭
systemctl set-default graphical.target
```

**상태:** 이 흐름의 D-Bus 쪽(`BindsTo=`가 있는 요청 시 인스턴스, 충돌, `Service=` 소켓,
종료 타깃)은 샌드박스 테스트로 확인했습니다. root가 필요한 부분(cgroup 위임, PAM 세션,
cgroup을 만드는 `StartTransientUnit`, 실제 logind와 `systemd --user`)은 샌드박스 테스트에
없습니다. 대신 릴리스마다 `tests/vm-s6-boot.sh`와 `tests/vm-user-manager.sh`가 SELinux
enforcing인 Fedora 45 Workstation VM에서 확인합니다: GDM 로그인, GNOME 세션과 그 사용자
매니저, 로그아웃과 새 로그인, 사용자 전환, lingering, SELinux로 제한된 사용자, 재부팅. Fedora 45
Workstation 머신 한 대에서도 GNOME 메뉴에서 전원 끄기까지 포함해 실제 부팅으로 쓰고 있습니다. 다른
머신은 테스트하지 않았으니 먼저 VM에서 진행하세요. 로그인이 실패하면
`initconvert log systemd-logind.service`와 `initconvert log user@1000.service`를
확인하세요(`JOURNAL=yes`이면 `journalctl -u`와 같은 내용을 보여 줍니다).

### s6 사용자 매니저 (삭제됨)

0.3.0까지는 `uinitconverter-user` 패키지가 `systemd --user`를 대신하는 s6 사용자
매니저를 제공했습니다(`work_history.md`의 part 203부터 선택 사항). 이제 삭제되었습니다.
GNOME이 쓰는 대로 `systemd --user`를 다시 구현한 것이라 [범위](#범위) 밖이고,
systemd와 GNOME의 변경을 따라갈 수 없었기 때문입니다. 두 부팅 모두
`user@UID.service`는 `systemd --user`를 실행합니다.

0.4.0으로 업데이트하면 이 패키지와, systemd 부팅에서 `initconvert-user-setup on`이 썼던
`user@` drop-in이 지워집니다. 그 뒤 버전은 0.4.0을 거쳐야만 설치할 수 있습니다
([업데이트](../README.md#업데이트) 참고).
`uinitconverter.conf`에 남은 `USER_MANAGER=`, `USER_EXCLUDE=`, `USER_FALLBACK_ON=`과
커널 명령줄의 `uinitconverter.user_manager=`는 무시됩니다.
`tests/vm-user-manager.sh`가 두 부팅에서 GNOME 아래의 `systemd --user`를
확인합니다([TESTING](../TESTING.md) 참고).

## `s6` 명령 (s6-frontend)

시스템은 s6 자체의 도구로 관리합니다. `s6` 명령은
[s6-frontend](https://skarnet.org/software/s6-frontend/)(버전은 `dist/skarnet.versions`.
다른 skarnet 패키지와 함께 빌드합니다)가 제공하고, `initconvert init`이
uinitconverter의 저장소(repository), 스토어(store), 부팅 데이터베이스를 적은
`/etc/s6.conf`(`dist/s6.conf`에서)를 씁니다. 서비스 이름은 s6-rc의 이름입니다:
`sshd.service`, `gdm.service` 등과 uinitconverter 자체의 s6 서비스(`dbus`, `uinitconverterd`,
`earlyoom`, `udevd` 등).

구성 방식:

- initconvert-gen은 유닛 파일을 s6-rc **스토어**(`/var/lib/uinitconverter/store`)로 변환합니다.
  s6-rc **저장소**(`/var/lib/s6-rc/repository`)는 스토어 세 개를 이 순서로 연결합니다:
  변환된 유닛, uinitconverter의 초기 부팅 서비스(`/etc/uinitconverter/s6`), 직접 작성한 s6-rc
  서비스(`/etc/s6/sources`. 여기 있는 서비스는 앞 스토어의 같은 이름을 덮어씁니다).
- 저장소의 세트(set) **`current`**가 부팅할 것을 정합니다. 모든 서비스는 `always`(초기 부팅,
  `s6 live stop`으로 멈출 수 없음), `active`(활성: 부팅이 시작하는 `default` 번들에 들어감),
  `usable`(비활성), `masked`(데이터베이스에 아예 없음) 중 하나입니다.
- 처음 보는 서비스는 systemd의 상태에서 시작합니다. `default.target`이 포함하는 것
  (systemd가 활성화한 유닛)은 `active`, 나머지는 `usable`이 됩니다. **그다음부터는 세트가
  정합니다**: `systemctl enable/disable`은 여전히 systemd의 심볼릭 링크를 쓰지만
  부팅할 것을 바꾸지는 않습니다. `systemctl is-enabled`, `systemctl status`,
  `list-unit-files`는 세트를 보여 줍니다: `always`/`active`는 `enabled`, `usable`은
  `disabled`, `masked`는 `masked`입니다(`static`, `indirect`, `alias`는 systemd가 보는
  그대로입니다).
- 설정에 남은 `AUTO_MASK=`(0.2.0에서 삭제)는 무시됩니다.
- `systemctl daemon-reload`와 `initconvert reload`(패키지가 바뀌면 dnf의 파일 트리거도 실행)는
  스토어를 다시 만들고 저장소를 동기화한 뒤 `current`를 커밋해 부팅 및 live 데이터베이스로
  설치합니다. 커밋 전에 `s6-rc-set-fix -u`를 실행해 `active` 서비스가 의존하는 것을
  활성화하고(커밋은 일관성 없는 세트를 거부합니다), 옮긴 것을 출력합니다. 서비스가 더는
  `active`가 아닌데 남아 있는 그 서비스의 로거(`s6 set disable -p`는 의존 대상인 로거를
  그대로 둡니다)는 `usable`이 됩니다. 로거는 여전히 서비스와 함께 시작되고, 서비스를
  활성화하면 다시 `active`가 됩니다. 서비스의 `UNIT.stop` oneshot은 서비스와 같은 처방이
  적용됩니다(`always`이면 `active`). 서비스를 `-p` 없이 옮겼을 때도 마찬가지입니다.
- 부팅은 설치된 데이터베이스의 `default` 번들을 그대로 시작합니다. 부팅 때는 아무것도
  다시 만들지 않습니다. systemd 부팅에서 바꾼 유닛은 다음 reload 때 반영됩니다.

| 명령 | 하는 일 |
|---|---|
| `s6 set status [NAME...]` | `current`에서 각 서비스의 처방(prescription): `always`, `active`, `usable`, `masked` |
| `sudo s6 set enable\|disable -p NAME...` | 부팅할 것을 바꿉니다. `-p`는 그것에 의존하는 것도 함께 옮깁니다(없으면 세트가 일관성을 잃고, 다음 reload의 수정이 `disable`을 되돌립니다) |
| `sudo s6 set mask -p NAME...` | 서비스를 데이터베이스에서 뺍니다. 그것을 담은 타깃(번들)도 사라지므로 `disable`을 권합니다 |
| `sudo s6 set commit --no-snapshot` 후 `sudo s6 live install --no-snapshot` | `current`를 컴파일해 부팅 및 live 데이터베이스로 만듭니다 |
| `sudo s6 set apply --no-snapshot` | 커밋, 설치, live 상태를 세트에 맞추기를 한 번에 |
| `s6 live status [NAME...]` | 모든(또는 지정한) 서비스와 종류, 상태 (root 불필요) |
| `sudo s6 live start\|stop NAME` | `s6-rc -u\|-d change NAME` |
| `sudo s6 process status\|restart NAME` | 감독 중인 프로세스 (`s6-svstat`, `s6-svc -r`: 프로세스만, 그것에 의존하는 것은 그대로) |
| `sudo s6 process kill -s HUP NAME` | 프로세스에 시그널 보내기 |
| `sudo s6 system reboot\|poweroff` | `systemctl reboot\|poweroff`와 같은 s6-linux-init 종료 |

패키지 업데이트 뒤에는 `apply`가 필요 없습니다. 재적재가 이미 데이터베이스를 만들어 설치했습니다. `apply`는
세트에서 `usable`일 뿐인 실행 중 서비스(colord, fwupd, bluetooth처럼 D-Bus나 장치가 필요할 때 시작하는 것)도
모두 멈춥니다. D-Bus가 시작하는 것은 필요할 때 다시 뜨고, 장치만 시작하는 것(alsa-state)은 다음 부팅이나
`systemctl start` 때 뜹니다. `live install`과 `apply`는 둘 다 `/run/uncaught-logs`에
`s6-supervise: fatal: unable to chdir to NAME` 줄을 남깁니다. 멈춰 있는 서비스의 supervisor를 s6-svscan이 새
디렉터리가 생기기 직전에 다시 시작하기 때문입니다. 1초 뒤에 올라오고, 실행 중인 서비스는 영향을 받지 않습니다.
재적재는 이것을 막지만, 세트를 직접 설치하면 재적재를 거치지 않습니다.

참고:

- **`--no-snapshot`**: s6-rc 0.8.0.2의 `s6-rc-set-install`은 세트의 스냅샷을 끝에
  초기화되지 않은 바이트가 하나 남은 경로로 확인합니다(`s6rc_repo_setuptodate()`가 경로를
  한 바이트 늦게 끝냅니다). 그래서 이 옵션이 없으면 방금 커밋한 세트를 무작위로
  "not up-to-date"라며 거부합니다. uinitconverter는 항상 이 옵션을 전달합니다. 업스트림 버그이며,
  uinitconverter는 skarnet의 소스를 패치하지 않습니다.
- **초기 부팅 서비스**는 스토어에 그렇게 지정되어 있을 때(`flag-essential`, 또는 `initconvert init`이
  syslog, journal-relay, resolv에 대해 바꾸는 `uinitconverter-sysinit` 소속) 정확히 `always`입니다.
  세트에서 옮겨도 reload가 되돌립니다.
- **reload는 실행 중인 서비스를 재시작하지 않습니다.** systemd의 daemon-reload도 아무것도 재시작하지
  않습니다. gen은 새 데이터베이스를 라이브로 설치하기 전에 `s6-rc-update -n`(dry run)으로 업데이트가 무엇을
  멈출지 확인합니다. 실행 중인 서비스가 들어 있으면 다음 부팅용으로만 설치하고 그렇다고 알립니다("not applied
  to the running system: the update would restart ..."). s6-rc-update는 새 서비스에 대한 의존성이 생긴
  서비스를 모두 재시작합니다. journald를 켜면 logind와 gdm을 포함해 거의 모든 서비스가 재시작되고, 업데이트를
  실행하는 것이 initconvertd라서 그것이나 dbus를 멈추면 자기 자신이 멈추기를 기다리게 됩니다. 대부분의
  reload는 아무것도 재시작하지 않으므로 라이브로 적용됩니다(새 유닛, 바뀐 명령줄: s6는 longrun의 새 `run`을
  다음 시작 때 씁니다). 다음 부팅까지는 실행 중인 데이터베이스가 이전 것으로 남습니다. 새 데이터베이스에만 있는
  유닛은 시작할 수 없고("it is only in the s6 database for the next boot" 오류로 실패합니다), 이후의 reload도 모두 같은 식으로 미뤄집니다.
  라이브 상태는 실행 중인 데이터베이스를 계속 씁니다. rc.init은 `s6-rc-init`에 부팅 링크가 아니라 데이터베이스
  디렉터리를 넘깁니다. 패키지는
  `initconvert init`이 넣고 빼는 번들 구성원을 하나도 넣지 않으므로, RPM 업데이트가 몰래 번들을 바꾸지 않습니다.
- **라이브로 업데이트하기 전에** gen은 꺼져 있는 서비스의 supervisor를 s6-svscan에서 치웁니다. s6-rc-update가
  도는 동안 다시 시작되는 것이 없게 하려는 것이며, 다시 시작되면 `s6-ftrigrd`가 크래시할 수 있습니다([systemd 부팅과
  비교](#systemd-부팅과-비교) 참고). s6-rc-update가 다시 연결합니다. 두 일은 s6-rc의 잠금을 쥔 한 프로세스가
  이어서 하므로, 다른 `s6-rc change`가 supervisor 없는 서비스를 만나지 않습니다. 같은 이유로 initconvertd는
  업데이트하는 동안 인스턴스(`foo@bar`)를 띄우거나 치우지 않습니다. reload는 모든 서비스 디렉터리에 supervisor가 생긴 뒤에 끝납니다.
- `s6 live start/stop`과 `s6 process restart`는 uinitconverter 아래에서 동작합니다. systemd
  작업(job)이 없으므로 유닛의 시작과 중지는 `systemctl`이 낫습니다. `s6 live stop`은
  `ExecStop=`을 실행하고(`UNIT.stop`을 통해, 위 참고), `s6 process restart`는 실행하지 않습니다.
- 타깃(번들)을 시작하면 `usable` 구성원까지 모두 시작합니다(`s6-rc`와 같음). udev의 장치
  타깃(`bluetooth.target` 등)이 이 동작을 이용합니다.
- SELinux: `s6-rc-update`와 `s6-rc-format-upgrade`는 관리자 셸에서 실행되면 `init_t`로
  들어갑니다(`dist/selinux/uinitconverter.cil`). 그래서 enforcing에서도 `s6 live install`과
  `s6 set apply`가 동작합니다. 이것이 없을 때는 스캔 디렉터리에 `init_t`가 읽지 못하는
  레이블이 붙어 설치가 멈췄습니다.
- 되돌리려면 `uinitconverter.db=previous`로 부팅하세요(마지막 것 이전에 설치된 데이터베이스).

## 설정

`/etc/uinitconverter/uinitconverter.conf`(os-release(5)처럼 `KEY=VALUE` 형식, 모든 키와 기본값은 `dist/uinitconverter.conf` 참고).
가장 중요한 키:

- `EXCLUDE`, `EXCLUDE_ADD`, `INCLUDE`: 어떤 유닛을 변환할지 정합니다. 줄의 순서는 상관없습니다. 템플릿(`NAME@.service`)을 제외하면 그것을 연결마다 실행하는 `Accept=yes` 소켓도 열지 않습니다.
- `DEP_MAP`, `DEP_MAP_ADD`: systemd 유닛 → `EXTRA_SOURCE`의 s6 서비스 대응.
- `EXTRA_SOURCE`: 생성된 스토어 다음에 저장소에 연결할 직접 작성한 s6-rc 스토어(기본값 `/etc/uinitconverter/s6:/etc/s6/sources`).
- `REPO_DIR`, `STORE_DIR`, `SET`, `DEFAULT_BUNDLE`: 저장소(s6.conf의 `repodir`), 생성된 스토어, reload가 커밋하고 설치하는 세트, 그 커밋이 부팅용으로 만드는 번들(`default`).
- `JOURNAL`: `yes`이면 systemd-journald를 실행하고 서비스 출력을 보냅니다. `no`(규칙 2에 따라 220부부터 기본값)이면 `LOG_DIR` 아래 서비스별 s6-log 디렉터리를 쓰고, s6 `syslog` 서비스가 syslog 데몬(`SYSLOG`)이므로 배포판의 `rsyslog.service`와 `syslog-ng.service`는 제외합니다(`INCLUDE`로 다시 포함할 수 있습니다).
- `LOG_DIR`: `JOURNAL=no`일 때 s6-log 디렉터리가 들어갈 위치.
- `LOG_USER`: s6-log 프로세스를 실행할 사용자(기본값 `uinitconverter-log`, 비우면 root).
- `SYSLOG`: `JOURNAL=no`일 때 s6 `syslog` 서비스가 실행할 데몬, `rsyslog`(기본값) 또는 `syslog-ng`(`initconvert init --syslog=`). 두 경우 모두 배포판의 `rsyslog.service`, `syslog-ng.service`는 제외됩니다. syslog-ng는 `/run/systemd/system`이 있으면(uinitconverter가 `sd_booted()`용으로 만듭니다) `/dev/log`를 직접 열지 않으려 하므로, run 스크립트가 소켓을 열어 `LISTEN_FDS`로 전달합니다.
  제외된 유닛이지만 그 데몬의 유닛에 대한 두 작업은 s6 `syslog` 서비스가 받습니다. logrotate의 `systemctl reload rsyslog.service`는 로그 파일을 다시 열게 하고(SIGHUP), 패키지 업데이트가 요청하는 try-restart는 데몬을 다시 시작합니다. 이때 1초쯤 `/dev/log`에 쓴 메시지는 받는 쪽이 없습니다. 직접 다시 시작하려면 `s6-svc -r /run/service/syslog`를 쓰십시오.
- `BUS`: s6 부팅의 시스템 버스, `daemon`(기본값) 또는 `broker`(`initconvert init --bus=`). `dbus` s6 서비스의 run 스크립트가 읽습니다.
- `RESOLVED`: `yes`이면 systemd-resolved를 실행합니다. `no`(규칙 2에 따라 220부부터 기본값)이면 그 유닛들을 `INCLUDE`에서 뺍니다(`initconvert init --resolved=no`처럼 `resolv` s6 서비스도 `uinitconverter-sysinit`에 넣어야 DNS가 동작합니다).
- `INIT`: 유닛을 변환할 대상 init 시스템. 지금은 `s6`만 있고, 다른 값이면 모든 도구가 설정 오류로 멈춥니다.
- `TOOLS`: uinitconverter 프로그램이 실행하는 다른 패키지의 프로그램을 이름별로 바꿉니다(`TOOLS="s6-svc=/opt/s6/bin/s6-svc mount=/usr/local/bin/mount"`). 패키지를 다른 것으로 바꾸거나 다른 위치에 설치했을 때 다시 빌드하지 않아도 됩니다. 목록에 없는 이름은 지금처럼 `PATH`에서 찾습니다. 대상은 s6/s6-rc 도구, `mount`/`umount`/`swapon`/`swapoff`, `useradd`, `journalctl`, `initconvert init`이 실행하는 프로그램(`restorecon`, `semanage`, `semodule`, `grub2-editenv`, `systemctl` 등), 생성된 로거의 `s6-log`입니다. 서비스 상태는 `s6-svstat`을 실행하지 않고 `supervise/status`(s6 2.15의 형식)에서 읽으므로, `s6-svstat=`은 그 파일의 형식이 다를 때만 쓰입니다. `dist/`의 s6 서비스 정의는 아직 이름으로 실행합니다.
- `ALLOW_UIDS`: 유닛을 관리할 수 있는 root 외 사용자.
- `USER_MANAGER`, `USER_EXCLUDE`, `USER_FALLBACK_ON`: [s6 사용자 매니저](#s6-사용자-매니저-삭제됨)와 함께 삭제되었습니다. 아직 받아들이지만 무시합니다.
- `UDEV_DIR`, `UDEV_MONITOR`: udev 데이터베이스 위치(`/run/udev`, 비우면 장치가 요청하는 유닛을 시작하지 않음)와 udevd 이벤트를 따를지 여부.
- `INCLUDE`: 기본값으로 uinitconverter에서 동작하는 systemd 서비스(logind, hostnamed, localed, timedated, resolved, 절전 서비스)를 포함합니다. 다음은 s6 oneshot으로 대체했습니다(규칙 2). 콘솔 키맵과 글꼴(`vconsole`: systemd-vconsole-setup 대신 `/etc/vconsole.conf`로 kbd의 `loadkeys`와 `setfont`), 부팅 사이에 유지하는 화면·키보드 밝기(`backlight`, systemd-backlight 자신의 파일 `/var/lib/systemd/backlight`), tmpfiles가 끝난 뒤 일반 사용자 로그인 허용(systemd-user-sessions 대신 tmpfiles 단계가 `/run/nologin`을 지우고 `rc.shutdown`이 다시 씀). `/etc/machine-id`가 없으면 dbus의 `dbus-uuidgen`이 만듭니다. 초기 부팅 단계는 `initconvert` 자신이 합니다(`/usr/libexec/uinitconverter/early STEP`은 그 링크입니다). 직접 작성한 s6 서비스(dbus, syslog, udevd, coredump, earlyoom, journal-relay, fd 저장소)가 프로그램을 실행하기 전에 하는 일도 마찬가지입니다. 각 `run`은 execline 한 줄 `initconvert svc NAME`이며, 마지막에 프로그램을 exec합니다(규칙 6). s6-linux-init의 `rc.init`, `rc.shutdown`, `rc.shutdown.final`도 각각 execline 한 줄(`initconvert rc init|shutdown|shutdown-final`)이고, `/usr/sbin/init-selinux`와 kernel-install 플러그인(`/usr/lib/kernel/install.d/90-uinitconverter.install`)은 `initconvert`의 링크입니다. 무선 상태(rfkill)는 systemd-rfkill 대신 `rfkill` s6 oneshot이 유지합니다. 부팅 때 util-linux `rfkill`로 장치마다 soft block을 복원하고, 종료할 때 상태를 systemd-rfkill 자신의 파일(`/var/lib/systemd/rfkill/ID_PATH:TYPE`)에 저장하므로 systemd 부팅 항목과 상태를 공유합니다. systemd-rfkill과 달리 정상 종료할 때만 저장하며, 부팅 중 udev settle 뒤에 나타난 장치는 상태를 그대로 둡니다.

## 소스 구조

```
crates/                    본체 (Cargo 작업공간 하나)
  uinitconverter-base/           본체의 모든 크레이트가 함께 쓰는 부분
    unit.rs                유닛 파일 파서, 단어 분리, 시간 간격
    loader.rs              검색 경로, 별칭, 템플릿, 드롭인, 지정자
    config.rs, keyvalue.rs uinitconverter.conf, 이 파일과 os-release의 형식
    util.rs                작은 도우미(glob 일치 등). util/: supervise.rs(s6-supervise의 파일),
                           users.rs, names.rs, quote.rs, process.rs, syslog.rs
    tools.rs               TOOLS=: 다른 패키지에서 실행하는 프로그램
    state.rs               유닛별 상태 파일(RUN_DIR/units/<유닛>/)
    index.rs               생성된 데이터베이스의 색인(유닛 → s6-rc 서비스)
    fdstore.rs             fd 저장소 클라이언트
    calendar.rs            OnCalendar= 파서와 다음 실행 시각 검색
    timerspec.rs, pathspec.rs, mountunit.rs   .timer/.path/.mount 유닛의 내용
    acceptspec.rs          Accept=yes .socket 유닛의 내용과 그중 지원하는 것,
                           열지 않는 소켓
    snapshot.rs            데이터베이스를 생성할 때의 유닛, 데이터베이스에 함께 담김
    servicedir.rs          유닛을 실행하는 s6 서비스 디렉터리의 파일(execline run/finish, 타임아웃)
    owndir.rs              서비스의 사용자가 소유할 수 있는 경로 아래의 디렉터리와 파일
    inotify.rs             작은 inotify 래퍼
    genout.rs              initconvert-gen이 출력하고 데몬이 읽는 줄(reload 결과, plan 보고서)
    fake_store.rs          fd 저장소 대역, 본체의 테스트에서만 씀
  uinitconverter-install/        enable/disable/mask/preset, 유닛 파일 상태
  uinitconverter-exec/           서비스 프로세스를 준비하는 부분:
    sandbox.rs             네임스페이스와 마운트(systemd의 순서대로). sandbox/: mounts.rs,
                           private.rs(/tmp, /dev, /sys, loopback), caps.rs, userns.rs
    seccomp.rs             SystemCallFilter=. seccomp/: restrictions.rs(나머지 seccomp 기반
                           설정), libseccomp.rs
    bpf.rs                 DevicePolicy=/DeviceAllow=, IPAddressDeny=/IPAddressAllow=(cgroup eBPF).
                           bpf/: asm.rs, device.rs, firewall.rs, kernel.rs(bpf(2))
    cgroup.rs              systemd 호환 cgroup 구조와 자원 제어
    selinux.rs, pam.rs     레이블과 접근 검사(libselinux), PAMName=(libpam), 둘 다 dlopen으로
    socket.rs              소켓 유닛(sd_listen_fds)
    execcmd.rs, conditions.rs   Exec*= 명령줄, Condition*/Assert*
    envfile.rs             EnvironmentFile=, locale.conf
  uinitconverter-client/         데몬용 작은 D-Bus 클라이언트
  uinitconverter-version/        --version이 보여 주는 빌드 버전(RPM 버전-릴리스 또는 git 커밋)
  uinitconverter-gen/            계획 → s6-rc 소스, 컴파일, s6-rc-update, 보고서 (도구 initconvert-gen):
                           plan.rs, keys.rs(변환하는 설정), report.rs,
                           s6.rs와 s6/: source.rs(스토어), set.rs(저장소와 세트),
                           live.rs(reload 중의 실행 중인 시스템)
  uinitconverter-runner/         실행 환경, 준비 완료 신호, 재시작 정책 (도구 initconvert-runner)
    runner.rs              Runner 타입과 run 명령
    runner/                finish.rs, oneshot.rs(up, down), control.rs(정지, reload), exec.rs,
                           environment.rs, stdio.rs, tty.rs(getty의 콘솔 설정),
                           sockets.rs, forking.rs,
                           notify.rs(준비 완료 도우미), status.rs(종료 결과),
                           connection.rs(Accept=yes: accept와 connection)
    supervisor.rs          러너가 s6-supervise에 묻는 것
  uinitconverter-timers/         timer.rs, pathunit.rs: 타이머와 path 유닛 러너 (도구 initconvert-timers)
  uinitconverter-devices/        장치가 요청하는 유닛, udev에서 (도구 initconvert-devices)
  uinitconverterd/               D-Bus API: 디스패치, 속성, s6 백엔드, private 소켓,
                           요청 시 인스턴스(dynamic.rs), systemd-run(transient.rs),
                           SELinux 접근 검사(access.rs) (도구 initconvertd)
    daemon/mod.rs          Daemon 타입, 유닛 불러오기, 메인 루프
    daemon/                dispatch.rs, manager.rs(Manager 메서드), jobs.rs,
                           s6.rs(s6 도구 호출), status.rs(유닛 상태), startstop.rs,
                           beside.rs(실행 중인 s6-rc change와 나란히 하는 시작),
                           relations.rs(Conflicts=, PartOf=, StopWhenUnneeded=),
                           held.rs(작업이 맡은 유닛), changes.rs(주기적인 작업이 기다리는
                           변화),
                           stored.rs(fd 저장소에 보내는 요청),
                           props.rs와 props/: unit.rs, service.rs, types.rs,
                           prop_order.rs(systemd의 순서), introspect.rs,
                           private.rs(/run/systemd/private), received.rs(메시지와
                           함께 온 디스크립터),
                           scopes.rs(StartTransientUnit), accept.rs(Accept=yes
                           연결 인스턴스), caller.rs, errors.rs
  uinitconverter/                알맞은 도구를 실행하는 initconvert 명령과 `initconvert init`.
                                 부팅 자체의 단계(규칙 6): early.rs(초기 부팅), svc.rs(직접 작성한
                                 s6 서비스의 시작), rc.rs(2단계, 종료, init-selinux),
                                 kinstall.rs(kernel-install 플러그인), initramfs.rs(s6 initramfs).
                                 early/: mounts.rs, devices.rs, settings.rs, zram.rs,
                                 initramfs/: build.rs, image.rs(그 단계),
                                 init.rs와 init/: options.rs, checks.rs, boot.rs(부팅 항목),
                                 s6.rs, report.rs, 그리고 paths.rs
standalone/                별도 프로젝트. 각각 README와 spec이 있습니다
  uinitconverter-fdstore/        파일 디스크립터 저장소 서버
  uinitconverter-journal-relay/  journald 클라이언트 소켓을 syslog로 전달(JOURNAL=no)
dist/                      설정, s6 서비스(execline 한 줄 run),
                           s6-linux-init 골격(execline 한 줄 스크립트),
                           SELinux 모듈(selinux/), s6 initramfs의 트리(initramfs/),
                           부팅 단계가 systemd-tmpfiles에 주는 목록(tmpfiles/),
                           로거의 사용자(sysusers.conf)
packages/                  본체 도구의 RPM spec(도구마다 하나), 빌드 스크립트, github-release.sh
dist/rpm/                  dist/skarnet.versions에 있는 skarnet 패키지의 spec과 빌드 스크립트
tests/                     비특권 샌드박스, 시나리오 검사, systemctl 래퍼,
                           root/QEMU 검사(bpf-root, initramfs, confine-vm),
                           GNOME VM(gnome-vm, vm-s6-boot, vm-user-manager, 메모리와 부팅
                           시간을 재는 vm-bench), 진단 수집, 메모리와 강화 설정 비교,
                           update-syscall-groups
```

### 도구 사이의 약속

도구들은 따로 실행되는 프로그램이고, 실행 중에 아래 형식에 맞춰 서로 통신합니다. 형식마다 정의가
한 곳에 있고, 한쪽이 거기서 벗어나면 실패하는 테스트가 있습니다. 그래서 한 도구를 고쳐도 다른 도구가
조용히 망가지지 않습니다. 정의를 바꿀 때는 그 테스트도 함께 바꾸세요.

| 약속 | 정의 위치 | 사이 | 테스트 |
|---|---|---|---|
| `result` 상태 값(`success`, `exit-code`, ... 그리고 `success`로 보이는 우리 값 `running`) | `base/state.rs`, `state::result` | 러너가 쓰고 데몬이 읽어 `Result`로 내보냄 | `state::tests`: 러너·데몬·타이머에서 `keys::RESULT` 옆에 리터럴 값이 없는지 |
| 러너와 타이머의 명령(`run`, `finish`, `up`, `down`, `stop-atom`, `accept`, ..., `timer-run`, `path-run`) | `base/config.rs`, `runner_cmd`, `timers_cmd` | gen의 스크립트, 데몬, `initconvert svc`(`confine`), 러너 | 러너의 `Cmd` 열거형(처리하지 않은 명령은 빌드되지 않음), `cmd_tests`(목록, `dist/s6`), `config::contract_tests`(gen과 데몬에 리터럴 명령이 없는지) |
| fd 저장소 프로토콜과, 저장소가 받을 자리가 없었던 삭제 요청(`RUN_DIR/fdstore-drop`: initconvertd나 러너가 남기고, 나중에 둘 중 하나가 보냄) | [fdstore-protocol.md](fdstore-protocol.md) | 본체의 클라이언트(`base/fdstore.rs`), 독립 도구 `initconvert-fdstore`(공유 코드 없음)와 다른 사람의 서버 | `base/tests/fdstore_server.rs`: 본체의 클라이언트로 서버를 규약과 대조(독립 도구나 `UINITCONVERTER_FDSTORE_BIN=`의 서버. 둘 다 없으면 메모를 남기고 건너뜀); `fdstore::tests::a_removal_without_room_is_owed` |
| `uinitconverter.conf`의 키 | `base/config.rs`, `KEYS`, `REMOVED_KEYS` | 파서, `dist/uinitconverter.conf`, `initconvert init` | `config::contract_tests`(파서의 키, dist 파일), `init::tests::init_writes_known_keys` |
| 유닛 스냅샷: 데이터베이스를 만든 유닛(longrun은 자기 `data/unit`, 나머지와 인덱스는 `uinitconverter-units` 보관 서비스의 `data/`) | `base/snapshot.rs`(형식은 맨 위) | gen이 쓰고, 러너, 타이머, 데몬이 읽음 | `snapshot::tests`(다시 읽으면 로드한 유닛과 같음), gen의 `database_carries_its_units`, `check.sh`(라이브 데이터베이스의 보관 서비스, `usable` 유지) |
| `initconvert-gen reload`와 `plan`의 출력 | `base/genout.rs`(형식은 파일 맨 위), `Reloaded`, `plan_entry` | gen이 출력하고 데몬이 읽습니다(reload의 유닛 수, 데이터베이스, 세트 변경. 유닛을 관리할 수 없는 이유) | `genout::tests`(출력과 해석의 왕복. gen은 이 함수들로만 출력합니다) |
| 생성된 데이터베이스의 색인 | `base/index.rs`, `Index::render`와 `Index::load` | gen이 쓰고 러너와 데몬이 읽음 | `index::tests::render_and_load_round_trip` |
| 종료 표시(`RUN_DIR/shutting-down`) | `base/config.rs`, `SHUTTING_DOWN`, `Config::shutting_down` | `initconvert rc shutdown`이 쓰고, 그 뒤로 gen과 데몬은 새로 시작하지 않음 | `config::tests::shutting_down_marker`, `config::contract_tests`(코어에 이름을 리터럴로 쓰지 않음), `check.sh`(데몬의 종료 검사) |
| 유닛 상태의 프로세스 키(`mainpid`, `runner`, `stop-runner`: PID이고, 시작 시각은 `KEY-start`) | `base/state.rs`, `UnitState::set_process`와 `signal_process` | 러너가 쓰고, 러너와 데몬이 이를 통해 신호를 보냄 | `state::tests::a_reused_pid_is_not_the_recorded_process` |
| 유닛의 조건 검사 결과(`conditions`) | `exec/conditions.rs`, `Evaluation::record`와 `recorded` | 러너가 쓰고, 데몬이 보여 줌 | `conditions::tests::results_are_those_recorded`, `check.sh`("a condition that was not checked") |
| `network-pre.target`보다 먼저 시작할 서비스의 번들(`uinitconverter-before-network-NNN`, 번호 순서대로) | `base/config.rs`, `BEFORE_NETWORK` | gen이 쓰고, `initconvert rc init`이 그중 런레벨에 있는 것을 시작함 | gen의 `before_network_bundles`, `config::contract_tests`(코어에 이름을 리터럴로 쓰지 않음), `check.sh`("a firewall starts before the network") |

도구들이 부르는 데몬의 D-Bus 메서드(`LoadUnit`, `StartUnit`, `Reload`, `StopInstances` 등)에는 따로
테스트가 없습니다. 샌드박스 테스트가 실제 데몬을 실제 클라이언트로 실행합니다.

