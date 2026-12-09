//! MaskForge Win32 GDI rendering, layout, DPI resources, and input validation.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr::null_mut;

use maskforge::dxf_bmp::{BitDepth, ConversionSummary, ConvertOptions};

use crate::drop_target::DragHoverState;
use crate::win32_ffi::*;

const LOGO_96_BGRA: &[u8] = include_bytes!("../assets/logo_96.bgra");
const LOGO_SRC_SIZE: usize = 96;
const DT_NOCLIP: UINT = 0x0100;

pub const LOGICAL_CLIENT_W: i32 = 500;
pub const WINDOW_CLASS_NAME: &str = "MaskForgeWnd";
pub const WINDOW_TITLE: &str = "MaskForge";

// ---------------- Design Tokens (WCAG AA Dark Surface) ----------------

pub const C_BG: COLORREF = rgb(16, 17, 20);
pub const C_SURFACE: COLORREF = rgb(24, 26, 31);
pub const C_SURFACE_HOVER: COLORREF = rgb(30, 34, 42);
pub const C_INPUT_BG: COLORREF = rgb(32, 35, 43);
pub const C_BORDER: COLORREF = rgb(52, 56, 67);
pub const C_PILL_OFF: COLORREF = rgb(34, 37, 45);
pub const C_PILL_ON: COLORREF = rgb(34, 94, 168);
pub const C_ACCENT: COLORREF = rgb(88, 172, 255);
pub const C_TEXT: COLORREF = rgb(238, 240, 244);
pub const C_MUTED: COLORREF = rgb(168, 176, 192);
pub const C_OK: COLORREF = rgb(88, 208, 136);
pub const C_WARN: COLORREF = rgb(245, 185, 66);
pub const C_ERR: COLORREF = rgb(248, 113, 113);
pub const C_TRACK: COLORREF = rgb(32, 35, 43);
pub const C_DRAG_VALID_BG: COLORREF = rgb(20, 34, 54);
pub const C_DRAG_ERR_BG: COLORREF = rgb(44, 22, 26);
pub const C_DRAG_BUSY_BG: COLORREF = rgb(42, 34, 18);

// ---------------- UI State & Hit Targets ----------------

pub enum UiState {
    Idle,
    Working {
        dxf_name: String,
        stage: &'static str,
        fraction: f32,
        detail: String,
    },
    Cancelled {
        dxf_name: String,
    },
    Done {
        output_path: PathBuf,
        summary: ConversionSummary,
        notice: Option<String>,
    },
    Error(String),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum HitId {
    DropZone,
    PreviewBox,
    BtnBrowse,
    BtnInspect,
    BtnReveal,
    BtnSaveAgain,
    BtnNewDxf,
    PolWhiteOnBlack,
    PolBlackOnWhite,
    Bpp1,
    Bpp8,
    Bpp24,
    ToggleMore,
    ChkPolygons,
}

#[derive(Clone, Copy, Default)]
pub struct LayoutRects {
    pub logo: RECT,
    pub drop_card: RECT,
    pub preview_box: RECT,
    pub btn_browse: RECT,
    pub btn_browse_alt: RECT,
    pub btn_save_alt: RECT,
    pub btn_inspect: RECT,
    pub btn_reveal: RECT,
    pub btn_save_again: RECT,
    pub btn_new_dxf: RECT,
    pub pol_wob: RECT,
    pub pol_bow: RECT,
    pub bpp1: RECT,
    pub bpp8: RECT,
    pub bpp24: RECT,
    pub toggle_more: RECT,
    pub chk_polys: RECT,
    pub edit_px: RECT,
    pub edit_margin: RECT,
    pub validation_row: RECT,
    pub settings_card: RECT,
    pub footer: RECT,
}

pub struct App {
    pub dpi: i32,
    pub opts: ConvertOptions,
    pub show_more: bool,
    pub last_dxf: Option<PathBuf>,
    pub pending_initial_dxf: Option<PathBuf>,
    pub state: UiState,
    pub hover: Option<HitId>,
    pub drag_hover: Option<DragHoverState>,
    pub tracking_mouse_leave: bool,
    pub ole_drop_registered: bool,
    pub drop_queue: VecDeque<PathBuf>,
    pub queue_index: usize,
    pub queue_total: usize,
    pub dropped_ignored_notice: Option<String>,
    pub validation_error: Option<String>,
    pub rects: LayoutRects,
    pub edit_px_hwnd: HWND,
    pub edit_margin_hwnd: HWND,
    pub input_brush: HBRUSH,
    pub font_title: HFONT,
    pub font_body: HFONT,
    pub font_bold: HFONT,
    pub font_small: HFONT,
    pub logo_bmp: HBITMAP,
    pub logo_px: i32,
    pub h_icon: HICON,
    pub h_icon_sm: HICON,
}

impl App {
    pub fn new(dpi: i32, h_icon: HICON, h_icon_sm: HICON) -> Self {
        let mut app = unsafe {
            Self {
                dpi: dpi.max(96),
                opts: ConvertOptions::default(),
                show_more: false,
                last_dxf: None,
                pending_initial_dxf: None,
                state: UiState::Idle,
                hover: None,
                drag_hover: None,
                tracking_mouse_leave: false,
                ole_drop_registered: false,
                drop_queue: VecDeque::new(),
                queue_index: 0,
                queue_total: 0,
                dropped_ignored_notice: None,
                validation_error: None,
                rects: LayoutRects::default(),
                edit_px_hwnd: null_mut(),
                edit_margin_hwnd: null_mut(),
                input_brush: CreateSolidBrush(C_INPUT_BG),
                font_title: null_mut(),
                font_body: null_mut(),
                font_bold: null_mut(),
                font_small: null_mut(),
                logo_bmp: null_mut(),
                logo_px: 0,
                h_icon,
                h_icon_sm,
            }
        };
        app.recreate_dpi_resources();
        app
    }

    pub fn sc(&self, logical: i32) -> i32 {
        (logical * self.dpi + 48) / 96
    }

