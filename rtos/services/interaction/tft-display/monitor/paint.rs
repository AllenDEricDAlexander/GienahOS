use super::{
    canvas::{
        rect, rgb, Canvas,
        Font::{Brand, Clock, Label, Mono, Number},
        Line, Rect,
    },
    controls::{
        self as layout, ALARM_H_MINUS, ALARM_H_PLUS, ALARM_M_MINUS, ALARM_M_PLUS, ALARM_TOGGLE,
        BRIGHT_MINUS, BRIGHT_PLUS, CALIBRATE, CLOCK_CANCEL, CLOCK_CARD, CLOCK_SAVE, CLOCK_SET,
        EDIT_FIELDS, KNOB, MODES, RUN, THEMES, VISION_ENROLL, VISION_TOGGLE, VISION_VIEWPORT,
    },
    BoardInfo, BrightnessStore, Config, Controls, InputMode, LinkView, Page, Snapshot, Theme,
    VisionView, LINES,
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

fn header(c: &mut Canvas, p: Palette, s: &Snapshot, secs: u32, simulated: bool) {
    if c.area.x < 165 {
        brand(c, p);
    }
    if s.panel.touch_limited {
        c.center(260, 28, Label, p.warn, "触摸异常 按0.4s切换");
    } else if let Some(link) = &s.link {
        for (x, label, (text, ink)) in [
            (193, "UART", uart_state(p, link, true)),
            (
                252,
                network_name(simulated),
                gateway_state(p, link, link.wifi, true),
            ),
            (313, "MQTT", gateway_state(p, link, link.mqtt, true)),
        ] {
            c.center(x, 17, Mono, p.secondary, label);
            c.center(x, 35, Label, ink, text);
        }
    } else if c.overlaps(rect(180, 0, 155, 44)) {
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
        if let Some(t) = s.panel.datetime {
            c.right(
                465,
                20,
                Number,
                p.text,
                line!("{:02}:{:02}:{:02}", t.hour, t.minute, t.second).text(),
            );
            c.right(
                465,
                37,
                Mono,
                p.secondary,
                line!("{:04}-{:02}-{:02}", t.year, t.month, t.day).text(),
            );
        } else {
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
                20,
                if secs < 360000 { Number } else { Mono },
                p.text,
                elapsed.text(),
            );
            c.right(465, 37, Label, p.secondary, "运行时间");
        }
    }
}

fn controls(c: &mut Canvas, p: Palette, s: &Snapshot, highlight: u8) {
    if c.overlaps(rect(0, 45, 227, 37)) {
        if s.link.is_some() {
            c.text(16, 70, Label, p.secondary, "光照");
            if let Some(level) = s.light {
                c.right(139, 70, Number, p.text, line!("{level}%").text());
            } else {
                c.right(139, 70, Label, p.warn, "离线");
            }
        } else {
            c.text(16, 70, Label, p.text, "板载外设");
        }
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
        if !c.overlaps(rect(x, 197, 138, 51)) {
            continue;
        }
        c.text(x, 212, Label, p.secondary, name);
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
                233,
                Mono,
                alert.unwrap_or(p.text),
                line!("{}.{}/{} KiB", kib / 10, kib % 10, total / 1024).text(),
            );
            let w = (used.min(total) * 137 / total) as i16;
            c.round(rect(x, 240, 137, 6), 3, p.muted);
            if w > 0 {
                c.round(rect(x, 240, w, 6), 3, alert.unwrap_or(color));
            }
        } else {
            c.text(x, 233, Mono, p.secondary, "--");
        }
    }
}
fn temperature(value: i32) -> Line {
    let n = value.unsigned_abs();
    line!(
        "{}{}.{:01}°C",
        if value < 0 { "-" } else { "" },
        n / 100,
        n / 10 % 10
    )
}

