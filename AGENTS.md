# AGENTS.md

이 프로젝트에서 작업하는 에이전트용 안내.

## 프로젝트 정체성 (최우선)

rustimgview의 특기는 세 가지이고, 모든 변경은 이 셋을 해치지 않아야 함:

1. **속도**: 실행 직후 바로 표시, 장 넘김에 끊김이 없어야 함.
2. **적은 메모리**: 필요한 것만 메모리에 둠.
3. **압축파일 안 이미지 보기**: 만화책 뷰어처럼 zip/cbz, 7z/cb7, tar/cbt를 풀지 않고 바로 봄.

기능은 일부러 단순하게 유지함. 편집, 썸네일 그리드, 라이브러리 관리 같은 기능은 넣지 않음 (예외: EXIF 방향값만 바꾸는 무손실 회전/반전).

## 반드시 지킬 조건

- **순수 Rust만 사용, 실행 시 필요한 시스템 라이브러리 없음.** C 라이브러리(libheif, libarchive, unrar, dav1d, zstd-sys 등)를 쓰는 크레이트 추가 금지. 새 의존성을 넣으면 `cargo tree | grep -- -sys`로 확인할 것 (`windows-sys`처럼 OS 기본 구성요소만 허용).
- **Windows 전용 GUI, Linux는 테스트 전용.** GUI 창/이벤트 루프/그리기는 `#[cfg(windows)]`로 분리하고 Linux에서는 `cargo test`와 `probe` 테스트만 유지함. 변경 후 `cargo test --release`와 `cargo check --release --target x86_64-pc-windows-gnu` 모두 통과해야 함.
- **GPU 안 씀.** Win32 API(`windows-sys` 0.52) + GDI `SetDIBitsToDevice`로 CPU 렌더링. wgpu, OpenGL 같은 GPU 스택은 메모리를 많이 써서 넣지 않음.
- 폰트는 번들하지 않고 런타임에 시스템 폰트를 찾아 씀 (`src/font.rs`).
- **주석 금지.** 코드에 주석을 달지 않음 (Rust `//`·`///`·`//!`·`/* */`, TOML·Python·rc 주석 포함). 예외는 `unsafe` 블록이 왜 안전한지 적는 `// SAFETY:` 주석뿐. 설명이 필요하면 이름과 구조로 드러내고, 설계 배경은 이 문서에 적음.
- **항상 코드베이스로 확인.** 내용과 근거는 추측·기억·이 문서만 믿지 말고 실제 코드를 읽어 확인한 뒤 작업함 (호출부·테스트·관련 파일까지). 이 문서와 코드가 다르면 코드가 기준이고, 이 문서를 고침.

## 커밋 / 릴리스

- 커밋 메시지, PR, 릴리스 노트에 AI 작성 표시를 넣지 않음: `Co-Authored-By: Claude ...` 같은 공동 작성자 줄, "Generated with Claude Code" 문구 모두 금지. 작성자는 저장소 주인만.
- 릴리스: Windows만 배포 (Linux 빌드는 배포 안 함, 단 `cargo test`는 Linux에서 돌리므로 컴파일은 유지). `Cargo.toml` 버전을 올리고 Windows `zip`(exe + LICENSE + README)을 첨부.

## 구조

