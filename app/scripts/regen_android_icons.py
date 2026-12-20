"""Regenerate Cryochamber Android launcher icons with adaptive-icon safe padding.

Android adaptive icons only show the central 66dp of a 108dp foreground
canvas (launchers crop it to circles, squircles, or rounded squares). The
previous foreground filled ~91% of the canvas, so the logo looked oversized
and its outer ring was clipped. This script rescales the committed master logo
(`icons/source/logo-master.png`, a 932px circular RGBA logo) to:

  * Android adaptive foreground: 54% of canvas (inside the 61% safe zone)
  * Android legacy / round launcher: 76% of canvas

The script only reads the master, so re-running it is idempotent.

Usage (from repo root): python3 app/scripts/regen_android_icons.py
"""

from pathlib import Path

from PIL import Image

ROOT = Path(__file__).resolve().parents[1] / "src-tauri"
ICONS = ROOT / "icons"
MASTER = ICONS / "source" / "logo-master.png"
GEN_RES = ROOT / "gen" / "android" / "app" / "src" / "main" / "res"

ANDROID_FOREGROUND_RATIO = 0.54
ANDROID_LEGACY_RATIO = 0.76


def load_master() -> Image.Image:
    return Image.open(MASTER).convert("RGBA")


# (density, adaptive foreground px, legacy/round launcher px). Every output is
# generated from the master alone; existing files are never read. The 49px
# hdpi legacy size mirrors what `tauri icon` emits and is kept as-is.
DENSITIES = (
    ("mdpi", 108, 48),
    ("hdpi", 162, 49),
    ("xhdpi", 216, 96),
    ("xxhdpi", 324, 144),
    ("xxxhdpi", 432, 192),
)


def place(master: Image.Image, size: int, ratio: float) -> Image.Image:
    canvas = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    d = max(1, round(size * ratio))
    logo = master.resize((d, d), Image.LANCZOS)
    off = (size - d) // 2
    canvas.alpha_composite(logo, (off, off))
    return canvas


def main() -> None:
    master = load_master()
    for res_root in (ICONS / "android", GEN_RES):
        for density, fg_px, legacy_px in DENSITIES:
            out_dir = res_root / f"mipmap-{density}"
            out_dir.mkdir(parents=True, exist_ok=True)
            place(master, fg_px, ANDROID_FOREGROUND_RATIO).save(
                out_dir / "ic_launcher_foreground.png", optimize=True
            )
            legacy = place(master, legacy_px, ANDROID_LEGACY_RATIO)
            for name in ("ic_launcher.png", "ic_launcher_round.png"):
                legacy.save(out_dir / name, optimize=True)


if __name__ == "__main__":
    main()
