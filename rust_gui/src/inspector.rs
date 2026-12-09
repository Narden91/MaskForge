//! Built-in exact nearest-neighbor Pixel Inspector window for MaskForge.
//!
//! Renders pixels directly from the 1-bit packed full-resolution InspectBitmap via exact
//! integer nearest-neighbor coordinate lookup — mathematically free of bilinear/bicubic
//! filtering, ghosting, or display smoothing.

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};

use maskforge::dxf_bmp::{BitDepth, InspectBitmap};

use crate::ui::{C_ACCENT, C_BG, C_BORDER, C_MUTED, C_OK, C_PILL_OFF, C_PILL_ON, C_SURFACE, C_SURFACE_HOVER, C_TEXT};
use crate::win32_ffi::*;

const INSPECTOR_CLASS: &str = "MaskForgeInspectorWnd";
static CLASS_REGISTERED: AtomicBool = AtomicBool::new(false);

const MIN_ZOOM: f64 = 0.05;
const MAX_ZOOM: f64 = 64.0;
const C_GRID: COLORREF = rgb(54, 118, 168);
const C_CANVAS_BG: COLORREF = rgb(22, 24, 30);

#[derive(Clone, Copy, PartialEq, Eq)]
enum ToolBtn {
    Fit,
    Zoom1,
    Zoom8,
    Zoom16,
    Zoom32,
    ToggleGrid,
}

struct InspectorState {
    hwnd: HWND,
    dpi: i32,
    bitmap: InspectBitmap,
    file_label: String,
    bit_depth: BitDepth,
    gray_pixels: usize,
    unique_values: Vec<u8>,

    // View center in bitmap pixel coordinates and zoom (screen px per bitmap px).
    center_x: f64,
    center_y: f64,
    zoom: f64,
    show_grid: bool,

    dragging: bool,
    last_drag_x: i32,
    last_drag_y: i32,
    hover_btn: Option<ToolBtn>,
    hover_pixel: Option<(u32, u32, u8)>,
    tracking_leave: bool,

    // Cached layout rects
    toolbar_r: RECT,
    canvas_r: RECT,
    status_r: RECT,
    btn_rects: [(ToolBtn, RECT); 6],

    font_body: HFONT,
    font_bold: HFONT,
    font_small: HFONT,
}

thread_local! {
    static INSPECTOR: RefCell<Option<InspectorState>> = const { RefCell::new(None) };
}

impl InspectorState {
    fn sc(&self, logical: i32) -> i32 {
        (logical * self.dpi + 48) / 96
    }

    fn recreate_fonts(&mut self) {
        let s = |pt: i32| -(pt * self.dpi / 72);
        let face = wide("Segoe UI");
        unsafe {
            for f in [&mut self.font_body, &mut self.font_bold, &mut self.font_small] {
                if !f.is_null() {
                    DeleteObject(*f as HGDIOBJ);
                    *f = null_mut();
                }
            }
            self.font_body = CreateFontW(s(10), 0, 0, 0, FW_NORMAL, 0, 0, 0, DEFAULT_CHARSET, 0, 0, CLEARTYPE_QUALITY, 0, face.as_ptr());
            self.font_bold = CreateFontW(s(10), 0, 0, 0, FW_SEMIBOLD, 0, 0, 0, DEFAULT_CHARSET, 0, 0, CLEARTYPE_QUALITY, 0, face.as_ptr());
            self.font_small = CreateFontW(s(9), 0, 0, 0, FW_NORMAL, 0, 0, 0, DEFAULT_CHARSET, 0, 0, CLEARTYPE_QUALITY, 0, face.as_ptr());
        }
    }

    fn cleanup(&mut self) {
        unsafe {
            for f in [&mut self.font_body, &mut self.font_bold, &mut self.font_small] {
                if !f.is_null() {
                    DeleteObject(*f as HGDIOBJ);
                    *f = null_mut();
                }
            }
        }
    }

