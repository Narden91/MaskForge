"""CAD geometry extraction from AutoCAD DXF files.

Uses a hybrid loading strategy:
- Fast streaming ASCII parser for HEADER + ENTITIES when modelspace contains
  only direct LWPOLYLINE / POLYLINE geometries (avoids parsing millions of
  unreferenced anonymous array blocks in large DXF files).
- Full ezdxf loader whenever INSERT entities, nested blocks, MINSERT grids,
  non-default OCS extrusions, binary DXF, or associative arrays are present.
"""

from __future__ import annotations

from collections import Counter
from dataclasses import dataclass, field
import math
from pathlib import Path
import re
from typing import Any, Literal

import ezdxf
import numpy as np

from uv_mask_converter.config import INSUNITS_NAMES, INSUNITS_TO_UNIT

COORD_TOL = 1e-6
MAX_BLOCK_DEPTH = 32


@dataclass
class GeneralPolygon:
    """Closed non-axis-aligned or multi-vertex polygon in WCS coordinates."""

    vertices: np.ndarray  # shape (M, 2), float64
    layer: str
    color: int | None
    entity_type: str
    is_rotated_rect: bool = False
    rect_width: float | None = None
    rect_height: float | None = None
    rotation_deg: float | None = None

    @property
    def bbox(self) -> tuple[float, float, float, float]:
        return (
            float(self.vertices[:, 0].min()),
            float(self.vertices[:, 1].min()),
            float(self.vertices[:, 0].max()),
            float(self.vertices[:, 1].max()),
        )


@dataclass
class FilteredGeometry:
    """Subset of CAD geometry selected by layer, entity type, and color filters."""

    rects: np.ndarray  # shape (N, 4) float64: [min_x, min_y, max_x, max_y] in WCS
    polygons: list[GeneralPolygon]
    excluded_rect_count: int = 0
    excluded_polygon_count: int = 0

    @property
    def total_count(self) -> int:
        return int(len(self.rects)) + len(self.polygons)

    def bounding_box(self) -> tuple[float, float, float, float] | None:
        xs_min: list[float] = []
        ys_min: list[float] = []
        xs_max: list[float] = []
        ys_max: list[float] = []
        if len(self.rects) > 0:
            xs_min.append(float(self.rects[:, 0].min()))
            ys_min.append(float(self.rects[:, 1].min()))
            xs_max.append(float(self.rects[:, 2].max()))
            ys_max.append(float(self.rects[:, 3].max()))
        for poly in self.polygons:
            x0, y0, x1, y1 = poly.bbox
            xs_min.append(x0)
            ys_min.append(y0)
            xs_max.append(x1)
            ys_max.append(y1)
        if not xs_min:
            return None
        return (min(xs_min), min(ys_min), max(xs_max), max(ys_max))


