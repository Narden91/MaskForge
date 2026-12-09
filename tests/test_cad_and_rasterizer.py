"""Automated tests for CAD extraction, coordinate discretization, and binary rasterization."""

from __future__ import annotations

import math
from pathlib import Path

import ezdxf
import numpy as np
import pytest

from uv_mask_converter.cad_reader import read_dxf
from uv_mask_converter.config import MachineConfig
from uv_mask_converter.image_analysis import analyze_mask_array
from uv_mask_converter.rasterizer import rasterize_document


def _add_rect(msp, x0: float, y0: float, w: float, h: float, layer: str = "0", color: int | None = None):
    attrs = {"layer": layer}
    if color is not None:
        attrs["color"] = color
    msp.add_lwpolyline(
        [(x0, y0), (x0 + w, y0), (x0 + w, y0 + h), (x0, y0 + h)],
        close=True,
        dxfattribs=attrs,
    )


def _save_dxf(doc, path: Path) -> Path:
    doc.saveas(str(path))
    return path


def test_single_square_exact_inclusive_indexing(tmp_path: Path) -> None:
    doc = ezdxf.new("R2018")
    doc.header["$INSUNITS"] = 13  # micrometers
    # 20x20 square with bottom-left at (10, 30) in 100x100 window (Y-up).
    # In Y-down bitmap (H=100), y in [30, 50] maps to rows [50, 69] inclusive, cols [10, 29] inclusive.
    _add_rect(doc.modelspace(), 10.0, 30.0, 20.0, 20.0)
    dxf_path = _save_dxf(doc, tmp_path / "single.dxf")

    cad_fast = read_dxf(dxf_path, parser="fast")
    cad_ez = read_dxf(dxf_path, parser="ezdxf")
    assert np.allclose(cad_fast.rects, cad_ez.rects, atol=1e-12)

    cfg = MachineConfig(
        image_width=100,
        image_height=100,
        pixel_size_x_um=1.0,
        pixel_size_y_um=1.0,
        cad_unit="um",
        origin_mode="wcs",
    )
    res = rasterize_document(cad_fast, cfg)
    mask = res.foreground_mask

    expected = np.zeros((100, 100), dtype=bool)
    expected[50:70, 10:30] = True  # rows 50..69 inclusive, cols 10..29 inclusive
    assert np.array_equal(mask, expected)

    qa = analyze_mask_array(res.intensity_image, expected_component_count=1, expected_square_side_px=20)
    assert qa.strictly_binary
    assert qa.grayscale_intermediate_pixel_count == 0
    assert qa.perfect_square_count == 1
    assert qa.missing_corner_component_count == 0
    assert qa.area_min == 400 and qa.area_max == 400
    assert qa.occupancy_min == 1.0 and qa.aspect_ratio_min == 1.0


@pytest.mark.parametrize("rows,cols,side,pitch", [(5, 6, 4.0, 10.0), (100, 100, 3.0, 6.0)])
def test_regular_and_large_square_arrays(tmp_path: Path, rows: int, cols: int, side: float, pitch: float) -> None:
    doc = ezdxf.new("R2018")
    msp = doc.modelspace()
    for r in range(rows):
        for c in range(cols):
            _add_rect(msp, c * pitch, r * pitch, side, side)
    dxf_path = _save_dxf(doc, tmp_path / f"arr_{rows}x{cols}.dxf")

    cad = read_dxf(dxf_path)
    W = int(cols * pitch) + 10
    H = int(rows * pitch) + 10
    cfg = MachineConfig(
        image_width=W,
        image_height=H,
        pixel_size_x_um=1.0,
        pixel_size_y_um=1.0,
        cad_unit="um",
        origin_mode="bbox_min",
        bbox_margin_x_cad=4.0,
        bbox_margin_y_cad=4.0,
    )
    res = rasterize_document(cad, cfg)
    qa = analyze_mask_array(
        res.intensity_image,
        expected_component_count=rows * cols,
        expected_square_side_px=int(side),
    )
    assert qa.connected_component_count == rows * cols
    assert qa.perfect_square_count == rows * cols
    assert qa.missing_corner_component_count == 0
    assert qa.pitch_x_px_unique == [int(pitch)]
    assert qa.pitch_y_px_unique == [int(pitch)]
    assert qa.spacing_x_px_unique == [int(pitch - side)]
    assert qa.spacing_y_px_unique == [int(pitch - side)]
    assert res.dimensional_report.max_pos_error_x_um == pytest.approx(0.0, abs=1e-12)
    assert res.dimensional_report.max_pos_error_y_um == pytest.approx(0.0, abs=1e-12)


