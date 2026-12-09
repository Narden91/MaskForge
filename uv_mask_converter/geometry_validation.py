"""Physical-to-pixel coordinate conversion and dimensional discretization analysis."""

from __future__ import annotations

from collections import Counter
from dataclasses import asdict, dataclass, field
import math
from typing import Any

import numpy as np

from uv_mask_converter.cad_reader import CADDocument, FilteredGeometry
from uv_mask_converter.config import UNIT_TO_UM, MachineConfig, unit_to_um


@dataclass
class PixelRects:
    """Discretized axis-aligned rectangles in bitmap coordinates (row 0 = top)."""

    col_start: np.ndarray  # int64, inclusive
    row_start: np.ndarray  # int64, inclusive
    width_px: np.ndarray   # int64, >= 0 (0 means sub-pixel lost)
    height_px: np.ndarray  # int64, >= 0 (0 means sub-pixel lost)

    # Continuous ideal values in pixels (for error diagnostics).
    theo_width_px: np.ndarray
    theo_height_px: np.ndarray
    ideal_center_col: np.ndarray
    ideal_center_row: np.ndarray

    # Status masks (boolean arrays of length N).
    is_subpixel: np.ndarray
    is_outside: np.ndarray
    is_clipped: np.ndarray

    @property
    def count(self) -> int:
        return int(len(self.col_start))

    @property
    def col_end(self) -> np.ndarray:
        """Exclusive right column index."""
        return self.col_start + self.width_px

    @property
    def row_end(self) -> np.ndarray:
        """Exclusive bottom row index."""
        return self.row_start + self.height_px


@dataclass
class SizeDiscretizationGroup:
    """Discretization metrics for rectangles sharing the same nominal CAD size."""

    count: int
    nominal_width_cad: float
    nominal_height_cad: float
    nominal_width_um: float
    nominal_height_um: float
    theoretical_width_px: float
    theoretical_height_px: float
    represented_width_px: int
    represented_height_px: int
    represented_width_um: float
    represented_height_um: float
    abs_error_x_um: float
    abs_error_y_um: float
    pct_error_x: float
    pct_error_y: float
    representable_x_options_um: list[float]
    representable_y_options_um: list[float]
    min_possible_abs_error_x_um: float
    min_possible_abs_error_y_um: float
    below_resolution: bool


@dataclass
class PitchReport:
    """Center-to-center pitch discretization along one axis."""

    axis: str
    unique_positions: int
    nominal_pitch_cad: float | None
    nominal_pitch_um: float | None
    theoretical_pitch_px: float | None
    is_integer_pixel_pitch: bool
    represented_pitch_px_min: int | None
    represented_pitch_px_max: int | None
    represented_pitch_px_unique: list[int]
    represented_pitch_um_min: float | None
    represented_pitch_um_max: float | None
    max_step_pitch_error_um: float | None
    max_cumulative_drift_um: float | None


@dataclass
class DimensionalErrorReport:
    """Full dimensional and positional discretization analysis."""

    origin_wcs_cad: tuple[float, float]
    origin_ucs_cad: tuple[float, float]
    cad_unit: str
    dxf_insunits_name: str
    effective_pixel_size_x_um: float
    effective_pixel_size_y_um: float
    exposure_width_um: float
    exposure_height_um: float
    image_width_px: int
    image_height_px: int
    machine_specs_verified: bool

    total_rects_selected: int
    total_polygons_selected: int
    subpixel_lost_rects: int
    outside_window_rects: int
    clipped_rects: int
    rendered_rects: int
    outside_window_polygons: int
    clipped_polygons: int
    rendered_polygons: int

    max_pos_error_x_px: float
    max_pos_error_y_px: float
    max_pos_error_x_um: float
    max_pos_error_y_um: float
    rms_pos_error_x_um: float
    rms_pos_error_y_um: float

    size_groups: list[SizeDiscretizationGroup] = field(default_factory=list)
    pitch_x: PitchReport | None = None
    pitch_y: PitchReport | None = None
    warnings: list[str] = field(default_factory=list)

    def to_dict(self) -> dict[str, Any]:
        return asdict(self)


