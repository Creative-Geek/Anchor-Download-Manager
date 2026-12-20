# /// script
# requires-python = ">=3.10"
# dependencies = ["cairosvg", "pillow"]
# ///
"""Build the macOS app icon from the brand SVG.

macOS reads a single `.icns` file: the same artwork at ten sizes in one container. This renders
the brand mark to PNGs and packs them, so the Dock icon is generated from the one SVG that the
Windows and Linux packages also use instead of a second copy that drifts.

Run it from anywhere:

    uv run qt-app/assets/brand/make-icns.py

`cairosvg` needs the cairo library. On Windows the pip wheel carries it; on a Mac, `brew
install cairo` first. The generated file is committed, so a release build never needs the tool.
"""

from __future__ import annotations

import io
import struct
from pathlib import Path

import cairosvg
from PIL import Image

# The icns container names each image by type and expects an exact pixel size. The @2x entries
# hold the high-resolution copy of a slot macOS shows at half the pixels.
ICNS_SLOTS: list[tuple[bytes, int]] = [
    (b"icp4", 16),
    (b"icp5", 32),
    (b"icp6", 64),
    (b"ic07", 128),
    (b"ic08", 256),
    (b"ic09", 512),
    (b"ic10", 1024),
    (b"ic11", 32),   # 16@2x
    (b"ic12", 64),   # 32@2x
    (b"ic13", 256),  # 128@2x
    (b"ic14", 512),  # 256@2x
]


def render(svg: Path, pixels: int) -> bytes:
    """Render the SVG square at `pixels` with a transparent background."""
    png = cairosvg.svg2png(url=str(svg), output_width=pixels, output_height=pixels)
    # Normalise to RGBA so every slot has the same shape macOS expects.
    image = Image.open(io.BytesIO(png)).convert("RGBA")
    if image.size != (pixels, pixels):
        image = image.resize((pixels, pixels), Image.LANCZOS)
    out = io.BytesIO()
    image.save(out, format="PNG")
    return out.getvalue()


def build(svg: Path, target: Path) -> None:
    chunks: list[bytes] = []
    for kind, pixels in ICNS_SLOTS:
        png = render(svg, pixels)
        chunks.append(kind + struct.pack(">I", len(png) + 8) + png)
    body = b"".join(chunks)
    target.write_bytes(b"icns" + struct.pack(">I", len(body) + 8) + body)
    print(f"{target}  {len(ICNS_SLOTS)} sizes  {target.stat().st_size} bytes")


if __name__ == "__main__":
    here = Path(__file__).resolve().parent
    # The light artwork: a Dock icon sits on either wallpaper, and the light version is the one
    # with the light panel behind the mark, which reads on both.
    build(here / "anchor-emerald-icon-light.svg", here / "anchor.icns")
