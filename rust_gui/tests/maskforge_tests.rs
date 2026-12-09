use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use maskforge::dxf_bmp::*;

static NEXT_ID: AtomicUsize = AtomicUsize::new(1);

struct TempFile {
    path: PathBuf,
}

impl TempFile {
    fn new(name: &str) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "maskforge_integ_{}_{}_{}",
            std::process::id(),
            id,
            name
        ));
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

struct ParsedBmp {
    width: u32,
    height: u32,
    bpp: u16,
    /// Top-down rows of RGB pixels; each channel must be 0 or 255.
    pixels: Vec<Vec<[u8; 3]>>,
}

fn read_and_verify_bmp(path: &Path, expected_bpp: u16) -> ParsedBmp {
    let bytes = fs::read(path).expect("failed to read BMP");
    assert!(bytes.len() >= 54, "BMP too short");
    assert_eq!(&bytes[0..2], b"BM", "missing BM signature");

    let file_size = u32::from_le_bytes(bytes[2..6].try_into().unwrap()) as usize;
    assert_eq!(file_size, bytes.len(), "header file size mismatch");

    let pixel_offset = u32::from_le_bytes(bytes[10..14].try_into().unwrap()) as usize;
    let dib_size = u32::from_le_bytes(bytes[14..18].try_into().unwrap());
    assert_eq!(dib_size, 40, "expected BITMAPINFOHEADER");

    let width_i32 = i32::from_le_bytes(bytes[18..22].try_into().unwrap());
    let height_i32 = i32::from_le_bytes(bytes[22..26].try_into().unwrap());
    assert!(width_i32 > 0 && height_i32 > 0, "expected bottom-up positive dimensions");
    let width = width_i32 as u32;
    let height = height_i32 as u32;

    let planes = u16::from_le_bytes(bytes[26..28].try_into().unwrap());
    let bpp = u16::from_le_bytes(bytes[28..30].try_into().unwrap());
    let compression = u32::from_le_bytes(bytes[30..34].try_into().unwrap());
    let image_size = u32::from_le_bytes(bytes[34..38].try_into().unwrap()) as usize;
    let clr_used = u32::from_le_bytes(bytes[46..50].try_into().unwrap());

    assert_eq!(planes, 1);
    assert_eq!(bpp, expected_bpp);
    assert_eq!(compression, 0, "must be uncompressed BI_RGB");

    let (expected_clr, expected_row_bytes) = match bpp {
        1 => (2, ((width as usize + 31) / 32) * 4),
        8 => (256, ((width as usize + 3) / 4) * 4),
        24 => (0, ((width as usize * 3 + 3) / 4) * 4),
        other => panic!("unexpected bpp {other}"),
    };
    assert_eq!(clr_used, expected_clr);
    assert_eq!(pixel_offset, 14 + 40 + expected_clr as usize * 4);
    assert_eq!(image_size, expected_row_bytes * height as usize);
    assert_eq!(file_size, pixel_offset + image_size);

    let data = &bytes[pixel_offset..];
    let mut pixels = vec![vec![[0u8; 3]; width as usize]; height as usize];

    for bottom_y in 0..height as usize {
        let top_y = height as usize - 1 - bottom_y;
        let row = &data[bottom_y * expected_row_bytes..(bottom_y + 1) * expected_row_bytes];
        for x in 0..width as usize {
            let rgb = match bpp {
                1 => {
                    let bit = (row[x >> 3] >> (7 - (x & 7))) & 1;
                    let pal_off = 54 + (bit as usize) * 4;
                    let b = bytes[pal_off];
                    let g = bytes[pal_off + 1];
                    let r = bytes[pal_off + 2];
                    assert!(
                        (r == 0 && g == 0 && b == 0) || (r == 255 && g == 255 && b == 255),
                        "1-bit palette color not strictly binary: ({r},{g},{b})"
                    );
                    [r, g, b]
                }
                8 => {
                    let idx = row[x];
                    assert!(
                        idx == 0 || idx == 255,
                        "8-bit pixel has intermediate grayscale value {idx} at ({x}, {top_y})"
                    );
                    [idx, idx, idx]
                }
                24 => {
                    let p = x * 3;
                    let b = row[p];
                    let g = row[p + 1];
                    let r = row[p + 2];
                    assert!(
                        (r == 0 && g == 0 && b == 0) || (r == 255 && g == 255 && b == 255),
                        "24-bit pixel not strictly binary: ({r},{g},{b}) at ({x}, {top_y})"
                    );
                    [r, g, b]
                }
                _ => unreachable!(),
            };
            pixels[top_y][x] = rgb;
        }
    }

    ParsedBmp { width, height, bpp, pixels }
}

