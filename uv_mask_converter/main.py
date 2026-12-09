"""CLI and application entry point for UV Mask Converter (DXF to BMP)."""

from __future__ import annotations

import argparse
import json
from pathlib import Path
import sys
from typing import Any

from uv_mask_converter.bmp_exporter import BMPExportReport, export_bmp
from uv_mask_converter.cad_reader import CADDocument, read_dxf
from uv_mask_converter.config import MachineConfig
from uv_mask_converter.image_analysis import BMPAnalysisReport, analyze_bmp, compare_bmps
from uv_mask_converter.rasterizer import RasterizationResult, rasterize_document


def run_conversion(
    dxf_path: str | Path,
    output_bmp_path: str | Path,
    cfg: MachineConfig,
    save_sidecar_reports: bool = True,
    run_qa: bool = True,
) -> dict[str, Any]:
    """Execute the full DXF -> binary raster -> uncompressed BMP -> QA workflow."""
    cfg.validate()
    doc: CADDocument = read_dxf(dxf_path)
    geom = doc.filter(
        layers=cfg.layers,
        include_general_polygons=cfg.include_general_polygons,
        exclude_colors=cfg.exclude_colors,
    )
    rast: RasterizationResult = rasterize_document(doc, cfg, geom=geom)

    out_path = Path(output_bmp_path)
    export_rep: BMPExportReport = export_bmp(
        rast.intensity_image,
        out_path,
        cfg,
        verify_readback=True,
    )

    qa_rep: BMPAnalysisReport | None = None
    if run_qa:
        fg_is_bright = cfg.active_foreground_value > cfg.active_background_value
        qa_rep = analyze_bmp(
            out_path,
            foreground_is_bright=fg_is_bright,
        )

    result: dict[str, Any] = {
        "cad_summary": doc.summary(),
        "config": cfg.to_dict(),
        "dimensional_report": rast.dimensional_report.to_dict(),
        "rasterization": {
            "overlapping_rect_pixels": rast.overlapping_rect_pixels,
            "overlapping_rect_count": rast.overlapping_rect_count,
            "merged_touching_rect_pairs": rast.merged_touching_rect_pairs,
            "warnings": rast.warnings,
        },
        "bmp_export": export_rep.to_dict(),
        "qa_report": qa_rep.to_dict() if qa_rep is not None else None,
    }

    if save_sidecar_reports:
        stem = out_path.with_suffix("")
        cfg.save_json(Path(f"{stem}_config.json"))
        Path(f"{stem}_report.json").write_text(
            json.dumps(result, indent=2),
            encoding="utf-8",
        )

    return result


