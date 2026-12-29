//! Virtual Z400 peripherals. Only this adapter sees injected shell values.
use core::{
    fmt::Write,
    sync::atomic::{AtomicBool, AtomicU16, AtomicU32, Ordering},
};
use gienah_os::{
    prelude::HalError,
    resource::{self, Access, Lease, Owner, Resource},
};
use gienah_panel::{
    inputs::{CpuTemperature, ExtraInputs, IrFrame, Pa1Mode},
    peripherals::{LightOutputs, TouchSample, TouchScreen},
};
use gienah_stm32f1_hal::GpioPort::{A, B};

pub use gienah_panel::rtc::SoftwareClock as Rtc;

const NO_IR: u16 = 0x100;
static POT_RAW: AtomicU16 = AtomicU16::new(2048);
static CAP_DOWN: AtomicBool = AtomicBool::new(false);
static IR: AtomicU16 = AtomicU16::new(NO_IR);
// Zero is released. Bit 31 injects the X/Z saturation seen on the real panel.
const RAIL: u32 = 1 << 31;
static POSITION: AtomicU32 = AtomicU32::new(0);

struct ClaimedIr {
    _pin: Lease,
    _irq: Lease,
    _timer: Lease,
}
impl ClaimedIr {
    fn new() -> Result<Self, HalError> {
        Ok(Self {
            _pin: resource::claim_unique(Resource::Pin(B.pin(9)), Owner::BOARD)?,
            _irq: resource::claim_unique(Resource::Irq(23), Owner::BOARD)?,
            _timer: resource::claim_unique(Resource::Timer(4), Owner::BOARD)?,
        })
    }
}

struct ClaimedTouch {
    _pin: Lease,
    _timer: Lease,
}
impl ClaimedTouch {
    fn new() -> Result<Self, HalError> {
        let pin = resource::claim_unique(Resource::Pin(A.pin(1)), Owner::BOARD)?;
        let timer = resource::claim_unique(Resource::Timer(5), Owner::BOARD)?;
        // This is the same pin lease the OS PWM adapter requests. Verify the
        // simulated mode cannot share PA1 with a live PWM output.
        assert!(matches!(
            resource::claim(Resource::Pin(A.pin(1)), Owner::PWM, Access::Exclusive),
            Err(HalError::Busy)
        ));
        Ok(Self {
            _pin: pin,
            _timer: timer,
        })
    }
}

pub struct Inputs {
    mode: Pa1Mode,
    ir: Option<ClaimedIr>,
    touch: Option<ClaimedTouch>,
}

impl Inputs {
    pub(super) fn new() -> Self {
        Self {
            mode: Pa1Mode::Potentiometer,
            ir: ClaimedIr::new().ok(),
            touch: None,
        }
    }
}

impl ExtraInputs for Inputs {
    fn pa1_mode(&self) -> Pa1Mode {
        self.mode
    }

    fn set_pa1_mode(&mut self, mode: Pa1Mode) -> Result<(), HalError> {
        if self.mode == mode {
            return Ok(());
        }
        if mode == Pa1Mode::Touch {
            // Keep the previous mode when another owner has reserved PA1
            // or TIM5. A failed second claim drops the first automatically.
            self.touch = Some(ClaimedTouch::new()?);
        } else {
            self.touch = None;
        }
        self.mode = mode;
        Ok(())
    }

    fn read_cpu_temperature(&mut self) -> Result<CpuTemperature, HalError> {
        CpuTemperature::from_raw(1747, 1489)
    }

    fn read_potentiometer(&mut self) -> Result<u16, HalError> {
        if self.mode != Pa1Mode::Potentiometer {
            return Err(HalError::Unsupported);
        }
        let _pin = resource::claim(Resource::Pin(A.pin(1)), Owner::BOARD, Access::Exclusive)?;
        Ok(POT_RAW.load(Ordering::Relaxed))
    }

    fn read_touch(&mut self) -> Result<bool, HalError> {
        self.touch.as_ref().ok_or(HalError::Unsupported)?;
        Ok(CAP_DOWN.load(Ordering::Relaxed))
    }

    fn touch_diagnostics(&self) -> Option<(u32, u32)> {
        self.touch.as_ref()?;
        let cycles = if CAP_DOWN.load(Ordering::Relaxed) {
            350
        } else {
            150
        };
        Some((cycles, 150))
    }

