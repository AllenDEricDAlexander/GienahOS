/* Host model of the ESP8266 UART0 FIFO and SDK task/interrupt API. */
#include <assert.h>
#include <stdio.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>

/* Register offsets and bit fields used by panel_uart.c, matching the
 * Espressif SDK uart_register.h. Only the peripheral behavior relevant to
 * this adapter is modeled. This is not a cycle-accurate UART emulator.
 */
#define BIT(n) (1u << (n))
#define UART_FIFO(i) (0x60000000u + 0xf00u * (i))
#define UART_INT_RAW(i) (UART_FIFO(i) + 4u)
#define UART_INT_ENA(i) (UART_FIFO(i) + 12u)
#define UART_INT_CLR(i) (UART_FIFO(i) + 16u)
#define UART_STATUS(i) (UART_FIFO(i) + 28u)
#define UART_CONF0(i) (UART_FIFO(i) + 32u)
#define UART_CONF1(i) (UART_FIFO(i) + 36u)
#define UART_RXFIFO_FULL_INT_ENA BIT(0)
#define UART_RXFIFO_TOUT_INT_ENA BIT(8)
#define UART_RXFIFO_OVF_INT_ENA BIT(4)
#define UART_FRM_ERR_INT_ENA BIT(3)
#define UART_PARITY_ERR_INT_ENA BIT(2)
#define UART_BRK_DET_INT_ENA BIT(7)
#define UART_RXFIFO_OVF_INT_RAW BIT(4)
#define UART_FRM_ERR_INT_RAW BIT(3)
#define UART_PARITY_ERR_INT_RAW BIT(2)
#define UART_BRK_DET_INT_RAW BIT(7)
#define UART_RXFIFO_CNT 0xffu
#define UART_TXFIFO_CNT 0xffu
#define UART_TXFIFO_CNT_S 16u
#define UART_BIT_NUM_S 2u
#define UART_STOP_BIT_NUM_S 4u
#define UART_RXFIFO_RST BIT(17)
#define UART_TXFIFO_RST BIT(18)
#define UART_RX_TOUT_EN BIT(31)
#define UART_RX_TOUT_THRHD_S 24u
#define UART_RXFIFO_FULL_THRHD_S 0u
#define UART_CLK_FREQ 80000000u
#define PERIPHS_IO_MUX_MTDO_U 15u
#define PERIPHS_IO_MUX_MTCK_U 13u
#define FUNC_GPIO13 3u
#define FUNC_GPIO15 3u
#define GPIO_ENABLE_W1TC_ADDRESS 20u

static struct {
    uint8_t rx[128];
    size_t rx_read;
    size_t rx_count;
    uint8_t tx[128];
    size_t tx_count;
    uint32_t raw;
    uint32_t config[2];
    uint32_t ena[2];
    uint32_t divider;
    uint32_t gpio_release;
    unsigned swap_calls;
    unsigned deswap_calls;
    unsigned irq_locks;
    bool irq_enabled;
    bool os_print;
    bool pullup13;
    bool pullup15;
    unsigned gpio13_func;
    unsigned gpio15_func;
    void (*isr)(void *, void *);
    void (*putc)(char);
} hw;

static uint32_t uart_read_reg(uint32_t addr) {
    switch (addr) {
    case UART_STATUS(0):
        return (uint32_t)hw.rx_count | ((uint32_t)hw.tx_count << UART_TXFIFO_CNT_S);
    case UART_INT_RAW(0):
        return hw.raw;
    case UART_FIFO(0):
        assert(hw.rx_count > 0);
        --hw.rx_count;
        return hw.rx[hw.rx_read++ & 127u];
    default:
        assert(!"unexpected MMIO read");
        return 0;
    }
}

static void uart_write_reg(uint32_t addr, uint32_t value) {
    switch (addr) {
    case UART_INT_ENA(0):
        hw.ena[0] = value;
        break;
    case UART_INT_ENA(1):
        hw.ena[1] = value;
        break;
    case UART_INT_CLR(0):
        hw.raw &= ~value;
        break;
    case UART_INT_CLR(1):
        break;
    case UART_CONF0(0):
        hw.config[0] = value;
        if (value & UART_RXFIFO_RST) {
            hw.rx_count = 0;
            hw.rx_read = 0;
        }
        if (value & UART_TXFIFO_RST) {
            hw.tx_count = 0;
        }
        break;
    case UART_CONF1(0):
        hw.config[1] = value;
        break;
    case UART_FIFO(0):
        assert(hw.irq_locks && hw.tx_count < sizeof(hw.tx));
        hw.tx[hw.tx_count++] = (uint8_t)value;
        break;
    default:
        assert(!"unexpected MMIO write");
    }
}

