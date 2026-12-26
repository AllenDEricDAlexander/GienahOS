# /// script
# requires-python = ">=3.10"
# dependencies = ["pillow==11.3.0"]
# ///
"""Encode a small set of anti-aliased glyphs for the RGB565 monitor.

Pass a directory containing the original OFL font files from google/fonts.
Normal firmware builds use the checked-in atlas and do not run this tool.
"""

import struct
import sys
from hashlib import sha256
from pathlib import Path

from PIL import ImageFont

SOURCES = {
    # https://github.com/google/fonts/tree/main/ofl/ibmplexmono
    "IBMPlexMono-Medium.ttf": "a9b4c49bb299e05b5f6c481e7fb5e78943d2793249a0c8874ab574a2d1ea6755",
    # https://github.com/google/fonts/tree/main/ofl/notosanssc
    "NotoSansSC[wght].ttf": "a3041811a78c361b1de50f953c805e0244951c21c5bd412f7232ef0d899af0da",
}
ASCII = "".join(map(chr, range(32, 127)))
LABELS = (
    "板载外设指示灯蜂鸣器静音开启关闭响常亮闪慢快双报警按键状态次数"
    "系统启动成功就绪运行时间任务正常异常资源内存固件堆存储使用已分配"
    "芯片温度加速度角六轴离线连接中环境光照明暗自动手动模式看门狗空闲"
    "未检测到可用请检查接总线电平传感器外部暂停切换监测按下高低频率"
    "流水呼吸图案继续触摸校准旋钮联动钟期日星增减色电位等待十字中心轻点"
    "当前未同步矩阵调节光标剩余本地日期制效铃正轻"
    "在控闹年月秒保取消通信未知心跳格式执行重复溢重试超旧最近帧出"
    "有线机断应用令拒绝错误丢弃发送繁忙接收事件校验握"
    "°·"
)
FACES = (
    (0, 15, ASCII + "°"),
    (0, 17, " +-.:/0123456789%°XYZ"),
    (1, 15, ASCII + LABELS),
    (1, 20, "GienahOS"),
    (0, 34, "0123456789:-"),
)


def pack(root):
    fonts = [root / filename for filename in SOURCES]
    for path in fonts:
        if sha256(path.read_bytes()).hexdigest() != SOURCES[path.name]:
            raise ValueError(f"Unexpected font version for {path.name}")
    table = bytearray()
    pixels = bytearray()
    for style, (face, size, chars) in enumerate(FACES):
        font = ImageFont.truetype(str(fonts[face]), size, layout_engine=ImageFont.Layout.BASIC)
        if face == 1:
            font.set_variation_by_axes([550 if style == 2 else 720])
        for char in sorted(set(chars)):
            mask, (left, top) = font.getmask2(char, mode="L", anchor="ls")
            w, h = mask.size
            advance = round(font.getlength(char))
            # Sorted numeric key, byte offset, bearings, extent, advance.
            table.extend(
                struct.pack(
                    "<I H bb BBB", style << 16 | ord(char), len(pixels), left, top, w, h, advance
                )
            )
            coverage = bytes(mask) + b"\x00"
            pixels.extend((coverage[i] & 0xF0) | (coverage[i + 1] >> 4) for i in range(0, w * h, 2))
    assert len(pixels) < 65536
    return struct.pack("<H", len(table) // 11) + table + pixels


if __name__ == "__main__":
    out = Path(__file__).with_name("monitor.fnt")
    data = pack(Path(sys.argv[1]))
    out.write_bytes(data)
    print(out.name, len(data), "bytes", sha256(data).hexdigest())
