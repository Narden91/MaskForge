#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod drop_target;
mod inspector;
mod ui;
mod win32_ffi;

use std::cell::RefCell;
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::{null, null_mut};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use maskforge::dxf_bmp::{
    convert_dxf_to_bmp_with_progress, BitDepth, ConversionProgress, ConversionSummary, ConvertOptions,
};

use drop_target::{
    classify_dropped_paths, register_ole_drop_target, revoke_ole_drop_target, DragHoverState,
    DropCallbacks,
};
use inspector::{close_inspector_if_open, open_or_update_inspector, refresh_inspector_if_open};
use ui::{paint_window, validate_inputs, App, HitId, UiState, LOGICAL_CLIENT_W, WINDOW_CLASS_NAME, WINDOW_TITLE};
use win32_ffi::*;

thread_local! {
    static UI_APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

#[derive(Default)]
struct WorkerChannel {
    latest_progress: Option<ConversionProgress>,
    result: Option<Result<(PathBuf, ConversionSummary), String>>,
    dropped_paths: Vec<PathBuf>,
}

static WORKER_CHANNEL: OnceLock<Mutex<WorkerChannel>> = OnceLock::new();

fn worker_channel() -> &'static Mutex<WorkerChannel> {
    WORKER_CHANNEL.get_or_init(|| Mutex::new(WorkerChannel::default()))
}

fn with_app<R>(f: impl FnOnce(&App) -> R) -> Option<R> {
    UI_APP.with(|cell| cell.borrow().as_ref().map(f))
}

fn with_app_mut<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    UI_APP.with(|cell| cell.borrow_mut().as_mut().map(f))
}

// ---------------- Native File Dialogs ----------------

fn pick_open_dxf(hwnd: HWND) -> Option<PathBuf> {
    let filter = wide_filter(&[("AutoCAD DXF (*.dxf)", "*.dxf"), ("All Files (*.*)", "*.*")]);
    let title = wide("Select AutoCAD DXF File");
    let mut file_buf = vec![0u16; 1024];
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.l_struct_size = std::mem::size_of::<OPENFILENAMEW>() as DWORD;
    ofn.hwnd_owner = hwnd;
    ofn.lpstr_filter = filter.as_ptr();
    ofn.lpstr_file = file_buf.as_mut_ptr();
    ofn.n_max_file = file_buf.len() as DWORD;
    ofn.lpstr_title = title.as_ptr();
    ofn.flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;

    let ok = unsafe { GetOpenFileNameW(&mut ofn) };
    if ok == 0 {
        return None;
    }
    let len = file_buf.iter().position(|&c| c == 0).unwrap_or(0);
    Some(PathBuf::from(String::from_utf16_lossy(&file_buf[..len])))
}

fn pick_save_bmp(hwnd: HWND, dxf_path: &Path) -> Option<PathBuf> {
    let filter = wide_filter(&[("Windows Bitmap (*.bmp)", "*.bmp")]);
    let title = wide("Save Bitmap Mask As");
    let def_ext = wide("bmp");
    let stem = dxf_path.file_stem().and_then(|s| s.to_str()).unwrap_or("mask");
    let default_name = format!("{stem}.bmp");
    let mut file_buf = vec![0u16; 1024];
    let name_w: Vec<u16> = default_name.encode_utf16().collect();
    let copy_len = name_w.len().min(file_buf.len() - 1);
    file_buf[..copy_len].copy_from_slice(&name_w[..copy_len]);

    let init_dir = dxf_path.parent().map(|p| wide(&p.to_string_lossy()));

    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.l_struct_size = std::mem::size_of::<OPENFILENAMEW>() as DWORD;
    ofn.hwnd_owner = hwnd;
    ofn.lpstr_filter = filter.as_ptr();
    ofn.lpstr_file = file_buf.as_mut_ptr();
    ofn.n_max_file = file_buf.len() as DWORD;
    ofn.lpstr_initial_dir = init_dir.as_ref().map_or(null(), |v| v.as_ptr());
    ofn.lpstr_title = title.as_ptr();
    ofn.lpstr_def_ext = def_ext.as_ptr();
    ofn.flags = OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;

    let ok = unsafe { GetSaveFileNameW(&mut ofn) };
    if ok == 0 {
        return None;
    }
    let len = file_buf.iter().position(|&c| c == 0).unwrap_or(0);
    let mut path = PathBuf::from(String::from_utf16_lossy(&file_buf[..len]));
    if path.extension().is_none() {
        path.set_extension("bmp");
    }
    Some(path)
}

fn reveal_in_explorer(path: &Path) {
    let _ = Command::new("explorer.exe")
        .arg(format!("/select,{}", path.display()))
        .spawn();
}

// ---------------- Child Edit Sync & Validation (Borrow-Safe) ----------------

