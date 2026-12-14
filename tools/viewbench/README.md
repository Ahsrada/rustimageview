# viewbench

Windows에서 이미지 뷰어(`rustimgview` 및 다른 뷰어)의 **첫 표시 시간·장 넘김 지연·메모리 사용량**을 정밀 측정하는 독립 Rust 도구.

기존 PowerShell 스크립트(`bench.ps1`)의 `CopyFromScreen` 폴링 지연, 창 열기 애니메이션(~350ms 바닥값), 열린 뒤 강제 리사이즈(`SetWindowPos`)로 인한 재렌더 혼입 문제를 없애기 위해 DXGI Desktop Duplication과 Win32 API로 직접 구현함.

---

## 빌드

별도 크레이트(`tools/viewbench/Cargo.toml`)이며 메인 앱 빌드·의존성에 영향 없음.

```sh
# Linux에서 Windows용 크로스 빌드 (mingw-w64-gcc 필요)
cargo build --release --manifest-path tools/viewbench/Cargo.toml --target x86_64-pc-windows-gnu

# 로직 단위 테스트 (Linux에서 실행 가능)
cargo test --manifest-path tools/viewbench/Cargo.toml
```

생성된 실행 파일:
`tools/viewbench/target/x86_64-pc-windows-gnu/release/viewbench.exe`

---

## 사용법

