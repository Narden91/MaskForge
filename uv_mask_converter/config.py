"""Machine, coordinate, and export configuration for UV Mask Converter."""

from __future__ import annotations

from dataclasses import asdict, dataclass, field
import json
from pathlib import Path
from typing import Any, Literal

# Exact conversion factors to micrometers (um).
UNIT_TO_UM: dict[str, float] = {
    "nm": 1e-3,
    "um": 1.0,
    "mm": 1_000.0,
    "cm": 10_000.0,
    "m": 1_000_000.0,
    "in": 25_400.0,
    "ft": 304_800.0,
    "mil": 25.4,
    "uin": 0.0254,
}

# AutoCAD DXF $INSUNITS header codes -> canonical unit string (None if unitless/unsupported).
INSUNITS_TO_UNIT: dict[int, str | None] = {
    0: None,   # Unitless
    1: "in",   # Inches
    2: "ft",   # Feet
    4: "mm",   # Millimeters
    5: "cm",   # Centimeters
    6: "m",    # Meters
    8: "uin",  # Microinches
    9: "mil",  # Mils
    12: "nm",  # Nanometers
    13: "um",  # Microns
}

INSUNITS_NAMES: dict[int, str] = {
    0: "Unitless",
    1: "Inches (in)",
    2: "Feet (ft)",
    3: "Miles",
    4: "Millimeters (mm)",
    5: "Centimeters (cm)",
    6: "Meters (m)",
    7: "Kilometers",
    8: "Microinches (uin)",
    9: "Mils (mil)",
    10: "Yards",
    11: "Angstroms",
    12: "Nanometers (nm)",
    13: "Micrometers (um)",
}

OriginMode = Literal["custom", "wcs", "ucs", "bbox_min", "bbox_center"]
BitDepth = Literal[1, 8, 24]
RotationDeg = Literal[0, 90, 180, 270]
CoordinateFrame = Literal["wcs", "ucs"]


def unit_to_um(value: float, unit: str) -> float:
    """Convert a length from the given unit into micrometers."""
    if unit not in UNIT_TO_UM:
        raise ValueError(f"Unsupported unit '{unit}'. Supported: {sorted(UNIT_TO_UM)}")
    return float(value) * UNIT_TO_UM[unit]


def um_to_unit(value_um: float, unit: str) -> float:
    """Convert a length in micrometers into the target unit."""
    if unit not in UNIT_TO_UM:
        raise ValueError(f"Unsupported unit '{unit}'. Supported: {sorted(UNIT_TO_UM)}")
    return float(value_um) / UNIT_TO_UM[unit]


