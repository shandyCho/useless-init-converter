# fd 저장소 규약, 버전 1

[English](fdstore-protocol-us.md) | **한국어**

fd 저장소는 systemd의 PID 1처럼 서비스의 파일 디스크립터를 보관하는 프로그램입니다. 서비스가
`FDSTORE=1`로 보낸 것, 소켓 활성화 서비스의 리스닝 소켓, `systemd-run --pipe`의 표준 입출력을
보관합니다. uinitconverter는 저장소가 꼭 필요하지만 이 규약으로만 사용하므로, 누구나 직접 만들어 쓸 수
있습니다. 기본 서버는 [initconvert-fdstore](../standalone/uinitconverter-fdstore/README.md)입니다.

"해야 합니다"는 uinitconverter가 의존하는 동작이고, "하는 것이 좋습니다"는 권장 사항입니다.

## 시작 방법

    PROGRAM --socket PATH --ready-fd N

- root로 시작하고 포그라운드에 머뭅니다(s6가 감독합니다). 소켓을 바인드한 뒤에는 root 권한을 버려도
  됩니다. 메시지는 stderr로 보냅니다.
- `PATH`(`/run/uinitconverter/fdstore`)에서 모드 0600인 `AF_UNIX` `SOCK_SEQPACKET` 소켓으로 요청을
  받아야 합니다. 디렉터리는 이미 있습니다. 이전에 남은 소켓이 있으면 바꿔야 합니다.
- 요청을 받을 준비가 되면 디스크립터 `N`에 줄바꿈 하나를 쓰고 닫아야 합니다. 서비스들이 이 신호를
  기다립니다.
- 끝날 때까지 디스크립터를 보관합니다. 디스크에는 아무것도 쓰지 않으므로 서버가 끝나면 사라집니다.
- 열 수 있는 파일 수의 소프트 한도를 하드 한도까지 올리는 것이 좋습니다. journald만 해도 4224개까지
  맡길 수 있습니다.

## 메시지

연결 하나에 요청 하나와 그 답이 오갑니다. 메시지는 최대 8192바이트이고, 필드는 NUL 바이트(`\0`)로
나누며, 디스크립터는 최대 하나를 실어 보냅니다(`SCM_RIGHTS`).

| 요청 | 답 |
|---|---|
| `PUT\0<키>\0<이름>\0<최대>` + 디스크립터 | `OK` 또는 `ERR <이유>` |
| `GET\0<키>` | 하나마다 `FD\0<이름>` + 디스크립터, 마지막에 `END` |
| `DEL\0<키>` 또는 `DEL\0<키>\0<이름>` | `OK` |
| 그 밖의 요청 | `ERR <이유>` |

클라이언트는 `OK`, `ERR no fd`, 그 밖의 오류만 구별하고, 이유는 로그에 남깁니다.
`initconvert-fdstore`는 `ERR fd store full`, `ERR fd store busy`, `ERR bad request`를 씁니다.

키는 유닛 이름(`foo.service`), `<유닛>#sockets`, `<유닛>#stdio` 중 하나입니다.
`journal-relay#sockets`는 유닛이 아니라 s6 서비스 `journal-relay`의 키입니다. 아래의 `#` 규칙 두
가지를 빼면 그냥 글자로 다루면 됩니다.

**PUT**은 디스크립터를 그 키의 맨 뒤에 저장합니다.
- 디스크립터 없이 오면 아무것도 저장하지 않고 `ERR no fd`로, 그 키의 요청을 지금 받을 수 없으면 다른
  오류로 답해야 합니다. 클라이언트는 먼저 이렇게 물어보고, `ERR no fd`를 받은 뒤에만 디스크립터를 보냅니다.
- `<최대>`는 그 키가 가질 수 있는 디스크립터 수(십진수)입니다. 이미 그만큼 있으면 오류로 답해야 합니다.
  클라이언트가 매번 보내므로 서버는 설정이나 유닛 파일을 읽을 필요가 없습니다.
- 이름이 같은 것이 여러 개 있을 수 있습니다.
- 같은 열린 파일(`kcmp()`의 `KCMP_FILE`)은 키마다 한 번만 보관하고 `OK`로 답해야 합니다. `#stdio` 키는
  예외입니다. 소켓 하나가 stdin이면서 stdout일 수 있기 때문입니다.
- 개수를 세기 전에, 그 키에서 상대가 끊은(`POLLHUP` 또는 `POLLERR`) 디스크립터를 버려야 합니다. `#`이
  있는 키는 예외입니다. journald는 스트림을 지우지 않으므로 그대로 두면 키가 가득 찹니다. 일반 파일의
  `poll()`은 FUSE 서버를 기다릴 수 있으므로 소켓이나 파이프 같은 것만 확인하세요.

