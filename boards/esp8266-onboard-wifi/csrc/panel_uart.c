/*
 * ESP8266 UART0 panel transport on the NONOS SDK.
 *
 * The boot ROM still uses GPIO1/3. After SDK startup, the UART is reassigned
 * to GPIO15 (TX) and GPIO13 (RX). GPIO15 must remain pulled low externally
 * at reset as required by the boot straps.
 */
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#include "c_types.h"
#include "eagle_soc.h"
#include "ets_sys.h"
#include "osapi.h"
#include "uart_register.h"
/* The SDK's lwIP glue refers to this tag before user_interface defines it. */
struct ip_info;
#include "user_interface.h"

#define PANEL_RX_CAPACITY 1024u
#define UART_FIFO_CAPACITY 128u
/* Same conservative two-byte headroom as the Espressif SDK UART driver. */
#define UART_TX_FIFO_BUDGET 126u
/* Maximum encoded v1 frame including its terminating zero. */
#define PANEL_MAX_FRAME 114u
#define PANEL_RX_IRQ_MASK (UART_RXFIFO_FULL_INT_ENA | UART_RXFIFO_TOUT_INT_ENA | \
                           UART_RXFIFO_OVF_INT_ENA | UART_FRM_ERR_INT_ENA | \
                           UART_PARITY_ERR_INT_ENA | UART_BRK_DET_INT_ENA)
#define PANEL_RX_ERROR_MASK (UART_FRM_ERR_INT_RAW | UART_PARITY_ERR_INT_RAW | \
                             UART_BRK_DET_INT_RAW)
#define UART_CONF0_8N1 ((3u << UART_BIT_NUM_S) | (1u << UART_STOP_BIT_NUM_S))

/* The build places ordinary .text of C objects in IROM. Force the ISR and
 * its drain routine into IRAM even in SDK configurations where IRAM_ATTR is
 * empty. These routines use only DRAM and volatile peripheral registers.
 */
#ifdef __XTENSA__
#define PANEL_IRAM(name) __attribute__((section(".iram.text." #name), noinline))
#else
#define PANEL_IRAM(name) __attribute__((noinline)) /* Host FIFO harness. */
#endif

struct PanelUartStats {
    uint32_t rx_overflow;
    uint32_t rx_high_water;
    uint32_t rx_errors;
};

static uint8_t s_rx[PANEL_RX_CAPACITY];
/* Single-core ISR + task access, protected by ETS_INTR_LOCK on task side.
 * Cursors are unsigned, so subtraction stays valid across u32 wrap.
 */
static volatile uint32_t s_rx_head;
static volatile uint32_t s_rx_tail;
static volatile struct PanelUartStats s_stats;
static volatile bool s_rx_resync;
static bool s_initialized;

/* SDK text output must never enter the panel protocol. */
static void PANEL_IRAM(panel_uart_ignore_print) panel_uart_ignore_print(char c) {
    (void)c;
}

