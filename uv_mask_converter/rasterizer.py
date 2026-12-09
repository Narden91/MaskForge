"""Direct binary rasterizer with zero anti-aliasing, smoothing, or resampling."""

from __future__ import annotations

from dataclasses import dataclass, field
import math

import numpy as np

from uv_mask_converter.cad_reader import CADDocument, FilteredGeometry, GeneralPolygon
from uv_mask_converter.config import MachineConfig
from uv_mask_converter.geometry_validation import (
    DimensionalErrorReport,
    PixelRects,
    analyze_discretization,
    discretize_rectangles,
    resolve_exposure_origin,
)


@dataclass
class RasterizationResult:
    """Output of direct binary rasterization prior to BMP encoding."""

    # Boolean foreground mask after orientation transforms (True = CAD geometry).
    foreground_mask: np.ndarray  # shape (H_out, W_out), dtype bool
    # Pixel intensity array (uint8) containing strictly two values.
    intensity_image: np.ndarray  # shape (H_out, W_out), dtype uint8
    origin_wcs_cad: tuple[float, float]
    pixel_rects: PixelRects
    dimensional_report: DimensionalErrorReport
    overlapping_rect_pixels: int = 0
    overlapping_rect_count: int = 0
    merged_touching_rect_pairs: bool = False
    warnings: list[str] = field(default_factory=list)


def _rasterize_polygon_scanline(
    mask: np.ndarray,
    vertices_wcs: np.ndarray,
    origin_wcs: tuple[float, float],
    cfg: MachineConfig,
) -> int:
    """Exact non-antialiased even-odd scanline fill evaluated at pixel centers.

    Every pixel (row, col) is filled iff its center (col + 0.5, row + 0.5) lies
    inside the polygon. Produces strictly binary pixels without bounding-box
    approximation or anti-aliasing.
    """
    H, W = mask.shape
    ox, oy = origin_wcs
    px_x_cad = cfg.effective_pixel_size_x_cad
    px_y_cad = cfg.effective_pixel_size_y_cad

    u = (vertices_wcs[:, 0] - ox) / px_x_cad
    r = H - (vertices_wcs[:, 1] - oy) / px_y_cad

    r_min = max(0, int(math.floor(float(r.min()) - 0.5)))
    r_max = min(H, int(math.ceil(float(r.max()) + 0.5)))
    if r_min >= r_max:
        return 0

    n = len(u)
    u_next = np.roll(u, -1)
    r_next = np.roll(r, -1)
    # Pre-filter non-horizontal edges.
    non_horiz = r != r_next
    u0 = u[non_horiz]
    r0 = r[non_horiz]
    u1 = u_next[non_horiz]
    r1 = r_next[non_horiz]
    if len(u0) == 0:
        return 0
    inv_dr = (u1 - u0) / (r1 - r0)
    r_lo = np.minimum(r0, r1)
    r_hi = np.maximum(r0, r1)

    filled_pixels = 0
    for row in range(r_min, r_max):
        y_scan = row + 0.5
        # Half-open vertical interval prevents double-counting shared vertices.
        active = (r_lo <= y_scan) & (y_scan < r_hi)
        if not np.any(active):
            continue
        x_ints = u0[active] + (y_scan - r0[active]) * inv_dr[active]
        x_ints.sort()
        for i in range(0, len(x_ints) - 1, 2):
            xa = float(x_ints[i])
            xb = float(x_ints[i + 1])
            c0 = max(0, int(math.ceil(xa - 0.5)))
            c1 = min(W, int(math.ceil(xb - 0.5)))
            if c0 < c1:
                mask[row, c0:c1] = True
                filled_pixels += c1 - c0
    return filled_pixels


def _rasterize_axis_rects(
    mask: np.ndarray,
    pixel_rects: PixelRects,
) -> tuple[int, int]:
    """Fill integer pixel rectangles directly onto mask and detect pixel overlaps.

    Returns (overlapping_pixels, overlapping_rect_count).
    """
    H, W = mask.shape
    visible = (~pixel_rects.is_subpixel) & (~pixel_rects.is_outside)
    if not np.any(visible):
        return 0, 0

    c0 = np.clip(pixel_rects.col_start[visible], 0, W)
    c1 = np.clip(pixel_rects.col_end[visible], 0, W)
    r0 = np.clip(pixel_rects.row_start[visible], 0, H)
    r1 = np.clip(pixel_rects.row_end[visible], 0, H)

    widths = c1 - c0
    heights = r1 - r0
    non_empty = (widths > 0) & (heights > 0)
    if not np.any(non_empty):
        return 0, 0

    c0 = c0[non_empty]
    c1 = c1[non_empty]
    r0 = r0[non_empty]
    r1 = r1[non_empty]
    widths = widths[non_empty]
    heights = heights[non_empty]

    expected_total_pixels = int(np.sum(widths * heights, dtype=np.int64))

    # Fast vectorized path when many rectangles share the same small (w, h).
    # Group by (w, h) to fill 640k+ small squares in milliseconds.
    size_keys = widths * np.int64(H + 1) + heights
    uniq_keys, inverse, counts = np.unique(size_keys, return_inverse=True, return_counts=True)

    for g_idx, cnt in enumerate(counts):
        sel = inverse == g_idx
        g_r0 = r0[sel]
        g_c0 = c0[sel]
        w = int(widths[sel][0])
        h = int(heights[sel][0])
        if cnt >= 16 and w * h <= 256:
            for dr in range(h):
                rr = g_r0 + dr
                for dc in range(w):
                    mask[rr, g_c0 + dc] = True
        else:
            g_r1 = r1[sel]
            g_c1 = c1[sel]
            for i in range(len(g_r0)):
                mask[g_r0[i] : g_r1[i], g_c0[i] : g_c1[i]] = True

    actual_pixels = int(np.count_nonzero(mask))
    overlapping_pixels = expected_total_pixels - actual_pixels
    if overlapping_pixels <= 0:
        return 0, 0

    # Overlap detected: compute exact count of rectangles involved in pixel overlap.
    hit_count = np.zeros((H, W), dtype=np.uint16)
    for i in range(len(r0)):
        hit_count[r0[i] : r1[i], c0[i] : c1[i]] += 1

    overlap_rect_count = 0
    for i in range(len(r0)):
        if np.any(hit_count[r0[i] : r1[i], c0[i] : c1[i]] > 1):
            overlap_rect_count += 1

    return overlapping_pixels, overlap_rect_count