    fn ir_online(&self) -> bool {
        self.ir.is_some()
    }

    fn poll_ir(&mut self) -> Option<IrFrame> {
        self.ir.as_ref()?;
        let command = IR.swap(NO_IR, Ordering::Relaxed);
        (command != NO_IR).then_some(IrFrame {
            address: 0,
            command: command as u8,
            extended: false,
            repeat: false,
        })
    }
}

pub struct Touch;
impl TouchScreen for Touch {
    const DEFAULT_POINTS: [(u16, u16); 4] = [(840, 3490), (840, 550), (2920, 550), (2920, 3490)];

    fn sample(&mut self) -> TouchSample {
        let position = POSITION.load(Ordering::Relaxed);
        if position == 0 {
            TouchSample::Up
        } else if position & RAIL != 0 {
            TouchSample::from_contact(gienah_os::drivers::xpt2046::Contact {
                x: 4091,
                y: position as u16,
                z1: 4087,
                z2: 4091,
            })
        } else {
            TouchSample::Down(position as u16, (position >> 16) as u16)
        }
    }
}

pub struct Lights;
impl LightOutputs for Lights {
    fn write(&mut self, pixels: &[[u8; 3]; 25], bar: u8) -> Result<(), HalError> {
        if pixels.iter().flatten().any(|&channel| channel > 24) {
            return Err(HalError::InvalidChannel);
        }
        core::hint::black_box((pixels, bar));
        Ok(())
    }
}

fn touch_point(args: &str) -> Option<(u16, u16)> {
    let mut tokens = args.split_whitespace();
    let x = tokens.next()?.parse::<u16>().ok()?;
    let y = tokens.next()?.parse::<u16>().ok()?;
    (tokens.next().is_none() && x < 480 && y < 320).then_some((x, y))
}

pub(super) fn inject(name: &str, args: &str, out: &mut dyn Write) -> bool {
    match name {
        "touch" => {
            if args == "up" {
                POSITION.store(0, Ordering::Relaxed);
                let _ = writeln!(out, "Simulated touch up");
            } else if let Some(x) = args
                .strip_prefix("rail ")
                .and_then(|x| x.parse::<u16>().ok())
                .filter(|x| *x < 480)
            {
                POSITION.store(RAIL | u32::from(3700 - x * 7), Ordering::Relaxed);
                let _ = writeln!(out, "Simulated touch rail {x}");
            } else if let Some((x, y)) = touch_point(args) {
                let raw_x = 600 + y * 8;
                let raw_y = 3700 - x * 7;
                let word = u32::from(raw_x) | (u32::from(raw_y) << 16);
                POSITION.store(word, Ordering::Relaxed);
                let _ = writeln!(out, "Simulated touch {x} {y}");
            } else {
                let _ = writeln!(out, "Usage: board touch <0..479> <0..319>|rail <0..479>|up");
            }
        }
        "pot" => {
            if let Some(raw) = args.parse::<u16>().ok().filter(|&raw| raw <= 4095) {
                POT_RAW.store(raw, Ordering::Relaxed);
                let _ = writeln!(out, "Simulated pot {raw}");
            } else {
                let _ = writeln!(out, "Usage: board pot <0..4095>");
            }
        }
        "cap" => {
            if matches!(args, "down" | "up") {
                CAP_DOWN.store(args == "down", Ordering::Relaxed);
                let _ = writeln!(out, "Simulated cap {args}");
            } else {
                let _ = writeln!(out, "Usage: board cap <down|up>");
            }
        }
        "ir" => {
            let Some(command) = u8::from_str_radix(args, 16)
                .ok()
                .filter(|_| args.len() == 2 && args.as_bytes().iter().all(u8::is_ascii_hexdigit))
            else {
                let _ = writeln!(out, "Usage: board ir <00..ff>");
                return true;
            };
            if IR
                .compare_exchange(
                    NO_IR,
                    u16::from(command),
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                )
                .is_ok()
            {
                let _ = writeln!(out, "Simulated ir {command:02X}");
            } else {
                let _ = writeln!(out, "Simulated ir Busy");
            }
        }
        _ => return false,
    }
    true
}
