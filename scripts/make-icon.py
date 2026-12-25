"""產生 RustVPN 的品牌圖示（藍色圓角方塊、白色盾牌、盾牌內的分流線）。

用法（在專案根目錄）： python3 scripts/make-icon.py

會重新產生 assets/icon/ 底下所有圖檔，這些檔案要納入版控：

- rustvpn.ico        Windows 執行檔、安裝檔與捷徑用（16～256 像素）
- rustvpn-32.png     系統匣圖示（由程式內嵌）
- rustvpn-256.png    視窗圖示（由程式內嵌）、Linux 選單圖示
- rustvpn-1024.png   macOS 的 .icns 來源

圖形只在這裡定義；assets/icon/rustvpn.svg 是同一個圖案的向量版（給文件用），修改造型時兩邊要一起改。
只使用標準函式庫。座標以 64x64 的畫布為準，輸出時依尺寸等比例放大。
"""

from __future__ import annotations

import math
import struct
import sys
import zlib
from pathlib import Path

Point = tuple[float, float]
Color = tuple[int, int, int]

CANVAS: float = 64.0

# 品牌色
BLUE: Color = (31, 95, 208)  # 底色
WHITE: Color = (255, 255, 255)  # 盾牌
NAVY: Color = (18, 50, 91)  # 走 VPN 的分流線
SKY: Color = (157, 184, 230)  # 原本的路線
ORANGE: Color = (242, 116, 58)  # VPN 端點

CORNER_RADIUS: float = 14.0
# 這個邊長以下改用簡化版：線條加粗、拿掉淺色的原路線，小圖示才看得清楚。
SIMPLIFIED_BELOW: int = 40

ICO_SIZES: tuple[int, ...] = (16, 20, 24, 32, 40, 48, 64, 256)
PNG_SIZES: tuple[int, ...] = (32, 256, 1024)


def cubic(p0: Point, p1: Point, p2: Point, p3: Point, steps: int = 24) -> list[Point]:
    """把三次貝茲曲線切成折線（不含起點）。"""
    points: list[Point] = []
    for index in range(1, steps + 1):
        t: float = index / steps
        u: float = 1.0 - t
        x: float = u**3 * p0[0] + 3 * u * u * t * p1[0] + 3 * u * t * t * p2[0] + t**3 * p3[0]
        y: float = u**3 * p0[1] + 3 * u * u * t * p1[1] + 3 * u * t * t * p2[1] + t**3 * p3[1]
        points.append((x, y))
    return points


# 盾牌外框（封閉多邊形）
SHIELD: list[Point] = (
    [(32.0, 9.0), (51.0, 16.0), (51.0, 31.0)]
    + cubic((51.0, 31.0), (51.0, 43.0), (43.0, 51.0), (32.0, 56.0))
    + cubic((32.0, 56.0), (21.0, 51.0), (13.0, 43.0), (13.0, 31.0))
    + [(13.0, 16.0)]
)
# 分流線：從左邊進來，往右上分出去
FORK: list[Point] = (
    [(21.0, 37.0), (27.0, 37.0)]
    + cubic((27.0, 37.0), (34.0, 37.0), (33.0, 25.0), (40.0, 25.0))
    + [(43.0, 25.0)]
)
# 原本的路線：一直往右
STRAIGHT: list[Point] = [(21.0, 37.0), (43.0, 37.0)]
DOT_CENTER: Point = (43.0, 25.0)


def segment_distance(p: Point, a: Point, b: Point) -> float:
    """點到線段的距離。"""
    abx: float = b[0] - a[0]
    aby: float = b[1] - a[1]
    length_sq: float = abx * abx + aby * aby
    t: float = 0.0
    if length_sq > 0.0:
        t = max(0.0, min(1.0, ((p[0] - a[0]) * abx + (p[1] - a[1]) * aby) / length_sq))
    return math.hypot(p[0] - (a[0] + t * abx), p[1] - (a[1] + t * aby))


def polyline_distance(p: Point, line: list[Point]) -> float:
    return min(segment_distance(p, line[i], line[i + 1]) for i in range(len(line) - 1))


def polygon_signed_distance(p: Point, polygon: list[Point]) -> float:
    """點到封閉多邊形邊界的距離；在內部為負值。"""
    inside: bool = False
    nearest: float = math.inf
    count: int = len(polygon)
    for index in range(count):
        a: Point = polygon[index]
        b: Point = polygon[(index + 1) % count]
        nearest = min(nearest, segment_distance(p, a, b))
        if (a[1] > p[1]) != (b[1] > p[1]):
            cross_x: float = a[0] + (p[1] - a[1]) * (b[0] - a[0]) / (b[1] - a[1])
            if p[0] < cross_x:
                inside = not inside
    return -nearest if inside else nearest


def rounded_square_distance(p: Point) -> float:
    """點到圓角方塊（整張畫布）邊界的距離；在內部為負值。"""
    half: float = CANVAS / 2.0
    qx: float = abs(p[0] - half) - (half - CORNER_RADIUS)
    qy: float = abs(p[1] - half) - (half - CORNER_RADIUS)
    outside: float = math.hypot(max(qx, 0.0), max(qy, 0.0))
    return outside + min(max(qx, qy), 0.0) - CORNER_RADIUS