`viewbench.exe`를 벤치마크 폴더(`out\` 옆)에 두거나 `--data`로 데이터 경로를 지정해 실행.

```powershell
# 기본 실행 (exe 옆 out\ 사용, 결과는 exe 옆 result.csv에 누적)
.\viewbench.exe --viewer "C:\path\to\rustimgview.exe"

# 일부 대상만, 반복 횟수/장 넘김 수 지정
.\viewbench.exe --viewer "C:\path\to\other-viewer.exe" --runs 3 --pages 20 --only manga.cbz,manga.cb7,heic\01_iphone.heic

# 데이터 폴더·CSV 경로 직접 지정
.\viewbench.exe --viewer "C:\path\to\rustimgview.exe" --data "D:\bench\out" --csv "D:\bench\result.csv"
```

### 옵션

| 옵션 | 기본값 | 설명 |
|---|---|---|
| `--viewer <exe>` | (필수) | 측정할 이미지 뷰어 실행 파일 경로 |
| `--data <dir>` | `<exe 폴더>\out` | 벤치마크 데이터 루트 폴더 |
| `--runs <n>` | `5` | 측정 회차 수 (`run 0` 워밍업 제외) |
| `--pages <n>` | `30` | 다중 페이지 대상의 기본 장 넘김 횟수 (`avif`/`jxl`은 10, `heic`은 9, `huge`/`heic48`은 0 고정) |
| `--only <a,b>` | 전체 | 쉼표로 구분한 대상 필터 (여러 번 지정 가능, `\`/`/` 및 대소문자 무시) |
| `--csv <path>` | `<exe 폴더>\result.csv` | 결과 누적 저장 CSV 경로 |
| `--timeout-ms <ms>` | `30000` | 첫 표시 대기 제한 시간(ms) |

### 데이터 배치 (`out/`)

거대 단일 파일이 이웃 장 미리 읽기에 섞여 메모리가 부풀려지지 않도록 `huge`와 `heic48`은 각각 별도 하위 폴더에 둠.

- `out\photos\001.jpg`, `out\manga\001.jpg`, `out\manga_png\001.png`
- `out\avif\000.avif`, `out\jxl\000.jxl`
- `out\heic\01_iphone.heic` (10장, 동일 그림 752×510 및 알파 스텝 샘플이 연속되지 않게 번호 정렬)
- `out\heic48\heic_48mp.heic` (단독 폴더)
- `out\huge\huge_12000x9000.jpg` (단독 폴더)
- `out\raw\01.nef` … `07.*` (카메라 RAW 7장)
- `out\manga.cbz`, `out\manga.cb7`, `out\manga.cbt`, `out\manga_png.cbz`, `out\photos.zip`

---

## 측정 원리

1. **시작 기준 (`t0`)**
   - `QueryPerformanceCounter`(QPC)와 `GetSystemTimePreciseAsFileTime`을 여러 번 브래킷 측정해 가장 좁은 구간으로 시간축 앵커를 보정함.
   - `CreateProcessW`로 뷰어를 띄운 뒤 `GetProcessTimes`의 프로세스 생성 시각(`FILETIME`)을 QPC 시간축으로 환산해 `t0`로 사용(시계 점프 등 1초 이상 어긋나면 `CreateProcessW` 직전 QPC로 폴백).
2. **화면 변화 감지 (DXGI Desktop Duplication)**
   - `IDXGIOutput1::DuplicateOutput` + `AcquireNextFrame`으로 DWM 합성 프레임의 `LastPresentTime`(QPC 단위)과 dirty/move 사각형을 받음.
   - `LastPresentTime == 0`(커서 이동만)인 프레임과 뷰어 **클라이언트 영역**과 겹치지 않는 변화(제목줄·테두리·작업표시줄 등)는 무시.
   - 클라이언트 영역과 겹치면 중앙 `160×160` 패치만 작은 `D3D11_USAGE_STAGING` 텍스처로 복사해 실제 픽셀 변화(`mean_abs_diff > 2.0`)를 확인.
   - `EnumWindows`로 보이고 크기(≥50×50)가 있으며 소유자·`WS_EX_TOOLWINDOW`·`WS_EX_TRANSPARENT`가 아닌 최상위 창만 선택해 숨은 0×0·투명 보조 창(전체화면 전환 커튼 등)을 회피.
3. **첫 표시 (`first_ms`)**
   - 단색 로딩 배경(`RGB 범위 ≤ 40`)만으로 조기 확정하지 않고, 실제 그림 콘텐츠(`RGB 범위 > 40`)가 나타난 뒤 클라이언트 영역이 **1초간 추가 변화 없을 때**의 마지막 변화 시각(`last_change_ms`)을 첫 표시로 확정.
   - 초기 프레임과 중간 변화 시각들도 `first_change_ms`, `last_change_ms`, `change_times_ms` 열에 기록.
4. **창 애니메이션 비활성화·복원**
   - 시작 시 `SystemParametersInfoW`로 `SPI_SETANIMATION`(`iMinAnimate = 0`)과 `SPI_SETCLIENTAREAANIMATION`(`false`)을 끔(`SPIF_SENDCHANGE`, 레지스트리 영구 기록 안 함).
   - 정상 종료(`Drop`), `Ctrl+C`/`Ctrl+Break`/창 닫기(`SetConsoleCtrlHandler`), 패닉(`panic::set_hook`, `panic = "unwind"`) 모든 경로에서 원래 설정으로 복원.
5. **창 크기 통일**
   - 측정 회차(1..N)에서는 열린 창을 강제 리사이즈하지 않음.
   - 대신 `run 0`(워밍업)에서 창을 `(100, 100) 1280×900`으로 배치한 뒤 **`WM_CLOSE`로 정상 종료**해 뷰어가 창 위치·크기를 자체 설정에 저장하게 함.
   - 이후 회차는 실제 창 크기를 검사만 하며, 허용 오차(±16px)를 벗어나면 `win_size_warn` 열과 stderr에 경고를 남김.
   - 각 회차 종료도 `WM_CLOSE` 우선, 3초 내 종료되지 않을 때만 `TerminateProcess`로 강제 종료.
6. **장 넘김 (`page_median_ms` / `page_settle_median_ms`)**
   - `AttachThreadInput` + `BringWindowToTop` + `SetForegroundWindow`로 포커스를 확보(실패 시 700ms 이상 간격으로 제목줄 클릭; Alt 키는 사용하지 않음).
   - `SendInput`으로 `→`(`VK_RIGHT`, 확장키) 전송 직전 QPC를 기록하고, 클라이언트 영역 픽셀이 바뀐 첫 프레임의 `LastPresentTime`까지를 장 넘김 지연으로 기록.
   - 이어서 150ms간 추가 변화가 없을 때까지 지켜보며 최종 안정 시각(`page_settle_*`)도 별도 기록.
   - 3초 내 변화가 없으면 실패 1회로 집계하고, **3연속 실패** 시 해당 회차 장 넘김을 중단.
7. **메모리 (`ws_mb`, `peak_mb`, `private_mb` + `first_*`)**
   - 실행 파일 이름이 같은 모든 프로세스(`CreateToolhelp32Snapshot`)의 `PROCESS_MEMORY_COUNTERS_EX`(`WorkingSetSize`, `PeakWorkingSetSize`, `PrivateUsage`)를 합산.
   - 첫 표시 직후(`first_ws_mb`, `first_peak_mb`, `first_private_mb`)와 장 넘김 완료 후(`ws_mb`, `peak_mb`, `private_mb`) 두 시점 모두 기록.

---

## CSV 출력 열

앞 10개 열은 기존 `bench.ps1`의 `result.csv`와 동일한 이름·순서를 유지하고 뒤에 상세 열을 추가함:

| 열 | 설명 |
|---|---|
| `viewer`, `target`, `run` | 뷰어 이름, 대상 경로, 회차 번호(1..N) |
| `first_ms` | `t0`부터 최종 안정 표시 시각(ms, 실패·시간 초과 시 빈 값) |
| `page_median_ms`, `page_max_ms`, `page_fail` | 장 넘김 첫 반응 지연 중앙값/최댓값(ms), 실패 수 |
| `ws_mb`, `peak_mb`, `private_mb` | 장 넘김 후(종료 직전) 프로세스 합계 메모리(MiB) |
| `first_change_ms`, `last_change_ms`, `change_times_ms` | 첫 변화·마지막 변화·전체 변화 시각 목록(`;` 구분, ms) |
| `page_settle_median_ms`, `page_settle_max_ms` | 장 넘김 최종 안정(점진/고품질 리사이즈 완료)까지 중앙값/최댓값(ms) |
| `first_ws_mb`, `first_peak_mb`, `first_private_mb` | 첫 표시 직후 프로세스 합계 메모리(MiB) |
| `win_rect`, `win_size_warn` | 실제 창 사각형 `WxH@(X;Y)`, `1280×900`±16px 불일치 경고 |

---

## 한계 및 주의사항

- **모니터 주사율 단위 정밀도**: `LastPresentTime`은 DWM 컴포지터 프레젠트 시각이므로 모니터 주사율(60Hz ≈ 16.7ms, 144Hz ≈ 6.9ms) 단위로 양자화됨.
- **측정 중 입력 금지**: 마우스 이동은 무시되지만 클릭·키보드 입력·알림 팝업·화면 보호기는 포커스나 클라이언트 영역을 가려 결과를 오염시킴. 터미널 창도 `(100,100)~(1380,1000)` 영역을 가리지 않도록 치우거나 뷰어 아래에 두는 편이 좋음.
- **DXGI 환경 제약**: 원격 데스크톱(RDP), 세션 0, UAC 보안 데스크톱, 화면 잠금 상태에서는 `DuplicateOutput`이 실패하거나 `DXGI_ERROR_ACCESS_LOST`가 발생함. 로컬 대화형 데스크톱에서 실행할 것.
- **창 크기를 저장하지 않는 뷰어**: 일부 뷰어는 `WM_CLOSE` 시 창 크기를 저장하지 않거나 이미지 크기에 맞춰 창 크기를 자동 조절하는 설정이 켜져 있을 수 있음. `win_size_warn` 경고가 뜨면 뷰어 설정에서 "마지막 창 크기 기억 / 이미지에 창 맞춤 해제"를 먼저 맞춰둘 것.
- **`GetProcessTimes` 생성 시각**: 커널이 기록하는 프로세스 생성 시각의 갱신 주기(환경에 따라 시스템 타이머 틱) 영향으로 수 ms 오차가 생길 수 있음.
- **100% 단색 테스트 이미지**: 중앙 `160×160` 픽셀의 RGB 범위가 40 이하인 순수 단색 이미지는 로딩 배경과 구분되지 않아 시간 초과될 수 있음(현재 벤치마크 세트는 모두 노이즈·사진·그리드 패턴 포함).

---

## Windows 실행 전 확인 체크리스트

실제 Windows 환경에서 처음 실행하기 전에 아래 항목을 순서대로 확인할 것:

- [ ] **로컬 데스크톱 세션**에서 실행 중인가? (RDP/잠금 화면/UAC 프롬프트 상태가 아닌지 확인)
- [ ] **배율(DPI) 및 모니터 배치**: 주 모니터 해상도가 `1380×1000` 이상인지 확인 (`(100,100) 1280×900` 창이 화면 밖으로 잘리지 않게)
- [ ] **단독 1회 스모크 테스트**: 먼저 `--runs 1 --pages 5 --only photos\001.jpg`로 실행해 다음을 확인
  - [ ] `DuplicateOutput` 및 `AcquireNextFrame` 오류 없이 동작하는가
  - [ ] `run 0`에서 창이 `(100,100) 1280×900`으로 이동·크기 조정된 뒤 `WM_CLOSE`로 정상 종료되는가
  - [ ] `run 1`에서 강제 리사이즈 없이 `win_rect`가 `1280x900` 부근이고 `win_size_warn`이 비어 있는가
  - [ ] `first_ms`가 기존 350ms 바닥값에서 벗어나 합리적인 수치(예: 빠른 로컬 JPG는 수십~백 수십 ms)로 나오는가
  - [ ] `page_fail`이 0이고 `page_median_ms`, `page_settle_median_ms`가 정상 기록되는가
  - [ ] `first_peak_mb` / `peak_mb` / `private_mb`가 0이 아닌 실제 값으로 기록되는가
- [ ] **창 애니메이션 복원 확인**: 실행 종료 후(그리고 테스트 도중 `Ctrl+C`로 중단한 직후에도) Windows 창 최소화/열기 애니메이션이 원래 설정대로 복원되는지 확인
- [ ] **데이터 폴더 확인**: `out\huge\huge_12000x9000.jpg`, `out\heic48\heic_48mp.heic`가 각각 단독 폴더에 있고 `out\` 루트에 남아 있지 않은지 확인
- [ ] **기존 `result.csv` 분리**: 열 개수가 늘어났으므로(10열 → 20열) 기존 `bench.ps1`으로 만든 `result.csv`와 섞이지 않게 백업하거나 `--csv viewbench_result.csv`로 새 파일 지정
- [ ] **비교 뷰어 설정 통일**: 다른 뷰어 측정 전 "창 크기를 이미지에 맞춤"을 끄고 "마지막 창 크기 기억"이 켜져 있는지 확인 (측정 중 `win_size_warn` 발생 여부 확인)
