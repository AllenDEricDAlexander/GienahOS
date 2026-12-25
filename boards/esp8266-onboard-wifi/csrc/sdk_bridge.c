/*
 * GienahOS ESP8266 Onboard 2.4 GHz Wi-Fi & lwIP2 Hardware Adapter (`sdk_bridge.c`).
 *
 * Bridges Espressif ESP8266 RF/802.11 (`NONOSDK22x`) + `lwIP2` raw TCP PCBs to GienahOS's
 * pure-Rust `OnboardWifiNetStack` (`impl gienah_hal::NetStack`).
 */

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>

#include "c_types.h"
#include "ets_sys.h"
#include "osapi.h"
#include "spi_flash.h"
#include "user_interface.h"

#include "lwip/err.h"
#include "lwip/ip_addr.h"
#include "lwip/pbuf.h"
#include "lwip/tcp.h"

extern void call_user_start(void);
extern void gienah_rust_init(void);
extern void gienah_rust_tick(uint32_t now_ms);

/* ============================================================================
 * 1. Interrupt-Safe Coalescing DRAM Heap (`_heap_start .. 0x3FFFA800`)
 * ============================================================================ */

extern uint8_t _heap_start;
#define DRAM_HEAP_LIMIT ((uintptr_t)0x3FFFC000u)

typedef struct HeapBlock {
    uint32_t size_and_flags; /* bit 0 = used, bits 31..1 = payload capacity (8-byte aligned) */
    struct HeapBlock *next;
} HeapBlock;

#define BLK_USED_BIT 1u
#define BLK_SIZE(b)  ((b)->size_and_flags & ~BLK_USED_BIT)
#define BLK_USED(b)  (((b)->size_and_flags & BLK_USED_BIT) != 0u)

static HeapBlock *s_heap_head = NULL;
static uint32_t s_heap_free_bytes = 0;

static inline uint32_t irq_lock(void) {
    uint32_t ps;
    __asm__ __volatile__("rsil %0, 15" : "=a"(ps) :: "memory");
    return ps;
}

static inline void irq_unlock(uint32_t ps) {
    __asm__ __volatile__("wsr %0, ps; rsync" :: "a"(ps) : "memory");
}

static void heap_ensure_init(void) {
    if (s_heap_head != NULL) {
        return;
    }
    uintptr_t base = ((uintptr_t)&_heap_start + 7u) & ~(uintptr_t)7u;
    if (base + sizeof(HeapBlock) + 64u >= DRAM_HEAP_LIMIT) {
        return;
    }
    uint32_t payload = (uint32_t)((DRAM_HEAP_LIMIT - base - sizeof(HeapBlock)) & ~(uintptr_t)7u);
    s_heap_head = (HeapBlock *)base;
    s_heap_head->size_and_flags = payload;
    s_heap_head->next = NULL;
    s_heap_free_bytes = payload;
}

void * IRAM_ATTR pvPortMalloc(size_t size, const char *file, int line) {
    (void)file;
    (void)line;
    if (size == 0) {
        size = 8;
    }
    uint32_t want = (uint32_t)((size + 7u) & ~(size_t)7u);
    uint32_t ps = irq_lock();
    heap_ensure_init();

    HeapBlock *cur = s_heap_head;
    while (cur != NULL) {
        uint32_t csz = BLK_SIZE(cur);
        if (!BLK_USED(cur) && csz >= want) {
            if (csz >= want + sizeof(HeapBlock) + 16u) {
                HeapBlock *split = (HeapBlock *)((uint8_t *)(cur + 1) + want);
                uint32_t rem = csz - want - (uint32_t)sizeof(HeapBlock);
                split->size_and_flags = rem;
                split->next = cur->next;
                cur->next = split;
                cur->size_and_flags = want | BLK_USED_BIT;
                s_heap_free_bytes -= (want + (uint32_t)sizeof(HeapBlock));
            } else {
                cur->size_and_flags = csz | BLK_USED_BIT;
                s_heap_free_bytes -= csz;
            }
            irq_unlock(ps);
            return (void *)(cur + 1);
        }
        cur = cur->next;
    }
    irq_unlock(ps);
    return NULL;
}

