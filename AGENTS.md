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

## 구조

| 파일 | 역할 |
|---|---|
| `src/main.rs` | 창/이벤트 루프, 백그라운드 로더, 렌더링, 키 입력, 오버레이 |
| `src/source.rs` | 폴더/압축파일 목록 작성, 자연 정렬, 항목 읽기(`Reader`) |
| `src/decode.rs` | 바이트 → 화면 픽셀(`u32` 0x00RRGGBB) 디코딩 |
| `src/font.rs` | 오버레이 글자 렌더링 (ab_glyph, 시스템 폰트 지연 로드) |

## 속도와 메모리를 위한 설계 (바꿀 때 주의)

- **픽셀 형식**: 디코딩 직후 배경색과 알파를 합성해 `Vec<u32>`(픽셀당 4바이트)로 바꾸고 원본 `DynamicImage`는 버림. softbuffer에 그대로 복사할 수 있는 형식임.
- **캐시 범위**: 디코딩된 이미지는 현재 장 ±1만 유지 (`App::request`에서 범위 밖은 제거).
- **로더 스레드 1개**: `Loader`가 대기열을 받아서 처리. 장을 넘길 때마다 대기열을 통째로 교체해서, 빠르게 넘기면 오래된 요청은 버려짐. 압축파일이 바뀌면 `generation`을 올려 이전 결과를 무시함.
- **압축파일 핸들 재사용**: zip/7z는 `Reader`가 핸들을 열어둔 채 재사용함. 전체를 풀지 않고 필요한 항목만 읽음. zip은 이름 대신 인덱스로 찾음 (이름 인코딩이 깨져도 정상 동작).
- **확대/축소 결과 캐시**: 결과가 1600만 픽셀(`SCALE_CACHE_MAX_PX`) 이하면 fast_image_resize로 고품질 리사이즈하고 캐시함. 그보다 크면 캐시 없이 매 프레임 nearest 샘플링해서 메모리 폭증을 막음.
- **대기 방식 이벤트 루프**: `ControlFlow::Wait`라서 입력이 없으면 CPU를 안 씀.
- **릴리스 프로필**: `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = true`.
- 의존성 기능은 필요한 것만 켬 (`image`는 `default-features = false`, `resvg`의 text 기능 꺼짐 등). 기능을 켤 때 바이너리 크기와 메모리 영향을 확인할 것.

## 빌드 / 확인

```sh
cargo build --release
cargo build --release --target x86_64-pc-windows-gnu   # mingw-w64-gcc 필요
```

Windows exe는 시스템 DLL만 참조해야 함 (`x86_64-w64-mingw32-objdump -p <exe> | grep "DLL Name"`로 확인).

Rust는 mise로 관리함 (`mise.toml`). 성능 관련 변경 후에는 실제 이미지/압축파일로 실행해서 메모리 사용량(`grep VmRSS /proc/<pid>/status`)이 늘지 않았는지 확인할 것.

## 알려진 제한 / 이후 과제

- HEIC: 순수 Rust 디코더가 없어서 미지원.
- AVIF: rav1d(dav1d의 Rust 포팅)로 추가할 수 있음.
- RAR/CBR: 순수 Rust 구현이 없어서 미지원.
- GIF 애니메이션: 첫 프레임만 표시.
- 7z 솔리드 압축은 항목 하나를 읽을 때도 블록 앞부분부터 풀어야 해서 느릴 수 있음.
- tar는 항목을 읽을 때마다 처음부터 순차 탐색함.