    pub fn desired_client_height(&self) -> i32 {
        self.sc(if self.show_more { 634 } else { 508 })
    }

    pub fn recreate_dpi_resources(&mut self) {
        let s = |pt: i32| -(pt * self.dpi / 72);
        let face = wide("Segoe UI");
        unsafe {
            for f in [
                &mut self.font_title,
                &mut self.font_body,
                &mut self.font_bold,
                &mut self.font_small,
            ] {
                if !f.is_null() {
                    DeleteObject(*f as HGDIOBJ);
                    *f = null_mut();
                }
            }
            if !self.logo_bmp.is_null() {
                DeleteObject(self.logo_bmp as HGDIOBJ);
                self.logo_bmp = null_mut();
            }

            self.font_title = CreateFontW(s(15), 0, 0, 0, FW_SEMIBOLD, 0, 0, 0, DEFAULT_CHARSET, 0, 0, CLEARTYPE_QUALITY, 0, face.as_ptr());
            self.font_body = CreateFontW(s(10), 0, 0, 0, FW_NORMAL, 0, 0, 0, DEFAULT_CHARSET, 0, 0, CLEARTYPE_QUALITY, 0, face.as_ptr());
            self.font_bold = CreateFontW(s(10), 0, 0, 0, FW_SEMIBOLD, 0, 0, 0, DEFAULT_CHARSET, 0, 0, CLEARTYPE_QUALITY, 0, face.as_ptr());
            self.font_small = CreateFontW(s(9), 0, 0, 0, FW_NORMAL, 0, 0, 0, DEFAULT_CHARSET, 0, 0, CLEARTYPE_QUALITY, 0, face.as_ptr());

            let target_px = self.sc(34).max(16);
            self.logo_px = target_px;
            self.logo_bmp = build_resampled_logo_dib(target_px);
        }
    }

    pub fn cleanup_resources(&mut self) {
        unsafe {
            for f in [
                &mut self.font_title,
                &mut self.font_body,
                &mut self.font_bold,
                &mut self.font_small,
            ] {
                if !f.is_null() {
                    DeleteObject(*f as HGDIOBJ);
                    *f = null_mut();
                }
            }
            if !self.input_brush.is_null() {
                DeleteObject(self.input_brush as HGDIOBJ);
                self.input_brush = null_mut();
            }
            if !self.logo_bmp.is_null() {
                DeleteObject(self.logo_bmp as HGDIOBJ);
                self.logo_bmp = null_mut();
            }
            if !self.h_icon.is_null() {
                DestroyIcon(self.h_icon);
                self.h_icon = null_mut();
            }
            if !self.h_icon_sm.is_null() {
                DestroyIcon(self.h_icon_sm);
                self.h_icon_sm = null_mut();
            }
        }
    }

    pub fn compute_layout(&mut self, w: i32, _h: i32) {
        let pad = self.sc(20);
        let inner_w = (w - 2 * pad).max(self.sc(200));

        // Header logo (34x34 logical at x=20, y=13)
        self.rects.logo = RECT::new(pad, self.sc(13), pad + self.logo_px, self.sc(13) + self.logo_px);

        // Drop card: y=62..330 (height 268)
        let top_drop = self.sc(62);
        let drop_h = self.sc(268);
        self.rects.drop_card = RECT::new(pad, top_drop, pad + inner_w, top_drop + drop_h);

        let dc = self.rects.drop_card;
        let btn_h = self.sc(32);

        // Idle single centered button
        let bw_browse = self.sc(176);
        let idle_btn_y = dc.top + self.sc(168);
        self.rects.btn_browse = RECT::new(
            pad + (inner_w - bw_browse) / 2,
            idle_btn_y,
            pad + (inner_w + bw_browse) / 2,
            idle_btn_y + btn_h,
        );

        // Preview box inside Done card (clickable to open Pixel Inspector)
        self.rects.preview_box = RECT::new(
            dc.left + self.sc(12),
            dc.top + self.sc(10),
            dc.right - self.sc(12),
            dc.top + self.sc(132),
        );

        // Done / Cancelled / Error bottom button row: y = dc.top + 220..252 (282..314)
        let row_btn_y = dc.top + self.sc(220);

        // 2-button row (Cancelled / Error with last_dxf)
        let bw_2 = self.sc(160);
        let gap_2 = self.sc(12);
        let total_2 = bw_2 * 2 + gap_2;
        let x2 = dc.left + (dc.width() - total_2) / 2;
        self.rects.btn_save_alt = RECT::new(x2, row_btn_y, x2 + bw_2, row_btn_y + btn_h);
        self.rects.btn_browse_alt = RECT::new(x2 + bw_2 + gap_2, row_btn_y, x2 + total_2, row_btn_y + btn_h);

        // 4-button row (Done): 104 px each + 6 px gaps = 434 <= 460
        let bw_4 = self.sc(104);
        let gap_4 = self.sc(6);
        let total_4 = bw_4 * 4 + gap_4 * 3;
        let x4 = dc.left + (dc.width() - total_4) / 2;
        self.rects.btn_inspect = RECT::new(x4, row_btn_y, x4 + bw_4, row_btn_y + btn_h);
        self.rects.btn_reveal = RECT::new(x4 + bw_4 + gap_4, row_btn_y, x4 + 2 * bw_4 + gap_4, row_btn_y + btn_h);
        self.rects.btn_save_again = RECT::new(x4 + 2 * (bw_4 + gap_4), row_btn_y, x4 + 3 * bw_4 + 2 * gap_4, row_btn_y + btn_h);
        self.rects.btn_new_dxf = RECT::new(x4 + 3 * (bw_4 + gap_4), row_btn_y, x4 + total_4, row_btn_y + btn_h);

        // Settings card: y=342, height 132 (collapsed) or 258 (expanded)
        let set_top = dc.bottom + self.sc(12);
        let set_h = self.sc(if self.show_more { 258 } else { 132 });
        self.rects.settings_card = RECT::new(pad, set_top, pad + inner_w, set_top + set_h);

        let sp = self.sc(14);
        let r_left = self.rects.settings_card.left + sp;
        let r_right = self.rects.settings_card.right - sp;
        let row_h = self.sc(28);

        // Row 1 (+14, h 28)
        let r1_y = set_top + self.sc(14);
        let pill_w = self.sc(120);
        let pill_gap = self.sc(6);
        self.rects.pol_bow = RECT::new(r_right - pill_w, r1_y, r_right, r1_y + row_h);
        self.rects.pol_wob = RECT::new(r_right - 2 * pill_w - pill_gap, r1_y, r_right - pill_w - pill_gap, r1_y + row_h);

        // Row 2 (+50, h 28)
        let r2_y = set_top + self.sc(50);
        let bp_w = self.sc(66);
        self.rects.bpp24 = RECT::new(r_right - bp_w, r2_y, r_right, r2_y + row_h);
        self.rects.bpp8 = RECT::new(r_right - 2 * bp_w - pill_gap, r2_y, r_right - bp_w - pill_gap, r2_y + row_h);
        self.rects.bpp1 = RECT::new(r_right - 3 * bp_w - 2 * pill_gap, r2_y, r_right - 2 * bp_w - 2 * pill_gap, r2_y + row_h);

        // Row 3 (+88, h 24)
        let r3_y = set_top + self.sc(88);
        self.rects.toggle_more = RECT::new(r_left, r3_y, r_left + self.sc(170), r3_y + self.sc(24));

        // Expanded rows
        let ed_w = self.sc(88);
        let ed_h = self.sc(26);
        let r4_y = set_top + self.sc(120);
        self.rects.edit_px = RECT::new(r_right - ed_w, r4_y, r_right, r4_y + ed_h);

        let r5_y = set_top + self.sc(154);
        self.rects.edit_margin = RECT::new(r_right - ed_w, r5_y, r_right, r5_y + ed_h);

        let r6_y = set_top + self.sc(188);
        self.rects.chk_polys = RECT::new(r_left, r6_y, r_right, r6_y + self.sc(24));

        let r7_y = set_top + self.sc(218);
        self.rects.validation_row = RECT::new(r_left, r7_y, r_right, r7_y + self.sc(22));

        // Footer shortcut bar
        let f_top = self.rects.settings_card.bottom + self.sc(8);
        self.rects.footer = RECT::new(pad, f_top, pad + inner_w, f_top + self.sc(20));
    }