@dataclass
class CADDocument:
    """Extracted CAD document metadata and vectorized geometries in WCS."""

    path: Path
    parser_used: str
    dxf_version: str
    insunits_code: int | None
    insunits_name: str
    detected_unit: str | None
    ucs_origin: tuple[float, float]
    layers_present: list[str]
    colors_present: list[int]

    # Axis-aligned rectangles stored compactly for 640k+ array performance.
    rects: np.ndarray  # shape (N, 4) float64: [min_x, min_y, max_x, max_y]
    rect_layer_ids: np.ndarray  # shape (N,) int32 indexing into layer_names
    rect_colors: np.ndarray  # shape (N,) int32 (-1 means ByLayer / unspecified)
    layer_names: list[str]

    polygons: list[GeneralPolygon] = field(default_factory=list)
    unsupported_entities: dict[str, int] = field(default_factory=dict)
    warnings: list[str] = field(default_factory=list)
    associative_arrays_detected: int = 0
    resolved_insert_count: int = 0

    @property
    def rect_count(self) -> int:
        return int(len(self.rects))

    @property
    def polygon_count(self) -> int:
        return len(self.polygons)

    @property
    def total_geometry_count(self) -> int:
        return self.rect_count + self.polygon_count

    def bounding_box(self, subtract_ucs: bool = False) -> tuple[float, float, float, float] | None:
        geom = self.filter()
        bb = geom.bounding_box()
        if bb is None:
            return None
        if subtract_ucs:
            ux, uy = self.ucs_origin
            return (bb[0] - ux, bb[1] - uy, bb[2] - ux, bb[3] - uy)
        return bb

    def filter(
        self,
        layers: list[str] | None = None,
        include_general_polygons: bool = True,
        exclude_colors: list[int] | tuple[int, ...] = (),
    ) -> FilteredGeometry:
        """Return geometries matching the layer, polygon, and color filters."""
        allowed_layers = set(layers) if layers is not None else None
        excluded_colors = set(exclude_colors)

        if len(self.rects) > 0:
            mask = np.ones(len(self.rects), dtype=bool)
            if allowed_layers is not None:
                allowed_ids = [i for i, name in enumerate(self.layer_names) if name in allowed_layers]
                mask &= np.isin(self.rect_layer_ids, allowed_ids)
            if excluded_colors:
                mask &= ~np.isin(self.rect_colors, list(excluded_colors))
            sel_rects = self.rects[mask]
            excl_rects = int(len(self.rects) - len(sel_rects))
        else:
            sel_rects = np.empty((0, 4), dtype=np.float64)
            excl_rects = 0

        sel_polys: list[GeneralPolygon] = []
        excl_polys = 0
        for poly in self.polygons:
            if not include_general_polygons:
                excl_polys += 1
                continue
            if allowed_layers is not None and poly.layer not in allowed_layers:
                excl_polys += 1
                continue
            if poly.color is not None and poly.color in excluded_colors:
                excl_polys += 1
                continue
            sel_polys.append(poly)

        return FilteredGeometry(
            rects=sel_rects,
            polygons=sel_polys,
            excluded_rect_count=excl_rects,
            excluded_polygon_count=excl_polys,
        )

    def summary(self) -> dict[str, Any]:
        bb_wcs = self.bounding_box(subtract_ucs=False)
        bb_ucs = self.bounding_box(subtract_ucs=True)
        return {
            "file": str(self.path),
            "parser_used": self.parser_used,
            "dxf_version": self.dxf_version,
            "insunits_code": self.insunits_code,
            "insunits_name": self.insunits_name,
            "detected_unit": self.detected_unit,
            "ucs_origin": list(self.ucs_origin),
            "layers_present": self.layers_present,
            "colors_present": self.colors_present,
            "axis_aligned_rect_count": self.rect_count,
            "general_polygon_count": self.polygon_count,
            "rotated_rect_count": sum(1 for p in self.polygons if p.is_rotated_rect),
            "total_geometry_count": self.total_geometry_count,
            "resolved_insert_count": self.resolved_insert_count,
            "associative_arrays_detected": self.associative_arrays_detected,
            "bbox_wcs": list(bb_wcs) if bb_wcs else None,
            "bbox_ucs": list(bb_ucs) if bb_ucs else None,
            "span_cad": [bb_wcs[2] - bb_wcs[0], bb_wcs[3] - bb_wcs[1]] if bb_wcs else None,
            "unsupported_entities": dict(self.unsupported_entities),
            "warnings": list(self.warnings),
        }


def _dedupe_consecutive_vertices(pts: list[tuple[float, float]], closed: bool) -> list[tuple[float, float]]:
    """Remove consecutive duplicate vertices (including closing duplicate)."""
    if not pts:
        return []
    out: list[tuple[float, float]] = [pts[0]]
    for x, y in pts[1:]:
        if abs(x - out[-1][0]) > COORD_TOL or abs(y - out[-1][1]) > COORD_TOL:
            out.append((x, y))
    if closed and len(out) > 1:
        if abs(out[0][0] - out[-1][0]) <= COORD_TOL and abs(out[0][1] - out[-1][1]) <= COORD_TOL:
            out.pop()
    return out


def _polygon_signed_area(pts: np.ndarray) -> float:
    x = pts[:, 0]
    y = pts[:, 1]
    return 0.5 * float(np.dot(x, np.roll(y, -1)) - np.dot(y, np.roll(x, -1)))


