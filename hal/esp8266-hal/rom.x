/* ESP8266EX Internal Mask ROM Function Symbols (0x40000000) */
PROVIDE ( rom_Cache_Read_Enable        = 0x40004678 );
PROVIDE ( rom_Cache_Read_Disable       = 0x400047f0 );
PROVIDE ( rom_i2c_writeReg             = 0x400072d8 );
PROVIDE ( rom_i2c_readReg              = 0x40007268 );
PROVIDE ( rom_uart_div_modify          = 0x400039d8 );
PROVIDE ( rom_ets_delay_us             = 0x40002ecc );
PROVIDE ( rom_ets_update_cpu_frequency = 0x40002f04 );
PROVIDE ( rom_ets_get_cpu_frequency    = 0x40002f0c );
PROVIDE ( rom_ets_wdt_disable          = 0x400030f0 );
PROVIDE ( rom_ets_wdt_enable           = 0x40002fa0 );
PROVIDE ( rom_ets_printf               = 0x400024cc );
PROVIDE ( rom_ets_putc                 = 0x40002be8 );
