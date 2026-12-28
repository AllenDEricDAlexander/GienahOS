MEMORY
{
  FLASH : ORIGIN = 0x08000000, LENGTH = 64K
  RAM   : ORIGIN = 0x20000000, LENGTH = 20K
}
ASSERT(_stack_start - __euninit >= 2048, "Insufficient Cortex-M startup/ISR stack");
