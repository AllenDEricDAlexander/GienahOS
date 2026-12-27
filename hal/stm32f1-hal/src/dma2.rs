//! Split ownership without resetting a live DMA controller. Each driver
//! enables its clock after probing hardware support, then clears only its
//! own channel flags. Reduced STM32 models may lack the DMA2 register bank.
use crate::stm32f1xx_hal::pac;

pub struct SdioChannel(());
pub struct TimerChannels(());

impl From<pac::DMA2> for SdioChannel {
    fn from(_: pac::DMA2) -> Self {
        Self(())
    }
}

/// SDIO has channel 4, TIM8_UP and TIM6_UP have channels 1 and 3.
/// Consuming the PAC singleton prevents a second split or full reset.
pub fn split(dma: pac::DMA2) -> (SdioChannel, TimerChannels) {
    (dma.into(), TimerChannels(()))
}