def classify_closed_polygon(
    pts: list[tuple[float, float]],
) -> tuple[str, Any]:
    """Classify a closed 2D vertex ring.

    Returns one of:
    - ("degenerate", None)
    - ("axis_rect", (min_x, min_y, max_x, max_y))
    - ("rotated_rect", (vertices_ndarray, width, height, angle_deg))
    - ("polygon", vertices_ndarray)
    """
    clean = _dedupe_consecutive_vertices(pts, closed=True)
    n = len(clean)
    if n < 3:
        return ("degenerate", None)

    if n == 4:
        x0, y0 = clean[0]
        x1, y1 = clean[1]
        x2, y2 = clean[2]
        x3, y3 = clean[3]
        area2 = abs(
            (x0 * y1 - y0 * x1)
            + (x1 * y2 - y1 * x2)
            + (x2 * y3 - y2 * x3)
            + (x3 * y0 - y3 * x0)
        )
        if area2 <= 2e-12:
            return ("degenerate", None)

        dx0, dy0 = x1 - x0, y1 - y0
        dx1, dy1 = x2 - x1, y2 - y1
        dx2, dy2 = x3 - x2, y3 - y2
        dx3, dy3 = x0 - x3, y0 - y3

        if (
            (abs(dx0) <= COORD_TOL or abs(dy0) <= COORD_TOL)
            and (abs(dx1) <= COORD_TOL or abs(dy1) <= COORD_TOL)
            and (abs(dx2) <= COORD_TOL or abs(dy2) <= COORD_TOL)
            and (abs(dx3) <= COORD_TOL or abs(dy3) <= COORD_TOL)
        ):
            min_x = min(x0, x1, x2, x3)
            max_x = max(x0, x1, x2, x3)
            min_y = min(y0, y1, y2, y3)
            max_y = max(y0, y1, y2, y3)
            w = max_x - min_x
            h = max_y - min_y
            if w > COORD_TOL and h > COORD_TOL:
                expected_area2 = 2.0 * w * h
                if abs(area2 - expected_area2) <= 1e-5 * expected_area2:
                    return ("axis_rect", (min_x, min_y, max_x, max_y))

        edges = ((dx0, dy0), (dx1, dy1), (dx2, dy2), (dx3, dy3))
        lens = [math.hypot(dx, dy) for dx, dy in edges]
        if all(L > COORD_TOL for L in lens):
            opp_ok = (
                abs(lens[0] - lens[2]) <= 1e-5 * max(lens[0], lens[2])
                and abs(lens[1] - lens[3]) <= 1e-5 * max(lens[1], lens[3])
            )
            if opp_ok:
                right_angles = True
                for i in range(4):
                    dx_a, dy_a = edges[i]
                    dx_b, dy_b = edges[(i + 1) % 4]
                    cos_t = abs(dx_a * dx_b + dy_a * dy_b) / (lens[i] * lens[(i + 1) % 4])
                    if cos_t > 1e-5:
                        right_angles = False
                        break
                if right_angles:
                    angle = math.degrees(math.atan2(dy0, dx0)) % 180.0
                    arr = np.asarray(clean, dtype=np.float64)
                    return ("rotated_rect", (arr, lens[0], lens[1], angle))

        return ("polygon", np.asarray(clean, dtype=np.float64))

    arr = np.asarray(clean, dtype=np.float64)
    if abs(_polygon_signed_area(arr)) <= 1e-12:
        return ("degenerate", None)
    return ("polygon", arr)


def _find_section_offset(path: Path, section_name: bytes) -> int | None:
    """Locate the byte offset immediately after `0 / SECTION / 2 / <section_name>`."""
    header_re = re.compile(
        rb"(?:^|\r?\n)[ \t]*0[ \t]*\r?\n[ \t]*SECTION[ \t]*\r?\n[ \t]*2[ \t]*\r?\n[ \t]*$"
    )
    chunk_size = 8 * 1024 * 1024
    overlap = 64
    offset = 0
    name_len = len(section_name)
    with path.open("rb") as f:
        prev = b""
        while True:
            chunk = f.read(chunk_size)
            if not chunk:
                return None
            buf = prev + chunk
            pos = buf.find(section_name)
            while pos != -1:
                after = pos + name_len
                # Check trailing whitespace + newline after section_name.
                end_line = buf.find(b"\n", after)
                if end_line != -1 and buf[after:end_line].strip() == b"":
                    prefix_start = max(0, pos - 48)
                    if header_re.search(buf[prefix_start:pos]):
                        return offset - len(prev) + end_line + 1
                pos = buf.find(section_name, pos + 1)
            offset += len(chunk)
            prev = buf[-overlap:] if len(buf) > overlap else buf