def resolve_exposure_origin(
    doc: CADDocument,
    geom: FilteredGeometry,
    cfg: MachineConfig,
) -> tuple[float, float]:
    """Compute the bottom-left corner of the exposure window in WCS CAD units.

    Never stretches or rescales the CAD drawing to fit the bitmap.
    """
    if cfg.origin_mode == "wcs":
        return (0.0, 0.0)
    if cfg.origin_mode == "ucs":
        return (doc.ucs_origin[0], doc.ucs_origin[1])
    if cfg.origin_mode == "custom":
        if cfg.use_dxf_ucs_origin:
            return (doc.ucs_origin[0] + cfg.origin_x_cad, doc.ucs_origin[1] + cfg.origin_y_cad)
        return (cfg.origin_x_cad, cfg.origin_y_cad)

    bb = geom.bounding_box()
    if bb is None:
        return (doc.ucs_origin[0], doc.ucs_origin[1]) if cfg.use_dxf_ucs_origin else (0.0, 0.0)

    min_x, min_y, max_x, max_y = bb
    if cfg.origin_mode == "bbox_min":
        return (min_x - cfg.bbox_margin_x_cad, min_y - cfg.bbox_margin_y_cad)
    if cfg.origin_mode == "bbox_center":
        cx = 0.5 * (min_x + max_x)
        cy = 0.5 * (min_y + max_y)
        return (cx - 0.5 * cfg.exposure_width_cad, cy - 0.5 * cfg.exposure_height_cad)

    raise ValueError(f"Unsupported origin_mode '{cfg.origin_mode}'.")


def _round_half_up_pos(arr: np.ndarray) -> np.ndarray:
    """Round non-negative floats with half-up semantics (0.5 -> 1, 0.499 -> 0)."""
    return np.floor(arr + 0.5).astype(np.int64)


def discretize_rectangles(
    rects_wcs: np.ndarray,
    origin_wcs: tuple[float, float],
    cfg: MachineConfig,
) -> PixelRects:
    """Map axis-aligned CAD rectangles to exact integer pixel rectangles.

    - Side lengths are rounded directly from nominal physical dimensions so all
      identical CAD squares receive identical N x M pixel sizes.
    - Positions are center-anchored directly from absolute CAD coordinates,
      guaranteeing zero cumulative pitch drift and <= 0.5 px positional error.
    - CAD Y-up is converted to bitmap Y-down (row 0 = top of exposure window).
    """
    n = len(rects_wcs)
    if n == 0:
        empty_i = np.empty(0, dtype=np.int64)
        empty_f = np.empty(0, dtype=np.float64)
        empty_b = np.empty(0, dtype=bool)
        return PixelRects(
            col_start=empty_i,
            row_start=empty_i,
            width_px=empty_i,
            height_px=empty_i,
            theo_width_px=empty_f,
            theo_height_px=empty_f,
            ideal_center_col=empty_f,
            ideal_center_row=empty_f,
            is_subpixel=empty_b,
            is_outside=empty_b,
            is_clipped=empty_b,
        )

    ox, oy = origin_wcs
    px_x_cad = cfg.effective_pixel_size_x_cad
    px_y_cad = cfg.effective_pixel_size_y_cad
    W = cfg.image_width
    H = cfg.image_height

    x0 = rects_wcs[:, 0]
    y0 = rects_wcs[:, 1]
    x1 = rects_wcs[:, 2]
    y1 = rects_wcs[:, 3]

    w_cad = x1 - x0
    h_cad = y1 - y0
    theo_w = w_cad / px_x_cad
    theo_h = h_cad / px_y_cad

    w_px = _round_half_up_pos(theo_w)
    h_px = _round_half_up_pos(theo_h)

    # Continuous center coordinates in bitmap pixel space (0..W, 0..H, Y-down).
    cx_px = (0.5 * (x0 + x1) - ox) / px_x_cad
    cy_cad_px = (0.5 * (y0 + y1) - oy) / px_y_cad
    cy_row = H - cy_cad_px

    # Center-anchored inclusive start indices: for exact grid-aligned squares
    # (e.g., x in [0, 20], w_px=20), cx_px - w_px/2 = 0.0 -> floor(0.5) = 0 -> [0..19].
    col_start = np.floor(cx_px - 0.5 * w_px + 0.5).astype(np.int64)
    row_start = np.floor(cy_row - 0.5 * h_px + 0.5).astype(np.int64)

    col_end = col_start + w_px
    row_end = row_start + h_px

    is_subpixel = (w_px <= 0) | (h_px <= 0)
    is_outside = (~is_subpixel) & (
        (col_end <= 0) | (col_start >= W) | (row_end <= 0) | (row_start >= H)
    )
    is_clipped = (~is_subpixel) & (~is_outside) & (
        (col_start < 0) | (col_end > W) | (row_start < 0) | (row_end > H)
    )

    return PixelRects(
        col_start=col_start,
        row_start=row_start,
        width_px=w_px,
        height_px=h_px,
        theo_width_px=theo_w,
        theo_height_px=theo_h,
        ideal_center_col=cx_px,
        ideal_center_row=cy_row,
        is_subpixel=is_subpixel,
        is_outside=is_outside,
        is_clipped=is_clipped,
    )


