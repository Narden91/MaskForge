"""Uncompressed BMP export (1-bit, 8-bit, 24-bit) with header and pixel read-back checks."""

from __future__ import annotations

from dataclasses import asdict, dataclass
from pathlib import Path
import struct
from typing import Any

import numpy as np
from PIL import Image

from uv_mask_converter.config import MachineConfig

# Raise Pillow's decompression bomb limit for high-resolution UV exposure masks.
Image.MAX_IMAGE_PIXELS = None


@dataclass
class BMPHeaderInfo:
    """Parsed uncompressed Windows BMP file and DIB header fields."""

    signature: str
    file_size_bytes: int
    pixel_data_offset: int
    dib_header_size: int
    width: int
    height: int
    top_down: bool
    planes: int
    bit_depth: int
    compression: int
    image_size_bytes: int
    colors_used: int

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


@dataclass
class BMPExportReport:
    """Result of writing and verifying an uncompressed BMP file."""

    path: str
    bit_depth: int
    width: int
    height: int
    file_size_bytes: int
    header: BMPHeaderInfo
    readback_verified: bool
    unique_values_readback: list[int]
    permitted_values: list[int]

    def to_dict(self) -> dict[str, Any]:
        data = asdict(self)
        data["header"] = self.header.to_dict()
        return data


def read_bmp_header(path: str | Path) -> BMPHeaderInfo:
    """Read raw BMP file header (14 bytes) and BITMAPINFOHEADER (40+ bytes)."""
    bmp_path = Path(path)
    with bmp_path.open("rb") as f:
        header_bytes = f.read(54)
    if len(header_bytes) < 54:
        raise ValueError(f"File too short to be a valid BMP: {bmp_path}")

    sig, file_size, _r1, _r2, data_offset = struct.unpack("<2sIHHI", header_bytes[:14])
    if sig != b"BM":
        raise ValueError(f"Invalid BMP signature {sig!r} in {bmp_path}")

    (
        dib_size,
        width,
        raw_height,
        planes,
        bit_depth,
        compression,
        image_size,
        _xppm,
        _yppm,
        colors_used,
        _colors_important,
    ) = struct.unpack("<IiiHHIIiiII", header_bytes[14:54])

    return BMPHeaderInfo(
        signature=sig.decode("ascii"),
        file_size_bytes=int(file_size),
        pixel_data_offset=int(data_offset),
        dib_header_size=int(dib_size),
        width=int(width),
        height=abs(int(raw_height)),
        top_down=raw_height < 0,
        planes=int(planes),
        bit_depth=int(bit_depth),
        compression=int(compression),
        image_size_bytes=int(image_size),
        colors_used=int(colors_used),
    )


def _encode_bmp_image(intensity: np.ndarray, cfg: MachineConfig) -> tuple[Image.Image, list[int]]:
    """Build a Pillow Image matching the requested bit depth and two-level binary palette."""
    if intensity.ndim != 2 or intensity.dtype != np.uint8:
        raise ValueError(f"Expected 2D uint8 intensity array, got shape={intensity.shape}, dtype={intensity.dtype}")

    fg = cfg.active_foreground_value
    bg = cfg.active_background_value
    uniq = set(np.unique(intensity).tolist())
    if not uniq.issubset({fg, bg}):
        raise ValueError(
            f"Intensity array contains non-binary values {sorted(uniq)}; expected subset of {[bg, fg]}."
        )

    if cfg.bit_depth == 1:
        # 1-bit monochrome BMP strictly encodes 0 (black) and 1 (white).
        # Note: passing mode="1" to Image.fromarray treats the buffer as already
        # bit-packed; passing a bool array without mode (or converting from L
        # with dither=NONE) packs pixels accurately across arbitrary widths.
        hi = max(fg, bg)
        bool_arr = np.ascontiguousarray(intensity == hi, dtype=bool)
        img = Image.fromarray(bool_arr)
        return img, [0, 255]

    if cfg.bit_depth == 8:
        # 8-bit grayscale BMP with identity 256-entry palette and strictly two pixel values.
        img = Image.fromarray(intensity, mode="L")
        return img, sorted({bg, fg})

    if cfg.bit_depth == 24:
        # 24-bit RGB BMP where every pixel is (v, v, v) with v in {bg, fg}.
        rgb = np.repeat(intensity[:, :, None], 3, axis=2)
        img = Image.fromarray(rgb, mode="RGB")
        return img, sorted({bg, fg})

    raise ValueError(f"Unsupported bit_depth {cfg.bit_depth}.")


