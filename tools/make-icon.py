"""把草莓探头像素原稿生成为 Windows 多尺寸图标。"""
from pathlib import Path

from PIL import Image

resources = Path(__file__).resolve().parents[1] / "apps/desktop/resources"
sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
with Image.open(resources / "claudesktop.png") as source:
    sprite = source.convert("RGBA")
    # 小图按面积采样保住眼睛和手的轮廓，大图按整数倍放大像素块。
    frames = []
    for size in sizes:
        sampling = Image.Resampling.BOX if size < sprite.width else Image.Resampling.NEAREST
        frames.append(sprite.resize((size, size), sampling))

frames[-1].save(
    resources / "claudesktop.ico",
    sizes=[frame.size for frame in frames],
    append_images=frames[:-1],
)