fn write_asymmetric_dxf(path: &Path) {
    // 3x3 square at (0,0)..(3,3) and 2x3 rect at (7,5)..(9,8).
    // With px=1.0 and margin=2: width = 9 + 4 = 13 (tests row padding!), height = 8 + 4 = 12.
    let dxf = "\
  0\r\nSECTION\r\n  2\r\nENTITIES\r\n\
  0\r\nLWPOLYLINE\r\n  8\r\n0\r\n 90\r\n4\r\n 70\r\n1\r\n\
 10\r\n0.0\r\n 20\r\n0.0\r\n 10\r\n3.0\r\n 20\r\n0.0\r\n\
 10\r\n3.0\r\n 20\r\n3.0\r\n 10\r\n0.0\r\n 20\r\n3.0\r\n\
  0\r\nLWPOLYLINE\r\n  8\r\n0\r\n 90\r\n4\r\n 70\r\n1\r\n\
 10\r\n7.0\r\n 20\r\n5.0\r\n 10\r\n9.0\r\n 20\r\n5.0\r\n\
 10\r\n9.0\r\n 20\r\n8.0\r\n 10\r\n7.0\r\n 20\r\n8.0\r\n\
  0\r\nENDSEC\r\n  0\r\nEOF\r\n";
    fs::write(path, dxf).unwrap();
}

#[test]
fn progress_callback_monotonic_and_complete() {
    let dxf = TempFile::new("progress_blocks.dxf");
    let bmp = TempFile::new("progress_blocks.bmp");
    let content = "\
  0\r\nSECTION\r\n  2\r\nBLOCKS\r\n\
  0\r\nBLOCK\r\n  2\r\nUNIT\r\n 10\r\n0.0\r\n 20\r\n0.0\r\n\
  0\r\nLWPOLYLINE\r\n 90\r\n4\r\n 70\r\n1\r\n\
 10\r\n0.0\r\n 20\r\n0.0\r\n 10\r\n2.0\r\n 20\r\n0.0\r\n\
 10\r\n2.0\r\n 20\r\n2.0\r\n 10\r\n0.0\r\n 20\r\n2.0\r\n\
  0\r\nENDBLK\r\n  0\r\nENDSEC\r\n\
  0\r\nSECTION\r\n  2\r\nENTITIES\r\n\
  0\r\nINSERT\r\n  2\r\nUNIT\r\n 10\r\n0.0\r\n 20\r\n0.0\r\n 70\r\n2\r\n 71\r\n2\r\n 44\r\n4.0\r\n 45\r\n4.0\r\n\
  0\r\nENDSEC\r\n  0\r\nEOF\r\n";
    fs::write(dxf.path(), content).unwrap();

    let mut events = Vec::new();
    let summary = convert_dxf_to_bmp_with_progress(
        dxf.path(),
        bmp.path(),
        &ConvertOptions::default(),
        |p| events.push(p),
    )
    .expect("conversion with progress should succeed");
    assert_eq!(summary.rect_count, 4);
    assert!(!events.is_empty());

    let mut prev = 0.0f32;
    let mut stages = HashSet::new();
    for ev in &events {
        assert!((0.0..=1.0).contains(&ev.fraction), "out of range fraction: {}", ev.fraction);
        assert!(ev.fraction >= prev, "non-monotonic fraction: {} < {}", ev.fraction, prev);
        assert!(!ev.detail.is_empty(), "empty detail at stage {}", ev.stage);
        prev = ev.fraction;
        stages.insert(ev.stage);
    }
    assert!((events.last().unwrap().fraction - 1.0).abs() < 1e-6);

    for expected in [
        "Scanning DXF",
        "Parsing entities",
        "Expanding blocks",
        "Rasterizing geometry",
        "Writing & verifying BMP",
        "Generating preview",
    ] {
        assert!(stages.contains(expected), "missing stage '{expected}'");
    }

    // Also verify intra-stage emissions on >40k entities / >25k rects.
    let big_dxf = TempFile::new("progress_many.dxf");
    let big_bmp = TempFile::new("progress_many.bmp");
    let mut s = String::from("  0\r\nSECTION\r\n  2\r\nENTITIES\r\n");
    for i in 0..42_000 {
        let x0 = (i % 200) * 3;
        let y0 = (i / 200) * 3;
        s.push_str(&format!(
            "  0\r\nLWPOLYLINE\r\n 90\r\n4\r\n 70\r\n1\r\n\
             10\r\n{x0}\r\n 20\r\n{y0}\r\n\
             10\r\n{}\r\n 20\r\n{y0}\r\n\
             10\r\n{}\r\n 20\r\n{}\r\n\
             10\r\n{x0}\r\n 20\r\n{}\r\n",
            x0 + 2,
            x0 + 2,
            y0 + 2,
            y0 + 2
        ));
    }
    s.push_str("  0\r\nENDSEC\r\n  0\r\nEOF\r\n");
    fs::write(big_dxf.path(), s).unwrap();

    let mut big_events = Vec::new();
    let big_sum = convert_dxf_to_bmp_with_progress(
        big_dxf.path(),
        big_bmp.path(),
        &ConvertOptions::default(),
        |p| big_events.push(p),
    )
    .unwrap();
    assert_eq!(big_sum.rect_count, 42_000);
    let parse_count = big_events.iter().filter(|e| e.stage == "Parsing entities").count();
    let rast_count = big_events.iter().filter(|e| e.stage == "Rasterizing geometry").count();
    assert!(parse_count >= 2, "expected intra-stage Parsing entities updates, got {parse_count}");
    assert!(rast_count >= 2, "expected intra-stage Rasterizing geometry updates, got {rast_count}");
}