    fn compute_layout(&mut self, w: i32, h: i32) {
        let tb_h = self.sc(42);
        let sb_h = self.sc(30);
        self.toolbar_r = RECT::new(0, 0, w, tb_h);
        self.status_r = RECT::new(0, (h - sb_h).max(tb_h), w, h);
        self.canvas_r = RECT::new(0, tb_h, w, self.status_r.top);

        let pad = self.sc(10);
        let bh = self.sc(26);
        let by = (tb_h - bh) / 2;
        let gap = self.sc(6);

        let specs = [
            (ToolBtn::Fit, self.sc(44)),
            (ToolBtn::Zoom1, self.sc(40)),
            (ToolBtn::Zoom8, self.sc(40)),
            (ToolBtn::Zoom16, self.sc(46)),
            (ToolBtn::Zoom32, self.sc(46)),
            (ToolBtn::ToggleGrid, self.sc(68)),
        ];
        let mut x = pad;
        for (i, &(btn, bw)) in specs.iter().enumerate() {
            if btn == ToolBtn::ToggleGrid {
                x += self.sc(8);
            }
            self.btn_rects[i] = (btn, RECT::new(x, by, x + bw, by + bh));
            x += bw + gap;
        }
    }

    fn focus_on_feature(&mut self, zoom: f64) {
        let (fx, fy) = self.bitmap.focus_xy;
        self.center_x = fx as f64 + 12.0;
        self.center_y = fy as f64 + 12.0;
        self.center_x = self.center_x.clamp(0.0, self.bitmap.width as f64);
        self.center_y = self.center_y.clamp(0.0, self.bitmap.height as f64);
        self.zoom = zoom.clamp(MIN_ZOOM, MAX_ZOOM);
    }

    fn fit_to_canvas(&mut self) {
        let cw = (self.canvas_r.width() - self.sc(24)).max(32) as f64;
        let ch = (self.canvas_r.height() - self.sc(24)).max(32) as f64;
        let bw = self.bitmap.width.max(1) as f64;
        let bh = self.bitmap.height.max(1) as f64;
        self.center_x = 0.5 * bw;
        self.center_y = 0.5 * bh;
        self.zoom = (cw / bw).min(ch / bh).clamp(MIN_ZOOM, MAX_ZOOM);
    }

    fn screen_to_pixel_f(&self, sx: i32, sy: i32) -> (f64, f64) {
        let cx = self.canvas_r.left as f64 + 0.5 * self.canvas_r.width() as f64;
        let cy = self.canvas_r.top as f64 + 0.5 * self.canvas_r.height() as f64;
        let px = self.center_x + (sx as f64 - cx) / self.zoom;
        let py = self.center_y + (sy as f64 - cy) / self.zoom;
        (px, py)
    }

    fn pixel_to_screen(&self, px: f64, py: f64) -> (i32, i32) {
        let cx = self.canvas_r.left as f64 + 0.5 * self.canvas_r.width() as f64;
        let cy = self.canvas_r.top as f64 + 0.5 * self.canvas_r.height() as f64;
        let sx = (cx + (px - self.center_x) * self.zoom).round() as i32;
        let sy = (cy + (py - self.center_y) * self.zoom).round() as i32;
        (sx, sy)
    }

    fn hit_toolbar(&self, x: i32, y: i32) -> Option<ToolBtn> {
        for &(btn, r) in &self.btn_rects {
            if r.contains(x, y) {
                return Some(btn);
            }
        }
        None
    }
}

unsafe fn draw_round(hdc: HDC, r: RECT, rad: i32, fill: COLORREF, border: COLORREF) {
    let br = CreateSolidBrush(fill);
    let pen = CreatePen(PS_SOLID, 1, border);
    let ob = SelectObject(hdc, br);
    let op = SelectObject(hdc, pen);
    RoundRect(hdc, r.left, r.top, r.right, r.bottom, rad, rad);
    SelectObject(hdc, ob);
    SelectObject(hdc, op);
    DeleteObject(br);
    DeleteObject(pen);
}