void IRAM_ATTR vPortFree(void *ptr, const char *file, int line) {
    (void)file;
    (void)line;
    if (ptr == NULL) {
        return;
    }
    uint32_t ps = irq_lock();
    HeapBlock *blk = ((HeapBlock *)ptr) - 1;
    if (BLK_USED(blk)) {
        uint32_t bsz = BLK_SIZE(blk);
        blk->size_and_flags = bsz;
        s_heap_free_bytes += bsz;

        HeapBlock *it = s_heap_head;
        while (it != NULL && it->next != NULL) {
            if (!BLK_USED(it) && !BLK_USED(it->next)) {
                uint32_t merged = BLK_SIZE(it) + (uint32_t)sizeof(HeapBlock) + BLK_SIZE(it->next);
                it->next = it->next->next;
                it->size_and_flags = merged;
                s_heap_free_bytes += (uint32_t)sizeof(HeapBlock);
            } else {
                it = it->next;
            }
        }
    }
    irq_unlock(ps);
}

void * IRAM_ATTR pvPortZalloc(size_t size, const char *file, int line) {
    void *p = pvPortMalloc(size, file, line);
    if (p != NULL) {
        memset(p, 0, size);
    }
    return p;
}

void * IRAM_ATTR pvPortCalloc(size_t count, size_t size, const char *file, int line) {
    size_t total = count * size;
    if (count != 0 && total / count != size) {
        return NULL;
    }
    return pvPortZalloc(total, file, line);
}

void * IRAM_ATTR pvPortRealloc(void *ptr, size_t size, const char *file, int line) {
    if (ptr == NULL) {
        return pvPortMalloc(size, file, line);
    }
    if (size == 0) {
        vPortFree(ptr, file, line);
        return NULL;
    }
    uint32_t want = (uint32_t)((size + 7u) & ~(size_t)7u);
    uint32_t ps = irq_lock();
    HeapBlock *blk = ((HeapBlock *)ptr) - 1;
    uint32_t old_sz = BLK_SIZE(blk);
    if (want <= old_sz) {
        irq_unlock(ps);
        return ptr;
    }
    /* Expand in-place if the immediately following block is free! */
    if (blk->next != NULL && !BLK_USED(blk->next)) {
        uint32_t combined = old_sz + (uint32_t)sizeof(HeapBlock) + BLK_SIZE(blk->next);
        if (combined >= want) {
            HeapBlock *nxt = blk->next;
            s_heap_free_bytes += (uint32_t)sizeof(HeapBlock) + BLK_SIZE(nxt);
            if (combined >= want + sizeof(HeapBlock) + 16u) {
                HeapBlock *split = (HeapBlock *)((uint8_t *)(blk + 1) + want);
                uint32_t rem = combined - want - (uint32_t)sizeof(HeapBlock);
                split->size_and_flags = rem;
                split->next = nxt->next;
                blk->next = split;
                blk->size_and_flags = want | BLK_USED_BIT;
                s_heap_free_bytes -= (want + (uint32_t)sizeof(HeapBlock) - old_sz);
            } else {
                blk->next = nxt->next;
                blk->size_and_flags = combined | BLK_USED_BIT;
                s_heap_free_bytes -= (combined - old_sz);
            }
            irq_unlock(ps);
            return ptr;
        }
    }
    irq_unlock(ps);

    void *np = pvPortMalloc(size, file, line);
    if (np != NULL) {
        memcpy(np, ptr, old_sz);
        vPortFree(ptr, file, line);
    }
    return np;
}

size_t IRAM_ATTR xPortGetFreeHeapSize(void) {
    uint32_t ps = irq_lock();
    heap_ensure_init();
    size_t free_b = (size_t)s_heap_free_bytes;
    irq_unlock(ps);
    return free_b;
}

size_t IRAM_ATTR xPortWantedSizeAlign(size_t size, size_t align) {
    if (align < 8) {
        align = 8;
    }
    return (size + align - 1u) & ~(align - 1u);
}

void *malloc(size_t s) { return pvPortMalloc(s, "", 0); }
void free(void *p) { vPortFree(p, "", 0); }
void *calloc(size_t n, size_t s) { return pvPortCalloc(n, s, "", 0); }
void *realloc(void *p, size_t s) { return pvPortRealloc(p, s, "", 0); }
void * local_mem_calloc(size_t n, size_t s) { return pvPortCalloc(n, s, "", 0); }