fn status(c: &mut Canvas, p: Palette, b: &BoardInfo, cfg: Config, s: &Snapshot) {
    let temp = s.panel.mcu_temp_centi_c.map_or_else(
        || line!("MCU --"),
        |value| line!("MCU {}", temperature(value).text()),
    );
    c.text(16, 268, Mono, p.secondary, temp.text());

    c.text(
        132,
        268,
        Label,
        p.secondary,
        line!("任务 {}/{}", s.tasks, s.task_limit).text(),
    );
    let (status, col) = match s.watchdog {
        Some(true) => ("看门狗正常", p.accent),
        Some(false) => ("看门狗异常", p.alarm),
        None => ("看门狗关闭", p.secondary),
    };
    c.dot(207, 262, 3, col);
    c.text(217, 268, Label, p.text, status);
    // Fixed right edges and compact units keep the clock and NOR status
    // independent even on QEMU's longer 12.5 MHz label.
    let clock = match cfg.clock {
        "12.5 MHz" => "12.5MHz",
        "72 MHz" => "72MHz",
        "8 MHz" => "8MHz",
        "-- MHz" => "--MHz",
        other => other,
    };
    c.right(365, 268, Mono, p.secondary, clock);
    if b.nor.is_some() {
        c.right(465, 268, Mono, p.secondary, "NOR 16MiB");
    } else {
        c.right(465, 268, Label, p.warn, "NOR 离线");
    }
}

fn button(c: &mut Canvas, p: Palette, r: Rect, label: &str, selected: bool) {
    draw_button(
        c,
        r,
        label,
        (u8::from(p.bg == NIGHT.bg) << 1) | u8::from(selected),
    );
}

#[inline(never)]
fn draw_button(c: &mut Canvas, r: Rect, label: &str, flags: u8) {
    if !c.overlaps(r) {
        return;
    }
    let p = if flags & 2 != 0 { &NIGHT } else { &DAY };
    let selected = flags & 1 != 0;
    c.round(r, 6, if selected { p.accent } else { p.line });
    c.round(
        rect(r.x + 1, r.y + 1, r.w - 2, r.h - 2),
        5,
        if selected { p.tint } else { p.bg },
    );
    c.center(
        r.x + r.w / 2,
        r.y + r.h / 2 + 5,
        Label,
        if selected { p.accent } else { p.text },
        label,
    );
}

fn navigation(c: &mut Canvas, p: Palette, page: Page, link: bool) {
    c.fill(rect(0, 278, 480, 42), p.surface);
    c.fill(rect(0, 278, 480, 1), p.line);
    for &(r, target, text) in layout::navigation(link) {
        let editing = page == Page::EditClock && target == Page::Clock;
        let cam = page == Page::Vision && target == Page::Communication;
        button(
            c,
            p,
            r,
            if editing {
                "校时"
            } else if cam {
                "CAM"
            } else {
                text
            },
            page == target || editing || cam,
        );
    }
}

fn link_state(p: Palette, value: Option<bool>) -> (&'static str, u16) {
    match value {
        Some(true) => ("在线", p.accent),
        Some(false) => ("离线", p.warn),
        None => ("未知", p.secondary),
    }
}

fn uart_state(p: Palette, link: &LinkView, compact: bool) -> (&'static str, u16) {
    if link.online {
        (if compact { "在线" } else { "通信正常" }, p.accent)
    } else if link.age_s.is_none() {
        (if compact { "等待" } else { "等待握手" }, p.secondary)
    } else {
        ("离线", p.warn)
    }
}

fn gateway_state(
    p: Palette,
    link: &LinkView,
    value: Option<bool>,
    compact: bool,
) -> (&'static str, u16) {
    if value.is_none() && link.online {
        if link.gateway_report_stale() {
            (if compact { "超时" } else { "状态超时" }, p.warn)
        } else {
            (if compact { "等待" } else { "等待状态" }, p.secondary)
        }
    } else {
        link_state(p, value)
    }
}

