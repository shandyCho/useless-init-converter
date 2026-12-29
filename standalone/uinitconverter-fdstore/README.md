# uinitconverter-fdstore

[English](README-us.md) | **한국어**

서비스의 파일 디스크립터를 보관하는 작은 서버입니다. systemd의 `FDSTORE=1`과
`FileDescriptorStoreMax=`처럼, 서비스가 맡긴 fd와 소켓 활성화 서비스의 리스닝
소켓을 자체 프로세스에 보관했다가, 서비스나 서비스 관리자가 다시 시작한 뒤
돌려줍니다.

uinitconverter 프로젝트에서 분리한 독립 도구입니다. 설정 파일도 유닛 파일도 읽지
않으며, 다른 uinitconverter 구성 요소 없이 빌드·설치·실행됩니다. 의존성은 libc와 rustix입니다.

## 빌드

```sh
cargo build --release
cargo test
```

## 설치

```sh
sudo install -Dm0755 target/release/initconvert-fdstore /usr/libexec/uinitconverter/initconvert-fdstore
```

RPM: `./build-rpm.sh [OUTDIR]`가 `uinitconverter-fdstore.spec`을 `~/rpmbuild-uinitconverter-standalone/rpms`에
빌드합니다(sudo 불필요. 빌드할 때마다 릴리스 번호가 갱신되어 `sudo dnf upgrade`로
업그레이드할 수 있습니다). 설치는 `sudo dnf install ~/rpmbuild-uinitconverter-standalone/rpms/uinitconverter-fdstore-*.rpm`입니다. `./build-rpm.sh --srpm`은
다른 곳에서 다시 빌드할(`rpmbuild --rebuild`, mock) 소스 RPM만 만듭니다. `OUTDIR`은 상위 디렉터리까지
자신과 root만 쓸 수 있는 디렉터리여야 합니다(`/tmp` 아래는 안 됩니다). cargo가 그 모든 디렉터리에서 설정을
읽기 때문입니다.

## 실행

```sh
initconvert-fdstore [--socket PATH] [--ready-fd N] [--user NAME]
```

- `--socket PATH`: 수신 대기할 소켓(기본값 `/run/uinitconverter/fdstore`).
- `--ready-fd N`: 소켓을 연 뒤 fd N에 줄바꿈을 씁니다(s6의 준비 완료 알림).
- `--user NAME`: root로 시작했을 때, 소켓을 바인드한 뒤 실행할 사용자(`root`이면 그대로 root).
  기본값은 RPM이 만드는(`sysusers.conf`) `uinitconverter-fdstore`이고, 그 사용자가 없으면 그렇다고
  알리고 root로 계속 실행합니다.

root만(root로 시작하지 않았으면 서버를 실행한 사용자도) 사용할 수 있고, SELinux에서는 서버와 같은 도메인의
상대만 사용할 수 있습니다(uinitconverter에서는 유일한 클라이언트인 initconvertd와 러너의 도메인
`init_t`. 제한된 root 데몬 상당수가 `init_t`의 소켓에 연결할 수 있기 때문입니다).
uinitconverter와 함께 쓸 때는
`/etc/uinitconverter/s6/uinitconverter-fdstore` s6 서비스가 이것을 실행합니다. `initconvert init`이
이 서버나 같은 규약의 다른 서버를 확인합니다.

## 규약

[fd 저장소 규약 버전 1](../../docs/fdstore-protocol.md)을 구현합니다. 다른 서버를 만들어 이 도구 대신 쓸
수도 있습니다. 이 서버는 요청마다 스레드를 따로 쓰고, 한 키에서 최대 16개의 요청이 기다릴 수 있습니다.

## 라이선스

`LGPL-2.1-or-later`([LICENSE](LICENSE)). RPM의 `THIRD-PARTY-LICENSES`에 프로그램에 들어가는 Rust
크레이트의 라이선스가 있습니다.