def _analyze_axis_pitch(
    axis: str,
    cad_centers: np.ndarray,
    rep_centers_px: np.ndarray,
    eff_px_um: float,
    cad_unit: str,
) -> PitchReport | None:
    """Measure center-to-center pitch discretization along X or Y."""
    if len(cad_centers) < 2:
        return None

    # Group rectangles that share the same column/row coordinate (within 1e-4 CAD units).
    rounded_cad = np.round(cad_centers, 4)
    uniq_cad, first_idx = np.unique(rounded_cad, return_index=True)
    if len(uniq_cad) < 2:
        return PitchReport(
            axis=axis,
            unique_positions=len(uniq_cad),
            nominal_pitch_cad=None,
            nominal_pitch_um=None,
            theoretical_pitch_px=None,
            is_integer_pixel_pitch=True,
            represented_pitch_px_min=None,
            represented_pitch_px_max=None,
            represented_pitch_px_unique=[],
            represented_pitch_um_min=None,
            represented_pitch_um_max=None,
            max_step_pitch_error_um=None,
            max_cumulative_drift_um=0.0,
        )

    cad_diffs = np.round(np.diff(uniq_cad), 4)
    # Identify dominant nominal pitch (most common step across regular array columns/rows).
    diff_counts = Counter(cad_diffs.tolist())
    nominal_pitch_cad = float(diff_counts.most_common(1)[0][0])
    nominal_pitch_um = unit_to_um(nominal_pitch_cad, cad_unit)
    theo_pitch_px = nominal_pitch_um / eff_px_um

    # Represented pixel steps specifically between adjacent columns/rows at nominal pitch.
    rep_for_uniq = rep_centers_px[first_idx]
    is_nominal_step = np.abs(cad_diffs - nominal_pitch_cad) <= 1e-3 * max(1.0, nominal_pitch_cad)
    step_diffs_px = np.abs(np.diff(rep_for_uniq))[is_nominal_step]

    if len(step_diffs_px) > 0:
        # Pixel center differences between identical-width squares are integers (or half-integers if mixed widths).
        step_ints = np.rint(step_diffs_px).astype(int)
        uniq_steps = sorted(set(step_ints.tolist()))
        min_px = int(min(uniq_steps))
        max_px = int(max(uniq_steps))
        min_um = min_px * eff_px_um
        max_um = max_px * eff_px_um
        max_step_err_um = float(np.max(np.abs(step_diffs_px * eff_px_um - nominal_pitch_um)))
    else:
        uniq_steps = []
        min_px = max_px = None
        min_um = max_um = max_step_err_um = None

    # Measure cumulative positional drift from first to every subsequent lattice line.
    ideal_span_um = (uniq_cad - uniq_cad[0]) * UNIT_TO_UM[cad_unit]
    rep_span_um = np.abs(rep_for_uniq - rep_for_uniq[0]) * eff_px_um
    max_cum_drift_um = float(np.max(np.abs(rep_span_um - ideal_span_um)))

    is_int_pitch = abs(theo_pitch_px - round(theo_pitch_px)) <= 1e-6

    return PitchReport(
        axis=axis,
        unique_positions=len(uniq_cad),
        nominal_pitch_cad=nominal_pitch_cad,
        nominal_pitch_um=nominal_pitch_um,
        theoretical_pitch_px=theo_pitch_px,
        is_integer_pixel_pitch=is_int_pitch,
        represented_pitch_px_min=min_px,
        represented_pitch_px_max=max_px,
        represented_pitch_px_unique=uniq_steps,
        represented_pitch_um_min=min_um,
        represented_pitch_um_max=max_um,
        max_step_pitch_error_um=max_step_err_um,
        max_cumulative_drift_um=max_cum_drift_um,
    )