def test_multiple_arrays_layer_selection_and_relative_positions(tmp_path: Path) -> None:
    doc = ezdxf.new("R2018")
    doc.layers.add("ARRAY_A")
    doc.layers.add("ARRAY_B")
    msp = doc.modelspace()

    # Array A on layer ARRAY_A: 2x2 squares of 4x4 at x=[0,10], y=[0,10]
    for r in range(2):
        for c in range(2):
            _add_rect(msp, c * 10.0, r * 10.0, 4.0, 4.0, layer="ARRAY_A")
    # Array B on layer ARRAY_B: 2x2 squares of 6x6 offset by +50 in X
    for r in range(2):
        for c in range(2):
            _add_rect(msp, 50.0 + c * 12.0, r * 12.0, 6.0, 6.0, layer="ARRAY_B")

    dxf_path = _save_dxf(doc, tmp_path / "multi_array.dxf")
    cad = read_dxf(dxf_path)
    assert set(cad.layers_present) == {"ARRAY_A", "ARRAY_B"}

    # All layers together preserve both arrays and relative X gap (50 - 14 = 36 px).
    cfg_all = MachineConfig(image_width=100, image_height=60, pixel_size_x_um=1.0, pixel_size_y_um=1.0, origin_mode="wcs")
    res_all = rasterize_document(cad, cfg_all)
    qa_all = analyze_mask_array(res_all.intensity_image)
    assert qa_all.connected_component_count == 8
    assert qa_all.perfect_square_count == 8
    # Verify exact column of first square in Array B starts at col 50.
    assert res_all.foreground_mask[60 - 6 : 60, 50:56].all()
    assert not res_all.foreground_mask[60 - 6 : 60, 49].any()

    # Filter to ARRAY_A only.
    cfg_a = MachineConfig(
        image_width=100,
        image_height=60,
        pixel_size_x_um=1.0,
        pixel_size_y_um=1.0,
        origin_mode="wcs",
        layers=["ARRAY_A"],
    )
    res_a = rasterize_document(cad, cfg_a)
    qa_a = analyze_mask_array(res_a.intensity_image, expected_component_count=4, expected_square_side_px=4)
    assert qa_a.perfect_square_count == 4
    assert not res_a.foreground_mask[:, 40:].any()


def test_non_integer_side_and_non_integer_pitch_zero_cumulative_drift(tmp_path: Path) -> None:
    doc = ezdxf.new("R2018")
    msp = doc.modelspace()
    # Section 12 benchmark: 15 um squares with 2 um pixel size -> 7.5 theoretical px -> 8 px (16 um).
    # Pitch = 25 um -> 12.5 px -> alternates 12/13 px with zero cumulative drift across 20 columns.
    n_cols = 20
    for c in range(n_cols):
        _add_rect(msp, c * 25.0, 10.0, 15.0, 15.0)
    dxf_path = _save_dxf(doc, tmp_path / "non_int.dxf")

    cad = read_dxf(dxf_path)
    cfg = MachineConfig(
        image_width=300,
        image_height=40,
        pixel_size_x_um=2.0,
        pixel_size_y_um=2.0,
        cad_unit="um",
        origin_mode="wcs",
    )
    res = rasterize_document(cad, cfg)
    dim = res.dimensional_report

    assert len(dim.size_groups) == 1
    sg = dim.size_groups[0]
    assert sg.theoretical_width_px == pytest.approx(7.5)
    assert sg.represented_width_px == 8
    assert sg.represented_width_um == pytest.approx(16.0)
    assert sg.representable_x_options_um == [14.0, 16.0]
    assert sg.min_possible_abs_error_x_um == pytest.approx(1.0)
    assert sg.abs_error_x_um == pytest.approx(1.0)

    assert dim.pitch_x is not None
    assert not dim.pitch_x.is_integer_pixel_pitch
    assert dim.pitch_x.represented_pitch_px_unique == [12, 13]
    # Maximum positional error stays <= 0.5 px (1.0 um) even after 20 columns (no cumulative drift!).
    assert dim.max_pos_error_x_px <= 0.5 + 1e-9
    assert dim.pitch_x.max_cumulative_drift_um <= 1.0 + 1e-9

    # Every single square has identical 8x8 digital dimensions.
    qa = analyze_mask_array(res.intensity_image, expected_component_count=n_cols, expected_square_side_px=8)
    assert qa.perfect_square_count == n_cols


