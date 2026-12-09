//! Pure-stdlib ASCII DXF parser, direct binary rasterizer, and uncompressed BMP writer.
//!
//! ponytail: ASCII DXF only (binary DXF, arcs/bulges, and splines are skipped and counted;
//! add a full DXF crate only if users export binary DXF or curved contours).

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::Instant;

const COORD_TOL: f64 = 1e-6;
const MAX_BLOCK_DEPTH: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BitDepth {
    Bpp1,
    Bpp8,
    Bpp24,
}

impl BitDepth {
    pub fn bits(self) -> u16 {
        match self {
            BitDepth::Bpp1 => 1,
            BitDepth::Bpp8 => 8,
            BitDepth::Bpp24 => 24,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            BitDepth::Bpp1 => "1-bit",
            BitDepth::Bpp8 => "8-bit",
            BitDepth::Bpp24 => "24-bit",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ConvertOptions {
    /// false = White shapes on Black background; true = Black shapes on White background.
    pub invert_polarity: bool,
    pub bit_depth: BitDepth,
    /// CAD drawing units per output pixel (hardware calibration knob).
    pub cad_units_per_pixel: f64,
    /// Border margin in pixels when auto-sizing canvas 1:1 from CAD bounds.
    pub margin_px: u32,
    /// Optional fixed output canvas size (preserves exact physical scale; never stretches).
    pub fixed_canvas: Option<(u32, u32)>,
    /// Fill non-rectangular closed polygons (e.g., rotated squares or exploded text labels).
    pub include_general_polygons: bool,
}

impl Default for ConvertOptions {
    fn default() -> Self {
        Self {
            invert_polarity: false,
            bit_depth: BitDepth::Bpp8,
            cad_units_per_pixel: 1.0,
            margin_px: 3,
            fixed_canvas: None,
            include_general_polygons: true,
        }
    }
}

#[derive(Clone, Debug)]
pub struct PreviewBitmap {
    pub width: usize,
    pub height: usize,
    /// Tightly packed RGBA bytes for immediate nearest-neighbor texture upload.
    pub rgba: Vec<u8>,
}

/// Compact 1-bit-per-pixel full-resolution mirror of the saved BMP intensities (0 or 255).
/// Takes only ~6.5 MB for a 7200x7200 mask so the nearest-neighbor Pixel Inspector stays instant.
#[derive(Clone, Debug)]
pub struct InspectBitmap {
    pub width: u32,
    pub height: u32,
    /// Row-major top-down packed bits: bit=1 -> 255 (white), bit=0 -> 0 (black).
    pub bits: Vec<u8>,
    /// Coordinates of a foreground pixel so the inspector focuses immediately on CAD features.
    pub focus_xy: (u32, u32),
}

impl InspectBitmap {
    pub fn from_mask(mask: &[u8], width: u32, height: u32, invert_polarity: bool) -> Self {
        let w = width as usize;
        let h = height as usize;
        let total = w * h;
        let mut bits = vec![0u8; (total + 7) / 8];
        let fg_white = !invert_polarity;
        let mut focus_xy = (width / 2, height / 2);
        let mut found_focus = false;

        for y in 0..h {
            let row_off = y * w;
            for x in 0..w {
                let m = mask[row_off + x] != 0;
                if m && !found_focus {
                    focus_xy = (x as u32, y as u32);
                    found_focus = true;
                }
                if m == fg_white {
                    let idx = row_off + x;
                    bits[idx >> 3] |= 1u8 << (idx & 7);
                }
            }
        }
        Self { width, height, bits, focus_xy }
    }

    #[inline]
    pub fn pixel_value(&self, x: u32, y: u32) -> u8 {
        if x >= self.width || y >= self.height {
            return 0;
        }
        let idx = (y as usize) * (self.width as usize) + (x as usize);
        if (self.bits[idx >> 3] >> (idx & 7)) & 1 != 0 {
            255
        } else {
            0
        }
    }
}

#[derive(Clone, Debug)]
pub struct ConversionSummary {
    pub width: u32,
    pub height: u32,
    pub bit_depth: BitDepth,
    pub file_size_bytes: u64,
    pub rect_count: usize,
    pub polygon_count: usize,
    pub unsupported_count: usize,
    pub subpixel_lost: usize,
    pub clipped_count: usize,
    pub gray_pixel_count: usize,
    pub unique_values: Vec<u8>,
    pub elapsed_secs: f64,
    pub preview: PreviewBitmap,
    pub inspect: InspectBitmap,
}

#[derive(Clone, Debug)]
pub struct ConversionProgress {
    pub stage: &'static str,
    pub fraction: f32,
    pub detail: String,
}

struct ProgressEmitter<F> {
    cb: F,
    last_fraction: f32,
}

impl<F: FnMut(ConversionProgress)> ProgressEmitter<F> {
    fn new(cb: F) -> Self {
        Self { cb, last_fraction: 0.0 }
    }

    fn emit(&mut self, stage: &'static str, fraction: f32, detail: impl Into<String>) {
        let clamped = if fraction.is_finite() { fraction.clamp(0.0, 1.0) } else { self.last_fraction };
        let monotonic = clamped.max(self.last_fraction);
        self.last_fraction = monotonic;
        (self.cb)(ConversionProgress {
            stage,
            fraction: monotonic,
            detail: detail.into(),
        });
    }
}

fn format_bytes(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

struct CadGeometry {
    rects: Vec<[f64; 4]>, // [min_x, min_y, max_x, max_y]
    polygons: Vec<Vec<[f64; 2]>>,
    unsupported_count: usize,
}

#[derive(Clone)]
enum RawEntity {
    ClosedPoly(Vec<[f64; 2]>),
    Insert {
        block_name: String,
        x: f64,
        y: f64,
        sx: f64,
        sy: f64,
        rot_deg: f64,
        rows: usize,
        cols: usize,
        row_spacing: f64,
        col_spacing: f64,
    },
}

/// Fast byte search for `0 / SECTION / 2 / <section_name>` so 500 MB DXFs skip unreferenced BLOCKS.
fn find_section_offset(path: &Path, section_name: &[u8]) -> std::io::Result<Option<u64>> {
    find_section_offset_with_progress(path, section_name, |_| {})
}

fn find_section_offset_with_progress<F>(
    path: &Path,
    section_name: &[u8],
    mut on_chunk: F,
) -> std::io::Result<Option<u64>>
where
    F: FnMut(u64),
{
    let mut f = File::open(path)?;
    const CHUNK: usize = 8 * 1024 * 1024;
    const OVERLAP: usize = 64;
    let mut buf = vec![0u8; CHUNK + OVERLAP];
    let mut carry = 0usize;
    let mut file_pos = 0u64;

    loop {
        let n = f.read(&mut buf[carry..carry + CHUNK])?;
        if n == 0 {
            return Ok(None);
        }
        let total = carry + n;
        let hay = &buf[..total];
        let mut search_from = 0usize;

        while let Some(rel) = find_subslice(&hay[search_from..], section_name) {
            let pos = search_from + rel;
            let after = pos + section_name.len();
            if let Some(nl_rel) = hay[after..].iter().position(|&b| b == b'\n') {
                let trailing = &hay[after..after + nl_rel];
                if trailing.iter().all(|&b| b == b' ' || b == b'\t' || b == b'\r') {
                    let prefix_start = pos.saturating_sub(48);
                    if ends_with_section_header(&hay[prefix_start..pos]) {
                        let abs_off = file_pos - (carry as u64) + (after + nl_rel + 1) as u64;
                        on_chunk(abs_off);
                        return Ok(Some(abs_off));
                    }
                }
            }
            search_from = pos + 1;
        }

        file_pos += n as u64;
        on_chunk(file_pos);
        carry = total.min(OVERLAP);
        buf.copy_within(total - carry..total, 0);
    }
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    let first = needle[0];
    let mut i = 0;
    let limit = haystack.len() - needle.len();
    while i <= limit {
        if let Some(off) = haystack[i..=limit].iter().position(|&b| b == first) {
            let idx = i + off;
            if &haystack[idx..idx + needle.len()] == needle {
                return Some(idx);
            }
            i = idx + 1;
        } else {
            break;
        }
    }
    None
}

fn ends_with_section_header(prefix: &[u8]) -> bool {
    let lines: Vec<&[u8]> = prefix
        .split(|&b| b == b'\n')
        .map(trim_ascii)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() < 3 {
        return false;
    }
    let n = lines.len();
    lines[n - 3] == b"0" && lines[n - 2] == b"SECTION" && lines[n - 1] == b"2"
}

fn trim_ascii(s: &[u8]) -> &[u8] {
    let start = s
        .iter()
        .position(|&b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        .unwrap_or(s.len());
    let end = s
        .iter()
        .rposition(|&b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        .map(|i| i + 1)
        .unwrap_or(start);
    &s[start..end]
}

fn read_pair<R: BufRead>(
    reader: &mut R,
    code_buf: &mut String,
    val_buf: &mut String,
) -> std::io::Result<bool> {
    code_buf.clear();
    val_buf.clear();
    if reader.read_line(code_buf)? == 0 {
        return Ok(false);
    }
    if reader.read_line(val_buf)? == 0 {
        return Ok(false);
    }
    Ok(true)
}

fn classify_and_push(pts: &[[f64; 2]], rects: &mut Vec<[f64; 4]>, polygons: &mut Vec<Vec<[f64; 2]>>) {
    let mut clean: Vec<[f64; 2]> = Vec::with_capacity(pts.len());
    for &p in pts {
        if let Some(&last) = clean.last() {
            if (p[0] - last[0]).abs() <= COORD_TOL && (p[1] - last[1]).abs() <= COORD_TOL {
                continue;
            }
        }
        clean.push(p);
    }
    if clean.len() > 1 {
        let first = clean[0];
        let last = *clean.last().unwrap();
        if (first[0] - last[0]).abs() <= COORD_TOL && (first[1] - last[1]).abs() <= COORD_TOL {
            clean.pop();
        }
    }
    if clean.len() < 3 {
        return;
    }

    // Signed shoelace area * 2
    let mut area2 = 0.0f64;
    for i in 0..clean.len() {
        let a = clean[i];
        let b = clean[(i + 1) % clean.len()];
        area2 += a[0] * b[1] - a[1] * b[0];
    }
    let area2 = area2.abs();
    if area2 <= 2e-12 {
        return;
    }

    if clean.len() == 4 {
        let (p0, p1, p2, p3) = (clean[0], clean[1], clean[2], clean[3]);
        let edges = [
            (p1[0] - p0[0], p1[1] - p0[1]),
            (p2[0] - p1[0], p2[1] - p1[1]),
            (p3[0] - p2[0], p3[1] - p2[1]),
            (p0[0] - p3[0], p0[1] - p3[1]),
        ];
        if edges.iter().all(|&(dx, dy)| dx.abs() <= COORD_TOL || dy.abs() <= COORD_TOL) {
            let min_x = p0[0].min(p1[0]).min(p2[0]).min(p3[0]);
            let max_x = p0[0].max(p1[0]).max(p2[0]).max(p3[0]);
            let min_y = p0[1].min(p1[1]).min(p2[1]).min(p3[1]);
            let max_y = p0[1].max(p1[1]).max(p2[1]).max(p3[1]);
            let w = max_x - min_x;
            let h = max_y - min_y;
            if w > COORD_TOL && h > COORD_TOL && (area2 - 2.0 * w * h).abs() <= 1e-5 * 2.0 * w * h {
                rects.push([min_x, min_y, max_x, max_y]);
                return;
            }
        }
    }
    polygons.push(clean);
}

fn parse_entities_stream<R: BufRead + Seek>(
    reader: &mut R,
    stop_on_endblk: bool,
    out_rects: &mut Vec<[f64; 4]>,
    out_polys: &mut Vec<Vec<[f64; 2]>>,
    out_inserts: &mut Vec<RawEntity>,
    unsupported_count: &mut usize,
) -> std::io::Result<()> {
    parse_entities_stream_with_progress(
        reader,
        stop_on_endblk,
        out_rects,
        out_polys,
        out_inserts,
        unsupported_count,
        |_, _| {},
    )
}

fn parse_entities_stream_with_progress<R: BufRead + Seek, F>(
    reader: &mut R,
    stop_on_endblk: bool,
    out_rects: &mut Vec<[f64; 4]>,
    out_polys: &mut Vec<Vec<[f64; 2]>>,
    out_inserts: &mut Vec<RawEntity>,
    unsupported_count: &mut usize,
    mut on_entity_batch: F,
) -> std::io::Result<()>
where
    F: FnMut(usize, u64),
{
    let mut code_buf = String::with_capacity(16);
    let mut val_buf = String::with_capacity(64);
    let mut entity_count = 0usize;

    let mut cur_type = String::new();
    let mut in_paperspace = false;

    // LWPOLYLINE accumulator
    let mut lw_xs: Vec<f64> = Vec::new();
    let mut lw_ys: Vec<f64> = Vec::new();
    let mut lw_flags: i32 = 0;
    let mut lw_bulge = false;

    // 2D POLYLINE accumulator
    let mut pl_active = false;
    let mut pl_verts: Vec<[f64; 2]> = Vec::new();
    let mut pl_flags: i32 = 0;
    let mut pl_bulge = false;
    let mut pl_paperspace = false;

    // INSERT accumulator
    let mut ins_name = String::new();
    let mut ins_x = 0.0f64;
    let mut ins_y = 0.0f64;
    let mut ins_sx = 1.0f64;
    let mut ins_sy = 1.0f64;
    let mut ins_rot = 0.0f64;
    let mut ins_rows = 1usize;
    let mut ins_cols = 1usize;
    let mut ins_rspace = 0.0f64;
    let mut ins_cspace = 0.0f64;

    let flush = |etype: &str,
                 paperspace: bool,
                 lw_xs: &mut Vec<f64>,
                 lw_ys: &mut Vec<f64>,
                 lw_flags: i32,
                 lw_bulge: bool,
                 ins_name: &str,
                 ins_x: f64,
                 ins_y: f64,
                 ins_sx: f64,
                 ins_sy: f64,
                 ins_rot: f64,
                 ins_rows: usize,
                 ins_cols: usize,
                 ins_rspace: f64,
                 ins_cspace: f64,
                 out_rects: &mut Vec<[f64; 4]>,
                 out_polys: &mut Vec<Vec<[f64; 2]>>,
                 out_inserts: &mut Vec<RawEntity>,
                 unsupported: &mut usize| {
        if etype.is_empty() || paperspace {
            lw_xs.clear();
            lw_ys.clear();
            return;
        }
        match etype {
            "LWPOLYLINE" => {
                if lw_bulge {
                    *unsupported += 1;
                } else {
                    let n = lw_xs.len().min(lw_ys.len());
                    let pts: Vec<[f64; 2]> = (0..n).map(|i| [lw_xs[i], lw_ys[i]]).collect();
                    let closed = (lw_flags & 1) != 0
                        || (pts.len() >= 4
                            && (pts[0][0] - pts[pts.len() - 1][0]).abs() <= COORD_TOL
                            && (pts[0][1] - pts[pts.len() - 1][1]).abs() <= COORD_TOL);
                    if closed {
                        classify_and_push(&pts, out_rects, out_polys);
                    } else {
                        *unsupported += 1;
                    }
                }
                lw_xs.clear();
                lw_ys.clear();
            }
            "INSERT" => {
                out_inserts.push(RawEntity::Insert {
                    block_name: ins_name.to_string(),
                    x: ins_x,
                    y: ins_y,
                    sx: ins_sx,
                    sy: ins_sy,
                    rot_deg: ins_rot,
                    rows: ins_rows.max(1),
                    cols: ins_cols.max(1),
                    row_spacing: ins_rspace,
                    col_spacing: ins_cspace,
                });
            }
            "POLYLINE" | "VERTEX" | "SEQEND" => {}
            _ => {
                *unsupported += 1;
            }
        }
    };

    while read_pair(reader, &mut code_buf, &mut val_buf)? {
        let code = code_buf.trim();
        let val = val_buf.trim();

        if code == "0" {
            flush(
                &cur_type,
                in_paperspace,
                &mut lw_xs,
                &mut lw_ys,
                lw_flags,
                lw_bulge,
                &ins_name,
                ins_x,
                ins_y,
                ins_sx,
                ins_sy,
                ins_rot,
                ins_rows,
                ins_cols,
                ins_rspace,
                ins_cspace,
                out_rects,
                out_polys,
                out_inserts,
                unsupported_count,
            );

            if val == "ENDSEC" || (stop_on_endblk && val == "ENDBLK") {
                break;
            }

            entity_count += 1;
            if entity_count % 40_000 == 0 {
                let pos = reader.stream_position().unwrap_or(0);
                on_entity_batch(entity_count, pos);
            }

            cur_type.clear();
            cur_type.push_str(val);
            in_paperspace = false;

            match val {
                "LWPOLYLINE" => {
                    lw_xs.clear();
                    lw_ys.clear();
                    lw_flags = 0;
                    lw_bulge = false;
                }
                "POLYLINE" => {
                    pl_active = true;
                    pl_verts.clear();
                    pl_flags = 0;
                    pl_bulge = false;
                    pl_paperspace = false;
                }
                "VERTEX" => {
                    if pl_active {
                        pl_verts.push([0.0, 0.0]);
                    }
                }
                "SEQEND" => {
                    if pl_active {
                        if !pl_paperspace {
                            if (pl_flags & (16 | 64)) != 0 || pl_bulge {
                                *unsupported_count += 1;
                            } else {
                                let closed = (pl_flags & 1) != 0
                                    || (pl_verts.len() >= 4
                                        && (pl_verts[0][0] - pl_verts[pl_verts.len() - 1][0]).abs()
                                            <= COORD_TOL
                                        && (pl_verts[0][1] - pl_verts[pl_verts.len() - 1][1]).abs()
                                            <= COORD_TOL);
                                if closed {
                                    classify_and_push(&pl_verts, out_rects, out_polys);
                                } else {
                                    *unsupported_count += 1;
                                }
                            }
                        }
                        pl_active = false;
                        pl_verts.clear();
                    }
                }
                "INSERT" => {
                    ins_name.clear();
                    ins_x = 0.0;
                    ins_y = 0.0;
                    ins_sx = 1.0;
                    ins_sy = 1.0;
                    ins_rot = 0.0;
                    ins_rows = 1;
                    ins_cols = 1;
                    ins_rspace = 0.0;
                    ins_cspace = 0.0;
                }
                _ => {}
            }
            continue;
        }

        match cur_type.as_str() {
            "LWPOLYLINE" => match code {
                "10" => {
                    if let Ok(v) = val.parse::<f64>() {
                        lw_xs.push(v);
                    }
                }
                "20" => {
                    if let Ok(v) = val.parse::<f64>() {
                        lw_ys.push(v);
                    }
                }
                "70" => {
                    lw_flags = val.parse().unwrap_or(0);
                }
                "42" => {
                    if val.parse::<f64>().unwrap_or(0.0).abs() > 1e-9 {
                        lw_bulge = true;
                    }
                }
                "67" => {
                    if val == "1" {
                        in_paperspace = true;
                    }
                }
                _ => {}
            },
            "POLYLINE" => match code {
                "70" => pl_flags = val.parse().unwrap_or(0),
                "67" => {
                    if val == "1" {
                        pl_paperspace = true;
                    }
                }
                _ => {}
            },
            "VERTEX" => {
                if let Some(last) = pl_verts.last_mut() {
                    match code {
                        "10" => {
                            if let Ok(v) = val.parse::<f64>() {
                                last[0] = v;
                            }
                        }
                        "20" => {
                            if let Ok(v) = val.parse::<f64>() {
                                last[1] = v;
                            }
                        }
                        "42" => {
                            if val.parse::<f64>().unwrap_or(0.0).abs() > 1e-9 {
                                pl_bulge = true;
                            }
                        }
                        _ => {}
                    }
                }
            }
            "INSERT" => match code {
                "2" => {
                    ins_name.clear();
                    ins_name.push_str(val);
                }
                "10" => ins_x = val.parse().unwrap_or(0.0),
                "20" => ins_y = val.parse().unwrap_or(0.0),
                "41" => ins_sx = val.parse().unwrap_or(1.0),
                "42" => ins_sy = val.parse().unwrap_or(1.0),
                "50" => ins_rot = val.parse().unwrap_or(0.0),
                "70" => ins_cols = val.parse().unwrap_or(1),
                "71" => ins_rows = val.parse().unwrap_or(1),
                "44" => ins_cspace = val.parse().unwrap_or(0.0),
                "45" => ins_rspace = val.parse().unwrap_or(0.0),
                "67" => {
                    if val == "1" {
                        in_paperspace = true;
                    }
                }
                _ => {}
            },
            _ => {
                if code == "67" && val == "1" {
                    in_paperspace = true;
                }
            }
        }
    }
    Ok(())
}

struct BlockDef {
    base: [f64; 2],
    entities: Vec<RawEntity>,
}

fn parse_blocks(path: &Path) -> Result<HashMap<String, BlockDef>, String> {
    let Some(off) = find_section_offset(path, b"BLOCKS").map_err(|e| e.to_string())? else {
        return Ok(HashMap::new());
    };
    let mut f = File::open(path).map_err(|e| e.to_string())?;
    f.seek(SeekFrom::Start(off)).map_err(|e| e.to_string())?;
    let mut reader = BufReader::with_capacity(256 * 1024, f);
    let mut code_buf = String::new();
    let mut val_buf = String::new();
    let mut blocks = HashMap::new();

    while read_pair(&mut reader, &mut code_buf, &mut val_buf).map_err(|e| e.to_string())? {
        let code = code_buf.trim();
        let val = val_buf.trim();
        if code == "0" && val == "ENDSEC" {
            break;
        }
        if code == "0" && val == "BLOCK" {
            let mut bname = String::new();
            let mut bx = 0.0f64;
            let mut by = 0.0f64;
            // Read BLOCK header until first entity `0`
            loop {
                let pos = reader.stream_position().map_err(|e| e.to_string())?;
                if !read_pair(&mut reader, &mut code_buf, &mut val_buf).map_err(|e| e.to_string())?
                {
                    break;
                }
                let c = code_buf.trim();
                let v = val_buf.trim();
                if c == "0" {
                    if v != "ENDBLK" {
                        reader.seek(SeekFrom::Start(pos)).map_err(|e| e.to_string())?;
                        let mut b_rects = Vec::new();
                        let mut b_polys = Vec::new();
                        let mut b_inserts = Vec::new();
                        let mut _unsupp = 0usize;
                        parse_entities_stream(
                            &mut reader,
                            true,
                            &mut b_rects,
                            &mut b_polys,
                            &mut b_inserts,
                            &mut _unsupp,
                        )
                        .map_err(|e| e.to_string())?;
                        let mut ents = Vec::with_capacity(b_rects.len() + b_polys.len() + b_inserts.len());
                        for r in b_rects {
                            ents.push(RawEntity::ClosedPoly(vec![
                                [r[0], r[1]],
                                [r[2], r[1]],
                                [r[2], r[3]],
                                [r[0], r[3]],
                            ]));
                        }
                        for p in b_polys {
                            ents.push(RawEntity::ClosedPoly(p));
                        }
                        ents.extend(b_inserts);
                        blocks.insert(bname, BlockDef { base: [bx, by], entities: ents });
                    }
                    break;
                }
                match c {
                    "2" => {
                        bname.clear();
                        bname.push_str(v);
                    }
                    "10" => bx = v.parse().unwrap_or(0.0),
                    "20" => by = v.parse().unwrap_or(0.0),
                    _ => {}
                }
            }
        }
    }
    Ok(blocks)
}

#[derive(Clone, Copy)]
struct Affine2D {
    a: f64,
    b: f64,
    tx: f64,
    c: f64,
    d: f64,
    ty: f64,
}

impl Affine2D {
    fn identity() -> Self {
        Self { a: 1.0, b: 0.0, tx: 0.0, c: 0.0, d: 1.0, ty: 0.0 }
    }

    fn apply(&self, p: [f64; 2]) -> [f64; 2] {
        [self.a * p[0] + self.b * p[1] + self.tx, self.c * p[0] + self.d * p[1] + self.ty]
    }

    fn then(&self, inner: &Self) -> Self {
        Self {
            a: self.a * inner.a + self.b * inner.c,
            b: self.a * inner.b + self.b * inner.d,
            tx: self.a * inner.tx + self.b * inner.ty + self.tx,
            c: self.c * inner.a + self.d * inner.c,
            d: self.c * inner.b + self.d * inner.d,
            ty: self.c * inner.tx + self.d * inner.ty + self.ty,
        }
    }
}

fn expand_insert(
    ins: &RawEntity,
    parent_xf: Affine2D,
    blocks: &HashMap<String, BlockDef>,
    depth: usize,
    out_rects: &mut Vec<[f64; 4]>,
    out_polys: &mut Vec<Vec<[f64; 2]>>,
) {
    if depth >= MAX_BLOCK_DEPTH {
        return;
    }
    let RawEntity::Insert {
        block_name,
        x,
        y,
        sx,
        sy,
        rot_deg,
        rows,
        cols,
        row_spacing,
        col_spacing,
    } = ins
    else {
        return;
    };
    let Some(blk) = blocks.get(block_name) else {
        return;
    };

    let rad = rot_deg.to_radians();
    let (s, c) = rad.sin_cos();

    for r in 0..*rows {
        for col in 0..*cols {
            let local_ox = (col as f64) * col_spacing;
            let local_oy = (r as f64) * row_spacing;
            let rx = c * local_ox - s * local_oy;
            let ry = s * local_ox + c * local_oy;
            let tx = x + rx;
            let ty = y + ry;

            // Translate(-base) -> Scale(sx, sy) -> Rotate(rot) -> Translate(tx, ty)
            let m_rot_scale = Affine2D {
                a: c * sx,
                b: -s * sy,
                tx,
                c: s * sx,
                d: c * sy,
                ty,
            };
            let m_base = Affine2D {
                a: 1.0,
                b: 0.0,
                tx: -blk.base[0],
                c: 0.0,
                d: 1.0,
                ty: -blk.base[1],
            };
            let combined = parent_xf.then(&m_rot_scale.then(&m_base));

            for ent in &blk.entities {
                match ent {
                    RawEntity::ClosedPoly(pts) => {
                        let xformed: Vec<[f64; 2]> = pts.iter().map(|&p| combined.apply(p)).collect();
                        classify_and_push(&xformed, out_rects, out_polys);
                    }
                    RawEntity::Insert { .. } => {
                        expand_insert(ent, combined, blocks, depth + 1, out_rects, out_polys);
                    }
                }
            }
        }
    }
}

fn parse_dxf_with_progress<F: FnMut(ConversionProgress)>(
    path: &Path,
    emitter: &mut ProgressEmitter<F>,
) -> Result<CadGeometry, String> {
    let mut head = [0u8; 32];
    {
        let mut f = File::open(path).map_err(|e| format!("Cannot open DXF: {e}"))?;
        let n = f.read(&mut head).map_err(|e| format!("Cannot read DXF: {e}"))?;
        if head[..n].starts_with(b"AutoCAD Binary DXF") {
            return Err("Binary DXF is not supported. Save as ASCII DXF in AutoCAD.".to_string());
        }
    }

    let total_bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0).max(1);
    emitter.emit("Scanning DXF", 0.02, format!("Scanning {}", format_bytes(total_bytes)));

    let entities_off = find_section_offset_with_progress(path, b"ENTITIES", |pos| {
        let rel = (pos as f64 / total_bytes as f64).clamp(0.0, 1.0) as f32;
        emitter.emit(
            "Scanning DXF",
            0.02 + 0.13 * rel,
            format!("{} / {}", format_bytes(pos.min(total_bytes)), format_bytes(total_bytes)),
        );
    })
    .map_err(|e| format!("Failed scanning DXF: {e}"))?
    .ok_or_else(|| "DXF file has no ENTITIES section.".to_string())?;

    let mut f = File::open(path).map_err(|e| e.to_string())?;
    f.seek(SeekFrom::Start(entities_off)).map_err(|e| e.to_string())?;
    let mut reader = BufReader::with_capacity(512 * 1024, f);

    let mut rects = Vec::new();
    let mut polygons = Vec::new();
    let mut inserts = Vec::new();
    let mut unsupported_count = 0usize;

    emitter.emit("Parsing entities", 0.15, "Reading ENTITIES section");
    let parse_span = total_bytes.saturating_sub(entities_off).max(1) as f64;
    parse_entities_stream_with_progress(
        &mut reader,
        false,
        &mut rects,
        &mut polygons,
        &mut inserts,
        &mut unsupported_count,
        |count, pos| {
            let rel = (pos.saturating_sub(entities_off) as f64 / parse_span).clamp(0.0, 1.0) as f32;
            emitter.emit(
                "Parsing entities",
                0.15 + 0.33 * rel,
                format!("{count} entities parsed"),
            );
        },
    )
    .map_err(|e| format!("DXF parse error: {e}"))?;

    if !inserts.is_empty() {
        let total_inserts = inserts.len();
        emitter.emit(
            "Expanding blocks",
            0.48,
            format!("Loading block definitions ({total_inserts} inserts)"),
        );
        let blocks = parse_blocks(path)?;
        let step = (total_inserts / 32).max(1);
        for (idx, ins) in inserts.iter().enumerate() {
            expand_insert(ins, Affine2D::identity(), &blocks, 0, &mut rects, &mut polygons);
            let done = idx + 1;
            if done % step == 0 || done == total_inserts {
                let frac = 0.48 + 0.07 * (done as f32 / total_inserts as f32);
                emitter.emit(
                    "Expanding blocks",
                    frac,
                    format!("{done}/{total_inserts} inserts • {} rects", rects.len()),
                );
            }
        }
    }

    Ok(CadGeometry { rects, polygons, unsupported_count })
}

fn rasterize_polygon_scanline(
    mask: &mut [u8],
    w: usize,
    h: usize,
    verts: &[[f64; 2]],
    ox: f64,
    oy: f64,
    px: f64,
) {
    let n = verts.len();
    if n < 3 {
        return;
    }
    let mut us = Vec::with_capacity(n);
    let mut rs = Vec::with_capacity(n);
    let mut r_min_f = f64::INFINITY;
    let mut r_max_f = f64::NEG_INFINITY;
    for &[x, y] in verts {
        let u = (x - ox) / px;
        let r = (h as f64) - (y - oy) / px;
        r_min_f = r_min_f.min(r);
        r_max_f = r_max_f.max(r);
        us.push(u);
        rs.push(r);
    }

    let r_start = (r_min_f - 0.5).floor().max(0.0) as usize;
    let r_end = ((r_max_f + 0.5).ceil().max(0.0) as usize).min(h);
    let mut x_ints: Vec<f64> = Vec::with_capacity(16);

    for row in r_start..r_end {
        let y_scan = row as f64 + 0.5;
        x_ints.clear();
        for i in 0..n {
            let j = (i + 1) % n;
            let (r0, r1) = (rs[i], rs[j]);
            let (r_lo, r_hi) = if r0 < r1 { (r0, r1) } else { (r1, r0) };
            if r_lo <= y_scan && y_scan < r_hi {
                let x_int = us[i] + (y_scan - r0) * (us[j] - us[i]) / (r1 - r0);
                x_ints.push(x_int);
            }
        }
        x_ints.sort_by(|a, b| a.total_cmp(b));
        let row_off = row * w;
        for pair in x_ints.chunks_exact(2) {
            let c0 = (pair[0] - 0.5).ceil().max(0.0) as usize;
            let c1 = ((pair[1] - 0.5).ceil().max(0.0) as usize).min(w);
            if c0 < c1 {
                mask[row_off + c0..row_off + c1].fill(1);
            }
        }
    }
}

/// Write an uncompressed bottom-up Windows BI_RGB BMP (1-bit, 8-bit, or 24-bit).
pub fn write_bmp(
    path: &Path,
    mask: &[u8],
    width: u32,
    height: u32,
    bit_depth: BitDepth,
    invert_polarity: bool,
) -> Result<u64, String> {
    let mut emitter = ProgressEmitter::new(|_| {});
    write_bmp_with_progress(path, mask, width, height, bit_depth, invert_polarity, &mut emitter)
        .map(|(sz, _, _)| sz)
}

fn write_bmp_with_progress<F: FnMut(ConversionProgress)>(
    path: &Path,
    mask: &[u8],
    width: u32,
    height: u32,
    bit_depth: BitDepth,
    invert_polarity: bool,
    emitter: &mut ProgressEmitter<F>,
) -> Result<(u64, usize, Vec<u8>), String> {
    let w = width as usize;
    let h = height as usize;
    if mask.len() != w * h {
        return Err("Internal mask size mismatch.".to_string());
    }

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|e| format!("Cannot create output folder: {e}"))?;
        }
    }

    let bpp = bit_depth.bits();
    let row_bytes = match bit_depth {
        BitDepth::Bpp1 => ((w + 31) / 32) * 4,
        BitDepth::Bpp8 => ((w + 3) / 4) * 4,
        BitDepth::Bpp24 => ((w * 3 + 3) / 4) * 4,
    };
    let palette_entries: u32 = match bit_depth {
        BitDepth::Bpp1 => 2,
        BitDepth::Bpp8 => 256,
        BitDepth::Bpp24 => 0,
    };
    let palette_bytes = (palette_entries as u64) * 4;
    let pixel_offset = 14u64 + 40u64 + palette_bytes;
    let image_bytes = (row_bytes as u64) * (h as u64);
    let file_size = pixel_offset + image_bytes;
    if file_size > u32::MAX as u64 {
        return Err("BMP exceeds 4 GB Windows BMP format limit; try 1-bit or smaller canvas.".to_string());
    }

    let file = File::create(path).map_err(|e| format!("Cannot create BMP: {e}"))?;
    let mut out = BufWriter::with_capacity(512 * 1024, file);

    // BITMAPFILEHEADER (14 bytes)
    out.write_all(b"BM").map_err(|e| e.to_string())?;
    out.write_all(&(file_size as u32).to_le_bytes()).map_err(|e| e.to_string())?;
    out.write_all(&0u32.to_le_bytes()).map_err(|e| e.to_string())?;
    out.write_all(&(pixel_offset as u32).to_le_bytes()).map_err(|e| e.to_string())?;

    // BITMAPINFOHEADER (40 bytes), compression = 0 (BI_RGB)
    out.write_all(&40u32.to_le_bytes()).map_err(|e| e.to_string())?;
    out.write_all(&(width as i32).to_le_bytes()).map_err(|e| e.to_string())?;
    out.write_all(&(height as i32).to_le_bytes()).map_err(|e| e.to_string())?; // positive = bottom-up
    out.write_all(&1u16.to_le_bytes()).map_err(|e| e.to_string())?; // planes
    out.write_all(&bpp.to_le_bytes()).map_err(|e| e.to_string())?;
    out.write_all(&0u32.to_le_bytes()).map_err(|e| e.to_string())?; // BI_RGB uncompressed
    out.write_all(&(image_bytes as u32).to_le_bytes()).map_err(|e| e.to_string())?;
    out.write_all(&0i32.to_le_bytes()).map_err(|e| e.to_string())?;
    out.write_all(&0i32.to_le_bytes()).map_err(|e| e.to_string())?;
    out.write_all(&palette_entries.to_le_bytes()).map_err(|e| e.to_string())?;
    out.write_all(&0u32.to_le_bytes()).map_err(|e| e.to_string())?;

    // Color table (BGRA)
    match bit_depth {
        BitDepth::Bpp1 => {
            out.write_all(&[0, 0, 0, 0, 255, 255, 255, 0]).map_err(|e| e.to_string())?;
        }
        BitDepth::Bpp8 => {
            for i in 0u8..=255 {
                out.write_all(&[i, i, i, 0]).map_err(|e| e.to_string())?;
            }
        }
        BitDepth::Bpp24 => {}
    }

    // Write rows bottom-up (row h-1 down to 0)
    let mut row_buf = vec![0u8; row_bytes];
    let fg_is_white = !invert_polarity;
    let row_step = (h / 32).max(1);
    emitter.emit(
        "Writing & verifying BMP",
        0.80,
        format!("Writing {width}×{height} {bpp}-bit BMP"),
    );

    for (row_idx, y) in (0..h).rev().enumerate() {
        row_buf.fill(0);
        let src = &mask[y * w..(y + 1) * w];
        match bit_depth {
            BitDepth::Bpp1 => {
                for (x, &m) in src.iter().enumerate() {
                    let is_white = if fg_is_white { m != 0 } else { m == 0 };
                    if is_white {
                        row_buf[x >> 3] |= 0x80 >> (x & 7);
                    }
                }
            }
            BitDepth::Bpp8 => {
                let fg_val = if fg_is_white { 255u8 } else { 0u8 };
                let bg_val = if fg_is_white { 0u8 } else { 255u8 };
                for (x, &m) in src.iter().enumerate() {
                    row_buf[x] = if m != 0 { fg_val } else { bg_val };
                }
            }
            BitDepth::Bpp24 => {
                let fg_val = if fg_is_white { 255u8 } else { 0u8 };
                let bg_val = if fg_is_white { 0u8 } else { 255u8 };
                for (x, &m) in src.iter().enumerate() {
                    let v = if m != 0 { fg_val } else { bg_val };
                    let p = x * 3;
                    row_buf[p] = v;
                    row_buf[p + 1] = v;
                    row_buf[p + 2] = v;
                }
            }
        }
        out.write_all(&row_buf).map_err(|e| e.to_string())?;
        let written = row_idx + 1;
        if written % row_step == 0 || written == h {
            let frac = 0.80 + 0.14 * (written as f32 / h.max(1) as f32);
            emitter.emit("Writing & verifying BMP", frac, format!("{written}/{h} rows"));
        }
    }

    out.flush().map_err(|e| e.to_string())?;
    drop(out);

    emitter.emit("Writing & verifying BMP", 0.945, "Verifying BMP header & binary pixels");

    // Read-back verification of BMP signature, dimensions, bit depth, compression, file size,
    // and every single pixel on disk (strictly 0 and 255, zero intermediate gray values).
    let (gray_pixels, unique_values) =
        verify_bmp_binary_on_disk(path, width, height, bit_depth, file_size)?;
    if gray_pixels > 0 {
        return Err(format!(
            "BMP read-back check failed: detected {gray_pixels} intermediate gray pixel(s)."
        ));
    }

    emitter.emit(
        "Writing & verifying BMP",
        0.96,
        format!("Verified {} • 0 gray px", format_bytes(file_size)),
    );

    Ok((file_size, gray_pixels, unique_values))
}

fn verify_bmp_binary_on_disk(
    path: &Path,
    expected_w: u32,
    expected_h: u32,
    bit_depth: BitDepth,
    expected_file_size: u64,
) -> Result<(usize, Vec<u8>), String> {
    let meta_len = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if meta_len != expected_file_size {
        return Err(format!(
            "BMP size check failed: wrote {meta_len} bytes, expected {expected_file_size}."
        ));
    }
    let rf = File::open(path).map_err(|e| e.to_string())?;
    let mut reader = BufReader::with_capacity(512 * 1024, rf);

    let mut hdr = [0u8; 54];
    reader.read_exact(&mut hdr).map_err(|e| e.to_string())?;
    let pixel_offset = u32::from_le_bytes(hdr[10..14].try_into().unwrap()) as u64;
    let rb_w = i32::from_le_bytes(hdr[18..22].try_into().unwrap()) as u32;
    let rb_h = i32::from_le_bytes(hdr[22..26].try_into().unwrap()) as u32;
    let rb_bpp = u16::from_le_bytes(hdr[28..30].try_into().unwrap());
    let rb_comp = u32::from_le_bytes(hdr[30..34].try_into().unwrap());
    if &hdr[0..2] != b"BM"
        || rb_w != expected_w
        || rb_h != expected_h
        || rb_bpp != bit_depth.bits()
        || rb_comp != 0
    {
        return Err("BMP header read-back check failed.".to_string());
    }

    // Verify 1-bit palette entries are pure black (0,0,0) and pure white (255,255,255).
    if bit_depth == BitDepth::Bpp1 {
        let mut pal = [0u8; 8];
        reader.read_exact(&mut pal).map_err(|e| e.to_string())?;
        if pal[0..3] != [0, 0, 0] || pal[4..7] != [255, 255, 255] {
            return Err("1-bit BMP palette is not strictly black/white.".to_string());
        }
    }

    reader.seek(SeekFrom::Start(pixel_offset)).map_err(|e| e.to_string())?;

    let w = expected_w as usize;
    let h = expected_h as usize;
    let row_bytes = match bit_depth {
        BitDepth::Bpp1 => ((w + 31) / 32) * 4,
        BitDepth::Bpp8 => ((w + 3) / 4) * 4,
        BitDepth::Bpp24 => ((w * 3 + 3) / 4) * 4,
    };
    let mut row = vec![0u8; row_bytes];
    let mut seen_0 = false;
    let mut seen_255 = false;
    let mut gray_count = 0usize;

    for _ in 0..h {
        reader.read_exact(&mut row).map_err(|e| e.to_string())?;
        match bit_depth {
            BitDepth::Bpp1 => {
                let full_bytes = w / 8;
                for &b in &row[..full_bytes] {
                    if b != 0x00 {
                        seen_255 = true;
                    }
                    if b != 0xFF {
                        seen_0 = true;
                    }
                }
                let rem = w % 8;
                if rem > 0 {
                    let b = row[full_bytes];
                    let valid_mask = !((1u8 << (8 - rem)) - 1);
                    let masked = b & valid_mask;
                    if masked != 0 {
                        seen_255 = true;
                    }
                    if masked != valid_mask {
                        seen_0 = true;
                    }
                }
            }
            BitDepth::Bpp8 => {
                for &v in &row[..w] {
                    if v == 0 {
                        seen_0 = true;
                    } else if v == 255 {
                        seen_255 = true;
                    } else {
                        gray_count += 1;
                    }
                }
            }
            BitDepth::Bpp24 => {
                for px in row[..w * 3].chunks_exact(3) {
                    let (b, g, r) = (px[0], px[1], px[2]);
                    if b == 0 && g == 0 && r == 0 {
                        seen_0 = true;
                    } else if b == 255 && g == 255 && r == 255 {
                        seen_255 = true;
                    } else {
                        gray_count += 1;
                    }
                }
            }
        }
    }

    let mut uniq = Vec::with_capacity(2);
    if seen_0 {
        uniq.push(0);
    }
    if seen_255 {
        uniq.push(255);
    }
    Ok((gray_count, uniq))
}

fn make_preview(mask: &[u8], w: usize, h: usize, invert_polarity: bool, max_side: usize) -> PreviewBitmap {
    let scale = (w.max(h) as f64 / max_side as f64).max(1.0);
    let pw = ((w as f64 / scale).round() as usize).clamp(1, max_side);
    let ph = ((h as f64 / scale).round() as usize).clamp(1, max_side);
    let mut rgba = vec![0u8; pw * ph * 4];
    let fg_white = !invert_polarity;

    for py in 0..ph {
        let sy = ((py as f64 + 0.5) * (h as f64 / ph as f64)).floor().min((h - 1) as f64) as usize;
        for px in 0..pw {
            let sx = ((px as f64 + 0.5) * (w as f64 / pw as f64)).floor().min((w - 1) as f64) as usize;
            let m = mask[sy * w + sx] != 0;
            let v = if m == fg_white { 255u8 } else { 0u8 };
            let i = (py * pw + px) * 4;
            rgba[i] = v;
            rgba[i + 1] = v;
            rgba[i + 2] = v;
            rgba[i + 3] = 255;
        }
    }
    PreviewBitmap { width: pw, height: ph, rgba }
}

pub fn convert_dxf_to_bmp(
    dxf_path: &Path,
    bmp_path: &Path,
    opts: &ConvertOptions,
) -> Result<ConversionSummary, String> {
    convert_dxf_to_bmp_with_progress(dxf_path, bmp_path, opts, |_| {})
}

pub fn convert_dxf_to_bmp_with_progress<F>(
    dxf_path: &Path,
    bmp_path: &Path,
    opts: &ConvertOptions,
    on_progress: F,
) -> Result<ConversionSummary, String>
where
    F: FnMut(ConversionProgress),
{
    if opts.cad_units_per_pixel <= 0.0 || !opts.cad_units_per_pixel.is_finite() {
        return Err("Pixel size must be a positive finite number.".to_string());
    }
    let t0 = Instant::now();
    let mut emitter = ProgressEmitter::new(on_progress);
    let cad = parse_dxf_with_progress(dxf_path, &mut emitter)?;
    let polys_used = if opts.include_general_polygons { cad.polygons.len() } else { 0 };
    if cad.rects.is_empty() && polys_used == 0 {
        return Err("No closed LWPOLYLINE or POLYLINE geometries found in DXF.".to_string());
    }

    // Bounding box in WCS
    let (mut min_x, mut min_y) = (f64::INFINITY, f64::INFINITY);
    let (mut max_x, mut max_y) = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    for r in &cad.rects {
        min_x = min_x.min(r[0]);
        min_y = min_y.min(r[1]);
        max_x = max_x.max(r[2]);
        max_y = max_y.max(r[3]);
    }
    if opts.include_general_polygons {
        for poly in &cad.polygons {
            for &[x, y] in poly {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }

    let px = opts.cad_units_per_pixel;
    let margin_cad = (opts.margin_px as f64) * px;
    let (width, height, ox, oy) = match opts.fixed_canvas {
        Some((fw, fh)) => {
            if fw == 0 || fh == 0 {
                return Err("Canvas width and height must be positive.".to_string());
            }
            let cx = 0.5 * (min_x + max_x);
            let cy = 0.5 * (min_y + max_y);
            (fw, fh, cx - 0.5 * (fw as f64) * px, cy - 0.5 * (fh as f64) * px)
        }
        None => {
            let w_px = ((max_x - min_x) / px - 1e-9).ceil().max(1.0) as u32 + 2 * opts.margin_px;
            let h_px = ((max_y - min_y) / px - 1e-9).ceil().max(1.0) as u32 + 2 * opts.margin_px;
            (w_px, h_px, min_x - margin_cad, min_y - margin_cad)
        }
    };

    let total_pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| "Output bitmap dimensions overflow memory.".to_string())?;
    if total_pixels > 400_000_000 {
        return Err(format!(
            "Output canvas ({width}x{height} = {total_pixels} px) exceeds 400M pixel safety cap; increase pixel size."
        ));
    }

    let mut mask = vec![0u8; total_pixels];
    let w_usize = width as usize;
    let h_usize = height as usize;
    let mut subpixel_lost = 0usize;
    let mut clipped_count = 0usize;

    let total_geom = cad.rects.len() + polys_used;
    emitter.emit(
        "Rasterizing geometry",
        0.55,
        format!("{} rects, {polys_used} polys • {width}×{height} px", cad.rects.len()),
    );

    // Direct center-anchored integer-box fill (zero cumulative rounding error).
    for (idx, r) in cad.rects.iter().enumerate() {
        let w_cad = r[2] - r[0];
        let h_cad = r[3] - r[1];
        let rw = (w_cad / px + 0.5).floor() as i64;
        let rh = (h_cad / px + 0.5).floor() as i64;
        if rw <= 0 || rh <= 0 {
            subpixel_lost += 1;
        } else {
            let cx_px = (0.5 * (r[0] + r[2]) - ox) / px;
            let cy_row = (h_usize as f64) - (0.5 * (r[1] + r[3]) - oy) / px;
            let c0 = (cx_px - 0.5 * (rw as f64) + 0.5).floor() as i64;
            let r0 = (cy_row - 0.5 * (rh as f64) + 0.5).floor() as i64;
            let c1 = c0 + rw;
            let r1 = r0 + rh;

            if c1 <= 0 || c0 >= width as i64 || r1 <= 0 || r0 >= height as i64 {
                clipped_count += 1;
            } else {
                if c0 < 0 || c1 > width as i64 || r0 < 0 || r1 > height as i64 {
                    clipped_count += 1;
                }

                let cs = c0.max(0) as usize;
                let ce = c1.min(width as i64) as usize;
                let rs = r0.max(0) as usize;
                let re = r1.min(height as i64) as usize;
                for row in rs..re {
                    let off = row * w_usize;
                    mask[off + cs..off + ce].fill(1);
                }
            }
        }

        let done = idx + 1;
        if done % 25_000 == 0 || done == cad.rects.len() {
            let frac = 0.55 + 0.25 * (done as f32 / total_geom.max(1) as f32);
            emitter.emit(
                "Rasterizing geometry",
                frac,
                format!("{done}/{} rects • {width}×{height} px", cad.rects.len()),
            );
        }
    }

    if opts.include_general_polygons && !cad.polygons.is_empty() {
        let poly_total = cad.polygons.len();
        let poly_step = (poly_total / 16).max(1).min(1000);
        for (p_idx, poly) in cad.polygons.iter().enumerate() {
            rasterize_polygon_scanline(&mut mask, w_usize, h_usize, poly, ox, oy, px);
            let p_done = p_idx + 1;
            if p_done % poly_step == 0 || p_done == poly_total {
                let done = cad.rects.len() + p_done;
                let frac = 0.55 + 0.25 * (done as f32 / total_geom.max(1) as f32);
                emitter.emit(
                    "Rasterizing geometry",
                    frac,
                    format!("{p_done}/{poly_total} polygons • {width}×{height} px"),
                );
            }
        }
    }

    let (file_size_bytes, gray_pixel_count, unique_values) = write_bmp_with_progress(
        bmp_path,
        &mask,
        width,
        height,
        opts.bit_depth,
        opts.invert_polarity,
        &mut emitter,
    )?;

    emitter.emit("Generating preview", 0.96, format!("Building {width}×{height} preview"));
    let preview = make_preview(&mask, w_usize, h_usize, opts.invert_polarity, 480);
    let inspect = InspectBitmap::from_mask(&mask, width, height, opts.invert_polarity);
    emitter.emit(
        "Generating preview",
        1.0,
        format!("{width}×{height} px • {}", format_bytes(file_size_bytes)),
    );

    Ok(ConversionSummary {
        width,
        height,
        bit_depth: opts.bit_depth,
        file_size_bytes,
        rect_count: cad.rects.len(),
        polygon_count: polys_used,
        unsupported_count: cad.unsupported_count,
        subpixel_lost,
        clipped_count,
        gray_pixel_count,
        unique_values,
        elapsed_secs: t0.elapsed().as_secs_f64(),
        preview,
        inspect,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("dxf2bmp_test_{}_{}", std::process::id(), name))
    }

    fn write_sample_dxf(path: &Path) {
        // Two 4x4 squares + one closed triangle polygon
        let dxf = "\
  0\r\nSECTION\r\n  2\r\nENTITIES\r\n\
  0\r\nLWPOLYLINE\r\n  8\r\n0\r\n 90\r\n4\r\n 70\r\n1\r\n\
 10\r\n0.0\r\n 20\r\n0.0\r\n 10\r\n4.0\r\n 20\r\n0.0\r\n\
 10\r\n4.0\r\n 20\r\n4.0\r\n 10\r\n0.0\r\n 20\r\n4.0\r\n\
  0\r\nLWPOLYLINE\r\n  8\r\n0\r\n 90\r\n4\r\n 70\r\n1\r\n\
 10\r\n10.0\r\n 20\r\n0.0\r\n 10\r\n14.0\r\n 20\r\n0.0\r\n\
 10\r\n14.0\r\n 20\r\n4.0\r\n 10\r\n10.0\r\n 20\r\n4.0\r\n\
  0\r\nENDSEC\r\n  0\r\nEOF\r\n";
        std::fs::write(path, dxf).unwrap();
    }

    #[test]
    fn converts_all_bit_depths_and_polarity_exact() {
        let dxf = temp_path("squares.dxf");
        write_sample_dxf(&dxf);

        for bpp in [BitDepth::Bpp1, BitDepth::Bpp8, BitDepth::Bpp24] {
            for invert in [false, true] {
                let bmp = temp_path(&format!("out_{}_{}.bmp", bpp.bits(), invert));
                let opts = ConvertOptions {
                    invert_polarity: invert,
                    bit_depth: bpp,
                    cad_units_per_pixel: 1.0,
                    margin_px: 2,
                    fixed_canvas: None,
                    include_general_polygons: true,
                };
                let sum = convert_dxf_to_bmp(&dxf, &bmp, &opts).unwrap();
                assert_eq!(sum.width, 18);
                assert_eq!(sum.height, 8);
                assert_eq!(sum.rect_count, 2);
                assert_eq!(sum.gray_pixel_count, 0);
                assert_eq!(sum.unique_values, vec![0, 255]);
                // InspectBitmap matches exact saved polarity and focuses on the first square (2, 2).
                let exp_fg = if invert { 0u8 } else { 255u8 };
                let exp_bg = if invert { 255u8 } else { 0u8 };
                assert_eq!(sum.inspect.focus_xy, (2, 2));
                assert_eq!(sum.inspect.pixel_value(2, 2), exp_fg);
                assert_eq!(sum.inspect.pixel_value(0, 0), exp_bg);

                // For 8-bit, verify exact pixel values in the file body (bottom-up, stride 20).
                if bpp == BitDepth::Bpp8 {
                    let bytes = std::fs::read(&bmp).unwrap();
                    let data = &bytes[1078..];
                    let fg = if invert { 0u8 } else { 255u8 };
                    let bg = if invert { 255u8 } else { 0u8 };
                    // Verify strictly 2 values and exact 2 * 16 = 32 foreground pixels.
                    let mut fg_cnt = 0usize;
                    for y in 0..8 {
                        for x in 0..18 {
                            let v = data[y * 20 + x];
                            assert!(v == fg || v == bg);
                            if v == fg {
                                fg_cnt += 1;
                            }
                        }
                    }
                    assert_eq!(fg_cnt, 32);
                }
                let _ = std::fs::remove_file(&bmp);
            }
        }
        let _ = std::fs::remove_file(&dxf);
    }

    #[test]
    fn expands_insert_blocks_with_rotation_and_minsert() {
        let dxf = temp_path("blocks.dxf");
        let content = "\
  0\r\nSECTION\r\n  2\r\nBLOCKS\r\n\
  0\r\nBLOCK\r\n  2\r\nSQ\r\n 10\r\n0.0\r\n 20\r\n0.0\r\n\
  0\r\nLWPOLYLINE\r\n 90\r\n4\r\n 70\r\n1\r\n\
 10\r\n0.0\r\n 20\r\n0.0\r\n 10\r\n3.0\r\n 20\r\n0.0\r\n\
 10\r\n3.0\r\n 20\r\n3.0\r\n 10\r\n0.0\r\n 20\r\n3.0\r\n\
  0\r\nENDBLK\r\n  0\r\nENDSEC\r\n\
  0\r\nSECTION\r\n  2\r\nENTITIES\r\n\
  0\r\nINSERT\r\n  2\r\nSQ\r\n 10\r\n0.0\r\n 20\r\n0.0\r\n 70\r\n3\r\n 71\r\n2\r\n 44\r\n6.0\r\n 45\r\n6.0\r\n\
  0\r\nENDSEC\r\n  0\r\nEOF\r\n";
        std::fs::write(&dxf, content).unwrap();
        let bmp = temp_path("blocks.bmp");
        let sum = convert_dxf_to_bmp(&dxf, &bmp, &ConvertOptions::default()).unwrap();
        assert_eq!(sum.rect_count, 6);
        let _ = std::fs::remove_file(&dxf);
        let _ = std::fs::remove_file(&bmp);
    }
}