| 파일 | 역할 |
|---|---|
| `src/main.rs` | 모듈 선언, 진입점(Windows는 `window::run`, Linux는 안내 후 종료), 테스트/`probe` |
| `src/app.rs` | Windows 전용: 뷰어 상태(`App`), 백그라운드 로더(`Loader`), 애니메이션 재생(`Player`), 렌더링, 키/마우스 입력, 오버레이 |
| `src/window.rs` | Windows 전용: Win32 창/메시지 루프(`WndProc`), GDI `SetDIBitsToDevice` 출력, 고해상도 대기 타이머, layered 커튼 기반 borderless 전체화면, 제목줄 테마, DPI·커서·DnD, 실행 중인 창에 파일 넘기기(`FindWindowW` + `WM_COPYDATA`, 설정 `open_in_new_window`가 꺼져 있을 때) |
| `src/source.rs` | 폴더/압축파일 목록 작성, 자연 정렬, 항목 읽기(`Reader`) |
| `src/decode.rs` | 바이트 → 화면 픽셀(`u32` 0x00RRGGBB) 디코딩, 애니메이션 판별/프레임 순회, 큰 이미지 맞춤용 축소(`decode_fit`) |
| `src/avif.rs` | AVIF: avif-parse(컨테이너) + rav1d(AV1, asm 없이 순수 Rust) + YUV→RGB |
| `src/heic.rs` | HEIC/HEIF: heifer(HEVC 디코더 포함, 순수 Rust)로 기본 아이템을 sRGB RGBA로 받아 배경 합성 |
| `src/orient.rs` | EXIF 방향값 회전/반전 계산(D4 행렬)과 저장: JPEG·TIFF·TIFF 기반 RAW·RAF·CR3 |
| `src/raw.rs` | RAW 내장 JPEG 미리보기 추출 (TIFF IFD·SubIFD, RAF 헤더, CR3 trak) |
| `src/win.rs` | Windows 전용: 우클릭 메뉴(TrackPopupMenu, 보기/이동/회전·반전/파일 하위 메뉴), 클립보드/휴지통, 환경설정 대화상자(rc의 DIALOG 100)와 파일 연결 레지스트리(HKCU). windows-sys 0.52 |
| `src/settings.rs` | exe 옆 `settings.json` 읽기/쓰기 (숫자 값만 읽는 최소 파서, serde 없음). 마지막 그림 영역 크기(`view_width/height`, 물리 픽셀)도 저장 |
| `src/font.rs` | Windows 전용 오버레이 글자 렌더링 (ab_glyph, 시스템 폰트 지연 로드) |

## 속도와 메모리를 위한 설계 (바꿀 때 주의)

