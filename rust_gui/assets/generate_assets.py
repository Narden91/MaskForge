"""Generate MaskForge Windows icon (.ico) and 96x96 premultiplied BGRA asset from logo.png."""

from __future__ import annotations

from pathlib import Path
import numpy as np
from PIL import Image

ICO_SIZES = [16, 24, 32, 48, 64, 128, 256]

# Measured outer rounded-rectangle boundary of logo.png (1254x1254):
# Bright rim begins at x=7..1245, y=6..1246 with circular corner radius R=260 px.
SQUIRCLE_X0 = 7.5
SQUIRCLE_Y0 = 6.5
SQUIRCLE_X1 = 1245.5
SQUIRCLE_Y1 = 1246.5
SQUIRCLE_RADIUS = 260.0
FEATHER_PX = 1.5


def squircle_alpha_mask(w: int, h: int, x0: float, y0: float, x1: float, y1: float, radius: float, feather: float) -> np.ndarray:
    xs = np.arange(w, dtype=np.float32)[None, :] + 0.5
    ys = np.arange(h, dtype=np.float32)[:, None] + 0.5

    cx = 0.5 * (x0 + x1)
    cy = 0.5 * (y0 + y1)
    hx = 0.5 * (x1 - x0) - radius
    hy = 0.5 * (y1 - y0) - radius

    qx = np.abs(xs - cx) - hx
    qy = np.abs(ys - cy) - hy

    ox = np.maximum(qx, 0.0)
    oy = np.maximum(qy, 0.0)
    outside_dist = np.sqrt(ox * ox + oy * oy)
    inside_dist = np.minimum(np.maximum(qx, qy), 0.0)
    sdf = outside_dist + inside_dist - radius

    return np.clip(0.5 - sdf / feather, 0.0, 1.0)


def build_masked_source(logo_path: Path) -> Image.Image:
    src = Image.open(logo_path).convert("RGB")
    w, h = src.size
    if (w, h) != (1254, 1254):
        raise ValueError(f"Expected 1254x1254 logo.png, got {w}x{h}")

    rgb = np.asarray(src, dtype=np.float32)
    alpha = squircle_alpha_mask(
        w,
        h,
        SQUIRCLE_X0,
        SQUIRCLE_Y0,
        SQUIRCLE_X1,
        SQUIRCLE_Y1,
        SQUIRCLE_RADIUS,
        FEATHER_PX,
    )

    # Un-premultiply rim pixels slightly where original black background dimmed the border,
    # while zeroing RGB cleanly in fully transparent corner regions.
    unpremul_denom = np.where(alpha > 0.0, np.maximum(alpha, 0.35), 1.0)[..., None]
    rgb_clean = np.where(alpha[..., None] > 0.0, np.clip(rgb / unpremul_denom, 0.0, 255.0), 0.0)

    rgba = np.zeros((h, w, 4), dtype=np.uint8)
    rgba[..., :3] = np.rint(rgb_clean).astype(np.uint8)
    rgba[..., 3] = np.rint(alpha * 255.0).astype(np.uint8)
    return Image.fromarray(rgba, mode="RGBA")


def resize_rgba_premul(img: Image.Image, size: int) -> Image.Image:
    # Pillow resizes RGBA in premultiplied alpha when using LANCZOS, avoiding dark halos.
    resized = img.resize((size, size), Image.Resampling.LANCZOS)
    arr = np.asarray(resized, dtype=np.uint8).copy()

    # Eliminate Lanczos alpha ringing outside/inside the scaled squircle boundary
    scale = size / 1254.0
    target_alpha = squircle_alpha_mask(
        size,
        size,
        SQUIRCLE_X0 * scale,
        SQUIRCLE_Y0 * scale,
        SQUIRCLE_X1 * scale,
        SQUIRCLE_Y1 * scale,
        SQUIRCLE_RADIUS * scale,
        max(1.0, FEATHER_PX * scale),
    )
    a_u8 = np.rint(target_alpha * 255.0).astype(np.uint8)
    arr[..., 3] = np.where(a_u8 == 0, 0, np.where(a_u8 == 255, 255, np.minimum(arr[..., 3], a_u8)))
    arr[arr[..., 3] == 0, :3] = 0
    return Image.fromarray(arr, mode="RGBA")


def to_premultiplied_bgra_bytes(img: Image.Image) -> bytes:
    rgba = np.asarray(img, dtype=np.float32)
    alpha = rgba[..., 3:4] / 255.0
    r = np.rint(rgba[..., 0:1] * alpha).astype(np.uint8)
    g = np.rint(rgba[..., 1:2] * alpha).astype(np.uint8)
    b = np.rint(rgba[..., 2:3] * alpha).astype(np.uint8)
    a = np.rint(rgba[..., 3:4]).astype(np.uint8)
    # Clamp RGB <= A strictly for Win32 AlphaBlend (AC_SRC_ALPHA)
    r = np.minimum(r, a)
    g = np.minimum(g, a)
    b = np.minimum(b, a)
    bgra = np.concatenate([b, g, r, a], axis=2)
    return bgra.tobytes()


def main() -> None:
    assets_dir = Path(__file__).resolve().parent
    repo_root = assets_dir.parents[1]
    logo_path = repo_root / "logo.png"

    masked = build_masked_source(logo_path)

    # Build multi-resolution ICO with explicit per-size Lanczos downsampling
    ico_frames = [resize_rgba_premul(masked, s) for s in reversed(ICO_SIZES)]
    ico_path = assets_dir / "maskforge.ico"
    ico_frames[0].save(
        ico_path,
        format="ICO",
        append_images=ico_frames[1:],
    )

    # Build 96x96 premultiplied BGRA asset for Win32 AlphaBlend
    logo_96 = resize_rgba_premul(masked, 96)
    bgra_bytes = to_premultiplied_bgra_bytes(logo_96)
    if len(bgra_bytes) != 96 * 96 * 4:
        raise RuntimeError(f"Unexpected BGRA byte length: {len(bgra_bytes)}")
    bgra_path = assets_dir / "logo_96.bgra"
    bgra_path.write_bytes(bgra_bytes)

    print(f"Generated {ico_path} ({ico_path.stat().st_size} bytes)")
    print(f"Generated {bgra_path} ({bgra_path.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