fn network_name(simulated: bool) -> &'static str {
    if simulated {
        "NET"
    } else {
        "Wi-Fi"
    }
}

fn communication(c: &mut Canvas, p: Palette, link: &LinkView, simulated: bool) {
    // Each refresh group has its own boundary, shared with the dirty
    // rectangles in Monitor::begin.
    if c.overlaps(rect(0, 44, 480, 72)) {
        c.fill(rect(0, 44, 480, 72), p.surface);
        for (index, (name, (state, ink))) in [
            ("UART", uart_state(p, link, false)),
            (
                network_name(simulated),
                gateway_state(p, link, link.wifi, false),
            ),
            ("MQTT", gateway_state(p, link, link.mqtt, false)),
        ]
        .into_iter()
        .enumerate()
        {
            let x = 16 + index as i16 * 156;
            if index != 0 {
                c.fill(rect(x - 7, 52, 1, 56), p.line);
            }
            c.text(x, 66, Label, p.secondary, name);
            c.right(x + 137, 66, Label, ink, state);
            match index {
                0 => {
                    let age = link
                        .age_s
                        .map_or_else(|| line!("等待握手"), |s| line!("心跳 {}s", s.min(999_999)));
                    let rtt = link.rtt_ms.map_or_else(
                        || line!("RTT --"),
                        |rtt| line!("RTT {}ms", rtt.min(999_999)),
                    );
                    c.text(x, 88, Label, p.secondary, age.text());
                    c.text(x, 107, Mono, p.text, rtt.text());
                }
                1 => {
                    if simulated {
                        c.text(x, 99, Label, p.text, "QEMU 有线");
                    } else {
                        // The gateway reports no signal reading for an
                        // unavailable or unmeasured radio. Never print a
                        // sentinel as a plausible physical signal strength.
                        let rssi = link
                            .rssi
                            .filter(|rssi| *rssi != i8::MIN)
                            .map_or_else(|| line!("RSSI --"), |rssi| line!("{rssi} dBm"));
                        c.text(x, 99, Mono, p.text, rssi.text());
                    }
                }
                _ => {
                    let age = link
                        .gateway_age_s
                        .map_or_else(|| line!("状态 --"), |s| line!("状态 {}s", s.min(999_999)));
                    c.text(x, 99, Label, p.secondary, age.text());
                }
            }
        }
        c.fill(rect(0, 115, 480, 1), p.line);
    }

    if c.overlaps(rect(0, 116, 480, 100)) {
        // Use the same metric ordering as LinkView::metrics for partial
        // updates. Exact counters remain available in `link status`.
        let labels = [
            "RX 帧", "TX 帧", "CRC", "RX B", "TX B", "格式", "执行", "重复", "溢出", "重试",
            "超时", "旧帧",
        ];
        for (i, (label, value)) in labels.into_iter().zip(link.metrics()).enumerate() {
            let x = 16 + 156 * (i % 3) as i16;
            let y = 137 + (i / 3) as i16 * 25;
            let text = value.map_or_else(|| line!("--"), number_or_short);
            let alert = matches!(i, 2 | 5 | 8 | 10 | 11) && value.is_some_and(|n| n != 0);
            c.text(x, y, Label, p.secondary, label);
            c.right(
                x + 137,
                y,
                Mono,
                if alert { p.warn } else { p.text },
                text.text(),
            );
        }
    }

    if c.overlaps(rect(0, 216, 480, 62)) {
        c.fill(rect(0, 216, 480, 62), p.surface);
        c.fill(rect(0, 216, 480, 1), p.line);
        c.text(16, 236, Label, p.secondary, "最近通信");
        c.text(16, 255, Label, p.secondary, "开机分:秒");
        for (i, event) in link.recent.iter().enumerate() {
            let Some(event) = event else { continue };
            let y = 233 + i as i16 * 20;
            let (label, ink) = event_label(p, event.kind, simulated);
            // Monotonic timestamps are minutes:seconds since this boot.
            let stamp = line!("{}:{:02}", event.at_s / 60, event.at_s % 60);
            c.text(103, y, Mono, p.secondary, stamp.text());
            c.text(185, y, Label, ink, label);
            if event.seq != 0 {
                c.right(365, y, Mono, p.text, line!("#{}", event.seq).text());
            }
            let value = match event.kind {
                "SET" | "DUPLICATE" | "REJECTED" => Some(if event.value <= 100 {
                    line!("{}%", event.value)
                } else {
                    line!("--")
                }),
                "ONLINE" => Some(line!("S{}", number_or_short(event.value).text())),
                "OFFLINE" | "MQTT_UP" | "MQTT_DOWN" | "WIFI_UP" | "WIFI_DOWN" => None,
                "TX_BUSY" => Some(line!("0x{:02X}", event.value)),
                "CRC" | "FORMAT" | "OVERFLOW" | "STALE" => {
                    Some(line!("{}次", number_or_short(event.value).text()))
                }
                _ => Some(number_or_short(event.value)),
            };
            if let Some(value) = value {
                c.right(465, y, Label, p.text, value.text());
            }
        }
        if link.recent.iter().all(Option::is_none) {
            c.text(110, 238, Label, p.secondary, "等待连接");
        }
    }
}

