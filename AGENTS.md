# AGENTS.md

이 프로젝트에서 작업하는 에이전트용 안내.

## 프로젝트 정체성 (최우선)

lustimgview의 특기는 세 가지이고, 모든 변경은 이 셋을 해치지 않아야 함:

1. **속도**: 실행 직후 바로 표시, 장 넘김에 끊김이 없어야 함.
2. **적은 메모리**: 필요한 것만 메모리에 둠.
3. **압축파일 안 이미지 보기**: 만화책 뷰어처럼 zip/cbz, 7z/cb7, tar/cbt를 풀지 않고 바로 봄.

기능은 일부러 단순하게 유지함. 편집, 썸네일 그리드, 라이브러리 관리 같은 기능은 넣지 않음.

## 반드시 지킬 조건

- **순수 Rust만 사용, 실행 시 필요한 시스템 라이브러리 없음.** C 라이브러리(libheif, libarchive, unrar, dav1d, zstd-sys 등)를 쓰는 크레이트 추가 금지. 새 의존성을 넣으면 `cargo tree | grep -- -sys`로 확인할 것 (wayland-sys, windows-sys처럼 OS 기본 구성요소만 허용).
- **Windows 지원 유지.** 변경 후 `cargo check --release --target x86_64-pc-windows-gnu` 통과해야 함. 플랫폼별 코드는 `#[cfg(...)]`로 분리.
- **GPU 안 씀.** winit + softbuffer로 CPU 렌더링. wgpu, OpenGL 같은 GPU 스택은 메모리를 많이 써서 넣지 않음.
- 폰트는 번들하지 않고 런타임에 시스템 폰트를 찾아 씀 (`src/font.rs`).

## 커밋 / 릴리스

- 커밋 메시지, PR, 릴리스 노트에 AI 작성 표시를 넣지 않음: `Co-Authored-By: Claude ...` 같은 공동 작성자 줄, "Generated with Claude Code" 문구 모두 금지. 작성자는 저장소 주인만.
- 릴리스: Windows만 배포 (Linux 빌드는 배포 안 함, 단 `cargo test`는 Linux에서 돌리므로 컴파일은 유지). `Cargo.toml` 버전을 올리고 Windows `zip`(exe + LICENSE + README)을 첨부.

## 구조

| 파일 | 역할 |
|---|---|
| `src/main.rs` | 창/이벤트 루프, 백그라운드 로더, 렌더링, 키 입력, 오버레이 |
| `src/source.rs` | 폴더/압축파일 목록 작성, 자연 정렬, 항목 읽기(`Reader`) |
| `src/decode.rs` | 바이트 → 화면 픽셀(`u32` 0x00RRGGBB) 디코딩, 애니메이션 판별/프레임 순회 |
| `src/dnd.rs` | Wayland 드래그앤드롭 (winit 0.30이 Wayland DnD 미지원 → winit의 wl_display를 공유해 별도 큐로 wl_data_device 처리). 다른 OS는 winit `DroppedFile` |
| `src/avif.rs` | AVIF: avif-parse(컨테이너) + rav1d(AV1, asm 없이 순수 Rust) + YUV→RGB |
| `src/win.rs` | Windows 전용: 우클릭 메뉴(TrackPopupMenu), 환경설정 대화상자(rc의 DIALOG 100)와 파일 연결 레지스트리(HKCU), 압축파일 선택 창. windows-sys 0.52(winit과 같은 버전) |
| `src/settings.rs` | exe 옆 `settings.json` 읽기/쓰기 (숫자 값만 읽는 최소 파서, serde 없음) |
| `src/font.rs` | 오버레이 글자 렌더링 (ab_glyph, 시스템 폰트 지연 로드) |

## 속도와 메모리를 위한 설계 (바꿀 때 주의)

