"""產生程式圖示的 PNG 檔（藍色圓底加白色盾牌），給 macOS .app 與 Linux .deb 打包使用。

用法： python3 scripts/make-icon.py <邊長像素> <輸出.png>

圖形的算式必須與 src/platform/tray.rs 的 app_icon_rgba 保持一致（視窗與系統匣用的是那一份）；
這裡另外做 2x2 超取樣，放大成大尺寸圖示時邊緣才不會有鋸齒。只使用標準函式庫。
"""

from __future__ import annotations

import struct
import sys
import zlib

# 每個像素在水平與垂直方向各取幾個樣本。
SUPERSAMPLE: int = 2

BLUE: tuple[int, int, int] = (31, 111, 235)
WHITE: tuple[int, int, int] = (255, 255, 255)


def sample(dx: float, dy: float) -> tuple[int, int, int] | None:
    """回傳正規化座標（-1.0 ~ 1.0）上的顏色；圓形以外回傳 None（透明）。"""
    if dx * dx + dy * dy > 1.0:
        return None
    # 盾牌：上半部是矩形，下半部往中心收成尖端。
    half_width: float = 0.46 if dy < 0.05 else 0.46 * (1.0 - (dy - 0.05) / 0.6)
    inside_shield: bool = -0.5 <= dy <= 0.65 and abs(dx) <= half_width
    return WHITE if inside_shield else BLUE


def render(size: int) -> bytes:
    """產生 PNG 的影像資料：每列開頭一個濾波位元組（0），接著是 RGBA。"""
    rows: bytearray = bytearray()
    half: float = size / 2.0
    total: int = SUPERSAMPLE * SUPERSAMPLE
    for y in range(size):
        rows.append(0)
        for x in range(size):
            red: int = 0
            green: int = 0
            blue: int = 0
            covered: int = 0
            for sub_y in range(SUPERSAMPLE):
                for sub_x in range(SUPERSAMPLE):
                    dx: float = (x + (sub_x + 0.5) / SUPERSAMPLE - half) / half
                    dy: float = (y + (sub_y + 0.5) / SUPERSAMPLE - half) / half
                    color: tuple[int, int, int] | None = sample(dx, dy)
                    if color is not None:
                        red += color[0]
                        green += color[1]
                        blue += color[2]
                        covered += 1
            if covered == 0:
                rows.extend((0, 0, 0, 0))
            else:
                rows.extend(
                    (red // covered, green // covered, blue // covered, 255 * covered // total)
                )
    return bytes(rows)


def chunk(kind: bytes, data: bytes) -> bytes:
    """組出一個 PNG 區塊：長度、類型、資料、CRC。"""
    return (
        struct.pack(">I", len(data))
        + kind
        + data
        + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)
    )


def encode_png(size: int) -> bytes:
    # 色彩類型 6：8 位元 RGBA。
    header: bytes = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", header)
        + chunk(b"IDAT", zlib.compress(render(size), 9))
        + chunk(b"IEND", b"")
    )


def main() -> int:
    if len(sys.argv) != 3 or not sys.argv[1].isdigit():
        print("用法： python3 scripts/make-icon.py <邊長像素> <輸出.png>", file=sys.stderr)
        return 2
    size: int = int(sys.argv[1])
    if not 16 <= size <= 2048:
        print("邊長必須在 16 到 2048 之間", file=sys.stderr)
        return 2
    with open(sys.argv[2], "wb") as output:
        output.write(encode_png(size))
    return 0


if __name__ == "__main__":
    sys.exit(main())