fn event_label(p: Palette, kind: &str, simulated: bool) -> (&'static str, u16) {
    match kind {
        "ONLINE" => ("UART 连接", p.accent),
        "OFFLINE" => ("UART 断开", p.warn),
        "SET" => ("亮度已应用", p.accent),
        "REJECTED" => ("指令拒绝", p.warn),
        "DUPLICATE" => ("重复指令", p.secondary),
        "CRC" => ("CRC 校验", p.warn),
        "FORMAT" => ("格式错误", p.warn),
        "OVERFLOW" => ("接收溢出", p.warn),
        "STALE" => ("旧帧丢弃", p.warn),
        "TX_BUSY" => ("发送繁忙", p.warn),
        "TIMEOUT" => ("指令超时", p.warn),
        "MQTT_UP" => ("MQTT 连接", p.accent),
        "MQTT_DOWN" => ("MQTT 断开", p.warn),
        "WIFI_UP" if simulated => ("NET 连接", p.accent),
        "WIFI_DOWN" if simulated => ("NET 断开", p.warn),
        "WIFI_UP" => ("Wi-Fi 连接", p.accent),
        "WIFI_DOWN" => ("Wi-Fi 断开", p.warn),
        _ => ("通信事件", p.secondary),
    }
}

fn number_or_short(n: u32) -> Line {
    if n >= 1_000_000 {
        line!("{}k", n / 1000)
    } else {
        line!("{n}")
    }
}