def _parse_header_ascii(path: Path) -> tuple[str, int | None, tuple[float, float], bool]:
    """Read key HEADER variables from an ASCII DXF without scanning the full file."""
    dxf_version = "UNKNOWN"
    insunits: int | None = None
    ucs_org = [0.0, 0.0]
    ucs_xdir = [1.0, 0.0, 0.0]
    ucs_ydir = [0.0, 1.0, 0.0]

    header_off = _find_section_offset(path, b"HEADER")
    if header_off is None:
        return dxf_version, insunits, (0.0, 0.0), False

    cur_var: str | None = None
    with path.open("r", encoding="latin-1", errors="replace") as f:
        f.seek(header_off)
        while True:
            c = f.readline()
            if not c:
                break
            v = f.readline()
            if not v:
                break
            code = c.strip()
            val = v.strip()
            if code == "0" and val == "ENDSEC":
                break
            if code == "9":
                cur_var = val
            elif cur_var == "$ACADVER" and code == "1":
                dxf_version = val
            elif cur_var == "$INSUNITS" and code == "70":
                try:
                    insunits = int(val)
                except ValueError:
                    insunits = None
            elif cur_var == "$UCSORG":
                if code == "10":
                    ucs_org[0] = float(val)
                elif code == "20":
                    ucs_org[1] = float(val)
            elif cur_var == "$UCSXDIR":
                if code == "10":
                    ucs_xdir[0] = float(val)
                elif code == "20":
                    ucs_xdir[1] = float(val)
                elif code == "30":
                    ucs_xdir[2] = float(val)
            elif cur_var == "$UCSYDIR":
                if code == "10":
                    ucs_ydir[0] = float(val)
                elif code == "20":
                    ucs_ydir[1] = float(val)
                elif code == "30":
                    ucs_ydir[2] = float(val)

    non_standard_ucs = (
        abs(ucs_xdir[0] - 1.0) > 1e-6
        or abs(ucs_xdir[1]) > 1e-6
        or abs(ucs_ydir[0]) > 1e-6
        or abs(ucs_ydir[1] - 1.0) > 1e-6
    )
    return dxf_version, insunits, (ucs_org[0], ucs_org[1]), non_standard_ucs


