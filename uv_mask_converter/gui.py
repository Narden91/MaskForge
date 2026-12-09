"""Desktop GUI for UV Mask Converter — DXF to BMP (PySide6)."""

from __future__ import annotations

import json
import math
from pathlib import Path
import sys
from typing import Any

import numpy as np
from PySide6.QtCore import QPointF, QRectF, Qt, QThread, Signal
from PySide6.QtGui import QColor, QImage, QMouseEvent, QPainter, QPen, QPolygonF, QWheelEvent
from PySide6.QtWidgets import (
    QApplication,
    QCheckBox,
    QComboBox,
    QDoubleSpinBox,
    QFileDialog,
    QFormLayout,
    QGroupBox,
    QHBoxLayout,
    QLabel,
    QLineEdit,
    QListWidget,
    QListWidgetItem,
    QMainWindow,
    QMessageBox,
    QPlainTextEdit,
    QPushButton,
    QScrollArea,
    QSpinBox,
    QSplitter,
    QStatusBar,
    QTabWidget,
    QVBoxLayout,
    QWidget,
)

from uv_mask_converter.bmp_exporter import export_bmp
from uv_mask_converter.cad_reader import CADDocument, FilteredGeometry, read_dxf
from uv_mask_converter.config import UNIT_TO_UM, MachineConfig
from uv_mask_converter.geometry_validation import resolve_exposure_origin
from uv_mask_converter.image_analysis import BMPAnalysisReport, analyze_bmp, analyze_mask_array, compare_bmps
from uv_mask_converter.rasterizer import RasterizationResult, rasterize_document


class _LoadDXFWorker(QThread):
    finished_doc = Signal(object)
    failed = Signal(str)

    def __init__(self, path: Path) -> None:
        super().__init__()
        self._path = path

    def run(self) -> None:
        try:
            doc = read_dxf(self._path)
            self.finished_doc.emit(doc)
        except Exception as exc:  # pragma: no cover - GUI error path
            self.failed.emit(str(exc))


class _ConvertWorker(QThread):
    finished_result = Signal(object, object)
    failed = Signal(str)

    def __init__(self, doc: CADDocument, cfg: MachineConfig, geom: FilteredGeometry) -> None:
        super().__init__()
        self._doc = doc
        self._cfg = cfg
        self._geom = geom

    def run(self) -> None:
        try:
            rast = rasterize_document(self._doc, self._cfg, geom=self._geom)
            fg_bright = self._cfg.active_foreground_value > self._cfg.active_background_value
            qa = analyze_mask_array(
                rast.intensity_image,
                source=str(self._doc.path),
                bit_depth=self._cfg.bit_depth,
                compression=0,
                foreground_is_bright=fg_bright,
            )
            self.finished_result.emit(rast, qa)
        except Exception as exc:  # pragma: no cover - GUI error path
            self.failed.emit(str(exc))