fn lights(c: &mut Canvas, p: Palette, s: &Snapshot) {
    let panel = &s.panel;

    c.fill(rect(0, 44, 480, 179), p.surface);
    c.fill(rect(178, 50, 1, 166), p.line);

    c.text(16, 60, Label, p.text, "RGB 5x5");
    if c.overlaps(rect(16, 65, 150, 125)) {
        for (i, color) in panel.matrix.iter().copied().enumerate() {
            let x = 34 + 27 * (i % 5) as i16;
            let y = 77 + 25 * (i / 5) as i16;
            c.round(rect(x - 10, y - 10, 21, 21), 5, p.line);
            c.round(
                rect(x - 9, y - 9, 19, 19),
                4,
                if color == 0 { p.bg } else { color },
            );
        }
    }
    c.text(16, 201, Label, p.secondary, "LED 8");
    if c.overlaps(rect(16, 207, 158, 15)) {
        for i in 0..8 {
            let x = 22 + 20 * i;
            c.dot(
                x,
                215,
                5,
                if panel.lights & (1 << i) != 0 {
                    p.accent
                } else {
                    p.muted
                },
            );
        }
    }

    c.text(188, 60, Label, p.text, "灯效模式");
    for (i, (r, label)) in MODES.into_iter().enumerate() {
        button(c, p, r, label, usize::from(panel.mode) == i);
    }
    button(
        c,
        p,
        RUN,
        if panel.running { "暂停" } else { "继续" },
        !panel.running,
    );

    button(c, p, BRIGHT_MINUS, "-", false);
    button(c, p, BRIGHT_PLUS, "+", false);
    if c.overlaps(rect(238, 141, 180, 34)) {
        let level = panel.brightness.min(100);
        c.text(240, 158, Label, p.text, line!("亮度 {level}%").text());
        let (store, ink) = match panel.brightness_store {
            BrightnessStore::Pending => ("待保存", p.secondary),
            BrightnessStore::Saving => ("保存中", p.secondary),
            BrightnessStore::Saved => ("已保存", p.accent),
            BrightnessStore::Error => ("存储异常", p.warn),
            BrightnessStore::RamOnly => ("RAM", p.warn),
            BrightnessStore::KnobLive => ("旋钮联动", p.secondary),
            BrightnessStore::Default => ("未保存", p.secondary),
        };
        c.right(417, 158, Label, ink, store);
        c.round(rect(240, 166, 177, 6), 3, p.muted);
        if level > 0 {
            c.round(rect(240, 166, i16::from(level) * 177 / 100, 6), 3, p.accent);
        }
    }

    let theme = if s.automatic {
        Theme::Auto
    } else if s.dark {
        Theme::Dark
    } else {
        Theme::Light
    };
    for (r, option, label) in THEMES {
        button(c, p, r, label, theme == option);
    }

    if c.overlaps(rect(0, 223, 480, 55)) {
        c.text(
            16,
            245,
            Label,
            p.secondary,
            match panel.input_mode {
                InputMode::Off => "PA1 关闭",
                InputMode::Potentiometer => "PA1 ADC",
                InputMode::Touch => "PA1 触摸键",
            },
        );
        let value = match panel.input_mode {
            InputMode::Potentiometer => panel
                .potentiometer
                .map_or_else(|| line!("--"), |v| line!("电位器 {}%", v.min(100))),
            InputMode::Touch if panel.touch_pressed => line!("已按下"),
            InputMode::Touch => line!("空闲"),
            InputMode::Off => line!(""),
        };
        c.text(
            117,
            245,
            Label,
            if panel.touch_pressed {
                p.accent
            } else {
                p.text
            },
            value.text(),
        );
        c.text(16, 266, Label, p.secondary, "IR");
        let code = panel
            .ir_code
            .map_or_else(|| line!("--"), |code| line!("0x{code:08X}"));
        c.text(55, 266, Mono, p.text, code.text());
        match panel.input_mode {
            InputMode::Potentiometer => button(
                c,
                p,
                KNOB,
                if panel.knob_linked {
                    "旋钮联动 开启"
                } else {
                    "旋钮联动 关闭"
                },
                panel.knob_linked,
            ),
            InputMode::Touch => c.center(387, 258, Label, p.secondary, "轻触板载键切换"),
            InputMode::Off => {}
        }
    }
}

