"""Pixel-level quality analysis and BMP comparison diagnostics."""

from __future__ import annotations

from collections import Counter
from dataclasses import asdict, dataclass, field
from pathlib import Path
from typing import Any

import numpy as np
from scipy.ndimage import find_objects, label

from uv_mask_converter.bmp_exporter import read_bmp_as_uint8


@dataclass
class ComponentRecord:
    """Measurements for a single connected foreground component."""

    label_id: int
    row_start: int
    col_start: int
    width: int
    height: int
    area: int
    aspect_ratio: float
    occupancy_ratio: float
    corners_present: int  # 0..4
    touches_boundary: bool


@dataclass
class BMPAnalysisReport:
    """Comprehensive pixel-level diagnostic report for a BMP mask."""

    source: str
    width: int
    height: int
    bit_depth: int | None
    compression: int | None
    is_rgb_color_mismatch: bool

    unique_pixel_values: list[int]
    strictly_binary: bool
    grayscale_intermediate_pixel_count: int
    foreground_is_bright: bool
    foreground_pixel_count: int
    background_pixel_count: int
    fill_fraction: float

    connected_component_count: int
    perfect_square_count: int
    missing_corner_component_count: int
    incomplete_occupancy_component_count: int
    non_square_component_count: int
    boundary_touching_component_count: int
    suspected_merged_component_count: int

    dominant_component_size_px: tuple[int, int] | None
    component_size_distribution: list[dict[str, Any]]
    width_min: int | None
    width_max: int | None
    width_median: float | None
    height_min: int | None
    height_max: int | None
    height_median: float | None
    area_min: int | None
    area_max: int | None
    area_median: float | None
    aspect_ratio_min: float | None
    aspect_ratio_max: float | None
    occupancy_min: float | None
    occupancy_max: float | None
    occupancy_mean: float | None

    pitch_x_px_unique: list[int]
    pitch_y_px_unique: list[int]
    spacing_x_px_unique: list[int]
    spacing_y_px_unique: list[int]

    defects: list[str] = field(default_factory=list)
    sample_anomalies: list[ComponentRecord] = field(default_factory=list)

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


def _measure_grid_spacing(
    c0: np.ndarray,
    c1: np.ndarray,
    r0: np.ndarray,
    r1: np.ndarray,
    widths: np.ndarray,
    heights: np.ndarray,
    dominant_w: int,
    dominant_h: int,
) -> tuple[list[int], list[int], list[int], list[int]]:
    """Measure unique integer horizontal/vertical pitches and gaps for array squares."""
    # Restrict spacing stats to components matching the dominant square size.
    sel = (widths == dominant_w) & (heights == dominant_h)
    if np.count_nonzero(sel) < 2:
        return [], [], [], []

    sc0 = c0[sel]
    sr0 = r0[sel]

    uniq_cols = np.unique(sc0)
    uniq_rows = np.unique(sr0)

    pitch_x = sorted(set(np.diff(uniq_cols).astype(int).tolist())) if len(uniq_cols) >= 2 else []
    pitch_y = sorted(set(np.diff(uniq_rows).astype(int).tolist())) if len(uniq_rows) >= 2 else []

    # Filter out large cutout gaps (> 2x minimum step) only when computing normal spacing?
    # Keep all exact unique values reported; spacing = pitch - side.
    spacing_x = [p - dominant_w for p in pitch_x]
    spacing_y = [p - dominant_h for p in pitch_y]
    return pitch_x, pitch_y, spacing_x, spacing_y