def _read_dxf_fast_ascii(path: Path) -> CADDocument | None:
    """Fast streaming ASCII DXF parser for pure ENTITIES files.

    Returns None when the file requires full ezdxf parsing (binary DXF, INSERT
    entities in modelspace, non-default OCS extrusion vectors, or missing ENTITIES).
    """
    with path.open("rb") as fb:
        head = fb.read(64)
    if head.startswith(b"AutoCAD Binary DXF"):
        return None

    entities_off = _find_section_offset(path, b"ENTITIES")
    if entities_off is None:
        return None

    dxf_version, insunits, ucs_origin, non_standard_ucs = _parse_header_ascii(path)

    rects_list: list[tuple[float, float, float, float]] = []
    rect_layer_ids: list[int] = []
    rect_colors: list[int] = []
    polygons: list[GeneralPolygon] = []

    layer_to_id: dict[str, int] = {}
    layer_names: list[str] = []
    colors_seen: set[int] = set()
    unsupported: Counter[str] = Counter()
    warnings: list[str] = []
    if non_standard_ucs:
        warnings.append("DXF defines a rotated UCS axis ($UCSXDIR/$UCSYDIR); coordinates are extracted in WCS.")

    width_warn_count = 0

    def get_layer_id(name: str) -> int:
        lid = layer_to_id.get(name)
        if lid is None:
            lid = len(layer_names)
            layer_to_id[name] = lid
            layer_names.append(name)
        return lid

    def finish_lw(ent: dict[str, Any]) -> None:
        nonlocal width_warn_count
        if ent["in_paperspace"]:
            return
        xs = ent["xs"]
        ys = ent["ys"]
        layer = ent["layer"]
        color = ent["color"]
        get_layer_id(layer)
        if color is not None:
            colors_seen.add(color)
        if ent["has_width"]:
            width_warn_count += 1
        if ent["has_bulge"]:
            unsupported["LWPOLYLINE_WITH_BULGE"] += 1
            return

        pts = list(zip(xs, ys))
        is_closed = bool(ent["flags"] & 1)
        if not is_closed and len(pts) >= 4:
            if abs(pts[0][0] - pts[-1][0]) <= COORD_TOL and abs(pts[0][1] - pts[-1][1]) <= COORD_TOL:
                is_closed = True
        if not is_closed:
            unsupported["OPEN_LWPOLYLINE"] += 1
            return

        kind, payload = classify_closed_polygon(pts)
        if kind == "axis_rect":
            rects_list.append(payload)
            rect_layer_ids.append(get_layer_id(layer))
            rect_colors.append(-1 if color is None else color)
        elif kind == "rotated_rect":
            arr, w, h, ang = payload
            polygons.append(
                GeneralPolygon(
                    vertices=arr,
                    layer=layer,
                    color=color,
                    entity_type="LWPOLYLINE",
                    is_rotated_rect=True,
                    rect_width=w,
                    rect_height=h,
                    rotation_deg=ang,
                )
            )
        elif kind == "polygon":
            polygons.append(
                GeneralPolygon(
                    vertices=payload,
                    layer=layer,
                    color=color,
                    entity_type="LWPOLYLINE",
                )
            )
        else:
            unsupported["DEGENERATE_LWPOLYLINE"] += 1

    def finish_polyline(pl: dict[str, Any]) -> None:
        if pl["in_paperspace"]:
            return
        layer = pl["layer"]
        color = pl["color"]
        get_layer_id(layer)
        if color is not None:
            colors_seen.add(color)
        flags = pl["flags"]
        if flags & (16 | 64):
            unsupported["POLYLINE_MESH"] += 1
            return
        if pl["has_bulge"]:
            unsupported["POLYLINE_WITH_BULGE"] += 1
            return

        pts = pl["verts"]
        is_closed = bool(flags & 1)
        if not is_closed and len(pts) >= 4:
            if abs(pts[0][0] - pts[-1][0]) <= COORD_TOL and abs(pts[0][1] - pts[-1][1]) <= COORD_TOL:
                is_closed = True
        if not is_closed:
            unsupported["OPEN_POLYLINE"] += 1
            return

        kind, payload = classify_closed_polygon(pts)
        if kind == "axis_rect":
            rects_list.append(payload)
            rect_layer_ids.append(get_layer_id(layer))
            rect_colors.append(-1 if color is None else color)
        elif kind == "rotated_rect":
            arr, w, h, ang = payload
            polygons.append(
                GeneralPolygon(
                    vertices=arr,
                    layer=layer,
                    color=color,
                    entity_type="POLYLINE",
                    is_rotated_rect=True,
                    rect_width=w,
                    rect_height=h,
                    rotation_deg=ang,
                )
            )
        elif kind == "polygon":
            polygons.append(
                GeneralPolygon(
                    vertices=payload,
                    layer=layer,
                    color=color,
                    entity_type="POLYLINE",
                )
            )
        else:
            unsupported["DEGENERATE_POLYLINE"] += 1

    etype: str | None = None
    cur_lw: dict[str, Any] | None = None
    cur_pl: dict[str, Any] | None = None
    cur_vert: list[float] | None = None
    cur_other_paperspace = False
    cur_other_type: str | None = None

    with path.open("r", encoding="latin-1", errors="replace") as f:
        f.seek(entities_off)
        while True:
            c = f.readline()
            if not c:
                break
            v = f.readline()
            if not v:
                break
            code = c.strip()
            val = v.strip()

            if code == "0":
                if etype == "LWPOLYLINE" and cur_lw is not None:
                    finish_lw(cur_lw)
                    cur_lw = None
                elif cur_other_type is not None:
                    if not cur_other_paperspace:
                        unsupported[cur_other_type] += 1
                    cur_other_type = None
                    cur_other_paperspace = False

                if val == "ENDSEC":
                    break
                if val == "INSERT":
                    # Fall back to ezdxf for full block / nested-block / MINSERT resolution.
                    return None

                etype = val
                if val == "LWPOLYLINE":
                    cur_lw = {
                        "xs": [],
                        "ys": [],
                        "flags": 0,
                        "layer": "0",
                        "color": None,
                        "has_bulge": False,
                        "has_width": False,
                        "in_paperspace": False,
                    }
                elif val == "POLYLINE":
                    cur_pl = {
                        "verts": [],
                        "flags": 0,
                        "layer": "0",
                        "color": None,
                        "has_bulge": False,
                        "in_paperspace": False,
                    }
                    cur_vert = None
                elif val == "VERTEX":
                    if cur_pl is not None:
                        cur_vert = [0.0, 0.0]
                        cur_pl["verts"].append(cur_vert)
                elif val == "SEQEND":
                    if cur_pl is not None:
                        cur_pl["verts"] = [(p[0], p[1]) for p in cur_pl["verts"]]
                        finish_polyline(cur_pl)
                        cur_pl = None
                        cur_vert = None
                else:
                    cur_other_type = val
                    cur_other_paperspace = False
            else:
                # Non-default extrusion vector (OCS != WCS): let ezdxf transform accurately.
                if code in ("210", "220") and abs(float(val)) > 1e-6:
                    return None
                if code == "230" and abs(float(val) - 1.0) > 1e-6:
                    return None

                if etype == "LWPOLYLINE" and cur_lw is not None:
                    if code == "10":
                        cur_lw["xs"].append(float(val))
                    elif code == "20":
                        cur_lw["ys"].append(float(val))
                    elif code == "70":
                        cur_lw["flags"] = int(val)
                    elif code == "8":
                        cur_lw["layer"] = val
                    elif code == "62":
                        c_int = int(val)
                        if 1 <= c_int <= 255:
                            cur_lw["color"] = c_int
                    elif code == "42" and abs(float(val)) > 1e-9:
                        cur_lw["has_bulge"] = True
                    elif code in ("40", "41", "43") and abs(float(val)) > 1e-9:
                        cur_lw["has_width"] = True
                    elif code == "67" and int(val) == 1:
                        cur_lw["in_paperspace"] = True
                elif etype == "POLYLINE" and cur_pl is not None:
                    if code == "70":
                        cur_pl["flags"] = int(val)
                    elif code == "8":
                        cur_pl["layer"] = val
                    elif code == "62":
                        c_int = int(val)
                        if 1 <= c_int <= 255:
                            cur_pl["color"] = c_int
                    elif code == "67" and int(val) == 1:
                        cur_pl["in_paperspace"] = True
                elif etype == "VERTEX" and cur_pl is not None and cur_vert is not None:
                    if code == "10":
                        cur_vert[0] = float(val)
                    elif code == "20":
                        cur_vert[1] = float(val)
                    elif code == "42" and abs(float(val)) > 1e-9:
                        cur_pl["has_bulge"] = True
                elif cur_other_type is not None:
                    if code == "67" and int(val) == 1:
                        cur_other_paperspace = True

    if width_warn_count > 0:
        warnings.append(
            f"{width_warn_count:,} LWPOLYLINE entities carry non-zero polyline width; "
            "exact vertex boundaries are rasterized without added stroke thickness."
        )
    if unsupported:
        summary_str = ", ".join(f"{k}={v:,}" for k, v in sorted(unsupported.items()))
        warnings.append(f"Unsupported or open CAD entities were NOT rasterized: {summary_str}.")

    rects_arr = (
        np.asarray(rects_list, dtype=np.float64)
        if rects_list
        else np.empty((0, 4), dtype=np.float64)
    )
    insunits_name = INSUNITS_NAMES.get(insunits, f"Code {insunits}") if insunits is not None else "Unspecified"
    detected_unit = INSUNITS_TO_UNIT.get(insunits) if insunits is not None else None

    return CADDocument(
        path=path,
        parser_used="fast_ascii_stream",
        dxf_version=dxf_version,
        insunits_code=insunits,
        insunits_name=insunits_name,
        detected_unit=detected_unit,
        ucs_origin=ucs_origin,
        layers_present=sorted(layer_names),
        colors_present=sorted(colors_seen),
        rects=rects_arr,
        rect_layer_ids=np.asarray(rect_layer_ids, dtype=np.int32),
        rect_colors=np.asarray(rect_colors, dtype=np.int32),
        layer_names=layer_names,
        polygons=polygons,
        unsupported_entities=dict(unsupported),
        warnings=warnings,
    )