fn read_edit_text(hwnd: HWND) -> String {
    if hwnd.is_null() {
        return String::new();
    }
    let mut buf = [0u16; 64];
    let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize]).trim().to_string()
}

unsafe fn sync_edits_outside_borrow(
    edit_px: HWND,
    edit_margin: HWND,
    r_px: RECT,
    r_margin: RECT,
    show_more: bool,
    font_body: Option<HFONT>,
    enabled: Option<bool>,
) {
    let cmd = if show_more { SW_SHOW } else { SW_HIDE };
    for (ed, r) in [(edit_px, r_px), (edit_margin, r_margin)] {
        if !ed.is_null() {
            if let Some(f) = font_body {
                SendMessageW(ed, WM_SETFONT, f as WPARAM, 1);
            }
            if let Some(en) = enabled {
                EnableWindow(ed, if en { 1 } else { 0 });
            }
            MoveWindow(ed, r.left, r.top, r.width(), r.height(), 1);
            ShowWindow(ed, cmd);
        }
    }
}

fn resize_to_fit(hwnd: HWND, client_w: i32, client_h: i32) {
    let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_VISIBLE;
    let mut rc = RECT::new(0, 0, client_w, client_h);
    unsafe {
        AdjustWindowRectEx(&mut rc, style, 0, 0);
        SetWindowPos(
            hwnd,
            null_mut(),
            0,
            0,
            rc.width(),
            rc.height(),
            SWP_NOMOVE | SWP_NOZORDER,
        );
    }
}

/// Read both EDIT boxes outside `UI_APP` borrow, validate, and update `opts` / `validation_error`.
fn refresh_validation() -> Result<(), String> {
    let handles = with_app(|app| {
        if app.is_working() {
            None
        } else {
            Some((app.edit_px_hwnd, app.edit_margin_hwnd))
        }
    })
    .flatten();

    let Some((edit_px, edit_margin)) = handles else {
        return Ok(());
    };
    if edit_px.is_null() || edit_margin.is_null() {
        return Ok(());
    }

    let px_text = read_edit_text(edit_px);
    let margin_text = read_edit_text(edit_margin);

    let res = validate_inputs(&px_text, &margin_text);
    with_app_mut(|app| match &res {
        Ok((px, margin)) => {
            app.opts.cad_units_per_pixel = *px;
            app.opts.margin_px = *margin;
            app.validation_error = None;
        }
        Err(msg) => {
            app.validation_error = Some(msg.clone());
        }
    });
    res.map(|_| ())
}

fn ensure_more_expanded_and_resize(hwnd: HWND) {
    let expand_info = with_app_mut(|app| {
        if app.show_more {
            return None;
        }
        app.show_more = true;
        let cw = app.sc(LOGICAL_CLIENT_W);
        let ch = app.desired_client_height();
        app.compute_layout(cw, ch);
        Some((
            app.edit_px_hwnd,
            app.edit_margin_hwnd,
            app.rects.edit_px,
            app.rects.edit_margin,
            cw,
            ch,
        ))
    })
    .flatten();

    if let Some((ed_px, ed_mgn, r_px, r_mgn, cw, ch)) = expand_info {
        unsafe {
            sync_edits_outside_borrow(ed_px, ed_mgn, r_px, r_mgn, true, None, None);
        }
        resize_to_fit(hwnd, cw, ch);
    }
}