#[test]
fn bmp_headers_strict_binary_and_orientation_1_8_24bit() {
    let dxf = TempFile::new("asym.dxf");
    write_asymmetric_dxf(dxf.path());

    for bpp in [BitDepth::Bpp1, BitDepth::Bpp8, BitDepth::Bpp24] {
        let bmp = TempFile::new(&format!("asym_{}.bmp", bpp.bits()));
        let opts = ConvertOptions {
            invert_polarity: false,
            bit_depth: bpp,
            cad_units_per_pixel: 1.0,
            margin_px: 2,
            fixed_canvas: None,
            include_general_polygons: true,
        };
        let sum = convert_dxf_to_bmp(dxf.path(), bmp.path(), &opts).unwrap();
        assert_eq!(sum.width, 13);
        assert_eq!(sum.height, 12);
        assert_eq!(sum.rect_count, 2);

        let parsed = read_and_verify_bmp(bmp.path(), bpp.bits());
        assert_eq!(parsed.width, 13);
        assert_eq!(parsed.height, 12);
        assert_eq!(parsed.bpp, bpp.bits());

        let fg_count: usize = parsed
            .pixels
            .iter()
            .flatten()
            .filter(|&&rgb| rgb == [255, 255, 255])
            .count();
        // 3*3 + 2*3 = 15 foreground pixels
        assert_eq!(fg_count, 15, "wrong foreground pixel count for {}-bit", bpp.bits());

        // CAD y in [5..8] maps near top rows (row index 2..5 in top-down image of height 12 with margin 2).
        // CAD y in [0..3] maps near bottom rows (row index 7..10 in top-down image).
        assert_eq!(parsed.pixels[3][9], [255, 255, 255]); // upper-right rect interior
        assert_eq!(parsed.pixels[8][3], [255, 255, 255]); // lower-left square interior
        assert_eq!(parsed.pixels[0][0], [0, 0, 0]); // margin corner
        assert_eq!(parsed.pixels[11][12], [0, 0, 0]); // margin corner
    }
}

#[test]
fn polarity_inversion_inverts_every_pixel() {
    let dxf = TempFile::new("pol.dxf");
    write_asymmetric_dxf(dxf.path());

    for bpp in [BitDepth::Bpp1, BitDepth::Bpp8, BitDepth::Bpp24] {
        let bmp_norm = TempFile::new(&format!("pol_norm_{}.bmp", bpp.bits()));
        let bmp_inv = TempFile::new(&format!("pol_inv_{}.bmp", bpp.bits()));

        let opts_norm = ConvertOptions {
            invert_polarity: false,
            bit_depth: bpp,
            cad_units_per_pixel: 1.0,
            margin_px: 2,
            ..ConvertOptions::default()
        };
        let opts_inv = ConvertOptions { invert_polarity: true, ..opts_norm.clone() };

        convert_dxf_to_bmp(dxf.path(), bmp_norm.path(), &opts_norm).unwrap();
        convert_dxf_to_bmp(dxf.path(), bmp_inv.path(), &opts_inv).unwrap();

        let p_norm = read_and_verify_bmp(bmp_norm.path(), bpp.bits());
        let p_inv = read_and_verify_bmp(bmp_inv.path(), bpp.bits());
        assert_eq!(p_norm.width, p_inv.width);
        assert_eq!(p_norm.height, p_inv.height);

        for y in 0..p_norm.height as usize {
            for x in 0..p_norm.width as usize {
                let a = p_norm.pixels[y][x];
                let b = p_inv.pixels[y][x];
                assert_eq!(
                    [255 - a[0], 255 - a[1], 255 - a[2]],
                    b,
                    "pixel ({x},{y}) not inverted for {}-bit",
                    bpp.bits()
                );
            }
        }
    }
}

