# 변경 이력

[English](CHANGELOG-us.md)

버전은 본체 패키지의 버전입니다. 독립 도구는 버전이 따로 있습니다.
릴리스 노트: [packages/release-notes](packages/release-notes).

## 0.7.0 (2027-01-01)

0.6.3 이후의 변경: 보안 업데이트, 슬라이스의 자원 제한, 저널 릴레이의 소켓 유지, root 프로세스의 권한 축소, 그리고 코드
전체 점검에서 나온 버그들의 수정입니다. 자세한 내용은 `work_history.md` 346~357부에 있습니다.

### 보안
- **zbus 5.19.2**(RUSTSEC-2026-0724, RUSTSEC-2026-0740, RUSTSEC-2026-0741). 이전 버전에서는 어느 시스템 버스를 쓰든
  로컬 사용자 누구나 initconvertd를 끝낼 수 있었습니다. s6가 다시 시작하지만 진행 중이던 작업은 사라지고, 되풀이할 수
  있었습니다.
- **polkit을 기다리는 일반 사용자의 호출**이 initconvertd의 메모리를 수백 MB까지 쓸 수 있었습니다. 이제 속성 값은
  인가를 받은 뒤에 읽고, 한 사용자의 진행 중인 호출은 모두 합쳐 16 MiB까지입니다(호출 256개 제한과 별도).
- **다른 사용자가 바꿀 수 있는 소켓 디렉터리**(`sssd-*.socket` 유닛, Fedora에서는 꺼져 있음): root가 옛 소켓을 지우고
  바인딩하고 레이블을 붙이는 일을 심볼릭 링크로 다른 곳에 돌릴 수 있었습니다. 이제 러너가 디렉터리를 연 채로
  작업합니다. 소켓, FIFO, 특수 파일, `Symlinks=`, 상태 디렉터리에 모두 해당하며, 샌드박스도 각 경로를 한 번만 찾습니다.
- 타이머, path 유닛, `initconvert-devices`는 시작한 뒤 capability를 버립니다(path 유닛은 CAP_DAC_READ_SEARCH만
  유지). `Type=notify` 서비스의 도우미는 CAP_KILL만 유지합니다.
- 저널 릴레이가 보낸 쪽 이름의 길이를 제한하고, 빈 이름 대신 프로세스 이름을 씁니다.

### 추가
- **슬라이스의 자원 제한을 적용합니다.** 슬라이스의 유닛 파일과 드롭인에 적은 `MemoryMax=`, `MemoryHigh=`,
  `CPUQuota=`, `CPUWeight=`, `IOWeight=`, `TasksMax=`입니다. Fedora에서는 모든 `user-UID.slice`가 `TasksMax=33%`를
  받고, cockpit과 xfs_healer의 슬라이스도 자기 제한을 받습니다.
- `StateDirectory=이름:링크`. `CacheDirectory=`와 `LogsDirectory=`도 같습니다. `malcontent-webd.service`가 시작됩니다.

### 수정
- **`JOURNAL=no`이고 dbus-broker를 쓸 때 `journal-relay`를 재시작하면, 실패하는 D-Bus 서비스 시작에 재부팅할 때까지 답이
  오지 않았습니다.** 이제 릴레이가 재시작하는 동안 소켓을 fd 저장소에 보관합니다.
- SELinux enforcing에서 `systemd-run`으로 만든 타이머가 서비스를 시작하지 못했습니다.
- 시작이 거부된 타이머를 실행된 것으로 셌습니다. `systemctl list-timers`에 그렇게 나왔고, `Persistent=` 타이머의 놓친
  실행을 다시 하지 않았습니다.
- 유닛 별칭의 드롭인과 `.wants/`, `.requires/`, `.upholds/` 디렉터리를 무시했고(`default.target.wants/`,
  `display-manager.service.d/`), 드롭인 디렉터리의 순서가 systemd와 다를 때가 있었습니다.
- `ReadWritePaths=`에 `/`나, `ProtectSystem=` 또는 `ProtectHome=`이 보호하는 경로를 적으면 쓸 수 있게 됐습니다. 이제
  systemd처럼 읽기 전용으로 남습니다.
- `TasksMax=N%`를 systemd처럼 커널의 제한 중 가장 작은 값을 기준으로 계산하고, `TasksMax` 속성은 실제 적용된 값을
  보여 줍니다.
- 소켓 유닛의 FIFO에 SELinux 정책의 레이블을 붙입니다(`dm-event.socket`).
- 버스 연결이 끊기면 initconvertd가 로그를 남깁니다.

코드 전체 점검에서 나온 것:
- **`JOURNAL=no`이면 logrotate 뒤에 rsyslog(syslog-ng)가 다음 부팅까지 옛 로그 파일에 계속 썼습니다.** 이제
  `systemctl reload rsyslog.service`가 s6의 syslog 데몬에 전달되고, 그 패키지를 업데이트하면 데몬이 다시 시작합니다.
- **`ExecStopPost=`이 5초를 넘으면 중간에 끊기고, `Restart=`와 상관없이 서비스가 다시 시작했습니다.** 이제
  `TimeoutStopSec=`까지 기다립니다.
- SIGTERM으로 끝나지 않는 서비스는 강제로 끝낸 뒤에도 s6-rc에 실행 중으로 남았습니다.
- `TimeoutStopSec=`가 oneshot의 `ExecStop=`과 모든 서비스의 `ExecStopPost=`에는 적용되지 않아, 멈춘 명령이 정지를 끝없이
  막을 수 있었습니다. `-`가 붙은 명령이 시간을 넘기면 다음 명령이 이어서 실행되던 것도 고쳤습니다.
- **`RemainAfterExit=yes`**가 oneshot 이외의 유형에서도 동작합니다. libvirt-guests와 rpc-statd-notify 같은 서비스가
  `active (exited)`로 남고, 정지할 때 `ExecStop=`이 실행됩니다.
- 종료할 때 `ExecStop=`이 없는 요청 시 인스턴스는 정지 시그널 없이 마지막에 강제로 끝났습니다. 이제 먼저 멈춥니다.
- 멈추지 못한 인스턴스의 정지가 성공으로 보고되고, 실행 중인 서비스를 관리 대상에서 잃었습니다. 이제 결과가 `timeout`입니다.
- 정지 직후의 시작이 앞선 시작의 취소 결과를 그대로 받거나, 서비스가 정리되는 동안의 시작이 사라질 때가 있었습니다.
- 끝났거나 죽은 서비스의 `systemctl reload-or-restart`가 시작하지 않고 실패했습니다.
- `systemctl disable`이 유닛의 다른 이름과 `Also=`에 적힌 유닛의 링크를 남겼습니다.
- `Persistent=` 타이머는 한 번도 실행된 적이 없으면 놓친 실행을 알지 못했습니다. 이제 첫 시작부터 셉니다. `OnBootSec=0`도
  동작합니다.
- 드라이버나 파일이 빠진 채로 initramfs 만들기가 성공으로 끝날 수 있었습니다. 이제 실패하며, 부팅 항목은 Fedora의
  initramfs를 그대로 씁니다.
- 유닛에서 뺀 `TasksMax=`, `MemoryMax=`, `MemoryHigh=`, `CPUQuota=`가 남은 cgroup에 계속 적용됐습니다.
- `systemctl kill --kill-whom=`이 systemd처럼 답합니다. 모르는 값은 거부하고, 주 프로세스가 없으면 오류입니다.
- 이미 마운트된 `.mount` 유닛의 시작이 이전의 실패 결과를 답할 때가 있었습니다.
- fstab의 네트워크 파일 시스템은 마운트하지 않는데 알려 주지 않았습니다. 이제 `initconvert init`과 부팅 로그가 알려 줍니다.
  `docs/etc.md`에 `.mount` 유닛 예시가 있습니다.

### 변경
- **`TimeoutStartSec=`와 `TimeoutStopSec=`의 기본값이 90초에서 45초로 바뀝니다.** Fedora의 systemd와 같습니다. 더 긴
  시간이 필요한 서비스에는 드롭인으로 적으세요. `.mount`와 `.swap`은 90초 그대로입니다.
- 변환 보고서가 `.mount`와 `.swap`의 `TimeoutSec=`를 지원하지 않는 설정으로 표시합니다.
- 샌드박스에 Linux 5.12 이상이 필요합니다.
- 다른 사용자의 디렉터리에 있는 심볼릭 링크가 유닛의 소켓이나 상태 디렉터리로 이어지면 시작이 실패합니다. 링크와 그
  디렉터리가 모두 root의 것일 때만 따라갑니다.
- `dist/rpm`의 skarnet 패키지: `s6-supervise`와 `s6-log`에 skalibs를 넣었습니다. 데스크톱의 서비스 수에서 메모리를 약
  9 MiB 줄입니다.
- 독립 도구: `uinitconverter-journal-relay` 0.4.0. `JOURNAL=no`이면 본체에 이 버전이 필요하며, 더 낮은 버전은 패키지
  관리자가 거부합니다.

## 0.6.3 (2026-12-30)

0.6.2 이후의 변경: 버그 수정과, 공격 표면 분석에서 나온 심각도 낮은 보안 문제들의 수정입니다. 자세한 내용은
`work_history.md` 340~344부에 있습니다.

### 수정
- **다른 s6-rc가 멈춘 바로 그 순간에 다시 시작된 서비스**(`s6 set apply`가 bluetoothd를 멈추자마자 D-Bus가 다시
  찾는 경우)가 실행 중인데도 `systemctl`과 s6-rc에는 꺼진 것으로 나왔고, `JOURNAL=no`에서는 로거도 꺼져 있었습니다.
  옛 프로세스가 아직 끝나는 중에 온 시작 요청은 성공했다고 답하고 아무것도 시작하지 않았습니다.
- **uresourced가 아무 효과도 없었습니다.** 활성 사용자의 세션을 위해 요청하는 CPU, I/O 가중치와 메모리 보호를
  받기만 하고 버렸습니다. 이제 적용하며, `systemctl set-property`는 적용하지 않는 설정에 성공이라고 답하지 않고
  거부합니다. cgroup 트리도 systemd처럼 `memory_recursiveprot`로 마운트합니다.
- **주석에 UTF-8이 아닌 바이트가 있는 `EnvironmentFile=`**을 파일째 거부했습니다. 이제 systemd처럼 이름과 값만
  UTF-8이면 됩니다.
- 재적재가 데이터베이스를 바꾸는 순간에 시작된 서비스가 소켓을 받지 못할 수 있었습니다.
- **`JOURNAL=no`에서 서비스를 멈추고 유닛 파일을 지운 뒤에는(패키지 삭제) 모든 reload가 다음 부팅까지 보류됐습니다.**
  남아 있는 로거를 실행 중인 서비스로 셌기 때문입니다.
- `EXCLUDE_ADD=` 뒤에 `EXCLUDE=` 줄이 있으면 추가한 유닛이 빠졌습니다. 이제 줄의 순서는 상관없습니다.
- syslog-ng(`SYSLOG=syslog-ng`)가 rsyslog처럼 자기 유닛의 샌드박스, 제한, cgroup으로 실행됩니다.
- `initconvertd --help`가 없어진 명령 `fdstore`를 더는 보여 주지 않습니다.

