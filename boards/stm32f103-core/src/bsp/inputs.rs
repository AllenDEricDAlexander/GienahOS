//! Z400 ADC1 die temperature, PA1 potentiometer/touch and PB9 NEC input.

use gienah_os::{
    device::{self, DeviceHandle},
    io::IoOptions,
    kernel::{config::TICK_RATE_HZ, tick_count},
    prelude::{HalError, Timeout},
    resource::{self, Lease, Owner, Resource},
};
use gienah_panel::inputs::{CpuTemperature, ExtraInputs, IrFrame, Pa1Mode};
use gienah_stm32f1_hal::{
    inputs::{CapacitiveKey, IrReceiver},
    stm32f1xx_hal::pac::interrupt,
    GpioPort, Stm32Adc1, Stm32Clock,
};

#[interrupt]
fn EXTI9_5() {
    IrReceiver::on_interrupt();
}

// Field declaration order stops the peripheral before releasing its leases.
struct ClaimedIr {
    receiver: IrReceiver,
    last_poll: Option<u32>,
    _pin: Lease,
    _irq: Lease,
    _timer: Lease,
}

impl ClaimedIr {
    fn new(clock: Stm32Clock) -> Result<Self, HalError> {
        let pin = resource::claim_unique(Resource::Pin(GpioPort::B.pin(9)), Owner::BOARD)?;
        let irq = resource::claim_unique(Resource::Irq(23), Owner::BOARD)?;
        let timer = resource::claim_unique(Resource::Timer(4), Owner::BOARD)?;
        // SAFETY: all three resources are exclusive for the lifetime of
        // this wrapper, and EXTI9_5 above is the only interrupt dispatcher.
        let receiver = unsafe { IrReceiver::new(clock)? };
        Ok(Self {
            receiver,
            last_poll: None,
            _pin: pin,
            _irq: irq,
            _timer: timer,
        })
    }

    fn poll(&mut self) -> Option<IrFrame> {
        let now = tick_count();
        // An explicit EEPROM save can temporarily suspend this task. Do
        // not replay stale queued commands or associate a repeat across a
        // missed TIM4 wrap. Kernel ticks, too, are wrapping counters.
        if self.last_poll.map_or(true, |last| {
            now.wrapping_sub(last) > (TICK_RATE_HZ / 5).max(1)
        }) {
            self.receiver.discard_pending();
        }
        self.last_poll = Some(now);
        self.receiver.poll().map(|frame| IrFrame {
            address: frame.address,
            command: frame.command,
            extended: frame.extended,
            repeat: frame.repeat,
        })
    }
}

struct ClaimedTouch {
    key: CapacitiveKey,
    _pin: Lease,
    _timer: Lease,
}

impl ClaimedTouch {
    fn new(clock: Stm32Clock) -> Result<Self, HalError> {
        let pin = resource::claim_unique(Resource::Pin(GpioPort::A.pin(1)), Owner::BOARD)?;
        let timer = resource::claim_unique(Resource::Timer(5), Owner::BOARD)?;
        // SAFETY: explicit `pa1 touch` requires J8 to connect P_TOUCH to
        // ADC. Both pin and timer leases have succeeded before any MMIO.
        let key = unsafe { CapacitiveKey::new(clock)? };
        Ok(Self {
            key,
            _pin: pin,
            _timer: timer,
        })
    }
}

pub struct Inputs {
    adc: DeviceHandle,
    clock: Stm32Clock,
    mode: Pa1Mode,
    ir: Option<ClaimedIr>,
    touch: Option<ClaimedTouch>,
}

impl Inputs {
    pub fn new(clock: Stm32Clock, adc: DeviceHandle) -> Self {
        Self {
            adc,
            clock,
            mode: Pa1Mode::Potentiometer,
            ir: ClaimedIr::new(clock).ok(),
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
            // A failed claim must leave the previous mode and any live PWM
            // intact. Other modes keep no long-lived PA1 ownership.
            self.touch = Some(ClaimedTouch::new(self.clock)?);
        } else {
            self.touch = None; // Drop floats PA1 before releasing both leases.
        }
        self.mode = mode;
        Ok(())
    }

    fn read_cpu_temperature(&mut self) -> Result<CpuTemperature, HalError> {
        let options = IoOptions::new(Owner::BOARD, Timeout::Immediate);
        // Both internal channels share the same ADC device lock; interleaved
        // regular-channel requests cannot change the conversion sequence.
        device::with_adc_request(self.adc, options, |adc| {
            let mut sense = 0u32;
            let mut reference = 0u32;
            for _ in 0..4 {
                sense += u32::from(adc.read_raw(Stm32Adc1::TEMPERATURE_CHANNEL)?);
                reference += u32::from(adc.read_raw(Stm32Adc1::VREFINT_CHANNEL)?);
            }
            CpuTemperature::from_raw(((sense + 2) / 4) as u16, ((reference + 2) / 4) as u16)
        })
    }

    fn read_potentiometer(&mut self) -> Result<u16, HalError> {
        if self.mode != Pa1Mode::Potentiometer {
            return Err(HalError::Unsupported);
        }
        // The device adapter claims PA1 for the conversion only. A live PWM
        // or another pin owner causes Busy without reconfiguring its pin.
        device::with_adc_request(
            self.adc,
            IoOptions::new(Owner::BOARD, Timeout::Immediate),
            |adc| adc.read_raw(1),
        )
    }

    fn read_touch(&mut self) -> Result<bool, HalError> {
        self.touch.as_mut().ok_or(HalError::Unsupported)?.key.read()
    }

    fn touch_diagnostics(&self) -> Option<(u32, u32)> {
        self.touch.as_ref()?.key.diagnostics()
    }

    fn ir_online(&self) -> bool {
        self.ir.is_some()
    }

    fn poll_ir(&mut self) -> Option<IrFrame> {
        self.ir.as_mut()?.poll()
    }
}