static void PANEL_IRAM(panel_uart_drain_rx) panel_uart_drain_rx(void) {
    uint32_t pending = READ_PERI_REG(UART_INT_RAW(0)) & PANEL_RX_IRQ_MASK;
    if (pending & (PANEL_RX_ERROR_MASK | UART_RXFIFO_OVF_INT_RAW)) {
        if (pending & UART_RXFIFO_OVF_INT_RAW) {
            ++s_stats.rx_overflow;
        }
        if (pending & PANEL_RX_ERROR_MASK) {
            ++s_stats.rx_errors;
        }
        /* The location of a corrupt/missing byte inside the hardware FIFO is
         * unknown. Discard that FIFO and the software queue. Resume only at a
         * COBS delimiter, which also fences off partial data at the decoder.
         */
        s_rx_tail = s_rx_head;
        s_rx_resync = true;
        WRITE_PERI_REG(UART_CONF0(0), UART_CONF0_8N1 | UART_RXFIFO_RST);
        WRITE_PERI_REG(UART_CONF0(0), UART_CONF0_8N1);
    } else {
        /* Read at most one hardware FIFO per interrupt/poll. Continuous
         * traffic must not trap the SDK in its ISR indefinitely.
         */
        uint32_t head = s_rx_head;
        uint32_t tail = s_rx_tail;
        uint32_t high_water = s_stats.rx_high_water;
        uint32_t overflows = 0;
        bool resync = s_rx_resync;
        for (unsigned i = 0; i < UART_FIFO_CAPACITY &&
             (READ_PERI_REG(UART_STATUS(0)) & UART_RXFIFO_CNT) != 0; ++i) {
            uint8_t byte = (uint8_t)READ_PERI_REG(UART_FIFO(0));
            if (head - tail == PANEL_RX_CAPACITY) {
                ++overflows;
                tail = head;
                resync = true;
            }
            if (resync) {
                if (byte != 0) {
                    continue;
                }
                resync = false;
            }
            s_rx[head++ & (PANEL_RX_CAPACITY - 1u)] = byte;
            uint32_t used = head - tail;
            if (used > high_water) {
                high_water = used;
            }
        }
        /* Only one ISR/task invocation can enter this routine at a time.
         * Publish the cursors and counters once per FIFO drain.
         */
        s_rx_head = head;
        s_rx_tail = tail;
        s_rx_resync = resync;
        s_stats.rx_overflow += overflows;
        s_stats.rx_high_water = high_water;
    }
    /* Clear only the flags observed before processing. A newly arrived UART
     * error remains pending so that its corrupt bytes cannot go unnoticed.
     */
    WRITE_PERI_REG(UART_INT_CLR(0), pending);
}

static void PANEL_IRAM(panel_uart_isr) panel_uart_isr(void *arg, void *frame) {
    (void)arg;
    (void)frame;
    panel_uart_drain_rx();
}

void gienah_sdk_panel_uart_init(void) {
    if (s_initialized) {
        return;
    }
    ETS_UART_INTR_DISABLE();
    WRITE_PERI_REG(UART_INT_ENA(0), 0);
    /* UART0 and UART1 share their CPU interrupt. No UART1 service is selected
     * in this board profile (GPIO2 remains the onboard LED).
     */
    WRITE_PERI_REG(UART_INT_ENA(1), 0);
    s_rx_head = 0;
    s_rx_tail = 0;
    s_stats = (struct PanelUartStats){0};
    s_rx_resync = false;
    system_set_os_print(0);
    os_install_putc1(panel_uart_ignore_print);

    uart_div_modify(0, UART_CLK_FREQ / 115200u);
    WRITE_PERI_REG(UART_CONF0(0), UART_CONF0_8N1 | UART_RXFIFO_RST | UART_TXFIFO_RST);
    WRITE_PERI_REG(UART_CONF0(0), UART_CONF0_8N1);
    system_uart_swap();
    PIN_PULLUP_DIS(PERIPHS_IO_MUX_MTDO_U);
    PIN_PULLUP_EN(PERIPHS_IO_MUX_MTCK_U);
    /* Full at 16 bytes gives ISR headroom, while the two-character timeout
     * delivers short trailing fragments between polls. No RTS/CTS.
     */
    WRITE_PERI_REG(UART_CONF1(0), UART_RX_TOUT_EN |
                   (2u << UART_RX_TOUT_THRHD_S) |
                   (16u << UART_RXFIFO_FULL_THRHD_S));
    WRITE_PERI_REG(UART_INT_CLR(0), 0xffffu);
    WRITE_PERI_REG(UART_INT_CLR(1), 0xffffu);
    ETS_UART_INTR_ATTACH(panel_uart_isr, NULL);
    WRITE_PERI_REG(UART_INT_ENA(0), PANEL_RX_IRQ_MASK);
    s_initialized = true;
    ETS_UART_INTR_ENABLE();
}