### 보안
- **시스템 버스가 일반 사용자의 호출을 systemd의 정책대로만 전달합니다.** 함께 설치하던 버스 정책 파일이 더 많은
  것을(uinitconverter 자체 인터페이스까지) 허용해서 없앴습니다.
- 다른 사용자가 바꿀 수 있는 디렉터리 안의 마운트 지점(`/etc/fstab`과 `.mount` 유닛)은 확인한 바로 그
  디렉터리에 마운트합니다. 전에는 확인한 뒤에 경로를 바꿔치기할 수 있었습니다.
- 시작 중인 `Type=notify` 서비스의 알림 소켓 경로를 아는 사용자가 그 시작 제한 시간을 멈추게 할 수 있었습니다.
- 거절된 D-Bus 활성화가 그때마다 root로 유닛 변환 계획을 새로 만들었습니다. 이제 마지막 reload의 보고서를 읽습니다.
- `DevicePolicy=`에 오타가 있으면 `DeviceAllow=`와 `PrivateDevices=`의 장치 제한까지 꺼졌습니다.
- 제외한 템플릿이 그 `Accept=yes` 소켓의 연결마다 여전히 실행됐습니다. 이제 그런 소켓은 열지 않습니다.
- journal relay는 소켓을 열기 전에 발신자 확인을 켜고, `/run/systemd/private`는 인증 메시지의 순서를 지킵니다.

### 변경
- `initconvert init`은 `--selinux=`와 `--grub=no`를 함께 받지 않습니다. SELinux 모드는 부팅 항목에 있는데
  `--grub=no`는 그 항목을 그대로 둡니다. 전에는 바뀌지 않았는데도 enforcing으로 부팅한다고 알렸습니다.
- 변환 보고서가 서비스의 `Slice=`에 적힌 제한이 적용되지 않는다고 경고합니다.
- 독립 도구: `uinitconverter-journal-relay` 0.3.2.

## 0.6.2 (2026-12-30)

0.6.1 이후의 변경: 시작과 재적재가 멈추던 문제를 고쳤고, 도구 하나를 없앴고, Fedora의 기본 설정에는 없는
구성에서만 해당하는 보안 문제들을 고쳤습니다. 자세한 내용은 `work_history.md` 324~337부에 있습니다.

### 수정
- **부팅할 때마다 나던 SELinux 거부:** `/run/systemd/inaccessible/blk`를 만들지 못했습니다. systemd가 사용자
  서비스에서 블록 장치를 숨길 때 대신 쓰는 파일입니다.
- **`RestartSec=`이 긴 서비스가 첫 시도에 실패하면 `systemctl start`가 시작 제한 시간까지 기다렸고**, 뒤따른
  `systemctl stop`도 함께 기다렸습니다. 이제 systemd처럼 첫 시도의 결과로 바로 끝나고(`Type=simple`과
  `exec`는 성공, 나머지는 실패) 서비스는 계속 다시 시도합니다. 정지는 진행 중인 시작을 취소하며, 재시도를
  기다리는 서비스를 정지하거나 시작하면 바로 처리됩니다.
- **`systemctl daemon-reload`가 멈추고 그 뒤의 시작도 모두 멈출 수 있었습니다.** 같은 순간에 인스턴스(`foo@bar.service`)가
  시작하거나 멈출 때(이때는 실행 중인 서비스도 꺼질 수 있었습니다), 또는 initconvertd를 거치지 않은 `s6-rc change`가
  돌고 있을 때입니다.
- **`.path` 유닛이 동작을 멈췄습니다.** 바로 끝나는 서비스를 64번쯤 연달아 시작한 뒤에 그랬습니다.

### 제거
- **`uinitconverter-linkwatch`.** 이 도구가 풀어 주던 멈춤이 이제 생기지 않으며, 검사에서도 할 일이
  없었습니다. `dnf upgrade`가 패키지를 지웁니다. 실행 중인 시스템에는 업데이트를 마치는 재부팅까지 그 서비스가
  남아 있고, 그때까지 새 유닛은 시작할 수 없습니다.

### 보안
모두 Fedora의 기본 설정에는 없는 구성에서만 해당합니다.
- **서비스의 디렉터리**(`StateDirectory=` 등, 소켓의 디렉터리): 서비스의 사용자가 자기 디렉터리에 마운트한
  FUSE 파일 시스템 안의 심볼릭 링크나, 지금은 root의 것인 디렉터리에 그 사용자가 남긴 심볼릭 링크로
  root를 다른 곳으로 이끌 수 있었습니다.
- **`RequiresMountsFor=`가 있는 서비스가 마운트에 실패해도 시작되어** 마운트 지점 아래의 디렉터리에
  썼습니다. 이제 `Requires=`처럼 시작하지 않으며, 그 서비스를 시작하면 마운트를 다시 시도합니다.
- **마운트 지점이 사용자의 디렉터리 안에 있는 `/etc/fstab`:** 사용자가 그것을 심볼릭 링크로 바꿔 다음 부팅 때
  파일 시스템이 다른 곳에 마운트되게 할 수 있었습니다. 이제 그런 줄은 마운트하지 않습니다. root의 심볼릭
  링크는 전처럼 됩니다.
- **사용자의 디렉터리 안에 있는 `.mount` 유닛의 정지:** 사용자가 다른 파일 시스템이 대신 내려가게 할 수
  있었습니다.
- **`.socket` 유닛의 `RestrictNetworkInterfaces=`, `IPIngressFilterPath=`, `IPEgressFilterPath=`**를
  무시했습니다. 이제 이 중 하나가 있고 IP 주소나 포트를 여는 유닛은 `IPAddressDeny=`처럼 열지 않습니다.

## 0.6.1 (2026-12-29)

0.6.0 이후의 변경: 절전 뒤에 남던 실패 표시와 보안 문제 하나를 고쳤습니다. 자세한 내용은
`work_history.md` 314~321부에 있습니다.

### 추가
- **RPM에 프로그램에 들어가는 Rust 크레이트의 라이선스가 들어 있습니다**(`THIRD-PARTY-LICENSES`). 전에는
  빠져 있었습니다.