#define READ_PERI_REG(addr) uart_read_reg(addr)
#define WRITE_PERI_REG(addr, val) uart_write_reg(addr, val)
#define ETS_UART_INTR_DISABLE() (hw.irq_enabled = false)
#define ETS_UART_INTR_ENABLE() (hw.irq_enabled = true)
#define ETS_UART_INTR_ATTACH(func, arg) ((void)(arg), hw.isr = (func))
#define ETS_INTR_LOCK() (++hw.irq_locks)
#define ETS_INTR_UNLOCK() (assert(hw.irq_locks > 0), --hw.irq_locks)
#define GPIO_REG_WRITE(reg, value) (assert((reg) == GPIO_ENABLE_W1TC_ADDRESS), hw.gpio_release = (value))
#define PIN_PULLUP_DIS(pin) ((pin) == PERIPHS_IO_MUX_MTCK_U ? (hw.pullup13 = false) : (hw.pullup15 = false))
#define PIN_PULLUP_EN(pin) (assert((pin) == PERIPHS_IO_MUX_MTCK_U), hw.pullup13 = true)
#define PIN_FUNC_SELECT(pin, func) ((pin) == PERIPHS_IO_MUX_MTCK_U ? (hw.gpio13_func = (func)) : (hw.gpio15_func = (func)))

static void system_set_os_print(uint8_t enabled) {
    hw.os_print = enabled != 0;
}

static void os_install_putc1(void (*putc)(char)) {
    hw.putc = putc;
}

static void uart_div_modify(unsigned port, uint32_t divider) {
    assert(port == 0);
    hw.divider = divider;
}

static void system_uart_swap(void) {
    ++hw.swap_calls;
}

static void system_uart_de_swap(void) {
    ++hw.deswap_calls;
}

/* Exercise the actual implementation, including its ISR and FFI methods. */
#include "panel_uart.c"

static void inject(const uint8_t *src, size_t len, bool irq) {
    assert(len <= sizeof(hw.rx) - hw.rx_count);
    for (size_t i = 0; i < len; ++i) {
        hw.rx[(hw.rx_read + hw.rx_count++) & 127u] = src[i];
    }
    if (irq) {
        hw.raw |= len >= 16 ? UART_RXFIFO_FULL_INT_ENA : UART_RXFIFO_TOUT_INT_ENA;
        assert(hw.irq_enabled && hw.isr && !hw.irq_locks);
        hw.isr(NULL, NULL);
    }
}

static struct PanelUartStats stats(void) {
    struct PanelUartStats out;
    gienah_sdk_panel_uart_stats(&out);
    assert(!hw.irq_locks);
    return out;
}

static void test_init(void) {
    uint8_t sample[] = {1, 0};
    assert(gienah_sdk_panel_uart_read(sample, sizeof(sample)) == 0);
    assert(!gienah_sdk_panel_uart_try_write(sample, sizeof(sample)));
    hw.pullup15 = true;
    hw.os_print = true;
    hw.ena[1] = 7;
    gienah_sdk_panel_uart_init();
    gienah_sdk_panel_uart_init();  /* idempotent while running */
    assert(hw.swap_calls == 1 && hw.irq_enabled && hw.isr != NULL);
    assert(hw.divider == UART_CLK_FREQ / 115200u);
    assert(hw.config[0] == UART_CONF0_8N1);
    assert(hw.config[1] == (UART_RX_TOUT_EN | (2u << UART_RX_TOUT_THRHD_S) | 16u));
    assert(hw.ena[0] == PANEL_RX_IRQ_MASK && !hw.ena[1]);
    assert(!hw.os_print && !hw.pullup15 && hw.pullup13 && hw.putc != NULL);
    hw.putc('X');
    assert(hw.tx_count == 0);
}