@pytest.mark.parametrize(
    "cad_unit,side_cad,px_um,expected_px",
    [
        ("mm", 0.020, 2.0, 10),     # 20 um / 2 um = 10 px
        ("nm", 10_000.0, 1.0, 10),  # 10 um / 1 um = 10 px
        ("in", 0.001, 2.54, 10),    # 25.4 um / 2.54 um = 10 px
    ],
)
def test_cad_units_negative_coords_and_anisotropic_pixels(
    tmp_path: Path, cad_unit: str, side_cad: float, px_um: float, expected_px: int
) -> None:
    doc = ezdxf.new("R2018")
    # Place square in negative coordinates.
    _add_rect(doc.modelspace(), -5.0 * side_cad, -3.0 * side_cad, side_cad, side_cad)
    dxf_path = _save_dxf(doc, tmp_path / f"unit_{cad_unit}.dxf")

    cad = read_dxf(dxf_path)
    # Test anisotropic Y pixel size = 2 * px_um -> height should be half of width in pixels.
    cfg = MachineConfig(
        image_width=60,
        image_height=60,
        pixel_size_x_um=px_um,
        pixel_size_y_um=2.0 * px_um,
        cad_unit=cad_unit,
        origin_mode="bbox_min",
        bbox_margin_x_cad=side_cad,
        bbox_margin_y_cad=side_cad,
    )
    res = rasterize_document(cad, cfg)
    qa = analyze_mask_array(res.intensity_image, expected_component_count=1)
    assert qa.width_min == expected_px and qa.width_max == expected_px
    assert qa.height_min == expected_px // 2 and qa.height_max == expected_px // 2
    assert qa.occupancy_min == 1.0 and qa.missing_corner_component_count == 0


def test_nested_blocks_minsert_and_rotated_square_not_bboxed(tmp_path: Path) -> None:
    doc = ezdxf.new("R2018")
    doc.layers.add("MASK")

    # Leaf block with a 4x4 square centered at origin on layer "0" (inherits INSERT layer).
    leaf = doc.blocks.new("LEAF_SQ")
    _add_rect(leaf, -2.0, -2.0, 4.0, 4.0, layer="0")

    # Parent block places two LEAF_SQ instances (one scaled 2x -> 8x8, one rotated 45 deg -> diamond).
    parent = doc.blocks.new("GROUP")
    parent.add_blockref("LEAF_SQ", (10.0, 10.0), dxfattribs={"xscale": 2.0, "yscale": 2.0})
    parent.add_blockref("LEAF_SQ", (30.0, 10.0), dxfattribs={"xscale": 3.0, "yscale": 3.0, "rotation": 45.0})

    # Insert GROUP via MINSERT (2 rows x 1 col, spacing 25) on layer "MASK".
    doc.modelspace().add_blockref(
        "GROUP",
        (5.0, 5.0),
        dxfattribs={"layer": "MASK", "row_count": 2, "column_count": 1, "row_spacing": 25.0, "column_spacing": 0.0},
    )
    dxf_path = _save_dxf(doc, tmp_path / "nested.dxf")

    cad = read_dxf(dxf_path)
    assert cad.parser_used == "ezdxf"
    assert cad.rect_count == 2  # Two 8x8 axis-aligned squares
    assert cad.polygon_count == 2  # Two 45-deg rotated 12x12 squares
    assert all(p.is_rotated_rect for p in cad.polygons)
    assert cad.layers_present == ["MASK"]

    cfg = MachineConfig(image_width=80, image_height=80, pixel_size_x_um=1.0, pixel_size_y_um=1.0, origin_mode="wcs")
    res = rasterize_document(cad, cfg)
    qa = analyze_mask_array(res.intensity_image, expected_component_count=4)
    assert qa.strictly_binary
    assert qa.connected_component_count == 4
    # Two axis-aligned 8x8 squares are perfect squares; two 45-deg diamonds MUST NOT have occupancy 1.0 (not bbox-filled!).
    assert qa.perfect_square_count == 2
    assert qa.occupancy_min is not None and qa.occupancy_min < 0.65


