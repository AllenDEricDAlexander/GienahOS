use super::{
    canvas::{
        rect, rgb, Canvas,
        Font::{Brand, Label, Mono, Number},
        Line,
    },
    BoardInfo, Config, Snapshot, LINES,
};
use crate::tft::banner::effects;

macro_rules! line { ($($a:tt)*)=>{Line::new(format_args!($($a)*))}; }

#[derive(Clone, Copy)]
struct Palette {
    bg: u16,
    surface: u16,
    line: u16,
    text: u16,
    secondary: u16,
    accent: u16,
    blue: u16,
    violet: u16,
    warn: u16,
    alarm: u16,
    muted: u16,
    tint: u16,
}

const NIGHT: Palette = Palette {
    bg: rgb(0x081322),
    surface: rgb(0x101f33),
    line: rgb(0x29405a),
    text: rgb(0xf1f7ff),
    secondary: rgb(0xa6bdd5),
    accent: rgb(0x4ce8cd),
    blue: rgb(0x62baff),
    violet: rgb(0xb2a2ff),
    warn: rgb(0xffc66b),
    alarm: rgb(0xff706e),
    muted: rgb(0x344761),
    tint: rgb(0x153e44),
};
const DAY: Palette = Palette {
    bg: rgb(0xe9f0f7),
    surface: rgb(0xffffff),
    line: rgb(0xd5dfe9),
    text: rgb(0x10243c),
    secondary: rgb(0x485e73),
    accent: rgb(0x007c72),
    blue: rgb(0x0968bf),
    violet: rgb(0x6952bf),
    warn: rgb(0x9c5500),
    alarm: rgb(0xc32931),
    muted: rgb(0xccdae6),
    tint: rgb(0xdaf5f0),
};

fn brand(c: &mut Canvas, p: Palette) {
    for dy in -13i16..=13 {
        let edge = 13 - dy.abs();
        let color = if dy < -3 { p.blue } else { p.accent };
        let w = (edge + 1).min(4);
        for start in [27 - edge, 27 + edge - w + 1] {
            c.fill(rect(start, 22 + dy, w, 1), color);
        }
        if dy.abs() <= 6 {
            let r = [6, 3, 2, 1, 0, 0, 0][dy.unsigned_abs() as usize];
            c.fill(rect(27 - r, 22 + dy, 2 * r + 1, 1), p.text);
        }
    }
    c.text(48, 29, Brand, p.text, "Gienah");
    c.text(48 + Brand.width("Gienah"), 29, Brand, p.accent, "OS");
}

pub(super) fn boot(c: &mut Canvas, b: &BoardInfo, cfg: Config, s: &Snapshot, shown: u8) {
    let p = NIGHT;
    c.pixels.fill(p.bg);
    if c.area.y < 45 {
        brand(c, p);
        c.right(
            465,
            28,
            Mono,
            p.secondary,
            line!("v{}   /   BOOT", cfg.version).text(),
        );
        c.fill(rect(14, 43, 452, 1), p.line);
    }
    for i in 0..shown {
        let y = 61 + 22 * i16::from(i);
        if !c.overlaps(rect(0, y - 16, 480, 22)) {
            continue;
        }
        let (ok, msg) = match i {
            0 => (true, line!("{} / Cortex-M3 @ {}", cfg.chip, cfg.clock)),
            1 => (
                true,
                line!("Reset: {}   RAM: {} KiB", b.reset, b.ram_total / 1024),
            ),
            2 => (
                true,
                if b.simulated {
                    line!("Console: QEMU / PL011")
                } else {
                    line!("Console: USART1 / 115200 8N1")
                },
            ),
            3 => (
                b.nor.is_some(),
                if let Some(model) = b.nor {
                    line!("SPI NOR: {model} / 16 MiB")
                } else {
                    line!("SPI NOR: offline")
                },
            ),
            4 => (
                b.eeprom,
                line!(
                    "I2C: 24C02 @ 0x50  {}",
                    if b.eeprom { "online" } else { "offline" }
                ),
            ),
            5 => (
                true,
                line!(
                    "TFT: 480x320 RGB565 / {}",
                    if b.simulated { "QEMU" } else { "FSMC" }
                ),
            ),
            6 => (true, line!("GPIO: 4 keys, DS0, DS1, buzzer")),
            7 => (
                s.light.is_some(),
                if let Some(l) = s.light {
                    line!("ADC3: LIGHT / PF8   {l}%")
                } else {
                    line!("ADC3: LIGHT / PF8 offline")
                },
            ),
            8 => (
                s.motion.is_some(),
                line!(
                    "MPU6050 @ 0x68   {}",
                    if s.motion.is_some() {
                        "6-axis online"
                    } else {
                        "unavailable"
                    }
                ),
            ),
            _ => (
                s.watchdog == Some(true),
                line!(
                    "RTOS: {} tasks / watchdog {}",
                    s.tasks,
                    match s.watchdog {
                        Some(true) => "active",
                        Some(false) => "expired",
                        None => "off",
                    }
                ),
            ),
        };
        c.text(
            13,
            y,
            Mono,
            if ok { p.accent } else { p.warn },
            if ok { "[ OK ]" } else { "[ -- ]" },
        );
        c.text(81, y, Mono, p.text, msg.text());
    }
    if shown == LINES {
        c.fill(rect(14, 270, 452, 1), p.line);
        c.text(15, 300, Mono, p.accent, "gienah@stm32:~$");
        c.text(164, 300, Mono, p.text, "System ready");
        c.fill(rect(280, 288, 8, 14), p.accent);
    }
}