/* Newlib reentrant & POSIX stubs required by libc / lwIP2 */
void *_malloc_r(struct _reent *r, size_t s) { (void)r; return pvPortMalloc(s, "", 0); }
void _free_r(struct _reent *r, void *p) { (void)r; vPortFree(p, "", 0); }
void *_realloc_r(struct _reent *r, void *p, size_t s) { (void)r; return pvPortRealloc(p, s, "", 0); }
void *_calloc_r(struct _reent *r, size_t n, size_t s) { (void)r; return pvPortCalloc(n, s, "", 0); }
int _close_r(struct _reent *r, int fd) { (void)r; (void)fd; return -1; }
int _fstat_r(struct _reent *r, int fd, void *st) { (void)r; (void)fd; (void)st; return -1; }
int _lseek_r(struct _reent *r, int fd, int off, int w) { (void)r; (void)fd; (void)off; (void)w; return -1; }
int _read_r(struct _reent *r, int fd, void *b, size_t n) { (void)r; (void)fd; (void)b; (void)n; return -1; }
int _write_r(struct _reent *r, int fd, const void *b, size_t n) { (void)r; (void)fd; (void)b; return (int)n; }
int settimeofday(const struct timeval *tv, const struct timezone *tz) { (void)tv; (void)tz; return 0; }

/* Nestable ETS interrupt lock/unlock & PS-preserving ets_post wrapper (#6484) */
#define ETS_INTR_LOCK_NEST_MAX 12
static uint16_t s_ets_lock_stack[ETS_INTR_LOCK_NEST_MAX];
static uint8_t s_ets_lock_ptr = 0;

void IRAM_ATTR ets_intr_lock(void) {
    uint32_t ps;
    __asm__ __volatile__("rsil %0, 3" : "=a"(ps) :: "memory");
    if (s_ets_lock_ptr < ETS_INTR_LOCK_NEST_MAX) {
        s_ets_lock_stack[s_ets_lock_ptr++] = (uint16_t)ps;
    }
}

void IRAM_ATTR ets_intr_unlock(void) {
    if (s_ets_lock_ptr > 0) {
        uint32_t ps = s_ets_lock_stack[--s_ets_lock_ptr];
        __asm__ __volatile__("wsr %0, ps; rsync" :: "a"(ps) : "memory");
    } else {
        uint32_t tmp;
        __asm__ __volatile__("rsil %0, 0" : "=a"(tmp) :: "memory");
    }
}

extern bool ets_post_rom(uint8 prio, ETSSignal sig, ETSParam par);

bool IRAM_ATTR ets_post(uint8 prio, ETSSignal sig, ETSParam par) {
    uint32_t saved;
    __asm__ __volatile__("rsr %0, ps" : "=a"(saved));
    bool rc = ets_post_rom(prio, sig, par);
    __asm__ __volatile__("wsr %0, ps; rsync" :: "a"(saved) : "memory");
    return rc;
}

extern void ets_delay_us(uint32_t us);
void rom_ets_delay_us(uint32_t us) { ets_delay_us(us); }

void dhcps_start_LWIP2(struct ip_info *info, struct netif *nif) { (void)info; (void)nif; }
void dhcps_stop(void) {}

uint32_t gienah_sdk_free_heap(void) {
    return (uint32_t)xPortGetFreeHeapSize();
}

/* ============================================================================
 * 2. ESP8266 RF PHY Init Data (`26 MHz` Crystal) & Boot Entry (`app_entry`)
 * ============================================================================ */

static const uint8_t phy_init_data[128] = {
    5, 8, 4, 2, 5, 5, 5, 2, 5, 0, 4, 5, 5, 4, 5, 5,
    4, 254, 253, 255, 240, 240, 240, 224, 224, 224, 225, 10, 0xff, 0xff, 0xf8, 0,
    0xf8, 0xf8, 78, 74, 70, 64, 60, 56, 0, 0, 1, 1, 2, 3, 4, 5,
    1, /* [48] = 1 -> 26 MHz crystal */
    0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    225, 10, 0, 0, 0, 0, 0, 0, 0, 0, 1, 147, 67, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 33, 0, 0, 0, 0,
    0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0
};

static bool s_spoof_phy_data = false;

extern int __real_spi_flash_read(uint32_t addr, uint32_t *dst, size_t size);

int IRAM_ATTR __wrap_spi_flash_read(uint32_t addr, uint32_t *dst, size_t size) {
    if (!s_spoof_phy_data || size != 128) {
        return __real_spi_flash_read(addr, dst, size);
    }
    memcpy(dst, phy_init_data, sizeof(phy_init_data));
    return 0;
}

uint32_t user_rf_cal_sector_set(void) {
    s_spoof_phy_data = true;
    return (flashchip->chip_size / 4096u) - 4u;
}

void user_rf_pre_init(void) {
    s_spoof_phy_data = false;
}

void IRAM_ATTR user_spi_flash_dio_to_qio_pre_init(void) {}

void __attribute__((section(".text.app_entry"))) app_entry(void) {
    call_user_start();
}