def analyze_mask_array(
    arr: np.ndarray,
    source: str = "<array>",
    bit_depth: int | None = None,
    compression: int | None = None,
    foreground_is_bright: bool = True,
    expected_component_count: int | None = None,
    expected_square_side_px: int | None = None,
    max_sample_anomalies: int = 20,
) -> BMPAnalysisReport:
    """Run pixel-level binary, corner, occupancy, and connected-component QA."""
    is_rgb_mismatch = False
    if arr.ndim == 3:
        is_rgb_mismatch = not (
            np.array_equal(arr[:, :, 0], arr[:, :, 1])
            and np.array_equal(arr[:, :, 1], arr[:, :, 2])
        )
        gray = arr[:, :, 0]
    elif arr.ndim == 2:
        gray = arr
    else:
        raise ValueError(f"Expected 2D or 3D image array, got shape {arr.shape}")

    H, W = gray.shape
    uniq_vals = sorted(np.unique(gray).tolist())
    strictly_binary = len(uniq_vals) <= 2 and not is_rgb_mismatch

    if len(uniq_vals) <= 2:
        intermediate_count = 0
        lo = uniq_vals[0] if uniq_vals else 0
        hi = uniq_vals[-1] if uniq_vals else 255
        if len(uniq_vals) == 1:
            # Uniform image: determine whether the single value is foreground or background.
            is_fg_uniform = (uniq_vals[0] >= 128) if foreground_is_bright else (uniq_vals[0] < 128)
            fg_mask = np.full((H, W), is_fg_uniform, dtype=bool)
        else:
            fg_mask = (gray == hi) if foreground_is_bright else (gray == lo)
    else:
        lo, hi = uniq_vals[0], uniq_vals[-1]
        intermediate_mask = (gray > lo) & (gray < hi)
        intermediate_count = int(np.count_nonzero(intermediate_mask))
        thresh = 0.5 * (lo + hi)
        fg_mask = (gray >= thresh) if foreground_is_bright else (gray <= thresh)

    fg_pixels = int(np.count_nonzero(fg_mask))
    total_pixels = H * W
    bg_pixels = total_pixels - fg_pixels
    fill_fraction = fg_pixels / total_pixels if total_pixels > 0 else 0.0

    # 4-connectivity connected components so edge-touching squares register as merged.
    struct4 = np.array([[0, 1, 0], [1, 1, 1], [0, 1, 0]], dtype=np.int8)
    labeled, n_comp = label(fg_mask, structure=struct4)
    n_comp = int(n_comp)

    defects: list[str] = []
    if is_rgb_mismatch:
        defects.append("24-bit image contains colored (R != G or G != B) pixels.")
    if intermediate_count > 0:
        defects.append(
            f"Blurred edges / anti-aliasing detected: {intermediate_count:,} intermediate "
            f"grayscale pixel(s) strictly between {lo} and {hi} (unique values: {len(uniq_vals)})."
        )

    if n_comp == 0:
        if expected_component_count and expected_component_count > 0:
            defects.append(f"Missing geometries: expected {expected_component_count:,} component(s), found 0.")
        return BMPAnalysisReport(
            source=source,
            width=W,
            height=H,
            bit_depth=bit_depth,
            compression=compression,
            is_rgb_color_mismatch=is_rgb_mismatch,
            unique_pixel_values=uniq_vals,
            strictly_binary=strictly_binary,
            grayscale_intermediate_pixel_count=intermediate_count,
            foreground_is_bright=foreground_is_bright,
            foreground_pixel_count=fg_pixels,
            background_pixel_count=bg_pixels,
            fill_fraction=fill_fraction,
            connected_component_count=0,
            perfect_square_count=0,
            missing_corner_component_count=0,
            incomplete_occupancy_component_count=0,
            non_square_component_count=0,
            boundary_touching_component_count=0,
            suspected_merged_component_count=0,
            dominant_component_size_px=None,
            component_size_distribution=[],
            width_min=None,
            width_max=None,
            width_median=None,
            height_min=None,
            height_max=None,
            height_median=None,
            area_min=None,
            area_max=None,
            area_median=None,
            aspect_ratio_min=None,
            aspect_ratio_max=None,
            occupancy_min=None,
            occupancy_max=None,
            occupancy_mean=None,
            pitch_x_px_unique=[],
            pitch_y_px_unique=[],
            spacing_x_px_unique=[],
            spacing_y_px_unique=[],
            defects=defects,
            sample_anomalies=[],
        )

    # Vectorized extraction of bounding boxes, areas, and exact 4-corner completeness.
    slices = find_objects(labeled)
    r0 = np.fromiter((s[0].start for s in slices), dtype=np.int64, count=n_comp)
    r1 = np.fromiter((s[0].stop for s in slices), dtype=np.int64, count=n_comp)
    c0 = np.fromiter((s[1].start for s in slices), dtype=np.int64, count=n_comp)
    c1 = np.fromiter((s[1].stop for s in slices), dtype=np.int64, count=n_comp)

    widths = c1 - c0
    heights = r1 - r0
    areas = np.bincount(labeled.ravel(), minlength=n_comp + 1)[1:].astype(np.int64)
    bbox_areas = widths * heights
    aspect_ratios = widths / heights
    occupancies = areas / bbox_areas

    label_ids = np.arange(1, n_comp + 1, dtype=labeled.dtype)
    tl = labeled[r0, c0] == label_ids
    tr = labeled[r0, c1 - 1] == label_ids
    bl = labeled[r1 - 1, c0] == label_ids
    br = labeled[r1 - 1, c1 - 1] == label_ids
    corners = tl.astype(np.int8) + tr.astype(np.int8) + bl.astype(np.int8) + br.astype(np.int8)

    touches_boundary = (r0 == 0) | (r1 == H) | (c0 == 0) | (c1 == W)

    is_square = widths == heights
    is_full_occ = areas == bbox_areas
    has_all_corners = corners == 4
    is_perfect_square = is_square & is_full_occ & has_all_corners

    perfect_square_count = int(np.count_nonzero(is_perfect_square))
    missing_corner_count = int(np.count_nonzero(~has_all_corners))
    incomplete_occ_count = int(np.count_nonzero(~is_full_occ))
    non_square_count = int(np.count_nonzero(~is_square))
    boundary_count = int(np.count_nonzero(touches_boundary))

    # Dominant component size (width, height) and distribution.
    size_keys = widths * np.int64(H + 1) + heights
    uniq_keys, counts = np.unique(size_keys, return_counts=True)
    order = np.argsort(-counts)
    size_dist: list[dict[str, Any]] = []
    for idx in order[:15]:
        k = int(uniq_keys[idx])
        w_val = int(k // (H + 1))
        h_val = int(k % (H + 1))
        size_dist.append({"width_px": w_val, "height_px": h_val, "count": int(counts[idx])})

    dom_w = size_dist[0]["width_px"]
    dom_h = size_dist[0]["height_px"]
    ref_side = expected_square_side_px if expected_square_side_px else min(dom_w, dom_h)

    # Flag suspected merged components (significantly larger than the dominant square size).
    suspected_merged_mask = (widths >= max(2, int(round(1.5 * ref_side)))) | (
        heights >= max(2, int(round(1.5 * ref_side)))
    )
    if expected_square_side_px is None and dom_w == dom_h and size_dist[0]["count"] == n_comp:
        suspected_merged_count = 0
    else:
        suspected_merged_count = int(np.count_nonzero(suspected_merged_mask))

    pitch_x, pitch_y, spacing_x, spacing_y = _measure_grid_spacing(
        c0, c1, r0, r1, widths, heights, dom_w, dom_h
    )

    # Populate human-readable defect summaries.
    if missing_corner_count > 0:
        defects.append(f"{missing_corner_count:,} component(s) have missing bounding-box corner pixels.")
    if incomplete_occ_count > 0:
        defects.append(
            f"{incomplete_occ_count:,} component(s) have occupancy ratio < 1.0 "
            f"(min occupancy = {float(occupancies.min()):.4f})."
        )
    if non_square_count > 0:
        defects.append(f"{non_square_count:,} component(s) are non-square (width != height).")
    if boundary_count > 0:
        defects.append(f"{boundary_count:,} component(s) touch the image boundary (possibly clipped).")
    if expected_component_count is not None:
        if n_comp < expected_component_count:
            defects.append(
                f"Component count ({n_comp:,}) is lower than expected ({expected_component_count:,}): "
                "possible merged, overlapping, outside, or sub-pixel-lost geometries."
            )
        elif n_comp > expected_component_count:
            defects.append(
                f"Component count ({n_comp:,}) exceeds expected ({expected_component_count:,}): "
                "possible fragmented or extra geometries."
            )
    if expected_square_side_px is not None:
        wrong_size = int(np.count_nonzero((widths != expected_square_side_px) | (heights != expected_square_side_px)))
        if wrong_size > 0:
            defects.append(
                f"{wrong_size:,} component(s) deviate from expected {expected_square_side_px}x{expected_square_side_px} px."
            )

    # Collect a small sample of non-perfect-square components for inspection.
    anomaly_indices = np.flatnonzero(~is_perfect_square)[:max_sample_anomalies]
    samples = [
        ComponentRecord(
            label_id=int(label_ids[i]),
            row_start=int(r0[i]),
            col_start=int(c0[i]),
            width=int(widths[i]),
            height=int(heights[i]),
            area=int(areas[i]),
            aspect_ratio=float(aspect_ratios[i]),
            occupancy_ratio=float(occupancies[i]),
            corners_present=int(corners[i]),
            touches_boundary=bool(touches_boundary[i]),
        )
        for i in anomaly_indices
    ]

    return BMPAnalysisReport(
        source=source,
        width=W,
        height=H,
        bit_depth=bit_depth,
        compression=compression,
        is_rgb_color_mismatch=is_rgb_mismatch,
        unique_pixel_values=uniq_vals,
        strictly_binary=strictly_binary,
        grayscale_intermediate_pixel_count=intermediate_count,
        foreground_is_bright=foreground_is_bright,
        foreground_pixel_count=fg_pixels,
        background_pixel_count=bg_pixels,
        fill_fraction=fill_fraction,
        connected_component_count=n_comp,
        perfect_square_count=perfect_square_count,
        missing_corner_component_count=missing_corner_count,
        incomplete_occupancy_component_count=incomplete_occ_count,
        non_square_component_count=non_square_count,
        boundary_touching_component_count=boundary_count,
        suspected_merged_component_count=suspected_merged_count,
        dominant_component_size_px=(dom_w, dom_h),
        component_size_distribution=size_dist,
        width_min=int(widths.min()),
        width_max=int(widths.max()),
        width_median=float(np.median(widths)),
        height_min=int(heights.min()),
        height_max=int(heights.max()),
        height_median=float(np.median(heights)),
        area_min=int(areas.min()),
        area_max=int(areas.max()),
        area_median=float(np.median(areas)),
        aspect_ratio_min=float(aspect_ratios.min()),
        aspect_ratio_max=float(aspect_ratios.max()),
        occupancy_min=float(occupancies.min()),
        occupancy_max=float(occupancies.max()),
        occupancy_mean=float(occupancies.mean()),
        pitch_x_px_unique=pitch_x,
        pitch_y_px_unique=pitch_y,
        spacing_x_px_unique=spacing_x,
        spacing_y_px_unique=spacing_y,
        defects=defects,
        sample_anomalies=samples,
    )


def analyze_bmp(
    path: str | Path,
    foreground_is_bright: bool = True,
    expected_component_count: int | None = None,
    expected_square_side_px: int | None = None,
) -> BMPAnalysisReport:
    """Load a BMP file from disk and run full pixel-level QA diagnostics."""
    bmp_path = Path(path)
    arr, header = read_bmp_as_uint8(bmp_path)
    return analyze_mask_array(
        arr,
        source=str(bmp_path),
        bit_depth=header.bit_depth,
        compression=header.compression,
        foreground_is_bright=foreground_is_bright,
        expected_component_count=expected_component_count,
        expected_square_side_px=expected_square_side_px,
    )


def compare_bmps(
    original_path: str | Path,
    converted_path: str | Path,
    foreground_is_bright: bool = True,
) -> dict[str, Any]:
    """Compare an original AutoCAD BMP export against a newly converted BMP."""
    orig_arr, orig_hdr = read_bmp_as_uint8(original_path)
    conv_arr, conv_hdr = read_bmp_as_uint8(converted_path)

    orig_rep = analyze_mask_array(
        orig_arr,
        source=str(original_path),
        bit_depth=orig_hdr.bit_depth,
        compression=orig_hdr.compression,
        foreground_is_bright=foreground_is_bright,
    )
    conv_rep = analyze_mask_array(
        conv_arr,
        source=str(converted_path),
        bit_depth=conv_hdr.bit_depth,
        compression=conv_hdr.compression,
        foreground_is_bright=foreground_is_bright,
    )

    orig_gray = orig_arr[:, :, 0] if orig_arr.ndim == 3 else orig_arr
    conv_gray = conv_arr[:, :, 0] if conv_arr.ndim == 3 else conv_arr

    same_dimensions = orig_gray.shape == conv_gray.shape
    pixel_diff_count: int | None = None
    pixel_diff_fraction: float | None = None
    if same_dimensions:
        pixel_diff_count = int(np.count_nonzero(orig_gray != conv_gray))
        pixel_diff_fraction = pixel_diff_count / orig_gray.size if orig_gray.size > 0 else 0.0

    return {
        "original": orig_rep.to_dict(),
        "converted": conv_rep.to_dict(),
        "comparison": {
            "same_dimensions": same_dimensions,
            "pixel_diff_count": pixel_diff_count,
            "pixel_diff_fraction": pixel_diff_fraction,
            "grayscale_intermediate_delta": (
                conv_rep.grayscale_intermediate_pixel_count - orig_rep.grayscale_intermediate_pixel_count
            ),
            "perfect_square_delta": conv_rep.perfect_square_count - orig_rep.perfect_square_count,
            "missing_corner_delta": (
                conv_rep.missing_corner_component_count - orig_rep.missing_corner_component_count
            ),
            "component_count_delta": (
                conv_rep.connected_component_count - orig_rep.connected_component_count
            ),
        },
    }