def _read_dxf_ezdxf(path: Path) -> CADDocument:
    """Full ezdxf parser supporting INSERTs, nested blocks, MINSERTs, and OCS transforms."""
    doc = ezdxf.readfile(str(path))
    header = doc.header

    dxf_version = str(doc.dxfversion)
    insunits = int(header.get("$INSUNITS", 0)) if "$INSUNITS" in header else None
    insunits_name = INSUNITS_NAMES.get(insunits, f"Code {insunits}") if insunits is not None else "Unspecified"
    detected_unit = INSUNITS_TO_UNIT.get(insunits) if insunits is not None else None

    ucs_raw = header.get("$UCSORG", (0.0, 0.0, 0.0))
    ucs_origin = (float(ucs_raw[0]), float(ucs_raw[1]))

    # Check OBJECTS section for AutoCAD associative array definitions.
    assoc_count = 0
    for obj in doc.objects:
        dtype = obj.dxftype()
        if "ASSOCARRAY" in dtype or dtype == "ACAD_ASSOCNETWORK":
            assoc_count += 1

    rects_list: list[tuple[float, float, float, float]] = []
    rect_layer_ids: list[int] = []
    rect_colors: list[int] = []
    polygons: list[GeneralPolygon] = []

    layer_to_id: dict[str, int] = {}
    layer_names: list[str] = []
    colors_seen: set[int] = set()
    unsupported: Counter[str] = Counter()
    warnings: list[str] = []
    resolved_inserts = 0
    width_warn_count = 0
    empty_assoc_blocks = 0

    def get_layer_id(name: str) -> int:
        lid = layer_to_id.get(name)
        if lid is None:
            lid = len(layer_names)
            layer_to_id[name] = lid
            layer_names.append(name)
        return lid

    def resolve_layer(ent_layer: str, parent_layer: str | None) -> str:
        if parent_layer is not None and ent_layer == "0":
            return parent_layer
        return ent_layer

    def resolve_color(ent_color: int, parent_color: int | None) -> int | None:
        # DXF color 256 = ByLayer (None), 0 = ByBlock (inherit parent), 1..255 = explicit ACI.
        if ent_color == 0:
            return parent_color
        if 1 <= ent_color <= 255:
            return ent_color
        return None

    def handle_entity(
        entity: Any,
        parent_layer: str | None,
        parent_color: int | None,
        depth: int,
        from_insert: bool,
    ) -> None:
        nonlocal resolved_inserts, width_warn_count, empty_assoc_blocks

        dxftype = entity.dxftype()
        raw_layer = str(getattr(entity.dxf, "layer", "0"))
        raw_color = int(getattr(entity.dxf, "color", 256))
        eff_layer = resolve_layer(raw_layer, parent_layer)
        eff_color = resolve_color(raw_color, parent_color)

        if dxftype == "INSERT":
            if depth >= MAX_BLOCK_DEPTH:
                warnings.append(f"Skipped nested INSERT '{entity.dxf.name}': exceeded max depth {MAX_BLOCK_DEPTH}.")
                unsupported["DEEP_NESTED_INSERT"] += 1
                return

            block_name = entity.dxf.name
            if block_name not in doc.blocks:
                warnings.append(f"INSERT references missing block '{block_name}'.")
                unsupported["MISSING_BLOCK_INSERT"] += 1
                return

            row_count = int(entity.dxf.get("row_count", 1))
            col_count = int(entity.dxf.get("column_count", 1))
            instances = list(entity.multi_insert()) if (row_count > 1 or col_count > 1) else [entity]

            yielded_any = False
            for inst in instances:
                resolved_inserts += 1
                for child in inst.virtual_entities():
                    yielded_any = True
                    handle_entity(child, eff_layer, eff_color, depth + 1, True)

            if not yielded_any:
                if block_name.startswith("*U"):
                    empty_assoc_blocks += 1
                warnings.append(
                    f"Block '{block_name}' yielded zero entities. If this is an associative array, "
                    "run AutoCAD EXPLODE on a copy of the drawing before exporting DXF."
                )
            return

        get_layer_id(eff_layer)
        if eff_color is not None:
            colors_seen.add(eff_color)

        if dxftype == "LWPOLYLINE":
            pts_xyb = list(entity.get_points("xyb"))
            if entity.dxf.get("const_width", 0.0) != 0.0 or any(
                (p[2] != 0.0 or p[3] != 0.0) for p in entity.get_points("xyse")
            ):
                width_warn_count += 1
            if any(abs(b) > 1e-9 for _, _, b in pts_xyb):
                unsupported["LWPOLYLINE_WITH_BULGE"] += 1
                return

            is_closed = bool(entity.closed)
            if not is_closed and len(pts_xyb) >= 4:
                if (
                    abs(pts_xyb[0][0] - pts_xyb[-1][0]) <= COORD_TOL
                    and abs(pts_xyb[0][1] - pts_xyb[-1][1]) <= COORD_TOL
                ):
                    is_closed = True
            if not is_closed:
                unsupported["OPEN_LWPOLYLINE"] += 1
                return

            ocs = entity.ocs()
            elev = float(entity.dxf.get("elevation", 0.0))
            wcs_pts = [(float(p.x), float(p.y)) for p in (ocs.to_wcs((x, y, elev)) for x, y, _ in pts_xyb)]

            kind, payload = classify_closed_polygon(wcs_pts)
            src_type = "INSERT->LWPOLYLINE" if from_insert else "LWPOLYLINE"
            if kind == "axis_rect":
                rects_list.append(payload)
                rect_layer_ids.append(get_layer_id(eff_layer))
                rect_colors.append(-1 if eff_color is None else eff_color)
            elif kind == "rotated_rect":
                arr, w, h, ang = payload
                polygons.append(
                    GeneralPolygon(
                        vertices=arr,
                        layer=eff_layer,
                        color=eff_color,
                        entity_type=src_type,
                        is_rotated_rect=True,
                        rect_width=w,
                        rect_height=h,
                        rotation_deg=ang,
                    )
                )
            elif kind == "polygon":
                polygons.append(
                    GeneralPolygon(
                        vertices=payload,
                        layer=eff_layer,
                        color=eff_color,
                        entity_type=src_type,
                    )
                )
            else:
                unsupported["DEGENERATE_LWPOLYLINE"] += 1
            return

        if dxftype == "POLYLINE":
            if entity.is_poly_face_mesh or entity.is_polygon_mesh:
                unsupported["POLYLINE_MESH"] += 1
                return
            if any(abs(float(v.dxf.get("bulge", 0.0))) > 1e-9 for v in entity.vertices):
                unsupported["POLYLINE_WITH_BULGE"] += 1
                return

            wcs_pts = [(float(p.x), float(p.y)) for p in entity.points_in_wcs()]
            is_closed = bool(entity.is_closed)
            if not is_closed and len(wcs_pts) >= 4:
                if (
                    abs(wcs_pts[0][0] - wcs_pts[-1][0]) <= COORD_TOL
                    and abs(wcs_pts[0][1] - wcs_pts[-1][1]) <= COORD_TOL
                ):
                    is_closed = True
            if not is_closed:
                unsupported["OPEN_POLYLINE"] += 1
                return

            kind, payload = classify_closed_polygon(wcs_pts)
            src_type = "INSERT->POLYLINE" if from_insert else "POLYLINE"
            if kind == "axis_rect":
                rects_list.append(payload)
                rect_layer_ids.append(get_layer_id(eff_layer))
                rect_colors.append(-1 if eff_color is None else eff_color)
            elif kind == "rotated_rect":
                arr, w, h, ang = payload
                polygons.append(
                    GeneralPolygon(
                        vertices=arr,
                        layer=eff_layer,
                        color=eff_color,
                        entity_type=src_type,
                        is_rotated_rect=True,
                        rect_width=w,
                        rect_height=h,
                        rotation_deg=ang,
                    )
                )
            elif kind == "polygon":
                polygons.append(
                    GeneralPolygon(
                        vertices=payload,
                        layer=eff_layer,
                        color=eff_color,
                        entity_type=src_type,
                    )
                )
            else:
                unsupported["DEGENERATE_POLYLINE"] += 1
            return

        unsupported[dxftype] += 1

    for entity in doc.modelspace():
        handle_entity(entity, None, None, 0, False)

    if width_warn_count > 0:
        warnings.append(
            f"{width_warn_count:,} LWPOLYLINE entities carry non-zero polyline width; "
            "exact vertex boundaries are rasterized without added stroke thickness."
        )
    if assoc_count > 0:
        warnings.append(
            f"Detected {assoc_count} AutoCAD associative object(s) in DXF OBJECTS. "
            "Anonymous array blocks were expanded via INSERT resolution; if any array "
            "items are missing, run EXPLODE on a copy of the drawing in AutoCAD."
        )
    if empty_assoc_blocks > 0:
        warnings.append(
            f"{empty_assoc_blocks} anonymous (*U) array block(s) had no extractable geometry; "
            "use the AutoCAD EXPLODE fallback workflow."
        )
    if unsupported:
        summary_str = ", ".join(f"{k}={v:,}" for k, v in sorted(unsupported.items()))
        warnings.append(f"Unsupported or open CAD entities were NOT rasterized: {summary_str}.")

    rects_arr = (
        np.asarray(rects_list, dtype=np.float64)
        if rects_list
        else np.empty((0, 4), dtype=np.float64)
    )

    return CADDocument(
        path=path,
        parser_used="ezdxf",
        dxf_version=dxf_version,
        insunits_code=insunits,
        insunits_name=insunits_name,
        detected_unit=detected_unit,
        ucs_origin=ucs_origin,
        layers_present=sorted(layer_names),
        colors_present=sorted(colors_seen),
        rects=rects_arr,
        rect_layer_ids=np.asarray(rect_layer_ids, dtype=np.int32),
        rect_colors=np.asarray(rect_colors, dtype=np.int32),
        layer_names=layer_names,
        polygons=polygons,
        unsupported_entities=dict(unsupported),
        warnings=warnings,
        associative_arrays_detected=assoc_count,
        resolved_insert_count=resolved_inserts,
    )