pub(super) fn logo(c: &mut Canvas, cfg: Config, splash: bool, progress: u8) {
    let a = c.area;
    for (i, row) in c.pixels.chunks_exact_mut(a.w as usize).enumerate() {
        effects::background(a.x as usize, a.y as usize + i, row);
    }
    if !c.overlaps(rect(0, 264, 480, 18)) {
        return;
    }
    if splash {
        c.center(
            106,
            278,
            Label,
            NIGHT.text,
            if progress == 100 {
                "启动成功"
            } else {
                "启动中"
            },
        );
        c.round(rect(153, 270, 188, 5), 2, NIGHT.line);
        let w = 188 * i16::from(progress) / 100;
        if w > 0 {
            c.round(rect(153, 270, w, 5), 2, NIGHT.accent);
        }
        c.right(405, 278, Mono, NIGHT.accent, line!("{progress}%").text());
    } else {
        c.center(
            240,
            278,
            Mono,
            NIGHT.secondary,
            line!("{}  /  {}  /  v{}", cfg.chip, cfg.clock, cfg.version).text(),
        );
    }
}

fn header(c: &mut Canvas, p: Palette, s: &Snapshot, secs: u32) {
    if c.area.x < 165 {
        brand(c, p);
    }
    if c.overlaps(rect(180, 0, 155, 44)) {
        if s.dark {
            c.dot(200, 22, 8, p.violet);
            c.dot(204, 19, 7, p.bg);
        } else {
            c.dot(200, 22, 5, p.warn);
            for (x, y) in [
                (0, 9),
                (6, 6),
                (9, 0),
                (6, -6),
                (0, -9),
                (-6, -6),
                (-9, 0),
                (-6, 6),
            ] {
                c.fill(rect(199 + x, 21 + y, 2, 2), p.warn);
            }
        }
        c.text(216, 28, Label, p.secondary, "光照");
        if let Some(l) = s.light {
            c.right(292, 28, Number, p.text, line!("{l}%").text());
        } else {
            c.right(292, 28, Label, p.warn, "离线");
        }
        c.text(
            303,
            28,
            Label,
            p.secondary,
            if s.automatic { "自动" } else { "手动" },
        );
    }
    if c.area.x + c.area.w > 345 {
        c.dot(366, 22, 8, p.secondary);
        c.dot(366, 22, 6, p.bg);
        c.fill(rect(365, 18, 2, 5), p.secondary);
        c.fill(rect(366, 22, 4, 2), p.secondary);
        let elapsed = if secs < 360000 {
            line!("{:02}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
        } else {
            line!(
                "{}d {:02}:{:02}",
                secs / 86400,
                secs / 3600 % 24,
                secs / 60 % 60
            )
        };
        c.right(
            465,
            28,
            if secs < 360000 { Number } else { Mono },
            p.text,
            elapsed.text(),
        );
    }
}

fn controls(c: &mut Canvas, p: Palette, s: &Snapshot, highlight: u8) {
    if c.overlaps(rect(0, 45, 227, 37)) {
        c.text(16, 70, Label, p.text, "板载外设");
        let (label, fill, ink) = match s.mode {
            "SOS" => ("SOS", p.alarm, p.surface),
            "SLOW" => ("慢闪", p.tint, p.accent),
            "FAST" => ("快闪", p.tint, p.accent),
            "DOUBLE" => ("双闪", p.tint, p.accent),
            "ON" => ("常亮", p.tint, p.accent),
            _ => ("关闭", p.bg, p.secondary),
        };
        c.round(rect(149, 51, 63, 26), 7, fill);
        c.center(180, 70, Label, ink, label);
    }
    if c.overlaps(rect(0, 82, 227, 31)) {
        for (i, (label, on)) in [("DS0", s.led0), ("DS1", s.led1), ("蜂鸣器", s.buzzer)]
            .into_iter()
            .enumerate()
        {
            let x = 23 + 65 * i as i16;
            let color = if i == 2 || (i == 0 && s.mode == "SOS") {
                p.alarm
            } else {
                p.accent
            };
            c.dot(x, 96, 7, if on { color } else { p.muted });
            if !on {
                c.dot(x, 96, 4, p.surface);
            }
            c.text(x + 12, 102, Label, p.text, label);
        }
    }
    for (i, label) in ["K0", "K1", "K2", "UP"].into_iter().enumerate() {
        let x = 15 + i as i16 * 51;
        if !c.overlaps(rect(x, 114, 46, 76)) {
            continue;
        }
        let down = highlight & (1 << i) != 0;
        c.round(rect(x, 116, 46, 34), 6, if down { p.accent } else { p.bg });
        c.center(
            x + 23,
            139,
            Mono,
            if down { p.surface } else { p.text },
            label,
        );
        let count = s.counts[i];
        let value = if count > 999 {
            line!("999+")
        } else {
            line!("{count}次")
        };
        c.center(
            x + 23,
            175,
            Label,
            if down { p.accent } else { p.secondary },
            value.text(),
        );
    }
}

fn signed(value: i32, digits: usize) -> Line {
    let divisor = if digits == 3 { 1000 } else { 10 };
    let n = value.unsigned_abs();
    let sign = if value < 0 {
        "-"
    } else if value > 0 {
        "+"
    } else {
        " "
    };
    line!("{sign}{}.{:0digits$}", n / divisor, n % divisor)
}

fn motion(c: &mut Canvas, p: Palette, s: &Snapshot) {
    if c.area.y < 79 {
        c.dot(
            247,
            64,
            4,
            if s.motion.is_some() { p.accent } else { p.warn },
        );
        c.text(
            259,
            70,
            Label,
            p.text,
            s.motion.map_or("MPU6050", |m| m.heading),
        );
        if let Some(m) = s.motion {
            let t = m.temp_centi_c;
            let n = t.unsigned_abs();
            c.right(
                464,
                70,
                Mono,
                p.secondary,
                line!(
                    "{}{}.{:01} °C",
                    if t < 0 { "-" } else { "" },
                    n / 100,
                    (n / 10) % 10
                )
                .text(),
            );
        } else {
            c.right(464, 70, Label, p.warn, "离线");
        }
    }
    c.center(312, 97, Label, p.secondary, "加速度 g");
    c.center(422, 97, Label, p.secondary, "角速度 °/s");
    for (i, (axis, ink)) in [("X", p.blue), ("Y", p.accent), ("Z", p.violet)]
        .into_iter()
        .enumerate()
    {
        let y = 123 + 28 * i as i16;
        if !c.overlaps(rect(229, y - 19, 250, 28)) {
            continue;
        }
        c.text(244, y, Number, ink, axis);
        if let Some(m) = s.motion {
            if c.area.x < 360 {
                c.right(343, y, Number, p.text, signed(m.accel_mg[i], 3).text());
            }
            if c.area.x + c.area.w > 371 {
                c.right(
                    459,
                    y,
                    Number,
                    p.text,
                    signed(m.gyro_mdps[i] / 100, 1).text(),
                );
            }
        } else {
            c.center(312, y, Mono, p.secondary, "--");
            c.center(422, y, Mono, p.secondary, "--");
        }
    }
}

fn resources(c: &mut Canvas, p: Palette, b: &BoardInfo, s: &Snapshot) {
    // Static SRAM includes the reserved OS heap. The centre bar details that
    // sub-allocation, independently of the two linker-derived image sizes.
    for (i, (name, used, total, color)) in [
        ("静态 RAM", b.static_ram, b.ram_total, p.blue),
        ("堆内存", s.heap_used, s.heap_total, p.accent),
        ("Flash", b.flash_used, b.flash_total, p.violet),
    ]
    .into_iter()
    .enumerate()
    {
        let x = 16 + i as i16 * 155;
        if !c.overlaps(rect(x, 197, 138, 81)) {
            continue;
        }
        c.text(x, 220, Label, p.secondary, name);
        let kib = (used.saturating_mul(10) + 512) / 1024;
        if total != 0 {
            let alert = if i == 1 && used >= total * 9 / 10 {
                Some(p.alarm)
            } else if i == 1 && used >= total * 4 / 5 {
                Some(p.warn)
            } else {
                None
            };
            c.text(
                x,
                245,
                Mono,
                alert.unwrap_or(p.text),
                line!("{}.{}/{} KiB", kib / 10, kib % 10, total / 1024).text(),
            );
            let w = (used.min(total) * 137 / total) as i16;
            c.round(rect(x, 258, 137, 6), 3, p.muted);
            if w > 0 {
                c.round(rect(x, 258, w, 6), 3, alert.unwrap_or(color));
            }
        } else {
            c.text(x, 245, Mono, p.secondary, "--");
        }
    }
}
fn footer(c: &mut Canvas, p: Palette, b: &BoardInfo, cfg: Config, s: &Snapshot) {
    let (status, col) = match s.watchdog {
        Some(true) => ("看门狗正常", p.accent),
        Some(false) => ("看门狗异常", p.alarm),
        None => ("看门狗关闭", p.secondary),
    };
    c.dot(19, 300, 4, col);
    c.text(32, 306, Label, p.text, status);
    c.text(
        137,
        306,
        Label,
        p.secondary,
        line!("任务 {}/{}", s.tasks, s.task_limit).text(),
    );
    c.text(241, 306, Mono, p.secondary, cfg.clock);
    c.right(
        465,
        306,
        Mono,
        if b.nor.is_some() { p.secondary } else { p.warn },
        if b.nor.is_some() {
            "NOR 16 MiB"
        } else {
            "NOR offline"
        },
    );
}
pub(super) fn live(
    c: &mut Canvas,
    b: &BoardInfo,
    cfg: Config,
    s: &Snapshot,
    secs: u32,
    highlight: u8,
) {
    let p = if s.dark { NIGHT } else { DAY };
    c.pixels.fill(p.bg);
    if c.area.y < 44 {
        header(c, p, s, secs);
    }
    if c.overlaps(rect(0, 44, 480, 151)) {
        c.fill(rect(0, 44, 480, 151), p.surface);
        if c.area.x < 227 {
            controls(c, p, s, highlight);
        }
        c.fill(rect(226, 57, 1, 124), p.line);
        if c.area.x + c.area.w > 228 {
            motion(c, p, s);
        }
    }
    if c.overlaps(rect(0, 195, 480, 85)) {
        resources(c, p, b, s);
    }
    if c.overlaps(rect(0, 280, 480, 40)) {
        c.fill(rect(0, 280, 480, 40), p.surface);
        footer(c, p, b, cfg, s);
    }
}
