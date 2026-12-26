#![cfg(feature = "tft-display")]

use gienah_hal::HalError;
use gienah_os_core::{kernel, periodic::PeriodicTask};
use gienah_service::tft::{Blit, Config, Display, Panel};

#[derive(Default)]
struct MockPanel {
    attached: bool,
    lamp: bool,
    writes: usize,
    reject_next: bool,
}

impl Panel for MockPanel {
    fn show(
        &mut self,
        mode: u8,
        draw: impl FnOnce(&mut dyn FnMut(u16, u16)),
    ) -> Result<(), HalError> {
        assert!(!self.lamp);
        if !self.attached {
            return Err(HalError::NotAttached);
        }
        assert!(matches!(mode, 0x20 | 0x60 | 0xa0 | 0xe0));
        let mut count = 0;
        draw(&mut |_, n| count += usize::from(n));
        assert_eq!(count, 480 * 320);
        Ok(())
    }

    fn update(&mut self, draw: impl FnOnce(&mut Blit<'_>)) -> Result<(), HalError> {
        assert!(self.lamp);
        if core::mem::take(&mut self.reject_next) {
            return Err(HalError::Busy);
        }
        draw(&mut |_, _, _, pixels| self.writes += pixels.len());
        Ok(())
    }

    fn backlight(&mut self, on: bool) {
        self.lamp = on;
    }
}

static DISPLAY: Display<MockPanel> = Display::new();
fn command(action: &str) -> String {
    let mut out = String::new();
    DISPLAY.command(action, &mut out);
    out
}

#[test]
fn reattach_retry_and_pause_use_one_task_and_release_the_transport() {
    kernel::scheduler::test_reset_kernel();
    let config = Config {
        chip: "STM32F103ZET6",
        clock: "72 MHz",
        version: "0.3.0",
        landscape: 0xe0,
    };
    let stack = Box::leak(Box::new([0; 2048]));
    assert_eq!(
        DISPLAY.attach(MockPanel::default(), config, Some(stack)),
        Err(HalError::NotAttached)
    );
    assert_eq!(kernel::task_resource_stats().active_tasks, 0);
    kernel::spawn_static(
        "test",
        3,
        Box::leak(Box::new([0; 1024])),
        |_| {},
        core::ptr::null_mut(),
    )
    .unwrap();
    kernel::scheduler::test_start_simulated();
    assert!(command("").contains("offline"));
    DISPLAY
        .with_panel(|panel| {
            panel.attached = true;
            panel.reject_next = true;
            Ok(())
        })
        .unwrap();
    assert!(command("reset").contains("fx=on"));
    assert_eq!(kernel::task_resource_stats().active_tasks, 3);
    DISPLAY.step(0);
    assert!(command("").contains("frames=0"));
    DISPLAY.step(40);
    assert!(command("").contains("frames=1"));
    let writes = DISPLAY.with_panel(|p| Ok(p.writes)).unwrap();
    assert!((1..20_000).contains(&writes));
    assert!(command("off").contains("fx=paused"));
    DISPLAY.step(80);
    assert_eq!(DISPLAY.with_panel(|p| Ok(p.writes)).unwrap(), writes);
    assert!(command("on").contains("fx=on"));
    assert!(command("mirror").contains("MADCTL=0x60"));
    assert!(command("flip").contains("MADCTL=0xa0"));
    assert!(command("reset").contains("MADCTL=0xe0"));
    assert_eq!(kernel::task_resource_stats().active_tasks, 3);
    assert!(command("fx off").contains("fx=off"));
    DISPLAY.step(120);
    assert!(command("").contains("frames=1"));
    kernel::scheduler::test_reset_kernel();
}
