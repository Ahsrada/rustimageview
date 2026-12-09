# lustimgview

가볍고 빠른 이미지 뷰어. 만화책 뷰어처럼 압축파일 안의 이미지를 풀지 않고 바로 볼 수 있음.

- 실행 파일 하나로 동작 (설치할 라이브러리 없음)
- 메모리 적게 사용: 현재 장 + 앞뒤 장만 메모리에 유지
- 다음 장을 백그라운드에서 미리 불러와서 넘김이 빠름
- Linux(Wayland/X11), Windows 지원

## 설치

[Releases](https://github.com/Ahsrada/rustimageview/releases)에서 받아서 압축 풀고 실행.

```sh
tar xzf lustimgview-0.2.1-x86_64-linux.tar.gz
cp lustimgview-0.2.1-x86_64-linux/lustimgview ~/.local/bin/
```

Windows: `lustimgview-0.2.1-x86_64-windows.zip`을 받아 압축 풀고 `lustimgview.exe` 실행 (Windows 10 이상, 추가 설치 없음). 이미지 파일의 "연결 프로그램"으로 지정하거나 exe에 파일을 끌어다 놓아도 됨.

직접 빌드:

```sh
cargo build --release
# 결과: target/release/lustimgview

# Linux에서 Windows용 빌드 (mingw-w64-gcc 필요)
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
| `→` `l` `n` | 다음 장 (Shift: 10장). 확대해서 그림이 창보다 넓으면 먼저 오른쪽으로 스크롤 |
| `←` `h` `p` `Backspace` | 이전 장 (Shift: 10장). 확대 시 먼저 왼쪽으로 스크롤 |
| `Space` / `PgDn` | 아래로 스크롤, 끝이면 다음 장 |
| `Shift+Space` / `PgUp` | 위로 스크롤, 처음이면 이전 장 |
| `↑` `↓` `k` `j` | 스크롤 |
| `Home` `g` / `End` `G` | 처음 / 마지막 장 |
| `+` `-` | 확대 / 축소 |
| `0` / `w` / `1` | 창에 맞춤 (작은 그림은 확대 안 함) / 너비에 맞춤 / 원본 크기 |
| `[` `]` | 같은 폴더의 이전 / 다음 압축파일 |
| `f` `Enter` `F11` | 전체화면 |
| `.` | 애니메이션 재생 / 일시정지 |
| `i` | 정보 표시 켜기/끄기 |
| `?` `F1` | 도움말 |
| `q` `Esc` | 종료 (전체화면이면 Esc는 전체화면 해제) |

마우스: 휠 = 스크롤/장 넘김, `Ctrl+휠` = 커서 위치 기준 확대/축소, 드래그 = 이동.

## 정보 표시

좌측 하단에 표시됨:

```
만화.cbz › 001.jpg
1600 × 2400  ·  3.84 MP  ·  97.5 KB  ·  JPEG
1 / 24  ·  43% (fit)
```

## 지원 포맷

- **이미지**: JPG, PNG, GIF, WebP, AVIF, BMP, TIFF, ICO, TGA, DDS, EXR, HDR, PNM, QOI, JXL, SVG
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