fn start_conversion_prompt(hwnd: HWND, dxf_path: PathBuf) {
    if with_app(|app| app.is_working()).unwrap_or(false) {
        return;
    }

    if !dxf_path
        .extension()
        .and_then(|s| s.to_str())
        .map(|e| e.eq_ignore_ascii_case("dxf"))
        .unwrap_or(false)
    {
        with_app_mut(|app| {
            app.state = UiState::Error("Please drop or select a .dxf file.".to_string());
        });
        unsafe { InvalidateRect(hwnd, null(), 0); }
        return;
    }

    if let Err(err_msg) = refresh_validation() {
        ensure_more_expanded_and_resize(hwnd);
        with_app_mut(|app| {
            app.last_dxf = Some(dxf_path);
            app.validation_error = Some(err_msg.clone());
            app.state = UiState::Error(format!("Invalid settings: {err_msg}"));
        });
        unsafe { InvalidateRect(hwnd, null(), 0); }
        return;
    }

    // Always ask the user where to save the output BMP (never holding UI_APP borrow).
    let Some(save_path) = pick_save_bmp(hwnd, &dxf_path) else {
        let dxf_name = dxf_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("drawing.dxf")
            .to_string();
        with_app_mut(|app| {
            app.last_dxf = Some(dxf_path);
            app.drop_queue.clear();
            app.queue_index = 0;
            app.queue_total = 0;
            app.dropped_ignored_notice = None;
            match &mut app.state {
                UiState::Done { notice, .. } => {
                    *notice = Some("Save cancelled — no BMP written".to_string());
                }
                _ => {
                    app.state = UiState::Cancelled { dxf_name };
                }
            }
        });
        unsafe { InvalidateRect(hwnd, null(), 0); }
        return;
    };

    let prep = with_app_mut(|app| {
        app.last_dxf = Some(dxf_path.clone());
        app.hover = None;
        let name = dxf_path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("drawing.dxf")
            .to_string();
        app.state = UiState::Working {
            dxf_name: name,
            stage: "Starting",
            fraction: 0.01,
            detail: String::new(),
        };
        (app.opts.clone(), app.edit_px_hwnd, app.edit_margin_hwnd)
    });

    let Some((opts, edit_px, edit_margin)) = prep else {
        return;
    };

    unsafe {
        if !edit_px.is_null() {
            EnableWindow(edit_px, 0);
        }
        if !edit_margin.is_null() {
            EnableWindow(edit_margin, 0);
        }
        InvalidateRect(hwnd, null(), 0);
    }

    if let Ok(mut ch) = worker_channel().lock() {
        ch.latest_progress = None;
        ch.result = None;
    }

    let hwnd_raw = hwnd as usize;
    thread::spawn(move || {
        let mut last_post = Instant::now() - Duration::from_millis(100);
        let mut last_stage: &'static str = "";

        let outcome = catch_unwind(AssertUnwindSafe(|| {
            convert_dxf_to_bmp_with_progress(&dxf_path, &save_path, &opts, |prog| {
                let now = Instant::now();
                if prog.stage != last_stage
                    || now.duration_since(last_post) >= Duration::from_millis(40)
                    || prog.fraction >= 0.999
                {
                    last_stage = prog.stage;
                    last_post = now;
                    if let Ok(mut ch) = worker_channel().lock() {
                        ch.latest_progress = Some(prog);
                    }
                    unsafe {
                        PostMessageW(hwnd_raw as HWND, WM_APP_PROGRESS, 0, 0);
                    }
                }
            })
        }));

        let final_res = match outcome {
            Ok(Ok(summary)) => Ok((save_path, summary)),
            Ok(Err(err)) => Err(err),
            Err(_) => Err("Internal conversion error: worker panicked.".to_string()),
        };

        if let Ok(mut ch) = worker_channel().lock() {
            ch.result = Some(final_res);
        }
        unsafe {
            PostMessageW(hwnd_raw as HWND, WM_APP_DONE, 0, 0);
        }
    });
}

// ---------------- Drag-and-Drop Dispatch ----------------

fn dt_cb_is_busy() -> bool {
    with_app(|app| app.is_working()).unwrap_or(false)
}

fn dt_cb_hover_change(hwnd: HWND, hover: Option<DragHoverState>) {
    let changed = with_app_mut(|app| {
        if app.drag_hover != hover {
            app.drag_hover = hover;
            true
        } else {
            false
        }
    })
    .unwrap_or(false);
    if changed {
        unsafe { InvalidateRect(hwnd, null(), 0); }
    }
}

fn dt_cb_drop_paths(hwnd: HWND, paths: Vec<PathBuf>) {
    if let Ok(mut ch) = worker_channel().lock() {
        ch.dropped_paths = paths;
    }
    unsafe {
        PostMessageW(hwnd, WM_APP_DROPPED_FILES, 0, 0);
    }
}

fn handle_dropped_paths(hwnd: HWND, paths: Vec<PathBuf>) {
    if with_app(|app| app.is_working()).unwrap_or(false) || paths.is_empty() {
        return;
    }

    // Bring MaskForge in front of Explorer so the Save As dialog is immediately focused.
    unsafe {
        SetForegroundWindow(hwnd);
    }

    let cls = classify_dropped_paths(&paths);
    if cls.dxf_files.is_empty() {
        let name = cls.first_ignored_name.unwrap_or_else(|| "file".to_string());
        let is_dwg = paths.iter().any(|p| {
            p.extension()
                .and_then(|s| s.to_str())
                .map(|e| e.eq_ignore_ascii_case("dwg"))
                .unwrap_or(false)
        });
        let msg = if is_dwg {
            format!("'{name}' is a .dwg file — export ASCII .dxf from AutoCAD and drop it here.")
        } else {
            format!("'{name}' is not a .dxf file. Drop an AutoCAD .dxf file.")
        };
        with_app_mut(|app| {
            app.state = UiState::Error(msg);
        });
        unsafe { InvalidateRect(hwnd, null(), 0); }
        return;
    }

    let total = cls.dxf_files.len();
    let ignored_notice = if cls.ignored_count > 0 {
        Some(format!("Skipped {} non-.dxf dropped file(s)", cls.ignored_count))
    } else {
        None
    };

    let first = with_app_mut(|app| {
        app.drop_queue.clear();
        for p in cls.dxf_files {
            app.drop_queue.push_back(p);
        }
        app.queue_total = total;
        app.queue_index = 1;
        app.dropped_ignored_notice = ignored_notice;
        app.drop_queue.pop_front()
    })
    .flatten();

    if let Some(dxf) = first {
        start_conversion_prompt(hwnd, dxf);
    }
}