    pub fn is_working(&self) -> bool {
        matches!(self.state, UiState::Working { .. })
    }

    pub fn hit_test(&self, x: i32, y: i32) -> Option<HitId> {
        // Complete input & mutation guard while worker is active.
        if self.is_working() {
            return None;
        }

        match &self.state {
            UiState::Done { .. } => {
                if self.rects.btn_inspect.contains(x, y) {
                    return Some(HitId::BtnInspect);
                }
                if self.rects.btn_reveal.contains(x, y) {
                    return Some(HitId::BtnReveal);
                }
                if self.rects.btn_save_again.contains(x, y) {
                    return Some(HitId::BtnSaveAgain);
                }
                if self.rects.btn_new_dxf.contains(x, y) {
                    return Some(HitId::BtnNewDxf);
                }
                if self.rects.preview_box.contains(x, y) {
                    return Some(HitId::PreviewBox);
                }
            }
            UiState::Cancelled { .. } => {
                if self.last_dxf.is_some() && self.rects.btn_save_alt.contains(x, y) {
                    return Some(HitId::BtnSaveAgain);
                }
                if self.rects.btn_browse_alt.contains(x, y) {
                    return Some(HitId::BtnBrowse);
                }
            }
            UiState::Error(_) => {
                if self.last_dxf.is_some() {
                    if self.rects.btn_save_alt.contains(x, y) {
                        return Some(HitId::BtnSaveAgain);
                    }
                    if self.rects.btn_browse_alt.contains(x, y) {
                        return Some(HitId::BtnBrowse);
                    }
                } else if self.rects.btn_browse.contains(x, y) {
                    return Some(HitId::BtnBrowse);
                }
            }
            UiState::Idle => {
                if self.rects.btn_browse.contains(x, y) {
                    return Some(HitId::BtnBrowse);
                }
            }
            UiState::Working { .. } => return None,
        }

        if self.rects.drop_card.contains(x, y) {
            return Some(HitId::DropZone);
        }
        if self.rects.pol_wob.contains(x, y) {
            return Some(HitId::PolWhiteOnBlack);
        }
        if self.rects.pol_bow.contains(x, y) {
            return Some(HitId::PolBlackOnWhite);
        }
        if self.rects.bpp1.contains(x, y) {
            return Some(HitId::Bpp1);
        }
        if self.rects.bpp8.contains(x, y) {
            return Some(HitId::Bpp8);
        }
        if self.rects.bpp24.contains(x, y) {
            return Some(HitId::Bpp24);
        }
        if self.rects.toggle_more.contains(x, y) {
            return Some(HitId::ToggleMore);
        }
        if self.show_more && self.rects.chk_polys.contains(x, y) {
            return Some(HitId::ChkPolygons);
        }
        None
    }
}

/// Validate the two text inputs (`CAD units / pixel` and `Border margin (px)`).
pub fn validate_inputs(px_text: &str, margin_text: &str) -> Result<(f64, u32), String> {
    let px_trimmed = px_text.trim();
    let px = px_trimmed
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && *v > 0.0)
        .ok_or_else(|| "CAD units / pixel must be a positive number (> 0).".to_string())?;

    let m_trimmed = margin_text.trim();
    let margin = m_trimmed
        .parse::<u32>()
        .ok()
        .filter(|v| *v <= 2000)
        .ok_or_else(|| "Border margin must be an integer between 0 and 2000 px.".to_string())?;

    Ok((px, margin))
}

// ---------------- Logo Resampling & GDI Helpers ----------------