static void test_receive(void) {
    uint8_t data[128], output[256];
    for (unsigned i = 0; i < sizeof(data); ++i) {
        data[i] = (uint8_t)i;
    }
    inject(data, 16, true);
    inject(data + 16, 112, true);
    inject(data, 5, false); /* below IRQ threshold, drained by poll */
    assert(gienah_sdk_panel_uart_read(output, sizeof(output)) == 128);
    assert(memcmp(data, output, 128) == 0);
    assert(gienah_sdk_panel_uart_read(output, sizeof(output)) == 5);
    assert(memcmp(data, output, 5) == 0);
    assert(gienah_sdk_panel_uart_read(output, sizeof(output)) == 0);
    assert(stats().rx_high_water == 133);

    /* Force unsigned cursor wrap after an empty queue. */
    s_rx_head = UINT32_MAX - 60u;
    s_rx_tail = s_rx_head;
    inject(data, sizeof(data), true);
    assert(gienah_sdk_panel_uart_read(output, sizeof(output)) == sizeof(data));
    assert(memcmp(data, output, sizeof(data)) == 0);
}

static void test_loss_recovery(void) {
    uint8_t junk[128], output[128];
    memset(junk, 42, sizeof(junk));
    for (unsigned i = 0; i < 8; ++i) {
        inject(junk, sizeof(junk), true);
    }
    assert(stats().rx_high_water == 1024 && !stats().rx_overflow);
    const uint8_t later[] = {7, 8, 0, 3, 2, 0};
    inject(later, sizeof(later), true);
    assert(stats().rx_overflow == 1);
    assert(gienah_sdk_panel_uart_read(output, sizeof(output)) == 4);
    const uint8_t recovered[] = {0, 3, 2, 0};
    assert(memcmp(output, recovered, sizeof(recovered)) == 0);

    inject(junk, 7, true);
    inject(junk, 5, false);
    hw.raw |= UART_RXFIFO_OVF_INT_RAW | UART_FRM_ERR_INT_RAW | UART_PARITY_ERR_INT_RAW;
    /* A pending hardware fault is also observed before Rust stats/read,
     * even if IRQ dispatch was deferred by a flash operation.
     */
    struct PanelUartStats state = stats();
    assert(state.rx_overflow == 2 && state.rx_errors == 1);
    assert(hw.rx_count == 0 && !hw.raw);
    inject(junk, 2, true);
    assert(gienah_sdk_panel_uart_read(output, sizeof(output)) == 0);
    inject(later, sizeof(later), true);
    assert(gienah_sdk_panel_uart_read(output, sizeof(output)) == sizeof(recovered));
    assert(memcmp(output, recovered, sizeof(recovered)) == 0);
}

static void test_transmit_and_stop(void) {
    uint8_t frame[114];
    memset(frame, 0x91, sizeof(frame));
    frame[sizeof(frame) - 1] = 0;
    hw.tx_count = 13;
    assert(!gienah_sdk_panel_uart_try_write(frame, sizeof(frame)));
    assert(hw.tx_count == 13);  /* no partially transmitted frame */
    hw.tx_count = 12;
    assert(gienah_sdk_panel_uart_try_write(frame, sizeof(frame)));
    assert(hw.tx_count == 126 && memcmp(hw.tx + 12, frame, sizeof(frame)) == 0);
    assert(!gienah_sdk_panel_uart_try_write(frame, sizeof(frame)));
    assert(!gienah_sdk_panel_uart_try_write(frame, sizeof(frame) + 1));
    assert(!gienah_sdk_panel_uart_try_write(frame, sizeof(frame) - 1)); /* missing delimiter */
    assert(!gienah_sdk_panel_uart_try_write(NULL, 1));
    assert(!hw.irq_locks);

    gienah_sdk_panel_uart_stop();
    assert(!hw.irq_enabled && !hw.ena[0] && !hw.tx_count && hw.deswap_calls == 1);
    assert(!hw.pullup13 && !hw.pullup15 && hw.gpio_release == (BIT(13) | BIT(15)));
    assert(hw.gpio13_func == FUNC_GPIO13 && hw.gpio15_func == FUNC_GPIO15);
    assert(!gienah_sdk_panel_uart_try_write(frame, sizeof(frame)));
    gienah_sdk_panel_uart_init();
    assert(hw.swap_calls == 2 && !stats().rx_overflow && !stats().rx_errors);
}

int main(void) {
    test_init();
    test_receive();
    test_loss_recovery();
    test_transmit_and_stop();
    puts("SDK panel UART FIFO and recovery tests passed");
    return 0;
}