int IRAM_ATTR __wrap_system_restart_local(void) {
    extern int __real_system_restart_local(void);
    return __real_system_restart_local();
}

/* ============================================================================
 * 3. Millisecond Monotonic Clock (`millis()` required by `liblwip2`)
 * ============================================================================ */

static uint32_t s_last_us = 0;
static uint32_t s_us_wraps = 0;

unsigned long IRAM_ATTR millis(void) {
    uint32_t ps = irq_lock();
    uint32_t now_us = system_get_time();
    if (now_us < s_last_us) {
        s_us_wraps++;
    }
    s_last_us = now_us;
    uint32_t wraps = s_us_wraps;
    irq_unlock(ps);

    uint64_t total_us = (((uint64_t)wraps) << 32) | (uint64_t)now_us;
    return (unsigned long)(total_us / 1000ULL);
}

/* ============================================================================
 * 4. Wi-Fi Station, SoftAP & Async 2.4 GHz AP Scan Bridge
 * ============================================================================ */

typedef struct {
    uint8_t connected;
    uint8_t ip[4];
    uint8_t ssid[32];
    uint8_t ssid_len;
    int8_t  rssi;
    uint8_t channel;
} CStationInfo;

typedef struct {
    uint8_t ssid[32];
    uint8_t ssid_len;
    uint8_t bssid[6];
    int8_t  rssi;
    uint8_t channel;
    uint8_t authmode;
} CScanApItem;

#define MAX_CACHED_APS 16
static CScanApItem s_scan_cache[MAX_CACHED_APS];
static size_t s_scan_cached_n = 0;
static size_t s_scan_total_n = 0;
static bool s_scan_busy = false;

static void on_wifi_scan_done(void *arg, STATUS status) {
    s_scan_busy = false;
    if (status != OK || arg == NULL) {
        return;
    }
    struct bss_info *bss = (struct bss_info *)arg;
    size_t stored = 0;
    size_t total = 0;
    while (bss != NULL) {
        total++;
        if (stored < MAX_CACHED_APS && bss->ssid_len > 0) {
            CScanApItem *dst = &s_scan_cache[stored];
            uint8_t sl = bss->ssid_len > 32 ? 32 : bss->ssid_len;
            memcpy(dst->ssid, bss->ssid, sl);
            dst->ssid_len = sl;
            memcpy(dst->bssid, bss->bssid, 6);
            dst->rssi = bss->rssi;
            dst->channel = bss->channel;
            dst->authmode = (uint8_t)bss->authmode;
            stored++;
        }
        bss = STAILQ_NEXT(bss, next);
    }
    s_scan_cached_n = stored;
    s_scan_total_n = total;
}

static void trigger_bg_scan(void) {
    if (!s_scan_busy && (wifi_get_opmode() & STATION_MODE) != 0) {
        if (wifi_station_scan(NULL, on_wifi_scan_done)) {
            s_scan_busy = true;
        }
    }
}

void gienah_sdk_wifi_status(CStationInfo *out) {
    memset(out, 0, sizeof(*out));
    out->rssi = -100;

    uint8_t st = wifi_station_get_connect_status();
    struct ip_info ipi;
    memset(&ipi, 0, sizeof(ipi));
    if (st == STATION_GOT_IP && wifi_get_ip_info(STATION_IF, &ipi) && ipi.ip.addr != 0) {
        out->connected = 1;
        uint32_t a = ipi.ip.addr;
        out->ip[0] = (uint8_t)(a & 0xFFu);
        out->ip[1] = (uint8_t)((a >> 8) & 0xFFu);
        out->ip[2] = (uint8_t)((a >> 16) & 0xFFu);
        out->ip[3] = (uint8_t)((a >> 24) & 0xFFu);
        sint8 r = wifi_station_get_rssi();
        out->rssi = (r >= 0 || r < -120) ? -60 : (int8_t)r;
        out->channel = wifi_get_channel();

        struct station_config cfg;
        memset(&cfg, 0, sizeof(cfg));
        if (wifi_station_get_config(&cfg)) {
            size_t sl = strlen((const char *)cfg.ssid);
            if (sl > 32) sl = 32;
            memcpy(out->ssid, cfg.ssid, sl);
            out->ssid_len = (uint8_t)sl;
        }
    }
}