// ---------------- Window Procedure ----------------

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: UINT, w_param: WPARAM, l_param: LPARAM) -> LRESULT {
    match msg {
        WM_CREATE => {
            allow_uipi_drag_messages(hwnd);
            let ole_ok = register_ole_drop_target(
                hwnd,
                DropCallbacks {
                    is_busy: dt_cb_is_busy,
                    on_hover_change: dt_cb_hover_change,
                    on_drop_paths: dt_cb_drop_paths,
                },
            );
            if !ole_ok {
                DragAcceptFiles(hwnd, 1);
            }
            with_app_mut(|app| {
                app.ole_drop_registered = ole_ok;
            });

            let dark: BOOL = 1;
            let _ = DwmSetWindowAttribute(hwnd, 20, &dark as *const BOOL as *const c_void, 4);

            let mut rc = RECT::default();
            GetClientRect(hwnd, &mut rc);

            let create_info = with_app_mut(|app| {
                app.compute_layout(rc.width(), rc.height());
                (
                    app.h_icon,
                    app.h_icon_sm,
                    app.font_body,
                    app.rects.edit_px,
                    app.rects.edit_margin,
                    app.show_more,
                )
            });

            if let Some((h_icon, h_icon_sm, font_body, r_px, r_mgn, show_more)) = create_info {
                if !h_icon.is_null() {
                    SendMessageW(hwnd, WM_SETICON, ICON_BIG, h_icon as LPARAM);
                }
                if !h_icon_sm.is_null() {
                    SendMessageW(hwnd, WM_SETICON, ICON_SMALL, h_icon_sm as LPARAM);
                }

                let hinst = GetModuleHandleW(null());
                let edit_cls = wide("EDIT");
                let ed_style = WS_CHILD | WS_BORDER | WS_TABSTOP | ES_AUTOHSCROLL | ES_CENTER;

                let init_px = wide("1.0");
                let px_hwnd = CreateWindowExW(
                    0,
                    edit_cls.as_ptr(),
                    init_px.as_ptr(),
                    ed_style,
                    r_px.left,
                    r_px.top,
                    r_px.width(),
                    r_px.height(),
                    hwnd,
                    ID_EDIT_PX as HMENU,
                    hinst,
                    null_mut(),
                );

                let init_mgn = wide("3");
                let mgn_hwnd = CreateWindowExW(
                    0,
                    edit_cls.as_ptr(),
                    init_mgn.as_ptr(),
                    ed_style,
                    r_mgn.left,
                    r_mgn.top,
                    r_mgn.width(),
                    r_mgn.height(),
                    hwnd,
                    ID_EDIT_MARGIN as HMENU,
                    hinst,
                    null_mut(),
                );

                sync_edits_outside_borrow(px_hwnd, mgn_hwnd, r_px, r_mgn, show_more, Some(font_body), Some(true));

                with_app_mut(|app| {
                    app.edit_px_hwnd = px_hwnd;
                    app.edit_margin_hwnd = mgn_hwnd;
                });
            }
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            with_app_mut(|app| paint_window(hwnd, app));
            0
        }
        WM_SIZE => {
            let w = (l_param & 0xFFFF) as i16 as i32;
            let h = ((l_param >> 16) & 0xFFFF) as i16 as i32;
            let sync_info = with_app_mut(|app| {
                app.compute_layout(w, h);
                (
                    app.edit_px_hwnd,
                    app.edit_margin_hwnd,
                    app.rects.edit_px,
                    app.rects.edit_margin,
                    app.show_more,
                )
            });
            if let Some((px_h, mgn_h, r_px, r_mgn, show_more)) = sync_info {
                sync_edits_outside_borrow(px_h, mgn_h, r_px, r_mgn, show_more, None, None);
            }
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_DPICHANGED => {
            let new_dpi = (w_param & 0xFFFF) as i32;
            let suggested = *(l_param as *const RECT);
            let dpi_info = with_app_mut(|app| {
                if new_dpi >= 96 {
                    app.dpi = new_dpi;
                }
                app.recreate_dpi_resources();
                let cw = app.sc(LOGICAL_CLIENT_W);
                let ch = app.desired_client_height();
                app.compute_layout(cw, ch);
                (
                    app.edit_px_hwnd,
                    app.edit_margin_hwnd,
                    app.rects.edit_px,
                    app.rects.edit_margin,
                    app.show_more,
                    app.font_body,
                )
            });
            if let Some((px_h, mgn_h, r_px, r_mgn, show_more, font_body)) = dpi_info {
                sync_edits_outside_borrow(px_h, mgn_h, r_px, r_mgn, show_more, Some(font_body), None);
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
            }
            0
        }
        WM_CTLCOLOREDIT => {
            let hdc = w_param as HDC;
            SetTextColor(hdc, ui::C_TEXT);
            SetBkColor(hdc, ui::C_INPUT_BG);
            SetBkMode(hdc, OPAQUE);
            with_app(|app| app.input_brush as LRESULT).unwrap_or(0)
        }
        WM_COMMAND => {
            let id = (w_param & 0xFFFF) as isize;
            let notif = ((w_param >> 16) & 0xFFFF) as WORD;
            if notif == EN_CHANGE && (id == ID_EDIT_PX || id == ID_EDIT_MARGIN) {
                if !with_app(|app| app.is_working()).unwrap_or(false) {
                    let _ = refresh_validation();
                    InvalidateRect(hwnd, null(), 0);
                }
            }
            0
        }
        WM_MOUSEMOVE => {
            let x = (l_param & 0xFFFF) as i16 as i32;
            let y = ((l_param >> 16) & 0xFFFF) as i16 as i32;
            let (changed, need_track) = with_app_mut(|app| {
                let hit = app.hit_test(x, y);
                let c = if hit != app.hover {
                    app.hover = hit;
                    true
                } else {
                    false
                };
                let track = if !app.tracking_mouse_leave {
                    app.tracking_mouse_leave = true;
                    true
                } else {
                    false
                };
                (c, track)
            })
            .unwrap_or((false, false));
            if need_track {
                let mut tme = TRACKMOUSEEVENT {
                    cb_size: std::mem::size_of::<TRACKMOUSEEVENT>() as DWORD,
                    dw_flags: TME_LEAVE,
                    hwnd_track: hwnd,
                    dw_hover_time: 0,
                };
                TrackMouseEvent(&mut tme);
            }
            if changed {
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_MOUSELEAVE => {
            let changed = with_app_mut(|app| {
                app.tracking_mouse_leave = false;
                if app.hover.is_some() {
                    app.hover = None;
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
            if changed {
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_SETCURSOR => {
            if (l_param & 0xFFFF) == 1 {
                let has_hit = with_app(|app| app.hover.is_some()).unwrap_or(false);
                SetCursor(LoadCursorW(null_mut(), if has_hit { IDC_HAND } else { IDC_ARROW }));
                return 1;
            }
            DefWindowProcW(hwnd, msg, w_param, l_param)
        }
        WM_LBUTTONDOWN => {
            let x = (l_param & 0xFFFF) as i16 as i32;
            let y = ((l_param >> 16) & 0xFFFF) as i16 as i32;
            let hit = with_app(|app| app.hit_test(x, y)).flatten();
            match hit {
                Some(HitId::DropZone | HitId::BtnBrowse | HitId::BtnNewDxf) => {
                    if let Some(dxf) = pick_open_dxf(hwnd) {
                        start_conversion_prompt(hwnd, dxf);
                    }
                }
                Some(HitId::BtnInspect | HitId::PreviewBox) => {
                    let payload = with_app(|app| {
                        if let UiState::Done { output_path, summary, .. } = &app.state {
                            let label = output_path
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or("mask.bmp")
                                .to_string();
                            Some((
                                app.h_icon,
                                app.h_icon_sm,
                                summary.inspect.clone(),
                                label,
                                summary.bit_depth,
                                summary.gray_pixel_count,
                                summary.unique_values.clone(),
                            ))
                        } else {
                            None
                        }
                    })
                    .flatten();
                    if let Some((hi, his, bmp, label, bpp, gray, uniq)) = payload {
                        open_or_update_inspector(hwnd, hi, his, bmp, label, bpp, gray, uniq);
                    }
                }
                Some(HitId::BtnReveal) => {
                    let path = with_app(|app| {
                        if let UiState::Done { output_path, .. } = &app.state {
                            Some(output_path.clone())
                        } else {
                            None
                        }
                    })
                    .flatten();
                    if let Some(p) = path {
                        reveal_in_explorer(&p);
                    }
                }
                Some(HitId::BtnSaveAgain) => {
                    let dxf = with_app(|app| app.last_dxf.clone()).flatten();
                    if let Some(p) = dxf {
                        start_conversion_prompt(hwnd, p);
                    }
                }
                Some(HitId::PolWhiteOnBlack) => {
                    with_app_mut(|app| app.opts.invert_polarity = false);
                    InvalidateRect(hwnd, null(), 0);
                }
                Some(HitId::PolBlackOnWhite) => {
                    with_app_mut(|app| app.opts.invert_polarity = true);
                    InvalidateRect(hwnd, null(), 0);
                }
                Some(HitId::Bpp1) => {
                    with_app_mut(|app| app.opts.bit_depth = BitDepth::Bpp1);
                    InvalidateRect(hwnd, null(), 0);
                }
                Some(HitId::Bpp8) => {
                    with_app_mut(|app| app.opts.bit_depth = BitDepth::Bpp8);
                    InvalidateRect(hwnd, null(), 0);
                }
                Some(HitId::Bpp24) => {
                    with_app_mut(|app| app.opts.bit_depth = BitDepth::Bpp24);
                    InvalidateRect(hwnd, null(), 0);
                }
                Some(HitId::ToggleMore) => {
                    let mut rc = RECT::default();
                    GetClientRect(hwnd, &mut rc);
                    let toggle_info = with_app_mut(|app| {
                        app.show_more = !app.show_more;
                        let dh = app.desired_client_height();
                        app.compute_layout(rc.width(), dh);
                        (
                            app.edit_px_hwnd,
                            app.edit_margin_hwnd,
                            app.rects.edit_px,
                            app.rects.edit_margin,
                            app.show_more,
                            rc.width(),
                            dh,
                        )
                    });
                    if let Some((px_h, mgn_h, r_px, r_mgn, show_more, w, h)) = toggle_info {
                        sync_edits_outside_borrow(px_h, mgn_h, r_px, r_mgn, show_more, None, None);
                        resize_to_fit(hwnd, w, h);
                        InvalidateRect(hwnd, null(), 0);
                    }
                }
                Some(HitId::ChkPolygons) => {
                    with_app_mut(|app| {
                        app.opts.include_general_polygons = !app.opts.include_general_polygons;
                    });
                    InvalidateRect(hwnd, null(), 0);
                }
                None => {}
            }
            0
        }
        WM_KEYDOWN => {
            if with_app(|app| app.is_working()).unwrap_or(false) {
                return 0;
            }
            let ctrl = (GetKeyState(VK_CONTROL) as u16 & 0x8000) != 0;
            if (ctrl && w_param == 'O' as usize) || w_param == VK_RETURN || w_param == VK_SPACE {
                if let Some(dxf) = pick_open_dxf(hwnd) {
                    start_conversion_prompt(hwnd, dxf);
                }
            } else if ctrl && w_param == 'S' as usize {
                let dxf = with_app(|app| app.last_dxf.clone()).flatten();
                if let Some(p) = dxf {
                    start_conversion_prompt(hwnd, p);
                }
            } else if w_param == 'I' as usize {
                with_app_mut(|app| {
                    app.opts.invert_polarity = !app.opts.invert_polarity;
                });
                InvalidateRect(hwnd, null(), 0);
            } else if w_param == 'P' as usize {
                let payload = with_app(|app| {
                    if let UiState::Done { output_path, summary, .. } = &app.state {
                        let label = output_path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("mask.bmp")
                            .to_string();
                        Some((
                            app.h_icon,
                            app.h_icon_sm,
                            summary.inspect.clone(),
                            label,
                            summary.bit_depth,
                            summary.gray_pixel_count,
                            summary.unique_values.clone(),
                        ))
                    } else {
                        None
                    }
                })
                .flatten();
                if let Some((hi, his, bmp, label, bpp, gray, uniq)) = payload {
                    open_or_update_inspector(hwnd, hi, his, bmp, label, bpp, gray, uniq);
                }
            }
            0
        }
        WM_DROPFILES => {
            let hdrop = w_param as HDROP;
            let paths = extract_hdrop_paths(hdrop);
            DragFinish(hdrop);
            handle_dropped_paths(hwnd, paths);
            0
        }
        WM_APP_DROPPED_FILES => {
            let paths = worker_channel()
                .lock()
                .ok()
                .map(|mut ch| std::mem::take(&mut ch.dropped_paths))
                .unwrap_or_default();
            if !paths.is_empty() {
                handle_dropped_paths(hwnd, paths);
            } else {
                // Pop next queued DXF file if multi-file drop is in progress.
                let next = with_app_mut(|app| {
                    if let Some(p) = app.drop_queue.pop_front() {
                        app.queue_index += 1;
                        Some(p)
                    } else {
                        app.queue_index = 0;
                        app.queue_total = 0;
                        None
                    }
                })
                .flatten();
                if let Some(dxf) = next {
                    start_conversion_prompt(hwnd, dxf);
                }
            }
            0
        }
        WM_APP_PROGRESS => {
            let prog = worker_channel()
                .lock()
                .ok()
                .and_then(|mut ch| ch.latest_progress.take());
            if let Some(p) = prog {
                with_app_mut(|app| {
                    if let UiState::Working {
                        stage,
                        fraction,
                        detail,
                        ..
                    } = &mut app.state
                    {
                        *stage = p.stage;
                        *fraction = p.fraction;
                        *detail = p.detail;
                    }
                });
                InvalidateRect(hwnd, null(), 0);
            }
            0
        }
        WM_APP_DONE => {
            let res = worker_channel().lock().ok().and_then(|mut ch| {
                ch.latest_progress = None;
                ch.result.take()
            });
            let done_info = with_app_mut(|app| {
                let mut has_next = false;
                let mut insp_update = None;
                if let Some(r) = res {
                    match r {
                        Ok((output_path, summary)) => {
                            let notice = app.dropped_ignored_notice.take();
                            has_next = !app.drop_queue.is_empty();
                            if !has_next {
                                app.queue_index = 0;
                                app.queue_total = 0;
                            }
                            let label = output_path
                                .file_name()
                                .and_then(|s| s.to_str())
                                .unwrap_or("mask.bmp")
                                .to_string();
                            insp_update = Some((
                                summary.inspect.clone(),
                                label,
                                summary.bit_depth,
                                summary.gray_pixel_count,
                                summary.unique_values.clone(),
                            ));
                            app.state = UiState::Done {
                                output_path,
                                summary,
                                notice,
                            };
                        }
                        Err(err) => {
                            app.drop_queue.clear();
                            app.queue_index = 0;
                            app.queue_total = 0;
                            app.dropped_ignored_notice = None;
                            app.state = UiState::Error(err);
                        }
                    }
                }
                (app.edit_px_hwnd, app.edit_margin_hwnd, has_next, insp_update)
            });
            if let Some((edit_px, edit_margin, has_next, insp_update)) = done_info {
                if !edit_px.is_null() {
                    EnableWindow(edit_px, 1);
                }
                if !edit_margin.is_null() {
                    EnableWindow(edit_margin, 1);
                }
                if let Some((bmp, label, bpp, gray, uniq)) = insp_update {
                    refresh_inspector_if_open(bmp, label, bpp, gray, uniq);
                }
                if has_next {
                    PostMessageW(hwnd, WM_APP_DROPPED_FILES, 0, 0);
                }
            }
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_APP_OPEN_INITIAL => {
            let init_dxf = with_app_mut(|app| app.pending_initial_dxf.take()).flatten();
            if let Some(p) = init_dxf {
                start_conversion_prompt(hwnd, p);
            }
            0
        }
        WM_DESTROY => {
            close_inspector_if_open();
            let revoke = with_app(|app| app.ole_drop_registered).unwrap_or(false);
            if revoke {
                revoke_ole_drop_target(hwnd);
            }
            UI_APP.with(|cell| {
                let mut guard = cell.borrow_mut();
                if let Some(app) = guard.as_mut() {
                    app.cleanup_resources();
                }
                *guard = None;
            });
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, w_param, l_param),
    }
}

// ---------------- CLI & Entry Point ----------------

fn print_help() {
    println!(
        "MaskForge - AutoCAD DXF to binary BMP UV exposure mask converter\n\n\
         Usage:\n\
         \x20 maskforge.exe                          Launch GUI\n\
         \x20 maskforge.exe <input.dxf>              Launch GUI and prompt to save BMP\n\
         \x20 maskforge.exe --cli <input.dxf> <output.bmp> [options]\n\
         \x20 maskforge.exe --help | -h              Show this help\n\n\
         CLI Options:\n\
         \x20 --invert           Black shapes on white background (default: white on black)\n\
         \x20 --bpp 1|8|24       Output BMP bit depth (default: 8)\n\
         \x20 --margin N         Border margin in pixels, 0..=2000 (default: 3)\n\
         \x20 --px F             CAD units per pixel, > 0 (default: 1.0)\n\
         \x20 --no-polygons      Skip non-rectangular closed polygons"
    );
}

fn run_cli(args: &[String]) -> Result<(), String> {
    if args.len() < 4 {
        return Err(
            "Usage: maskforge --cli <input.dxf> <output.bmp> [--invert] [--bpp 1|8|24] [--margin N] [--px F] [--no-polygons]"
                .to_string(),
        );
    }
    let dxf = PathBuf::from(&args[2]);
    let bmp = PathBuf::from(&args[3]);
    let mut opts = ConvertOptions::default();
    let mut i = 4;
    while i < args.len() {
        match args[i].as_str() {
            "--invert" => opts.invert_polarity = true,
            "--no-polygons" => opts.include_general_polygons = false,
            "--bpp" => {
                i += 1;
                opts.bit_depth = match args.get(i).map(|s| s.as_str()) {
                    Some("1") => BitDepth::Bpp1,
                    Some("8") => BitDepth::Bpp8,
                    Some("24") => BitDepth::Bpp24,
                    _ => return Err("Expected --bpp 1, 8, or 24.".to_string()),
                };
            }
            "--margin" => {
                i += 1;
                let v = args
                    .get(i)
                    .and_then(|s| s.parse::<u32>().ok())
                    .filter(|&v| v <= 2000)
                    .ok_or("Expected integer 0..=2000 for --margin.")?;
                opts.margin_px = v;
            }
            "--px" => {
                i += 1;
                let v = args
                    .get(i)
                    .and_then(|s| s.parse::<f64>().ok())
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .ok_or("Expected positive float for --px.")?;
                opts.cad_units_per_pixel = v;
            }
            other => return Err(format!("Unknown flag: {other}")),
        }
        i += 1;
    }

    let sum = convert_dxf_to_bmp_with_progress(&dxf, &bmp, &opts, |_| {})?;
    println!(
        "OK {} -> {} | {}x{} {} | {} B | {} rects + {} polys (skipped={}, subpx={}, clipped={}, gray_px={}, uniq={:?}) | {:.2}s",
        dxf.display(),
        bmp.display(),
        sum.width,
        sum.height,
        sum.bit_depth.label(),
        sum.file_size_bytes,
        sum.rect_count,
        sum.polygon_count,
        sum.unsupported_count,
        sum.subpixel_lost,
        sum.clipped_count,
        sum.gray_pixel_count,
        sum.unique_values,
        sum.elapsed_secs
    );
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg1 = args.get(1).map(|s| s.as_str());

    if matches!(arg1, Some("--cli" | "--help" | "-h")) {
        unsafe { attach_parent_console_if_needed(); }
        if matches!(arg1, Some("--help" | "-h")) {
            print_help();
            return;
        }
        if let Err(e) = run_cli(&args) {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
        return;
    }

    let initial_dxf = arg1
        .filter(|s| !s.starts_with('-'))
        .map(PathBuf::from);

    unsafe {
        let ole_hr = OleInitialize(null_mut());
        enable_per_monitor_dpi();
        let dpi = query_window_dpi(null_mut());
        let hinst = GetModuleHandleW(null());

        let cx_big = GetSystemMetrics(SM_CXICON).max(32);
        let cy_big = GetSystemMetrics(SM_CYICON).max(32);
        let cx_sm = GetSystemMetrics(SM_CXSMICON).max(16);
        let cy_sm = GetSystemMetrics(SM_CYSMICON).max(16);

        let h_icon = LoadImageW(
            hinst,
            make_int_resource(1),
            IMAGE_ICON,
            cx_big,
            cy_big,
            LR_DEFAULTCOLOR,
        );
        let h_icon_sm = LoadImageW(
            hinst,
            make_int_resource(1),
            IMAGE_ICON,
            cx_sm,
            cy_sm,
            LR_DEFAULTCOLOR,
        );

        let mut app = App::new(dpi, h_icon, h_icon_sm);
        app.pending_initial_dxf = initial_dxf;
        let cw = app.sc(LOGICAL_CLIENT_W);
        let ch = app.desired_client_height();

        UI_APP.with(|cell| {
            *cell.borrow_mut() = Some(app);
        });

        let cls_name = wide(WINDOW_CLASS_NAME);
        let wnd_title = wide(WINDOW_TITLE);

        let wc = WNDCLASSEXW {
            cb_size: std::mem::size_of::<WNDCLASSEXW>() as UINT,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfn_wnd_proc: wnd_proc,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: hinst,
            h_icon,
            h_cursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbr_background: null_mut(),
            lpsz_menu_name: null(),
            lpsz_class_name: cls_name.as_ptr(),
            h_icon_sm,
        };
        RegisterClassExW(&wc);

        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_VISIBLE | WS_CLIPCHILDREN;
        let mut rc = RECT::new(0, 0, cw, ch);
        AdjustWindowRectEx(&mut rc, style, 0, 0);

        let hwnd = CreateWindowExW(
            0,
            cls_name.as_ptr(),
            wnd_title.as_ptr(),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            rc.width(),
            rc.height(),
            null_mut(),
            null_mut(),
            hinst,
            null_mut(),
        );
        if hwnd.is_null() {
            UI_APP.with(|cell| {
                let mut guard = cell.borrow_mut();
                if let Some(a) = guard.as_mut() {
                    a.cleanup_resources();
                }
                *guard = None;
            });
            return;
        }

        SetWindowTextW(hwnd, wnd_title.as_ptr());
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);

        let has_initial = with_app(|a| a.pending_initial_dxf.is_some()).unwrap_or(false);
        if has_initial {
            PostMessageW(hwnd, WM_APP_OPEN_INITIAL, 0, 0);
        }

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if ole_hr >= 0 {
            OleUninitialize();
        }
    }
}