- **픽셀 형식**: 디코딩 직후 배경색과 알파를 합성해 `Vec<u32>`(픽셀당 4바이트)로 바꾸고 원본 `DynamicImage`는 버림. GDI `SetDIBitsToDevice`(32bpp BI_RGB top-down)에 그대로 넘길 수 있는 형식임.
- **캐시 범위**: 디코딩된 이미지는 현재 장 ±1만 유지 (`App::request`에서 범위 밖은 제거). 8MP 이상 정지 이미지(애니메이션·SVG 제외)는 이 캐시에 맞춤용 축소본만 두고, 원본은 확대 중인 현재 장 하나만 `App::full`에 둠.
- **로더 스레드 1개**: `Loader`가 대기열(`(장, 원본 요청 ID)`)을 받아서 처리. 장을 넘길 때마다 대기열을 통째로 교체해서, 빠르게 넘기면 오래된 요청은 버려짐. 압축파일이 바뀌면 `generation`을 올려 이전 결과를 무시함. 대기열 교체로 원본 요청도 사라지므로 `App::request`에서 `full`을 비우고 다음 draw가 새 ID로 다시 요청함.
- **큰 이미지 맞춤 축소** (`decode_fit`, jpeg-decoder 0.3.2 / fast_image_resize): 8MP 이상, 8비트 SOF0/SOF1, 회색/YCbCr, 첫 SOS가 모든 성분을 담은 JPEG은 헤더를 직접 파싱해 EXIF 방향을 반영한 목표 크기(`max(창 크기, 현재 모니터 전체 크기)`)를 채우는 가장 작은 1/2·1/4·1/8로 디코딩함 (방향 8종은 image의 `apply_orientation`). 그 밖의 8MP 이상 정지 이미지(HEIC·PNG·AVIF·JXL·progressive JPEG 등, 애니메이션·SVG 제외)는 일반 디코딩 뒤 맞춤 크기가 픽셀 수 절반 이하로 줄어들면 `fast_image_resize`로 목표 크기(올림)까지 축소해 원본 버퍼를 즉시 해제함. `Decoded.w/h`는 원본 크기(배율·100%·정보 표시), `pw/ph`는 버퍼 크기(복사·리사이즈·nearest)로 구분함. 목표 배율이 축소본 해상도를 넘으면 현재 장 원본을 대기열 맨 앞에 요청하고(기존 원본 대기열은 교체, 불필요해지면 취소), 오기 전에는 축소본을 화면 영역만 nearest로 그림. 원본이 오면 버퍼만 교체(배율·위치 유지, 리사이즈 캐시 키에 `pw` 포함), 맞춤으로 돌아오거나 장을 넘기면 해제. 창이 뜨기 전 첫 디코딩은 `settings.json`의 `view_width/height`(없으면 논리 크기 ×2)와 기본 모니터 크기 중 큰 쪽으로 추정함.
- **압축파일 핸들 재사용**: zip/7z/tar는 `Reader`가 핸들을 열어둔 채 재사용함. 전체를 풀지 않고 필요한 항목만 읽음. zip은 이름 대신 인덱스로 찾음.
- **zip 목록**: 중앙 디렉터리만 읽음 (`by_index_data`, 로컬 헤더는 항목을 읽을 때). 로컬 헤더가 깨진 항목은 목록에 남고 열 때 오류로 표시됨.
- **zip 파일명 인코딩**: UTF-8이 아닌 이름들을 모아 chardetng로 한 번에 추정 (encoding_rs로 변환).
- **tar**: `entries_with_seek()`로 본문을 읽지 않고 헤더만 건너뛰며 목록 작성, 각 항목의 데이터 위치/크기를 기록해 두고 바로 seek해서 읽음. 목록 때 512바이트 패딩까지 파일 크기 안인지 검사함 (seek은 EOF를 넘어도 성공하므로). 패딩이 잘린 TAR은 거부됨.
- **7z 커서** (`SzCursor`): 솔리드 블록을 전용 스레드가 순서대로 풀고 크기 0 채널로 한 장씩 넘김. 앞으로 넘기면 이어서 풀기만 해서 빠름. 저장 순서가 정렬 순서와 다르면(역순 등) 지나가는 항목 중 정렬 기준 다음 24장(`SZ_AHEAD`), 최대 32MB(`SZ_CACHE_MAX`)만 보관함. 커서가 살아있는 동안 LZMA 사전 메모리를 유지함.
- **애니메이션** (`Player`): 프레임을 미리 다 풀지 않음. `Decoded`에는 첫 프레임 + 압축된 원본 바이트만 두고, 재생 스레드가 한 장씩 디코딩해서 크기 1 채널로 넘김 (메모리: 표시 1장 + 대기 1장 + 디코딩 중 1장). 이미지를 넘기면 `Player`가 drop되어 스레드도 종료됨. 재생 중일 때만 다음 마감까지 타임아웃 대기, 정지/일시정지면 `INFINITE` 대기.
- **확대/축소 결과 캐시**: 결과가 1600만 픽셀(`SCALE_CACHE_MAX_PX`) 이하면 fast_image_resize로 고품질 리사이즈하고 캐시함. 그보다 크면 캐시 없이 매 프레임 nearest 샘플링해서 메모리 폭증을 막음.
- **부드러운 확대/축소** (`ZoomAnim`): 110ms ease-out quart 보간(시작을 한 프레임 앞당겨 첫 프레임부터 움직임), 배율은 로그 공간에서 보간. 기준점(커서/화면 중앙) 아래 이미지 위치를 고정. 전환 중과 마지막 줌 입력 후 150ms(`ZOOM_SETTLE`)·창 드래그 크기 조절(`WM_ENTERSIZEMOVE`~`WM_EXITSIZEMOVE`) 중에는 리사이즈 캐시 없이 nearest 샘플링(창 크기만큼만), 입력이 멈춘 뒤 한 번 고품질 리사이즈 및 필요 시 원본 요청. 프레임 간격은 `FRAME_MIN`(8ms)으로 제한.
- **크기 한도**: 헤더에 적힌 크기로 거대한 메모리를 잡다 죽지 않도록 JXL/AVIF/HEIC는 `decode::MAX_PIXELS`(128M 픽셀), tar는 항목 범위를 파일 크기와 비교, zip/7z 항목은 적힌 크기와 실제로 풀린 양 모두 1GiB(`source::MAX_ENTRY`)까지 (압축 폭탄 방지). JPEG은 `into_decoder` 경로가 출력 크기 검사를 안 거쳐서 `MAX_PIXELS`와 출력 512MiB를 직접 검사함 (jpeg-decoder 내부 버퍼도 512MiB). 그 밖의 일반 포맷은 image 크레이트 기본 한도(512MB).
- **JXL**: EXIF를 읽은 뒤 렌더하고, 렌더 직후 `JxlImage`를 drop한 다음 u8 출력을 한 행씩 받아 `u32`로 변환함 (전체 u8 버퍼를 만들지 않음). 4MP 이상 단일 프레임 VarDCT(그룹 6줄 이상, 업샘플링 없음)는 `set_image_region`으로 가로 2등분해 렌더하며, 경계를 그룹 안쪽(16px 여유)에 둬 EPF/Gabor 패딩이 인접 그룹 1줄만 겹치게 함.
- **AVIF**: rav1d `n_threads = min(4, 코어 수)`, `max_frame_delay = 1`. 알파 없는 4:2:0(identity 제외)은 전용 경로가 출력 `Vec<u32>`를 직접 채우고, 2행마다 색차를 한 번 계산하며, 100만 픽셀 이상이면 `thread::scope`로 2스레드 처리. 연산 순서를 일반 경로와 같게 둬서 출력이 비트 단위로 같음 (정수 근사 변환은 쓰지 않음).
- **RAW**: 현상하지 않고 내장 JPEG 중 가장 큰 것(SOF0~2, 8비트만, 무손실 JPEG 제외)을 꺼내 일반 JPEG 경로(`decode_fit` 포함)로 보냄. TIFF 기반(CR2/NEF/ARW/DNG/ORF/RW2 등)은 IFD 체인과 SubIFD의 `JPEGInterchangeFormat`, 압축 6/7 단일 스트립, RW2 `0x2E`를 후보로 봄. CR3는 moov의 각 trak `stsz`/`co64`·`stco`, RAF는 헤더 84/88 오프셋. 방향은 RAW IFD0(CR3는 `CMT1`) 값을 미리보기 JPEG의 EXIF에 써넣어 적용함 (RAF는 미리보기 자체 EXIF). 폴더 안 RAW는 `Reader::read_sized`가 앞 8MiB(`raw::HEAD`)만 읽고, `raw::preview_within`이 미리보기 후보와 IFD가 모두 그 안에 있다고 판단할 때만 그대로 씀 (RW2·RAF·NEF·ARW·DNG 샘플은 0.6~5.5MiB 안). 아니면(CR2·CR3 등) 이어서 끝까지 읽음. 정보 표시 크기는 `read_sized`가 돌려준 실제 파일 크기. 압축파일 안 RAW는 전체를 읽음.
- **회전/반전 저장** (`orient::save`): 메뉴는 폴더 안 파일(`active_file`)이고 `Decoded.rotatable`(디코딩 때 `orient::editable`)일 때만 보임. 방향 태그가 이미 있으면 그 2바이트만 제자리에 씀 (앞 1MiB만 읽어 위치를 찾고, 못 찾으면 전체를 읽음). 태그가 없는 JPEG은 EXIF IFD0을 TIFF 블록 끝에 새로 만들어 붙이거나(기존 오프셋 유지) APP1을 새로 넣어 `<이름>.rotating` 임시 파일에 쓴 뒤 rename함. 태그 없는 TIFF/RAW는 지원 안 함. 저장 후 `reload_source`로 다시 읽음.
- **HEIC** (heifer 1.3.0 고정, `features = ["heic"]`): 기본 아이템만, 그리드·irot/imir·알파·ICC→sRGB는 heifer가 처리. 1MP 이상 8비트 무알파 HEVC 그리드는 타일 행 경계 수평 밴드로 `decode_region_srgb_rgba8`를 병렬 호출해(워커 수 ≤ min(8, 코어 수), 임시 버퍼 예산 128MiB) 단일 스레드 ICC 색변환과 이중 버퍼 피크를 줄임. 나머지(비그리드·알파·10/12비트·HDR)는 `min(4, 코어 수)` 전체 디코딩. 방향은 irot/imir만 적용하고 EXIF Orientation은 표시만 함. 판별은 확장자 또는 ftyp 브랜드(heic/heix/heim/heis/hevc/hevx/hevm/hevs, mif1 단독은 AVIF일 수 있어 제외). 확장자만 heic이고 ftyp가 아니면 일반 경로로 감. HEVC 특허는 개인용 소규모 배포라 감수하기로 결정함 (소스 라이선스와 별개).
- **폰트**: Windows 시스템 폰트를 mmap으로 열어 씀 (CJK 폰트 ~20MB를 통째로 읽지 않음).
- **SVG**: `Decoded.svg`에 벡터 트리를 두고, 기본은 적힌 크기(긴 변 최대 4096) 한 장만 그림. 배율이 바뀌면 리사이즈 대신 그 크기로 다시 그려 캐시 (전환 중엔 기본 렌더를 nearest). 1600만 픽셀 초과 배율은 화면에 보이는 영역만 그때그때 벡터로 그림 (`render_svg_region`).
- **대기 방식 이벤트 루프**: 입력이 없으면 `MsgWaitForMultipleObjectsEx(..., INFINITE)`로 CPU를 안 씀 (애니메이션 재생·확대/축소·스크롤 전환 중만 `CreateWaitableTimerExW(CREATE_WAITABLE_TIMER_HIGH_RESOLUTION)` 고해상도 타이머로 다음 마감 시각까지 대기, 미지원 시 ms 폴백).
- **릴리스 프로필**: `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = true`.
- 의존성 기능은 필요한 것만 켬 (`image`는 `default-features = false`, `resvg`의 text 기능 꺼짐 등). 기능을 켤 때 바이너리 크기와 메모리 영향을 확인할 것.