def read_dxf(
    path: str | Path,
    parser: Literal["auto", "fast", "ezdxf"] = "auto",
) -> CADDocument:
    """Load a DXF file and extract closed exposure-mask geometries.

    Parameters
    ----------
    path:
        Path to an AutoCAD DXF file (read-only).
    parser:
        - "auto": uses the fast ASCII streaming reader when safe (no modelspace
          INSERTs or non-default OCS extrusions), otherwise falls back to ezdxf.
        - "fast": forces the fast ASCII streaming reader (raises if unsuitable).
        - "ezdxf": forces full ezdxf parsing.
    """
    dxf_path = Path(path)
    if not dxf_path.is_file():
        raise FileNotFoundError(f"DXF file not found: {dxf_path}")

    if parser == "ezdxf":
        return _read_dxf_ezdxf(dxf_path)

    if parser in ("auto", "fast"):
        fast_doc = _read_dxf_fast_ascii(dxf_path)
        if fast_doc is not None:
            return fast_doc
        if parser == "fast":
            raise ValueError(
                f"Fast ASCII stream parser cannot parse {dxf_path.name} "
                "(file is binary DXF or contains INSERT / non-WCS extrusion entities)."
            )
        return _read_dxf_ezdxf(dxf_path)

    raise ValueError(f"Unknown parser mode '{parser}'. Expected 'auto', 'fast', or 'ezdxf'.")