#[test]
fn error_cases_return_actionable_errors() {
    let out_bmp = TempFile::new("err_out.bmp");

    // 1. Missing DXF
    let missing = TempFile::new("does_not_exist.dxf");
    assert!(convert_dxf_to_bmp(missing.path(), out_bmp.path(), &ConvertOptions::default()).is_err());

    // 2. Binary DXF rejection
    let bin_dxf = TempFile::new("binary.dxf");
    fs::write(bin_dxf.path(), b"AutoCAD Binary DXF\r\n\x1a\0\0\0").unwrap();
    let err = convert_dxf_to_bmp(bin_dxf.path(), out_bmp.path(), &ConvertOptions::default())
        .unwrap_err();
    assert!(err.contains("Binary DXF"), "unexpected error: {err}");

    // 3. Empty / no ENTITIES section
    let no_sec = TempFile::new("no_entities.dxf");
    fs::write(no_sec.path(), "  0\r\nEOF\r\n").unwrap();
    assert!(convert_dxf_to_bmp(no_sec.path(), out_bmp.path(), &ConvertOptions::default()).is_err());

    // 4. ENTITIES section with only open polyline (no closed geometry)
    let open_only = TempFile::new("open_only.dxf");
    fs::write(
        open_only.path(),
        "  0\r\nSECTION\r\n  2\r\nENTITIES\r\n\
         0\r\nLWPOLYLINE\r\n 90\r\n2\r\n 70\r\n0\r\n\
         10\r\n0.0\r\n 20\r\n0.0\r\n 10\r\n5.0\r\n 20\r\n5.0\r\n\
         0\r\nENDSEC\r\n  0\r\nEOF\r\n",
    )
    .unwrap();
    let err = convert_dxf_to_bmp(open_only.path(), out_bmp.path(), &ConvertOptions::default())
        .unwrap_err();
    assert!(err.contains("No closed"), "unexpected error: {err}");

    // 5. Invalid pixel_size (<= 0 or non-finite) & invalid fixed_canvas
    let valid_dxf = TempFile::new("valid_for_opts.dxf");
    write_asymmetric_dxf(valid_dxf.path());
    for bad_px in [0.0, -0.5, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let opts = ConvertOptions { cad_units_per_pixel: bad_px, ..ConvertOptions::default() };
        assert!(
            convert_dxf_to_bmp(valid_dxf.path(), out_bmp.path(), &opts).is_err(),
            "expected error for cad_units_per_pixel={bad_px}"
        );
    }
    for bad_canvas in [(0, 10), (10, 0)] {
        let opts = ConvertOptions { fixed_canvas: Some(bad_canvas), ..ConvertOptions::default() };
        assert!(convert_dxf_to_bmp(valid_dxf.path(), out_bmp.path(), &opts).is_err());
    }

    // 6. Invalid output directory (parent path is an existing regular file)
    let blocker = TempFile::new("file_not_dir");
    fs::write(blocker.path(), b"blocker").unwrap();
    let bad_out = blocker.path().join("child.bmp");
    assert!(convert_dxf_to_bmp(valid_dxf.path(), &bad_out, &ConvertOptions::default()).is_err());
}