def _build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog="uv-mask-converter",
        description="Pixel-accurate AutoCAD DXF to uncompressed BMP converter for UV synthesis.",
    )
    sub = parser.add_subparsers(dest="command")

    # gui
    sub.add_parser("gui", help="Launch the desktop graphical interface.")

    # inspect
    p_insp = sub.add_parser("inspect", help="Inspect entities, layers, units, and extents in a DXF file.")
    p_insp.add_argument("dxf", type=Path, help="Input DXF file.")
    p_insp.add_argument("--parser", choices=["auto", "fast", "ezdxf"], default="auto")

    # convert
    p_conv = sub.add_parser("convert", help="Convert a DXF file into an uncompressed binary BMP mask.")
    p_conv.add_argument("dxf", type=Path, help="Input DXF file.")
    p_conv.add_argument("-o", "--output", type=Path, required=True, help="Output BMP path.")
    p_conv.add_argument("--config", type=Path, help="Base MachineConfig JSON file.")
    p_conv.add_argument("--width", type=int, help="Bitmap width in pixels.")
    p_conv.add_argument("--height", type=int, help="Bitmap height in pixels.")
    p_conv.add_argument("--pixel-size-x", type=float, help="Pixel size in X (um).")
    p_conv.add_argument("--pixel-size-y", type=float, help="Pixel size in Y (um).")
    p_conv.add_argument("--exposure-width", type=float, help="Physical exposure width (overrides pixel-size-x).")
    p_conv.add_argument("--exposure-height", type=float, help="Physical exposure height (overrides pixel-size-y).")
    p_conv.add_argument("--exposure-unit", default="um", help="Unit for --exposure-width/height (default: um).")
    p_conv.add_argument("--magnification", type=float, help="Optical magnification divisor (default: 1.0).")
    p_conv.add_argument("--cad-unit", default=None, help="CAD drawing unit (nm, um, mm, cm, m, in).")
    p_conv.add_argument(
        "--origin-mode",
        choices=["custom", "wcs", "ucs", "bbox_min", "bbox_center"],
        help="Exposure origin placement mode (preserves exact physical scale).",
    )
    p_conv.add_argument("--origin-x", type=float, help="Custom origin X in CAD units.")
    p_conv.add_argument("--origin-y", type=float, help="Custom origin Y in CAD units.")
    p_conv.add_argument("--margin-x", type=float, help="BBox min margin X in CAD units.")
    p_conv.add_argument("--margin-y", type=float, help="BBox min margin Y in CAD units.")
    p_conv.add_argument("--no-ucs-offset", action="store_true", help="Do not add DXF $UCSORG to custom origin.")
    p_conv.add_argument("--bit-depth", type=int, choices=[1, 8, 24], help="BMP bit depth (1, 8, or 24).")
    p_conv.add_argument("--invert", action="store_true", help="Invert foreground/background polarity.")
    p_conv.add_argument("--flip-h", action="store_true", help="Flip output bitmap horizontally.")
    p_conv.add_argument("--flip-v", action="store_true", help="Flip output bitmap vertically.")
    p_conv.add_argument("--rotate", type=int, choices=[0, 90, 180, 270], help="Clockwise rotation in degrees.")
    p_conv.add_argument("--layers", nargs="+", help="Restrict conversion to listed CAD layer names.")
    p_conv.add_argument("--exclude-colors", nargs="+", type=int, help="Exclude DXF ACI color codes (e.g., 139).")
    p_conv.add_argument(
        "--no-general-polygons",
        action="store_true",
        help="Exclude non-axis-rectangular closed polygons (rasterize axis-aligned rects only).",
    )
    p_conv.add_argument("--no-reports", action="store_true", help="Skip writing sidecar config/report JSON files.")

    # analyze
    p_ana = sub.add_parser("analyze", help="Run pixel-level QA diagnostics on an existing BMP.")
    p_ana.add_argument("bmp", type=Path, help="Input BMP path.")
    p_ana.add_argument("--dark-foreground", action="store_true", help="Treat darker pixels as foreground.")
    p_ana.add_argument("--expected-count", type=int, help="Expected foreground component count.")
    p_ana.add_argument("--expected-side", type=int, help="Expected square side length in pixels.")
    p_ana.add_argument("--json", type=Path, help="Write JSON report to this path.")

    # compare
    p_cmp = sub.add_parser("compare", help="Compare an original AutoCAD BMP against a converted BMP.")
    p_cmp.add_argument("original", type=Path, help="Original AutoCAD BMP export.")
    p_cmp.add_argument("converted", type=Path, help="Converted binary BMP.")
    p_cmp.add_argument("--dark-foreground", action="store_true", help="Treat darker pixels as foreground.")
    p_cmp.add_argument("--json", type=Path, help="Write JSON comparison report to this path.")

    return parser