void gienah_sdk_panel_uart_stop(void) {
    if (!s_initialized) {
        return;
    }
    ETS_UART_INTR_DISABLE();
    WRITE_PERI_REG(UART_INT_ENA(0), 0);
    WRITE_PERI_REG(UART_INT_CLR(0), 0xffffu);
    WRITE_PERI_REG(UART_CONF0(0), UART_CONF0_8N1 | UART_RXFIFO_RST | UART_TXFIFO_RST);
    WRITE_PERI_REG(UART_CONF0(0), UART_CONF0_8N1);
    /* Before an intentional SDK restart, release both swapped pins to GPIO
     * input mode. The board's external GPIO15 pulldown can then hold the
     * boot strap low. Hardware reset/download still uses the ROM defaults.
     */
    GPIO_REG_WRITE(GPIO_ENABLE_W1TC_ADDRESS, BIT(13) | BIT(15));
    PIN_FUNC_SELECT(PERIPHS_IO_MUX_MTCK_U, FUNC_GPIO13);
    PIN_FUNC_SELECT(PERIPHS_IO_MUX_MTDO_U, FUNC_GPIO15);
    PIN_PULLUP_DIS(PERIPHS_IO_MUX_MTCK_U);
    PIN_PULLUP_DIS(PERIPHS_IO_MUX_MTDO_U);
    system_uart_de_swap();
    s_initialized = false;
}

size_t gienah_sdk_panel_uart_read(uint8_t *dst, size_t capacity) {
    if (!s_initialized || dst == NULL || capacity == 0) {
        return 0;
    }
    /* Even a large Rust destination cannot delay the RF SDK indefinitely. */
    if (capacity > UART_FIFO_CAPACITY) {
        capacity = UART_FIFO_CAPACITY;
    }
    ETS_INTR_LOCK();
    /* Also drain short fragments and any error pending before this task.
     * The same routine is used in the ISR and here, with IRQs masked.
     */
    panel_uart_drain_rx();
    uint32_t tail = s_rx_tail;
    uint32_t available = s_rx_head - tail;
    size_t len = capacity < available ? capacity : available;
    for (size_t i = 0; i < len; ++i) {
        dst[i] = s_rx[tail++ & (PANEL_RX_CAPACITY - 1u)];
    }
    s_rx_tail = tail;
    ETS_INTR_UNLOCK();
    return len;
}

uint8_t gienah_sdk_panel_uart_try_write(const uint8_t *frame, size_t len) {
    if (!s_initialized || frame == NULL || len == 0 || len > PANEL_MAX_FRAME ||
        frame[len - 1u] != 0) {
        return 0;
    }
    /* Only this adapter owns the transmit FIFO. A complete v1 frame fits
     * within its 128 bytes. Leave two hardware slots free and either enqueue
     * the whole frame or return without writing any part of it.
     */
    ETS_INTR_LOCK();
    uint32_t used = (READ_PERI_REG(UART_STATUS(0)) >> UART_TXFIFO_CNT_S) & UART_TXFIFO_CNT;
    if (used > UART_TX_FIFO_BUDGET - len) {
        ETS_INTR_UNLOCK();
        return 0;
    }
    for (size_t i = 0; i < len; ++i) {
        WRITE_PERI_REG(UART_FIFO(0), frame[i]);
    }
    ETS_INTR_UNLOCK();
    return 1;
}

void gienah_sdk_panel_uart_stats(struct PanelUartStats *out) {
    if (out == NULL) {
        return;
    }
    ETS_INTR_LOCK();
    if (s_initialized &&
        (READ_PERI_REG(UART_INT_RAW(0)) & (PANEL_RX_ERROR_MASK | UART_RXFIFO_OVF_INT_RAW))) {
        panel_uart_drain_rx();
    }
    *out = s_stats;
    ETS_INTR_UNLOCK();
}
