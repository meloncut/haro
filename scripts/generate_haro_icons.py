#!/usr/bin/env python3
"""Generate transparent-background Haro-green pixel-art icons for Haro.app and web UI."""

from __future__ import annotations

import os
import shutil
import struct
import subprocess
import tempfile
import zlib

ROOT_DIR = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
ICONS_DIR = os.path.join(ROOT_DIR, "crates", "desktop", "icons")
UI_DIR = os.path.join(ROOT_DIR, "ui")

# Classic 0079 Haro bright apple/grass green (strictly zero black pixels for app icon)
HARO_GREEN = (106, 186, 58, 255)  # #6ABA3A
HARO_GREEN_HEX = "#6ABA3A"
TEMPLATE_BLACK = (0, 0, 0, 255)   # #000000 for macOS NSImage template mask
TEMPLATE_BLACK_HEX = "#000000"
TRANSPARENT = (0, 0, 0, 0)

Pixel = tuple[int, int, int, int]
Grid = list[list[Pixel]]


def write_rgba_png(path: str, grid: Grid) -> None:
    """Write an uncompressed-filter RGBA PNG file with lossless zlib compression."""
    height = len(grid)
    width = len(grid[0])
    raw = bytearray()
    for row in grid:
        raw.append(0)
        for r, g, b, a in row:
            raw.extend((r, g, b, a))

    def make_chunk(tag: bytes, data: bytes) -> bytes:
        return (
            struct.pack(">I", len(data))
            + tag
            + data
            + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)
        )

    ihdr = struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0)
    idat = zlib.compress(bytes(raw), 9)
    with open(path, "wb") as f:
        f.write(b"\x89PNG\r\n\x1a\n")
        f.write(make_chunk(b"IHDR", ihdr))
        f.write(make_chunk(b"IDAT", idat))
        f.write(make_chunk(b"IEND", b""))


def nearest_upscale(grid: Grid, scale: int) -> Grid:
    """Perform exact integer nearest-neighbor scaling without anti-aliasing."""
    if scale == 1:
        return [row[:] for row in grid]
    out: Grid = []
    for row in grid:
        scaled_row: list[Pixel] = []
        for px in row:
            scaled_row.extend([px] * scale)
        for _ in range(scale):
            out.append(scaled_row[:])
    return out


def mirror_points_to_grid(size: int, pts_left: set[tuple[int, int]], fg: Pixel) -> Grid:
    """Mirror left-half pixel coordinates symmetrically across the vertical axis."""
    grid: Grid = [[TRANSPARENT for _ in range(size)] for _ in range(size)]
    for x, y in pts_left:
        grid[y][x] = fg
        grid[y][size - 1 - x] = fg
    return grid


def build_haro_grid_32() -> Grid:
    """Build the canonical V2 32x32 Haro squircle line-art grid with transparent RGBA."""
    size = 32
    pts_left: set[tuple[int, int]] = set()

    # 1. Squircle outer frame (26x26 inside 32x32, 3px transparent margin = 96px at 1024)
    for x in range(8, 16):
        pts_left.add((x, 3))
        pts_left.add((x, 28))
    for x, y in [(6, 4), (7, 4), (5, 5), (4, 6), (4, 7)]:
        pts_left.add((x, y))
        pts_left.add((x, size - 1 - y))
    for y in range(8, 16):
        pts_left.add((3, y))
        pts_left.add((3, size - 1 - y))

    # 2. Upper-side curved ear-flap panel seams
    pts_left.update([(6, 6), (7, 7), (7, 8), (7, 9), (6, 10), (5, 11), (4, 12)])

    # 3. Full-width gently arched wave mouth seam
    pts_left.update([
        (4, 18), (5, 18), (6, 18), (7, 18),
        (8, 17), (9, 17), (10, 17), (11, 17), (12, 17),
        (13, 16), (14, 16), (15, 16),
    ])

    # 4. Close-set compact vertical pill eyes right above the arch crest
    pts_left.update([(13, 12), (13, 13), (13, 14)])

    return mirror_points_to_grid(size, pts_left, HARO_GREEN)


def build_haro_grid_16() -> Grid:
    """Build a dedicated crisp 16x16 pixel sprite so 16px list-view icons never drop lines."""
    size = 16
    pts_left: set[tuple[int, int]] = set()

    for x in range(4, 8):
        pts_left.add((x, 1))
        pts_left.add((x, 14))
    for x, y in [(3, 2), (2, 3)]:
        pts_left.add((x, y))
        pts_left.add((x, size - 1 - y))
    for y in range(4, 8):
        pts_left.add((1, y))
        pts_left.add((1, size - 1 - y))

    pts_left.update([(3, 4), (4, 5), (3, 6), (2, 7)])
    pts_left.update([(2, 10), (3, 10), (4, 9), (5, 9), (6, 8), (7, 8)])
    pts_left.update([(6, 5), (6, 6)])

    return mirror_points_to_grid(size, pts_left, HARO_GREEN)