**GET**은 그 키의 디스크립터를 저장한 순서대로 모두 보내고, 계속 보관합니다. 모르는 키에는 `END`만
보냅니다.

**DEL**은 그 키의 디스크립터 전부나 그 이름의 디스크립터를 버립니다. 모두 닫은 뒤에 답해야 합니다.
클라이언트가 답을 받고 같은 주소를 다시 바인드하기 때문입니다. 모르는 키나 이름에도 `OK`로 답합니다.

## 서버가 견뎌야 하는 상황

- **클라이언트가 사라져도 요청을 처리해야 합니다.** initconvertd는 `DEL`을 보내고 답을 기다리지 않을 수
  있습니다. 어떤 요청의 답을 받은 뒤 보낸 요청은 앞의 요청이 끝난 상태를 보아야 합니다.
- **끝나지 않는 `close()`가 다른 요청을 막으면 안 됩니다.** 무엇을 맡길지는 서비스가 정합니다.
  `SO_LINGER`가 걸린 소켓이나, 응답하지 않는 FUSE 마운트의 파일일 수도 있습니다. 그동안에도 다른 키의
  요청을 바로 처리해야 하고, 같은 키도 마찬가지입니다. 지울 때는 먼저 목록에서 빼고 그다음에 닫습니다.
- **키 하나가 서버의 자원을 다 쓰면 안 됩니다.** 한 키에서 기다리는 요청은 최대 32개이고
  (`initconvert-fdstore`는 16개), 넘으면 바로 오류로 답합니다. 키 전체의 `DEL`(서비스 중지이므로 항상
  처리)과 디스크립터가 딸려 온 `PUT`은 예외입니다.
- **연결만 하고 아무것도 보내지 않는 클라이언트가 다른 요청을 막으면 안 됩니다.**

클라이언트는 답을 최대 5초 기다립니다.

## 사용할 수 있는 상대

연결할 수 있으면 모든 서비스의 디스크립터를 가져갈 수 있습니다. 서버는 root의 요청만 받아야 합니다
(`SO_PEERCRED`). root로 시작하지 않았으면(테스트) 서버를 시작한 사용자도 됩니다. SELinux에서는 자기
도메인의 상대만 받는 것이 좋습니다(`SO_PEERSEC`을 `/proc/self/attr/current`와 비교). 정책이 제한된 root
데몬 상당수의 연결을 허용하기 때문입니다. 클라이언트인 initconvertd와 러너는 `init_t`에서 실행됩니다.

## 서버 검사

```sh
UINITCONVERTER_FDSTORE_BIN=/path/to/server \
    cargo test -p uinitconverter-base --test fdstore_server -- --nocapture
```

위와 같은 방법으로 서버를 일반 사용자로 시작하고, 규칙마다 PASS나 FAIL을 출력합니다. 사용할 수 있는 상대는
소켓의 모드만 확인합니다. 샌드박스 스위트 전체를 그 서버로 실행하려면 [TESTING.md](../TESTING.md)의
`SANDBOX_FDSTORE_BIN`을 보세요.

## 사용

서버는 `/usr/libexec/uinitconverter/initconvert-fdstore`에 있는 프로그램입니다. `uinitconverter` 패키지는
기본 서버를 권장만 하므로, 그 자리에 직접 만든 서버를 둘 수 있습니다.

```sh
sudo dnf remove uinitconverter-fdstore
sudo install -m 0755 my-fdstore /usr/libexec/uinitconverter/initconvert-fdstore
sudo restorecon /usr/libexec/uinitconverter/initconvert-fdstore
sudo initconvert init
```

`initconvert init`은 그 프로그램을 임시 소켓으로 시작해 `PUT`, `GET`, `DEL`을 시험합니다. 서버가 없거나
제대로 동작하지 않으면 무엇을 설치할지 알려 주고, 아무것도 바꾸기 전에 끝납니다. 기본 동작만 시험하므로
나머지 규칙은 위의 검사로 확인하세요.

- 서버를 바꾼 뒤에는 재부팅하세요. 보관하던 디스크립터는 다른 서버로 넘어가지 않습니다.
- 릴리스의 RPM으로 업데이트할 때는 `uinitconverter-fdstore-*.rpm`을 빼세요. 직접 만든 프로그램을 덮어씁니다.
  직접 RPM을 만든다면 같은 경로에 설치하고 `Conflicts: uinitconverter-fdstore`를 넣는 것이 좋습니다.
- init 뒤에 프로그램을 지워도 s6 부팅은 되지만, 소켓과 디스크립터를 보관할 곳이 없습니다. 요청 시 시작하는
  서비스가 부팅 때 시작되고 `systemd-run --pipe`는 실패합니다.

## 버전

이전 버전용 서버가 더는 동작하지 않게 되면 버전을 올립니다. 그때부터 `initconvert init`은 그런 서버를
거부합니다.
