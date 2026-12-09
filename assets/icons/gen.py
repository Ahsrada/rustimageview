#!/usr/bin/env python3
"""아이콘 생성: SVG 작성 → rsvg-convert로 크기별 PNG → PNG를 담은 ICO.
필요: rsvg-convert, Noto Sans 글꼴. 결과물(.svg/.ico/app.png)은 저장소에 커밋되어 있어
빌드에는 필요 없음. 디자인을 바꿀 때만 실행:  python3 assets/icons/gen.py
"""
import os
import subprocess
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
FONT = "Noto Sans, Liberation Sans, sans-serif"
PURPLE = ("#a78bfa", "#6d28d9", "#3b0764")  # 밝음, 기본, 어두움
RUST = "#f74c00"  # Rust 로고 주황

IMAGE_EXTS = ["jpg", "png", "gif", "webp", "avif", "jxl", "bmp", "tiff", "ico", "tga",
              "dds", "exr", "hdr", "pnm", "qoi", "svg"]
ARCHIVE_EXTS = ["cbz", "cb7", "cbt"]

# 본체 아이콘: 보라 그라데이션 + 사진 프레임(산, Rust 주황 해) + R'Img
def app_svg(text: bool) -> str:
    frame_y, frame_h = (40, 120) if text else (52, 152)
    mtn_base = frame_y + frame_h - 10
    t = f'''<text x="128" y="226" text-anchor="middle" font-family="{FONT}" font-weight="900"
      font-size="64" fill="#fff" letter-spacing="-1">R<tspan fill="{RUST}">'</tspan>Img</text>''' if text else ""
    return f'''<svg xmlns="http://www.w3.org/2000/svg" width="256" height="256" viewBox="0 0 256 256">
  <defs><linearGradient id="g" x1="0" y1="0" x2="1" y2="1">
    <stop offset="0" stop-color="{PURPLE[0]}"/><stop offset=".55" stop-color="{PURPLE[1]}"/><stop offset="1" stop-color="{PURPLE[2]}"/>
  </linearGradient>
  <clipPath id="c"><rect x="44" y="{frame_y}" width="168" height="{frame_h}" rx="14"/></clipPath></defs>
  <rect x="8" y="8" width="240" height="240" rx="56" fill="url(#g)"/>
  <rect x="44" y="{frame_y}" width="168" height="{frame_h}" rx="14" fill="#1e0b3d" fill-opacity=".35"/>
  <g clip-path="url(#c)">
    <circle cx="166" cy="{frame_y + frame_h * .32}" r="{frame_h * .14}" fill="{RUST}"/>
    <path d="M44 {mtn_base} L100 {frame_y + frame_h * .38} L136 {frame_y + frame_h * .72} L158 {frame_y + frame_h * .55} L212 {mtn_base} L212 {frame_y + frame_h} L44 {frame_y + frame_h} Z" fill="#fff"/>
  </g>
  <rect x="44" y="{frame_y}" width="168" height="{frame_h}" rx="14" fill="none" stroke="#fff" stroke-width="10"/>
  {t}
</svg>'''

# 포맷 아이콘: 직사각형 프레임 안에 확장자명 (만화 압축파일은 Rust 주황 프레임)
def ext_svg(ext: str, color: str) -> str:
    size = {3: 70, 4: 50}.get(len(ext), 70)
    return f'''<svg xmlns="http://www.w3.org/2000/svg" width="256" height="256" viewBox="0 0 256 256">
  <rect x="40" y="16" width="176" height="224" rx="18" fill="#faf7ff" stroke="{color}" stroke-width="14"/>
  <rect x="40" y="176" width="176" height="64" rx="18" fill="{color}"/>
  <rect x="40" y="176" width="176" height="20" fill="{color}"/>
  <text x="128" y="{96 + size * .36}" text-anchor="middle" font-family="{FONT}" font-weight="900"
    font-size="{size}" fill="{color}" letter-spacing="-1">{ext.upper()}</text>
  <text x="128" y="221" text-anchor="middle" font-family="{FONT}" font-weight="700"
    font-size="30" fill="#fff">R<tspan fill="#fed7aa">'</tspan>Img</text>
</svg>'''


def write_ico(pngs, out):
    """크기별 PNG를 그대로 담은 ICO (Vista+ 지원). BMP로 넣으면 아이콘 하나가 ~370KB라 exe가 커짐."""
    import struct
    head = struct.pack("<HHH", 0, 1, len(pngs))
    offset = 6 + 16 * len(pngs)
    entries, data = b"", b""
    for png in pngs:
        w, h = struct.unpack(">II", png[16:24])  # IHDR
        entries += struct.pack("<BBBBHHII", w % 256, h % 256, 0, 0, 1, 32, len(png), offset + len(data))
        data += png
    with open(out, "wb") as f:
        f.write(head + entries + data)


def render(svgs_by_size, out_ico, out_png=None):
    """svgs_by_size: [(크기 목록, svg 문자열)] → 크기별 PNG를 모아 ICO 하나로"""
    with tempfile.TemporaryDirectory() as tmp:
        pngs = []
        for sizes, svg in svgs_by_size:
            src = os.path.join(tmp, f"{len(pngs)}.svg")
            with open(src, "w") as f:
                f.write(svg)
            for s in sizes:
                png = os.path.join(tmp, f"{s}.png")
                subprocess.run(["rsvg-convert", "-w", str(s), "-h", str(s), "-o", png, src], check=True)
                pngs.append(png)
        write_ico([open(p, "rb").read() for p in pngs], out_ico)
        if out_png:
            subprocess.run(["rsvg-convert", "-w", "256", "-h", "256", "-o", out_png, src], check=True)


def main():
    out = os.path.join(HERE, "out")
    os.makedirs(out, exist_ok=True)
    big, small = app_svg(True), app_svg(False)
    for name, svg in [("app", big), ("app-small", small)]:
        with open(os.path.join(HERE, f"{name}.svg"), "w") as f:
            f.write(svg)
    # 작은 크기에선 글자가 뭉개지므로 글자 없는 버전 사용
    render([([16, 24, 32], small), ([48, 64, 128, 256], big)], os.path.join(out, "app.ico"), os.path.join(out, "app.png"))
    for ext in IMAGE_EXTS + ARCHIVE_EXTS:
        color = RUST if ext in ARCHIVE_EXTS else PURPLE[1]
        render([([16, 24, 32, 48, 64, 128, 256], ext_svg(ext, color))], os.path.join(out, f"{ext}.ico"))
    print("ok:", len(IMAGE_EXTS + ARCHIVE_EXTS) + 1, "icons →", out)


if __name__ == "__main__":
    main()