int32_t gienah_sdk_wifi_connect(
    const uint8_t *ssid_ptr,
    size_t ssid_len,
    const uint8_t *pass_ptr,
    size_t pass_len
) {
    if (ssid_ptr == NULL || ssid_len == 0 || ssid_len > 32 || pass_len > 64) {
        return -1;
    }
    wifi_set_opmode_current(STATION_MODE);
    wifi_station_set_auto_connect(1);
    wifi_station_set_reconnect_policy(true);

    struct station_config cfg;
    memset(&cfg, 0, sizeof(cfg));
    memcpy(cfg.ssid, ssid_ptr, ssid_len);
    if (pass_ptr != NULL && pass_len > 0) {
        memcpy(cfg.password, pass_ptr, pass_len);
    }
    cfg.bssid_set = 0;

    wifi_station_disconnect();
    if (!wifi_station_set_config_current(&cfg)) {
        return -2;
    }
    if (!wifi_station_connect()) {
        return -3;
    }
    return 0;
}

int32_t gienah_sdk_wifi_start_ap(
    const uint8_t *ssid_ptr,
    size_t ssid_len,
    const uint8_t *pass_ptr,
    size_t pass_len
) {
    if (ssid_ptr == NULL || ssid_len == 0 || ssid_len > 32) {
        return -1;
    }
    wifi_set_opmode_current(STATIONAP_MODE);
    struct softap_config ap;
    memset(&ap, 0, sizeof(ap));
    memcpy(ap.ssid, ssid_ptr, ssid_len);
    ap.ssid_len = (uint8_t)ssid_len;
    ap.channel = 6;
    ap.max_connection = 4;
    if (pass_ptr != NULL && pass_len >= 8 && pass_len < 64) {
        memcpy(ap.password, pass_ptr, pass_len);
        ap.authmode = AUTH_WPA2_PSK;
    } else {
        ap.authmode = AUTH_OPEN;
    }
    return wifi_softap_set_config_current(&ap) ? 0 : -2;
}

int32_t gienah_sdk_wifi_clear(void) {
    struct station_config cfg;
    memset(&cfg, 0, sizeof(cfg));
    wifi_station_disconnect();
    wifi_station_set_config_current(&cfg);
    return 0;
}

size_t gienah_sdk_wifi_scan(CScanApItem *out_items, size_t max_items, size_t *out_total) {
    trigger_bg_scan();
    size_t n = s_scan_cached_n < max_items ? s_scan_cached_n : max_items;
    if (n > 0 && out_items != NULL) {
        memcpy(out_items, s_scan_cache, n * sizeof(CScanApItem));
    }
    if (out_total != NULL) {
        *out_total = s_scan_total_n;
    }
    return n;
}

/* ============================================================================
 * 5. Non-Blocking 4-Socket lwIP2 TCP Multiplexer (Buffered RX & Async TX Drain)
 * ============================================================================ */

#define MAX_SOCKETS  4
#define SOCK_RX_CAP  768
#define SOCK_TX_INIT 6656
#define SOCK_TX_MAX  7680

typedef struct {
    struct tcp_pcb *pcb;
    uint8_t in_use;
    uint8_t connected;
    uint8_t is_inbound_unaccepted;
    uint8_t peer_closed;
    uint8_t close_when_drained;
    uint16_t rx_head;
    uint16_t rx_len;
    uint8_t  rx_buf[SOCK_RX_CAP];
    uint8_t *tx_buf;
    uint16_t tx_head;
    uint16_t tx_len;
    uint16_t tx_cap;
} LwipSockSlot;

static LwipSockSlot s_socks[MAX_SOCKETS];
static struct tcp_pcb *s_listen_pcb = NULL;
static uint16_t s_listen_port = 0;

static void sock_free_tx(LwipSockSlot *s) {
    if (s->tx_buf != NULL) {
        vPortFree(s->tx_buf, "", 0);
        s->tx_buf = NULL;
    }
    s->tx_head = 0;
    s->tx_len = 0;
    s->tx_cap = 0;
}

static void sock_reset_slot(LwipSockSlot *s) {
    sock_free_tx(s);
    s->pcb = NULL;
    s->in_use = 0;
    s->connected = 0;
    s->is_inbound_unaccepted = 0;
    s->peer_closed = 0;
    s->close_when_drained = 0;
    s->rx_head = 0;
    s->rx_len = 0;
}

