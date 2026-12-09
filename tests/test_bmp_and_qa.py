"""Automated tests for BMP bit-depth export, read-back, polarity, QA diagnostics, and real data."""

from __future__ import annotations

from pathlib import Path

import ezdxf
import numpy as np
from PIL import Image
import pytest

from uv_mask_converter.bmp_exporter import export_bmp, read_bmp_header
from uv_mask_converter.cad_reader import read_dxf
from uv_mask_converter.config import MachineConfig
from uv_mask_converter.image_analysis import analyze_bmp, analyze_mask_array, compare_bmps
from uv_mask_converter.rasterizer import rasterize_document


def _make_sample_dxf(tmp_path: Path) -> Path:
    doc = ezdxf.new("R2018")
    msp = doc.modelspace()
    # Two squares placed asymmetrically to verify flips & rotations too.
    msp.add_lwpolyline([(2, 4), (7, 4), (7, 9), (2, 9)], close=True)
    msp.add_lwpolyline([(18, 12), (23, 12), (23, 17), (18, 17)], close=True)
    path = tmp_path / "sample.dxf"
    doc.saveas(str(path))
    return path


@pytest.mark.parametrize("bit_depth", [1, 8, 24])
@pytest.mark.parametrize("invert_polarity", [False, True])
def test_bmp_export_bit_depths_polarity_and_readback(
    tmp_path: Path, bit_depth: int, invert_polarity: bool
) -> None:
    dxf_path = _make_sample_dxf(tmp_path)
    cad = read_dxf(dxf_path)
    # Non-multiple-of-8 width (37) stresses BMP 4-byte row stride padding across 1/8/24-bit formats.
    cfg = MachineConfig(
        image_width=37,
        image_height=29,
        pixel_size_x_um=1.0,
        pixel_size_y_um=1.0,
        origin_mode="wcs",
        bit_depth=bit_depth,
        invert_polarity=invert_polarity,
    )
    res = rasterize_document(cad, cfg)
    out_bmp = tmp_path / f"mask_{bit_depth}b_inv{int(invert_polarity)}.bmp"
    rep = export_bmp(res.intensity_image, out_bmp, cfg, verify_readback=True)

    assert rep.readback_verified is True
    assert rep.bit_depth == bit_depth
    assert rep.header.compression == 0
    assert rep.unique_values_readback == [0, 255]

    qa = analyze_bmp(
        out_bmp,
        foreground_is_bright=not invert_polarity,
        expected_component_count=2,
        expected_square_side_px=5,
    )
    assert qa.strictly_binary
    assert qa.grayscale_intermediate_pixel_count == 0
    assert qa.perfect_square_count == 2
    assert qa.missing_corner_component_count == 0


@pytest.mark.parametrize("rotation_deg", [0, 90, 180, 270])
def test_lossless_orientation_flips_and_rotations(tmp_path: Path, rotation_deg: int) -> None:
    dxf_path = _make_sample_dxf(tmp_path)
    cad = read_dxf(dxf_path)
    cfg = MachineConfig(
        image_width=32,
        image_height=24,
        pixel_size_x_um=1.0,
        pixel_size_y_um=1.0,
        origin_mode="wcs",
        flip_horizontal=True,
        flip_vertical=False,
        rotation_deg=rotation_deg,
    )
    res = rasterize_document(cad, cfg)
    expected_shape = (32, 24) if rotation_deg in (90, 270) else (24, 32)
    assert res.foreground_mask.shape == expected_shape
    qa = analyze_mask_array(res.intensity_image, expected_component_count=2, expected_square_side_px=5)
    assert qa.perfect_square_count == 2
    assert qa.strictly_binary


def test_qa_detects_blurred_edges_missing_corners_and_compares_bmps(tmp_path: Path) -> None:
    # Clean binary BMP with one 10x10 square.
    clean = np.zeros((32, 32), dtype=np.uint8)
    clean[10:20, 10:20] = 255
    clean_path = tmp_path / "clean.bmp"
    Image.fromarray(clean).save(clean_path, format="BMP")

    # Degraded AutoCAD-like BMP: blurred edges (grayscale 128) + missing corners.
    degraded = clean.copy()
    degraded[10, 10] = 0      # missing top-left corner
    degraded[19, 19] = 0      # missing bottom-right corner
    degraded[9, 10:20] = 128  # anti-aliased gray halo
    degraded_path = tmp_path / "degraded.bmp"
    Image.fromarray(degraded).save(degraded_path, format="BMP")

    comp = compare_bmps(degraded_path, clean_path, foreground_is_bright=True)
    assert comp["original"]["strictly_binary"] is False
    assert comp["original"]["grayscale_intermediate_pixel_count"] == 10
    assert comp["original"]["missing_corner_component_count"] == 1
    assert comp["converted"]["strictly_binary"] is True
    assert comp["converted"]["grayscale_intermediate_pixel_count"] == 0
    assert comp["converted"]["perfect_square_count"] == 1
    assert comp["comparison"]["grayscale_intermediate_delta"] == -10
    assert comp["comparison"]["pixel_diff_count"] == 12


def test_real_generated_bmp_outputs_and_dxf_metadata() -> None:
    """Verify the actual converted BMP outputs from data/pattern_final_3.dxf and pattern_final_5.dxf."""
    root = Path(__file__).resolve().parent.parent
    bmp3 = root / "output" / "pattern_final_3_1bit.bmp"
    bmp5 = root / "output" / "pattern_final_5_1bit.bmp"
    if not (bmp3.is_file() and bmp5.is_file()):
        pytest.skip("Generated output BMPs not present.")

    for bmp_path, exp_squares, exp_side, exp_pitch in [
        (bmp3, 639_620, 3, 9),
        (bmp5, 230_256, 5, 15),
    ]:
        hdr = read_bmp_header(bmp_path)
        assert hdr.width == 7200 and hdr.height == 7200
        assert hdr.bit_depth == 1 and hdr.compression == 0

        qa = analyze_bmp(bmp_path, foreground_is_bright=True)
        assert qa.strictly_binary
        assert qa.grayscale_intermediate_pixel_count == 0
        assert qa.perfect_square_count == exp_squares
        assert qa.connected_component_count == exp_squares + 1  # +1 for the fused digit label
        assert qa.dominant_component_size_px == (exp_side, exp_side)
        assert qa.pitch_x_px_unique == [exp_pitch]
        assert qa.pitch_y_px_unique == [exp_pitch]
