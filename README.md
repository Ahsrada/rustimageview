# lustimgview

가볍고 빠른 이미지 뷰어. 만화책 뷰어처럼 압축파일 안의 이미지를 풀지 않고 바로 볼 수 있음.

- 실행 파일 하나로 동작 (설치할 라이브러리 없음)
- 메모리 적게 사용: 현재 장 + 앞뒤 장만 메모리에 유지
- 다음 장을 백그라운드에서 미리 불러와서 넘김이 빠름
- Windows 10 이상 (포터블, 설치 없음)

## 설치

[Releases](https://github.com/Ahsrada/rustimageview/releases)에서 `lustimgview-<버전>-x86_64-windows.zip`을 받아 압축 풀고 `lustimgview.exe` 실행. exe에 파일을 끌어다 놓아도 됨.

## 파일 연결 / 우클릭 메뉴

창에서 우클릭하면 메뉴가 열림:

- **정보 표시**: 좌측 하단 정보 켜기/끄기 (설정에 저장)
- **환경설정**: 마우스 휠 동작(휠 = 확대/축소 또는 이동) 선택, 이 프로그램으로 열 확장자를 골라 연결 (현재 사용자 레지스트리 `HKCU\Software\Classes`, 관리자 권한 불필요). Windows에 다른 앱이 기본으로 지정돼 있으면 처음 열 때 앱 선택 창이 뜨거나 "기본 앱 설정"에서 바꿔야 함. exe를 옮겼으면 다시 "적용"

## 빌드

Linux에서 Windows용으로 크로스 빌드 (mingw-w64-gcc 필요):

```sh
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
```

## 사용법

```sh
lustimgview 사진.jpg      # 같은 폴더의 이미지들을 순서대로 넘겨봄
lustimgview 폴더/         # 폴더 안 이미지 (이미지가 없으면 첫 압축파일을 엶)
lustimgview 만화.cbz      # 압축파일 안 이미지
```

창에 파일을 끌어다 놓아도 열림. 파일 이름은 자연 정렬됨 (`2.jpg` → `10.jpg`).

## 키 조작

| 키 | 동작 |
|---|---|
| `←` `→` / `A` `D` | 이전 / 다음 장 (Shift: 10장). 그림이 창보다 넓으면 먼저 가로 이동, 끝에 닿으면 장 넘김 |
| `↑` `↓` / `W` `S` | 위 / 아래 이동 (그림이 창보다 길 때) |
| `Space` / `PgDn` | 아래로 스크롤, 끝이면 다음 장 |
| `Shift+Space` / `PgUp` | 위로 스크롤, 처음이면 이전 장 |
| `Home` / `End` | 처음 / 마지막 장 |
| `1` / `2` / `3` | 원본 크기 / 너비에 맞춤 / 창에 맞춤 (기본, 작은 그림은 확대 안 함) |
| `+` `-` | 확대 / 축소 |
| `[` `]` | 같은 폴더의 이전 / 다음 압축파일 |
| `F` `F11` `Enter` | 전체화면 |
| `.` | 애니메이션 재생 / 일시정지 |
| `I` | 정보 표시 켜기/끄기 (우클릭 메뉴에서도 가능) |
| `?` `F1` | 도움말 |
| `Q` `Esc` | 종료 (전체화면이면 Esc는 전체화면 해제) |

vim 키(`h` `j` `k` `l`, `g` `G`)와 `n` `p` `Backspace`도 그대로 동작함.

마우스: 휠 = 커서 위치 기준 확대/축소, `Ctrl+휠` = 스크롤/장 넘김 (환경설정에서 반대로 바꿀 수 있음), 드래그 = 이동.

마지막 장에서 다음으로 가면 첫 장으로, 첫 장에서 이전으로 가면 마지막 장으로 돌아감.

## 설정

실행 파일과 같은 폴더의 `settings.json`에 저장됨 (포터블). 종료할 때의 창 크기, 위치, 최대화/전체화면 상태, 정보 표시 여부를 기억함 (처음엔 1280×760). 저장된 위치의 모니터가 없으면 위치는 무시함.

```json
{
  "window_width": 1280,
  "window_height": 760,
  "window_x": 100,
  "window_y": 80,
  "maximized": false,
  "fullscreen": false,
  "show_info": true,
  "wheel_zoom": true
}
```

## 정보 표시

좌측 하단에 표시됨:

```
만화.cbz › 001.jpg
1600 × 2400  ·  3.84 MP  ·  97.5 KB  ·  JPEG
1 / 24  ·  43% (fit)
```

## 지원 포맷

- **이미지**: JPG, PNG, GIF, WebP, AVIF, JXL, BMP, TIFF, ICO, TGA, DDS, EXR, HDR, PNM, QOI, SVG (SVG는 확대해도 선명하게 다시 그림)
  - 사진의 회전 정보(EXIF)를 반영함
  - 애니메이션 GIF / WebP / APNG 재생 (정보 표시에 `frame 3/48`)
- **압축파일**: ZIP/CBZ, 7Z/CB7, TAR/CBT
  - zip 안 한글/일본어/중국어 파일명 자동 인식 (CP949, Shift_JIS, GBK 등)
  - 압축파일 안 폴더별로 정렬 (같은 단계에서는 파일 먼저)

### 미지원

- HEIC
- 타일(grid) 방식 AVIF, 애니메이션 AVIF
- RAR, CBR

## 라이선스

MIT