static void sock_pump_tx(LwipSockSlot *s) {
    if (s->pcb == NULL) {
        sock_free_tx(s);
        return;
    }
    while (s->tx_head < s->tx_len) {
        u16_t avail = tcp_sndbuf(s->pcb);
        if (avail == 0) {
            break;
        }
        uint16_t rem = s->tx_len - s->tx_head;
        u16_t chunk = rem < avail ? rem : avail;
        u8_t flags = TCP_WRITE_FLAG_COPY;
        if (s->tx_head + chunk < s->tx_len) {
            flags |= TCP_WRITE_FLAG_MORE;
        }
        err_t err = tcp_write(s->pcb, s->tx_buf + s->tx_head, chunk, flags);
        if (err != ERR_OK) {
            break;
        }
        s->tx_head = (uint16_t)(s->tx_head + chunk);
    }
    tcp_output(s->pcb);

    if (s->tx_head >= s->tx_len) {
        sock_free_tx(s);
        if (s->close_when_drained) {
            struct tcp_pcb *pcb = s->pcb;
            tcp_arg(pcb, NULL);
            tcp_recv(pcb, NULL);
            tcp_sent(pcb, NULL);
            tcp_err(pcb, NULL);
            if (tcp_close(pcb) != ERR_OK) {
                tcp_abort(pcb);
            }
            sock_reset_slot(s);
        }
    }
}

static err_t on_tcp_sent(void *arg, struct tcp_pcb *tpcb, u16_t len) {
    (void)tpcb;
    (void)len;
    LwipSockSlot *s = (LwipSockSlot *)arg;
    if (s != NULL && s->in_use) {
        sock_pump_tx(s);
    }
    return ERR_OK;
}

static err_t on_tcp_recv(void *arg, struct tcp_pcb *tpcb, struct pbuf *p, err_t err) {
    (void)err;
    LwipSockSlot *s = (LwipSockSlot *)arg;
    if (s == NULL || !s->in_use) {
        if (p != NULL) {
            pbuf_free(p);
        }
        return ERR_OK;
    }
    if (p == NULL) {
        /* Remote peer sent FIN */
        s->peer_closed = 1;
        s->connected = 0;
        return ERR_OK;
    }

    uint16_t free_space = (uint16_t)(SOCK_RX_CAP - s->rx_len);
    uint16_t accepted = 0;
    struct pbuf *q = p;
    while (q != NULL && accepted < free_space) {
        uint16_t can = (uint16_t)(free_space - accepted);
        uint16_t take = q->len < can ? q->len : can;
        const uint8_t *src = (const uint8_t *)q->payload;
        for (uint16_t i = 0; i < take; i++) {
            uint16_t pos = (uint16_t)((s->rx_head + s->rx_len) % SOCK_RX_CAP);
            s->rx_buf[pos] = src[i];
            s->rx_len++;
        }
        accepted = (uint16_t)(accepted + take);
        q = q->next;
    }
    if (accepted > 0) {
        tcp_recved(tpcb, accepted);
    }
    pbuf_free(p);
    return ERR_OK;
}

static void on_tcp_err(void *arg, err_t err) {
    (void)err;
    LwipSockSlot *s = (LwipSockSlot *)arg;
    if (s != NULL) {
        /* lwIP already freed the PCB before calling err_fn */
        s->pcb = NULL;
        s->connected = 0;
        s->peer_closed = 1;
        if (s->close_when_drained) {
            sock_reset_slot(s);
        }
    }
}

static void bind_pcb_callbacks(LwipSockSlot *s, struct tcp_pcb *pcb) {
    tcp_arg(pcb, s);
    tcp_recv(pcb, on_tcp_recv);
    tcp_sent(pcb, on_tcp_sent);
    tcp_err(pcb, on_tcp_err);
}

static int alloc_sock_slot(void) {
    for (int i = 0; i < MAX_SOCKETS; i++) {
        if (!s_socks[i].in_use) {
            sock_reset_slot(&s_socks[i]);
            s_socks[i].in_use = 1;
            return i;
        }
    }
    return -1;
}

static err_t on_tcp_accept(void *arg, struct tcp_pcb *newpcb, err_t err) {
    (void)arg;
    if (err != ERR_OK || newpcb == NULL) {
        return ERR_VAL;
    }
    int idx = alloc_sock_slot();
    if (idx < 0) {
        tcp_abort(newpcb);
        return ERR_ABRT;
    }
    LwipSockSlot *s = &s_socks[idx];
    s->pcb = newpcb;
    s->connected = 1;
    s->is_inbound_unaccepted = 1;
    tcp_nagle_disable(newpcb);
    bind_pcb_callbacks(s, newpcb);
    return ERR_OK;
}