/// Resample embedded 96x96 premultiplied BGRA asset to exact `(target_px, target_px)` top-down DIB.
unsafe fn build_resampled_logo_dib(target_px: i32) -> HBITMAP {
    let dst = target_px.max(1) as usize;
    if LOGO_96_BGRA.len() != LOGO_SRC_SIZE * LOGO_SRC_SIZE * 4 {
        return null_mut();
    }

    let mut bmi: BITMAPINFO = std::mem::zeroed();
    bmi.bmi_header.bi_size = std::mem::size_of::<BITMAPINFOHEADER>() as DWORD;
    bmi.bmi_header.bi_width = dst as i32;
    bmi.bmi_header.bi_height = -(dst as i32); // top-down DIB matches logo_96.bgra row order
    bmi.bmi_header.bi_planes = 1;
    bmi.bmi_header.bi_bit_count = 32;
    bmi.bmi_header.bi_compression = BI_RGB;

    let mut bits_ptr: *mut c_void = null_mut();
    let hbm = CreateDIBSection(null_mut(), &bmi, DIB_RGB_COLORS, &mut bits_ptr, null_mut(), 0);
    if hbm.is_null() || bits_ptr.is_null() {
        return null_mut();
    }

    let out = std::slice::from_raw_parts_mut(bits_ptr as *mut u8, dst * dst * 4);
    let src = LOGO_96_BGRA;
    let s_size = LOGO_SRC_SIZE as f64;
    let d_size = dst as f64;

    if dst == LOGO_SRC_SIZE {
        out.copy_from_slice(src);
    } else if dst < LOGO_SRC_SIZE {
        // Exact area-averaging box filter in premultiplied BGRA space
        let scale = s_size / d_size;
        for dy in 0..dst {
            let sy0 = dy as f64 * scale;
            let sy1 = (dy + 1) as f64 * scale;
            let iy0 = sy0.floor() as usize;
            let iy1 = (sy1.ceil() as usize).min(LOGO_SRC_SIZE);
            for dx in 0..dst {
                let sx0 = dx as f64 * scale;
                let sx1 = (dx + 1) as f64 * scale;
                let ix0 = sx0.floor() as usize;
                let ix1 = (sx1.ceil() as usize).min(LOGO_SRC_SIZE);

                let mut acc = [0.0f64; 4];
                let mut w_sum = 0.0f64;
                for sy in iy0..iy1 {
                    let wy = (sy1.min((sy + 1) as f64) - sy0.max(sy as f64)).max(0.0);
                    let row_off = sy * LOGO_SRC_SIZE;
                    for sx in ix0..ix1 {
                        let wx = (sx1.min((sx + 1) as f64) - sx0.max(sx as f64)).max(0.0);
                        let w = wx * wy;
                        if w > 0.0 {
                            let idx = (row_off + sx) * 4;
                            acc[0] += src[idx] as f64 * w;
                            acc[1] += src[idx + 1] as f64 * w;
                            acc[2] += src[idx + 2] as f64 * w;
                            acc[3] += src[idx + 3] as f64 * w;
                            w_sum += w;
                        }
                    }
                }
                let inv = if w_sum > 0.0 { 1.0 / w_sum } else { 0.0 };
                let a = (acc[3] * inv).round().clamp(0.0, 255.0) as u8;
                let b = ((acc[0] * inv).round().clamp(0.0, 255.0) as u8).min(a);
                let g = ((acc[1] * inv).round().clamp(0.0, 255.0) as u8).min(a);
                let r = ((acc[2] * inv).round().clamp(0.0, 255.0) as u8).min(a);
                let out_idx = (dy * dst + dx) * 4;
                out[out_idx] = b;
                out[out_idx + 1] = g;
                out[out_idx + 2] = r;
                out[out_idx + 3] = a;
            }
        }
    } else {
        // Bilinear upsample in premultiplied BGRA space
        let scale = s_size / d_size;
        for dy in 0..dst {
            let fy = ((dy as f64 + 0.5) * scale - 0.5).clamp(0.0, s_size - 1.0);
            let y0 = fy.floor() as usize;
            let y1 = (y0 + 1).min(LOGO_SRC_SIZE - 1);
            let ty = fy - y0 as f64;
            for dx in 0..dst {
                let fx = ((dx as f64 + 0.5) * scale - 0.5).clamp(0.0, s_size - 1.0);
                let x0 = fx.floor() as usize;
                let x1 = (x0 + 1).min(LOGO_SRC_SIZE - 1);
                let tx = fx - x0 as f64;

                let i00 = (y0 * LOGO_SRC_SIZE + x0) * 4;
                let i10 = (y0 * LOGO_SRC_SIZE + x1) * 4;
                let i01 = (y1 * LOGO_SRC_SIZE + x0) * 4;
                let i11 = (y1 * LOGO_SRC_SIZE + x1) * 4;

                let w00 = (1.0 - tx) * (1.0 - ty);
                let w10 = tx * (1.0 - ty);
                let w01 = (1.0 - tx) * ty;
                let w11 = tx * ty;

                let mut vals = [0u8; 4];
                for c in 0..4 {
                    let v = src[i00 + c] as f64 * w00
                        + src[i10 + c] as f64 * w10
                        + src[i01 + c] as f64 * w01
                        + src[i11 + c] as f64 * w11;
                    vals[c] = v.round().clamp(0.0, 255.0) as u8;
                }
                let a = vals[3];
                let out_idx = (dy * dst + dx) * 4;
                out[out_idx] = vals[0].min(a);
                out[out_idx + 1] = vals[1].min(a);
                out[out_idx + 2] = vals[2].min(a);
                out[out_idx + 3] = a;
            }
        }
    }

    hbm
}