unsafe fn draw_txt(hdc: HDC, text: &str, mut r: RECT, font: HFONT, color: COLORREF, flags: UINT) {
    let of = SelectObject(hdc, font);
    SetTextColor(hdc, color);
    let w = wide(text);
    DrawTextW(hdc, w.as_ptr(), (w.len() - 1) as i32, &mut r, flags);
    SelectObject(hdc, of);
}

/// Paint exact software nearest-neighbor pixels directly into the canvas rect (zero interpolation).
unsafe fn paint_inspector(hwnd: HWND, st: &mut InspectorState) {
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc = RECT::default();
    GetClientRect(hwnd, &mut rc);
    let w = rc.width().max(1);
    let h = rc.height().max(1);
    st.compute_layout(w, h);

    let mem_dc = CreateCompatibleDC(hdc);
    let mem_bmp = CreateCompatibleBitmap(hdc, w, h);
    let old_bmp = SelectObject(mem_dc, mem_bmp);
    SetBkMode(mem_dc, TRANSPARENT);

    // 1. Canvas exact software nearest-neighbor rendering
    let cw = st.canvas_r.width().max(1) as usize;
    let ch = st.canvas_r.height().max(1) as usize;
    let mut dib = vec![0u8; cw * ch * 4];
    let bg_b = ((C_CANVAS_BG >> 16) & 0xFF) as u8;
    let bg_g = ((C_CANVAS_BG >> 8) & 0xFF) as u8;
    let bg_r = (C_CANVAS_BG & 0xFF) as u8;

    let half_w = 0.5 * cw as f64;
    let half_h = 0.5 * ch as f64;
    let inv_zoom = 1.0 / st.zoom;
    let bw = st.bitmap.width as i64;
    let bh = st.bitmap.height as i64;

    // Precompute source X index per screen column for fast 60 FPS pan/zoom.
    let mut src_xs = vec![-1i64; cw];
    for sx in 0..cw {
        let fx = st.center_x + (sx as f64 + 0.5 - half_w) * inv_zoom;
        let ix = fx.floor() as i64;
        if ix >= 0 && ix < bw {
            src_xs[sx] = ix;
        }
    }

    for sy in 0..ch {
        let fy = st.center_y + (sy as f64 + 0.5 - half_h) * inv_zoom;
        let iy = fy.floor() as i64;
        let row_out = sy * cw * 4;
        if iy < 0 || iy >= bh {
            for sx in 0..cw {
                let o = row_out + sx * 4;
                dib[o] = bg_b;
                dib[o + 1] = bg_g;
                dib[o + 2] = bg_r;
                dib[o + 3] = 255;
            }
            continue;
        }
        let uy = iy as u32;
        for sx in 0..cw {
            let ix = src_xs[sx];
            let o = row_out + sx * 4;
            if ix < 0 {
                dib[o] = bg_b;
                dib[o + 1] = bg_g;
                dib[o + 2] = bg_r;
                dib[o + 3] = 255;
            } else {
                let v = st.bitmap.pixel_value(ix as u32, uy);
                dib[o] = v;
                dib[o + 1] = v;
                dib[o + 2] = v;
                dib[o + 3] = 255;
            }
        }
    }

    let mut bmi: BITMAPINFO = std::mem::zeroed();
    bmi.bmi_header.bi_size = std::mem::size_of::<BITMAPINFOHEADER>() as DWORD;
    bmi.bmi_header.bi_width = cw as i32;
    bmi.bmi_header.bi_height = -(ch as i32); // top-down
    bmi.bmi_header.bi_planes = 1;
    bmi.bmi_header.bi_bit_count = 32;
    bmi.bmi_header.bi_compression = BI_RGB;
    SetStretchBltMode(mem_dc, STRETCH_DELETESCANS);
    StretchDIBits(
        mem_dc,
        st.canvas_r.left,
        st.canvas_r.top,
        cw as i32,
        ch as i32,
        0,
        0,
        cw as i32,
        ch as i32,
        dib.as_ptr() as *const c_void,
        &bmi,
        DIB_RGB_COLORS,
        SRCCOPY,
    );

    // 2. Pixel grid overlay when zoomed >= 6x
    if st.show_grid && st.zoom >= 6.0 {
        let (p_left, p_top) = st.screen_to_pixel_f(st.canvas_r.left, st.canvas_r.top);
        let (p_right, p_bot) = st.screen_to_pixel_f(st.canvas_r.right, st.canvas_r.bottom);
        let c0 = p_left.floor().max(0.0) as i64;
        let c1 = (p_right.ceil() as i64).min(bw);
        let r0 = p_top.floor().max(0.0) as i64;
        let r1 = (p_bot.ceil() as i64).min(bh);

        let (x_min, y_min) = st.pixel_to_screen(c0 as f64, r0 as f64);
        let (x_max, y_max) = st.pixel_to_screen(c1 as f64, r1 as f64);
        let pen = CreatePen(PS_SOLID, 1, C_GRID);
        let old_p = SelectObject(mem_dc, pen);
        for c in c0..=c1 {
            let (sx, _) = st.pixel_to_screen(c as f64, 0.0);
            MoveToEx(mem_dc, sx, y_min.max(st.canvas_r.top), null_mut());
            LineTo(mem_dc, sx, y_max.min(st.canvas_r.bottom));
        }
        for r in r0..=r1 {
            let (_, sy) = st.pixel_to_screen(0.0, r as f64);
            MoveToEx(mem_dc, x_min.max(st.canvas_r.left), sy, null_mut());
            LineTo(mem_dc, x_max.min(st.canvas_r.right), sy);
        }
        SelectObject(mem_dc, old_p);
        DeleteObject(pen);
    }

    // Hovered individual pixel accent outline when zoomed >= 6x
    if st.zoom >= 6.0 {
        if let Some((hx, hy, _)) = st.hover_pixel {
            let (x0, y0) = st.pixel_to_screen(hx as f64, hy as f64);
            let (x1, y1) = st.pixel_to_screen((hx + 1) as f64, (hy + 1) as f64);
            let pen = CreatePen(PS_SOLID, 2, C_ACCENT);
            let old_p = SelectObject(mem_dc, pen);
            MoveToEx(mem_dc, x0, y0, null_mut());
            LineTo(mem_dc, x1, y0);
            LineTo(mem_dc, x1, y1);
            LineTo(mem_dc, x0, y1);
            LineTo(mem_dc, x0, y0);
            SelectObject(mem_dc, old_p);
            DeleteObject(pen);
        }
    }

    // 3. Toolbar (top)
    let tb_br = CreateSolidBrush(C_SURFACE);
    FillRect(mem_dc, &st.toolbar_r, tb_br);
    DeleteObject(tb_br);
    let sep_pen = CreatePen(PS_SOLID, 1, C_BORDER);
    let old_p = SelectObject(mem_dc, sep_pen);
    MoveToEx(mem_dc, 0, st.toolbar_r.bottom - 1, null_mut());
    LineTo(mem_dc, w, st.toolbar_r.bottom - 1);
    MoveToEx(mem_dc, 0, st.status_r.top, null_mut());
    LineTo(mem_dc, w, st.status_r.top);
    SelectObject(mem_dc, old_p);
    DeleteObject(sep_pen);

    let rad = st.sc(5);
    for &(btn, r) in &st.btn_rects {
        let (label, active) = match btn {
            ToolBtn::Fit => ("Fit", false),
            ToolBtn::Zoom1 => ("1x", (st.zoom - 1.0).abs() < 0.05),
            ToolBtn::Zoom8 => ("8x", (st.zoom - 8.0).abs() < 0.2),
            ToolBtn::Zoom16 => ("16x", (st.zoom - 16.0).abs() < 0.2),
            ToolBtn::Zoom32 => ("32x", (st.zoom - 32.0).abs() < 0.2),
            ToolBtn::ToggleGrid => (if st.show_grid { "Grid: ON" } else { "Grid: OFF" }, st.show_grid),
        };
        let hot = st.hover_btn == Some(btn);
        let fill = if active {
            C_PILL_ON
        } else if hot {
            C_SURFACE_HOVER
        } else {
            C_PILL_OFF
        };
        let bord = if active || hot { C_ACCENT } else { C_BORDER };
        draw_round(mem_dc, r, rad, fill, bord);
        draw_txt(
            mem_dc,
            label,
            r,
            if active { st.font_bold } else { st.font_small },
            C_TEXT,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
    }

    // Verified binary pill on right side of toolbar
    let vals_txt = st
        .unique_values
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let badge_txt = format!(
        "Verified: {} gray px  •  [{}]  •  {}  •  Nearest-Neighbor",
        st.gray_pixels,
        vals_txt,
        st.bit_depth.label()
    );
    let last_btn_right = st.btn_rects[5].1.right + st.sc(12);
    if w - st.sc(12) > last_btn_right + st.sc(80) {
        draw_txt(
            mem_dc,
            &badge_txt,
            RECT::new(last_btn_right, 0, w - st.sc(12), st.toolbar_r.bottom),
            st.font_small,
            C_OK,
            DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
    }

    // 4. Status Bar (bottom)
    let sb_br = CreateSolidBrush(C_BG);
    FillRect(mem_dc, &st.status_r, sb_br);
    DeleteObject(sb_br);

    let px_info = if let Some((px, py, val)) = st.hover_pixel {
        let tag = if val == 255 { "WHITE" } else { "BLACK" };
        format!("Pixel ({px}, {py}) = {val} ({tag})")
    } else {
        "Hover image to inspect individual pixel values".to_string()
    };
    let status_left = format!(
        "{px_info}   |   Zoom: {:.2}x   |   {}x{} px   |   {}",
        st.zoom, st.bitmap.width, st.bitmap.height, st.file_label
    );
    draw_txt(
        mem_dc,
        &status_left,
        RECT::new(st.sc(12), st.status_r.top, w - st.sc(200), st.status_r.bottom),
        st.font_small,
        C_TEXT,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
    );
    draw_txt(
        mem_dc,
        "Wheel: Zoom  •  Drag: Pan  •  G: Grid",
        RECT::new(w - st.sc(220), st.status_r.top, w - st.sc(12), st.status_r.bottom),
        st.font_small,
        C_MUTED,
        DT_RIGHT | DT_VCENTER | DT_SINGLELINE,
    );

    BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
    SelectObject(mem_dc, old_bmp);
    DeleteObject(mem_bmp);
    DeleteDC(mem_dc);
    EndPaint(hwnd, &ps);
}

unsafe extern "system" fn inspector_wnd_proc(
    hwnd: HWND,
    msg: UINT,
    w_param: WPARAM,
    l_param: LPARAM,
) -> LRESULT {
    match msg {
        WM_CREATE => {
            let dark: BOOL = 1;
            let _ = DwmSetWindowAttribute(hwnd, 20, &dark as *const BOOL as *const c_void, 4);
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            INSPECTOR.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    paint_inspector(hwnd, st);
                }
            });
            0
        }
        WM_SIZE => {
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_DPICHANGED => {
            let new_dpi = (w_param & 0xFFFF) as i32;
            let suggested = *(l_param as *const RECT);
            INSPECTOR.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    if new_dpi >= 96 {
                        st.dpi = new_dpi;
                        st.recreate_fonts();
                    }
                }
            });
            SetWindowPos(
                hwnd,
                null_mut(),
                suggested.left,
                suggested.top,
                suggested.width(),
                suggested.height(),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_MOUSEMOVE => {
            let x = (l_param & 0xFFFF) as i16 as i32;
            let y = ((l_param >> 16) & 0xFFFF) as i16 as i32;
            let (need_repaint, need_track) = INSPECTOR.with(|cell| {
                let mut guard = cell.borrow_mut();
                let Some(st) = guard.as_mut() else {
                    return (false, false);
                };
                let mut repaint = false;
                if st.dragging {
                    let dx = x - st.last_drag_x;
                    let dy = y - st.last_drag_y;
                    st.center_x -= dx as f64 / st.zoom;
                    st.center_y -= dy as f64 / st.zoom;
                    st.last_drag_x = x;
                    st.last_drag_y = y;
                    repaint = true;
                }
                let btn = st.hit_toolbar(x, y);
                if btn != st.hover_btn {
                    st.hover_btn = btn;
                    repaint = true;
                }
                let new_px = if st.canvas_r.contains(x, y) {
                    let (fx, fy) = st.screen_to_pixel_f(x, y);
                    let ix = fx.floor() as i64;
                    let iy = fy.floor() as i64;
                    if ix >= 0 && ix < st.bitmap.width as i64 && iy >= 0 && iy < st.bitmap.height as i64 {
                        let ux = ix as u32;
                        let uy = iy as u32;
                        Some((ux, uy, st.bitmap.pixel_value(ux, uy)))
                    } else {
                        None
                    }
                } else {
                    None
                };
                if new_px != st.hover_pixel {
                    st.hover_pixel = new_px;
                    repaint = true;
                }
                let track = if !st.tracking_leave {
                    st.tracking_leave = true;
                    true
                } else {
                    false
                };
                (repaint, track)
            });
            if need_track {
                let mut tme = TRACKMOUSEEVENT {
                    cb_size: std::mem::size_of::<TRACKMOUSEEVENT>() as DWORD,
                    dw_flags: TME_LEAVE,
                    hwnd_track: hwnd,
                    dw_hover_time: 0,
                };
                TrackMouseEvent(&mut tme);
            }
            if need_repaint {
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_MOUSELEAVE => {
            INSPECTOR.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    st.tracking_leave = false;
                    st.hover_btn = None;
                    st.hover_pixel = None;
                }
            });
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_LBUTTONDOWN => {
            let x = (l_param & 0xFFFF) as i16 as i32;
            let y = ((l_param >> 16) & 0xFFFF) as i16 as i32;
            let start_drag = INSPECTOR.with(|cell| {
                let mut guard = cell.borrow_mut();
                let Some(st) = guard.as_mut() else {
                    return false;
                };
                if let Some(btn) = st.hit_toolbar(x, y) {
                    match btn {
                        ToolBtn::Fit => st.fit_to_canvas(),
                        ToolBtn::Zoom1 => st.zoom = 1.0,
                        ToolBtn::Zoom8 => st.zoom = 8.0,
                        ToolBtn::Zoom16 => st.zoom = 16.0,
                        ToolBtn::Zoom32 => st.zoom = 32.0,
                        ToolBtn::ToggleGrid => st.show_grid = !st.show_grid,
                    }
                    return false;
                }
                if st.canvas_r.contains(x, y) {
                    st.dragging = true;
                    st.last_drag_x = x;
                    st.last_drag_y = y;
                    return true;
                }
                false
            });
            if start_drag {
                SetCapture(hwnd);
            }
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_LBUTTONUP | WM_CAPTURECHANGED => {
            let was_drag = INSPECTOR.with(|cell| {
                cell.borrow_mut().as_mut().map(|st| {
                    let d = st.dragging;
                    st.dragging = false;
                    d
                })
            })
            .unwrap_or(false);
            if msg == WM_LBUTTONUP && was_drag {
                ReleaseCapture();
            }
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((w_param >> 16) & 0xFFFF) as i16;
            let mut pt = POINT {
                x: (l_param & 0xFFFF) as i16 as i32,
                y: ((l_param >> 16) & 0xFFFF) as i16 as i32,
            };
            ScreenToClient(hwnd, &mut pt);
            INSPECTOR.with(|cell| {
                if let Some(st) = cell.borrow_mut().as_mut() {
                    let (bx, by) = st.screen_to_pixel_f(pt.x, pt.y);
                    let factor = if delta > 0 { 1.25 } else { 0.8 };
                    st.zoom = (st.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
                    let (ax, ay) = st.screen_to_pixel_f(pt.x, pt.y);
                    st.center_x += bx - ax;
                    st.center_y += by - ay;
                }
            });
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_SETCURSOR => {
            if (l_param & 0xFFFF) == 1 {
                let on_btn = INSPECTOR
                    .with(|cell| cell.borrow().as_ref().and_then(|s| s.hover_btn).is_some());
                SetCursor(LoadCursorW(null_mut(), if on_btn { IDC_HAND } else { IDC_ARROW }));
                return 1;
            }
            DefWindowProcW(hwnd, msg, w_param, l_param)
        }
        WM_KEYDOWN => {
            if w_param == VK_ESCAPE {
                DestroyWindow(hwnd);
                return 0;
            }
            let handled = INSPECTOR.with(|cell| {
                let mut guard = cell.borrow_mut();
                let Some(st) = guard.as_mut() else {
                    return false;
                };
                match w_param {
                    x if x == 'G' as usize => {
                        st.show_grid = !st.show_grid;
                        true
                    }
                    x if x == '0' as usize => {
                        st.fit_to_canvas();
                        true
                    }
                    x if x == '1' as usize => {
                        st.zoom = 1.0;
                        true
                    }
                    VK_ADD | VK_OEM_PLUS => {
                        st.zoom = (st.zoom * 1.25).clamp(MIN_ZOOM, MAX_ZOOM);
                        true
                    }
                    VK_SUBTRACT | VK_OEM_MINUS => {
                        st.zoom = (st.zoom * 0.8).clamp(MIN_ZOOM, MAX_ZOOM);
                        true
                    }
                    _ => false,
                }
            });
            if handled {
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            INSPECTOR.with(|cell| {
                let mut guard = cell.borrow_mut();
                if let Some(st) = guard.as_mut() {
                    st.cleanup();
                }
                *guard = None;
            });
            0
        }
        _ => DefWindowProcW(hwnd, msg, w_param, l_param),
    }
}

/// Open (or update and bring to front) the exact nearest-neighbor Pixel Inspector window.
pub unsafe fn open_or_update_inspector(
    owner: HWND,
    h_icon: HICON,
    h_icon_sm: HICON,
    bitmap: InspectBitmap,
    file_label: String,
    bit_depth: BitDepth,
    gray_pixels: usize,
    unique_values: Vec<u8>,
) {
    let existing_hwnd = INSPECTOR.with(|cell| cell.borrow().as_ref().map(|s| s.hwnd));
    if let Some(hwnd) = existing_hwnd {
        INSPECTOR.with(|cell| {
            if let Some(st) = cell.borrow_mut().as_mut() {
                st.bitmap = bitmap;
                st.file_label = file_label;
                st.bit_depth = bit_depth;
                st.gray_pixels = gray_pixels;
                st.unique_values = unique_values;
                st.hover_pixel = None;
                st.focus_on_feature(16.0);
            }
        });
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        InvalidateRect(hwnd, null(), 0);
        return;
    }

    let hinst = GetModuleHandleW(null());
    let cls = wide(INSPECTOR_CLASS);
    if !CLASS_REGISTERED.swap(true, Ordering::AcqRel) {
        let wc = WNDCLASSEXW {
            cb_size: std::mem::size_of::<WNDCLASSEXW>() as UINT,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfn_wnd_proc: inspector_wnd_proc,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: hinst,
            h_icon,
            h_cursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbr_background: null_mut(),
            lpsz_menu_name: null(),
            lpsz_class_name: cls.as_ptr(),
            h_icon_sm,
        };
        RegisterClassExW(&wc);
    }

    let dpi = query_window_dpi(owner);
    let mut state = InspectorState {
        hwnd: null_mut(),
        dpi,
        bitmap,
        file_label,
        bit_depth,
        gray_pixels,
        unique_values,
        center_x: 0.0,
        center_y: 0.0,
        zoom: 16.0,
        show_grid: true,
        dragging: false,
        last_drag_x: 0,
        last_drag_y: 0,
        hover_btn: None,
        hover_pixel: None,
        tracking_leave: false,
        toolbar_r: RECT::default(),
        canvas_r: RECT::default(),
        status_r: RECT::default(),
        btn_rects: [(ToolBtn::Fit, RECT::default()); 6],
        font_body: null_mut(),
        font_bold: null_mut(),
        font_small: null_mut(),
    };
    state.recreate_fonts();
    state.focus_on_feature(16.0);

    let cw = state.sc(820);
    let ch = state.sc(620);
    let mut rc = RECT::new(0, 0, cw, ch);
    AdjustWindowRectEx(&mut rc, WS_OVERLAPPEDWINDOW, 0, 0);

    INSPECTOR.with(|cell| {
        *cell.borrow_mut() = Some(state);
    });

    let title = wide("MaskForge — Pixel Inspector (Nearest-Neighbor)");
    let hwnd = CreateWindowExW(
        0,
        cls.as_ptr(),
        title.as_ptr(),
        WS_OVERLAPPEDWINDOW | WS_VISIBLE,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        rc.width(),
        rc.height(),
        owner,
        null_mut(),
        hinst,
        null_mut(),
    );
    if hwnd.is_null() {
        INSPECTOR.with(|cell| {
            let mut g = cell.borrow_mut();
            if let Some(st) = g.as_mut() {
                st.cleanup();
            }
            *g = None;
        });
        return;
    }

    INSPECTOR.with(|cell| {
        if let Some(st) = cell.borrow_mut().as_mut() {
            st.hwnd = hwnd;
        }
    });
    if !h_icon.is_null() {
        SendMessageW(hwnd, WM_SETICON, ICON_BIG, h_icon as LPARAM);
    }
    if !h_icon_sm.is_null() {
        SendMessageW(hwnd, WM_SETICON, ICON_SMALL, h_icon_sm as LPARAM);
    }
    ShowWindow(hwnd, SW_SHOW);
    UpdateWindow(hwnd);
}

/// If the Pixel Inspector window is currently open, refresh it with the latest bitmap.
pub unsafe fn refresh_inspector_if_open(
    bitmap: InspectBitmap,
    file_label: String,
    bit_depth: BitDepth,
    gray_pixels: usize,
    unique_values: Vec<u8>,
) {
    let hwnd_opt = INSPECTOR.with(|cell| {
        let mut g = cell.borrow_mut();
        if let Some(st) = g.as_mut() {
            st.bitmap = bitmap;
            st.file_label = file_label;
            st.bit_depth = bit_depth;
            st.gray_pixels = gray_pixels;
            st.unique_values = unique_values;
            st.hover_pixel = None;
            st.focus_on_feature(16.0);
            Some(st.hwnd)
        } else {
            None
        }
    });
    if let Some(hwnd) = hwnd_opt {
        InvalidateRect(hwnd, null(), 0);
    }
}

/// Close the Pixel Inspector window cleanly if open (called on main window teardown).
pub unsafe fn close_inspector_if_open() {
    let hwnd_opt = INSPECTOR.with(|cell| cell.borrow().as_ref().map(|s| s.hwnd));
    if let Some(hwnd) = hwnd_opt {
        if !hwnd.is_null() {
            DestroyWindow(hwnd);
        }
    }
}