#[test]
fn minsert_grid_and_polygon_scanline_fidelity() {
    // Part A: MINSERT 2x3 grid of a 2x2 square in a block with base (1,1), scaled 2x -> 4x4 squares.
    let minsert_dxf = TempFile::new("minsert_grid.dxf");
    let minsert_bmp = TempFile::new("minsert_grid.bmp");
    let dxf_content = "\
  0\r\nSECTION\r\n  2\r\nBLOCKS\r\n\
  0\r\nBLOCK\r\n  2\r\nPAD\r\n 10\r\n1.0\r\n 20\r\n1.0\r\n\
  0\r\nLWPOLYLINE\r\n 90\r\n4\r\n 70\r\n1\r\n\
 10\r\n1.0\r\n 20\r\n1.0\r\n 10\r\n3.0\r\n 20\r\n1.0\r\n\
 10\r\n3.0\r\n 20\r\n3.0\r\n 10\r\n1.0\r\n 20\r\n3.0\r\n\
  0\r\nENDBLK\r\n  0\r\nENDSEC\r\n\
  0\r\nSECTION\r\n  2\r\nENTITIES\r\n\
  0\r\nINSERT\r\n  2\r\nPAD\r\n 10\r\n0.0\r\n 20\r\n0.0\r\n\
 41\r\n2.0\r\n 42\r\n2.0\r\n 70\r\n3\r\n 71\r\n2\r\n 44\r\n6.0\r\n 45\r\n6.0\r\n\
  0\r\nENDSEC\r\n  0\r\nEOF\r\n";
    fs::write(minsert_dxf.path(), dxf_content).unwrap();

    let opts = ConvertOptions {
        bit_depth: BitDepth::Bpp8,
        cad_units_per_pixel: 1.0,
        margin_px: 1,
        ..ConvertOptions::default()
    };
    let sum = convert_dxf_to_bmp(minsert_dxf.path(), minsert_bmp.path(), &opts).unwrap();
    assert_eq!(sum.rect_count, 6);
    assert_eq!(sum.width, 18); // cols: 0..4, 6..10, 12..16 -> 16 + 2 margin = 18
    assert_eq!(sum.height, 12); // rows: 0..4, 6..10 -> 10 + 2 margin = 12
    let parsed = read_and_verify_bmp(minsert_bmp.path(), 8);
    let fg: usize = parsed.pixels.iter().flatten().filter(|&&p| p == [255, 255, 255]).count();
    assert_eq!(fg, 6 * 16, "expected 6 non-overlapping 4x4 squares = 96 fg pixels");

    // Part B: Non-rectangular closed polygon (right triangle (0,0)-(10,0)-(0,10)) + rect.
    let poly_dxf = TempFile::new("poly_tri.dxf");
    let poly_bmp = TempFile::new("poly_tri.bmp");
    let poly_content = "\
  0\r\nSECTION\r\n  2\r\nENTITIES\r\n\
  0\r\nLWPOLYLINE\r\n 90\r\n3\r\n 70\r\n1\r\n\
 10\r\n0.0\r\n 20\r\n0.0\r\n 10\r\n10.0\r\n 20\r\n0.0\r\n 10\r\n0.0\r\n 20\r\n10.0\r\n\
  0\r\nENDSEC\r\n  0\r\nEOF\r\n";
    fs::write(poly_dxf.path(), poly_content).unwrap();

    let poly_opts = ConvertOptions {
        bit_depth: BitDepth::Bpp8,
        cad_units_per_pixel: 1.0,
        margin_px: 2,
        include_general_polygons: true,
        ..ConvertOptions::default()
    };
    let psum = convert_dxf_to_bmp(poly_dxf.path(), poly_bmp.path(), &poly_opts).unwrap();
    assert_eq!(psum.rect_count, 0);
    assert_eq!(psum.polygon_count, 1);

    let pparsed = read_and_verify_bmp(poly_bmp.path(), 8);
    let tri_fg: usize = pparsed.pixels.iter().flatten().filter(|&&p| p == [255, 255, 255]).count();
    // Triangle of base 10, height 10 -> area 50; scanline sample centers yield ~50 pixels.
    assert!((45..=55).contains(&tri_fg), "unexpected triangle area pixel count: {tri_fg}");
    // Verify interior near (1,1) CAD -> near bottom-left inside margin is filled, while upper-right (8,8) CAD is empty.
    assert_eq!(pparsed.pixels[pparsed.height as usize - 4][3], [255, 255, 255]);
    assert_eq!(pparsed.pixels[3][pparsed.width as usize - 4], [0, 0, 0]);

    // Part C: Disabling include_general_polygons omits polygon-only DXFs cleanly.
    let no_poly_opts = ConvertOptions { include_general_polygons: false, ..poly_opts };
    assert!(convert_dxf_to_bmp(poly_dxf.path(), poly_bmp.path(), &no_poly_opts).is_err());
}