@dataclass
class MachineConfig:
    """Configuration for physical-to-pixel mapping and BMP mask export.

    Machine defaults are unverified until replaced with measured or documented
    UV synthesis hardware specifications.
    """

    image_width: int = 1920
    image_height: int = 1080
    pixel_size_x_um: float = 1.0
    pixel_size_y_um: float = 1.0
    optical_magnification: float = 1.0

    # Explicit CAD drawing unit; never assume 1 CAD unit = 1 mm silently.
    cad_unit: str = "um"

    # Exposure window origin in CAD units (bottom-left of exposure window, Y-up).
    origin_mode: OriginMode = "bbox_min"
    origin_x_cad: float = 0.0
    origin_y_cad: float = 0.0
    # Margin in CAD units applied only when origin_mode == "bbox_min".
    bbox_margin_x_cad: float = 0.0
    bbox_margin_y_cad: float = 0.0
    # Whether custom/ucs origins use DXF $UCSORG subtraction.
    use_dxf_ucs_origin: bool = True

    # BMP export & optical orientation controls.
    bit_depth: BitDepth = 8
    invert_polarity: bool = False
    foreground_value: int = 255
    background_value: int = 0
    flip_horizontal: bool = False
    flip_vertical: bool = False
    rotation_deg: RotationDeg = 0

    # CAD entity filtering.
    layers: list[str] | None = None
    include_general_polygons: bool = True
    exclude_colors: list[int] = field(default_factory=list)

    # Provenance metadata so unverified defaults are explicitly flagged.
    machine_specs_verified: bool = False
    notes: str = "Unverified placeholder machine defaults; set to match UV synthesis hardware."

    def validate(self) -> None:
        """Validate parameter ranges and invariants."""
        if self.image_width <= 0 or self.image_height <= 0:
            raise ValueError(
                f"Image dimensions must be positive integers, got {self.image_width}x{self.image_height}."
            )
        if self.pixel_size_x_um <= 0.0 or self.pixel_size_y_um <= 0.0:
            raise ValueError(
                f"Pixel sizes must be positive, got ({self.pixel_size_x_um}, {self.pixel_size_y_um}) um."
            )
        if self.optical_magnification <= 0.0:
            raise ValueError(f"optical_magnification must be positive, got {self.optical_magnification}.")
        if self.cad_unit not in UNIT_TO_UM:
            raise ValueError(f"Unsupported cad_unit '{self.cad_unit}'. Supported: {sorted(UNIT_TO_UM)}")
        if self.origin_mode not in ("custom", "wcs", "ucs", "bbox_min", "bbox_center"):
            raise ValueError(f"Unsupported origin_mode '{self.origin_mode}'.")
        if self.bit_depth not in (1, 8, 24):
            raise ValueError(f"Unsupported bit_depth {self.bit_depth}. Must be 1, 8, or 24.")
        if self.rotation_deg not in (0, 90, 180, 270):
            raise ValueError(f"rotation_deg must be one of 0, 90, 180, 270; got {self.rotation_deg}.")
        if not (0 <= self.foreground_value <= 255 and 0 <= self.background_value <= 255):
            raise ValueError("foreground_value and background_value must be in [0, 255].")
        if self.foreground_value == self.background_value:
            raise ValueError("foreground_value and background_value must differ.")

    @property
    def effective_pixel_size_x_um(self) -> float:
        """Effective projected pixel pitch along X in micrometers."""
        return self.pixel_size_x_um / self.optical_magnification

    @property
    def effective_pixel_size_y_um(self) -> float:
        """Effective projected pixel pitch along Y in micrometers."""
        return self.pixel_size_y_um / self.optical_magnification

    @property
    def effective_pixel_size_x_cad(self) -> float:
        """Effective projected pixel pitch along X in CAD units."""
        return um_to_unit(self.effective_pixel_size_x_um, self.cad_unit)

    @property
    def effective_pixel_size_y_cad(self) -> float:
        """Effective projected pixel pitch along Y in CAD units."""
        return um_to_unit(self.effective_pixel_size_y_um, self.cad_unit)

    @property
    def exposure_width_um(self) -> float:
        """Physical width of the exposure window in micrometers."""
        return self.image_width * self.effective_pixel_size_x_um

    @property
    def exposure_height_um(self) -> float:
        """Physical height of the exposure window in micrometers."""
        return self.image_height * self.effective_pixel_size_y_um

    @property
    def exposure_width_cad(self) -> float:
        """Exposure window width in CAD drawing units."""
        return um_to_unit(self.exposure_width_um, self.cad_unit)

    @property
    def exposure_height_cad(self) -> float:
        """Exposure window height in CAD drawing units."""
        return um_to_unit(self.exposure_height_um, self.cad_unit)

    @property
    def active_foreground_value(self) -> int:
        """Intensity written for exposed CAD geometry pixels after polarity inversion."""
        return self.background_value if self.invert_polarity else self.foreground_value

    @property
    def active_background_value(self) -> int:
        """Intensity written for non-exposed background pixels after polarity inversion."""
        return self.foreground_value if self.invert_polarity else self.background_value

    @property
    def is_isotropic(self) -> bool:
        """True if effective X and Y pixel pitches match within floating-point tolerance."""
        return abs(self.effective_pixel_size_x_um - self.effective_pixel_size_y_um) <= 1e-12 * max(
            self.effective_pixel_size_x_um, self.effective_pixel_size_y_um
        )

    @classmethod
    def from_exposure_area(
        cls,
        image_width: int,
        image_height: int,
        exposure_width: float,
        exposure_height: float,
        exposure_unit: str = "um",
        **kwargs: Any,
    ) -> "MachineConfig":
        """Construct config from image resolution and physical exposure area."""
        if image_width <= 0 or image_height <= 0:
            raise ValueError("image_width and image_height must be positive.")
        if exposure_width <= 0.0 or exposure_height <= 0.0:
            raise ValueError("exposure_width and exposure_height must be positive.")
        exp_w_um = unit_to_um(exposure_width, exposure_unit)
        exp_h_um = unit_to_um(exposure_height, exposure_unit)
        cfg = cls(
            image_width=image_width,
            image_height=image_height,
            pixel_size_x_um=exp_w_um / image_width,
            pixel_size_y_um=exp_h_um / image_height,
            optical_magnification=1.0,
            **kwargs,
        )
        cfg.validate()
        return cfg

    def to_dict(self) -> dict[str, Any]:
        """Serialize configuration including derived physical metrics."""
        data = asdict(self)
        data["derived"] = {
            "effective_pixel_size_x_um": self.effective_pixel_size_x_um,
            "effective_pixel_size_y_um": self.effective_pixel_size_y_um,
            "exposure_width_um": self.exposure_width_um,
            "exposure_height_um": self.exposure_height_um,
            "exposure_width_cad": self.exposure_width_cad,
            "exposure_height_cad": self.exposure_height_cad,
            "active_foreground_value": self.active_foreground_value,
            "active_background_value": self.active_background_value,
        }
        return data

    def save_json(self, path: Path) -> None:
        """Save configuration alongside outputs for reproducibility."""
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(self.to_dict(), indent=2), encoding="utf-8")

    @classmethod
    def load_json(cls, path: Path) -> "MachineConfig":
        """Load configuration from a saved JSON file."""
        raw = json.loads(path.read_text(encoding="utf-8"))
        raw.pop("derived", None)
        cfg = cls(**raw)
        cfg.validate()
        return cfg
