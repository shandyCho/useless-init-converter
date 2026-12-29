# Fedora에서 uinitconverter 테스트하기

[English](TESTING-us.md) | **한국어**

이 안내서는 `https://github.com/shandyCho/useless-init-converter`를 새로 클론하는 것부터, s6를
PID 1로 두고 Fedora의 GNOME 세션을 실행하는 것까지 다룹니다. 단계는 시스템에 영향이 없는 것부터
시스템을 변경하는 것 순서로 구성되어 있습니다. 처음 실패한 단계에서 중단하고 알려 주세요
([문제 보고하기](#문제-보고하기) 참고).

| 단계 | root 필요 | 시스템 변경 | 소요 시간 |
|---|---|---|---|
| 1. 코드와 도구 준비 | 예 (dnf) | 빌드 도구 설치 | 10분 |
| 2. s6 RPM 빌드 | 예 (dnf) | 패키지 9개(와 그 -devel) 설치 | 10분 |
| 3. 샌드박스 테스트 | 아니요 | 없음 | 5분 |
| 4. 변환 미리보기 | 예 (읽기 전용) | 없음 | 2분 |
| 5. 설치 | 예 | uinitconverter RPM 설치, 부팅 항목, `/etc/uinitconverter` 추가 | 15분 |
| 6. s6로 부팅 | 예 | 새 항목으로 부팅 | 15분 |

## 0. 시작하기 전에

- **가상 머신**에 **Fedora 44 또는 45 Workstation**(GNOME)을 설치해 쓰세요(s6 부팅은
  Fedora 45에서 테스트했습니다). 메모리 4 GB,
  디스크 30 GB 이상이 좋습니다. 5단계 전에 **스냅샷을 만들어 두세요**. 부팅에
  문제가 생겼을 때 가장 빨리 되돌리는 방법입니다.
- `sudo`를 쓸 수 있는 일반 사용자로 로그인하세요.
- **root 비밀번호를 설정하세요.** Fedora Workstation은 기본적으로 root가 잠겨 있어서,
  설정하지 않으면 6단계의 복구 콘솔을 쓸 수 없습니다.
  ```sh
  sudo passwd root
  ```
- 부팅 항목을 고를 수 있도록 GRUB 메뉴가 항상 보이게 하세요.
  ```sh
  sudo grub2-editenv - unset menu_auto_hide
  ```

## 1. 코드와 빌드 도구 준비하기

```sh
sudo dnf install -y git
git clone https://github.com/shandyCho/useless-init-converter.git
cd useless-init-converter
git log -1 --oneline               # 보고할 때 쓸 커밋 해시를 적어 두세요
```

빌드와 테스트에 필요한 것을 모두 설치합니다.

```sh
sudo dnf install -y gcc make rpm-build cpio cargo rust dbus-daemon python3
```

전체 의존성 목록은 [docs/etc.md](docs/etc.md#의존성)에 있습니다. uinitconverter는 libpam,
libselinux, libseccomp를 링크하지 않고 실행 중에 불러옵니다. Fedora Workstation에는
이미 있지만, 네 개가 모두 설치되어 있는지 확인하세요.

```sh
rpm -q pam libselinux libseccomp policycoreutils
```

## 2. s6 패키지 빌드와 설치

Fedora는 skalibs, execline, s6, s6-rc, s6-linux-init, s6-frontend, mdevd, s6-dns,
s6-networking을 패키지로 제공하지 않습니다(마지막 둘은 TCP 포트를 여는 `Accept=yes` 소켓에만 필요합니다).
먼저 `dist/skarnet.versions`에 적힌 버전의 릴리스 타르볼을 skarnet.org에서 직접
`~/skarnet-sources`에 받습니다(파일 이름은 `이름-버전.tar.gz`. README.md의 "설치"
참고). 빌드 스크립트는 아무것도 내려받지 않고, 타르볼을 고정된 SHA-256 값으로
검증한 뒤 의존성 순서대로 RPM을 빌드합니다. 없는 타르볼이 있으면 그 파일 이름을 알려 주고
멈춥니다.

```sh
dist/rpm/build-skarnet-rpms.sh            # 다른 디렉터리의 타르볼: --sources DIR
```

- mock이 없으면 `rpmbuild`를 씁니다. 각 패키지를 `~/rpmbuild-skarnet/sysroot`에
  풀어 두고 다음 패키지는 그것을 이용해 빌드하므로, 아무것도 설치하지 않으며
  `sudo`도 필요 없습니다.
- mock을 쓰려면(`sudo dnf install mock && sudo usermod -aG mock $USER` 후 로그아웃했다가
  다시 로그인) 깨끗한 chroot 안에서 모두 빌드합니다.

RPM은 `~/rpmbuild-skarnet/rpms`에 생깁니다. 전부 설치하세요.

```sh
sudo dnf install -y ~/rpmbuild-skarnet/rpms/*.rpm
rpm -q skalibs execline s6 s6-rc s6-linux-init s6-frontend mdevd s6-dns s6-networking   # 아홉 개가 모두 나와야 합니다
```

**패키지 빌드가 실패하면** 로그가 `~/rpmbuild-skarnet/<이름>.build.log`에 있습니다.
마지막 50줄을 보내 주세요.

## 3. 샌드박스 테스트 (root 불필요, 시스템 변경 없음)

샌드박스는 별도의 s6-svscan, s6-rc, D-Bus 버스를 사용자 권한으로 실행합니다. 시스템이
systemd로 부팅되어 있어도 실행 중인 시스템에는 영향을 주지 않습니다.

```sh
cargo build
tests/sandbox.sh ~/sdc
tests/check.sh ~/sdc 2>&1 | tee ~/sdc/check.out
```

두 스크립트는 이 디렉터리에 있는 프로그램을 실행합니다. 그래서 이 디렉터리와 그 상위 디렉터리는 모두 본인과
root만 바꿀 수 있어야 하며, 예를 들어 `/tmp` 아래의 디렉터리는 거부합니다. 인자가 없으면 `sandbox.sh`는
`~/.cache/uinitconverter-sandbox`를 씁니다.

**기대 결과:** 마지막 줄이 `passed: N  failed: 0`입니다(N은 660개 정도, `SANDBOX_JOURNAL=no`이면 조금 더 많습니다). 다음 줄은
정상이며 실패가 아닙니다.
- `SKIP transient scope (needs a writable cgroup …)`. cgroup을 만들려면 root가 필요합니다.
- `Call failed: Job type reload is not applicable …`. 오류가 제대로 반환되는지 확인하는 검사입니다.
- `tests/sandbox.sh`가 출력하는 `uinitconverter[bad.service]: ExecStart=/bin/sh failed: exit status 1`.
  `bad.service`는 의존성 처리를 검사하려고 일부러 실패하게 만든 유닛입니다.

**데이터베이스를 다시 불러올 때의 `Broken pipe`:** 부하가 높은 머신에서는 드물게
`daemon.log`에 `s6-rc-update: fatal: unable to manage new service directories in …:
Broken pipe`와 그 뒤에 `uinitconverter: relinked …` 줄이 보일 수 있습니다. s6 2.15.1.1의
s6-ftrigrd 버그이고, uinitconverter가 복구한 뒤 다시 시도하므로 검사는 통과해야 합니다. 그런데도
`hello.service: expected active/running, got inactive/dead` 같은 실패가 연이어 나오면
`daemon.log`와 함께 알려 주세요.

`check.sh`는 샌드박스를 시작한 직후의 상태를 기대하므로 샌드박스마다 한 번만 실행됩니다. 다시
실행하려면 샌드박스를 새로 만드세요: `tests/sandbox.sh ~/sdc stop && tests/sandbox.sh ~/sdc`.

`JOURNAL=no` 설치(journald 대신 서비스별 s6-log)를 테스트하려면 샌드박스를
`SANDBOX_JOURNAL=no tests/sandbox.sh ~/sdc`로 실행하세요. 그러면 `check.sh`는 서비스 출력을
journal 스트림 대신 `~/sdc/logs/` 아래에서 확인하고, `initconvert-journal-relay`로 native 메시지와
스트림 메시지를 보내 봅니다(소켓은 `$XDG_RUNTIME_DIR/sdc-test/jrelay`, 받은 내용은 대체용 `/dev/log`가
같은 곳의 `devlog.out`에 씁니다).

uinitconverter의 SELinux 모듈이 설치된 머신에서는 `/usr/bin/s6-rc-update`를 직접 실행해도
`init_t`로 실행됩니다(`sudo s6 live install`이 동작하는 이유입니다). `init_t`는 샌드박스의 파일을 열
수 없으므로, `sandbox.sh`는 `s6-rc-update`와 `s6-rc-format-upgrade`를 `WORKDIR/bin`에 복사하고
(복사본은 그 디렉터리의 레이블을 가집니다), 두 스크립트 모두 그 디렉터리를 `PATH` 맨 앞에 둡니다.

`initconvert-fdstore` 대신 다른 fd 저장소 서버([규약](docs/fdstore-protocol.md))로 실행하려면
`sandbox.sh` 앞에 `SANDBOX_FDSTORE_BIN=프로그램`을 붙이세요. 독립 도구는 `tests/sandbox.sh`가
`standalone/`에서 빌드합니다.

`Accept=yes` TCP 검사에는 `s6-tcpserverd`가 필요합니다. `PATH`에 없으면 `check.sh`는 TCP 소켓을
건너뛰었는지만 확인하고 SKIP 줄을 출력합니다. 실행하려면 두 스크립트 앞에
`SANDBOX_S6NET_BIN=DIR`(`s6-tcpserverd`가 있는 디렉터리, 예: `dist/rpm/build-skarnet-rpms.sh` 뒤의
`~/rpmbuild-skarnet/sysroot/usr/bin`)를 붙이세요.

시스템 버스를 dbus-daemon 대신 dbus-broker로 테스트하려면 `SANDBOX_BUS=broker`를 앞에 붙여
`sandbox.sh`와 `check.sh`를 실행하세요(`dbus-broker`와 `unshare`가 필요합니다).
`dbus-broker-launch`는 소켓을 systemd 방식(`LISTEN_FDS`)으로 받고 항상
`/run/systemd/journal/socket`에 로그를 보내므로, 같은 uid의 사용자·마운트 네임스페이스에서
tmpfs `/run`과 대체용 journal(`SANDBOX_JOURNAL=no`이면 journal-relay의 소켓, 아니면
`~/sdc/broker-journal.log`에 쓰는 소켓)을 붙여 실행합니다. 이 모드에서 `check.sh`는
`SystemdService=`가 없는 서비스가 `StartTransientUnit`의 transient unit
(`dbus-:1.N-org.example.Trans@K.service`)으로 시작되는지도 확인합니다.

이어서 Fedora의 실제 `systemctl`로 샌드박스를 조작해 보세요.

```sh
tests/systemctl.sh status hello.service
tests/systemctl.sh list-units --all
tests/systemctl.sh list-timers
tests/sandbox.sh ~/sdc stop
```

**검사가 실패하면** 샌드박스를 멈추기 전에 로그를 수집하세요.

```sh
tests/collect-diagnostics.sh ~/sdc
```

cgroup BPF 프로그램(`DevicePolicy=`, `IPAddressDeny=`)은 root 권한으로만 커널에서
확인할 수 있습니다. 이 테스트 하나는 sudo 암호를 요구하고, 임시 cgroup
`/sys/fs/cgroup/uinitconverter-bpf-test-PID`를 쓴 뒤 지우며, 어떤 유닛도 변경하지 않습니다:

```sh
tests/bpf-root.sh
```

**기대 결과:** `test result: ok. 1 passed`.

s6가 유닛의 샌드박스로 시작하는 서비스(rsyslog, earlyoom, udevd, coredump)는 사용자를 바꾸려면 실제 root가
필요합니다. 그래서 이 테스트는 QEMU에서 root 권한 없이 실행합니다. 실행 중인 커널, 이 컴퓨터의
프로그램과 유닛 파일, `s6-supervise` 아래의 `dist/s6` run 스크립트를 씁니다. 메모리가 부족할 때
earlyoom이 프로세스를 강제 종료하는지와 udevd의 대체 경로, 프로세스가 비정상 종료했을 때 코어 파일이 남는지도 확인하고,
정책 읽기와 s6-linux-init을 대체용 프로그램으로 바꾼 `init-selinux`를 실행해 그것이 설정하는 `RLIMIT_NOFILE` 하드
한도(systemd가 서비스에 주는 것과 같은 524288)와 `RLIMIT_CORE` 소프트 한도(무제한)도 확인합니다. `initconvert-runner run`과 `confine` 양쪽으로 `PrivateUsers=`도
확인합니다(매핑, 그룹, bounding set, 네임스페이스의 capability가 호스트 마운트에 영향을 주지 않는지). 러너가 어떤
`EnvironmentFile=`을 root로 읽는지와, 건너뛴 파일에 대한 로그가 서비스의 소켓으로 가지 않는지도 확인합니다. 그 안에서는 SELinux 정책을 읽지
않으므로 SELinux는 실제 부팅에서 확인해야 합니다. `cargo build`, QEMU, `/dev/kvm`과 설치된 rsyslog,
earlyoom, s6가 필요합니다:

```sh
tests/confine-vm.sh /tmp/sdc-confine
```

**기대 결과:** `failed: 0`, 종료 상태 0.

**위 테스트를 한 번에:**

```sh
tests/container.sh build   # 한 번만. podman과 skarnet RPM이 필요합니다
tests/all.sh               # 약 10분
```

`tests/all.sh`는 `cargo test`, 독립 프로젝트의 테스트, fd 저장소 규약 검사, `hardencompare-check`, `memtest-check`, 모든 셸
스크립트의 `bash -n`과 `shellcheck`, 그리고 기본 설정, `SANDBOX_JOURNAL=no`,
`SANDBOX_BUS=broker`로 샌드박스 스위트를 실행합니다. 이것들은 커밋하지 않은 변경까지 포함한 이 트리의 복사본으로,
깨끗한 rootless podman 컨테이너 안에서 실행합니다. 그다음 호스트의 커널과 프로그램을 쓰는
`tests/confine-vm.sh`를 호스트에서 실행합니다.

**기대 결과:** `Result: PASS`, 종료 상태 0. podman이 없으면 `tests/all.sh --host`를 쓰고, 일부만 실행하려면
`--no-vm`이나 `--vm-only`를 씁니다. 로그는 출력되는 디렉터리에 있고, 컨테이너 단계의 로그는 볼륨에 있습니다
(`tests/container.sh shell` 후 `/work/logs`). `tests/container.sh clean`은 이미지와 볼륨을 지웁니다.

이것이 실제 부팅을 대신하지는 않습니다. SELinux enforcing, 실제 서비스, 하드웨어는 여전히 직접 확인합니다.

**실제 부팅 테스트용 GNOME VM**(root 불필요. `/dev/kvm`이 있는 QEMU, genisoimage, gpgv,
fedora-gpg-keys가 필요하며, 모든 것은 지정한 디렉터리 안에 있습니다):

```sh
tests/gnome-vm.sh fetch ~/uinitconverter-vm       # Fedora Cloud 이미지, 서명된 체크섬 확인
tests/gnome-vm.sh provision ~/uinitconverter-vm   # GNOME Workstation, "tester"로 GDM 자동 로그인. 오래 걸림
tests/gnome-vm.sh start ~/uinitconverter-vm       # 매번 새 사본(--keep: 직전 것)
tests/gnome-vm.sh wait ~/uinitconverter-vm        # tester의 GNOME 세션이 뜰 때까지
tests/gnome-vm.sh check ~/uinitconverter-vm       # logind, 사용자 관리자, gnome-shell 상태
tests/gnome-vm.sh screenshot ~/uinitconverter-vm shot.png
tests/gnome-vm.sh stop ~/uinitconverter-vm
```

`ssh`와 `copy`는 `tester`(암호 없는 sudo)로 VM에 접속합니다. 화면은 VNC
디스플레이로도 볼 수 있습니다(`vncviewer ~/uinitconverter-vm/vnc.sock`). VM의 SELinux는 enforcing입니다.
VM 부팅이 망가져도 손해가 없습니다. `start`는 매번 준비된 이미지에서 다시 시작합니다.

`tests/vm-user-manager.sh ~/uinitconverter-vm MODE`는 그 VM에서 GNOME 아래의 사용자 매니저,
`systemd --user`를 확인합니다. `BOOT=systemd`(기본)에서는 아무것도 설치하지 않은 일반 systemd 부팅을
기준으로 실행합니다. `BOOT=s6`(`session`, `lifecycle`, `confined` 모드)에서는 `tests/vm-s6-boot.sh`처럼 모든
RPM을 설치하고(`CORE_RPMS=`, `STANDALONE_RPMS=`, `SKARNET_RPMS=`) `initconvert init`을 실행하므로, s6 부팅의
러너가 모든 `user@`를 시작합니다. 화면은 `~/uinitconverter-vm/MODE-BOOT.png`로 저장합니다. `VM_KEEP=yes`이면
끝난 뒤에도 VM이 켜져 있어 `gnome-vm.sh ssh`를 쓸 수 있습니다.

- `session`(기본)은 GDM 자동 로그인을 유지합니다. `gnome-vm.sh wait`와 `check`를 실행한 뒤 gnome-shell의
  cgroup(`session.slice/org.gnome.Shell@user.service`)과 ambient capability, 배경(GNOME의 bwrap 샌드박스
  이미지 로더), 실패한 유닛과 작업, 세션 타깃과 서비스, `is-system-running`, 리더의 환경, 자동 시작 앱
  scope, `systemd-run --user --scope`(Ptyxis가 셸마다 시작하는 방식), `GetUnitByPID`, SELinux와 AVC
  거부를 확인합니다. 이어서 QMP 키로 GNOME Shell에서 계산기를 열고 그것이 `app-gnome-*.scope`에서
  실행되는지 확인합니다.
- `greeter`는 자동 로그인을 꺼서 GDM의 로그인 화면이 뜨게 합니다. 로그인 화면의 gnome-shell, 그
  cgroup(`session.slice/org.gnome.Shell@gdm.service`), 실패한 유닛과 작업, 세션 타깃, pipewire, SELinux와
  AVC 거부를 확인하고, 로그인 화면의 경고와 메모리를 보여 줍니다.
- `apps`는 세션 검사를 한 뒤 사용자 타이머, 모든 사용자 소켓(`Accept=yes` varlink 소켓은
  `varlinkctl info`에 답해야 함), `app.slice`, `background.slice`, `session.slice`를 감시하는
  systemd-oomd(`systemctl restart systemd-oomd` 뒤에도), podman quadlet 컨테이너(작게 복사한 루트에
  `Rootfs=`를 써서 아무것도 받지 않음)를 `app.slice/qhello.service`에서 시작하고 멈추는 것, fedora
  원격에서 tester용으로 설치한 flatpak 앱(오버레이에 약 3 GB, 네트워크 필요)이 `app-flatpak-*.scope`에서
  실행되고 gnome-shell의 `XDG_DATA_DIRS`에 flatpak exports가 있는지를 확인합니다.
- `lifecycle`은 tester와 새 사용자 alice에게 비밀번호를 주고 bob을 추가합니다. 세션 검사 뒤 tester를
  로그아웃시키고(세션의 유닛이 멈추고, 버스가 재시작되고, 작업이 없고, 세션 유닛이 실패하지 않음),
  QMP 키로 로그인 화면에서 tester를 다시 로그인시키고, tester의 gnome-shell이 GDM에 디스플레이를
  등록한 뒤(더 일찍 요청하면 GDM이 자리를 tester의 세션에 둘 수 있음) GDM에 두 번째 로그인 화면을
  요청하고(`CreateTransientDisplay`, 사용자 전환과 같은 방식), seat0에 그 화면이 보이는지 확인한 뒤
  거기서 alice를 로그인시킵니다(두 세션이 함께 실행). 이어서 RPM 업데이트 도우미(두 매니저 모두에서
  pipewire 재시작, 표시 지워짐, `user@`가 그 자리에서 다시 읽음), bob의 linger(매니저가 시작되고
  `systemctl --user -M bob@`가 동작하며, disable-linger가 아무것도 남기지 않고 멈춤), alice의 로그아웃,
  재부팅을 확인합니다. 모든 `user@`는 5초 안에 멈췄고 강제 종료되거나 실패하지 않았어야 합니다. s6
  부팅에서는 각 `user@`를 "shutdown starts"부터 러너의 PAM 세션이 끝날 때까지 잽니다.
  `PRE_REBOOT_SCRIPT=FILE`은 재부팅 전에 측정 스크립트를 실행합니다(스크립트 머리말 참고).
- `confined`는 SELinux로 제한된 사용자 carol(`user_u`)과 dave(`staff_u`)를 linger로 추가합니다. 각
  `user@`가 활성화되고, 그 매니저가 사용자의 도메인(`user_t`, `staff_t`)에서 실행되며, 그 도메인에서
  나온 거부가 없어야 합니다.

`tests/vm-s6-boot.sh ~/uinitconverter-vm`은 README 2-4단계처럼 설치해 VM을 s6로 부팅합니다. 코어 RPM
(`packages/build-rpms.sh`, 기본 `~/uinitconverter-vm/rpmbuild/core/rpms` 또는 `CORE_RPMS=`), 독립 도구 RPM
(`STANDALONE_RPMS=`), skarnet RPM(`SKARNET_RPMS=`, 기본 `~/rpmbuild-skarnet/rpms`)을 `dnf`로 설치하고(의존성은
dnf가 받습니다), `initconvert init --yes --default-s6 --selinux=enforcing`(`SELINUX=permissive`로 바꿀 수 있음)을
실행한 뒤 재부팅합니다. s6 부팅에서 PID 1, initconvertd, SELinux 모드, 러너가 tester의 `user@`에 시작한 것,
tester의 자동 로그인 세션(자기 유닛 안의 gnome-shell, 세션 타깃, pipewire, 실패한 사용자 유닛 없음), AVC 거부를
확인하고, 실패한 시스템 유닛을 보여 줍니다. `BUS=broker`와 `SYSLOG=syslog-ng`는 init에 `--bus=`와
`--syslog=`를 넘기고(syslog-ng는 이때 설치), s6의 `dbus`와 `syslog` 서비스가 실행하는 프로그램, D-Bus 활성화
(hostnamed), `/dev/log`를 통한 메시지 전달(데몬을 재시작한 뒤에도)을 더 확인합니다(기본 부팅에도 있는 syslog-ng의 `execmem` 거부는
보여 주기만 하고 세지 않습니다). `BOOT_ONLY_S6=yes`는 init에 `--boot-only-s6=yes`를 더하고
(uinitconverter의 자체 initramfs, mdevd 포함), 항목이 그것으로 부팅하는지, initramfs에서 systemd가 실행되지
않았는지, 루트와 `/var` 마운트(VM에서는 btrfs 서브볼륨)를 확인합니다. `user@1000`은 `systemd --user`를
실행하고, 그것이 tester의 버스에서 `org.freedesktop.systemd1`을 가지고 있어야 합니다. 모드:

| 모드 | 설정 |
|---|---|
| `default`(기본) | 모든 패키지. 이어서 s6 부팅에서 재부팅하고, 그 종료의 로그(6단계의 "이전 종료" 행)와 같은 항목, 그리고 절전 한 번을 확인 |
| `old-config` | 모든 패키지, `uinitconverter.conf`에 `USER_MANAGER=s6`과 `USER_FALLBACK_ON=`을 남김(0.3.0의 s6 사용자 매니저가 쓰던 것): 무시됨 |
| `upgrade` | 이전 릴리스의 코어 RPM(`OLD_RPMS=`, 기본 `DIR/rpmbuild/core-0.5.1`)을 설치해 s6로 부팅하고, 거기서 README의 업데이트대로 새 RPM으로 `dnf upgrade`와 `initconvert init --yes`: `uinitconverter-devices` 설치, `JOURNAL=`/`RESOLVED=`와 sysinit 번들 유지, 그동안 데몬이 계속 버스에 있음, 그 뒤 재부팅하고 확인. `OLD_RPMS=DIR/rpmbuild/core-0.4.0`이면 바로 업데이트할 수 있는 가장 오래된 릴리스인 0.4.0에서 업그레이드(아직 `uinitconverter-devices` 없음). `OLD_RPMS=`에 이전 릴리스의 독립 도구 RPM도 있으면 함께 업데이트 |
| `rollback` | 확인 뒤 `rbtest.service`를 켜고 `daemon-reload` 한 번(두 번째 데이터베이스). `uinitconverter.db=previous`로 부팅하면 첫 번째 데이터베이스(그 인덱스, `rbtest` 없음, 확인 항목), 옵션 없이 부팅하면 두 번째 |
| `stuck` | 확인 뒤, 끝나지 않는 시작이 있는 동안 세 번 재부팅(`Type=notify` 서비스, 켜 둔 서비스가 붙잡은 부팅 자체의 변경, oneshot). 종료마다 25초 미만, 그 서비스들이 필요로 하는 서비스의 `ExecStop=`이 그 뒤에 실행됨, s6-rc가 멈춘 서비스 100개 이상, 거부 없음. 멈춰 있는 부팅에서는 부팅이 아직 시작하고 있는 서비스와 oneshot의 `systemctl stop`도 확인(그 시작은 끝나고 부팅의 변경은 계속됨). 그다음 확인 항목을 다시 |
| `update` | s6 부팅에서 Fedora 자체의 업데이트: tuned, tuned-ppd, cups를 업그레이드한 뒤 다시 설치(reinstall)하고, 이어서 설정이 없어 꺼져 있는 sssd도 다시 설치(꺼진 채로 있어야 함). 매번 셋 모두 재시작되어 다시 활성화되어야 하고, `Job for ... failed`, `cannot be managed`, 보류된 reload, 새로 실패한 유닛, s6rc-fdholder에 빠진 로거 파이프, AVC 거부가 없어야 하고, 그 트랜잭션에서 새로 생긴 서비스가 시작되어 로그를 남겨야 합니다. 이어서 새 커널: 재부팅 전에 기본 항목이 새 커널의 s6 항목이고 s6 initramfs가 있어야 하며, 재부팅 뒤에는 그 커널이 실행되고 그 종료의 로그와 확인 항목이 통과해야 합니다. 기본 이미지에 이미 최신 커널이 있으면 커널 부분은 `SKIP`을 출력합니다. 네트워크 필요(Fedora 업데이트) |

RPM을 빨리 다시 빌드하려면 `packages/build-rpms.sh --test DIR`(packages README 참고)과 `CORE_RPMS=DIR/rpms`.
콘솔은 `~/uinitconverter-vm/s6boot-MODE-serial.log`에, 화면은 `s6boot-MODE.png`에 남습니다.

## 4. 변환 미리보기 (읽기 전용)

아무것도 시작하거나 쓰지 않고, 이 머신의 유닛을 uinitconverter가 어떻게 변환할지 보여줍니다.

```sh
cargo build --release
sudo ./target/release/initconvert plan > ~/uinitconverter-plan.txt
head -3 ~/uinitconverter-plan.txt
grep -A3 -E '^(gdm|NetworkManager|systemd-logind|chronyd|accounts-daemon)\.service ' ~/uinitconverter-plan.txt
```

확인할 것:
- 첫 줄들: 변환된 유닛과 건너뛴 유닛의 수.
- 위 서비스들의 `warning:` 줄. 대부분 적용되지 않는 샌드박스 지시어이며 예상된 것입니다.
- 끝의 `skipped units:` 목록. `systemd-*` 유닛은 의도적으로 건너뜁니다.

## 5. 설치 (먼저 VM 스냅샷을 만드세요)

이 체크아웃으로 uinitconverter RPM을 빌드해 설치합니다(빌드에는 root가 필요 없습니다).

```sh
packages/build-rpms.sh
for b in standalone/*/build-rpm.sh; do "$b"; done
sudo dnf install ~/rpmbuild-uinitconverter/rpms/*.rpm ~/rpmbuild-uinitconverter-standalone/rpms/*.rpm
initconvert --version                    # 본체 도구가 모두 같은 빌드인지
```

(GitHub 릴리스의 패키지를 쓴다면, 한 릴리스의 `.rpm` 파일과 `SHA256SUMS`를 빈 디렉터리에
받아 `sha256sum -c SHA256SUMS && sudo dnf install ./*.rpm`을 실행하는 것이 위의 본체와 독립
도구 빌드를 대신합니다. skarnet 패키지는 릴리스에 없으므로 2단계는 그대로 합니다.)

패키지를 설치해도 부팅은 아직 바뀌지 않습니다. 미리 본 뒤 부팅을 설정합니다.

```sh
initconvert init --dry-run
sudo initconvert init
```

미리 보기는 실행할 명령을 모두 출력하고, 끝에 `Dry run: nothing was changed. To apply this,
run:`과 적용할 명령(`sudo initconvert init`, 옵션을 주었다면 같은 옵션)을 보여줍니다. 바뀌는 것은
없습니다. 빠진 패키지가 있으면 그 전에 `sudo dnf install ...`을 안내하고 끝납니다.

`initconvert init`은 계획을 보여주고, 무엇이든 바꾸기 전에 확인을 받습니다. **"Fedora (s6 + uinitconverter)"**
부팅 항목을 추가하고 일반 systemd 부팅을 기본값으로 둡니다(s6 부팅이 정상적으로 동작하면 `--default-s6`으로
기본값으로 만들 수 있습니다. 이 문서 끝을 보세요). 첫 실행에서는 이 항목이 SELinux를
permissive 모드로 부팅하고, 다음 실행부터는 `--selinux=`를 주지 않는 한 그 모드를 유지합니다.

결과 확인:

```sh
sudo ls /boot/loader/entries/ | grep uinitconverter         # 새 부팅 항목
head -3 /var/lib/uinitconverter/current/report.txt       # 변환 요약
```

## 6. s6로 부팅하기

```sh
sudo reboot
```

GRUB 메뉴에서 **Fedora (s6 + uinitconverter) …**를 고르세요. 스플래시 화면 대신 텍스트 부팅
메시지가 보이고, 이어서 GDM 로그인 화면이 나옵니다.

**LUKS로 암호화했다면** s6 항목은 plymouth를 끄기 때문에, 비밀번호 입력란이 부팅 메시지
사이에 텍스트(`Please enter passphrase for disk …`)로 나타납니다. 평소처럼 그곳에
비밀번호를 입력하세요. 루트 디스크는 일반 부팅과 똑같이 initramfs가 엽니다. initramfs가
열지 않는 추가 암호화 볼륨은 s6에서 열리지 않으며, `initconvert init`이 5단계에서 이를 경고합니다.

**GDM 화면이 나오지 않으면** [s6 부팅이 실패할 때](#s6-부팅이-실패할-때)를 보세요.

GNOME에 로그인한 뒤 터미널을 열고 다음을 차례로 확인하세요. `/var/log/uinitconverter`의
로그에는 이전 부팅의 줄도 남아 있으므로, 그 안의 줄을 세는 확인은 이번 부팅만 봅니다:
`awk -v b="$(uptime -s)" '$0 >= b'`(시각은 `uptime -s`가 출력하는 것과 같은 현지 시각입니다).

| 확인 항목 | 명령 | 기대 결과 |
|---|---|---|
| s6가 PID 1 | `cat /proc/1/comm` | `s6-svscan` |
| SELinux 도메인 | `ps -eZ \| grep -E ' (s6-svscan\|chronyd\|gdm\|systemd-logind)$'` | `init_t`, `chronyd_t`, `xdm_t`, `systemd_logind_t` (`unconfined_service_t`가 아님) |
| SELinux 거부 | `sudo ausearch -m AVC -ts boot \| audit2allow` | 없는 것이 좋습니다. 있으면 출력을 보내 주세요 |
| D-Bus 호출자의 SELinux 검사 | `sudo runcon -r system_r -t insights_core_t -- env systemctl show -p Version`, 그다음 `sudo runcon -r system_r -t insights_core_t -- env systemctl daemon-reload`, 그다음 `sudo grep -E 'SELinux access check\|avc: +denied' /run/uncaught-logs/current` | 두 명령 모두 아무것도 출력하지 않습니다. insights_core_t는 터미널에 쓸 수 없으므로(`user_devpts_t`에 대한 규칙 없음) 결과는 grep으로 봅니다. AVC의 `avc:  denied  { reload } … tclass=system permissive=0`과, 그다음 별도 줄에 `initconvertd: SELinux access check … perm=reload state=enforcing function=Reload`가 나옵니다(두 번째 명령은 root로 실행해도 systemd에서처럼 거부됨). 첫 명령에 대한 줄은 없고(그 도메인에는 `status`가 허용됨), 평소 사용에서 생긴 다른 줄도 없습니다(있으면 보내 주세요) |
| 디스패처 스크립트의 출력(`--journal=no`일 때만) | 재부팅 후 `sudo ausearch -m AVC -ts boot \| grep NetworkManager_dispatcher` | 아무것도 없음(전에는 s6-log 파이프에 쓰기가 거부됨) |
| fwupd | `fwupdmgr get-devices` | 장치 목록(fwupd가 시스템 콜 필터를 켠 채 시작됩니다) |
| CPU를 점유하는 러너 없음 | `top -b -n1 -o %CPU \| head -15` | CPU를 100 % 가까이 쓰는 `initconvert*` 프로세스가 없습니다 |
| earlyoom | `sudo s6-svstat /run/service/earlyoom` (몇 초 간격으로 두 번) | `up (pid …) N seconds`, N이 늘어납니다(재시작하지 않음) |
| 종료 순서 | GNOME에서 s6 재부팅한 뒤: `grep -E 'org.gnome.Shell@user.service: Consumed\|Activating special unit exit.target' /var/log/uinitconverter/user@1000.service/current \| tail -4` | 셸의 `Consumed` 줄이 `Activating special unit exit.target`보다 먼저 |
| 실행 중인 s6 부팅에서 `/run/service` 레이블 복원 | `sudo restorecon -R /run/service`(`selinux-policy-targeted`와 자체 SELinux 모듈을 가진 패키지를 함께 업데이트할 때 `fixfiles`가 하는 복원, `/var/run`은 심볼릭 링크라 그 경로로는 재현되지 않습니다), `sudo ls -lZ /run/service/.s6-svscan/control`, `sudo find /run/service/ /run/uinitconverter -type p -context '*:var_run_t:*' -printf '%p\n'`, `sudo systemctl daemon-reload; echo $?` | `control`이 `init_var_run_t`이고, `find`는 아무것도 출력하지 않고 `0`이며, `sudo ausearch -m AVC -ts recent`에 `s6` 거부가 없습니다 |
| 종료 시 디스플레이 관리자 | GNOME과 로그인 화면에서 각각 s6를 종료한 뒤: `ls -lt /var/lib/systemd/coredump \| grep gnome-session-i \| head -3`, `JOURNAL=no`이면 `grep "Failed to start user service 'user@" /var/log/uinitconverter/systemd-logind.service/current \| tail -3`도 | 그 종료 시각의 파일이나 줄이 없습니다 |
| `PrivateNetwork=` | `sudo nsenter -t "$(pgrep -x polkitd)" -m ls /sys/class/net`, `sudo nsenter -t "$(pgrep -x polkitd)" -m ls -d /sys/fs/cgroup/system.slice /sys/fs/selinux/enforce` | `lo`만 보이고, 두 경로는 그대로 있습니다 |
| 코어 덤프 | `cat /proc/sys/kernel/core_pattern; grep 'core file' /proc/1/limits; sh -c 'kill -SEGV $$'; sudo ls -l /var/lib/systemd/coredump` | `@@/run/systemd/coredumpd/kernel`, 소프트 한도 `unlimited`, 새 `core.sh.*` 파일 |
| 텍스트 콘솔 로그인(agetty) | `sudo systemctl start getty@tty8.service`, Ctrl+Alt+F8, 로그인, `exit`, 데스크톱으로 돌아와서 `last -n 3 tty8`; `sudo utmpdump /run/utmp \| grep tty8`; `sudo systemctl stop getty@tty8.service` | 로그아웃 시각이 있는 로그인("still logged in"이나 "gone - no logout"이 아님), tty8 항목은 새 agetty의 `[6]`(LOGIN_PROCESS), 다시 Ctrl+Alt+F8을 누르면 이전 화면 없이 새 로그인 프롬프트. tty1-6은 쓰지 않음: kmscon이 설치된 곳(Fedora)에서는 logind의 autovt@가 kmsconvt@이고, 그 로그인은 pts 위에서 이루어져 로그아웃 기록이 남지 않으며(kmscon이 쓰지 않음, systemd에서도 같음) getty@와 Conflicts 관계임 |
| 로그 디렉터리(`JOURNAL=no`) | `stat -c '%a %U:%G' /var/log/uinitconverter` | `750 root:wheel` |
| 도우미 프로세스의 사용자 | `ps -eo user:24,comm \| grep -E ' (s6-log\|initconvert-(jou\|fds))' \| sort \| uniq -c` | 모든 `s6-log`는 `uinitconverter-log`, `initconvert-jou…`는 `uinitconverter-relay`(`JOURNAL=no`), `initconvert-fds…`는 `uinitconverter-fdstore`. 업데이트 뒤에는 `initconvert init`을 실행하고 다시 부팅한 다음부터 |
| 로그인 화면의 로거(`JOURNAL=no`) | 로그인 화면에서 로그인한 뒤: `sudo awk -v b="$(uptime -s)" '$0 >= b && /cannot create/' /var/log/uinitconverter/user@6*.service/current` | 아무것도 없거나, 서비스마다 `logger of …: cannot create …, logging to …` 한 줄; `mkdir: cannot create directory`는 없습니다 |
| 요청 시 서비스 | `systemctl status virtlogd.service iscsid.service`와 `ls -l /run/libvirt/virtlogd-sock`. 그다음 `sudo python3 -c 'import socket; socket.socket(socket.AF_UNIX).connect("/run/libvirt/virtlogd-sock")'`을 실행하고 상태를 다시 봅니다 | 소켓 파일은 있고 `inactive (dead)`. 연결한 뒤 `virtlogd`는 `active (running)` |
| Accept=yes 소켓 | `systemctl status polkit-agent-helper.socket`. 그다음 GNOME 세션의 터미널에서 `pkexec true`를 실행하고 상태를 다시 봅니다 | `Listen: /run/polkit/agent-helper.socket (Stream)`과 함께 `active (listening)`; 암호 대화상자가 동작합니다. `Accepted:`는 polkit 에이전트가 소켓을 쓸 때만 오릅니다. setuid 도우미가 대안이므로 0이어도 오류가 아닙니다 |
| Accept=yes TCP (선택) | s6-networking을 설치한 상태에서 `sudo systemctl stop sshd.service`, `sudo systemctl start sshd.socket`, `ssh localhost true`, 그다음 `systemctl status sshd.socket`, 다른 터미널에서 `ssh localhost` 세션을 열어 둔 채 `systemctl list-units 'sshd@*'`. 끝나면 `sudo systemctl stop sshd.socket`과 `sudo systemctl start sshd.service` | `Listen: [::]:22 (Stream)`과 함께 `active (listening)`, 로그인이 되고 `Accepted: 1`. 열린 세션은 `sshd@N-...service loaded active running`으로 나옵니다 |
| 스왑(zram) | `swapon --show`와 `sudo s6-rc -a list \| grep -x zram` | 우선순위 `100`인 `/dev/zram0`, 크기는 systemd 부팅과 같음(기본 `min(ram, 8 GiB)`). `zram`이 나옵니다 |
| 무선 상태(rfkill) | GNOME 설정에서 블루투스를 끄고 s6 항목으로 재부팅한 뒤 `rfkill`과 `sudo s6-rc -a list \| grep -x rfkill` | 재부팅 뒤에도 블루투스가 `blocked`. `rfkill`이 나옵니다(systemd-rfkill이 아니라 oneshot) |
| reload 감시 | `sudo s6-svstat /run/service/uinitconverter-linkwatch`와 `sudo grep -h initconvert-linkwatch /run/uncaught-logs/current` | `up (pid …)`. 로그 줄은 reload가 멈췄을 때만 나옵니다(`… sent its start event`) |
| reload 감시의 대기 해제 | `sudo tests/linkwatch-check.sh` (약 30초 걸립니다. /run/uinitconverter/lwtest에 임시 supervisor를 만들고 끝나면 지웁니다) | `ok:` 여섯 줄과 종료 코드 0: s6-rc-update라는 이름으로 대기하는 프로세스가 약 10초 뒤 놓친 시작 이벤트를 받고, 일반 s6-ftrig-wait는 시간 초과되며, `s6-svc -u`가 감독자를 찾지 못한 시작은 약 10초 뒤에 올라오고, linkwatch가 보낸 것을 로그에 남기고, 거부가 없습니다 |
| 패키지 업데이트 시 재시작 | `systemctl show -p MainPID chronyd`, 이어서 `sudo dnf reinstall -y chrony`, 그다음 첫 명령을 다시 | MainPID가 바뀝니다(업데이트가 chronyd에 needs-restart를 표시하고 `systemctl enqueue-marked`가 재시작합니다) |
| 패키지 업데이트 시 사용자 매니저 | `sudo systemctl --user -M $USER@ is-system-running`, 이어서 `sudo /usr/lib/systemd/systemd-update-helper user-reload-restart; echo $?` | `running` 또는 `degraded`(`systemd-run --pipe`를 거쳐 도달), 그다음 `0` |
| 공유 마운트 전파 | `findmnt -no PROPAGATION /` | `shared`(systemd와 같습니다. `private`이면 나중에 한 마운트, 예를 들어 USB 메모리가 유닛·flatpak 앱·컨테이너에 보이지 않습니다) |
| 런타임 디렉터리 한 번만 마운트 | `findmnt -n /run/user/$UID \| wc -l` | `1`(`2`이면 user-runtime-dir@UID가 두 번 실행된 것입니다) |
| 멈춘 사용자 정리 | 로그인 후(그리고 `sudo` 후) 약 1분 뒤에 `loginctl list-users` | `closing` 상태의 `root`·`gdm-greeter`가 남아 있지 않습니다(계속 `closing`이면 logind가 중지 작업이 아직 실행 중이라고 판단하는 것입니다) |
| /run 한 번만 마운트 | `findmnt -n /run \| wc -l` | `1`(systemd처럼 initramfs의 /run을 그대로 씁니다. `2`이면 s6-linux-init이 그 위에 tmpfs를 하나 더 마운트한 것입니다) |
| cgroup BPF 프로그램 | `sudo dnf install -y bpftool` 후 `sudo bpftool cgroup show /sys/fs/cgroup/system.slice/polkit.service; sudo bpftool cgroup show /sys/fs/cgroup/system.slice/systemd-logind.service` | polkit: `cgroup_device` 줄 하나(`sd_devices`). logind: `sd_devices`, `sd_fw_ingress`, `sd_fw_egress` 각각 하나 |
| 거부된 BPF 프로그램 | `journalctl -b -g 'not enforced'`(`JOURNAL=no`이면 `sudo grep 'not enforced' /var/log/messages`) | 아무것도 없음 |
| `DevicePolicy=strict`인 polkit | `pkaction \| head -3` | 액션 ID 세 개(polkitd가 응답함) |
| `s6` 명령 | `s6 live status \| head` | `up`인 서비스들, 예: `NetworkManager.service/longrun//up/explicit` |
| s6 세트 | `s6 set status gdm.service sshd.service dbus` | `gdm.service/active`, `sshd.service/usable`(sshd를 활성화하지 않았다면), `dbus/always` |
| 부팅할 것은 s6 세트가 정함 | `sudo s6 set disable -p chronyd.service`, `sudo systemctl daemon-reload`, `s6 set status chronyd.service`, s6로 재부팅, `systemctl is-active chronyd.service`. 그다음 `sudo s6 set enable chronyd.service`, `sudo systemctl daemon-reload` | reload 후 `chronyd.service/usable`과 `chronyd.service.log/usable`(`s6 set status chronyd.service chronyd.service.log`), `systemctl is-enabled chronyd.service`는 `disabled`. 재부팅 후 `inactive`. enable과 reload 후에는 둘 다 `active`, `enabled` |
| 셸에서 `s6 live install` | `sudo s6 set commit --no-snapshot && sudo s6 live install --no-snapshot`, 그다음 `ls -Z /run/service \| awk '{print $1}' \| sort \| uniq -c`와 `sudo ausearch -m AVC -ts recent` | 명령이 끝나고, 링크는 `tmpfs_t` 또는 `init_var_run_t`이며 `user_tmp_t`는 없고, 거부(denial)도 없음 |
| 이전 종료 | s6에서 전원을 끄고 다시 s6로 부팅한 뒤 `sudo ls -l /var/log/uinitconverter/last-shutdown-*.log; sudo grep -ci denied /var/log/uinitconverter/last-shutdown-*.log` | 두 파일 모두 전원을 끈 시각의 것이고 거부(denied)는 `0`입니다(아니면 파일을 보내 주세요). 전원 끄기가 25초 이상이 아니라 몇 초 걸렸고, 콘솔 로그가 비어 있지 않으며 `unable to rename`, `Failed to activate service ... timed out`, `initconvertd: stopping ... took`이 없고, 커널 로그에 `services still not down after 180 s`가 없습니다 |
| longrun의 ExecStop= | `printf '[Service]\nExecStart=/bin/sleep infinity\nExecStop=/bin/sh -c "echo stop $$MAINPID >> /var/tmp/sdc-stop.log"\n' \| sudo tee /etc/systemd/system/sdc-stoptest.service; sudo systemctl daemon-reload; sudo systemctl start sdc-stoptest; sleep 2; s6 live status sdc-stoptest.service.stop; sudo s6 live stop sdc-stoptest.service; cat /var/tmp/sdc-stop.log`. 그다음 `sudo systemctl start sdc-stoptest`, 전원을 끄고 다시 s6로 부팅해 `cat /var/tmp/sdc-stop.log`. 끝나면 `sudo rm /etc/systemd/system/sdc-stoptest.service /var/tmp/sdc-stop.log; sudo systemctl daemon-reload` | `sdc-stoptest.service.stop`이 활성 상태입니다. `s6 live stop` 뒤에 `stop PID` 줄이 하나, 전원을 끈 뒤 하나가 더 있습니다. 이전 종료 항목도 그대로 맞습니다 |
| 버스와 userdb 레이블 | `ls -dZ /run/dbus/system_bus_socket /run/systemd/userdb` | `system_dbusd_var_run_t`와 `systemd_userdbd_runtime_t` |
| catch-all fifo 레이블 | `ls -Z /run/service/s6-svscan-log/fifo`와 `sudo ausearch -m AVC -ts boot \| grep s6-svscan-log/fifo` | `uinitconverter_log_fifo_t`이고, 이 fifo에 대한 거부가 없음 (`initctl_t`이면 서비스의 stderr가 /dev/null로 바뀜) |
| 셸에서 대기 | 재부팅 후 `ls -dZ /run/service/s6-svscan-log/event /run/service/uinitconverterd/event`; `sudo s6-svc -wR -T 30000 -r /run/service/uinitconverterd`; `sudo ausearch -m AVC -ts recent \| grep ftrig` | 둘 다 `init_var_run_t`; s6-svc가 바로 0으로 끝남; 거부 없음 (`tmpfs_t`이면 대기하는 쪽의 fifo가 `user_tmp_t`가 되어 s6-supervise가 쓰지 못하고 대기가 시간 초과됨) |
| 전체 상태 | `systemctl is-system-running` | `running` (`degraded`도 괜찮습니다. 다음 줄 참고) |
| 실패한 유닛 | `systemctl --failed` | 없는 것이 좋습니다. 있으면 적어 두세요 |
| 저널 | `journalctl -b \| head` | 이번 부팅의 로그 |
| status의 로그 | `systemctl status NetworkManager` | 서비스의 최근 로그 줄이 보입니다 |
| 로그인 세션 | `loginctl` | 현재 사용자의 세션 |
| 사용자 매니저 | `systemctl --user status` | 사용자 서비스 트리 |
| 네트워크 | `ping -c 3 fedoraproject.org` | 응답이 옵니다 |
| resolved 없는 DNS(`--resolved=no`일 때만) | `pgrep -x systemd-resolve; cat /etc/resolv.conf` | PID 없음, `# Generated by NetworkManager`와 네트워크의 네임서버 |
| 시스템 버스(`--bus=broker`일 때만) | `s6-svstat /run/service/dbus; ps -o args= -p "$(s6-svstat -p /run/service/dbus)"; ls -Z /run/dbus/system_bus_socket; grep 'dbus:' /run/uncaught-logs/current` | up, `dbus-broker-launch --scope system --audit`, `system_dbusd_var_run_t`, "dbus-daemon instead of dbus-broker" 줄 없음 |
| 시간 동기화 | `chronyc tracking` | 기준 시간 소스가 있습니다 |
| 타이머 | `systemctl list-timers` | 다음 실행 시각이 있는 타이머들 |
| systemd-run | `sudo systemd-run --wait true` | `Finished with result: success` |
| 마운트 | `systemctl status tmp.mount` | `active (mounted)` |
| GNOME | 설정, 파일, 터미널을 열고 화면 잠금과 해제 | 모두 동작 |
| 전원 | 로그아웃 후 다시 로그인, 그다음 GNOME 메뉴로 전원 끄기 | 둘 다 동작 |

그다음 결과를 수집하세요(모두 정상 동작해도 수집해 주세요).

```sh
sudo tests/collect-diagnostics.sh
```

**선택: systemd 부팅과 메모리 사용량 비교.** s6 부팅에서 한 번, 일반 systemd
부팅에서 한 번 실행하세요. 두 번 모두 GNOME에 로그인하고 같은 앱을 열어 둔
상태로 하세요.

```sh
sudo tests/memcompare.sh snap        # 부팅 후 5분이 될 때까지 기다립니다
```

실행할 때마다 `~/uinitconverter-mem/mem-<s6|systemd>-<날짜>.tsv`가 생깁니다. root는
측정만 하고 파일은 `sudo`를 실행한 사용자가 만들므로, 직접 지정하는 디렉터리(`snap DIR`,
아래의 `--dir`와 `hardencompare.sh snap DIR`)는 그 사용자가 만들거나 쓸 수 있는 곳이어야
합니다. 이전 버전이 `~/uinitconverter-mem`(또는 그 안에서 사용하는 디렉터리)을 root
소유로 남겼다면 이름 뒤에 `.root`를 붙이고(`~/uinitconverter-mem.root`) 사용자 소유의
복사본으로 대신합니다. 이때 메시지로 알려 주며, 사용자가 읽을 수 없어 다 복사하지 못했을 때도 알려
줍니다. 그 경우 이전 결과는 이름을 바꾼 디렉터리에 그대로 있습니다.

그 사용자가 쓸 수 없는 곳에는 root가 대신 쓰지만, `/srv/mem`처럼 root만 바꿀 수 있는
곳에만 씁니다. 경로의 모든 디렉터리와 링크가 root 소유이고 디렉터리에는 root만 쓸 수
있어야 합니다. 사용자를 위해 마운트한 드라이브(이동식 드라이브, FUSE, `/etc/fstab`의
`user`)나 SMB 공유는 표시되는 소유자를 믿을 수 없으므로 안 됩니다. `sudo` 없이 root로
실행할 때(`su -`)도 같습니다. 사용자의 홈이나 `/tmp`에 있는 디렉터리를 쓰려면 그 사용자
계정에서 `sudo`로 실행하세요(또는 `memtest.sh --owner USER`). 그다음 어느 부팅에서든:

```sh
tests/memcompare.sh compare ~/uinitconverter-mem/mem-systemd-*.tsv ~/uinitconverter-mem/mem-s6-*.tsv
```

시스템 전체 수치, 그룹별 메모리(init과 감독, 로그, 사용자
매니저, 나머지), 메모리 차이가 가장 큰 명령들을 보여 줍니다. root로 실행하면
PSS(공유 페이지를 쓰는 프로세스들에 나눠 계산한 값)를 비교하고, root가 아니면
개인 익명 메모리로 비교합니다.

**또는 부팅할 때마다 자동으로 측정하게 하세요.** 스냅샷 서비스를 한 번 설치합니다
(어느 부팅에서든):

```sh
sudo tests/memtest.sh install        # --wait 초(600), --max-diff MiB(50)
```

그다음에는 systemd 항목과 s6 항목으로 원하는 만큼 재부팅하기만 하면 됩니다.
부팅할 때마다 LUKS 암호를 입력하고 10분 동안 로그인하지 마세요. 서비스는 시작한
뒤 600초를 기다리고(암호 입력 화면에서 보낸 시간은 세지 않습니다), GDM 로그인
화면 상태에서 `~/uinitconverter-mem/memtest/`에 스냅샷을 만들고 그곳의
`report.txt`를 다시 씁니다.

```sh
tests/memtest.sh report              # 같은 보고서를 언제든
```

보고서에는 init별 스냅샷의 중앙값(각각 몇 번씩 부팅하면 잡음이 줄어듭니다),
스냅샷마다 한 줄, 가장 최근 한 쌍의 `memcompare.sh compare` 상세 내용이 있고,
s6 부팅의 "total - available"이 systemd 부팅보다 50 MiB 이하로 많으면
`Result: PASS`입니다(종료 코드 0, `FAIL`은 1, 두 init 모두 스냅샷이 생기기
전에는 `INCOMPLETE`로 2). 처음부터 다시 하려면 이전 `.tsv` 파일을 지우세요.
`sudo tests/memtest.sh run`은 수동으로 스냅샷을 만들고, `sudo tests/memtest.sh
uninstall`은 서비스를 제거합니다(스냅샷은 남습니다). 서비스 자신의 프로세스는
스냅샷에서 빠지며, 로그는 `/var/lib/uinitconverter-memtest/log`입니다. 서비스는 설치할 때
복사한 스크립트를 실행하므로, 스크립트를 업데이트한 뒤에는 `install`을 다시 실행하세요.
`tests/memtest-check.sh`는 스크립트 자체를 root 없이 검사합니다.

**또는 VM에서 벤치마크를 실행하세요.** 이 컴퓨터를 재부팅할 필요가 없습니다. 순정 systemd,
s6, Fedora의 저널·DNS 리졸버·버스를 쓰는 s6, Fedora의 initramfs를 쓰는 s6를 VM에서 부팅해
메모리와, 부팅과 종료에 걸리는 시간을 잽니다.

```sh
tests/vm-bench.sh ~/uinitconverter-vm prepare    # 디스크 이미지 네 개, 약 8분
tests/vm-bench.sh ~/uinitconverter-vm memory 6   # 각각 6번 부팅, VM 세 대씩(각 3 GiB), 약 60분
tests/vm-bench.sh ~/uinitconverter-vm boot 10    # 각각 10번 부팅과 종료, VM 한 대, 약 20분
tests/vm-bench.sh ~/uinitconverter-vm report     # 결과를 다시
```

`tests/gnome-vm.sh`의 VM과 `tests/vm-s6-boot.sh`와 같은 RPM 디렉터리를 씁니다. 이미지와
결과는 `DIR/bench`에 있습니다. 비교할 이미지는 한 번에 준비하세요. 그러면 내려받은 데이터가 모두 같아집니다.
6시간 안에 재세요. 그래도 GNOME 소프트웨어의 메모리가 다르면 `report`가 경고합니다. 최근 결과는 ["벤치마크"](docs/etc.md#벤치마크)에 있습니다.

**선택: 서비스 강화 설정 비교.** systemd 유닛의 샌드박스 설정
(`NoNewPrivileges=`, `ProtectSystem=`, `CapabilityBoundingSet=`,
`SystemCallFilter=` 등)이 s6 부팅에서도 똑같이 적용되는지, 실행 중인 각
서비스의 주 프로세스를 `/proc`에서 읽어 비교합니다. 부팅마다 한 번, 서비스들이
시작된 뒤에 실행하세요.

```sh
sudo tests/hardencompare.sh snap     # ~/uinitconverter-mem/harden/harden-<init>-<날짜>.tsv
tests/hardencompare.sh report        # 각 init의 최신 스냅샷끼리 비교
```

`system.slice`의 서비스와 루트 cgroup에서 실행되는 프로그램(유닛이 아닌 s6 서비스, 프로그램
이름으로 표시)을 읽습니다. 두 부팅 모두에서 실행 중인 서비스마다 다른 설정을 한 줄씩 보여 줍니다.
`WEAKER`는 s6 쪽이 덜 제한된다는 뜻입니다(no_new_privs 꺼짐, seccomp 약해짐,
capability 추가, 전용 대신 호스트 네임스페이스, 읽기 전용이던 마운트가 읽기-쓰기,
사용자 대신 root, unconfined SELinux 도메인, cgroup BPF 프로그램 없음). 그 밖의
차이는 `DIFF`입니다. 하나라도 `WEAKER`면 종료 코드 1, 없으면 0, 한쪽 스냅샷이
없으면 2입니다. 두 파일을 직접 고르려면 `tests/hardencompare.sh compare
SYSTEMD.tsv S6.tsv`를 쓰세요. seccomp 필터가 허용하는 시스템 콜은 `/proc`에
나오지 않아서 `SystemCallFilter=`, `RestrictAddressFamilies=`,
`MemoryDenyWriteExecute=` 같은 설정은 필터 개수로만 비교됩니다. s6 쪽 필터가 적으면
`CHECK`로 표시하며 종료 코드에는 영향을 주지 않습니다. 설계상 개수가 다른 경우도 있습니다:
`SystemCallArchitectures=` 없는 `SystemCallFilter=`는 s6에서 필터 1개, systemd에서 3개입니다.
`tests/hardencompare-check.sh`는 스크립트 자체를 root 없이 검사합니다.

## s6 부팅이 실패할 때

1. **Ctrl+Alt+F9**를 누르세요. 나머지 부팅이 실패해도 그곳에서는 복구용 로그인
   프롬프트가 실행됩니다. root로 로그인한 뒤:
   ```sh
   tail -50 /run/uncaught-logs/current      # s6와 서비스가 출력한 내용
   s6-rc -a list                            # 실행 중인 것
   ```
2. 최신 s6 데이터베이스가 문제라면, 재부팅해서 GRUB의 s6 항목에서 **e**를 누르고
   `linux` 줄에 다음 중 하나를 추가하세요.
   - `uinitconverter.db=previous`는 마지막 것 이전에 설치된 데이터베이스로 부팅합니다.
3. 벗어나려면 재부팅해서 일반 Fedora 항목을 고르세요. journald가 실행됐었다면 실패한
   s6 부팅의 로그를 `journalctl -b -1`로 볼 수 있습니다. uinitconverter 자신의 메시지(데몬,
   그리고 PAM 세션이나 exec 실패 같은 러너의 오류)도 그곳에 남습니다:
   `journalctl -b -1 -t initconvertd -t uinitconverter`.
4. 로그인할 수 있는 부팅에서 `sudo tests/collect-diagnostics.sh`를 실행하고 압축 파일을
   보내 주세요. 복구 콘솔만 쓸 수 있다면 `/run/uncaught-logs/current`를 보내 주세요.

VM 스냅샷으로 되돌리면 모든 변경이 사라집니다.

## 새 버전으로 업데이트하기

```sh
cd useless-init-converter
git pull
packages/build-rpms.sh
for b in standalone/*/build-rpm.sh; do "$b"; done
sudo dnf upgrade ~/rpmbuild-uinitconverter/rpms/*.rpm ~/rpmbuild-uinitconverter-standalone/rpms/*.rpm
sudo initconvert init --yes
```

(GitHub 릴리스에서는 다음 릴리스의 파일을 받아 `sudo dnf upgrade ./*.rpm` 다음 `sudo initconvert init --yes`.)

프로젝트 이름이 바뀌기 전의 설치(sdcompat 패키지, `/etc/sdcompat`)는 이렇게 업데이트할 수
없습니다. [packages/README.md](packages/README.md#sdcompat에서-이전하기)의 "sdcompat에서
이전하기"대로 제거한 뒤 uinitconverter를 새로 설치하세요. 예전 클론은 `git pull`로 계속 쓸 수
있고(GitHub이 예전 저장소 이름을 새 이름으로 연결해 줍니다), 디렉터리 이름만 예전 그대로입니다.

`initconvert init`을 다시 실행해도 안전합니다. `/etc/uinitconverter` 설정과 지난 실행의 선택은
그대로 두고, 데이터베이스, s6-linux-init 트리, 부팅 항목을 다시 만들며, 바꾸는 파일은
백업합니다. `/etc/uinitconverter/s6`의 s6 서비스는 패키지 소유입니다. dnf는 수정되지 않은 파일을
새 버전으로 바꾸고, 수정된 파일은 그대로 두며 새 버전을 옆에 `파일.rpmnew`로 남기므로 직접
병합하세요. s6로 부팅한 상태에서 실행하면 init이 initconvertd를 재시작해서 재부팅 없이 새
바이너리가 동작합니다(initconvert-fdstore와 journal-relay는 다음 부팅까지 이전 바이너리를
씁니다). SELinux 정책 모듈도 다시 불러옵니다. 불러와졌는지 확인하세요.

```sh
sudo semodule -l | grep -x uinitconverter
```

업데이트에서 `dist/skarnet.versions`나 `dist/rpm/`이 바뀌었다면 먼저 s6 패키지를 다시 빌드해
설치하세요(2단계). 이 작업은 **일반 systemd 부팅**에서 하세요. 그러면 새 s6, s6-rc 프로그램이
이전 버전이 시작한 s6 트리에 영향을 주지 않고, 다음 s6 부팅에서 새 s6-rc로 데이터베이스를
컴파일합니다.

## s6 부팅을 기본값으로 설정하기

s6 부팅이 정상적으로 동작하면(위의 확인 항목을 통과하고, 가능하면 enforcing으로) 그 항목을 기본값으로
만드세요(init은 다른 선택을 유지합니다).

```sh
sudo initconvert init --selinux=enforcing --default-s6
```

확인:

| 항목 | 명령 | 기대 결과 |
|---|---|---|
| 기본값 | `sudo grubby --info=DEFAULT \| grep title` | `title="Fedora (s6 + uinitconverter) <커널>"` |
| 선택이 유지됨 | `cat /etc/uinitconverter/boot-default` | `s6` |
| 부팅됨 | 메뉴를 조작하지 않고 재부팅, `cat /proc/1/comm` | `s6-svscan` |
| 커널 업데이트 후 | `sudo dnf upgrade kernel*`, 그다음 첫 줄을 다시 | 새 커널의 s6 항목 |

systemd 항목으로 한 번만 부팅하려면 GRUB이 시작할 때 Shift를 누르고 있거나 Esc를 눌러 고르세요.
systemd를 다시 기본값으로 하려면 `sudo initconvert init --default-systemd`를 실행하세요.

## 일상 사용

s6 항목이 기본값이 되면 일주일쯤 평소 시스템으로 쓰세요. 위의 항목은 한 번의 부팅을 확인하고, 이
목록은 며칠에 걸쳐서만 드러나는 것을 확인합니다: 패키지 업데이트, 절전, 로그아웃, 긴 가동 시간.
하루를 마칠 때의 확인은 매일, 각 사건 항목은 그 일이 처음 몇 번 일어날 때 하세요. 날마다 날짜,
`uptime -p`, 한 항목, 예상과 다른 점을 적어 두세요.

**문제가 생기면 재부팅하기 전에 수집하세요:** `sudo tests/collect-diagnostics.sh`. initconvertd와
리로드의 메시지는 `/run/uncaught-logs/current`에 있고, 재부팅하면 지워집니다.

하루를 마칠 때:

```sh
systemctl is-system-running; systemctl --failed --no-legend; systemctl --user --failed --no-legend
sudo ausearch -m AVC -ts today | audit2allow
sudo grep -h -E 'fatal|failed|abnormally' /run/uncaught-logs/current | tail -20
ps -eo rss=,comm= | awk '/initconvert/ {n++; s+=$1} $2 == "initconvertd" {d=$1} END {print n " processes, " s " KiB in all, initconvertd " d " KiB"}'
```

기대 결과: `running`이고 실패한 유닛 없음; 거부(denial) 없음; catch-all 로그에는 아래 알려진 문제의
줄만 있고, 리로드 뒤에 `s6-supervise ...: fatal: unable to chdir` 줄이 없음; initconvertd의 메모리가
날마다 비슷하고, 전체는 프로세스 수에 비례함(실행 중인 서비스마다 runner 하나; 둘 다 적어 두세요).

| 사건 | 할 일 | 기대 결과 |
|---|---|---|
| 패키지 업데이트 | `sudo dnf upgrade`, 그다음 `sudo grep -h -E 'not applied to the running system\|stopped by the update\|installing the set failed' /run/uncaught-logs/current` | `stopped by the update` 줄 없음(0.5.1부터 기록됨; 6단계의 chronyd처럼 패키지 업데이트 자체가 재시작하는 서비스는 해당하지 않음). `not applied to the running system`: 알려진 문제 1(업데이트는 다음 부팅을 기다림; 곧 재부팅하세요). `installing the set failed`: 알려진 문제 2; 횟수를 세세요. `stopped by the update` 줄은 버그입니다: 압축 파일을 보내 주세요 |
| 절전 | `systemctl suspend`(또는 덮개를 닫기), 깨우고 잠금 해제; 그다음 `systemctl is-system-running; nmcli -t -f STATE general; loginctl` | 잠금이 풀림; `running`; 몇 초 안에 `connected`; 세션이 그대로 있음. 0.6.0까지는 절전할 때마다 `systemd-suspend.service`가 실패로 남아 `degraded`가 나옵니다. 해가 없고 `sudo systemctl reset-failed systemd-suspend.service`로 지웁니다 |
| 로그아웃 후 다시 로그인 | GNOME에서 로그아웃하고 다시 로그인; 1분 뒤 `loginctl list-sessions`와 `findmnt -n /run/user/$UID \| wc -l` | 이전 세션이 사라짐(`closing`으로 남은 것 없음); `1` |
| 다른 사용자 | GNOME 메뉴에서 두 번째 사용자로 로그인, 로그아웃, 그다음 원래 사용자로 | 두 세션 모두 동작; 두 번째 세션은 로그아웃할 때 끝남 |
| USB 메모리 | 꽂기; GNOME 파일에 보임; 거기서 꺼내기 | `/run/media/$USER/` 아래에 마운트됨; 오류 없이 꺼내짐 |
| 네트워크 변경 | 다른 Wi-Fi 네트워크, 또는 Wi-Fi 끄고 켜기; `ping -c 3 fedoraproject.org` | 응답 |
| 재부팅과 전원 끄기 | GNOME 메뉴에서 | 각각 몇 초; 그 뒤 6단계의 "이전 종료" 항목을 만족 |
| 하루 가동 | `systemctl list-timers` | 지금까지 돌 차례였던 타이머(`dnf-makecache`, `logrotate`)의 `LAST`가 채워져 있음 |
| 커널 업데이트 | [s6 부팅을 기본값으로 설정하기](#s6-부팅을-기본값으로-설정하기)와 같이 | 새 커널이 s6로 부팅됨 |

알려진 문제: 실행 중인 서비스를 재시작하게 될 리로드는 다음 부팅까지 보류되고, 그때까지 새
데이터베이스에만 있는 유닛은 시작할 수 없습니다. s6 2.15.1.1의 `s6-ftrigrd`는 리로드 중에 s6-svscan이 supervisor를 다시
시작하면 크래시할 수 있고, 0.5.3까지는 가끔 그랬습니다. 보통은 gen이 서비스를 다시 연결하고 새 서비스의
로거 파이프를 만든 뒤 재시도하며, 크래시의 비용은 로그 한 줄과 코어 파일입니다. 마지막 서비스 디렉터리에서
크래시하면 s6-rc-update가 세션을 포함한 모든 서비스를 끝냅니다(VM에서 한 번 관찰; work_history part 311).
이제 리로드는 꺼져 있는 서비스의 supervisor를 먼저 치우므로 다시 시작될 것이 없습니다. 0.5.0 릴리스 노트는 그 때문에 실행 중인 서비스 몇 개가 멈추거나 재시작될 수
있다고 하지만, 틀렸습니다(CHANGELOG: 0.5.1). hostnamed와 localed 같은 주문형 D-Bus 서비스는
유휴 상태에서 스스로 종료하고, 관찰된 것은 그것입니다. 크래시가 실제 머신에서 얼마나 자주 일어나는지가
이 일주일 동안 알아낼 것입니다.

## systemd 없이 부팅하기

`--boot-only-s6=yes`는 s6 항목에 uinitconverter의 initramfs를 줍니다. s6-svscan이 그 PID 1이고 mdevd가
드라이버를 로드하므로, initramfs에서도 systemd가 실행되지 않습니다. LUKS 루트는 암호를 입력해
열어야 합니다.

먼저 머신을 변경하지 않고 QEMU에서 테스트하세요(mdevd가 설치되어 있거나, `mdevd`와
`mdevd-coldplug`가 있는 디렉터리를 `MDEVD_BIN=DIR`로 주어야 합니다. root는 필요 없습니다):

```sh
tests/initramfs.sh /tmp/sdc-initramfs
```

btrfs 루트를 `subvol=root`에 둔 LUKS2 디스크를 만들고, 실행 중인 커널을 s6 initramfs로 부팅해
시리얼 콘솔에서 암호를 입력합니다. 기대 결과: `passed: 20  failed: 0`(테스트 디스크, 암호 입력, udev 링크
없는 `root=/dev/disk/by-uuid/…`, mdevd가 드라이버를 로드해야 하는 NVMe 디스크, 잘못된 암호 세 번 입력 뒤 복구 셸과 재시도, `rd.break`, 디스크
없음. 이어서 암호화하지 않은 루트: 파티션의 ext4, xfs, btrfs, `root=/dev/...`, NVMe, `dm_crypt` 미적재. 이어서
cryptsetup 없이 만든 이미지: 그런 루트 부팅, `rd.luks.uuid=`일 때 이유를 알려 주는 복구 셸. 그리고 암호화 볼륨이
지정되어 있으면 cryptsetup 없는 빌드 거부). 이 부팅은 대역 init에서 끝나므로, 그런 루트의 전체 s6 부팅을 시험하는 것은 아닙니다.

그다음 머신에서:

```sh
sudo initconvert init --boot-only-s6=yes
```

| 항목 | 명령 | 기대 결과 |
|---|---|---|
| 이미지 | `ls -l /boot/initramfs-*-s6.img` | 설치된 커널마다 하나, 방금 만들어짐 |
| 항목이 그것을 씀 | `sudo sh -c 'grep ^initrd /boot/loader/entries/*~uinitconverter.conf'` | `initramfs-<커널>-s6.img`. systemd 항목은 `initramfs-<커널>.img` 그대로 |
| 암호 입력 | s6 항목으로 부팅 | 일반 `Enter passphrase for /dev/nvme…:` 프롬프트, 입력 뒤 부팅이 계속됨 |
| systemd가 실행되지 않음 | `sudo dmesg \| grep -E 'Run /init\|systemd\[1\]\|running in initrd'` | `Run /init as init process`만 나옴 |
| PID 1 | `cat /proc/1/comm` | `s6-svscan` |
| LUKS 매핑의 링크 | `ls -l /dev/disk/by-uuid/ \| grep dm-`와 `udevadm info /dev/dm-0 \| grep -E 'DM_NAME\|ID_FS_TYPE'` | 루트 파일 시스템의 UUID가 `../../dm-0`을 가리킴. `DM_NAME=luks-…`, `ID_FS_TYPE=btrfs` |
| 마운트 | `findmnt -n /; findmnt -n /home` | 둘 다 전처럼 LUKS 매핑에서 |
| 복구(선택) | 잘못된 암호를 세 번 입력 | `initramfs: rescue shell …`. `exit`하면 다시 요청 |
| 커널 업데이트 | `sudo dnf upgrade kernel*` 뒤 처음 두 줄 | 새 커널에 `-s6.img`가 있고 그 s6 항목이 그것을 씀 |

암호 프롬프트가 나오지 않거나 디스크를 찾지 못하면 콘솔에 복구 셸이 열립니다. `dmesg`, `ls /dev`,
`cat /proc/cmdline`으로 무엇이 없는지 보세요(결과를 보내 주세요). Fedora의 initramfs로 한 번만
부팅하려면 s6 항목에서 `e`를 눌러 `initramfs-<커널>-s6.img`를 `initramfs-<커널>.img`로 바꾸세요.
완전히 되돌리려면 `sudo initconvert init --boot-only-s6=no`를 실행하세요.

## 제거하기

일반 Fedora 항목으로 부팅한 뒤:

```sh
sudo initconvert init --uninstall
sudo dnf remove uinitconverter uinitconverter-gen uinitconverter-runner uinitconverter-timers uinitconverter-devices uinitconverterd \
    uinitconverter-fdstore uinitconverter-journal-relay uinitconverter-linkwatch
sudo dnf remove skalibs execline s6 s6-rc s6-linux-init s6-frontend mdevd \
    s6-dns s6-networking skalibs-devel execline-devel s6-devel s6-rc-devel \
    s6-linux-init-devel s6-dns-devel s6-networking-devel
```

`/etc/uinitconverter`, `/var/lib/uinitconverter`, 활성화한 유닛은 남습니다. systemd 부팅에서는 아무
영향이 없습니다.

## 문제 보고하기

다음을 함께 보내 주세요.
1. 커밋 해시(`git log -1 --oneline`)
2. 단계와 실패한 정확한 명령
3. 기대한 결과와 실제로 일어난 일
4. `tests/collect-diagnostics.sh`가 만든 진단 압축 파일(3단계:
   `tests/collect-diagnostics.sh ~/sdc`, 6단계: `sudo tests/collect-diagnostics.sh`).
   보내기 전에 내용을 확인하세요(`tar -tzf 파일`). 테스트 머신의 로그, 유닛 이름, 부팅
   설정이 들어 있습니다.