def test_boundary_clipping_unsupported_overlaps_touching_and_subpixel(tmp_path: Path) -> None:
    # 1) Boundary clipping + outside + unsupported entities
    doc = ezdxf.new("R2018")
    msp = doc.modelspace()
    _add_rect(msp, 5.0, 5.0, 6.0, 6.0)       # fully inside 30x30
    _add_rect(msp, 27.0, 5.0, 6.0, 6.0)      # clipped on right edge
    _add_rect(msp, 40.0, 5.0, 6.0, 6.0)      # fully outside
    # Unsupported entities: LINE, CIRCLE, open LWPOLYLINE, bulge LWPOLYLINE
    msp.add_line((0, 0), (10, 10))
    msp.add_circle((15, 15), radius=3)
    msp.add_lwpolyline([(0, 0), (5, 0), (5, 5)], close=False)
    msp.add_lwpolyline([(0, 0, 0, 0, 1.0), (4, 0), (4, 4), (0, 4)], close=True)

    dxf_path = _save_dxf(doc, tmp_path / "boundary_unsupp.dxf")
    cad = read_dxf(dxf_path)
    assert cad.unsupported_entities["LINE"] == 1
    assert cad.unsupported_entities["CIRCLE"] == 1
    assert cad.unsupported_entities["OPEN_LWPOLYLINE"] == 1
    assert cad.unsupported_entities["LWPOLYLINE_WITH_BULGE"] == 1

    cfg = MachineConfig(image_width=30, image_height=30, pixel_size_x_um=1.0, pixel_size_y_um=1.0, origin_mode="wcs")
    res = rasterize_document(cad, cfg)
    assert res.dimensional_report.clipped_rects == 1
    assert res.dimensional_report.outside_window_rects == 1
    assert res.dimensional_report.rendered_rects == 2

    # 2) Overlapping squares & edge-touching merged squares
    doc_ov = ezdxf.new("R2018")
    _add_rect(doc_ov.modelspace(), 5.0, 5.0, 6.0, 6.0)
    _add_rect(doc_ov.modelspace(), 9.0, 5.0, 6.0, 6.0)  # overlaps by 2x6 = 12 px
    res_ov = rasterize_document(read_dxf(_save_dxf(doc_ov, tmp_path / "ov.dxf")), cfg)
    assert res_ov.overlapping_rect_pixels == 12
    assert res_ov.overlapping_rect_count == 2

    doc_touch = ezdxf.new("R2018")
    _add_rect(doc_touch.modelspace(), 5.0, 5.0, 5.0, 5.0)
    _add_rect(doc_touch.modelspace(), 10.0, 5.0, 5.0, 5.0)  # zero gap -> edge-touching merge
    res_touch = rasterize_document(read_dxf(_save_dxf(doc_touch, tmp_path / "touch.dxf")), cfg)
    assert res_touch.overlapping_rect_pixels == 0
    assert res_touch.merged_touching_rect_pairs is True

    # 3) Squares below pixel resolution (< 0.5 px)
    doc_sub = ezdxf.new("R2018")
    _add_rect(doc_sub.modelspace(), 5.0, 5.0, 0.4, 0.4)
    cfg_sub = MachineConfig(image_width=20, image_height=20, pixel_size_x_um=1.0, pixel_size_y_um=1.0, origin_mode="wcs")
    res_sub = rasterize_document(read_dxf(_save_dxf(doc_sub, tmp_path / "sub.dxf")), cfg_sub)
    assert res_sub.dimensional_report.subpixel_lost_rects == 1
    assert int(res_sub.foreground_mask.sum()) == 0