## 아이콘

- `assets/icons/gen.py`가 SVG를 만들고 rsvg-convert로 PNG를 뽑아 PNG 기반 ICO를 직접 씀 (BMP ICO는 개당 ~370KB라 exe가 7MB 커짐). 결과물(`assets/icons/out/`)은 커밋되어 있어 빌드에 rsvg가 필요 없음.
- `build.rs` + `assets/rustimgview.rc`(embed-resource, 빌드 전용)로 Windows exe에만 포함. 1 = 앱 아이콘, 2부터 포맷 아이콘 = `source::ASSOC_GROUPS` 순서 (파일 연결의 DefaultIcon이 `exe,-<ID>`로 참조). 새 형식은 `ASSOC_GROUPS`·rc 맨 뒤에만 추가함 (중간에 넣으면 이미 등록된 연결의 아이콘이 밀림, HEIC·RAW도 그래서 CBT 뒤). rc에는 환경설정 대화상자(100)도 있음, 체크박스 ID 1000+i도 같은 순서 → `assoc_groups_match_rc` 테스트가 확인.
- 디자인: 앱 = 보라 그라데이션 + 사진 프레임(Rust 주황 해) + `R'Img`, 16~32px는 글자 없는 버전. 포맷 = 직사각형 프레임 안 확장자명, 만화 압축파일(cbz/cb7/cbt)은 Rust 주황.