### 변경
- **`uinitconverter.conf`를 os-release(5)의 형식대로 읽습니다.** `KEY=값`과 `KEY="값"`은 그대로입니다.
  이제 따옴표로 묶은 값 뒤에 주석을 쓸 수 있고, 닫는 따옴표가 없으면 그 줄만 건너뜁니다.
  `export KEY=값`과 줄 끝의 `\`로 이어 쓰는 것은 더는 읽지 않습니다(이어 쓰려면 값을 따옴표로 묶으세요).

### 수정
- **절전할 때마다 `systemd-suspend.service`가 실패로 표시됐습니다.** 절전 자체는 됐습니다. 이제
  `FreezeUnit`과 `ThawUnit`은 "지원하지 않음"으로 답하고, 그러면 systemd-sleep은 사용자 세션을
  얼리지 않고 진행합니다.

### 보안
- **모든 로컬 사용자가 `Type=dbus` 서비스의 시작을 `TimeoutStartSec=`을 넘겨 붙잡을 수 있었습니다.** 그러면
  다른 서비스의 시작과 정지도 막혔습니다. 버스에서 서비스의 이름을 기다리는 도우미가 이제 버스에서 파일
  디스크립터를 받지 않고, 버스가 답하지 않아도 제한 시간을 지킵니다. 타이머, path 유닛, 장치 도우미도
  받지 않습니다. 이전의 모든 릴리스에 해당합니다.
- **두 번째 보안 점검에서 찾은 것을 공개했습니다.** 수정이 들어간 아래 0.5.3의 보안 항목에 있습니다.

## 0.6.0 (2026-12-29)

0.5.3 이후의 변경: root로 실행하는 것을 줄였고, fd store를 하나로 합쳐 규약을 정했고, 두 가지를
삭제했고, 재적재가 더 안전해졌습니다. 자세한 내용은 `work_history.md` 305~311부에 있습니다.

### 삭제
- **0.3.0 이하에서의 직접 업데이트.** 먼저 0.4.0으로 업데이트하고 재부팅한 뒤 이 버전으로
  업데이트하세요(README의 "업데이트"). 직접 업데이트하면 다음 재부팅까지 로그인하지 못할 수 있습니다.
- **`initconvert-notify`**(`uinitconverter-notify` 패키지와 `initconvert notify`).
  `systemd-notify`가 같은 일을 합니다. 업데이트할 때 이 패키지는 제거됩니다.
- **`initconvertd`에 들어 있던 fd store.** 이제 `initconvert-fdstore` 하나만 있습니다.

### 변경
- **`initconvert init`에 fd store 서버가 필요합니다.** 작동하는 서버가 없으면 무엇을 설치할지
  알려 주고, 아무것도 바꾸지 않은 채 끝납니다. `uinitconverter-fdstore`를 설치하거나 직접 만든
  서버를 쓰세요. 규약은 `docs/fdstore-protocol.md`에 있습니다.
- **root가 필요 없는 것은 권한(capability) 없이 전용 사용자로 실행합니다:** 로거
  (`uinitconverter-log`, 새 키 `LOG_USER=`), journal relay(`uinitconverter-relay`), fd store
  (`uinitconverter-fdstore`). 사용자는 패키지가 만듭니다. 아직 root로 실행하는 것의 표는
  `docs/etc.md`에 있습니다.
- `uinitconverter-linkwatch`가 설치되어 있지 않으면 `initconvert init`이 경고합니다.
- **소켓 전달, 종료 횟수 세기, earlyoom의 시작**을 execline과 s6, runner에 맡겼습니다. udevd는
  2분 안에 세 번 종료하면 대체 방식으로 넘어갑니다.
- `docs/etc.md`에 메모리, 부팅, 종료 시간을 systemd와 비교한 벤치마크가 있습니다.

### 수정
- **재적재(`systemctl daemon-reload`, 모든 패키지 업데이트)가 드물게 세션을 포함한 모든 서비스를
  끝낼 수 있었습니다.** s6 2.15.1.1의 `s6-ftrigrd`는 업데이트 중에 supervisor가 다시 시작되면
  충돌할 수 있습니다. 이제 재적재는 꺼져 있는 서비스의 supervisor를 먼저 치워 다시 시작될 것을
  없앱니다. VM에서 한 번 보았고, 0.5.3 이하의 코드에도 있는 문제입니다.
- **sssd를 업데이트하면 sssd를 쓰지 않는 머신에서 그 유닛들이 실패했습니다.** 패키지의 재시작이
  꺼져 있던 것을 시작했습니다. 이제 try-restart는 실행 중이 아닌 유닛을 건드리지 않습니다. 다른
  유닛이 그것을 기다리고 있어도 같습니다.
- **재적재가 데이터베이스를 바꾸는 순간에 시작한 서비스나 타이머**가 "not in the live
  database"로 실패했습니다.
- **`systemctl restart`가 `RemoveOnStop=` 소켓의 파일을 지웠습니다.** `systemctl restart cups`
  뒤에 `/run/cups/cups.sock`이 없었습니다.
- **`ExecStart=`의 `$VAR`는 systemd처럼 값 안의 따옴표와 백슬래시를 따릅니다.** 전에는 공백이
  있는 따옴표 값이 인자 두 개가 됐습니다.
- **SELinux enforcing에서 `SYSLOG=syslog-ng`:** syslog 서비스를 재시작한 뒤에는 로그가 남지
  않았습니다.
- **journal relay, fd store, linkwatch가 설치되어 있지 않으면** 그 s6 서비스가 끝없이 다시
  시작했습니다.

## 0.5.3 (2026-12-28)

0.5.2 이후의 변경: 두 번째 보안 점검의 수정, systemd에 더 가까운 시작·정지·재시작.
자세한 내용은 `work_history.md` 291~301부에 있습니다.

### 수정
- **조건 때문에 건너뛴 `RemainAfterExit=yes` oneshot이 `active`로 나왔습니다.**
  이제 systemd처럼 `inactive`이고, 나중에 `systemctl start`를 하면 조건을 다시
  검사합니다. 전에는 그 시작이 아무 일도 하지 않았습니다.
- **부팅이 아직 시작하고 있는 유닛이 `inactive`로 나왔습니다.** 이제
  `activating`입니다. 다른 유닛의 시작이나 직접 실행한 `s6-rc change`가 시작하는
  유닛도 같습니다.
- **그런 유닛의 `systemctl stop`이 아무 일도 하지 않았습니다.** 끝났다고 했지만
  유닛은 그대로 올라왔습니다. 이제 systemd처럼 그 시작을 끝냅니다. 부팅의 나머지는
  계속되고, 멈춘 유닛을 요구하는 유닛만 시작하지 않습니다.
- **`systemctl restart` 뒤에 서비스가 꺼져 있을 수 있었습니다.** 예를 들어 chronyd는
  멈출 때 그 사실을 관리자에게 알리는데, 이 메시지가 재시작으로 방금 시작한 chronyd를
  멈췄습니다.
- **명령에서 따옴표로 감싼 `;`는 이제 systemd처럼 인자입니다.** 전에는
  `systemd-run find ... -exec ... ";"`가 줄의 나머지를 잃었습니다.
- **`[Unit]`의 `StartLimitInterval=`이 작동합니다.** `StartLimitIntervalSec=`의 옛
  이름이며 systemd는 지금도 받습니다. Fedora의 intel_lpmd가 씁니다(200초,
  `RestartSec=30`). 전에는 기본값 10초를 써서 제한에 걸리지 않았고, 계속 실패하면 끝없이
  다시 시작했을 것입니다.
- **재시작이 자기 자신을 기다릴 수 있었습니다.** 템플릿 인스턴스가 묶여 있는 유닛
  (`user@UID`가 묶인 `user-runtime-dir@UID`)이나 서로를 필요로 하는 유닛의 경우입니다.
  작업이 끝나지 않았고, 그 유닛의 다음 작업도 마찬가지였습니다.
- **보고서가 `TimeoutStopFailureMode=`를 유닛 수와 함께 한 번만 적습니다.** Fedora가 모든
  서비스에 설정하는 것이라 다른 경고가 그 사이에 묻혔습니다.

### 보안
- **두 번째 보안 점검에서 찾은 것을 고쳤습니다**(코어, 독립 도구, 빌드와 테스트
  스크립트). 0.5.3으로 업데이트하는 것을 권합니다.
- 찾은 것(2026-12-29에 공개). 점검은 심각도 높음 2개, 중간 45개, 낮음 91개를 적었고, 같은
  결함을 설명하는 항목도 있습니다. 코드를 읽기만 했고 실행하지는 않았습니다. 0.5.2까지의 모든
  릴리스에 해당한다고 보세요. 설치된 시스템에서는 모두 로컬 계정, 침해된 서비스 또는 유닛의
  특정 설정이 있어야 하며, 네트워크에서의 접근과 관련된 것은 "빠져 있던 보호"의 일부뿐입니다.
  - **높음: 로컬 사용자가 부팅 이미지를 통해 root가 될 수 있었습니다**(0.4.0~0.5.2).
    `mkinitramfs`가 root로 s6 initramfs를 만들 때 이름을 짐작할 수 있는 `/tmp` 아래의
    디렉터리를 썼습니다. 그 디렉터리를 먼저 차지한 사용자는 이미지에 들어가는 것을 바꿀 수
    있었고, 이 이미지는 LUKS 암호도 묻습니다. s6 initramfs를 쓰는 경우에만 해당합니다.
    0.5.3 이상으로 업데이트하면 이미지를 다시 만듭니다.
  - **서비스나 제한된 계정에서 root나 root의 파일에 이르는 길:**
    - `StandardOutput=file:` 등과 소켓의 디렉터리, `MakeDirectory=`가 서비스의 사용자가 만든
      심볼릭 링크를 따라갔습니다.
    - `.mount` 유닛이 `Where=`에 있는 심볼릭 링크의 대상 위에 마운트했습니다.
    - 한 템플릿의 인스턴스만 시작할 수 있는 사용자가 인스턴스 이름으로 인자나 명령을 넣을 수
      있었습니다.
    - `Exec*=`의 `!!`가 명령을 유닛의 `User=`가 아니라 root로 실행했습니다.
    - `ReadOnlyPaths=`와 `ProtectSystem=strict`를 함께 쓰면 `/proc/sys`, `/sys`, cgroup에 쓸 수
      있었습니다.
    - `RootDirectory=`가 있고 선택적인 `WorkingDirectory=`가 없으면 서비스가 자기 루트 밖의
      디렉터리를 계속 가지고 있었습니다.
    - 제한된 root 프로세스가 `initconvert-linkwatch`를 통해 다른 서비스를 시작할 수 있었습니다.
  - **모든 로컬 사용자가 시스템의 서비스 관리를 멈출 수 있었습니다.** D-Bus 호출의 아주 긴
    목록(`ListUnits*`, `AttachProcessesToUnit`)이 `initconvertd`의 메모리나 스레드 두 개를, 깊게
    중첩된 cgroup이 파일 디스크립터를 다 썼습니다. 닫을 때 멈추는 파일 디스크립터는
    `initconvertd`, fd store, journal relay 또는 서비스의 시작을 붙잡았습니다.
  - **서비스 하나가 다른 것을 방해할 수 있었습니다.** 작업 프로세스가 자기 서비스를 멈추거나 주
    프로세스를 바꿀 수 있었고(`NotifyAccess=`를 따르지 않았습니다), `PrivateTmp=`를 쓰는
    서비스가 `/run`을 가득 채울 수 있었습니다.
  - **알리지 않고 빠져 있던 보호:** `.socket` 유닛의 `BindToDevice=`, `IPAddressDeny=`,
    `IPAddressAllow=`. 임시 유닛의 시스템 호출, 주소, 장치 제한. 임시 유닛의 `UMask=`와 디렉터리
    모드(다른 수로 읽었습니다). 서비스의 사용자가 읽을 수 없는 `EnvironmentFile=`의 옵션. 그리고
    부팅 때 방화벽보다 네트워크가 먼저 올라올 수 있었습니다.
  - **빌드와 테스트:** 빌드와 테스트 스크립트가 다른 사용자가 미리 준비할 수 있는 `/tmp` 아래의
    디렉터리를 써서, 개발자의 권한으로 프로그램이 실행될 수 있었습니다. memtest 스크립트는
    사용자의 디렉터리에 root로 썼습니다(부팅 서비스를 설치했다면 `sudo tests/memtest.sh install`을
    다시 실행하세요). VM 이미지의 해시를 파일의 서명되지 않은 부분에서도
    읽었습니다.
  - **낮음:** 개별 샌드박스 설정을 우회하는 길, 재사용된 PID의 프로세스에 가는 신호, 실제 유닛이
    아니라 별칭으로 권한을 검사한 D-Bus 호출, 없던 사용자별 한도, 로그의 제어 문자, 다른
    사용자가 읽을 수 있던 root 전용 유닛 파일의 사본.
  - **그대로 둔 것:** 낮은 항목 가운데 몇 가지는 systemd 262의 동작과 같아서 일부러 두었습니다
    (`work_history.md` 298부).
  - 어느 커밋이 무엇을 고쳤는지는 `work_history.md` 320부에 있습니다.
- 이에 따라 달라지는 점:
  - **부팅 때 방화벽이 네트워크보다 먼저 시작합니다.** 지금까지는 firewalld와
    NetworkManager가 나란히 시작했습니다. 부팅은 방화벽을 최대 30초 기다리고, 넘으면
    없이 계속합니다. 한계는 `docs/etc.md`에 있습니다.
  - **`NotifyAccess=`를 따릅니다.** 유닛에 `NotifyAccess=all`이 없으면 서비스의 주
    프로세스만 상태 메시지를 보낼 수 있습니다.
  - **`PrivateTmp=` 디렉터리가 systemd처럼 호스트의 `/tmp`와 `/var/tmp`에 있습니다.**
    더는 `/run`에 두지 않습니다. SELinux 때문에 일부 파일은 systemd 부팅에서처럼 다음
    부팅까지 남습니다.
  - **`BindToDevice=`가 작동합니다.** 전에는 무시했습니다. 인터페이스가 없으면 시작이
    기다리다가(최대 90초) 실패합니다. 전에는 모든 인터페이스에서 연결을 받았습니다.
    보고서는 이제 쓰지 않는 `[Socket]` 설정을 알려 줍니다.
  - **`Exec*=`의 `!!`** 는 명령을 유닛의 `User=`로 실행합니다.
  - **`WorkingDirectory=`** 에는 서비스 사용자의 권한으로 들어갑니다.
  - **지정자**(`%i` 등)는 줄을 단어로 나눈 뒤에 바꿉니다. 다른 글자 없이 빈 값이 되는
    지정자는 빈 인자가 됩니다.
  - **소켓의 디렉터리**는 다른 사용자의 심볼릭 링크를 거쳐서 만들지 않습니다.
  - **`busctl`/D-Bus:** 아주 긴 목록의 `AttachProcessesToUnit`과 16 KiB가 넘는
    `SetUnitProperties`, `SetProperties` 호출에는 관리자 권한이 필요합니다.
    `ListUnits*` 호출은 이름이나 패턴을 4096개까지 받습니다.
  - **임시 유닛(`systemd-run -p ...`)이 요청한 제한을 적용할 수 없으면 시작하지
    않습니다.** `SystemCallFilter=`가 그 예이며, 전에는 제한 없이 시작했습니다. 임시
    유닛의 `DynamicUser=yes`에는 이제 거기에 딸린 보호도 적용됩니다.
  - **`IPAddressDeny=`나 `IPAddressAllow=`가 있는 `.socket` 유닛**은 IP 주소에서 받는
    것이면 열지 않습니다. 소켓에는 이 목록을 적용하지 않기 때문입니다.
  - **`.mount` 유닛:** `Where=`에 심볼릭 링크가 있으면 시작하지 않습니다. `/var/run/...`도
    그렇습니다(`/run/...`으로 쓰세요). 사용자가 제어하는 디렉터리 아래에는 쓰지 마세요.
  - **`EnvironmentFile=`:** root만 제어하는 파일은 서비스의 샌드박스와 사용자가 적용되기
    전에 읽으므로 그 옵션을 더는 잃지 않습니다. 선택적인 파일을 읽지 못하면 로그를 남깁니다.
  - **`StandardOutput=file:` 등**은 다른 사용자의 심볼릭 링크를 따라가지 않습니다. `.path`
    유닛의 `MakeDirectory=`도 같습니다.
  - **파일 디스크립터로 보내는 로그**(데이터그램에 담기에 너무 큰 것)는 journal relay가
    거부합니다(`JOURNAL=no`, Linux 6.16 이상). 더 오래된 커널에서는 사용자가 아직 relay를
    막을 수 있다고 로그에 남깁니다.
  - **유닛 파일의 `DynamicUser=yes`에 딸린 보호도 적용합니다**(`ProtectSystem=strict`,
    `PrivateTmp=` 등). 상태, 캐시, 로그 디렉터리는 0700입니다. `PrivateTmp=disconnected`가
    작동합니다.
  - **cgroup을 만들거나 들어갈 수 없는 서비스는 시작하지 않습니다.** 전에는 그 밖에서
    실행됐습니다. `ExecReload=`와 `ExecStop=`은 서비스의 cgroup에서 실행합니다.
  - **제한이나 보호 설정의 `systemctl set-property`는 오류입니다**(`MemoryMax=`,
    `DevicePolicy=`). 전에는 성공했다고 하고 아무것도 하지 않았습니다. 드롭인을 쓰세요.
  - **root가 아닌 사용자의 `systemctl start`**는 마지막 `daemon-reload`보다 새로운 유닛
    파일이면 재적재 권한도 필요합니다. 소켓의 작업에는 그 서비스에 대한 권한이 필요합니다.
  - **root가 아닌 사용자**는 D-Bus 호출을 동시에 256개까지 할 수 있습니다. `JOURNAL=no`이면
    journal relay가 그런 사용자마다 30초에 메시지 5000개, 스트림 1024개를 받고, 뺀 것과
    잃은 것의 수를 알립니다. rsyslog는 `/dev/log`에서 프로세스마다 30초에 20,000개를 받습니다.
  - **`initconvert log`**는 터미널에서 제어 문자를 `\x1b`처럼 보여 줍니다.
  - **생성된 유닛**(`data/unit`, `snapshot`)은 root만 읽습니다.
  - **보고서**가 서비스에 닿지 않는 `PAMName=`과 `RootDirectory=` 설정을 알려 줍니다.
  - **실행 중인 서비스는 다시 시작할 때까지 이전 notify 소켓을 씁니다.** 업데이트 뒤에는
    재부팅하는 것이 가장 좋습니다.
  - **fd store**는 요청을 각각 따로 처리하고, 응답을 기다리는 시간은 한 번에 최대
    5초입니다. 독립 fd store는 다음 재부팅까지 이전 프로그램으로 실행됩니다.
  - **패키지 빌드와 테스트 샌드박스**는 `/tmp` 아래처럼 다른 사용자가 쓸 수 있는 디렉터리를 거부합니다.
    `tests/all.sh`와 `tests/memtest-check.sh`는 디렉터리를 지정하지 않으면 끝날 때
    자기 디렉터리를 지웁니다.

## 0.5.2 (2026-12-26)

0.5.1 이후의 변경: 보안 수정, 기다리지 않는 종료, systemd와 같은 시작과 정지 처리,
유휴 상태의 CPU 사용 감소. 자세한 내용은 `work_history.md` 280~288부에 있습니다.

### 수정
- **새로 설치한 서비스의 시작이 멈출 수 있었습니다.** 재적재 중에 s6 2.15.1.1의
  s6-ftrigrd가 죽으면 s6-rc-update가 s6rc-fdholder에 새 서비스의 로거 파이프를 만들기
  전에 끝나고, gen의 재시도도 만들지 않았습니다. 그래서 `JOURNAL=no`일 때 그 재적재에서
  새로 생긴 서비스의 `systemctl start`가 끝나지 않았습니다. 이제 gen이 s6-rc 자신의
  s6-rc-fdholder-filler로 빠진 파이프를 만들고, 없어진 서비스의 파이프는 지웁니다.
  실행 중인 서비스는 영향을 받지 않았습니다.
- **진행 중인 시작이 종료를 붙잡았습니다.** 시작은 서비스가 준비될 때까지 s6-rc의 잠금을
  잡고 있고, 종료가 그것을 기다렸습니다. 끝나지 않는 시작이 있으면 3분을 기다린 뒤 모든
  서비스를 정지 절차 없이 강제로 종료했습니다. 이제 종료가 systemd처럼 진행 중인 시작을
  먼저 끝냅니다(`initconvert rc stop-starts`).
- **종료가 25초 더 걸릴 수 있었습니다.** `initconvertd`가 버스를 쓰는 서비스들과
  함께 멈췄습니다. 그 뒤에 NetworkManager가 멈추면서 디스패처를 호출하면 버스가 그
  호출을 제한 시간인 25초 동안 붙잡았습니다. 이제 데몬과 버스는 다른 서비스가 모두
  멈춘 뒤에 멈춥니다(`initconvert rc stop-services`).
- **oneshot의 러너가 SIGTERM을 받으면 명령이 계속 실행되었습니다.** 이제 러너가 신호를
  전달하고, 다음 명령을 실행하지 않고, 정리(`ExecStopPost=`)를 합니다.
- **시작된 적이 없는 서비스에도 정지 명령이 실행되었습니다.** 조건이나 assert, 필요한
  유닛이 실패한 서비스를 멈출 때도 `ExecStopPost=`이, 경우에 따라 `ExecStop=`도 실행되었고,
  시작에 실패한 뒤에도 `ExecStop=`이 실행되었습니다. 이제 systemd 262와 같게 실행되며,
  `ExecCondition=`이 건너뛴 서비스의 `ExecStopPost=`은 정지할 때가 아니라 그때 실행됩니다.
- **s6-ftrigrd가 죽을 때 나던 SELinux 거부가 없습니다:** systemd-coredump가 죽은
  프로세스의 코어 제한을 묻는데(`getrlimit`), 이제 모듈이 `init_t`에 대해 허용합니다.
  코어는 전에도 저장되었습니다.

### 변경
- **`initconvert-linkwatch` 0.3.1이 유휴 상태에서 CPU를 덜 씁니다:** 2초마다 모든
  프로세스의 이름을 읽지 않고, 프로세스마다 두 번만 읽습니다.
- **`Type=forking` 서비스의 러너가 1초마다 깨어나지 않습니다:** 주 프로세스의 종료는
  pidfd가 바로 알려 줍니다.
- **path 유닛이 2초마다 대상 유닛의 상태를 묻지 않습니다:** 데몬의
  `PropertiesChanged`와 inotify를 기다리고, 확인 간격은 2초에서 60초까지 늘어납니다.
- **`initconvertd`가 바뀐 것이 없으면 쉽니다:** 1초마다 하던 확인을 유닛의 상태 파일이나
  s6-rc의 상태가 바뀔 때(inotify), 할 일이 남아 있을 때, 늦어도 5초마다 합니다.

### 보안
- **전체 코드를 보안 관점에서 점검하고 찾은 것을 고쳤습니다**(코어와 독립 도구).
  0.5.2로 업데이트하는 것을 권합니다. 네 가지 모두 로컬 계정이나 이미 침해된 서비스가
  있어야 하고, 그 자체로 네트워크에서 쓸 수 있는 것은 없습니다. 0.5.1에서 재현했고, 해당
  코드는 0.2.0부터의 모든 릴리스에 있습니다.
  - **침해된 서비스가 root의 디렉터리를 가져갈 수 있었습니다.** `StateDirectory=` 계열에
    중첩된 디렉터리가 있으면(Fedora의 `passim.service`: `passim passim/data`) 서비스의
    사용자가 안쪽 디렉터리를 심볼릭 링크로 바꿀 수 있었고, 다음 시작이 링크가 가리키는
    디렉터리를 그 사용자의 것으로 만들었습니다. 이제 러너는 연 디렉터리에 직접 작업하고,
    그런 심볼릭 링크를 거부합니다.
  - **모든 로컬 사용자가 시작, 정지, 재적재를 전부 막을 수 있었습니다.** s6-rc의 잠금 파일을
    누구나 열 수 있었고, 거기에 잠금을 걸고 있는 것으로 충분했습니다. 그러면 종료도 3분이
    걸리고 서비스를 정지 절차 없이 강제로 종료했습니다. 이제 이 파일은 root만 엽니다.
  - **모든 로컬 사용자가 `initconvertd`의 메모리 사용을 계속 늘릴 수 있었습니다.** D-Bus로
    매번 새로운 유닛 이름을 물으면 됐습니다. 이제 이름을 먼저 검사하고, 캐시에 한도가
    있습니다.
  - **모든 로컬 사용자가 CPU 코어 하나를 계속 바쁘게 할 수 있었습니다**(`JOURNAL=no`일
    때만). `uinitconverter-journal-relay`에 로그 연결을 약 1,000개 넘게 열면 됐습니다.
    journal-relay 0.2.1에서 고쳤습니다.
- 라이브러리: rustix 1.1.7(RUSTSEC-2026-0486. 해당 함수는 쓰지 않습니다).
- 달라지는 점: s6-rc의 잠금 파일은 이제 root만 읽습니다. 일반 사용자의
  `s6-rc -a list`에는 `sudo`가 필요합니다(`systemctl`은 그대로입니다). 유닛
  이름은 systemd와 같은 규칙(ASCII 문자, 255자까지)만 받습니다.

## 0.5.1 (2026-12-25)

0.5.0 이후의 변경: 3주 동안 매일 쓰면서 찾은, 실행 중인 s6 부팅에서의 패키지
업데이트 문제 수정과 데몬의 메모리 절감. 자세한 내용은 `work_history.md`
265-278부에 있습니다.

### 변경
- **실행 중인 시스템에 적용되는 재적재가 업데이트로 멈춘 서비스를 기록합니다:**
  gen이 s6-rc-set-install을 `-v2`로 실행하고 s6-rc 자신의 "stopping" 줄을
  재적재 변경 하나로 넘깁니다(`initconvertd: set NAME: stopped by the update: ...`).
  실행 중인 시스템에 적용되는 재적재는 아무것도 멈추지 않으므로, 이 줄은
  그것이 깨졌을 때만 나타납니다.
- **`initconvertd`가 CPU마다 하나가 아니라 작업 스레드 두 개로 실행됩니다.**
  스레드마다 있는 malloc 아레나는 몰려온 D-Bus 호출이 남긴 메모리를 계속 쥐고
  있습니다. CPU 12개인 기계에서 같은 호출 뒤에 남은 전용 메모리가 4.9 MB에서
  2.5 MB로 줄었습니다.
- **소스를 더 작은 모듈로 나누고**, 중복된 도우미 함수와 경로 상수를 하나씩만
  남겼습니다. 의도한 동작 변경은 없습니다.

### 수정
- **0.5.0의 두 번째 알려진 문제는 실행 중인 서비스에 대해 틀렸습니다.**
  재적재 중에 s6 2.15.1.1의 s6-ftrigrd가 죽으면 gen이 다시 연결하고 재시도하며,
  그 때문에 멈추거나 재시작되는 실행 중인 서비스는 없습니다. 테스트 VM에서 본
  변화(hostnamed의 새 PID, localed 정지)는 그 주문형 D-Bus 서비스가 유휴 상태에서
  스스로 종료한 것이고, 크래시가 없는 재적재에서도 같은 빈도로 일어났습니다(16회 실행).
  크래시의 비용은 로그 한 줄, 코어 파일, 재시도입니다. `tests/vm-s6-boot.sh`는
  이제 그 유휴 종료를 재시작으로 세지 않습니다.
- **패키지 업데이트의 재시작이 `After=`/`Before=` 순서를 따릅니다.** `systemctl
  enqueue-marked`(dnf 트랜잭션 끝의 systemd-update-helper)는 표시된 유닛을 모두
  한꺼번에 재시작했습니다. tuned 2.29.0 업데이트 때 tuned-ppd(`After=tuned.service`)가
  tuned가 버스에 없는 동안 시작해 종료했고("TuneD not found on the DBus"), 스크립틀릿이
  "Job for tuned-ppd.service failed"를 출력했습니다. 이제 표시된 유닛은 systemd의
  트랜잭션처럼 그 순서대로 재시작하고, 서로 관계없는 유닛은 여전히 동시에 재시작합니다.
- **표시된 소켓은 그 서비스를 재시작합니다.** cups와 cockpit은 업데이트 때 `.service`와
  함께 `.socket`도 표시합니다. 이런 소켓은 그 서비스의 러너가 바인딩하므로
  `enqueue-marked`가 "cups.socket cannot be managed: socket is bound by its
  service's runner"를 기록했습니다. 이제 그 소켓의 try-restart는 그 서비스의
  try-restart이고, 둘 다 표시되어도 한 번만 실행됩니다(`systemctl try-restart NAME.socket`도 같음).
- **dnf를 실행할 때마다 나던 SELinux 거부가 없습니다.** root로 실행한 dnf는 모든
  프로세스의 열린 파일을 살피는데, 러너의 notify 소켓에 대한 `getattr`이 거부되었습니다
  (실행마다 AVC 5개). 모듈이 그 `getattr`을 허용합니다. systemd에서 `unconfined_t`가
  systemd 자신의 소켓에 대해 가진 권한과 같습니다.

## 0.5.0 (2026-11-13)

0.4.0 이후의 변경: 도구 내부에 규칙 5(유닉스 철학) 적용, isolate의 키, 콘솔
getty의 설정. 자세한 내용은 `work_history.md` 242-260부에 있습니다.

### 삭제
- **`initconvertd start|stop|restart UNIT`**: 데몬 바이너리는 이제 데몬 역할만
  합니다. 제품 안에서 이 명령을 부르는 곳이 없었습니다. `systemctl`이나 `s6-rc`를
  쓰세요.

### 변경
- **`initconvert log UNIT`**은 `initconvert` 자체의 명령입니다(`journalctl -u`나
  `tail`을 실행합니다). 더는 `initconvertd log`가 아닙니다.
- **종료:** 요청 시 인스턴스는 `initconvertd stop-instances`가 아니라 `dbus-send`
  호출 하나(`initconvert rc stop-instances`)로 멈춥니다.
- **생성되는 s6 스크립트가 execline입니다**(`run`, `finish`, 로거). 더는
  `/bin/sh`가 아닙니다. `coredump` 서비스의 시작도 셸 스크립트에서
  `initconvert svc coredump`로 옮겼습니다. 서비스를 시작할 때 셸이 실행되지 않습니다.
- **시작 제한**(`StartLimitBurst=`/`StartLimitIntervalSec=`)은 러너가 따로 두던
  목록 대신 s6-supervise의 death tally를 셉니다. 간격 안의 모든 종료를 세며,
  수동 정지와 정상 종료도 포함됩니다. systemd가 모든 시작을 세는 것과 같습니다.
  `systemctl reset-failed`가 tally를 지웁니다.
- **reload는 `initconvert-gen`을 프로그램으로 실행합니다.** `initconvertd`는 더는
  생성기를 품지 않습니다. `daemon-reload` 때 잠금을 잡은 채
  `initconvert-gen reload --direct`를 실행하고 그 출력을 읽습니다.
  `uinitconverterd` 패키지가 이제 `uinitconverter-gen`을 요구합니다.
- **장치가 요청하는 유닛은 별도 도구가 시작합니다.** `initconvert-devices`(패키지
  `uinitconverter-devices`, s6 서비스 `uinitconverter-devices`)가 udev를 읽고 데몬에
  요청합니다. 데몬은 더는 udev를 감시하지 않습니다. 본체 패키지가 여섯 개가 됩니다.
  `dnf upgrade ./*.rpm`이 나머지와 함께 설치합니다(`uinitconverter`가 요구합니다).
  업데이트 뒤 새로 꽂은 장치의 유닛은 새 서비스가 실행된 뒤에 시작됩니다. reload가
  바로 적용되면 즉시, 아니면 다음 부팅부터입니다.

- **`systemctl isolate`**가 `AllowIsolate=`와 `IgnoreOnIsolate=`를 따릅니다.
  `AllowIsolate=yes`가 없는 타깃은 거부하고("unit may not be isolated"),
  `IgnoreOnIsolate=yes`인 실행 중 유닛(`rpc-statd.service` 등)은 그대로 둡니다.
  전에는 어느 타깃이든 isolate할 수 있었고 그 밖의 s6-rc 서비스를 모두 멈췄습니다.
- **getty@와 다른 콘솔 getty**는 러너에서 systemd의 콘솔 설정을 받습니다.
  `TTYReset=`, `TTYVTDisallocate=`(로그아웃 뒤 VT와 스크롤백을 해제합니다),
  `UtmpIdentifier=`(시작할 때 utmp/wtmp 기록, 끝날 때 로그아웃 기록. 그래서 `last`에
  텍스트 콘솔 로그아웃이 나옵니다). 전에는 허용만 되고 효과가 없었습니다.

### 수정
- **`DefaultDependencies=no`인 유닛이 부팅 때 `/run`의 레이블이 정해지기 전에 시작할 수
  있었습니다.** `rpc-statd-notify.service`의 sm-notify가 pid 파일을 만들다가 거부됐습니다
  (SELinux). 이제 rc.init이 부팅 변경보다 먼저 `mount-api` 초기 단계만 따로 올립니다
  (`s6-rc -u change mount-api`). systemd의 PID 1이 어느 유닛보다 먼저 API 파일 시스템을
  마운트하고 레이블을 정하는 것과 같습니다. 업데이트 뒤 다음 부팅부터 적용됩니다.
- **s6-rc의 잠금이 사용 중이면 reload가 실패했습니다**("unable to take lock on
  /run/s6-rc ... Device or resource busy": 그 순간의 다른 s6-rc 변경이나 조회).
  reload의 `s6-rc-update`, `s6-rc-set-install`, `s6-rc` 호출이 이제 잠금을
  기다립니다(`-b`). 데몬 자신의 호출은 원래 그랬습니다.
- **reload 직후의 시작이 유닛의 시작 타임아웃(기본 90초) 동안 멈출 수 있었습니다.**
  그동안 s6-rc의 잠금도 잡고 있었습니다. s6-rc-update는 s6-svscan이 감독자를 바꾸는
  도중에 끝날 수 있고, 그때 시작의 `s6-svc -u`는 누구에게도 닿지 않습니다.
  `dnf upgrade` 끝의 PackageKit 버스 활성화에서 나타났고, 그 뒤의 reload가 실패하거나
  기다렸습니다. 이제 reload는 모든 live 서비스 디렉터리에 감독자가 생길 때까지
  기다리고, `initconvert-linkwatch` 0.3.0은 이미 멈춘 시작에 잃어버린 `s6-svc -u`를
  다시 보냅니다(실행 중인 데몬에 첫 번째 수정이 없는 0.3.0이나 0.4.0에서 업데이트한
  직후에도 동작합니다).

## 0.4.0 (2026-11-11)

0.3.0 이후의 변경. 자세한 내용은 `work_history.md` 200-240부에 있습니다.

### 삭제
- **s6 사용자 매니저**(`uinitconverter-user`, `initconvertd user-manager`,
  `initconvert-user-setup`): 두 부팅 모두 `user@UID.service`는 `systemd --user`를 실행합니다.
  `systemd --user`를 다시 구현한 것이라 systemd와 GNOME의 변경을 따라갈 수 없었습니다. docs/etc.md의
  "범위"를 참고하세요. 업데이트하면 이 패키지가 제거되고(`uinitconverterd`가 Obsoletes),
  `initconvert-user-setup on`이 썼던 `user@` drop-in도 함께 지워집니다. `USER_MANAGER=`,
  `USER_EXCLUDE=`, `USER_FALLBACK_ON=`과 `uinitconverter.user_manager=`는 무시됩니다.
- **호출하는 프로그램이 없는 D-Bus 메서드:** `Manager.AbandonScope`, `GetJob`, `UnrefUnit`,
  `Unit` 인터페이스의 `TryRestart`, `ReloadOrRestart`, `ReloadOrTryRestart`(Fedora의 `/usr`에서
  이 이름을 가진 파일이 없습니다. `systemctl`은 그대로 남는 `Manager`의 `…Unit` 메서드를 씁니다).

### 변경
- **가능하면 initramfs에서도 systemd 없음(규칙 2-4):** 기본값은 `--boot-only-s6=auto`입니다. 루트가
  uinitconverter의 initramfs가 못 하는 것(LVM, MD, multipath, 네트워크 루트, 별도 `/usr`, `resume=`,
  TPM2/FIDO2/PKCS#11 LUKS 키, `mdevd` 없음)을 요구하지 않으면 s6 항목은 그 initramfs로 부팅하고, Fedora의 것을
  쓸 때는 `initconvert init`이 이유를 알려 줍니다. 명시적인 `--boot-only-s6=no`는 유지됩니다
  (`/etc/uinitconverter/boot-only-s6.off`).
- **s6 initramfs를 Rust로(규칙 6):** `mkinitramfs`는 `initconvert`의 링크이며, 이미지 안의 `rootfs`
  서비스(LUKS, 루트 마운트)와 s6-svscan의 finish(`switch_root`)는 `initconvert initramfs root|switch`입니다.
  이미지에 `initconvert`가 들어가고, bash는 복구 셸용으로만 남습니다. `UINITCONVERTER_INITRAMFS_SOURCE`로
  이미지의 트리를 옮길 수 있습니다(테스트용).
- **kernel-install 플러그인을 Rust로(규칙 6):** `90-uinitconverter.install`은 `initconvert`의 링크이며,
  셸 플러그인처럼 s6 부팅 항목을 유지합니다(`ls -v`와 같은 순서로 정렬).
- **2단계 부팅, 종료, init-selinux를 Rust로(규칙 6):** s6-linux-init의 `rc.init`, `rc.shutdown`,
  `rc.shutdown.final`, `runlevel`은 execline 한 줄이며, 일은 `initconvert rc init|shutdown|shutdown-final`이
  하고 `/usr/sbin/init-selinux`는 `initconvert`의 링크입니다. `initconvert init`(s6-linux-init를 다시 만듦)
  뒤에 적용됩니다.
- **직접 작성한 s6 서비스를 Rust로 시작합니다(규칙 6):** `/etc/uinitconverter/s6`의 각 `run`(dbus,
  syslog, udevd, earlyoom, journal-relay, fd 저장소, linkwatch, initconvertd)은 execline 한 줄입니다.
  셸이 하던 일(버스 선택과 dbus-broker 대체, syslog 선택, udevd 샌드박스 대체, earlyoom 인자)은
  `initconvert svc NAME`이 하고 프로그램을 exec합니다.
- **systemd-journald가 기본으로 꺼집니다(규칙 2, 핵심 결정 5를 뒤집음):** 새 기본값은 `JOURNAL=no`로,
  rsyslog(또는 syslog-ng, 이제 필수)와 `/var/log/uinitconverter` 아래 서비스별 s6-log 디렉터리를 씁니다.
  이때 `journalctl -u`와 `systemctl status`의 로그 줄은 비어 있습니다(`initconvert init --journal=yes`이면
  journald 실행). 업데이트는 기존 설치의 journald를 유지합니다(설정이 없으면 `JOURNAL=yes`를 적음).
  `initconvert init`은 `JOURNAL=`을 어느 값이든 적으므로, 이후의 업데이트가 `--journal=no`를 되돌리지 않습니다.
- **systemd-resolved가 기본으로 꺼집니다(규칙 2):** 새 기본값은 `RESOLVED=no`이며, s6 부팅에서는
  NetworkManager가 DNS를 처리합니다(`initconvert init --resolved=yes`이면 resolved 실행). 업데이트는 기존
  설치를 그대로 둡니다. `uinitconverter.conf`에 설정이 없으면 패키지가 `RESOLVED=yes`를 적습니다.
  `initconvert init`은 `RESOLVED=`를 어느 값이든 적으므로, 이후의 업데이트가 `--resolved=no`를 되돌리지 않습니다.
- **systemd 프로그램을 더 대체했습니다(규칙 2):** systemd-vconsole-setup은 kbd의 `loadkeys`/`setfont`
  (`vconsole` s6 oneshot)로, systemd-backlight@는 `backlight` s6 oneshot(같은 파일
  `/var/lib/systemd/backlight`)으로, systemd-user-sessions는 tmpfiles 단계와 `rc.shutdown`
  (`/run/nologin`)으로, systemd-machine-id-setup은 dbus의 `dbus-uuidgen`으로 바꿨습니다. 세 유닛은 기본
  `INCLUDE`에서 빠졌고, `systemd-user-sessions.service`는 `tmpfiles-setup`에, `systemd-vconsole-setup.service`는
  `vconsole`에 연결됩니다(`DEP_MAP`). 새 서비스는 `uinitconverter-sysinit`에 들어가거나 의존 대상이 되지
  않습니다. reload의 dry run이 없는 버전에서 업데이트할 때 dbus나 gdm이 재시작되기 때문입니다.
- 초기 부팅 단계(`/usr/libexec/uinitconverter/early`)를 셸 스크립트 대신 `initconvert`의 일부(그 링크)로
  옮겼습니다(규칙 6).
- **서비스는 자기 데이터베이스의 유닛을 실행합니다.** gen이 만드는 s6-rc 데이터베이스에 각 유닛을 쓰고
  (longrun은 `data/unit`, 나머지와 인덱스는 실행되지 않는 `uinitconverter-units` 서비스), 러너와 타이머가
  거기서 읽습니다. systemd가 `daemon-reload` 전까지 읽어 둔 유닛을 실행하는 것과 같아서,
  `systemctl daemon-reload` 없이 고친 유닛 파일은 이제 다음 시작에 영향을 주지 않습니다. 패키지 업데이트는
  영향이 없습니다(Fedora의 RPM 트리거가 reload합니다). 되돌린 부팅도 이제 새 데이터베이스가 아니라 부팅한
  데이터베이스의 인덱스를 읽습니다.
- `NeedDaemonReload`를 계산합니다(전에는 항상 false). 마지막 reload 뒤에 유닛 파일이 바뀌면
  `systemctl status`가 경고합니다.
- `tests/vm-user-manager.sh`는 GNOME 아래의 `systemd --user`(세션, 로그인 화면, 앱, 수명 주기,
  제한된 사용자)를 systemd 부팅에서, `BOOT=s6`이면 s6 부팅에서 확인합니다. `tests/vm-s6-boot.sh`의
  모드는 `default`, `old-config`, `upgrade`(s6 사용자 매니저를 켠 0.3.0에서 s6 부팅 중에 README대로
  업데이트), `rollback`(`uinitconverter.db=previous`)입니다.
- 유닛 파일은 있지만 실행 중인 s6 데이터베이스에 없는 유닛을 시작하면 이유를 알려 줍니다. 다음 부팅용
  데이터베이스에만 있거나(미뤄진 reload, 아래 참고), `systemctl daemon-reload`가 필요합니다(새 유닛 파일의
  버스 활성화는 reload하지 않음). 전에는 "not translated to s6-rc"라고 했습니다.
- 초기 부팅의 rfkill 복원이 장치마다 로그를 남깁니다(복원, 저장, `ID_PATH`가 없어 건너뜀).

### 수정
- **0.3.0에서 업데이트한 뒤 로그인이 막히던 문제.** 0.3.0의 데이터베이스는 `systemd-user-sessions.service`를
  실행했습니다. 업데이트가 이를 빼므로(규칙 2) s6-rc-update가 멈추고, 그 `ExecStop=`이 `/run/nologin`을 써서
  다음 부팅까지 root가 아닌 모든 로그인(로그아웃 뒤 GDM 로그인, SSH)을 거부했습니다. 이제 그런 업데이트 뒤에는
  시스템이 종료 중이 아니면 gen이 `/run/nologin`을 다시 지웁니다.
- **s6 부팅에서 업데이트하면 시스템 매니저가 멈출 수 있었습니다.** 패키지가 `syslog`와 `journal-relay`를
  `uinitconverter-sysinit` 번들의 멤버로 넣어 두었고, `initconvert init`이 이를 지웠습니다(journald
  설치). 이 디렉터리는 `%config`라서 RPM 업데이트 때마다 둘이 되살아났고, dbus와 initconvertd가 의존하는
  번들에 내려가 있는 서비스로 들어갔습니다. 그 상태에서 `initconvert init` 전에 reload가 일어나면(같은
  트랜잭션의 다른 패키지가 부르는 `systemctl daemon-reload`) s6-rc-update가 dbus, 그것을 쓰는 모든
  서비스, initconvertd 자신을 재시작하려 했고, initconvertd는 자기 자신이 멈추기를 기다렸습니다.
  `systemctl`도 새 SSH 로그인도 되지 않았습니다. 이제 패키지는 이 멤버들을 넣지 않고, `--journal=no`일 때
  `initconvert init`이 추가합니다(`resolv`와 같은 방식). 이 수정이 있으면 0.3.0에서의 업데이트도
  안전합니다(멤버가 되살아나지 않고, `--journal=no` 설치에서는 RPM이 지운 뒤 init이 다시 추가합니다).
- **reload가 실행 중인 서비스를 재시작하지 않습니다.** 새 데이터베이스를 라이브로 설치하면 실행 중인
  서비스가 하나라도 재시작되는 경우(`s6-rc-update -n`으로 확인) 다음 부팅용으로만 설치하고 그렇다고
  알립니다("not applied to the running system: the update would restart ..."). systemd의 daemon-reload도
  아무것도 재시작하지 않습니다. s6-rc-update는 새 서비스에 대한 의존성이 생긴 서비스를 모두 재시작합니다.
  journald를 켜자 logind와 gdm을 포함해 거의 모든 서비스가 재시작되었고, dbus를 재시작하는 reload는 위와
  같이 그 업데이트를 기다리던 initconvertd를 멈췄습니다. 아무것도 재시작하지 않는 reload(새 유닛, 바뀐
  명령줄)는 그대로 라이브로 적용됩니다.
- **reload 중의 D-Bus 활성화가 더 이상 이전 데이터베이스에서 서비스를 시작하지 않습니다.** initconvertd가
  업데이트 옆에서(`s6-svc -u`) 시작했고, s6-rc-update의 전환이 다시 끝냈습니다. 이제 reload를 기다렸다가
  새 데이터베이스에서 시작합니다.

## 0.3.0 (2026-11-09)

0.2.2 이후의 변경. 단계별 자세한 내용은 `work_history.md` 130-199부에 있습니다.

### 추가
- 작업 모드 `fail`, `replace-irreversibly`, `flush`, `ignore-dependencies`, `ignore-requirements`
  (이전에는 `replace`로 실행), 그리고 `replace`도 이제 유닛에서 아직 기다리는 충돌 작업을 취소합니다.
  `OnFailureJobMode=`와 `OnSuccessJobMode=`(GNOME은 종료 타깃을 `replace-irreversibly`로 시작합니다).
  알 수 없는 모드는 거부합니다. 제한은 docs/etc에 있습니다.
- `Accept=yes` 소켓: 유닉스 경로는 `s6-ipcserverd`로, TCP 포트는 `s6-tcpserverd`로(선택 패키지
  s6-networking, 예: `sshd.socket`). 연결마다 systemd와 같은 이름의 템플릿 인스턴스가 실행되고, 실행되는
  동안 유닛으로 목록에 나오고 상태를 보고 멈출 수 있습니다.
- `GetUnitByPIDFD`(polkitd가 호출자마다 묻습니다), 그리고 작업 대상 유닛만이 아니라 모든 상태 변화에 대한
  `PropertiesChanged`.
- **s6 사용자 매니저(선택).** `uinitconverter.conf`의 `USER_MANAGER=s6`이나 커널 명령줄의
  `uinitconverter.user_manager=s6`이 있으면 `user@UID.service`에 `systemd --user` 대신
  `initconvert-user-manager`(`uinitconverter-user` 패키지)를 실행합니다. 기본값은 계속 `systemd`입니다. 테스트 VM에서 GDM 그리터와
  GNOME 세션을 수정 없이 실행합니다. 로그아웃, 다시 로그인, 사용자 전환, linger 사용자, RPM 업데이트
  도우미, 재부팅, 타이머와 path 유닛, 소켓(`Accept=yes` 포함), systemd-oomd 보고, podman quadlet 유닛,
  flatpak 앱이 동작합니다. 트랜잭션의 유닛은 병렬로 시작합니다. 사용자를 제대로 받지 못하면(GNOME의 실패
  경로, 충돌) 그 부팅 동안은 그 자리에서 `systemd --user`로 넘깁니다(`USER_FALLBACK_ON=`).
  [s6 사용자 매니저](docs/etc.md#s6-사용자-매니저-삭제됨) 참고.
- **일반 systemd 부팅에서 s6 사용자 매니저**(선택): `sudo initconvert-user-setup on`(패키지
  `uinitconverter-user`. 이제 s6 부팅 패키지가 필요 없습니다)이 모든 `user@`에 이 매니저를 씁니다.
  `off`는 `systemd --user`로 되돌리고, `status`는 사용자마다 무엇이 실행되는지 보여 줍니다. 그 부팅에서도
  커널 플래그 `uinitconverter.user_manager=s6`이 더 이상 필요 없고, `uinitconverter.user_manager=systemd`는
  여전히 한 부팅 동안 끕니다.
- 데몬 환경의 `UINITCONVERTER_LOG_JOBS=1`은 모든 작업 요청을 호출자의 프로세스 이름과 함께 기록합니다.
- `packages/build-rpms.sh --test`(`--shared-target`, `--nocheck`): 테스트용 빠른 RPM 빌드.
  [빌드](packages/README.md#빌드) 참고.
- `tests/vm-s6-boot.sh`: GNOME 테스트 VM에서 RPM, `initconvert init`, s6 부팅을 확인합니다.
  `BOOT=s6`이면 `tests/vm-user-manager.sh`의 session·lifecycle 확인을 s6 부팅에서 실행합니다.
- 도구들이 함께 쓰는 형식(`result` 값, 러너의 명령, 독립 fd 저장소와의 프로토콜, 설정 키, 색인)의
  테스트. [도구 사이의 약속](docs/etc.md#도구-사이의-약속) 참고.

### 변경
- s6 부팅에서는 이제 s6 사용자 매니저가 기본값입니다. `USER_MANAGER=`가 없으면 `uinitconverter-user`가
  설치되어 있을 때 `user@UID`가 `initconvert-user-manager`를 실행하며, `uinitconverter`가 이 패키지를
  Recommends합니다(이전에는 Suggests). `USER_MANAGER=systemd`는 `systemd --user`를 유지합니다. systemd
  부팅은 그대로입니다(거기서는 `initconvert-user-setup on`으로 켭니다).
- `uinitconverterd`는 더 이상 s6-rc와 dbus-daemon을 요구하지 않습니다. s6 부팅에 필요한
  `uinitconverter` 패키지가 여전히 요구합니다.
- **명령의 이름이 `initconvert*`입니다**: `initconvert`(이전 `uinitconverter`), `initconvertd`,
  `initconvert-gen`, `initconvert-runner`, `initconvert-timers`, `initconvert-user-manager`, 그리고
  독립 도구 `initconvert-fdstore`, `-notify`, `-journal-relay`, `-linkwatch`. 패키지, 경로, s6 서비스,
  SELinux 모듈, D-Bus 인터페이스, 커널 옵션, 변수는 `uinitconverter` 이름을 유지합니다. 설치된 시스템의
  이전: [initconvert 명령으로 이전하기](https://github.com/shandyCho/useless-init-converter/blob/v0.3.0/packages/README.md#initconvert-명령으로-이전하기).
- systemd와 같은 작업 부수 효과: 시작하는 유닛을 `Conflicts=`에 적은 유닛을 멈추고, 유닛을 멈추면
  `PartOf=`, `BindsTo=`, `Requires=`로 그 유닛을 가리키는 실행 중 유닛도 멈추며, 재시작하면 `PartOf=`인
  유닛도 재시작합니다. `StopWhenUnneeded=`를 따르고, 타깃의 상태는 타깃 자신의 것이며, `STOPPING=1`을
  보낸 `Type=notify` 서비스는 멈춥니다.
- 어떤 유닛의 시작이 대기 중일 때 같은 유닛을 또 시작하면 systemd처럼 그 작업에 합쳐집니다.
- `NotifyAccess=all`인 `Type=notify` 서비스는 `MAINPID=`로 주 프로세스를 넘길 수 있고(podman의 quadlet
  유닛), 러너는 알려진 프로세스를 따라갑니다.
- `AttachProcessesToUnit`은 권한 없는 호출자에 대해 systemd의 규칙을 따르고, 컨트롤러 목록을 적은
  `Delegate=`도 위임으로 봅니다.
- 새 패키지 `uinitconverter-user`(noarch): s6 사용자 매니저의 진입점 `initconvert-user-manager`
  (`initconvertd`로의 링크)와 `/run/uinitconverter-user`(대체 기록)용 tmpfiles.d 항목. 이 패키지가
  없으면 `USER_MANAGER=`와 상관없이 `user@`는 `systemd --user`를 씁니다.

### 수정
- 동적 유닛(s6 부팅의 `user@UID`, 사용자 매니저의 모든 유닛)의 시작이, 서비스는 계속 시작되는데 몇 밀리초 만에
  `failed`로 끝나지 않습니다. `s6-svc -u` 뒤 s6-supervise가 명령을 받아들이기 전에 상태를 읽어, 상태가 아직
  "멈춤, 시작 원하지 않음"이었습니다. 부팅 때 이 때문에 logind의 `user@1000` 시작 작업이 일찍 끝나 GDM이 사용자
  매니저와 그 버스보다 먼저 GNOME 세션을 시작했고, 세션이 실패했습니다(VM에서 일부 재부팅 뒤 세션이
  없었습니다). 이제 `initconvertd`가 상태에 명령이 반영될 때까지 기다립니다.
- 주 프로세스가 cgroup에 도우미(ibus-daemon의, gvfsd의)를 남기고 끝날 때 서비스의 `finish`가 0.1초 걸리지
  않습니다. 러너가 이들에 시그널을 보낸 뒤 100ms 뒤에야 다시 확인했는데, 이제 5ms 뒤부터 두 배씩 100ms까지
  늘려 확인하며 한도는 그대로 2초입니다. VM의 재부팅에서 tester 유닛의 `finish`가 50ms를 넘은 적이 없습니다
  (이전: 재부팅마다 1-2번, 0.10-0.12초).
- 동적 유닛(사용자 매니저의 모든 유닛)을 멈출 때 `s6-svc -wD`와 `s6-svunlink`(그리고 이들의 `s6-svlisten`,
  `s6-ftrigrd`, 정지마다 프로세스 다섯 개쯤)를 실행하지 않습니다. `initconvertd`가 s6-supervise와 s6-svscan의
  제어 FIFO에 직접 쓰고 상태 파일과 감독자의 잠금을 읽으며, 그것들이 없으면 명령으로 돌아갑니다. VM에서
  재부팅 때 tester의 사용자 매니저가 0.99-1.05초 대신 0.81-0.93초에 멈췄고, `s6-svunlink`의 5초 대기에
  걸리지 않았습니다.
- `initconvertd`와 러너가 `s6-svstat`을 실행하지 않고(정지마다 여러 번, 종료 때 초당 100번쯤) 서비스의
  `supervise/status`에서 상태를 읽습니다. 그만큼 CPU가 남아, VM에서 GNOME 재부팅 때 tester의 사용자 매니저가
  10번 모두 0.55-0.68초에 멈춥니다(이전: 10번 중 6번 0.64-0.80초, 4번은 로그아웃이 멈춘 유닛이 D-Bus로 다시
  활성화되며 3-5.6초 걸림).
- s6 사용자 매니저가 GNOME 로그인 때 `graphical-session-pre.target`을 불필요하다며 멈추지 않습니다.
  (`StopWhenUnneeded=`를 이 타깃의 시작과, 이를 요구하는 `gnome-session-pre.target`의 시작 사이에
  확인했습니다.) GNOME의 세션 리더는 로그아웃 때 이 타깃을 기다리는데, 이미 멈춰 있어 곧바로 끝났고,
  매니저는 gnome-session이 끝나기 전에 종료 요청을 받았으며, gnome-session은 이미 없는 클라이언트를
  1-2초 기다렸습니다. 이제 시작 작업이 진행 중이면 확인을 미룹니다.
- 종료하는 사용자 매니저가 스코프(자동 시작되거나 실행된 앱)를 systemd의 종료 트랜잭션처럼 유닛과 함께
  멈춥니다. 이전에는 마지막에 멈춰서 gnome-session이 그 안의 자동 시작 앱을 기다렸습니다.
- 로그아웃이나 재부팅 때 사용자 매니저가 첫 시그널을 0.5초쯤 일찍 보냅니다. 함께 멈출 유닛을 알려진 유닛을
  한 번 읽어 찾고(이전에는 유닛과 의존성마다 모든 유닛의 `.requires` 디렉터리를 다시 읽었습니다), 각 유닛은
  가장 느린 유닛을 기다리는 단계 단위가 아니라 그 뒤에 오는 유닛들이 멈추는 대로 바로 멈춥니다. VM에서
  재부팅 때 tester의 매니저가 0.7초쯤에 멈춥니다(`systemd --user` 0.65초).
- `GetAll` 응답이 속성을 systemd의 순서로 보냅니다(이전에는 해시 순서). 그래서 `systemctl show -p A,B`가
  systemd에서처럼 출력하고, `--value`로 여러 값을 읽는 스크립트도 같은 순서를 받습니다.
- s6 부팅에서 SELinux로 제한된 사용자(`user_u`, `staff_u`)의 s6 사용자 매니저: 러너에 보내는 READY=1이
  거부되어(제한된 도메인은 `init_t`의 데이터그램 소켓에 보낼 수 없습니다) `user@`가 90초 뒤 시간 초과로
  실패했습니다. 이제 러너의 notify 소켓은 자체 타입 `uinitconverter_notify_t`를 쓰고,
  `/run/uinitconverter-user`는 `/run/user/UID`처럼 레이블됩니다.
- 재시작할 때 그 유닛에 `BindsTo=`를 둔 실행 중인 유닛도 systemd의 재시작 작업처럼 다시 시작합니다.
  pipewire를 재시작하면(RPM 업데이트 도우미가 합니다) wireplumber가 멈춘 채로 남아, 다음 로그인까지 소리가
  나지 않았습니다.
- 소켓 활성화가 이제 systemd의 시작 작업처럼 서비스의 `Requires=`, `BindsTo=`, `Wants=`(`.wants/`,
  `.requires/` 포함)도 시작합니다. s6 사용자 매니저에서 wireplumber(`pipewire.service.wants/`)가 시작되지
  않아 소리가 나지 않았고, gnome-shell은 종료할 때 재생되지 않은 소리를 기다리느라 로그아웃과 재부팅 때마다
  `TimeoutStopSec=`(5초)를 기다렸습니다. `Wants=`, `Requires=`, `Upholds=` 속성도 이 디렉터리의 항목을
  보여 줍니다.
- `KillMode=control-group`(기본값): 이제 정지할 때 systemd처럼 유닛의 나머지 프로세스에도 주 프로세스와
  함께 시그널을 보냅니다. 이전에는 주 프로세스가 끝난 뒤에야 보냈습니다(gnome-shell은 SIGTERM을 받으면
  이미지 로더를 기다립니다).
- 버스 이름을 얻기 전에 프로세스가 0으로 끝나는 `Type=dbus` 서비스(로그인 때의
  evolution-alarm-notify)와, 시작이 확인되기 전에 0으로 끝나는 `Type=simple`/`exec` 서비스가 이제
  systemd처럼 결과 `success`로 `inactive (dead)`가 되고 시작 작업도 완료됩니다. 이전에는 작업이
  실패했고 `Type=dbus` 유닛은 `failed`(`exit-code`)로 남았습니다.
- `JOURNAL=no`에서 로그 디렉터리를 더는 만들 수 없는 사용자 매니저의 로거는 매니저의 런타임
  디렉터리 아래에 대신 기록하고, 그렇다고 한 번 알립니다. GDM은 로그인할 때 그리터의 홈을 지우는데,
  그리터의 매니저는 그 뒤로도 10초쯤 실행됩니다. 그 사이 다시 시작한 세션 버스의 로거가 매초 실패했고
  (`mkdir: cannot create directory '/run/gdm/home/gdm-greeter'`), 버스의 출력은 파이프에 남았습니다.
  부팅의 로거는 계속 다시 시도합니다.
- s6 사용자 매니저가 `/org/freedesktop/systemd1/unit/self`(호출한 프로세스 자신의 유닛)에 응답하고,
  거기서 `GetUnitByPID`가 사용자 유닛을 알려 줍니다(이전에는 모든 프로세스에 `user@UID.service`).
  `systemd-run --user --scope`가 "Failed to request invocation ID for unit: Unknown object"로
  실패해서, Ptyxis가 새 터미널마다 이 줄을 출력하고 셸을 스코프 없이 시작했습니다.
- s6 부팅에서 `initconvert-user-setup status`가 s6 사용자 매니저를 알려 줍니다. 이전에는 그곳에서
  `user@`의 첫 프로세스인 `initconvert-runner`를 출력했습니다. "fell back" 표시도 매니저처럼 사용자
  자신이 소유한 기록만 따지고, 사용자의 런타임 디렉터리에 있는 기록도 읽습니다.
- s6 부팅에서 s6 사용자 매니저가 끝날 때 자신의 `initconvert-runner`(부모 프로세스, PAM 세션을 가짐)와
  러너의 notify 헬퍼에 더 이상 시그널을 보내지 않습니다. 이전에는 root의 `user@0`(`sudo`로 시작)이
  실패(`Result=signal`, SIGKILL)로 끝나고 PAM 세션이 닫히지 않았으며, 다른 사용자의 정지도 매번
  불필요하게 1초를 기다렸습니다.
- 종료할 때 사용자들의 `user@`와 `user-runtime-dir@`가 systemd처럼 동시에 멈춥니다. 이전에는 사용자마다
  차례로 멈춰서, s6 사용자 매니저로는 사용자 셋에 8-11초가 걸렸습니다.
- `Accept=yes` 인스턴스의 `LISTEN_FDNAMES=`는 소켓의 `FileDescriptorName=`을 따릅니다(이전에는 항상
  `connection`). 그래서 systemd의 varlink 서비스가 응답합니다.
- 소켓의 `Symlinks=`가 링크의 상위 디렉터리를 만듭니다.
- `/var`(또는 `/var/lib`)가 Fedora Cloud의 btrfs `var` 서브볼륨처럼 별도 파일 시스템이어도 s6 부팅이
  됩니다. 2단계가 데이터베이스를 읽기 전에 fstab에 따라 마운트합니다. 이전에는
  `s6-rc-init: fatal: unable to open /var/lib/uinitconverter/compiled`로 2단계에서 멈췄습니다.
- `/boot`가 파티션이 아니라 btrfs 서브볼륨이어도(grubby가 커널을 `/boot/boot/vmlinuz-…`로 알려 줌)
  `initconvert init --default-s6`이 s6 항목을 기본값으로 만듭니다. 이전에는 항목은 추가했지만
  `no s6 entry for …`를 출력하고 기본값을 바꾸지 않았습니다.

### 알려진 문제
- s6 부팅의 시스템 매니저 아래에서는 s6 사용자 매니저를 테스트 VM에서만(`tests/vm-s6-boot.sh`) 실행했고,
  실제 하드웨어에서는 아직입니다.
- `uinitconverter-user`만 있는(SELinux 모듈이 없는) systemd 부팅에서는 제한된 사용자의 매니저가
  `/run/uinitconverter-user`에 기록을 쓰지 못합니다(시작할 때마다 거부 하나). 대신 런타임 디렉터리에 쓰며,
  `initconvert-user-setup status`는 그곳도 읽습니다.

## 0.2.2 (2026-11-02)

### 수정
- s6 부팅에서 `selinux-policy-targeted`를 자체 SELinux 모듈을 가진 패키지(`passt-selinux` 등)와 함께
  업데이트해도 실행 중인 시스템이 망가지지 않습니다. 이 업데이트가 `/run/service` 아래의 레이블을
  복원하면서 s6-svscan과 s6-linux-init 서비스의 fifo에 `init_t`가
  쓸 수 없게 되었고, 그 뒤의 모든 재적재가 `unable to manage new service directories ... Permission denied`로
  실패했습니다. 이제 SELinux 모듈이 이 파일들의 레이블을 따로 지정하고, 패키지 업데이트와
  `uinitconverter init`이 이전 업데이트가 남긴 상태를 복구합니다.
- 재적재의 마지막 시도가 실패해도 이전 시도들처럼 실행 중인 서비스의 스캔 디렉터리 링크를 되돌립니다.
- 실행되기 전에 시작이 실패한 임시 서비스를 내리고 저장해 둔 표준 입출력을 놓습니다. 이전에는 호출자의
  파이프를 계속 잡고 있어, `systemctl --user -M`을 실행한 스크립틀릿에서 `dnf`가 끝없이 기다렸습니다.

## 0.2.1 (2026-11-02)

### 수정
- `PrivateNetwork=`는 이제 systemd처럼, 꺼 두지 않는 한 `PrivateMounts=`를 함께 적용하고 새 네트워크
  네임스페이스에 맞춰 `/sys`를 다시 마운트합니다. 이전에는 이런 서비스가 호스트의 마운트 네임스페이스에
  남았고 `/sys/class/net`에 호스트의 장치가 보였습니다. 다시 마운트하지 못하면 서비스는 그대로 시작하고
  그 사실을 로그에 남깁니다.
- 종료할 때 디스플레이 관리자(`display-manager.service`)도 세션 스코프와 함께 멈추도록 요청합니다.
  systemd도 둘을 함께 멈춥니다. 이전에는 gdm이 세션 종료를 보고 새 그리터를 최대 여섯 번 시작하려다
  모두 거부되어, 종료할 때마다 `gnome-session-init-worker` 코어 파일이 여섯 개 남았습니다.

### 변경
- `.path` 유닛의 inotify와 fd 저장소의 소켓 처리를 libc 직접 호출에서 rustix로 옮겼습니다.
  의도한 동작 변경은 없습니다. 수신 자격 증명(`SCM_CREDENTIALS`, `SO_PEERCRED`)은 libc에
  남겼습니다. 커널이 pid 0을 보고할 수 있는데, rustix의 `UCred`는 이 값을 담을 수 없습니다.
- s6 initramfs는 암호화된 볼륨이 없으면 `cryptsetup`이 필요하지 않고, `dm_crypt`도 LUKS를 쓸 때만
  불러옵니다. `/etc/crypttab`이나 명령줄에 암호화 볼륨이 지정되어 있는데 cryptsetup이 없으면 빌드가 실패합니다.
- `uinitconverter init --boot-only-s6=yes`는 LVM이나 MD 위의 루트를 경고합니다. 이 initramfs는 이를 조립할 수 없습니다.
- 종료할 때 uinitconverterd가 세션 스코프를 기다린 시간을 로그에 남깁니다.
- README는 첫 설치만 다루고, 나머지는 [docs/etc.md](docs/etc.md)로 옮겼습니다.

## 0.2.0 (2026-11-01)

첫 공개 릴리스(태그 `initial`, 2fac273) 이후의 변경 사항입니다.

### 추가
- s6 부팅의 zram 스왑: zram-generator를 실행하는 oneshot.
- 부팅 시 요청 기반 소켓 활성화.
- `BUS=daemon|broker`: 시스템 버스 선택(dbus-daemon 또는 dbus-broker).
- `SYSLOG=rsyslog|syslog-ng`: s6 부팅의 syslog 데몬 선택.
- `INIT=`는 init 백엔드를, `TOOLS=`는 다른 패키지의 프로그램을 지정합니다.
- s6 서비스 `coredump`: systemd-coredump의 리스너로 코어 덤프를 보관합니다.
- `tests/hardencompare.sh`, `tests/memtest.sh`.

### 변경
- rsyslog, earlyoom, udevd, 시스템 버스를 유닛의 샌드박스 안에서 실행합니다.
- `PrivateUsers=`를 구현했습니다(colord, upower 등 이 설정을 쓰는 서비스가 자체 사용자 네임스페이스를 갖습니다).
- 읽기 전용 마운트를 systemd와 맞췄습니다.
- `/var/log/uinitconverter`는 0750 root:wheel입니다.
- systemd와 같이 하드 `RLIMIT_NOFILE`은 524288, 소프트 `RLIMIT_CORE`는 unlimited입니다.
- Type=notify 도우미는 fork로 남지 않고 다시 exec합니다.
- `OnCalendar=`의 시간대는 `TZ` 전환 대신 jiff를 쓰므로, `uinitconverterd`가
  이름이 지정된 시간대의 다음 실행 시각을 직접 계산합니다.
- 소스: rustfmt 적용, 큰 파일을 역할별로 분리. 로직 변경 없음.

### 수정
- 종료 시 systemd처럼 세션 scope를 `user@UID`보다 먼저 멈춥니다. gnome-shell의
  종료 시 충돌을 해결하기 위한 수정이며, 알려진 문제를 참고하세요.
- DST 변경 전후의 `OnCalendar=`가 systemd와 같아졌습니다. `minutely`가 반복되는
  시간의 두 번째 구간을 건너뛰지 않고, 반복되는 시각이 두 번 실행되지 않으며,
  시간대에서 건너뛴 날짜가 다른 날로 옮겨지지 않습니다.
- 소프트 `RLIMIT_CORE`가 kernel_t에서 init_t로 전환될 때 유지됩니다.
- rsyslog를 샌드박스에 넣기 전에 `/run/user`를 만듭니다.
- `selinux`: restorecon이 호출마다 file_contexts를 불러오고 해제합니다.
- 보안 검토에 따른 입력 검사: 임시 유닛, fd 저장소, runner. linkwatch는 자신과
  같은 사용자의 대기 프로세스에만 동작합니다.

### 제거
- `AUTO_MASK=`.

### 알려진 문제
- 종료 순서 변경으로 gnome-shell 충돌이 해결되는지는 확인되지 않았습니다.
  지금까지 확인한 정상 종료는 2회뿐이고, 로그인 화면에서의 종료는 없었습니다.
- `tests/hardencompare.sh`는 rtkit을 여전히 s6에서 더 약하다고 보고합니다(`ns_mnt`). 이 유닛은
  `PrivateNetwork=`만 설정하므로 파일 시스템 제한이 빠진 것은 아닙니다.