fn clock(c: &mut Canvas, p: Palette, panel: &Controls) {
    if c.overlaps(CLOCK_CARD) {
        c.round(CLOCK_CARD, 8, p.surface);
        c.text(24, 70, Label, p.secondary, "RTC 本地时间");
        button(c, p, CLOCK_SET, "校时", true);
        if let Some(t) = panel.datetime {
            let weekday = match t.weekday {
                1 => "MON",
                2 => "TUE",
                3 => "WED",
                4 => "THU",
                5 => "FRI",
                6 => "SAT",
                7 => "SUN",
                _ => "--",
            };
            c.right(
                454,
                70,
                Mono,
                p.secondary,
                line!("{:04}-{:02}-{:02} {}", t.year, t.month, t.day, weekday).text(),
            );
            c.center(
                240,
                117,
                Clock,
                p.text,
                line!("{:02}:{:02}:{:02}", t.hour, t.minute, t.second).text(),
            );
        } else {
            c.right(454, 70, Label, p.warn, "RTC 未同步");
            c.center(240, 117, Clock, p.secondary, "--:--:--");
        }
    }
    if c.overlaps(rect(12, 140, 456, 130)) {
        c.round(rect(12, 140, 456, 130), 8, p.surface);
        c.text(24, 159, Label, p.text, "闹钟");
        let (message, color) = if panel.pending_alarm {
            ("正在响铃", p.alarm)
        } else if panel.alarm_enabled {
            ("开启", p.accent)
        } else {
            ("关闭", p.secondary)
        };
        c.right(454, 159, Label, color, message);
        for (r, label) in [
            (ALARM_H_MINUS, "-"),
            (ALARM_H_PLUS, "+"),
            (ALARM_M_MINUS, "-"),
            (ALARM_M_PLUS, "+"),
        ] {
            button(c, p, r, label, false);
        }
        if let Some((h, m)) = panel.alarm {
            c.center(107, 190, Number, p.text, line!("{h:02}").text());
            c.center(372, 190, Number, p.text, line!("{m:02}").text());
        } else {
            c.center(107, 190, Number, p.secondary, "--");
            c.center(372, 190, Number, p.secondary, "--");
        }
        c.center(240, 190, Number, p.secondary, ":");
        button(
            c,
            p,
            ALARM_TOGGLE,
            if panel.pending_alarm {
                "静音"
            } else if panel.alarm_enabled {
                "关闭闹钟"
            } else {
                "开启闹钟"
            },
            panel.alarm_enabled,
        );
        button(c, p, CALIBRATE, "触摸校准", false);
    }
}

fn step_button(c: &mut Canvas, p: Palette, r: Rect, plus: bool) {
    if !c.overlaps(r) {
        return;
    }
    button(c, p, r, "", false);
    let x = r.x + r.w / 2;
    let y = r.y + r.h / 2;
    c.fill(rect(x - 8, y - 1, 16, 2), p.text);
    if plus {
        c.fill(rect(x - 1, y - 8, 2, 16), p.text);
    }
}

fn edit_clock(c: &mut Canvas, p: Palette, panel: &Controls) {
    let values = panel.edit_time.map(|time| time.fields());
    for (i, field) in EDIT_FIELDS.iter().enumerate() {
        let r = field.card;
        if !c.overlaps(r) {
            continue;
        }
        c.round(r, 8, p.surface);
        c.center(r.x + r.w / 2, r.y + 17, Label, p.secondary, field.label);
        let value = match values {
            Some(values) if i == 0 => line!("{:04}", values[i]),
            Some(values) => line!("{:02}", values[i]),
            None if i == 0 => line!("----"),
            None => line!("--"),
        };
        c.center(
            r.x + r.w / 2,
            r.y + 47,
            Clock,
            if values.is_some() {
                p.text
            } else {
                p.secondary
            },
            value.text(),
        );
        step_button(c, p, field.minus, false);
        step_button(c, p, field.plus, true);
    }
    button(c, p, CLOCK_CANCEL, "取消", false);
    button(c, p, CLOCK_SAVE, "保存时间", values.is_some());
}

fn calibration(c: &mut Canvas, p: Palette, index: u8) {
    c.center(240, 144, Label, p.text, "触摸校准");
    c.center(240, 180, Label, p.secondary, "请轻按十字中心");
    c.center(
        240,
        205,
        Number,
        p.accent,
        line!("{}/4", u16::from(index) + 1).text(),
    );
    if let Some((x, y)) = layout::calibration_target(index) {
        let (x, y) = (x as i16, y as i16);
        c.dot(x, y, 16, p.accent);
        c.dot(x, y, 13, p.bg);
        c.fill(rect(x - 20, y, 41, 1), p.accent);
        c.fill(rect(x, y - 20, 1, 41), p.accent);
    }
}

