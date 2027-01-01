# 코드 지도

[English](README-us.md)

Rust 소스의 함수와 타입이 저마다 무슨 일을 하는지 적은 설명과, 그것으로 표를 만드는 스크립트다. 표에는 함수가 부르는 함수, 불리는 곳, 타입끼리의 포함 관계가 나온다. 코드 구조 문서의 목록을 이 표로 만든다. 테스트 코드는 뺀다.

```sh
docs/code-map/render.py --check      # 설명과 소스를 비교한다
docs/code-map/render.py OUTDIR       # 탭마다 마크다운 파일 하나를 쓴다
```

Python 3.11 이상만 있으면 되고, 아무것도 빌드하지 않는다.

| 파일 | 내용 |
| --- | --- |
| `items/TAB.txt` | 한국어 설명. 탭마다 파일 하나 |
| `manual-calls.txt` | 스크립트가 찾지 못해 손으로 적은 호출 |
| `render.py` | 표를 만든다. 탭과 머리말은 이 파일의 위쪽에 있다 |
| `source.py` | 소스에서 함수와 타입을 읽는다 |
| `calls.py` | 어느 함수가 어느 함수를 부르는지 구한다 |

## 소스가 바뀌었을 때

1. `render.py --check`를 실행한다. 설명이 없는 것은 `new`, 설명만 남은 것은 `gone`으로 나오고, 하나라도 있으면 1로 끝난다.
2. `items/`에서 그 줄들을 더하고 뺀다.
3. 내용이 바뀐 함수도 살펴본다. `--check`는 이름만 비교하고, 설명이 아직 맞는지는 모른다. 바뀐 곳은 `git diff 이전태그 -- crates standalone`으로 본다.
4. `render.py OUTDIR`를 실행하고, 문서의 탭을 새 파일로 바꾼다.

표의 파일 순서는 `items/TAB.txt`의 순서다. 줄의 형식은 다음과 같다.

```text
[crates/uinitconverter-base/src/state.rs] 파일의 역할
struct UnitState 타입의 설명
fn UnitState::get 함수의 설명
fn 바깥함수/안쪽함수 함수 안에 있는 함수
```

## 한계

스크립트는 이 코드에 필요한 만큼만 타입을 따라간다. 표준 라이브러리와 외부 크레이트의 호출은 빼고, 풀지 못한 호출은 표에 나오지 않는다. 빠진 호출을 찾으면 `manual-calls.txt`에 적는다. 다른 프로그램의 실행과 D-Bus 호출은 함수 호출이 아니므로 표에 없다.