class CADPreviewCanvas(QWidget):
    """Zoom/pan vector preview of original CAD geometries and exposure window."""

    view_changed = Signal(float, float, float)  # center_x_cad, center_y_cad, px_per_cad
    cursor_moved = Signal(float, float)         # x_cad, y_cad

    def __init__(self) -> None:
        super().__init__()
        self.setMinimumSize(300, 300)
        self.setMouseTracking(True)
        self._geom: FilteredGeometry | None = None
        self._exposure_rect: tuple[float, float, float, float] | None = None  # x0, y0, x1, y1 (Y-up)
        self._center_x = 0.0
        self._center_y = 0.0
        self._scale = 1.0  # screen pixels per CAD unit
        self._dragging = False
        self._last_pos = QPointF()

    def set_geometry(
        self,
        geom: FilteredGeometry | None,
        exposure_rect: tuple[float, float, float, float] | None = None,
        fit: bool = True,
    ) -> None:
        self._geom = geom
        self._exposure_rect = exposure_rect
        if fit:
            self.fit_view()
        else:
            self.update()

    def set_exposure_rect(self, exposure_rect: tuple[float, float, float, float] | None) -> None:
        self._exposure_rect = exposure_rect
        self.update()

    def fit_view(self) -> None:
        bb = self._geom.bounding_box() if self._geom is not None else None
        if bb is None:
            bb = self._exposure_rect
        if bb is None:
            self._center_x, self._center_y, self._scale = 0.0, 0.0, 1.0
            self.update()
            return
        x0, y0, x1, y1 = bb
        span_x = max(x1 - x0, 1e-6)
        span_y = max(y1 - y0, 1e-6)
        self._center_x = 0.5 * (x0 + x1)
        self._center_y = 0.5 * (y0 + y1)
        pad_w = max(self.width() - 24, 50)
        pad_h = max(self.height() - 24, 50)
        self._scale = min(pad_w / span_x, pad_h / span_y)
        self.update()

    def sync_view(self, center_x: float, center_y: float, scale: float) -> None:
        self._center_x = center_x
        self._center_y = center_y
        self._scale = max(1e-6, scale)
        self.update()

    def _cad_to_screen(self, x: float, y: float) -> tuple[float, float]:
        sx = 0.5 * self.width() + (x - self._center_x) * self._scale
        sy = 0.5 * self.height() - (y - self._center_y) * self._scale
        return sx, sy

    def _screen_to_cad(self, sx: float, sy: float) -> tuple[float, float]:
        x = self._center_x + (sx - 0.5 * self.width()) / self._scale
        y = self._center_y - (sy - 0.5 * self.height()) / self._scale
        return x, y

    def wheelEvent(self, event: QWheelEvent) -> None:
        delta = event.angleDelta().y()
        if delta == 0:
            return
        pos = event.position()
        before_x, before_y = self._screen_to_cad(pos.x(), pos.y())
        factor = 1.25 if delta > 0 else 0.8
        self._scale = float(np.clip(self._scale * factor, 1e-5, 1e5))
        after_x, after_y = self._screen_to_cad(pos.x(), pos.y())
        self._center_x += before_x - after_x
        self._center_y += before_y - after_y
        self.update()
        self.view_changed.emit(self._center_x, self._center_y, self._scale)

    def mousePressEvent(self, event: QMouseEvent) -> None:
        if event.button() == Qt.MouseButton.LeftButton:
            self._dragging = True
            self._last_pos = event.position()

    def mouseMoveEvent(self, event: QMouseEvent) -> None:
        pos = event.position()
        if self._dragging:
            dx = pos.x() - self._last_pos.x()
            dy = pos.y() - self._last_pos.y()
            self._center_x -= dx / self._scale
            self._center_y += dy / self._scale
            self._last_pos = pos
            self.update()
            self.view_changed.emit(self._center_x, self._center_y, self._scale)
        cx, cy = self._screen_to_cad(pos.x(), pos.y())
        self.cursor_moved.emit(cx, cy)

    def mouseReleaseEvent(self, event: QMouseEvent) -> None:
        if event.button() == Qt.MouseButton.LeftButton:
            self._dragging = False

    def paintEvent(self, event: Any) -> None:
        p = QPainter(self)
        p.setRenderHint(QPainter.RenderHint.Antialiasing, False)
        p.fillRect(self.rect(), QColor(18, 20, 24))

        if self._geom is None:
            p.setPen(QColor(150, 155, 165))
            p.drawText(self.rect(), Qt.AlignmentFlag.AlignCenter, "Load a DXF file to preview CAD geometry")
            return

        vx0, vy1 = self._screen_to_cad(0.0, 0.0)
        vx1, vy0 = self._screen_to_cad(float(self.width()), float(self.height()))

        # Draw exposure window outline.
        if self._exposure_rect is not None:
            ex0, ey0, ex1, ey1 = self._exposure_rect
            sx0, sy1 = self._cad_to_screen(ex0, ey0)
            sx1, sy0 = self._cad_to_screen(ex1, ey1)
            p.setPen(QPen(QColor(255, 175, 45), 1, Qt.PenStyle.DashLine))
            p.drawRect(QRectF(sx0, sy0, sx1 - sx0, sy1 - sy0))

        # Viewport-culled vector rectangles.
        rects = self._geom.rects
        subsampled_note = False
        if len(rects) > 0:
            vis = (
                (rects[:, 2] >= vx0)
                & (rects[:, 0] <= vx1)
                & (rects[:, 3] >= vy0)
                & (rects[:, 1] <= vy1)
            )
            vis_rects = rects[vis]
            max_draw = 18_000
            if len(vis_rects) > max_draw:
                step = max(1, len(vis_rects) // max_draw)
                vis_rects = vis_rects[::step]
                subsampled_note = True

            half_w = 0.5 * self.width()
            half_h = 0.5 * self.height()
            s = self._scale
            cx, cy = self._center_x, self._center_y
            sx0_arr = half_w + (vis_rects[:, 0] - cx) * s
            sx1_arr = half_w + (vis_rects[:, 2] - cx) * s
            sy0_arr = half_h - (vis_rects[:, 3] - cy) * s
            sy1_arr = half_h - (vis_rects[:, 1] - cy) * s

            p.setPen(QPen(QColor(95, 210, 255), 1))
            p.setBrush(QColor(45, 150, 210, 140))
            for x0, y0, x1, y1 in zip(sx0_arr, sy0_arr, sx1_arr, sy1_arr):
                p.drawRect(QRectF(float(x0), float(y0), max(1.0, float(x1 - x0)), max(1.0, float(y1 - y0))))

        # Draw closed general polygons (e.g., rotated squares or label outlines).
        if self._geom.polygons:
            p.setPen(QPen(QColor(255, 220, 90), 1))
            p.setBrush(QColor(235, 185, 50, 130))
            for poly in self._geom.polygons:
                px0, py0, px1, py1 = poly.bbox
                if px1 < vx0 or px0 > vx1 or py1 < vy0 or py0 > vy1:
                    continue
                qpoly = QPolygonF()
                for vx, vy in poly.vertices:
                    sx, sy = self._cad_to_screen(float(vx), float(vy))
                    qpoly.append(QPointF(sx, sy))
                p.drawPolygon(qpoly)

        # Overlay label.
        p.setPen(QColor(215, 220, 225))
        note = "CAD Vector View (dashed = exposure window)"
        if subsampled_note:
            note += " — zoomed out (subsampled; zoom in for all vectors)"
        p.drawText(8, 18, note)


class BitmapPreviewCanvas(QWidget):
    """Strict nearest-neighbor bitmap viewer with zoom, pan, pixel grid, and inspector."""

    pixel_hovered = Signal(int, int, int)       # col, row, intensity
    view_changed = Signal(float, float, float)  # center_col, center_row, zoom

    def __init__(self) -> None:
        super().__init__()
        self.setMinimumSize(300, 300)
        self.setMouseTracking(True)
        self._arr: np.ndarray | None = None
        self._qimage: QImage | None = None
        self._center_col = 0.0
        self._center_row = 0.0
        self._zoom = 1.0  # screen pixels per bitmap pixel
        self._show_grid = True
        self._dragging = False
        self._last_pos = QPointF()

    def set_bitmap(self, intensity: np.ndarray | None, fit: bool = True) -> None:
        if intensity is None:
            self._arr = None
            self._qimage = None
            self.update()
            return
        self._arr = np.ascontiguousarray(intensity, dtype=np.uint8)
        H, W = self._arr.shape
        # Construct QImage referencing contiguous grayscale buffer (keep self._arr alive).
        self._qimage = QImage(self._arr.data, W, H, W, QImage.Format.Format_Grayscale8)
        if fit:
            self.fit_view()
        else:
            self.update()

    def set_show_grid(self, show: bool) -> None:
        self._show_grid = show
        self.update()

    def fit_view(self) -> None:
        if self._arr is None:
            return
        H, W = self._arr.shape
        self._center_col = 0.5 * W
        self._center_row = 0.5 * H
        pad_w = max(self.width() - 24, 50)
        pad_h = max(self.height() - 24, 50)
        self._zoom = min(pad_w / max(W, 1), pad_h / max(H, 1))
        self.update()

    def set_zoom(self, zoom: float) -> None:
        self._zoom = float(np.clip(zoom, 0.02, 128.0))
        self.update()
        self.view_changed.emit(self._center_col, self._center_row, self._zoom)

    def sync_view(self, center_col: float, center_row: float, zoom: float) -> None:
        self._center_col = center_col
        self._center_row = center_row
        self._zoom = float(np.clip(zoom, 0.02, 128.0))
        self.update()

    def _screen_to_pixel(self, sx: float, sy: float) -> tuple[float, float]:
        col = self._center_col + (sx - 0.5 * self.width()) / self._zoom
        row = self._center_row + (sy - 0.5 * self.height()) / self._zoom
        return col, row

    def _pixel_to_screen(self, col: float, row: float) -> tuple[float, float]:
        sx = 0.5 * self.width() + (col - self._center_col) * self._zoom
        sy = 0.5 * self.height() + (row - self._center_row) * self._zoom
        return sx, sy

    def wheelEvent(self, event: QWheelEvent) -> None:
        delta = event.angleDelta().y()
        if delta == 0 or self._arr is None:
            return
        pos = event.position()
        b_col, b_row = self._screen_to_pixel(pos.x(), pos.y())
        factor = 1.25 if delta > 0 else 0.8
        self._zoom = float(np.clip(self._zoom * factor, 0.02, 128.0))
        a_col, a_row = self._screen_to_pixel(pos.x(), pos.y())
        self._center_col += b_col - a_col
        self._center_row += b_row - a_row
        self.update()
        self.view_changed.emit(self._center_col, self._center_row, self._zoom)

    def mousePressEvent(self, event: QMouseEvent) -> None:
        if event.button() == Qt.MouseButton.LeftButton:
            self._dragging = True
            self._last_pos = event.position()

    def mouseMoveEvent(self, event: QMouseEvent) -> None:
        pos = event.position()
        if self._dragging and self._arr is not None:
            dx = pos.x() - self._last_pos.x()
            dy = pos.y() - self._last_pos.y()
            self._center_col -= dx / self._zoom
            self._center_row -= dy / self._zoom
            self._last_pos = pos
            self.update()
            self.view_changed.emit(self._center_col, self._center_row, self._zoom)
        if self._arr is not None:
            c_f, r_f = self._screen_to_pixel(pos.x(), pos.y())
            col = int(math.floor(c_f))
            row = int(math.floor(r_f))
            H, W = self._arr.shape
            if 0 <= row < H and 0 <= col < W:
                self.pixel_hovered.emit(col, row, int(self._arr[row, col]))

    def mouseReleaseEvent(self, event: QMouseEvent) -> None:
        if event.button() == Qt.MouseButton.LeftButton:
            self._dragging = False

    def paintEvent(self, event: Any) -> None:
        p = QPainter(self)
        # Explicitly disable smoothing/antialiasing so previews always use nearest-neighbor.
        p.setRenderHint(QPainter.RenderHint.SmoothPixmapTransform, False)
        p.setRenderHint(QPainter.RenderHint.Antialiasing, False)
        p.fillRect(self.rect(), QColor(28, 30, 36))

        if self._arr is None or self._qimage is None:
            p.setPen(QColor(150, 155, 165))
            p.drawText(self.rect(), Qt.AlignmentFlag.AlignCenter, "Click 'Convert / Preview' to rasterize bitmap")
            return

        H, W = self._arr.shape
        c0_f, r0_f = self._screen_to_pixel(0.0, 0.0)
        c1_f, r1_f = self._screen_to_pixel(float(self.width()), float(self.height()))

        c0 = max(0, int(math.floor(c0_f)))
        r0 = max(0, int(math.floor(r0_f)))
        c1 = min(W, int(math.ceil(c1_f)))
        r1 = min(H, int(math.ceil(r1_f)))

        if c0 < c1 and r0 < r1:
            sx0, sy0 = self._pixel_to_screen(float(c0), float(r0))
            sx1, sy1 = self._pixel_to_screen(float(c1), float(r1))
            src_rect = QRectF(float(c0), float(r0), float(c1 - c0), float(r1 - r0))
            dst_rect = QRectF(sx0, sy0, sx1 - sx0, sy1 - sy0)
            p.drawImage(dst_rect, self._qimage, src_rect)

            # Optional individual-pixel grid overlay when zoomed in enough to read pixels cleanly.
            if self._show_grid and self._zoom >= 6.0:
                p.setPen(QPen(QColor(65, 130, 175, 135), 1))
                for col in range(c0, c1 + 1):
                    x_s, _ = self._pixel_to_screen(float(col), float(r0))
                    p.drawLine(QPointF(x_s, sy0), QPointF(x_s, sy1))
                for row in range(r0, r1 + 1):
                    _, y_s = self._pixel_to_screen(float(c0), float(row))
                    p.drawLine(QPointF(sx0, y_s), QPointF(sx1, y_s))

        # Image border outline.
        bx0, by0 = self._pixel_to_screen(0.0, 0.0)
        bx1, by1 = self._pixel_to_screen(float(W), float(H))
        p.setPen(QPen(QColor(255, 175, 45), 1))
        p.drawRect(QRectF(bx0, by0, bx1 - bx0, by1 - by0))

        p.setPen(QColor(215, 220, 225))
        p.drawText(8, 18, f"Bitmap Preview (Nearest-Neighbor | {W}x{H} px | Zoom {self._zoom:.2f}x)")


class UVMaskConverterWindow(QMainWindow):
    """Main desktop window: UV Mask Converter — DXF to BMP."""

    def __init__(self) -> None:
        super().__init__()
        self.setWindowTitle("UV Mask Converter — DXF to BMP")
        self.resize(1440, 880)

        self._doc: CADDocument | None = None
        self._last_result: RasterizationResult | None = None
        self._last_qa: BMPAnalysisReport | None = None
        self._last_cfg: MachineConfig | None = None
        self._updating_fields = False
        self._syncing_views = False
        self._load_worker: _LoadDXFWorker | None = None
        self._conv_worker: _ConvertWorker | None = None

        self._build_ui()
        self._connect_signals()
        self._refresh_exposure_from_pixel_size()

    def _build_ui(self) -> None:
        central = QWidget()
        self.setCentralWidget(central)
        main_layout = QHBoxLayout(central)
        main_layout.setContentsMargins(8, 8, 8, 8)

        outer_split = QSplitter(Qt.Orientation.Horizontal)
        main_layout.addWidget(outer_split)

        # ---- Left Controls Column (Scrollable) ----
        scroll = QScrollArea()
        scroll.setWidgetResizable(True)
        scroll.setHorizontalScrollBarPolicy(Qt.ScrollBarPolicy.ScrollBarAlwaysOff)
        scroll.setMinimumWidth(430)
        scroll.setMaximumWidth(520)
        ctrl_widget = QWidget()
        ctrl_layout = QVBoxLayout(ctrl_widget)
        ctrl_layout.setContentsMargins(6, 6, 6, 6)
        ctrl_layout.setSpacing(8)
        scroll.setWidget(ctrl_widget)
        outer_split.addWidget(scroll)

        # 1) Input Group
        grp_in = QGroupBox("1. Input CAD && Output")
        in_form = QFormLayout(grp_in)
        in_form.setFieldGrowthPolicy(QFormLayout.FieldGrowthPolicy.ExpandingFieldsGrow)

        dxf_row = QHBoxLayout()
        self.dxf_path_edit = QLineEdit()
        self.dxf_path_edit.setReadOnly(True)
        self.btn_browse_dxf = QPushButton("Open...")
        dxf_row.addWidget(self.dxf_path_edit, stretch=1)
        dxf_row.addWidget(self.btn_browse_dxf)
        in_form.addRow("DXF file:", dxf_row)

        out_row = QHBoxLayout()
        self.out_dir_edit = QLineEdit(str((Path.cwd() / "output").resolve()))
        self.btn_browse_out = QPushButton("Dir...")
        out_row.addWidget(self.out_dir_edit, stretch=1)
        out_row.addWidget(self.btn_browse_out)
        in_form.addRow("Output dir:", out_row)

        self.cad_info_label = QLabel("No DXF loaded.")
        self.cad_info_label.setWordWrap(True)
        self.cad_info_label.setMinimumHeight(46)
        self.cad_info_label.setAlignment(Qt.AlignmentFlag.AlignTop | Qt.AlignmentFlag.AlignLeft)
        in_form.addRow("CAD info:", self.cad_info_label)

        self.layer_list = QListWidget()
        self.layer_list.setMaximumHeight(70)
        in_form.addRow("Layers:", self.layer_list)

        self.chk_general_polys = QCheckBox("Fill non-rect closed polygons (rotated / labels)")
        self.chk_general_polys.setChecked(True)
        in_form.addRow(self.chk_general_polys)

        self.exclude_colors_edit = QLineEdit()
        self.exclude_colors_edit.setPlaceholderText("ACI colors to skip, e.g. 139")
        in_form.addRow("Skip colors:", self.exclude_colors_edit)
        ctrl_layout.addWidget(grp_in)

        # 2) Machine & Coordinate Settings Group
        grp_mach = QGroupBox("2. Machine && Coordinate Settings")
        m_form = QFormLayout(grp_mach)
        m_form.setFieldGrowthPolicy(QFormLayout.FieldGrowthPolicy.ExpandingFieldsGrow)

        res_row = QHBoxLayout()
        self.spin_width = QSpinBox()
        self.spin_width.setRange(1, 65536)
        self.spin_width.setValue(1920)
        self.spin_height = QSpinBox()
        self.spin_height.setRange(1, 65536)
        self.spin_height.setValue(1080)
        res_row.addWidget(QLabel("W"))
        res_row.addWidget(self.spin_width, stretch=1)
        res_row.addWidget(QLabel("H"))
        res_row.addWidget(self.spin_height, stretch=1)
        m_form.addRow("Bitmap (px):", res_row)

        self.btn_fit_canvas = QPushButton("Size canvas to CAD BBox (1:1 physical scale)")
        m_form.addRow(self.btn_fit_canvas)

        px_row = QHBoxLayout()
        self.spin_px_x = QDoubleSpinBox()
        self.spin_px_x.setRange(0.0001, 100_000.0)
        self.spin_px_x.setDecimals(4)
        self.spin_px_x.setValue(1.0)
        self.spin_px_y = QDoubleSpinBox()
        self.spin_px_y.setRange(0.0001, 100_000.0)
        self.spin_px_y.setDecimals(4)
        self.spin_px_y.setValue(1.0)
        self.chk_isotropic = QCheckBox("X=Y")
        self.chk_isotropic.setChecked(True)
        px_row.addWidget(self.spin_px_x, stretch=1)
        px_row.addWidget(self.spin_px_y, stretch=1)
        px_row.addWidget(self.chk_isotropic)
        m_form.addRow("Pixel (um):", px_row)

        self.spin_mag = QDoubleSpinBox()
        self.spin_mag.setRange(0.001, 1000.0)
        self.spin_mag.setDecimals(4)
        self.spin_mag.setValue(1.0)
        m_form.addRow("Optical mag:", self.spin_mag)

        exp_row = QHBoxLayout()
        self.spin_exp_w = QDoubleSpinBox()
        self.spin_exp_w.setRange(0.001, 1e9)
        self.spin_exp_w.setDecimals(2)
        self.spin_exp_h = QDoubleSpinBox()
        self.spin_exp_h.setRange(0.001, 1e9)
        self.spin_exp_h.setDecimals(2)
        exp_row.addWidget(QLabel("W"))
        exp_row.addWidget(self.spin_exp_w, stretch=1)
        exp_row.addWidget(QLabel("H"))
        exp_row.addWidget(self.spin_exp_h, stretch=1)
        m_form.addRow("Area (um):", exp_row)

        self.combo_unit = QComboBox()
        self.combo_unit.addItems(["um", "mm", "nm", "cm", "m", "in", "mil"])
        m_form.addRow("CAD unit:", self.combo_unit)

        self.combo_origin = QComboBox()
        self.combo_origin.addItems(["bbox_min", "bbox_center", "ucs", "wcs", "custom"])
        m_form.addRow("Origin mode:", self.combo_origin)

        org_row = QHBoxLayout()
        self.spin_org_x = QDoubleSpinBox()
        self.spin_org_x.setRange(-1e9, 1e9)
        self.spin_org_x.setDecimals(3)
        self.spin_org_y = QDoubleSpinBox()
        self.spin_org_y.setRange(-1e9, 1e9)
        self.spin_org_y.setDecimals(3)
        org_row.addWidget(QLabel("X"))
        org_row.addWidget(self.spin_org_x, stretch=1)
        org_row.addWidget(QLabel("Y"))
        org_row.addWidget(self.spin_org_y, stretch=1)
        m_form.addRow("Origin/Mgn:", org_row)

        self.chk_ucs_offset = QCheckBox("Apply DXF $UCSORG offset for custom origin")
        self.chk_ucs_offset.setChecked(True)
        m_form.addRow(self.chk_ucs_offset)

        self.combo_bit_depth = QComboBox()
        self.combo_bit_depth.addItem("8-bit binary (0 / 255)", 8)
        self.combo_bit_depth.addItem("1-bit monochrome", 1)
        self.combo_bit_depth.addItem("24-bit RGB binary", 24)
        m_form.addRow("BMP bit depth:", self.combo_bit_depth)

        ori_row = QHBoxLayout()
        self.chk_invert = QCheckBox("Invert B/W")
        self.chk_flip_h = QCheckBox("Flip H")
        self.chk_flip_v = QCheckBox("Flip V")
        ori_row.addWidget(self.chk_invert)
        ori_row.addWidget(self.chk_flip_h)
        ori_row.addWidget(self.chk_flip_v)
        m_form.addRow("Polarity / Flip:", ori_row)

        self.combo_rotate = QComboBox()
        for deg in (0, 90, 180, 270):
            self.combo_rotate.addItem(f"{deg}°", deg)
        m_form.addRow("Rotate CW:", self.combo_rotate)

        cfg_btns = QHBoxLayout()
        self.btn_load_cfg = QPushButton("Load Config...")
        self.btn_save_cfg = QPushButton("Save Config...")
        cfg_btns.addWidget(self.btn_load_cfg)
        cfg_btns.addWidget(self.btn_save_cfg)
        m_form.addRow(cfg_btns)

        ctrl_layout.addWidget(grp_mach)

        # 3) Actions Group
        grp_act = QGroupBox("3. Conversion && QA")
        act_layout = QVBoxLayout(grp_act)

        self.btn_convert = QPushButton("Convert / Preview")
        self.btn_convert.setMinimumHeight(34)
        self.btn_export = QPushButton("Export BMP...")
        self.btn_export.setMinimumHeight(34)
        self.btn_export.setEnabled(False)
        self.btn_analyze_bmp = QPushButton("Analyze / Compare Existing BMP...")

        act_layout.addWidget(self.btn_convert)
        act_layout.addWidget(self.btn_export)
        act_layout.addWidget(self.btn_analyze_bmp)
        ctrl_layout.addWidget(grp_act)
        ctrl_layout.addStretch(1)

        # ---- Right Preview + Diagnostics Column ----
        right_split = QSplitter(Qt.Orientation.Vertical)
        outer_split.addWidget(right_split)

        preview_container = QWidget()
        preview_layout = QVBoxLayout(preview_container)
        preview_layout.setContentsMargins(0, 0, 0, 0)

        # Preview toolbar
        tb = QHBoxLayout()
        self.btn_fit_views = QPushButton("Fit Views")
        self.btn_zoom_1x = QPushButton("Bitmap 1:1")
        self.btn_zoom_16x = QPushButton("Inspect 16x")
        self.chk_grid = QCheckBox("Pixel Grid (>=6x)")
        self.chk_grid.setChecked(True)
        self.chk_sync = QCheckBox("Sync CAD && Bitmap Pan/Zoom")
        self.chk_sync.setChecked(True)
        self.inspector_label = QLabel("Hover bitmap to inspect pixels")
        tb.addWidget(self.btn_fit_views)
        tb.addWidget(self.btn_zoom_1x)
        tb.addWidget(self.btn_zoom_16x)
        tb.addWidget(self.chk_grid)
        tb.addWidget(self.chk_sync)
        tb.addStretch(1)
        tb.addWidget(self.inspector_label)
        preview_layout.addLayout(tb)

        view_split = QSplitter(Qt.Orientation.Horizontal)
        self.cad_canvas = CADPreviewCanvas()
        self.bmp_canvas = BitmapPreviewCanvas()
        view_split.addWidget(self.cad_canvas)
        view_split.addWidget(self.bmp_canvas)
        preview_layout.addWidget(view_split, stretch=1)
        right_split.addWidget(preview_container)

        # Bottom diagnostics tabs
        self.tabs = QTabWidget()
        self.summary_text = QPlainTextEdit()
        self.summary_text.setReadOnly(True)
        self.warnings_text = QPlainTextEdit()
        self.warnings_text.setReadOnly(True)
        self.tabs.addTab(self.summary_text, "Conversion && QA Summary")
        self.tabs.addTab(self.warnings_text, "Warnings && Discretization Errors")
        self.tabs.setMaximumHeight(250)
        right_split.addWidget(self.tabs)

        outer_split.setSizes([450, 990])
        right_split.setSizes([640, 220])

        self.setStatusBar(QStatusBar())
        self.statusBar().showMessage("Ready. Open a DXF file to begin.")

    def _connect_signals(self) -> None:
        self.btn_browse_dxf.clicked.connect(self._on_open_dxf)
        self.btn_browse_out.clicked.connect(self._on_choose_out_dir)
        self.btn_fit_canvas.clicked.connect(self._on_fit_canvas_to_bbox)
        self.btn_convert.clicked.connect(self._on_convert)
        self.btn_export.clicked.connect(self._on_export_bmp)
        self.btn_analyze_bmp.clicked.connect(self._on_analyze_or_compare)
        self.btn_load_cfg.clicked.connect(self._on_load_config)
        self.btn_save_cfg.clicked.connect(self._on_save_config)

        self.spin_width.valueChanged.connect(self._refresh_exposure_from_pixel_size)
        self.spin_height.valueChanged.connect(self._refresh_exposure_from_pixel_size)
        self.spin_px_x.valueChanged.connect(self._on_px_x_changed)
        self.spin_px_y.valueChanged.connect(self._refresh_exposure_from_pixel_size)
        self.spin_mag.valueChanged.connect(self._refresh_exposure_from_pixel_size)
        self.chk_isotropic.toggled.connect(self._on_isotropic_toggled)
        self.spin_exp_w.valueChanged.connect(self._on_exposure_changed)
        self.spin_exp_h.valueChanged.connect(self._on_exposure_changed)

        self.btn_fit_views.clicked.connect(self._on_fit_views)
        self.btn_zoom_1x.clicked.connect(lambda: self.bmp_canvas.set_zoom(1.0))
        self.btn_zoom_16x.clicked.connect(lambda: self.bmp_canvas.set_zoom(16.0))
        self.chk_grid.toggled.connect(self.bmp_canvas.set_show_grid)

        self.bmp_canvas.pixel_hovered.connect(self._on_pixel_hovered)
        self.cad_canvas.cursor_moved.connect(self._on_cad_hovered)
        self.bmp_canvas.view_changed.connect(self._on_bmp_view_changed)
        self.cad_canvas.view_changed.connect(self._on_cad_view_changed)

        self.layer_list.itemChanged.connect(self._refresh_cad_preview)
        self.chk_general_polys.toggled.connect(self._refresh_cad_preview)
        self.exclude_colors_edit.editingFinished.connect(self._refresh_cad_preview)

    def _on_isotropic_toggled(self, checked: bool) -> None:
        self.spin_px_y.setEnabled(not checked)
        if checked:
            self.spin_px_y.setValue(self.spin_px_x.value())

    def _on_px_x_changed(self, value: float) -> None:
        if self.chk_isotropic.isChecked():
            self._updating_fields = True
            self.spin_px_y.setValue(value)
            self._updating_fields = False
        self._refresh_exposure_from_pixel_size()

    def _refresh_exposure_from_pixel_size(self) -> None:
        if self._updating_fields:
            return
        self._updating_fields = True
        mag = max(self.spin_mag.value(), 1e-9)
        eff_x = self.spin_px_x.value() / mag
        eff_y = self.spin_px_y.value() / mag
        self.spin_exp_w.setValue(self.spin_width.value() * eff_x)
        self.spin_exp_h.setValue(self.spin_height.value() * eff_y)
        self._updating_fields = False
        self._update_exposure_overlay()

    def _on_exposure_changed(self) -> None:
        if self._updating_fields:
            return
        self._updating_fields = True
        mag = max(self.spin_mag.value(), 1e-9)
        px_x = (self.spin_exp_w.value() / max(self.spin_width.value(), 1)) * mag
        px_y = (self.spin_exp_h.value() / max(self.spin_height.value(), 1)) * mag
        self.spin_px_x.setValue(max(px_x, 0.0001))
        if self.chk_isotropic.isChecked():
            self.spin_px_y.setValue(self.spin_px_x.value())
        else:
            self.spin_px_y.setValue(max(px_y, 0.0001))
        self._updating_fields = False
        self._update_exposure_overlay()

    def _parse_excluded_colors(self) -> list[int]:
        text = self.exclude_colors_edit.text().strip()
        if not text:
            return []
        out: list[int] = []
        for token in text.replace(";", ",").split(","):
            tok = token.strip()
            if tok:
                out.append(int(tok))
        return out

    def _selected_layers(self) -> list[str] | None:
        if self.layer_list.count() == 0:
            return None
        selected: list[str] = []
        for i in range(self.layer_list.count()):
            item = self.layer_list.item(i)
            if item.checkState() == Qt.CheckState.Checked:
                selected.append(item.text())
        return selected

    def build_config(self) -> MachineConfig:
        origin_mode = self.combo_origin.currentText()
        org_x = self.spin_org_x.value()
        org_y = self.spin_org_y.value()
        cfg = MachineConfig(
            image_width=self.spin_width.value(),
            image_height=self.spin_height.value(),
            pixel_size_x_um=self.spin_px_x.value(),
            pixel_size_y_um=self.spin_px_x.value() if self.chk_isotropic.isChecked() else self.spin_px_y.value(),
            optical_magnification=self.spin_mag.value(),
            cad_unit=self.combo_unit.currentText(),
            origin_mode=origin_mode,  # type: ignore[arg-type]
            origin_x_cad=org_x if origin_mode == "custom" else 0.0,
            origin_y_cad=org_y if origin_mode == "custom" else 0.0,
            bbox_margin_x_cad=org_x if origin_mode == "bbox_min" else 0.0,
            bbox_margin_y_cad=org_y if origin_mode == "bbox_min" else 0.0,
            use_dxf_ucs_origin=self.chk_ucs_offset.isChecked(),
            bit_depth=int(self.combo_bit_depth.currentData()),  # type: ignore[arg-type]
            invert_polarity=self.chk_invert.isChecked(),
            flip_horizontal=self.chk_flip_h.isChecked(),
            flip_vertical=self.chk_flip_v.isChecked(),
            rotation_deg=int(self.combo_rotate.currentData()),  # type: ignore[arg-type]
            layers=self._selected_layers(),
            include_general_polygons=self.chk_general_polys.isChecked(),
            exclude_colors=self._parse_excluded_colors(),
        )
        cfg.validate()
        return cfg

    def apply_config(self, cfg: MachineConfig) -> None:
        self._updating_fields = True
        self.spin_width.setValue(cfg.image_width)
        self.spin_height.setValue(cfg.image_height)
        self.spin_px_x.setValue(cfg.pixel_size_x_um)
        self.spin_px_y.setValue(cfg.pixel_size_y_um)
        self.chk_isotropic.setChecked(abs(cfg.pixel_size_x_um - cfg.pixel_size_y_um) <= 1e-9)
        self.spin_mag.setValue(cfg.optical_magnification)
        idx_u = self.combo_unit.findText(cfg.cad_unit)
        if idx_u >= 0:
            self.combo_unit.setCurrentIndex(idx_u)
        idx_o = self.combo_origin.findText(cfg.origin_mode)
        if idx_o >= 0:
            self.combo_origin.setCurrentIndex(idx_o)
        if cfg.origin_mode == "bbox_min":
            self.spin_org_x.setValue(cfg.bbox_margin_x_cad)
            self.spin_org_y.setValue(cfg.bbox_margin_y_cad)
        else:
            self.spin_org_x.setValue(cfg.origin_x_cad)
            self.spin_org_y.setValue(cfg.origin_y_cad)
        self.chk_ucs_offset.setChecked(cfg.use_dxf_ucs_origin)
        idx_bd = self.combo_bit_depth.findData(cfg.bit_depth)
        if idx_bd >= 0:
            self.combo_bit_depth.setCurrentIndex(idx_bd)
        self.chk_invert.setChecked(cfg.invert_polarity)
        self.chk_flip_h.setChecked(cfg.flip_horizontal)
        self.chk_flip_v.setChecked(cfg.flip_vertical)
        idx_rot = self.combo_rotate.findData(cfg.rotation_deg)
        if idx_rot >= 0:
            self.combo_rotate.setCurrentIndex(idx_rot)
        self.chk_general_polys.setChecked(cfg.include_general_polygons)
        self.exclude_colors_edit.setText(",".join(str(c) for c in cfg.exclude_colors))
        self._updating_fields = False
        self._refresh_exposure_from_pixel_size()

    def _on_open_dxf(self) -> None:
        start_dir = str(Path.cwd() / "data") if (Path.cwd() / "data").is_dir() else str(Path.cwd())
        fname, _ = QFileDialog.getOpenFileName(self, "Select AutoCAD DXF File", start_dir, "DXF Files (*.dxf);;All Files (*)")
        if not fname:
            return
        self.load_dxf_file(Path(fname))

    def load_dxf_file(self, path: Path) -> None:
        self.dxf_path_edit.setText(str(path))
        self.btn_browse_dxf.setEnabled(False)
        self.btn_convert.setEnabled(False)
        self.statusBar().showMessage(f"Loading {path.name}...")
        self._load_worker = _LoadDXFWorker(path)
        self._load_worker.finished_doc.connect(self._on_dxf_loaded)
        self._load_worker.failed.connect(self._on_worker_error)
        self._load_worker.start()

    def _on_dxf_loaded(self, doc: CADDocument) -> None:
        self._doc = doc
        self._last_result = None
        self._last_qa = None
        self.btn_browse_dxf.setEnabled(True)
        self.btn_convert.setEnabled(True)
        self.btn_export.setEnabled(False)
        self.bmp_canvas.set_bitmap(None)

        # Populate checkable layer list.
        self.layer_list.blockSignals(True)
        self.layer_list.clear()
        for layer_name in doc.layers_present:
            item = QListWidgetItem(layer_name)
            item.setFlags(item.flags() | Qt.ItemFlag.ItemIsUserCheckable)
            item.setCheckState(Qt.CheckState.Checked)
            self.layer_list.addItem(item)
        self.layer_list.blockSignals(False)

        bb = doc.bounding_box(subtract_ucs=True)
        span_txt = f"{bb[2] - bb[0]:.3f} x {bb[3] - bb[1]:.3f}" if bb else "empty"
        colors_txt = ", ".join(str(c) for c in doc.colors_present) if doc.colors_present else "ByLayer"
        self.cad_info_label.setText(
            f"{doc.rect_count:,} rects + {doc.polygon_count:,} polygons | "
            f"DXF {doc.dxf_version} ($INSUNITS: {doc.insunits_name}) | "
            f"Span: {span_txt} CAD units | Colors: {colors_txt}"
        )

        self._refresh_cad_preview(fit=True)
        self.warnings_text.setPlainText("\n".join(f"- {w}" for w in doc.warnings) if doc.warnings else "No CAD warnings.")
        self.statusBar().showMessage(
            f"Loaded {doc.path.name} ({doc.total_geometry_count:,} geometries via {doc.parser_used})."
        )

    def _on_worker_error(self, msg: str) -> None:
        self.btn_browse_dxf.setEnabled(True)
        self.btn_convert.setEnabled(True)
        self.statusBar().showMessage(f"Error: {msg}")
        QMessageBox.critical(self, "Operation Failed", msg)

    def _current_filtered_geometry(self) -> FilteredGeometry | None:
        if self._doc is None:
            return None
        try:
            exclude = self._parse_excluded_colors()
        except ValueError:
            exclude = []
        return self._doc.filter(
            layers=self._selected_layers(),
            include_general_polygons=self.chk_general_polys.isChecked(),
            exclude_colors=exclude,
        )

    def _compute_exposure_rect(self, geom: FilteredGeometry) -> tuple[float, float, float, float] | None:
        if self._doc is None:
            return None
        try:
            cfg = self.build_config()
            ox, oy = resolve_exposure_origin(self._doc, geom, cfg)
            return (ox, oy, ox + cfg.exposure_width_cad, oy + cfg.exposure_height_cad)
        except Exception:
            return None

    def _refresh_cad_preview(self, *_args: Any, fit: bool = False) -> None:
        geom = self._current_filtered_geometry()
        if geom is None:
            return
        exp_rect = self._compute_exposure_rect(geom)
        self.cad_canvas.set_geometry(geom, exposure_rect=exp_rect, fit=fit)

    def _update_exposure_overlay(self) -> None:
        geom = self._current_filtered_geometry()
        if geom is None:
            return
        self.cad_canvas.set_exposure_rect(self._compute_exposure_rect(geom))

    def _on_fit_canvas_to_bbox(self) -> None:
        geom = self._current_filtered_geometry()
        if geom is None:
            QMessageBox.information(self, "No CAD Loaded", "Load a DXF file first.")
            return
        bb = geom.bounding_box()
        if bb is None:
            return
        cfg = self.build_config()
        span_x = bb[2] - bb[0]
        span_y = bb[3] - bb[1]
        margin_x = self.spin_org_x.value() if self.combo_origin.currentText() == "bbox_min" else 0.0
        margin_y = self.spin_org_y.value() if self.combo_origin.currentText() == "bbox_min" else 0.0
        req_w = int(math.ceil((span_x + 2.0 * margin_x) / cfg.effective_pixel_size_x_cad - 1e-9))
        req_h = int(math.ceil((span_y + 2.0 * margin_y) / cfg.effective_pixel_size_y_cad - 1e-9))
        self.spin_width.setValue(max(1, min(65536, req_w)))
        self.spin_height.setValue(max(1, min(65536, req_h)))
        self.statusBar().showMessage(
            f"Sized canvas to {req_w}x{req_h} px preserving exact {cfg.effective_pixel_size_x_um:g}x{cfg.effective_pixel_size_y_um:g} um/px."
        )

    def _on_convert(self) -> None:
        if self._doc is None:
            QMessageBox.information(self, "No CAD Loaded", "Load a DXF file first.")
            return
        try:
            cfg = self.build_config()
            geom = self._doc.filter(
                layers=cfg.layers,
                include_general_polygons=cfg.include_general_polygons,
                exclude_colors=cfg.exclude_colors,
            )
        except Exception as exc:
            QMessageBox.warning(self, "Invalid Settings", str(exc))
            return

        self._last_cfg = cfg
        self.btn_convert.setEnabled(False)
        self.btn_export.setEnabled(False)
        self.statusBar().showMessage("Rasterizing binary exposure mask and running pixel QA...")
        self._conv_worker = _ConvertWorker(self._doc, cfg, geom)
        self._conv_worker.finished_result.connect(self._on_conversion_done)
        self._conv_worker.failed.connect(self._on_worker_error)
        self._conv_worker.start()

    def _on_conversion_done(self, rast: RasterizationResult, qa: BMPAnalysisReport) -> None:
        self._last_result = rast
        self._last_qa = qa
        self.btn_convert.setEnabled(True)
        self.btn_export.setEnabled(True)

        self.bmp_canvas.set_bitmap(rast.intensity_image, fit=True)
        self._update_exposure_overlay()

        dim = rast.dimensional_report
        lines = [
            f"Bitmap: {qa.width} x {qa.height} px | {self._last_cfg.bit_depth if self._last_cfg else ''}-bit | "
            f"Exposure: {dim.exposure_width_um:.3f} x {dim.exposure_height_um:.3f} um "
            f"({dim.effective_pixel_size_x_um:.4g} x {dim.effective_pixel_size_y_um:.4g} um/px)",
            f"Origin (WCS): ({dim.origin_wcs_cad[0]:.4f}, {dim.origin_wcs_cad[1]:.4f}) | "
            f"Origin (UCS): ({dim.origin_ucs_cad[0]:.4f}, {dim.origin_ucs_cad[1]:.4f}) [{dim.cad_unit}]",
            f"Rendered: {dim.rendered_rects:,} rects + {dim.rendered_polygons:,} polygons | "
            f"Subpixel lost: {dim.subpixel_lost_rects:,} | Clipped: {dim.clipped_rects:,} | Outside: {dim.outside_window_rects:,}",
            f"Unique values: {qa.unique_pixel_values} | Strictly binary: {qa.strictly_binary} | "
            f"Grayscale intermediate pixels: {qa.grayscale_intermediate_pixel_count:,}",
            f"Connected components: {qa.connected_component_count:,} | Perfect squares: {qa.perfect_square_count:,} | "
            f"Missing corners: {qa.missing_corner_component_count:,} | Non-square: {qa.non_square_component_count:,}",
            f"Dominant size: {qa.dominant_component_size_px} px | Pitch X={qa.pitch_x_px_unique} px, Y={qa.pitch_y_px_unique} px | "
            f"Spacing X={qa.spacing_x_px_unique} px, Y={qa.spacing_y_px_unique} px",
            f"Max positional error: X={dim.max_pos_error_x_um:.4f} um ({dim.max_pos_error_x_px:.4f} px), "
            f"Y={dim.max_pos_error_y_um:.4f} um ({dim.max_pos_error_y_px:.4f} px)",
        ]
        for sg in dim.size_groups[:6]:
            lines.append(
                f"  Size group (n={sg.count:,}): nominal {sg.nominal_width_um:.4g}x{sg.nominal_height_um:.4g} um "
                f"({sg.theoretical_width_px:.3f}x{sg.theoretical_height_px:.3f} px) -> "
                f"{sg.represented_width_px}x{sg.represented_height_px} px "
                f"({sg.represented_width_um:.4g}x{sg.represented_height_um:.4g} um, "
                f"err {sg.abs_error_x_um:+.4g}/{sg.abs_error_y_um:+.4g} um)"
            )
        self.summary_text.setPlainText("\n".join(lines))

        warn_lines = [f"[Warning] {w}" for w in rast.warnings] + [f"[QA Defect] {d}" for d in qa.defects]
        self.warnings_text.setPlainText("\n".join(warn_lines) if warn_lines else "Zero warnings or QA defects.")
        self.statusBar().showMessage(
            f"Converted: {qa.connected_component_count:,} components ({qa.perfect_square_count:,} perfect squares, "
            f"{qa.grayscale_intermediate_pixel_count} gray pixels)."
        )

    def _on_export_bmp(self) -> None:
        if self._last_result is None or self._last_cfg is None or self._doc is None:
            return
        out_dir = Path(self.out_dir_edit.text().strip() or (Path.cwd() / "output"))
        default_name = f"{self._doc.path.stem}_{self._last_cfg.bit_depth}bit.bmp"
        fname, _ = QFileDialog.getSaveFileName(
            self, "Export Uncompressed BMP Mask", str(out_dir / default_name), "BMP Files (*.bmp)"
        )
        if not fname:
            return
        out_path = Path(fname)
        try:
            rep = export_bmp(self._last_result.intensity_image, out_path, self._last_cfg, verify_readback=True)
            stem = out_path.with_suffix("")
            self._last_cfg.save_json(Path(f"{stem}_config.json"))
            full_rep = {
                "cad_summary": self._doc.summary(),
                "config": self._last_cfg.to_dict(),
                "dimensional_report": self._last_result.dimensional_report.to_dict(),
                "bmp_export": rep.to_dict(),
                "qa_report": self._last_qa.to_dict() if self._last_qa else None,
            }
            Path(f"{stem}_report.json").write_text(json.dumps(full_rep, indent=2), encoding="utf-8")
            self.statusBar().showMessage(
                f"Exported & read-back verified: {out_path.name} ({rep.file_size_bytes:,} bytes, {rep.bit_depth}-bit)."
            )
            QMessageBox.information(
                self,
                "BMP Export Verified",
                f"Saved: {out_path}\n"
                f"Size: {rep.width} x {rep.height} px ({rep.bit_depth}-bit uncompressed, {rep.file_size_bytes:,} bytes)\n"
                f"Read-back verified: {rep.readback_verified}\n"
                f"Unique values: {rep.unique_values_readback}\n"
                f"Sidecar config & QA report saved alongside BMP.",
            )
        except Exception as exc:
            QMessageBox.critical(self, "BMP Export Failed", str(exc))

    def _on_analyze_or_compare(self) -> None:
        fname, _ = QFileDialog.getOpenFileName(
            self, "Select Existing BMP to Analyze", str(Path.cwd()), "BMP Files (*.bmp);;All Files (*)"
        )
        if not fname:
            return
        orig_path = Path(fname)
        try:
            if self._last_result is not None and self._last_cfg is not None:
                # Offer comparison against a second BMP if user wants, else single-BMP QA.
                reply = QMessageBox.question(
                    self,
                    "Compare BMP?",
                    "Compare this BMP against another converted BMP file?",
                    QMessageBox.StandardButton.Yes | QMessageBox.StandardButton.No,
                )
                if reply == QMessageBox.StandardButton.Yes:
                    conv_name, _ = QFileDialog.getOpenFileName(
                        self, "Select Converted BMP", self.out_dir_edit.text(), "BMP Files (*.bmp)"
                    )
                    if conv_name:
                        comp = compare_bmps(orig_path, Path(conv_name), foreground_is_bright=not self.chk_invert.isChecked())
                        self.summary_text.setPlainText(json.dumps(comp["comparison"], indent=2) + "\n\n" + json.dumps(comp["original"], indent=2))
                        self.tabs.setCurrentIndex(0)
                        return

            rep = analyze_bmp(orig_path, foreground_is_bright=not self.chk_invert.isChecked())
            self.summary_text.setPlainText(json.dumps(rep.to_dict(), indent=2))
            self.warnings_text.setPlainText("\n".join(rep.defects) if rep.defects else "No defects detected.")
            self.statusBar().showMessage(f"Analyzed {orig_path.name}: {rep.connected_component_count:,} components.")
        except Exception as exc:
            QMessageBox.critical(self, "BMP Analysis Failed", str(exc))

    def _on_choose_out_dir(self) -> None:
        d = QFileDialog.getExistingDirectory(self, "Select Output Directory", self.out_dir_edit.text())
        if d:
            self.out_dir_edit.setText(d)

    def _on_load_config(self) -> None:
        fname, _ = QFileDialog.getOpenFileName(self, "Load Config JSON", str(Path.cwd()), "JSON Files (*.json)")
        if not fname:
            return
        try:
            cfg = MachineConfig.load_json(Path(fname))
            self.apply_config(cfg)
            self.statusBar().showMessage(f"Loaded config from {Path(fname).name}.")
        except Exception as exc:
            QMessageBox.critical(self, "Load Config Failed", str(exc))

    def _on_save_config(self) -> None:
        fname, _ = QFileDialog.getSaveFileName(self, "Save Config JSON", str(Path.cwd() / "machine_config.json"), "JSON Files (*.json)")
        if not fname:
            return
        try:
            cfg = self.build_config()
            cfg.save_json(Path(fname))
            self.statusBar().showMessage(f"Saved config to {Path(fname).name}.")
        except Exception as exc:
            QMessageBox.critical(self, "Save Config Failed", str(exc))

    def _on_fit_views(self) -> None:
        self.cad_canvas.fit_view()
        self.bmp_canvas.fit_view()

    def _on_pixel_hovered(self, col: int, row: int, val: int) -> None:
        if self._last_result is not None and self._last_cfg is not None:
            cfg = self._last_cfg
            ox, oy = self._last_result.origin_wcs_cad
            H = cfg.image_height
            x_cad = ox + (col + 0.5) * cfg.effective_pixel_size_x_cad
            y_cad = oy + (H - (row + 0.5)) * cfg.effective_pixel_size_y_cad
            x_um = (col + 0.5) * cfg.effective_pixel_size_x_um
            y_um = (H - (row + 0.5)) * cfg.effective_pixel_size_y_um
            self.inspector_label.setText(
                f"px=({col}, {row}) val={val} | pos=({x_um:.2f}, {y_um:.2f}) um | CAD=({x_cad:.2f}, {y_cad:.2f}) {cfg.cad_unit}"
            )
        else:
            self.inspector_label.setText(f"px=({col}, {row}) val={val}")

    def _on_cad_hovered(self, x_cad: float, y_cad: float) -> None:
        self.inspector_label.setText(f"CAD WCS=({x_cad:.3f}, {y_cad:.3f}) {self.combo_unit.currentText()}")

    def _on_bmp_view_changed(self, center_col: float, center_row: float, zoom: float) -> None:
        if not self.chk_sync.isChecked() or self._syncing_views:
            return
        if self._last_result is None or self._last_cfg is None:
            return
        cfg = self._last_cfg
        if cfg.flip_horizontal or cfg.flip_vertical or cfg.rotation_deg != 0:
            return
        self._syncing_views = True
        ox, oy = self._last_result.origin_wcs_cad
        cx_cad = ox + center_col * cfg.effective_pixel_size_x_cad
        cy_cad = oy + (cfg.image_height - center_row) * cfg.effective_pixel_size_y_cad
        scale_cad = zoom / cfg.effective_pixel_size_x_cad
        self.cad_canvas.sync_view(cx_cad, cy_cad, scale_cad)
        self._syncing_views = False

    def _on_cad_view_changed(self, center_x: float, center_y: float, scale_cad: float) -> None:
        if not self.chk_sync.isChecked() or self._syncing_views:
            return
        if self._last_result is None or self._last_cfg is None:
            return
        cfg = self._last_cfg
        if cfg.flip_horizontal or cfg.flip_vertical or cfg.rotation_deg != 0:
            return
        self._syncing_views = True
        ox, oy = self._last_result.origin_wcs_cad
        c_col = (center_x - ox) / cfg.effective_pixel_size_x_cad
        c_row = cfg.image_height - (center_y - oy) / cfg.effective_pixel_size_y_cad
        zoom = scale_cad * cfg.effective_pixel_size_x_cad
        self.bmp_canvas.sync_view(c_col, c_row, zoom)
        self._syncing_views = False


def launch_gui() -> int:
    """Launch the desktop GUI application."""
    app = QApplication.instance() or QApplication(sys.argv)
    win = UVMaskConverterWindow()
    win.show()
    return int(app.exec())
