# uinitconverter-journal-relay

[English](README-us.md) | **한국어**

systemd-journald 없이 운영하는 시스템을 위한 도구입니다. journald의 클라이언트
소켓(`/run/systemd/journal/socket`의 native 프로토콜과 `stdout` 스트림)을 열고,
받은 메시지를 syslog(`/dev/log`, 보통 rsyslog)로 전달합니다. dbus-broker-launch처럼
이 소켓이 없으면 시작하지 않는 프로그램이 있어서 필요합니다.

uinitconverter 프로젝트에서 분리한 독립 도구입니다. 다른 uinitconverter 구성 요소 없이
빌드·설치·실행됩니다. 의존성은 libc와 rustix, 그리고 실행할 때 `/dev/log`를 여는 syslog
데몬(rsyslog 등)입니다.

## 빌드

```sh
cargo build --release
cargo test
```

## 설치

```sh
sudo install -Dm0755 target/release/initconvert-journal-relay /usr/libexec/uinitconverter/initconvert-journal-relay
```

RPM: `./build-rpm.sh [OUTDIR]`가 `uinitconverter-journal-relay.spec`을 `~/rpmbuild-uinitconverter-standalone/rpms`에
빌드합니다(sudo 불필요. 빌드할 때마다 릴리스 번호가 갱신되어 `sudo dnf upgrade`로
업그레이드할 수 있습니다). 설치는 `sudo dnf install ~/rpmbuild-uinitconverter-standalone/rpms/uinitconverter-journal-relay-*.rpm`입니다. `./build-rpm.sh --srpm`은
다른 곳에서 다시 빌드할(`rpmbuild --rebuild`, mock) 소스 RPM만 만듭니다. `OUTDIR`은 상위 디렉터리까지
자신과 root만 쓸 수 있는 디렉터리여야 합니다(`/tmp` 아래는 안 됩니다). cargo가 그 모든 디렉터리에서 설정을
읽기 때문입니다.

## 실행

```sh
initconvert-journal-relay [--dir DIR] [--syslog PATH] [--ready-fd N] [--user NAME]
```

- `--dir DIR`: journald 소켓을 만들 곳(기본값 `/run/systemd/journal`).
- `--syslog PATH`: 전달할 syslog 소켓(기본값 `/dev/log`).
- `--ready-fd N`: 소켓을 연 뒤 fd N에 줄바꿈을 씁니다(s6의 준비 완료 알림).
- `--user NAME`: root로 시작했을 때, 소켓을 바인드한 뒤 실행할 사용자(`root`이면 그대로 root).
  기본값은 RPM이 만드는(`sysusers.conf`) `uinitconverter-relay`이고, 그 사용자가 없으면 그렇다고
  알리고 root로 계속 실행합니다.

`LISTEN_FDS=2`와 자신의 PID가 든 `LISTEN_PID`로 시작하면(systemd가 소켓을 넘기는 방식) 직접 바인드하지
않고 fd 3과 4의 데이터그램 소켓과 스트림 소켓을 씁니다. 시작하는 쪽이 복사본을 가지고 있으면, 릴레이를 다시
시작해도 native 소켓에 연결한 프로그램은 연결을 유지합니다. 소켓은 0600으로 바인드하세요. 릴레이가 옵션을 설정한 뒤
모두에게 엽니다(0666).

journald가 실행 중인 시스템에서는 실행하지 마세요(같은 소켓을 씁니다). uinitconverter를
`JOURNAL=no`로 설치하면 `journal-relay` s6 서비스가 이것을 실행하며, 이때는 꼭
설치되어 있어야 합니다(`initconvert init --journal=no`가 확인합니다).

소켓에는 모든 사용자가 쓸 수 있으므로 root가 아닌 사용자마다 몫이 있습니다. 스트림 4096개
가운데 1024개, 30초에 메시지 5000개입니다. 릴레이는 받지 않은 메시지의 수와, syslog에
자리가 없어서 잃은 메시지의 수를 로그에 남깁니다.

MESSAGE, PRIORITY, SYSLOG_FACILITY, SYSLOG_IDENTIFIER, SYSLOG_PID만 전달하고 나머지
필드는 버립니다. syslog가 없거나 처리 속도가 따라가지 못하면 메시지를 버립니다. 클라이언트를
차단하지 않기 위해서입니다.

native 소켓으로 보낸 파일 디스크립터는 커널이 거부하고(`SO_PASSRIGHTS`, Linux 6.16 이상), 보낸 쪽은
오류(`EPERM`)를 받습니다. 그래서 데이터그램 하나에 담기지 않는 큰 항목은 받지 않습니다. journald의
클라이언트는 이런 항목을 memfd로 보내기 때문이며, 그 항목만 버리고 계속 동작합니다. 한도는 보내는 쪽의 송신
버퍼 크기입니다. 기본값으로는 약 200 KB이고, 이 크기를 늘리는 libsystemd에서는 더 큽니다. 릴레이는
데이터그램의 처음 256 KB만 읽으므로, 데이터그램 하나로 온 더 큰 항목도 사라질 수 있고 이때는 보낸 쪽이
오류를 받지 않습니다. 전달하는 메시지는 어느 경우든 16 KB에서, 보낸 프로그램의 이름은 128자에서 자릅니다.

이전 커널에서는 커널이 파일 디스크립터를 거부할 수 없다고 로그에 남기고 이런 항목도 받습니다. 이때는 로컬
사용자 누구나 읽거나 닫을 때 멈추는 파일 디스크립터(예: 자신의 FUSE 마운트에 있는 파일)를 보내 native
소켓을, 따라서 이 소켓을 쓰는 모든 프로그램의 로그를 멈출 수 있습니다.