- **픽셀 형식**: 디코딩 직후 배경색과 알파를 합성해 `Vec<u32>`(픽셀당 4바이트)로 바꾸고 원본 `DynamicImage`는 버림. softbuffer에 그대로 복사할 수 있는 형식임.
- **캐시 범위**: 디코딩된 이미지는 현재 장 ±1만 유지 (`App::request`에서 범위 밖은 제거).
- **로더 스레드 1개**: `Loader`가 대기열을 받아서 처리. 장을 넘길 때마다 대기열을 통째로 교체해서, 빠르게 넘기면 오래된 요청은 버려짐. 압축파일이 바뀌면 `generation`을 올려 이전 결과를 무시함.
- **압축파일 핸들 재사용**: zip/7z/tar는 `Reader`가 핸들을 열어둔 채 재사용함. 전체를 풀지 않고 필요한 항목만 읽음. zip은 이름 대신 인덱스로 찾음.
- **zip 파일명 인코딩**: UTF-8이 아닌 이름들을 모아 chardetng로 한 번에 추정 (encoding_rs로 변환).
- **tar**: 목록 작성 때 각 항목의 데이터 위치/크기를 기록해 두고 바로 seek해서 읽음.
- **7z 커서** (`SzCursor`): 솔리드 블록을 전용 스레드가 순서대로 풀고 크기 0 채널로 한 장씩 넘김. 앞으로 넘기면 이어서 풀기만 해서 빠름. 저장 순서가 정렬 순서와 다르면(역순 등) 지나가는 항목 중 정렬 기준 다음 24장(`SZ_AHEAD`), 최대 32MB(`SZ_CACHE_MAX`)만 보관함. 커서가 살아있는 동안 LZMA 사전 메모리를 유지함.
- **애니메이션** (`Player`): 프레임을 미리 다 풀지 않음. `Decoded`에는 첫 프레임 + 압축된 원본 바이트만 두고, 재생 스레드가 한 장씩 디코딩해서 크기 1 채널로 넘김 (메모리: 표시 1장 + 대기 1장 + 디코딩 중 1장). 이미지를 넘기면 `Player`가 drop되어 스레드도 종료됨. 재생 중일 때만 `ControlFlow::WaitUntil`, 정지/일시정지면 `Wait`.
- **확대/축소 결과 캐시**: 결과가 1600만 픽셀(`SCALE_CACHE_MAX_PX`) 이하면 fast_image_resize로 고품질 리사이즈하고 캐시함. 그보다 크면 캐시 없이 매 프레임 nearest 샘플링해서 메모리 폭증을 막음.
- **부드러운 확대/축소** (`ZoomAnim`): 110ms ease-out quart 보간(시작을 한 프레임 앞당겨 첫 프레임부터 움직임), 배율은 로그 공간에서 보간. 기준점(커서/화면 중앙) 아래 이미지 위치를 고정. 전환 중에는 리사이즈 캐시 없이 nearest 샘플링(창 크기만큼만), 끝난 뒤 한 번 고품질 리사이즈. 프레임 간격은 `FRAME_MIN`(8ms)으로 제한.
- **크기 한도**: 헤더에 적힌 크기로 거대한 메모리를 잡다 죽지 않도록 JXL/AVIF는 `decode::MAX_PIXELS`(128M 픽셀), tar는 항목 범위를 파일 크기와 비교. 일반 포맷은 image 크레이트 기본 한도(512MB).
- **폰트**: 시스템 폰트를 mmap으로 열어 씀 (CJK 폰트 ~20MB를 통째로 읽지 않음). fc-match는 기본 폰트 1회만 실행.
- **SVG**: `Decoded.svg`에 벡터 트리를 두고, 기본은 적힌 크기(긴 변 최대 4096) 한 장만 그림. 배율이 바뀌면 리사이즈 대신 그 크기로 다시 그려 캐시 (전환 중엔 기본 렌더를 nearest). 1600만 픽셀 초과 배율은 기본 렌더 픽셀 확대.
- **지원 포맷 범위**: 크기(실행 파일 ~8MB)를 위해 EXR/HDR/DDS/TGA/PNM/QOI/farbfeld는 뺐음. 포맷 추가 시 바이너리 크기 확인.
- **대기 방식 이벤트 루프**: `ControlFlow::Wait`라서 입력이 없으면 CPU를 안 씀 (애니메이션 재생·확대/축소 전환 중만 예외).
- **릴리스 프로필**: `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = true`.
- 의존성 기능은 필요한 것만 켬 (`image`는 `default-features = false`, `resvg`의 text 기능 꺼짐 등). 기능을 켤 때 바이너리 크기와 메모리 영향을 확인할 것.

## 아이콘

- `assets/icons/gen.py`가 SVG를 만들고 rsvg-convert로 PNG를 뽑아 PNG 기반 ICO를 직접 씀 (BMP ICO는 개당 ~370KB라 exe가 7MB 커짐). 결과물(`assets/icons/out/`)은 커밋되어 있어 빌드에 rsvg가 필요 없음.
- `build.rs` + `assets/lustimgview.rc`(embed-resource, 빌드 전용)로 Windows exe에만 포함. 1 = 앱 아이콘, 2부터 포맷 아이콘 = `source::ASSOC_GROUPS` 순서 (파일 연결의 DefaultIcon이 `exe,-<ID>`로 참조). rc에는 환경설정 대화상자(100)도 있음, 체크박스 ID 1000+i도 같은 순서 → `assoc_groups_match_rc` 테스트가 확인.
- 디자인: 앱 = 보라 그라데이션 + 사진 프레임(Rust 주황 해) + `R'Img`, 16~32px는 글자 없는 버전. 포맷 = 직사각형 프레임 안 확장자명, 만화 압축파일(cbz/cb7/cbt)은 Rust 주황.

## 빌드 / 확인

```sh
cargo build --release
cargo build --release --target x86_64-pc-windows-gnu   # mingw-w64-gcc 필요
```

Windows exe는 시스템 DLL만 참조해야 함 (`x86_64-w64-mingw32-objdump -p <exe> | grep "DLL Name"`로 확인).

테스트:

```sh
cargo test --release                                                # 정렬, 압축파일 읽기(tests/fixtures), uri-list
PROBE=<파일|폴더|압축파일> cargo test --release probe -- --ignored --nocapture   # 항목별 디코딩 결과/시간
```

Rust는 mise로 관리함 (`mise.toml`). 성능 관련 변경 후에는 실제 이미지/압축파일로 실행해서 메모리 사용량(`grep VmRSS /proc/<pid>/status`)이 늘지 않았는지 확인할 것.

## 알려진 제한 / 이후 과제

- HEIC: 순수 Rust 디코더가 없어서 미지원.
- AVIF: 타일(grid) 방식과 애니메이션 AVIF는 avif-parse가 지원 안 함. HDR(PQ/HLG) 톤매핑 없음. YUV→RGB는 f32 단일 스레드.
- RAR/CBR: 순수 Rust 구현이 없어서 미지원.
- 7z 솔리드에서 뒤로 넘기면 블록을 처음부터 다시 풂 (앞으로 넘기기에 최적화됨).
- 애니메이션은 매 루프마다 다시 디코딩함 (메모리 대신 CPU 사용).