def analyze_discretization(
    doc: CADDocument,
    geom: FilteredGeometry,
    cfg: MachineConfig,
    origin_wcs: tuple[float, float],
    pixel_rects: PixelRects,
) -> DimensionalErrorReport:
    """Compute complete nominal-vs-represented dimensional and positional error metrics."""
    cfg.validate()
    eff_x_um = cfg.effective_pixel_size_x_um
    eff_y_um = cfg.effective_pixel_size_y_um
    ox, oy = origin_wcs
    ux, uy = doc.ucs_origin

    warnings: list[str] = list(doc.warnings)
    if not cfg.machine_specs_verified:
        warnings.append(
            "Machine parameters are marked unverified; confirm native resolution, "
            "effective pixel size, exposure origin, polarity, and BMP bit depth "
            "against UV synthesis hardware documentation."
        )

    if doc.detected_unit is None:
        warnings.append(
            f"DXF $INSUNITS is {doc.insunits_name}; using manual cad_unit='{cfg.cad_unit}'."
        )
    elif doc.detected_unit != cfg.cad_unit:
        warnings.append(
            f"DXF $INSUNITS specifies '{doc.detected_unit}' ({doc.insunits_name}), "
            f"overridden by configured cad_unit='{cfg.cad_unit}'."
        )

    # Size group analysis for axis-aligned rectangles.
    size_groups: list[SizeDiscretizationGroup] = []
    rects = geom.rects
    if len(rects) > 0:
        w_cad = rects[:, 2] - rects[:, 0]
        h_cad = rects[:, 3] - rects[:, 1]
        rounded_sizes = np.column_stack([np.round(w_cad, 6), np.round(h_cad, 6)])
        uniq_sizes, inverse, counts = np.unique(
            rounded_sizes, axis=0, return_inverse=True, return_counts=True
        )
        # Sort groups by descending count.
        order = np.argsort(-counts)
        for idx in order:
            wc = float(uniq_sizes[idx, 0])
            hc = float(uniq_sizes[idx, 1])
            cnt = int(counts[idx])
            w_um = unit_to_um(wc, cfg.cad_unit)
            h_um = unit_to_um(hc, cfg.cad_unit)
            tw = w_um / eff_x_um
            th = h_um / eff_y_um
            rw_px = int(math.floor(tw + 0.5))
            rh_px = int(math.floor(th + 0.5))
            rw_um = rw_px * eff_x_um
            rh_um = rh_px * eff_y_um
            err_x = rw_um - w_um
            err_y = rh_um - h_um
            pct_x = (100.0 * err_x / w_um) if w_um > 0 else 0.0
            pct_y = (100.0 * err_y / h_um) if h_um > 0 else 0.0

            fl_x, ce_x = math.floor(tw), math.ceil(tw)
            fl_y, ce_y = math.floor(th), math.ceil(th)
            opts_x = sorted({fl_x * eff_x_um, ce_x * eff_x_um})
            opts_y = sorted({fl_y * eff_y_um, ce_y * eff_y_um})
            min_err_x = min(abs(v - w_um) for v in opts_x)
            min_err_y = min(abs(v - h_um) for v in opts_y)
            below_res = rw_px == 0 or rh_px == 0

            size_groups.append(
                SizeDiscretizationGroup(
                    count=cnt,
                    nominal_width_cad=wc,
                    nominal_height_cad=hc,
                    nominal_width_um=w_um,
                    nominal_height_um=h_um,
                    theoretical_width_px=tw,
                    theoretical_height_px=th,
                    represented_width_px=rw_px,
                    represented_height_px=rh_px,
                    represented_width_um=rw_um,
                    represented_height_um=rh_um,
                    abs_error_x_um=err_x,
                    abs_error_y_um=err_y,
                    pct_error_x=pct_x,
                    pct_error_y=pct_y,
                    representable_x_options_um=opts_x,
                    representable_y_options_um=opts_y,
                    min_possible_abs_error_x_um=min_err_x,
                    min_possible_abs_error_y_um=min_err_y,
                    below_resolution=below_res,
                )
            )
            if below_res:
                warnings.append(
                    f"{cnt:,} rectangle(s) of size {w_um:.4g} x {h_um:.4g} um are smaller than "
                    f"half a pixel ({eff_x_um:.4g} x {eff_y_um:.4g} um) and will be lost."
                )
            elif abs(err_x) > 1e-9 or abs(err_y) > 1e-9:
                warnings.append(
                    f"Grid discretization for {cnt:,} rectangle(s) ({w_um:.4g} x {h_um:.4g} um): "
                    f"theoretical {tw:.3f} x {th:.3f} px -> represented {rw_px} x {rh_px} px "
                    f"({rw_um:.4g} x {rh_um:.4g} um, error {err_x:+.4g} / {err_y:+.4g} um)."
                )

    # Positional errors across non-subpixel rectangles.
    valid_mask = ~pixel_rects.is_subpixel
    if np.any(valid_mask):
        rep_cx = pixel_rects.col_start[valid_mask] + 0.5 * pixel_rects.width_px[valid_mask]
        rep_cy = pixel_rects.row_start[valid_mask] + 0.5 * pixel_rects.height_px[valid_mask]
        dx_px = rep_cx - pixel_rects.ideal_center_col[valid_mask]
        dy_px = rep_cy - pixel_rects.ideal_center_row[valid_mask]
        max_pos_x_px = float(np.max(np.abs(dx_px)))
        max_pos_y_px = float(np.max(np.abs(dy_px)))
        max_pos_x_um = max_pos_x_px * eff_x_um
        max_pos_y_um = max_pos_y_px * eff_y_um
        rms_pos_x_um = float(np.sqrt(np.mean((dx_px * eff_x_um) ** 2)))
        rms_pos_y_um = float(np.sqrt(np.mean((dy_px * eff_y_um) ** 2)))

        cad_cx = 0.5 * (rects[valid_mask, 0] + rects[valid_mask, 2])
        cad_cy = 0.5 * (rects[valid_mask, 1] + rects[valid_mask, 3])
        pitch_x = _analyze_axis_pitch("X", cad_cx, rep_cx, eff_x_um, cfg.cad_unit)
        pitch_y = _analyze_axis_pitch("Y", cad_cy, rep_cy, eff_y_um, cfg.cad_unit)
        for pr in (pitch_x, pitch_y):
            if pr is not None and pr.theoretical_pitch_px is not None and not pr.is_integer_pixel_pitch:
                warnings.append(
                    f"Non-integer {pr.axis} pitch: {pr.nominal_pitch_um:.4g} um = "
                    f"{pr.theoretical_pitch_px:.4f} px -> represented steps {pr.represented_pitch_px_unique} px "
                    f"(max step error {pr.max_step_pitch_error_um:.4g} um, "
                    f"max cumulative drift {pr.max_cumulative_drift_um:.4g} um)."
                )
    else:
        max_pos_x_px = max_pos_y_px = 0.0
        max_pos_x_um = max_pos_y_um = 0.0
        rms_pos_x_um = rms_pos_y_um = 0.0
        pitch_x = pitch_y = None

    subpixel_cnt = int(np.sum(pixel_rects.is_subpixel))
    outside_cnt = int(np.sum(pixel_rects.is_outside))
    clipped_cnt = int(np.sum(pixel_rects.is_clipped))
    rendered_cnt = int(len(rects) - subpixel_cnt - outside_cnt)

    if outside_cnt > 0:
        warnings.append(f"{outside_cnt:,} rectangle(s) fall completely outside the exposure window.")
    if clipped_cnt > 0:
        warnings.append(f"{clipped_cnt:,} rectangle(s) are partially clipped by the exposure window boundary.")

    # Check polygon clipping / outside status.
    outside_polys = 0
    clipped_polys = 0
    rendered_polys = 0
    px_x_cad = cfg.effective_pixel_size_x_cad
    px_y_cad = cfg.effective_pixel_size_y_cad
    W, H = cfg.image_width, cfg.image_height
    for poly in geom.polygons:
        u = (poly.vertices[:, 0] - ox) / px_x_cad
        r = H - (poly.vertices[:, 1] - oy) / px_y_cad
        if u.max() <= 0 or u.min() >= W or r.max() <= 0 or r.min() >= H:
            outside_polys += 1
        else:
            rendered_polys += 1
            if u.min() < 0 or u.max() > W or r.min() < 0 or r.max() > H:
                clipped_polys += 1

    if outside_polys > 0:
        warnings.append(f"{outside_polys} closed polygon(s) fall completely outside the exposure window.")
    if clipped_polys > 0:
        warnings.append(f"{clipped_polys} closed polygon(s) are partially clipped by the exposure window boundary.")

    return DimensionalErrorReport(
        origin_wcs_cad=(ox, oy),
        origin_ucs_cad=(ox - ux, oy - uy),
        cad_unit=cfg.cad_unit,
        dxf_insunits_name=doc.insunits_name,
        effective_pixel_size_x_um=eff_x_um,
        effective_pixel_size_y_um=eff_y_um,
        exposure_width_um=cfg.exposure_width_um,
        exposure_height_um=cfg.exposure_height_um,
        image_width_px=W,
        image_height_px=H,
        machine_specs_verified=cfg.machine_specs_verified,
        total_rects_selected=int(len(rects)),
        total_polygons_selected=len(geom.polygons),
        subpixel_lost_rects=subpixel_cnt,
        outside_window_rects=outside_cnt,
        clipped_rects=clipped_cnt,
        rendered_rects=rendered_cnt,
        outside_window_polygons=outside_polys,
        clipped_polygons=clipped_polys,
        rendered_polygons=rendered_polys,
        max_pos_error_x_px=max_pos_x_px,
        max_pos_error_y_px=max_pos_y_px,
        max_pos_error_x_um=max_pos_x_um,
        max_pos_error_y_um=max_pos_y_um,
        rms_pos_error_x_um=rms_pos_x_um,
        rms_pos_error_y_um=rms_pos_y_um,
        size_groups=size_groups,
        pitch_x=pitch_x,
        pitch_y=pitch_y,
        warnings=warnings,
    )
