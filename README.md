<p align="center">
  <img src="docs/app.png" width="96" alt="rustimgview">
</p>

<h1 align="center">rustimgview</h1>

<p align="center">
  <b>열자마자 뜨고, 넘기자마자 바뀌는 이미지 뷰어.</b><br>
  만화책 압축파일도 풀지 않고 바로 봄. 실행 파일 하나, 설치 없음.
</p>

<p align="center">
  <a href="https://github.com/Ahsrada/rustimageview/releases/latest"><b>⬇ 다운로드 (Windows 10+)</b></a>
</p>

<p align="center">
  <img src="docs/readme/hero.svg" alt="인기 뷰어 A 대비 장 넘김·첫 표시·메모리 비교 요약" width="100%">
</p>

## 왜 rustimgview인가

- **빠름**: 다음 장을 미리 읽어 두고, 큰 사진은 창 크기에 맞춘 크기로 바로 디코딩함. 장 넘김이 30ms 안팎.
- **가벼움**: 현재 장과 앞뒤 장만 메모리에 둠. 4000×3000 사진 폴더를 넘겨도 80MB 안쪽.
- **만화책 뷰어**: ZIP/CBZ, 7Z/CB7, TAR/CBT를 풀지 않고 바로 봄. 한글·일본어 파일명도 알아서 읽음.
- **최신 포맷**: AVIF, JPEG XL, HEIC(아이폰 사진), 카메라 RAW까지 별도 코덱 설치 없이 열림.
- **포터블**: exe 하나에 순수 Rust. 설정은 exe 옆 `settings.json`에 저장됨.

## 인기 뷰어와 비교

같은 Windows PC에서 자체 측정 도구 [viewbench](tools/viewbench)로 쟀음. 화면에 그림이 실제로 뜬 순간을 DXGI 화면 복제로 잡음. 1280×900 창, 대상별 5회 중앙값, 비교 대상은 국내 인기 이미지 뷰어 A(32비트).

<p align="center"><img src="docs/readme/first-display.svg" alt="첫 표시 시간 비교" width="100%"></p>
<p align="center"><img src="docs/readme/page-turn.svg" alt="장 넘김 시간 비교" width="100%"></p>
<p align="center"><img src="docs/readme/memory.svg" alt="최대 메모리 비교" width="100%"></p>

<details>
<summary>수치 표로 보기</summary>

| 대상 | 첫 표시 ms<br>뷰어 A → rustimgview | 장 넘김 ms<br>뷰어 A → rustimgview | 최대 메모리 MB<br>뷰어 A → rustimgview |
|---|---|---|---|
| 만화 JPG 폴더 | 200 → **70** | 47 → **32** | 182 → **84** |
| 만화 CBZ | 210 → **70** | 52 → **31** | 186 → **84** |
| 만화 CBT | 217 → **68** | 52 → **31** | 186 → **84** |
| 만화 CB7 | 221 → **153** | 49 → **30** | 186 → **93** |
| 만화 PNG 폴더 | 227 → **52** | 55 → **31** | 355 → **82** |
| 만화 PNG CBZ | 220 → **47** | 58 → **30** | 359 → **82** |
| 사진 JPG 폴더 (4000×3000) | 284 → **137** | 106 → **31** | 360 → **77** |
| 사진 ZIP | 282 → **160** | 117 → **30** | 369 → **77** |
| 초대형 JPG (12000×9000) | 798 → **681** | - | **57** → 82 |
| AVIF / JPEG XL / HEIC | 뷰어 A에서 안 열림 | rustimgview만 표시 | |

</details>

## 설치

[Releases](https://github.com/Ahsrada/rustimageview/releases/latest)에서 `rustimgview-<버전>-x86_64-windows.zip`을 받아 압축을 풀고 `rustimgview.exe`를 실행하면 끝. 이미지나 압축파일을 창이나 exe에 끌어다 놓아도 열림.

환경설정에서 확장자를 골라 연결하면 탐색기에서 더블클릭으로 바로 열 수 있음 (관리자 권한 필요 없음).

## 지원 포맷

| 종류 | 포맷 |
|---|---|
| 이미지 | JPG, PNG, GIF, WebP, AVIF, JPEG XL, HEIC/HEIF, BMP, TIFF, ICO, TGA, DDS, EXR, HDR, PNM, QOI, SVG |
| 애니메이션 | GIF, WebP, APNG |
| 카메라 RAW | CR2, CR3, NEF, NRW, ARW, SRF, SR2, DNG, RAF, ORF, RW2, RWL, PEF, SRW, 3FR, ERF, IIQ (내장 미리보기) |
| 압축파일 | ZIP/CBZ, 7Z/CB7, TAR/CBT |

미지원: RAR/CBR, 타일 방식·애니메이션 AVIF.

## 기능

- **회전·반전**: 우클릭 → 회전/반전. 누르는 즉시 저장되고 화질 손실이 없음 (JPEG, TIFF, RAW).
- **복사**: `Ctrl+C`로 이미지를 채팅·그림판에, `Ctrl+Shift+C`로 파일을 탐색기에 붙여넣음.
- **정보 표시**: 크기, 해상도, 용량, 포맷, 몇 번째 장인지를 좌측 하단에 표시함. `E`를 누르면 카메라, 렌즈, 셔터, ISO 같은 EXIF 정보도 보여줌.
- **부드러운 확대/축소**: 커서 위치를 기준으로 부드럽게 확대됨. 더블클릭하면 원본 크기.
- **한 창으로 열기**: 이미 열린 창이 있으면 새 파일도 그 창에서 열림 (환경설정에서 바꿀 수 있음).
- **끝에서 처음으로**: 마지막 장 다음은 첫 장으로 돌아감.

## 키 조작

| 키 | 동작 |
|---|---|
| `←` `→` / `A` `D` | 이전 / 다음 장 (Shift: 10장) |
| `↑` `↓` / `W` `S` | 위 / 아래 이동 |
| `Space` / `Shift+Space` | 아래 / 위로 스크롤, 끝이면 장 넘김 |
| `Home` / `End` | 처음 / 마지막 장 |
| `1` / `2` / `3` | 원본 크기 / 너비에 맞춤 / 창에 맞춤 |
| `+` `-` | 확대 / 축소 |
| `[` `]` | 이전 / 다음 압축파일 |
| `F` `F11` `Enter` | 전체화면 |
| `.` | 애니메이션 재생 / 일시정지 |
| `I` / `E` | 정보 / EXIF 표시 |
| `Ctrl+C` / `Ctrl+Shift+C` / `Ctrl+X` | 이미지 복사 / 파일 복사 / 잘라내기 |
| `Delete` / `Shift+Delete` | 휴지통 / 완전 삭제 |
| `?` `F1` | 도움말 |
| `Q` `Esc` | 종료 |

vim 키(`h` `j` `k` `l`, `g` `G`)도 동작함. 마우스 휠은 확대/축소, `Ctrl+휠`은 장 넘김 (환경설정에서 서로 바꿀 수 있음).

## 빌드

```sh
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu   # mingw-w64-gcc 필요
```

## 라이선스

MIT