def main(argv: list[str] | None = None) -> int:
    parser = _build_parser()
    args = parser.parse_args(argv)

    if args.command is None or args.command == "gui":
        from uv_mask_converter.gui import launch_gui

        return launch_gui()

    if args.command == "inspect":
        doc = read_dxf(args.dxf, parser=args.parser)
        print(json.dumps(doc.summary(), indent=2))
        return 0

    if args.command == "convert":
        cfg = MachineConfig.load_json(args.config) if args.config else MachineConfig()
        if args.width is not None:
            cfg.image_width = args.width
        if args.height is not None:
            cfg.image_height = args.height
        if args.pixel_size_x is not None:
            cfg.pixel_size_x_um = args.pixel_size_x
            if args.pixel_size_y is None:
                cfg.pixel_size_y_um = args.pixel_size_x
        if args.pixel_size_y is not None:
            cfg.pixel_size_y_um = args.pixel_size_y
        if args.magnification is not None:
            cfg.optical_magnification = args.magnification
        if args.exposure_width is not None or args.exposure_height is not None:
            exp_w = args.exposure_width if args.exposure_width is not None else cfg.exposure_width_um
            exp_h = args.exposure_height if args.exposure_height is not None else cfg.exposure_height_um
            area_cfg = MachineConfig.from_exposure_area(
                image_width=cfg.image_width,
                image_height=cfg.image_height,
                exposure_width=exp_w,
                exposure_height=exp_h,
                exposure_unit=args.exposure_unit,
            )
            cfg.pixel_size_x_um = area_cfg.pixel_size_x_um
            cfg.pixel_size_y_um = area_cfg.pixel_size_y_um
            cfg.optical_magnification = 1.0
        if args.cad_unit is not None:
            cfg.cad_unit = args.cad_unit
        if args.origin_mode is not None:
            cfg.origin_mode = args.origin_mode
        if args.origin_x is not None:
            cfg.origin_x_cad = args.origin_x
        if args.origin_y is not None:
            cfg.origin_y_cad = args.origin_y
        if args.margin_x is not None:
            cfg.bbox_margin_x_cad = args.margin_x
        if args.margin_y is not None:
            cfg.bbox_margin_y_cad = args.margin_y
        if args.no_ucs_offset:
            cfg.use_dxf_ucs_origin = False
        if args.bit_depth is not None:
            cfg.bit_depth = args.bit_depth
        if args.invert:
            cfg.invert_polarity = True
        if args.flip_h:
            cfg.flip_horizontal = True
        if args.flip_v:
            cfg.flip_vertical = True
        if args.rotate is not None:
            cfg.rotation_deg = args.rotate
        if args.layers is not None:
            cfg.layers = args.layers
        if args.exclude_colors is not None:
            cfg.exclude_colors = args.exclude_colors
        if args.no_general_polygons:
            cfg.include_general_polygons = False

        res = run_conversion(
            args.dxf,
            args.output,
            cfg,
            save_sidecar_reports=not args.no_reports,
            run_qa=True,
        )
        qa = res["qa_report"]
        dim = res["dimensional_report"]
        exp = res["bmp_export"]
        print(f"Exported: {exp['path']} ({exp['width']}x{exp['height']}, {exp['bit_depth']}-bit, {exp['file_size_bytes']:,} bytes)")
        print(f"Read-back verified: {exp['readback_verified']} | Unique pixel values: {exp['unique_values_readback']}")
        print(
            f"CAD rendered: {dim['rendered_rects']:,} rects + {dim['rendered_polygons']} polygons | "
            f"subpixel lost: {dim['subpixel_lost_rects']} | clipped: {dim['clipped_rects']} | outside: {dim['outside_window_rects']}"
        )
        if qa is not None:
            print(
                f"QA components: {qa['connected_component_count']:,} | perfect squares: {qa['perfect_square_count']:,} | "
                f"grayscale intermediate pixels: {qa['grayscale_intermediate_pixel_count']:,}"
            )
            print(f"QA dominant size: {qa['dominant_component_size_px']} px | pitch X={qa['pitch_x_px_unique']} Y={qa['pitch_y_px_unique']}")
        if res["rasterization"]["warnings"]:
            print("Warnings:")
            for w in res["rasterization"]["warnings"]:
                print(f"  - {w}")
        return 0

    if args.command == "analyze":
        rep = analyze_bmp(
            args.bmp,
            foreground_is_bright=not args.dark_foreground,
            expected_component_count=args.expected_count,
            expected_square_side_px=args.expected_side,
        )
        text = json.dumps(rep.to_dict(), indent=2)
        if args.json:
            args.json.parent.mkdir(parents=True, exist_ok=True)
            args.json.write_text(text, encoding="utf-8")
        print(text)
        return 0

    if args.command == "compare":
        comp = compare_bmps(
            args.original,
            args.converted,
            foreground_is_bright=not args.dark_foreground,
        )
        text = json.dumps(comp, indent=2)
        if args.json:
            args.json.parent.mkdir(parents=True, exist_ok=True)
            args.json.write_text(text, encoding="utf-8")
        print(text)
        return 0

    parser.print_help()
    return 1


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