## 빌드 / 확인

```sh
cargo build --release
cargo build --release --target x86_64-pc-windows-gnu   # mingw-w64-gcc 필요
```

Windows exe는 시스템 DLL만 참조해야 함 (`x86_64-w64-mingw32-objdump -p <exe> | grep "DLL Name"`로 확인).

테스트:

```sh
cargo test --release                                                # 정렬, 압축파일 읽기(tests/fixtures)
PROBE=<파일|폴더|압축파일> cargo test --release probe -- --ignored --nocapture   # 항목별 디코딩 결과/시간
```

Rust는 mise로 관리함 (`mise.toml`). 성능 관련 변경 후에는 실제 이미지/압축파일로 실행해서 메모리 사용량(`grep VmRSS /proc/<pid>/status`)이 늘지 않았는지 확인할 것.

## 알려진 제한 / 이후 과제

- AVIF: 타일(grid) 방식과 애니메이션 AVIF는 avif-parse가 지원 안 함. HDR(PQ/HLG) 톤매핑 없음. YUV→RGB는 f32, 무알파 4:2:0만 2스레드 (나머지는 단일 스레드).
- HEIC: 48MP 그리드는 수평 밴드 분할로 피크가 Linux ~266MiB(기존 ~390MiB)로 줄었으나, 비그리드·알파·10/12비트는 heifer RGBA 출력과 `Vec<u32>`가 잠시 공존함. 애니메이션/시퀀스 HEIC는 첫 기본 이미지만.
- 큰 이미지 확대: 축소본에서 확대하면 원본을 처음부터 다시 디코딩하므로 선명해질 때까지 지연이 있음 (그 사이 축소본 nearest). 원본 승격 중 이웃 디코딩이 진행 중이면 그것이 끝난 뒤 시작함. progressive JPEG과 비-JPEG은 디코딩 단계 축소가 아니라 디코딩 후 리사이즈로 캐시 메모리만 줄임.
- RAR/CBR: 순수 Rust 구현이 없어서 미지원.
- RAW: 내장 미리보기만 보여줌 (화질과 해상도는 기종 따라 다름). ORF·PEF·SRW·3FR·ERF·IIQ·NRW 등은 실제 파일로 확인 안 함.
- 7z 솔리드에서 뒤로 넘기면 블록을 처음부터 다시 풂 (앞으로 넘기기에 최적화됨).
- 애니메이션은 매 루프마다 다시 디코딩함 (메모리 대신 CPU 사용).