fn rgb332_to_565(px: u8) -> u16 {
    let r3 = (px >> 5) & 0x07;
    let g3 = (px >> 2) & 0x07;
    let b2 = px & 0x03;
    let r5 = (r3 << 2) | (r3 >> 1);
    let g6 = (g3 << 3) | g3;
    let b5 = (b2 << 3) | (b2 << 1) | (b2 >> 1);
    (u16::from(r5) << 11) | (u16::from(g6) << 5) | u16::from(b5)
}

fn vision(c: &mut Canvas, p: Palette, v: &VisionView) {
    let left_card = rect(12, 48, 244, 188);
    if c.overlaps(left_card) {
        c.round(left_card, 8, p.surface);
        let vp = VISION_VIEWPORT;
        if c.overlaps(vp) {
            let mut drew_pixels = false;
            if v.online {
                if let Some(reader) = v.rows {
                    let y0 = c.area.y.max(vp.y);
                    let y1 = (c.area.y + c.area.h).min(vp.y + vp.h);
                    let x0 = c.area.x.max(vp.x);
                    let x1 = (c.area.x + c.area.w).min(vp.x + vp.w);
                    if y1 > y0 && x1 > x0 {
                        let mut cached_ry = u8::MAX;
                        let mut row_buf = [0u8; 80];
                        let mut row_ok = false;
                        for py in y0..y1 {
                            let ry = ((py - vp.y) / 3) as u8;
                            if ry != cached_ry {
                                cached_ry = ry;
                                row_ok = reader.0(ry, &mut row_buf);
                            }
                            if !row_ok {
                                break;
                            }
                            drew_pixels = true;
                            let dst_row = ((py - c.area.y) * c.area.w) as usize;
                            for px in x0..x1 {
                                let rx = ((px - vp.x) / 3) as usize;
                                c.pixels[dst_row + (px - c.area.x) as usize] =
                                    rgb332_to_565(row_buf[rx]);
                            }
                        }
                    }
                }
            }
            if !drew_pixels {
                c.fill(vp, NIGHT.bg);
                c.fill(rect(vp.x, vp.y + 90, vp.w, 1), NIGHT.line);
                c.fill(rect(vp.x + 120, vp.y, 1, vp.h), NIGHT.line);
                c.center(
                    vp.x + vp.w / 2,
                    vp.y + vp.h / 2 - 4,
                    Mono,
                    NIGHT.secondary,
                    "OV7725 80x60 RGB332",
                );
                c.center(
                    vp.x + vp.w / 2,
                    vp.y + vp.h / 2 + 18,
                    Label,
                    if v.online { NIGHT.accent } else { NIGHT.warn },
                    if v.online {
                        "等待接收帧"
                    } else {
                        "等待连接"
                    },
                );
            } else if let Some([bx, by, bw, bh]) = v.box_rect {
                let fx = vp.x + i16::from(bx) * 3;
                let fy = vp.y + i16::from(by) * 3;
                let fw = (i16::from(bw) * 3).max(6).min(vp.x + vp.w - fx);
                let fh = (i16::from(bh) * 3).max(6).min(vp.y + vp.h - fy);
                let box_color = match v.status {
                    2 => p.accent,
                    3 => p.alarm,
                    4 | 5 => p.blue,
                    _ => p.warn,
                };
                for edge in [
                    rect(fx, fy, fw, 2),
                    rect(fx, fy + fh - 2, fw, 2),
                    rect(fx, fy, 2, fh),
                    rect(fx + fw - 2, fy, 2, fh),
                ] {
                    c.fill(edge, box_color);
                }
            }
        }
    }

    let right_card = rect(264, 48, 204, 188);
    if c.overlaps(right_card) {
        c.round(right_card, 8, p.surface);
        c.text(274, 68, Label, p.text, "CAM 监测");
        c.right(
            458,
            68,
            Label,
            if v.online { p.accent } else { p.warn },
            if v.online { "在线" } else { "离线" },
        );
        c.fill(rect(274, 76, 184, 1), p.line);

        let id_buf;
        let (id_str, id_color) = if !v.online {
            ("离线", p.secondary)
        } else {
            match v.status {
                2 | 5 => {
                    id_buf = line!("ID s{}", u32::from(v.uid));
                    (id_buf.text(), p.accent)
                }
                3 => ("未知", p.alarm),
                1 => ("正常", p.warn),
                4 => {
                    id_buf = line!("ENROLL {}/6", u32::from(v.enroll_step));
                    (id_buf.text(), p.blue)
                }
                _ => ("未检测到", p.secondary),
            }
        };
        c.text(274, 98, Label, p.secondary, "状态");
        c.right(458, 98, Label, id_color, id_str);

        let mode_str = ["IDLE", "DETECT", "RECOG", "ENROLL"]
            .get(usize::from(v.mode))
            .copied()
            .unwrap_or("--");
        c.text(274, 122, Label, p.secondary, "模式");
        c.right(458, 122, Mono, p.text, mode_str);

        if v.online && v.dist > 0 {
            c.text(
                274,
                146,
                Mono,
                p.secondary,
                line!("DIST {}", u32::from(v.dist)).text(),
            );
        } else {
            c.text(274, 146, Mono, p.secondary, "DIST --");
        }
        c.right(
            458,
            146,
            Mono,
            p.text,
            line!("DB {}", u32::from(v.db_count)).text(),
        );

        c.text(
            274,
            170,
            Mono,
            p.secondary,
            line!(
                "FPS {}.{}",
                u32::from(v.fps_tenths / 10),
                u32::from(v.fps_tenths % 10)
            )
            .text(),
        );
        c.right(
            458,
            170,
            Mono,
            p.text,
            line!("#{}", u32::from(v.frame_id)).text(),
        );

        let paused = v.mode == 0;
        button(
            c,
            p,
            VISION_TOGGLE,
            if paused { "继续" } else { "暂停" },
            paused,
        );
        button(c, p, VISION_ENROLL, "ENROLL +", v.mode == 3);
    }

    let footer = rect(12, 240, 456, 32);
    if c.overlaps(footer) {
        c.round(footer, 6, p.surface);
        c.text(24, 261, Mono, p.secondary, "USART2 230400 / RGB332 80x60");
        c.right(
            456,
            261,
            Label,
            p.text,
            line!("接收帧 {}", v.rx_frames).text(),
        );
    }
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
    if let Some(index) = s.panel.calibration {
        calibration(c, p, index);
        return;
    }
    if c.area.y < 44 {
        header(c, p, s, secs, b.simulated);
    }
    if c.overlaps(rect(0, 44, 480, 234)) {
        match s.panel.page {
            Page::Overview => {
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
                if c.overlaps(rect(0, 195, 480, 53)) {
                    resources(c, p, b, s);
                }
                if c.overlaps(rect(0, 248, 480, 30)) {
                    status(c, p, b, cfg, s);
                }
            }
            Page::Communication => communication(c, p, &s.link.unwrap_or_default(), b.simulated),
            Page::Vision => vision(c, p, &s.vision.unwrap_or_default()),
            Page::Lights => lights(c, p, s),
            Page::Clock => clock(c, p, &s.panel),
            Page::EditClock => edit_clock(c, p, &s.panel),
        }
    }
    if c.overlaps(rect(0, 278, 480, 42)) {
        navigation(c, p, s.panel.page, s.link.is_some());
    }
}