def coverage(distance: float, pixel: float) -> float:
    """把「到邊界的距離」換算成這個像素被蓋住的比例（0.0～1.0），用來消除鋸齒。"""
    return max(0.0, min(1.0, 0.5 - distance / pixel))


def blend(
    base: tuple[float, float, float], color: Color, amount: float
) -> tuple[float, float, float]:
    return (
        base[0] + (color[0] - base[0]) * amount,
        base[1] + (color[1] - base[1]) * amount,
        base[2] + (color[2] - base[2]) * amount,
    )


def render(size: int) -> list[bytes]:
    """回傳由上到下的每一列 RGBA 像素。"""
    simplified: bool = size < SIMPLIFIED_BELOW
    stroke: float = 5.5 if simplified else 4.5
    dot_radius: float = 5.5 if simplified else 4.5
    pixel: float = CANVAS / size  # 一個輸出像素在畫布上的寬度
    rows: list[bytes] = []
    for y in range(size):
        row: bytearray = bytearray()
        for x in range(size):
            p: Point = ((x + 0.5) * pixel, (y + 0.5) * pixel)
            alpha: float = coverage(rounded_square_distance(p), pixel)
            if alpha <= 0.0:
                row.extend((0, 0, 0, 0))
                continue
            color: tuple[float, float, float] = (float(BLUE[0]), float(BLUE[1]), float(BLUE[2]))
            # 只有在盾牌附近才需要算其餘圖層。
            if 11.0 <= p[0] <= 53.0 and 7.0 <= p[1] <= 58.0:
                shield: float = coverage(polygon_signed_distance(p, SHIELD), pixel)
                if shield > 0.0:
                    color = blend(color, WHITE, shield)
                    if 15.0 <= p[0] <= 51.0 and 16.0 <= p[1] <= 42.0:
                        if not simplified:
                            color = blend(
                                color,
                                SKY,
                                coverage(polyline_distance(p, STRAIGHT) - stroke / 2.0, pixel),
                            )
                        color = blend(
                            color,
                            NAVY,
                            coverage(polyline_distance(p, FORK) - stroke / 2.0, pixel),
                        )
                        dot: float = math.hypot(p[0] - DOT_CENTER[0], p[1] - DOT_CENTER[1])
                        color = blend(color, ORANGE, coverage(dot - dot_radius, pixel))
            row.extend((round(color[0]), round(color[1]), round(color[2]), round(255 * alpha)))
        rows.append(bytes(row))
    return rows


def chunk(kind: bytes, data: bytes) -> bytes:
    """組出一個 PNG 區塊：長度、類型、資料、CRC。"""
    return (
        struct.pack(">I", len(data))
        + kind
        + data
        + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)
    )


def encode_png(size: int, rows: list[bytes]) -> bytes:
    # 色彩類型 6：8 位元 RGBA；每列開頭一個濾波位元組（0）。
    header: bytes = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    raw: bytes = b"".join(b"\x00" + row for row in rows)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", header)
        + chunk(b"IDAT", zlib.compress(raw, 9))
        + chunk(b"IEND", b"")
    )


def encode_ico_bitmap(size: int, rows: list[bytes]) -> bytes:
    """ICO 內的 32 位元點陣圖：由下到上的 BGRA，後面接一份全零的 AND 遮罩。"""
    pixels: bytearray = bytearray()
    for row in reversed(rows):
        for offset in range(0, len(row), 4):
            pixels.extend((row[offset + 2], row[offset + 1], row[offset], row[offset + 3]))
    mask_row: int = ((size + 31) // 32) * 4
    mask: bytes = bytes(mask_row * size)
    # 高度欄位要填兩倍（影像加遮罩）。
    header: bytes = struct.pack(
        "<IiiHHIIiiII", 40, size, size * 2, 1, 32, 0, len(pixels) + len(mask), 0, 0, 0, 0
    )
    return header + bytes(pixels) + mask


def encode_ico(images: dict[int, list[bytes]]) -> bytes:
    """256 像素用 PNG（Windows 的慣例），其餘用點陣圖，相容性最好。"""
    entries: list[tuple[int, bytes]] = []
    for size in ICO_SIZES:
        rows: list[bytes] = images[size]
        data: bytes = encode_png(size, rows) if size >= 256 else encode_ico_bitmap(size, rows)
        entries.append((size, data))
    offset: int = 6 + 16 * len(entries)
    directory: bytearray = bytearray(struct.pack("<HHH", 0, 1, len(entries)))
    for size, data in entries:
        dimension: int = 0 if size >= 256 else size  # 0 代表 256
        directory.extend(
            struct.pack("<BBBBHHII", dimension, dimension, 0, 0, 1, 32, len(data), offset)
        )
        offset += len(data)
    return bytes(directory) + b"".join(data for _, data in entries)


def main() -> int:
    if len(sys.argv) != 1:
        print("用法： python3 scripts/make-icon.py", file=sys.stderr)
        return 2
    output: Path = Path(__file__).resolve().parent.parent / "assets" / "icon"
    output.mkdir(parents=True, exist_ok=True)
    images: dict[int, list[bytes]] = {}
    for size in sorted(set(ICO_SIZES) | set(PNG_SIZES)):
        images[size] = render(size)
    for size in PNG_SIZES:
        (output / f"rustvpn-{size}.png").write_bytes(encode_png(size, images[size]))
    (output / "rustvpn.ico").write_bytes(encode_ico(images))
    print(f"已產生圖示：{output}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