unsafe fn draw_rounded_box(hdc: HDC, r: RECT, radius: i32, fill: COLORREF, border: COLORREF, pen_w: i32) {
    let br = CreateSolidBrush(fill);
    let pen = CreatePen(PS_SOLID, pen_w, border);
    let old_b = SelectObject(hdc, br);
    let old_p = SelectObject(hdc, pen);
    RoundRect(hdc, r.left, r.top, r.right, r.bottom, radius, radius);
    SelectObject(hdc, old_b);
    SelectObject(hdc, old_p);
    DeleteObject(br);
    DeleteObject(pen);
}

unsafe fn draw_dashed_box(hdc: HDC, r: RECT, radius: i32, fill: COLORREF, border: COLORREF) {
    let br = CreateSolidBrush(fill);
    let pen = CreatePen(PS_DOT, 1, border);
    let old_b = SelectObject(hdc, br);
    let old_p = SelectObject(hdc, pen);
    RoundRect(hdc, r.left, r.top, r.right, r.bottom, radius, radius);
    SelectObject(hdc, old_b);
    SelectObject(hdc, old_p);
    DeleteObject(br);
    DeleteObject(pen);
}

unsafe fn draw_text(hdc: HDC, text: &str, mut r: RECT, font: HFONT, color: COLORREF, flags: UINT) {
    let old_f = SelectObject(hdc, font);
    SetTextColor(hdc, color);
    let w = wide(text);
    DrawTextW(hdc, w.as_ptr(), (w.len() - 1) as i32, &mut r, flags);
    SelectObject(hdc, old_f);
}

fn format_count(n: usize) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