int32_t gienah_sdk_tcp_listen(uint16_t port) {
    if (s_listen_pcb != NULL && s_listen_port == port) {
        return 0;
    }
    if (s_listen_pcb != NULL) {
        tcp_close(s_listen_pcb);
        s_listen_pcb = NULL;
    }
    struct tcp_pcb *pcb = tcp_new();
    if (pcb == NULL) {
        return -1;
    }
    ip_set_option(pcb, SOF_REUSEADDR);
    if (tcp_bind(pcb, IP_ADDR_ANY, port) != ERR_OK) {
        tcp_close(pcb);
        return -2;
    }
    struct tcp_pcb *lpcb = tcp_listen_with_backlog(pcb, 3);
    if (lpcb == NULL) {
        tcp_close(pcb);
        return -3;
    }
    tcp_accept(lpcb, on_tcp_accept);
    s_listen_pcb = lpcb;
    s_listen_port = port;
    return 0;
}

int32_t gienah_sdk_tcp_accept(void) {
    for (int i = 0; i < MAX_SOCKETS; i++) {
        if (s_socks[i].in_use && !s_socks[i].close_when_drained && s_socks[i].is_inbound_unaccepted) {
            s_socks[i].is_inbound_unaccepted = 0;
            return i;
        }
    }
    return -1;
}

static err_t on_tcp_connected(void *arg, struct tcp_pcb *tpcb, err_t err) {
    LwipSockSlot *s = (LwipSockSlot *)arg;
    if (s == NULL || !s->in_use) {
        return ERR_OK;
    }
    if (err == ERR_OK) {
        s->connected = 1;
        tcp_nagle_disable(tpcb);
        sock_pump_tx(s);
    } else {
        s->connected = 0;
        s->peer_closed = 1;
    }
    return ERR_OK;
}

int32_t gienah_sdk_tcp_connect(const uint8_t *ip4, uint16_t port) {
    if (ip4 == NULL || port == 0) {
        return -1;
    }
    int idx = alloc_sock_slot();
    if (idx < 0) {
        return -2;
    }
    struct tcp_pcb *pcb = tcp_new();
    if (pcb == NULL) {
        sock_reset_slot(&s_socks[idx]);
        return -3;
    }
    LwipSockSlot *s = &s_socks[idx];
    s->pcb = pcb;
    s->connected = 0;
    bind_pcb_callbacks(s, pcb);

    ip_addr_t dst;
    IP4_ADDR(&dst, ip4[0], ip4[1], ip4[2], ip4[3]);
    if (tcp_connect(pcb, &dst, port, on_tcp_connected) != ERR_OK) {
        tcp_arg(pcb, NULL);
        tcp_err(pcb, NULL);
        tcp_abort(pcb);
        sock_reset_slot(s);
        return -4;
    }
    return idx;
}

int32_t gienah_sdk_tcp_is_connected(uint8_t sock) {
    if (sock >= MAX_SOCKETS) {
        return 0;
    }
    LwipSockSlot *s = &s_socks[sock];
    if (!s->in_use || s->close_when_drained) {
        return 0;
    }
    return (s->connected && !s->peer_closed && s->pcb != NULL) ? 1 : 0;
}

int32_t gienah_sdk_tcp_send(uint8_t sock, const uint8_t *data, size_t len) {
    if (sock >= MAX_SOCKETS || data == NULL) {
        return -1;
    }
    LwipSockSlot *s = &s_socks[sock];
    if (!s->in_use || s->close_when_drained || s->pcb == NULL || s->peer_closed) {
        return -2;
    }
    if (len == 0) {
        return 0;
    }

    uint16_t unread = (uint16_t)(s->tx_len - s->tx_head);
    if ((size_t)unread + len > SOCK_TX_MAX) {
        return -3;
    }

    /* Fast path: if queue is empty and data fits directly into lwIP sndbuf, avoid extra heap alloc */
    if (unread == 0 && s->connected && len <= tcp_sndbuf(s->pcb)) {
        if (tcp_write(s->pcb, data, (u16_t)len, TCP_WRITE_FLAG_COPY) == ERR_OK) {
            tcp_output(s->pcb);
            return (int32_t)len;
        }
    }

    /* Compact or grow per-socket TX stream buffer */
    if (s->tx_head > 0 && unread > 0) {
        memmove(s->tx_buf, s->tx_buf + s->tx_head, unread);
        s->tx_head = 0;
        s->tx_len = unread;
    } else if (unread == 0) {
        s->tx_head = 0;
        s->tx_len = 0;
    }

    uint16_t needed = (uint16_t)(s->tx_len + len);
    if (needed > s->tx_cap) {
        uint16_t new_cap = s->tx_cap == 0 ? SOCK_TX_INIT : s->tx_cap;
        if (new_cap < needed) {
            new_cap = needed <= SOCK_TX_MAX ? SOCK_TX_MAX : needed;
        }
        uint8_t *nb = (uint8_t *)pvPortRealloc(s->tx_buf, new_cap, "", 0);
        if (nb == NULL) {
            return -4;
        }
        s->tx_buf = nb;
        s->tx_cap = new_cap;
    }

    memcpy(s->tx_buf + s->tx_len, data, len);
    s->tx_len = (uint16_t)(s->tx_len + len);
    if (s->connected) {
        sock_pump_tx(s);
    }
    return (int32_t)len;
}