def build_tray_grid_22() -> Grid:
    """Build a 22x22 pixel template grid (2x -> 44x44) for macOS light/dark menu bar."""
    size = 22
    pts_left: set[tuple[int, int]] = set()

    # 20x20 wireframe squircle inside 22x22 (1pt margin) for sharp 22pt@2x visibility
    for x in range(5, 11):
        pts_left.add((x, 1))
        pts_left.add((x, 20))
    for x, y in [(3, 2), (4, 2), (2, 3), (2, 4)]:
        pts_left.add((x, y))
        pts_left.add((x, size - 1 - y))
    for y in range(5, 11):
        pts_left.add((1, y))
        pts_left.add((1, size - 1 - y))

    pts_left.update([(4, 3), (5, 4), (5, 5), (4, 6), (3, 7), (2, 8)])
    pts_left.update([
        (2, 13), (3, 13), (4, 13),
        (5, 12), (6, 12), (7, 12),
        (8, 11), (9, 11), (10, 11),
    ])
    pts_left.update([(8, 8), (8, 9)])

    return mirror_points_to_grid(size, pts_left, TEMPLATE_BLACK)


def write_pixel_svg(
    path: str,
    grid: Grid,
    scale: int,
    fill_hex: str,
    viewbox: tuple[int, int, int, int] | None = None,
) -> None:
    """Export a crisp pixel-art SVG using merged horizontal runs and shape-rendering=crispEdges."""
    height = len(grid)
    width = len(grid[0])
    canvas_w = width * scale
    canvas_h = height * scale
    vb = viewbox or (0, 0, canvas_w, canvas_h)

    rects: list[str] = []
    for y, row in enumerate(grid):
        x = 0
        while x < width:
            if row[x][3] == 0:
                x += 1
                continue
            start_x = x
            while x < width and row[x][3] > 0:
                x += 1
            run_len = x - start_x
            rects.append(
                f'  <rect x="{start_x * scale}" y="{y * scale}" '
                f'width="{run_len * scale}" height="{scale}" />'
            )

    svg = "\n".join([
        f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="{vb[0]} {vb[1]} {vb[2]} {vb[3]}" '
        f'width="{canvas_w}" height="{canvas_h}" shape-rendering="crispEdges">',
        f'  <g fill="{fill_hex}">',
        *rects,
        "  </g>",
        "</svg>",
        "",
    ])
    with open(path, "w", encoding="utf-8") as f:
        f.write(svg)


def generate_all() -> None:
    """Generate all desktop .icns/.png, trayTemplate.png, SVG, and web UI icon assets."""
    os.makedirs(ICONS_DIR, exist_ok=True)
    os.makedirs(UI_DIR, exist_ok=True)

    grid_32 = build_haro_grid_32()
    grid_16 = build_haro_grid_16()
    tray_22 = build_tray_grid_22()

    tmp_parent = tempfile.mkdtemp(prefix="HaroIconset.")
    try:
        iconset_dir = os.path.join(tmp_parent, "Haro.iconset")
        os.makedirs(iconset_dir, exist_ok=True)

        write_rgba_png(os.path.join(iconset_dir, "icon_16x16.png"), grid_16)

        # Every iconset resolution from 32px to 1024px is an exact integer multiple of 32
        scaled_variants = {
            32: nearest_upscale(grid_32, 1),
            64: nearest_upscale(grid_32, 2),
            128: nearest_upscale(grid_32, 4),
            256: nearest_upscale(grid_32, 8),
            512: nearest_upscale(grid_32, 16),
            1024: nearest_upscale(grid_32, 32),
        }

        iconset_map = {
            "icon_16x16@2x.png": 32,
            "icon_32x32.png": 32,
            "icon_32x32@2x.png": 64,
            "icon_128x128.png": 128,
            "icon_128x128@2x.png": 256,
            "icon_256x256.png": 256,
            "icon_256x256@2x.png": 512,
            "icon_512x512.png": 512,
            "icon_512x512@2x.png": 1024,
        }
        for filename, dim in iconset_map.items():
            write_rgba_png(os.path.join(iconset_dir, filename), scaled_variants[dim])

        icns_path = os.path.join(ICONS_DIR, "icon.icns")
        subprocess.run(["iconutil", "-c", "icns", iconset_dir, "-o", icns_path], check=True)

        write_rgba_png(os.path.join(ICONS_DIR, "32x32.png"), scaled_variants[32])
        write_rgba_png(os.path.join(ICONS_DIR, "128x128.png"), scaled_variants[128])
        write_rgba_png(os.path.join(ICONS_DIR, "128x128@2x.png"), scaled_variants[256])
        write_rgba_png(os.path.join(ICONS_DIR, "icon.png"), scaled_variants[1024])

        # Tray template icon (44x44 exact 2x integer scale, pure black + alpha cutouts)
        tray_44 = nearest_upscale(tray_22, 2)
        write_rgba_png(os.path.join(ICONS_DIR, "trayTemplate.png"), tray_44)

        # Crisp pixel-art SVGs matching generated PNGs
        write_pixel_svg(os.path.join(ICONS_DIR, "haro-icon.svg"), grid_32, 32, HARO_GREEN_HEX)
        write_pixel_svg(os.path.join(ICONS_DIR, "trayTemplate.svg"), tray_22, 2, TEMPLATE_BLACK_HEX)

        # Web UI assets (exact integer-scaled transparent RGBA)
        write_rgba_png(os.path.join(UI_DIR, "logo.png"), scaled_variants[128])
        write_rgba_png(os.path.join(UI_DIR, "favicon.png"), scaled_variants[64])
        write_pixel_svg(
            os.path.join(UI_DIR, "haro-logo.svg"),
            grid_32,
            32,
            HARO_GREEN_HEX,
            viewbox=(96, 96, 832, 832),
        )
    finally:
        shutil.rmtree(tmp_parent, ignore_errors=True)

    print("Generated all transparent Haro-green pixel icons successfully.")


if __name__ == "__main__":
    generate_all()