def read_bmp_as_uint8(path: str | Path) -> tuple[np.ndarray, BMPHeaderInfo]:
    """Read a BMP file and return its decoded array plus raw header metadata.

    - 1-bit BMP -> 2D uint8 array with values in {0, 255}.
    - 8-bit grayscale/palette BMP -> 2D uint8 array if grayscale palette, else 3D RGB.
    - 24-bit BMP -> 3D uint8 (H, W, 3) array.
    """
    bmp_path = Path(path)
    header = read_bmp_header(bmp_path)
    with Image.open(bmp_path) as img:
        if img.mode == "1":
            arr = np.asarray(img, dtype=bool).astype(np.uint8) * np.uint8(255)
        elif img.mode == "L":
            arr = np.asarray(img, dtype=np.uint8)
        elif img.mode == "P":
            # Check whether palette is grayscale (R == G == B for all used entries).
            pal = img.getpalette()
            raw_idx = np.asarray(img, dtype=np.uint8)
            if pal is not None and len(pal) >= 768:
                pal_arr = np.asarray(pal[:768], dtype=np.uint8).reshape(256, 3)
                used = np.unique(raw_idx)
                is_gray = bool(np.all(pal_arr[used, 0] == pal_arr[used, 1]) and np.all(pal_arr[used, 1] == pal_arr[used, 2]))
                if is_gray:
                    arr = pal_arr[raw_idx, 0]
                else:
                    arr = pal_arr[raw_idx]
            else:
                arr = raw_idx
        else:
            arr = np.asarray(img.convert("RGB"), dtype=np.uint8)
    return arr, header


def export_bmp(
    intensity: np.ndarray,
    output_path: str | Path,
    cfg: MachineConfig,
    verify_readback: bool = True,
) -> BMPExportReport:
    """Save an uncompressed BMP exposure mask and verify exact pixel read-back."""
    cfg.validate()
    out_path = Path(output_path)
    out_path.parent.mkdir(parents=True, exist_ok=True)

    img, permitted = _encode_bmp_image(intensity, cfg)
    img.save(out_path, format="BMP")

    header = read_bmp_header(out_path)
    if header.compression != 0:
        raise RuntimeError(f"Exported BMP is compressed (compression={header.compression}); expected BI_RGB (0).")
    if header.bit_depth != cfg.bit_depth:
        raise RuntimeError(f"Exported BMP bit depth {header.bit_depth} != requested {cfg.bit_depth}.")
    if header.width != intensity.shape[1] or header.height != intensity.shape[0]:
        raise RuntimeError(
            f"Exported BMP size {header.width}x{header.height} != expected {intensity.shape[1]}x{intensity.shape[0]}."
        )

    readback_ok = False
    uniq_rb: list[int] = []
    if verify_readback:
        arr_rb, _ = read_bmp_as_uint8(out_path)
        if cfg.bit_depth == 1:
            hi = max(cfg.active_foreground_value, cfg.active_background_value)
            expected = np.where(intensity == hi, np.uint8(255), np.uint8(0))
            if not np.array_equal(arr_rb, expected):
                raise RuntimeError("1-bit BMP read-back pixel matrix does not match intended mask.")
            uniq_rb = sorted(np.unique(arr_rb).tolist())
        elif cfg.bit_depth == 8:
            if not np.array_equal(arr_rb, intensity):
                raise RuntimeError("8-bit BMP read-back pixel matrix does not match intended mask.")
            uniq_rb = sorted(np.unique(arr_rb).tolist())
        elif cfg.bit_depth == 24:
            if arr_rb.ndim != 3 or arr_rb.shape[2] != 3:
                raise RuntimeError(f"24-bit BMP read-back expected 3 channels, got shape {arr_rb.shape}.")
            if not (
                np.array_equal(arr_rb[:, :, 0], intensity)
                and np.array_equal(arr_rb[:, :, 1], intensity)
                and np.array_equal(arr_rb[:, :, 2], intensity)
            ):
                raise RuntimeError("24-bit BMP read-back RGB channels do not match intended mask.")
            uniq_rb = sorted(np.unique(arr_rb[:, :, 0]).tolist())

        if not set(uniq_rb).issubset(set(permitted)):
            raise RuntimeError(
                f"BMP read-back contains unexpected values {uniq_rb}; permitted {permitted}."
            )
        readback_ok = True

    return BMPExportReport(
        path=str(out_path),
        bit_depth=header.bit_depth,
        width=header.width,
        height=header.height,
        file_size_bytes=out_path.stat().st_size,
        header=header,
        readback_verified=readback_ok,
        unique_values_readback=uniq_rb,
        permitted_values=permitted,
    )