fn format_size(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

/// Paint the full client area into a double-buffered offscreen DC and BitBlt to the window.
/// Caller must ensure `app` is mutably borrowed only inside this function and no Win32 call
/// inside `paint_window` can synchronously re-enter `wnd_proc`.
pub unsafe fn paint_window(hwnd: HWND, app: &mut App) {
    let mut ps: PAINTSTRUCT = std::mem::zeroed();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc = RECT::default();
    GetClientRect(hwnd, &mut rc);
    let w = rc.width().max(1);
    let h = rc.height().max(1);

    let mem_dc = CreateCompatibleDC(hdc);
    let mem_bmp = CreateCompatibleBitmap(hdc, w, h);
    let old_bmp = SelectObject(mem_dc, mem_bmp);
    SetBkMode(mem_dc, TRANSPARENT);

    let bg = CreateSolidBrush(C_BG);
    FillRect(mem_dc, &rc, bg);
    DeleteObject(bg);

    app.compute_layout(w, h);
    let rad = app.sc(10);
    let sm_rad = app.sc(6);

    // ---- Header Band (y = 12..54) ----
    if !app.logo_bmp.is_null() {
        let logo_dc = CreateCompatibleDC(mem_dc);
        let old_logo = SelectObject(logo_dc, app.logo_bmp);
        let bf = BLENDFUNCTION {
            blend_op: AC_SRC_OVER,
            blend_flags: 0,
            source_constant_alpha: 255,
            alpha_format: AC_SRC_ALPHA,
        };
        AlphaBlend(
            mem_dc,
            app.rects.logo.left,
            app.rects.logo.top,
            app.logo_px,
            app.logo_px,
            logo_dc,
            0,
            0,
            app.logo_px,
            app.logo_px,
            bf,
        );
        SelectObject(logo_dc, old_logo);
        DeleteDC(logo_dc);
    }

    draw_text(
        mem_dc,
        "MaskForge",
        RECT::new(app.sc(64), app.sc(8), app.sc(362), app.sc(37)),
        app.font_title,
        C_TEXT,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP,
    );
    draw_text(
        mem_dc,
        "DXF to Binary UV Mask",
        RECT::new(app.sc(64), app.sc(35), app.sc(362), app.sc(54)),
        app.font_small,
        C_MUTED,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );

    let badge_r = RECT::new(app.sc(370), app.sc(19), w - app.sc(20), app.sc(43));
    draw_rounded_box(mem_dc, badge_r, sm_rad, C_PILL_OFF, C_BORDER, 1);
    draw_text(
        mem_dc,
        "BI_RGB  •  Ctrl+O",
        badge_r,
        app.font_small,
        C_MUTED,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
    );

    // ---- Drop Card (y = 62..330) ----
    let working = app.is_working();
    let dc = app.rects.drop_card;

    if let Some(drag) = &app.drag_hover {
        // Active OLE drag-over overlay replaces card content cleanly until release or leave.
        let (fill, border, headline, subline, hint, head_col, hint_col) = match drag {
            DragHoverState::ValidDxf {
                first_name,
                dxf_count,
                ignored_count,
            } => {
                let sub = if *dxf_count == 1 {
                    first_name.clone()
                } else {
                    format!("{dxf_count} .dxf files ready ({first_name}, ...)")
                };
                let (h_txt, h_col) = if *ignored_count > 0 {
                    (
                        format!(
                            "Asks where to save each .bmp  •  {ignored_count} non-.dxf file(s) skipped"
                        ),
                        C_WARN,
                    )
                } else {
                    (
                        "Release mouse button to choose where to save the .bmp".to_string(),
                        C_MUTED,
                    )
                };
                (
                    C_DRAG_VALID_BG,
                    C_ACCENT,
                    "Release to convert",
                    sub,
                    h_txt,
                    C_ACCENT,
                    h_col,
                )
            }
            DragHoverState::InvalidFiles { first_name, count } => {
                let sub = if *count == 1 {
                    first_name.clone()
                } else {
                    format!("{count} unsupported files ({first_name}, ...)")
                };
                (
                    C_DRAG_ERR_BG,
                    C_ERR,
                    "Only .dxf files are supported",
                    sub,
                    "Export ASCII .dxf from AutoCAD and drop it here".to_string(),
                    C_ERR,
                    C_MUTED,
                )
            }
            DragHoverState::Busy => (
                C_DRAG_BUSY_BG,
                C_WARN,
                "Conversion in progress",
                "Wait for the current mask to finish".to_string(),
                "Drop another .dxf once conversion completes".to_string(),
                C_WARN,
                C_MUTED,
            ),
        };

        draw_rounded_box(mem_dc, dc, rad, fill, border, 2);
        let inner_frame = RECT::new(
            dc.left + app.sc(14),
            dc.top + app.sc(14),
            dc.right - app.sc(14),
            dc.bottom - app.sc(14),
        );
        draw_dashed_box(mem_dc, inner_frame, app.sc(8), fill, border);

        draw_text(
            mem_dc,
            headline,
            RECT::new(dc.left + app.sc(24), dc.top + app.sc(74), dc.right - app.sc(24), dc.top + app.sc(110)),
            app.font_title,
            head_col,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOCLIP,
        );
        draw_text(
            mem_dc,
            &subline,
            RECT::new(dc.left + app.sc(28), dc.top + app.sc(118), dc.right - app.sc(28), dc.top + app.sc(148)),
            app.font_bold,
            C_TEXT,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );
        draw_text(
            mem_dc,
            &hint,
            RECT::new(dc.left + app.sc(28), dc.top + app.sc(156), dc.right - app.sc(28), dc.top + app.sc(196)),
            app.font_small,
            hint_col,
            DT_CENTER | DT_WORDBREAK,
        );
    } else {
    let drop_hot = !working && matches!(app.hover, Some(HitId::DropZone | HitId::BtnBrowse));
    let drop_fill = if drop_hot { C_SURFACE_HOVER } else { C_SURFACE };
    let drop_border = if drop_hot { C_ACCENT } else { C_BORDER };
    draw_rounded_box(
        mem_dc,
        dc,
        rad,
        drop_fill,
        drop_border,
        if drop_hot { 2 } else { 1 },
    );

    let draw_btn = |r: RECT, label: &str, hit: HitId, primary: bool| {
        let hot = app.hover == Some(hit);
        let fill = if hot {
            C_PILL_ON
        } else if primary {
            C_PILL_ON
        } else {
            C_PILL_OFF
        };
        let fill_final = if primary && !hot { rgb(28, 76, 136) } else { fill };
        let bord = if hot || primary { C_ACCENT } else { C_BORDER };
        draw_rounded_box(mem_dc, r, sm_rad, fill_final, bord, 1);
        draw_text(
            mem_dc,
            label,
            r,
            if primary { app.font_bold } else { app.font_body },
            C_TEXT,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
    };

    match &app.state {
        UiState::Idle => {
            let inner_frame = RECT::new(
                dc.left + app.sc(16),
                dc.top + app.sc(16),
                dc.right - app.sc(16),
                dc.bottom - app.sc(16),
            );
            draw_dashed_box(
                mem_dc,
                inner_frame,
                app.sc(8),
                drop_fill,
                if drop_hot { C_ACCENT } else { C_BORDER },
            );

            draw_text(
                mem_dc,
                "Drop an AutoCAD .dxf file here",
                RECT::new(dc.left + app.sc(24), dc.top + app.sc(66), dc.right - app.sc(24), dc.top + app.sc(100)),
                app.font_title,
                C_TEXT,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            draw_text(
                mem_dc,
                "Drop one or more .dxf files — converts into strictly binary BI_RGB .bmp masks",
                RECT::new(dc.left + app.sc(36), dc.top + app.sc(108), dc.right - app.sc(36), dc.top + app.sc(148)),
                app.font_small,
                C_MUTED,
                DT_CENTER | DT_WORDBREAK,
            );
            draw_btn(app.rects.btn_browse, "Choose .dxf file...", HitId::BtnBrowse, true);
        }
        UiState::Working {
            dxf_name,
            stage,
            fraction,
            detail,
        } => {
            let heading = if app.queue_total > 1 {
                format!("[{}/{}]  {dxf_name}", app.queue_index.max(1), app.queue_total)
            } else {
                dxf_name.clone()
            };
            draw_text(
                mem_dc,
                &heading,
                RECT::new(dc.left + app.sc(24), dc.top + app.sc(48), dc.right - app.sc(24), dc.top + app.sc(76)),
                app.font_bold,
                C_TEXT,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );
            draw_text(
                mem_dc,
                stage,
                RECT::new(dc.left + app.sc(24), dc.top + app.sc(84), dc.right - app.sc(24), dc.top + app.sc(114)),
                app.font_title,
                C_ACCENT,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );

            // Progress bar track + fill
            let bar_r = RECT::new(
                dc.left + app.sc(40),
                dc.top + app.sc(128),
                dc.right - app.sc(40),
                dc.top + app.sc(144),
            );
            let bar_rad = app.sc(8);
            draw_rounded_box(mem_dc, bar_r, bar_rad, C_TRACK, C_BORDER, 1);

            let clamped = fraction.clamp(0.0, 1.0);
            let inner_bw = (bar_r.width() - 2).max(0);
            let fill_w = ((inner_bw as f32 * clamped).round() as i32).clamp(0, inner_bw);
            if fill_w > app.sc(4) {
                let fill_r = RECT::new(bar_r.left + 1, bar_r.top + 1, bar_r.left + 1 + fill_w, bar_r.bottom - 1);
                draw_rounded_box(mem_dc, fill_r, app.sc(7), C_ACCENT, C_ACCENT, 1);
            }

            let pct = (clamped * 100.0).round() as i32;
            let status_line = if detail.is_empty() {
                format!("{pct}%")
            } else {
                format!("{pct}%  •  {detail}")
            };
            draw_text(
                mem_dc,
                &status_line,
                RECT::new(dc.left + app.sc(24), dc.top + app.sc(156), dc.right - app.sc(24), dc.top + app.sc(182)),
                app.font_small,
                C_TEXT,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );
            draw_text(
                mem_dc,
                "Direct binary rasterization — window stays responsive",
                RECT::new(dc.left + app.sc(24), dc.top + app.sc(202), dc.right - app.sc(24), dc.top + app.sc(226)),
                app.font_small,
                C_MUTED,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        }
        UiState::Cancelled { dxf_name } => {
            draw_text(
                mem_dc,
                "Save cancelled — no BMP written",
                RECT::new(dc.left + app.sc(24), dc.top + app.sc(66), dc.right - app.sc(24), dc.top + app.sc(96)),
                app.font_bold,
                C_WARN,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            draw_text(
                mem_dc,
                &format!("Source DXF retained: {dxf_name}\nClick Save As... to choose an output path, or open a new DXF."),
                RECT::new(dc.left + app.sc(32), dc.top + app.sc(104), dc.right - app.sc(32), dc.top + app.sc(168)),
                app.font_body,
                C_MUTED,
                DT_CENTER | DT_WORDBREAK,
            );
            if app.last_dxf.is_some() {
                draw_btn(app.rects.btn_save_alt, "Save As...", HitId::BtnSaveAgain, true);
                draw_btn(app.rects.btn_browse_alt, "Choose .dxf file...", HitId::BtnBrowse, false);
            } else {
                draw_btn(app.rects.btn_browse, "Choose .dxf file...", HitId::BtnBrowse, true);
            }
        }
        UiState::Done {
            output_path,
            summary,
            notice,
        } => {
            // Framed preview box (clicking opens the nearest-neighbor Pixel Inspector)
            let frame_r = app.rects.preview_box;
            let prev_hot = app.hover == Some(HitId::PreviewBox);
            draw_rounded_box(
                mem_dc,
                frame_r,
                sm_rad,
                C_BG,
                if prev_hot { C_ACCENT } else { C_BORDER },
                1,
            );

            let prev = &summary.preview;
            let max_w = (frame_r.width() - app.sc(8)).max(1);
            let max_h = (frame_r.height() - app.sc(8)).max(1);
            let scale = (max_w as f64 / prev.width.max(1) as f64)
                .min(max_h as f64 / prev.height.max(1) as f64);
            let dw = ((prev.width as f64 * scale).round() as i32).max(1);
            let dh = ((prev.height as f64 * scale).round() as i32).max(1);
            let dx = frame_r.left + (frame_r.width() - dw) / 2;
            let dy = frame_r.top + (frame_r.height() - dh) / 2;

            let mut bmi: BITMAPINFO = std::mem::zeroed();
            bmi.bmi_header.bi_size = std::mem::size_of::<BITMAPINFOHEADER>() as DWORD;
            bmi.bmi_header.bi_width = prev.width as i32;
            bmi.bmi_header.bi_height = -(prev.height as i32);
            bmi.bmi_header.bi_planes = 1;
            bmi.bmi_header.bi_bit_count = 32;
            bmi.bmi_header.bi_compression = BI_RGB;

            SetStretchBltMode(mem_dc, STRETCH_DELETESCANS);
            StretchDIBits(
                mem_dc,
                dx,
                dy,
                dw,
                dh,
                0,
                0,
                prev.width as i32,
                prev.height as i32,
                prev.rgba.as_ptr() as *const c_void,
                &bmi,
                DIB_RGB_COLORS,
                SRCCOPY,
            );

            let fname = output_path.file_name().and_then(|s| s.to_str()).unwrap_or("output.bmp");
            let vals_txt = summary
                .unique_values
                .iter()
                .map(|v| v.to_string())
                .collect::<Vec<_>>()
                .join(", ");
            let verified_line = format!(
                "Saved {fname}  •  Verified: {} gray px [{}]",
                summary.gray_pixel_count, vals_txt
            );
            draw_text(
                mem_dc,
                &verified_line,
                RECT::new(dc.left + app.sc(12), dc.top + app.sc(138), dc.right - app.sc(12), dc.top + app.sc(160)),
                app.font_bold,
                C_OK,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );

            let poly_str = if summary.polygon_count > 0 {
                format!(" + {} polys", format_count(summary.polygon_count))
            } else {
                String::new()
            };
            let metrics = format!(
                "{}x{} px  •  {}  •  {}  •  {} rects{}  •  {:.2}s",
                summary.width,
                summary.height,
                summary.bit_depth.label(),
                format_size(summary.file_size_bytes),
                format_count(summary.rect_count),
                poly_str,
                summary.elapsed_secs
            );
            draw_text(
                mem_dc,
                &metrics,
                RECT::new(dc.left + app.sc(12), dc.top + app.sc(160), dc.right - app.sc(12), dc.top + app.sc(180)),
                app.font_small,
                C_MUTED,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );

            // Optional amber notice / warning line, else subtle pixel-inspector hint
            let warn_text = if let Some(msg) = notice {
                Some(msg.clone())
            } else {
                let mut parts = Vec::new();
                if summary.unsupported_count > 0 {
                    parts.push(format!("{} skipped", format_count(summary.unsupported_count)));
                }
                if summary.subpixel_lost > 0 {
                    parts.push(format!("{} sub-px lost", format_count(summary.subpixel_lost)));
                }
                if summary.clipped_count > 0 {
                    parts.push(format!("{} clipped", format_count(summary.clipped_count)));
                }
                if parts.is_empty() {
                    None
                } else {
                    Some(format!("Notice: {}", parts.join("  •  ")))
                }
            };
            let (sub_txt, sub_col) = match warn_text {
                Some(wmsg) => (wmsg, C_WARN),
                None => (
                    "Click preview or Inspect Pixels for true nearest-neighbor zoom (no viewer blur)".to_string(),
                    C_MUTED,
                ),
            };
            draw_text(
                mem_dc,
                &sub_txt,
                RECT::new(dc.left + app.sc(12), dc.top + app.sc(182), dc.right - app.sc(12), dc.top + app.sc(204)),
                app.font_small,
                sub_col,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );

            draw_btn(app.rects.btn_inspect, "Inspect Pixels", HitId::BtnInspect, true);
            draw_btn(app.rects.btn_reveal, "Explorer", HitId::BtnReveal, false);
            draw_btn(app.rects.btn_save_again, "Save Again...", HitId::BtnSaveAgain, false);
            draw_btn(app.rects.btn_new_dxf, "New .dxf...", HitId::BtnNewDxf, false);
        }
        UiState::Error(msg) => {
            draw_text(
                mem_dc,
                "Conversion failed",
                RECT::new(dc.left + app.sc(20), dc.top + app.sc(42), dc.right - app.sc(20), dc.top + app.sc(70)),
                app.font_bold,
                C_ERR,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            draw_text(
                mem_dc,
                msg,
                RECT::new(dc.left + app.sc(24), dc.top + app.sc(78), dc.right - app.sc(24), dc.top + app.sc(160)),
                app.font_body,
                C_TEXT,
                DT_CENTER | DT_WORDBREAK | DT_END_ELLIPSIS,
            );
            if app.last_dxf.is_some() {
                draw_btn(app.rects.btn_save_alt, "Retry Save...", HitId::BtnSaveAgain, true);
                draw_btn(app.rects.btn_browse_alt, "Choose .dxf file...", HitId::BtnBrowse, false);
            } else {
                draw_btn(app.rects.btn_browse, "Choose .dxf file...", HitId::BtnBrowse, true);
            }
        }
    }
    }

    // ---- Settings Card ----
    let scard = app.rects.settings_card;
    let sp = app.sc(14);
    draw_rounded_box(mem_dc, scard, rad, C_SURFACE, C_BORDER, 1);

    let draw_pill = |r: RECT, label: &str, active: bool, hit: HitId| {
        let hovered = !working && app.hover == Some(hit);
        let fill = if active {
            C_PILL_ON
        } else if hovered {
            C_SURFACE_HOVER
        } else {
            C_PILL_OFF
        };
        let bord = if active || hovered { C_ACCENT } else { C_BORDER };
        let txt = if working && !active { C_MUTED } else { C_TEXT };
        draw_rounded_box(mem_dc, r, sm_rad, fill, bord, 1);
        draw_text(
            mem_dc,
            label,
            r,
            if active { app.font_bold } else { app.font_body },
            txt,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
    };

    // Row 1: Polarity
    draw_text(
        mem_dc,
        "Polarity",
        RECT::new(scard.left + sp, app.rects.pol_wob.top, app.rects.pol_wob.left - app.sc(8), app.rects.pol_wob.bottom),
        app.font_body,
        C_MUTED,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    draw_pill(app.rects.pol_wob, "White on Black", !app.opts.invert_polarity, HitId::PolWhiteOnBlack);
    draw_pill(app.rects.pol_bow, "Black on White", app.opts.invert_polarity, HitId::PolBlackOnWhite);

    // Row 2: Bit depth
    draw_text(
        mem_dc,
        "Bit depth",
        RECT::new(scard.left + sp, app.rects.bpp1.top, app.rects.bpp1.left - app.sc(8), app.rects.bpp1.bottom),
        app.font_body,
        C_MUTED,
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );
    draw_pill(app.rects.bpp1, "1-bit", app.opts.bit_depth == BitDepth::Bpp1, HitId::Bpp1);
    draw_pill(app.rects.bpp8, "8-bit", app.opts.bit_depth == BitDepth::Bpp8, HitId::Bpp8);
    draw_pill(app.rects.bpp24, "24-bit", app.opts.bit_depth == BitDepth::Bpp24, HitId::Bpp24);

    // Row 3: More settings toggle
    let arrow = if app.show_more { "v  More settings" } else { ">  More settings" };
    draw_text(
        mem_dc,
        arrow,
        app.rects.toggle_more,
        app.font_small,
        if !working && app.hover == Some(HitId::ToggleMore) { C_ACCENT } else { C_MUTED },
        DT_LEFT | DT_VCENTER | DT_SINGLELINE,
    );

    if app.show_more {
        draw_text(
            mem_dc,
            "CAD units / pixel",
            RECT::new(scard.left + sp, app.rects.edit_px.top, app.rects.edit_px.left - app.sc(8), app.rects.edit_px.bottom),
            app.font_body,
            C_MUTED,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );
        draw_text(
            mem_dc,
            "Border margin (px)",
            RECT::new(scard.left + sp, app.rects.edit_margin.top, app.rects.edit_margin.left - app.sc(8), app.rects.edit_margin.bottom),
            app.font_body,
            C_MUTED,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );

        let cb_sz = app.sc(16);
        let cb_y = app.rects.chk_polys.top + (app.rects.chk_polys.height() - cb_sz) / 2;
        let cb_r = RECT::new(app.rects.chk_polys.left, cb_y, app.rects.chk_polys.left + cb_sz, cb_y + cb_sz);
        let on = app.opts.include_general_polygons;
        let cb_hot = !working && app.hover == Some(HitId::ChkPolygons);
        draw_rounded_box(
            mem_dc,
            cb_r,
            app.sc(4),
            if on { C_PILL_ON } else { C_PILL_OFF },
            if on || cb_hot { C_ACCENT } else { C_BORDER },
            1,
        );
        if on {
            draw_text(mem_dc, "x", cb_r, app.font_bold, C_TEXT, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
        }
        draw_text(
            mem_dc,
            "Fill non-rectangular closed polygons (labels / rotated)",
            RECT::new(cb_r.right + app.sc(8), app.rects.chk_polys.top, app.rects.chk_polys.right, app.rects.chk_polys.bottom),
            app.font_small,
            if working { C_MUTED } else { C_TEXT },
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );

        // Row 7: Inline validation warning
        if let Some(err_msg) = &app.validation_error {
            draw_text(
                mem_dc,
                err_msg,
                app.rects.validation_row,
                app.font_small,
                C_WARN,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );
        }
    }

    // ---- Footer Shortcut Hint Bar ----
    draw_text(
        mem_dc,
        "Shortcuts: Ctrl+O Open  •  Ctrl+S Save Again  •  I Invert  •  P Inspect",
        app.rects.footer,
        app.font_small,
        C_MUTED,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
    );

    BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
    SelectObject(mem_dc, old_bmp);
    DeleteObject(mem_bmp);
    DeleteDC(mem_dc);
    EndPaint(hwnd, &ps);
}
