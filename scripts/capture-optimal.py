"""Capture a foreground Optimal demo window on Windows. Requires Pillow.

Pass the window handle from (Get-Process optimal-desktop).MainWindowHandle
and keep the demo window visible. For a still, use a .png output. To record
a GIF, pass --seconds 7 --fps 12. Crop coordinates are relative to the window
and use physical pixels.
"""

import argparse
import ctypes
from ctypes import wintypes
from pathlib import Path
import time

from PIL import Image, ImageGrab


def window_bounds(hwnd):
    bounds = wintypes.RECT()
    # Extended frame bounds exclude the invisible resize border.
    result = ctypes.windll.dwmapi.DwmGetWindowAttribute(
        hwnd, 9, ctypes.byref(bounds), ctypes.sizeof(bounds)
    )
    if result:
        raise OSError(f"Could not read window bounds (HRESULT {result:#x})")
    return bounds.left, bounds.top, bounds.right, bounds.bottom


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("hwnd", type=lambda value: int(value, 0))
    parser.add_argument("output", type=Path)
    parser.add_argument("--crop", nargs=4, type=int, metavar=("LEFT", "TOP", "RIGHT", "BOTTOM"))
    parser.add_argument("--seconds", type=float, default=0)
    parser.add_argument("--fps", type=int, default=10)
    args = parser.parse_args()
    if args.seconds < 0 or args.fps < 1:
        parser.error("seconds must be nonnegative and fps must be positive")
    if args.output.suffix.lower() != (".gif" if args.seconds else ".png"):
        parser.error("use .png for a still or .gif with --seconds")

    user32 = ctypes.windll.user32
    user32.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
    user32.GetForegroundWindow.restype = wintypes.HWND
    hwnd = wintypes.HWND(args.hwnd)
    bounds = window_bounds(hwnd)
    left, top, right, bottom = bounds
    if args.crop:
        x0, y0, x1, y1 = args.crop
        if not (0 <= x0 < x1 <= right - left and 0 <= y0 < y1 <= bottom - top):
            parser.error("crop must fit inside the window")
        capture_bounds = left + x0, top + y0, left + x1, top + y1
    else:
        capture_bounds = bounds

    frames = []
    start = time.perf_counter()
    frame_count = max(1, round(args.fps * args.seconds))
    for index in range(frame_count):
        time.sleep(max(0, start + index / args.fps - time.perf_counter()))
        if user32.GetForegroundWindow() != args.hwnd or window_bounds(hwnd) != bounds:
            raise RuntimeError("Keep the target window in front and stationary during capture")
        frames.append(ImageGrab.grab(bbox=capture_bounds, all_screens=True).convert("RGB"))

    args.output.parent.mkdir(parents=True, exist_ok=True)
    if args.seconds:
        # A shared palette reduces flicker and keeps the original pixel dimensions.
        samples = [frames[n] for n in range(0, len(frames), max(1, len(frames) // 12))]
        strip = Image.new("RGB", (frames[0].width, frames[0].height * len(samples)))
        for index, frame in enumerate(samples):
            strip.paste(frame, (0, frame.height * index))
        palette = strip.quantize(colors=256)
        indexed = [frame.quantize(palette=palette, dither=Image.Dither.NONE) for frame in frames]
        indexed[0].save(
            args.output, save_all=True, append_images=indexed[1:],
            duration=round(1000 / args.fps), loop=0, optimize=True
        )
    else:
        frames[0].save(args.output)


if __name__ == "__main__":
    main()