int32_t gienah_sdk_tcp_recv(uint8_t sock, uint8_t *buf, size_t max_len) {
    if (sock >= MAX_SOCKETS || buf == NULL) {
        return -1;
    }
    LwipSockSlot *s = &s_socks[sock];
    if (!s->in_use || s->close_when_drained) {
        return -2;
    }
    if (s->rx_len == 0) {
        return 0;
    }
    uint16_t take = max_len < s->rx_len ? (uint16_t)max_len : s->rx_len;
    for (uint16_t i = 0; i < take; i++) {
        buf[i] = s->rx_buf[s->rx_head];
        s->rx_head = (uint16_t)((s->rx_head + 1u) % SOCK_RX_CAP);
    }
    s->rx_len = (uint16_t)(s->rx_len - take);
    return (int32_t)take;
}

int32_t gienah_sdk_tcp_close(uint8_t sock) {
    if (sock >= MAX_SOCKETS) {
        return -1;
    }
    LwipSockSlot *s = &s_socks[sock];
    if (!s->in_use) {
        return 0;
    }
    s->is_inbound_unaccepted = 0;
    if (s->pcb != NULL && !s->peer_closed && s->tx_head < s->tx_len) {
        /* Drain remaining queued HTTP/MQTT response bytes asynchronously via on_tcp_sent! */
        s->close_when_drained = 1;
        sock_pump_tx(s);
        return 0;
    }
    if (s->pcb != NULL) {
        struct tcp_pcb *pcb = s->pcb;
        tcp_arg(pcb, NULL);
        tcp_recv(pcb, NULL);
        tcp_sent(pcb, NULL);
        tcp_err(pcb, NULL);
        if (tcp_close(pcb) != ERR_OK) {
            tcp_abort(pcb);
        }
    }
    sock_reset_slot(s);
    return 0;
}

/* ============================================================================
 * 6. Flash, Hardware RNG, Reset Reason, RTC OTA Handoff & 10 ms OS Timer
 * ============================================================================ */

int32_t gienah_sdk_flash_read(uint32_t addr, uint32_t *dst, uint32_t size) {
    return (int32_t)spi_flash_read(addr, dst, size);
}

int32_t gienah_sdk_flash_write(uint32_t addr, const uint32_t *src, uint32_t size) {
    return (int32_t)spi_flash_write(addr, (uint32_t *)src, size);
}

int32_t gienah_sdk_flash_erase_sector(uint16_t sec) {
    return (int32_t)spi_flash_erase_sector(sec);
}

uint32_t gienah_sdk_random_u32(void) {
    volatile uint32_t *wdev_rnd = (volatile uint32_t *)0x3FF20E44u;
    return (*wdev_rnd) ^ (uint32_t)os_random() ^ system_get_time();
}

uint32_t gienah_sdk_reset_reason(void) {
    struct rst_info *ri = system_get_rst_info();
    return ri != NULL ? ri->reason : 0u;
}

void gienah_sdk_rtc_write(const uint32_t *words32, size_t count) {
    system_rtc_mem_write(64, words32, (uint16_t)(count * 4u));
}

void __attribute__((noreturn)) gienah_sdk_reboot(void) {
    system_restart();
    while (1) {}
}

static os_timer_t s_gienah_tick_timer;

static void on_gienah_timer_tick(void *arg) {
    (void)arg;
    system_soft_wdt_feed();
    gienah_rust_tick((uint32_t)millis());
}

static void on_sdk_init_done(void) {
    gienah_rust_init();
    trigger_bg_scan();

    os_timer_disarm(&s_gienah_tick_timer);
    os_timer_setfn(&s_gienah_tick_timer, (os_timer_func_t *)on_gienah_timer_tick, NULL);
    os_timer_arm(&s_gienah_tick_timer, 10, 1);
}

void user_init(void) {
    system_update_cpu_freq(80);
    uart_div_modify(0, UART_CLK_FREQ / 115200u);
    os_install_putc1((void *)0);
    system_set_os_print(0);

    memset(s_socks, 0, sizeof(s_socks));
    system_init_done_cb(on_sdk_init_done);
}