def _detect_touching_merged_rects(
    rect_mask: np.ndarray,
    expected_rect_count: int,
) -> bool:
    """Return True if non-overlapping rectangles touch along a 4-connected edge."""
    if expected_rect_count <= 1:
        return False
    from scipy.ndimage import label

    # 4-connectivity structure: squares sharing an edge merge into one component.
    structure = np.array([[0, 1, 0], [1, 1, 1], [0, 1, 0]], dtype=np.int8)
    _, num_components = label(rect_mask, structure=structure)
    return int(num_components) < expected_rect_count


def apply_orientation(mask: np.ndarray, cfg: MachineConfig) -> np.ndarray:
    """Apply lossless pixel-grid flipping and 90-degree rotation."""
    out = mask
    if cfg.flip_horizontal:
        out = np.fliplr(out)
    if cfg.flip_vertical:
        out = np.flipud(out)
    if cfg.rotation_deg != 0:
        # Clockwise rotation by rotation_deg (k negative in np.rot90 which is CCW).
        k_ccw = (360 - cfg.rotation_deg) // 90
        out = np.rot90(out, k=k_ccw)
    return np.ascontiguousarray(out)


def rasterize_document(
    doc: CADDocument,
    cfg: MachineConfig,
    geom: FilteredGeometry | None = None,
) -> RasterizationResult:
    """Convert extracted CAD geometry directly into a binary exposure mask."""
    cfg.validate()
    if geom is None:
        geom = doc.filter(
            layers=cfg.layers,
            include_general_polygons=cfg.include_general_polygons,
            exclude_colors=cfg.exclude_colors,
        )

    origin_wcs = resolve_exposure_origin(doc, geom, cfg)
    pixel_rects = discretize_rectangles(geom.rects, origin_wcs, cfg)
    dim_report = analyze_discretization(doc, geom, cfg, origin_wcs, pixel_rects)

    mask = np.zeros((cfg.image_height, cfg.image_width), dtype=bool)
    overlap_pixels, overlap_rect_count = _rasterize_axis_rects(mask, pixel_rects)

    warnings = list(dim_report.warnings)
    if overlap_pixels > 0:
        warnings.append(
            f"Overlapping rectangles detected after rasterization: {overlap_rect_count:,} "
            f"rectangle(s) share {overlap_pixels:,} pixel(s)."
        )

    # Detect neighboring rectangles that merge edge-to-edge even without pixel overlap.
    visible_rects = int(np.sum((~pixel_rects.is_subpixel) & (~pixel_rects.is_outside)))
    merged_touching = False
    if overlap_pixels == 0 and visible_rects > 1:
        merged_touching = _detect_touching_merged_rects(mask, visible_rects)
        if merged_touching:
            warnings.append(
                "Neighboring rectangles touch or merge after rasterization "
                "(connected-component count is smaller than the rendered rectangle count)."
            )

    # Rasterize closed non-rectangular polygons (rotated rects, label outlines, etc.).
    for poly in geom.polygons:
        _rasterize_polygon_scanline(mask, poly.vertices, origin_wcs, cfg)

    # Apply requested lossless flips / 90-degree rotations.
    final_mask = apply_orientation(mask, cfg)

    # Map binary foreground mask strictly to the two permitted intensity values.
    fg_val = np.uint8(cfg.active_foreground_value)
    bg_val = np.uint8(cfg.active_background_value)
    intensity = np.where(final_mask, fg_val, bg_val).astype(np.uint8)

    return RasterizationResult(
        foreground_mask=final_mask,
        intensity_image=intensity,
        origin_wcs_cad=origin_wcs,
        pixel_rects=pixel_rects,
        dimensional_report=dim_report,
        overlapping_rect_pixels=overlap_pixels,
        overlapping_rect_count=overlap_rect_count,
        merged_touching_rect_pairs=merged_touching,
        warnings=warnings,
    )
