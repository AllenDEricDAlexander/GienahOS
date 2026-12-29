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
/* Arduino lwIP2 glue.h uses this tag before the SDK defines it. */
struct ip_info;
#include "user_interface.h"

#include "lwip/dns.h"
#include "lwip/err.h"
#include "lwip/ip.h"
#include "lwip/ip_addr.h"
#include "lwip/napt.h"
#include "lwip/netif.h"
#include "lwip/pbuf.h"
#include "lwip/tcp.h"
#include "lwip/udp.h"

extern struct netif netif_git[2];
extern void wifi_softap_set_station_info(uint8_t *mac, struct ipv4_addr *ip);

extern void call_user_start(void);
extern void gienah_rust_init(void);
extern void gienah_rust_tick(uint32_t now_ms);

/* ============================================================================
 * 1. Interrupt-Safe Coalescing DRAM Heap (`_heap_start .. 0x3FFFC000`)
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
static uint32_t s_heap_min_free = 0;
static uint32_t s_heap_total = 0;
static uint32_t s_heap_failures = 0;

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
    s_heap_total = payload;
    s_heap_min_free = payload;
}

void * IRAM_ATTR pvPortMalloc(size_t size, const char *file, int line) {
    (void)file;
    (void)line;
    if (size == 0) {
        size = 8;
    }
    if (size > 80u * 1024u) {
        uint32_t saved = irq_lock();
        s_heap_failures++;
        irq_unlock(saved);
        return NULL;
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
            if (s_heap_free_bytes < s_heap_min_free) s_heap_min_free = s_heap_free_bytes;
            irq_unlock(ps);
            return (void *)(cur + 1);
        }
        cur = cur->next;
    }
    s_heap_failures++;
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
    if (size > 80u * 1024u) {
        uint32_t saved = irq_lock();
        s_heap_failures++;
        irq_unlock(saved);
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
            if (s_heap_free_bytes < s_heap_min_free) s_heap_min_free = s_heap_free_bytes;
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

/* Match gienah_hal::PlatformHeap. Keep the SDK and Rust allocators separate. */
typedef struct {
    uint32_t total, free, minimum_free, largest, failures;
} PlatformHeap;

void gienah_sdk_heap_stats(PlatformHeap *stats) {
    uint32_t ps = irq_lock();
    heap_ensure_init();
    stats->total = s_heap_total;
    stats->free = s_heap_free_bytes;
    stats->minimum_free = s_heap_min_free;
    stats->failures = s_heap_failures;
    stats->largest = 0;
    for (const HeapBlock *p = s_heap_head; p; p = p->next) {
        if (!BLK_USED(p) && BLK_SIZE(p) > stats->largest) stats->largest = BLK_SIZE(p);
    }
    irq_unlock(ps);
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
 * 3.5 Bounded Static DHCPv4 Server & lwIP2 IPv4 NAPT Router for SoftAP Relay
 * ============================================================================ */

#define DHCPS_SERVER_PORT 67
#define DHCPS_CLIENT_PORT 68
#define DHCPS_MAX_LEASES  8
#define DHCPS_FIRST_HOST  100u
#define DHCPS_LEASE_SEC   3600u
#define DHCPS_LEASE_MS    (DHCPS_LEASE_SEC * 1000u)

#define DHCP_OP_BOOTREQUEST 1u
#define DHCP_OP_BOOTREPLY   2u
#define DHCP_HTYPE_ETH      1u
#define DHCP_HLEN_ETH       6u

#define DHCP_MSG_DISCOVER 1u
#define DHCP_MSG_OFFER    2u
#define DHCP_MSG_REQUEST  3u
#define DHCP_MSG_DECLINE  4u
#define DHCP_MSG_ACK      5u
#define DHCP_MSG_NAK      6u
#define DHCP_MSG_RELEASE  7u

#define GIENAH_NAPT_MAX     64
#define GIENAH_PORTMAP_MAX  8
#define PORTAL_PRIMARY_IP   0x0104A8C0u /* 192.168.4.1 */
#define PORTAL_ALT_IP       0x0105A8C0u /* 192.168.5.1 (if upstream STA uses 192.168.4.0/24) */
#define PORTAL_NETMASK      0x00FFFFFFu /* 255.255.255.0 */

typedef struct {
    uint8_t mac[6];
    uint8_t host_octet;
    uint8_t in_use;
    uint32_t updated_ms;
} DhcpLeaseSlot;

static struct udp_pcb *s_dhcps_pcb = NULL;
static DhcpLeaseSlot s_dhcps_leases[DHCPS_MAX_LEASES];
static uint32_t s_dhcps_server_ip = PORTAL_PRIMARY_IP;
static uint32_t s_dhcps_netmask = PORTAL_NETMASK;
static uint8_t s_dhcps_pkt[320];

static bool s_napt_inited = false;
static bool s_napt_active = false;
static uint32_t s_desired_ap_ip = PORTAL_PRIMARY_IP;

static void wifi_resolve_ap_dns(uint32_t *dns1_out, uint32_t *dns2_out) {
    const uint32_t alidns = 0x050505DFu; /* 223.5.5.5 */
    const uint32_t gdns = 0x08080808u;   /* 8.8.8.8 */
    uint32_t d1 = 0;

    const ip_addr_t *srv0 = dns_getserver(0);
    if (srv0 != NULL && ip_2_ip4(srv0)->addr != 0) {
        d1 = ip_2_ip4(srv0)->addr;
    } else if (wifi_get_opmode() & STATION_MODE) {
        struct ip_info sta_ip;
        memset(&sta_ip, 0, sizeof(sta_ip));
        if (wifi_get_ip_info(STATION_IF, &sta_ip) && sta_ip.gw.addr != 0) {
            d1 = sta_ip.gw.addr;
        }
    }
    if (d1 == 0) {
        d1 = alidns;
    }
    if (dns1_out != NULL) {
        *dns1_out = d1;
    }
    if (dns2_out != NULL) {
        *dns2_out = (d1 == alidns) ? gdns : alidns;
    }
}

static uint8_t wifi_dhcps_lease_count(void) {
    uint32_t now = (uint32_t)millis();
    uint8_t count = 0;
    for (size_t i = 0; i < DHCPS_MAX_LEASES; i++) {
        if (s_dhcps_leases[i].in_use && (uint32_t)(now - s_dhcps_leases[i].updated_ms) < DHCPS_LEASE_MS) {
            count++;
        }
    }
    return count;
}

static uint32_t dhcps_make_ip(uint8_t host_octet) {
    return (s_dhcps_server_ip & s_dhcps_netmask) | ((uint32_t)host_octet << 24);
}

static void dhcps_release_mac(const uint8_t mac[6]) {
    for (size_t i = 0; i < DHCPS_MAX_LEASES; i++) {
        if (s_dhcps_leases[i].in_use && memcmp(s_dhcps_leases[i].mac, mac, 6) == 0) {
            s_dhcps_leases[i].in_use = 0;
            struct ipv4_addr zero_ip;
            zero_ip.addr = 0;
            wifi_softap_set_station_info((uint8_t *)mac, &zero_ip);
        }
    }
}

static uint32_t dhcps_assign_ip(const uint8_t mac[6], uint32_t requested_ip, uint32_t now_ms) {
    for (size_t i = 0; i < DHCPS_MAX_LEASES; i++) {
        if (s_dhcps_leases[i].in_use && memcmp(s_dhcps_leases[i].mac, mac, 6) == 0) {
            s_dhcps_leases[i].updated_ms = now_ms;
            return dhcps_make_ip(s_dhcps_leases[i].host_octet);
        }
    }

    uint32_t prefix = s_dhcps_server_ip & s_dhcps_netmask;
    if (requested_ip != 0 && (requested_ip & s_dhcps_netmask) == prefix) {
        uint8_t host = (uint8_t)(requested_ip >> 24);
        if (host >= DHCPS_FIRST_HOST && host < DHCPS_FIRST_HOST + DHCPS_MAX_LEASES) {
            size_t idx = (size_t)(host - DHCPS_FIRST_HOST);
            if (!s_dhcps_leases[idx].in_use ||
                (uint32_t)(now_ms - s_dhcps_leases[idx].updated_ms) >= DHCPS_LEASE_MS) {
                memcpy(s_dhcps_leases[idx].mac, mac, 6);
                s_dhcps_leases[idx].host_octet = host;
                s_dhcps_leases[idx].in_use = 1;
                s_dhcps_leases[idx].updated_ms = now_ms;
                return dhcps_make_ip(host);
            }
        }
    }

    size_t victim = 0;
    uint32_t oldest_age = 0;
    for (size_t i = 0; i < DHCPS_MAX_LEASES; i++) {
        if (!s_dhcps_leases[i].in_use) {
            victim = i;
            break;
        }
        uint32_t age = (uint32_t)(now_ms - s_dhcps_leases[i].updated_ms);
        if (age >= DHCPS_LEASE_MS) {
            victim = i;
            break;
        }
        if (age >= oldest_age) {
            oldest_age = age;
            victim = i;
        }
    }

    uint8_t host = (uint8_t)(DHCPS_FIRST_HOST + victim);
    memcpy(s_dhcps_leases[victim].mac, mac, 6);
    s_dhcps_leases[victim].host_octet = host;
    s_dhcps_leases[victim].in_use = 1;
    s_dhcps_leases[victim].updated_ms = now_ms;
    return dhcps_make_ip(host);
}

static void dhcps_send_reply(
    struct udp_pcb *pcb,
    const uint8_t xid[4],
    const uint8_t flags[2],
    const uint8_t chaddr[6],
    uint32_t yiaddr,
    uint8_t msg_type
) {
    struct pbuf *resp = pbuf_alloc(PBUF_TRANSPORT, 300, PBUF_RAM);
    if (resp == NULL) {
        return;
    }
    memset(s_dhcps_pkt, 0, 300);
    s_dhcps_pkt[0] = DHCP_OP_BOOTREPLY;
    s_dhcps_pkt[1] = DHCP_HTYPE_ETH;
    s_dhcps_pkt[2] = DHCP_HLEN_ETH;
    s_dhcps_pkt[3] = 0;
    memcpy(&s_dhcps_pkt[4], xid, 4);
    memcpy(&s_dhcps_pkt[10], flags, 2);
    if (msg_type != DHCP_MSG_NAK) {
        memcpy(&s_dhcps_pkt[16], &yiaddr, 4);
    }
    memcpy(&s_dhcps_pkt[20], &s_dhcps_server_ip, 4);
    memcpy(&s_dhcps_pkt[28], chaddr, 6);
    s_dhcps_pkt[236] = 0x63;
    s_dhcps_pkt[237] = 0x82;
    s_dhcps_pkt[238] = 0x53;
    s_dhcps_pkt[239] = 0x63;

    size_t o = 240;
    s_dhcps_pkt[o++] = 53;
    s_dhcps_pkt[o++] = 1;
    s_dhcps_pkt[o++] = msg_type;

    s_dhcps_pkt[o++] = 54;
    s_dhcps_pkt[o++] = 4;
    memcpy(&s_dhcps_pkt[o], &s_dhcps_server_ip, 4);
    o += 4;

    if (msg_type != DHCP_MSG_NAK) {
        uint32_t lease_be = ((DHCPS_LEASE_SEC & 0xFFu) << 24) |
                            ((DHCPS_LEASE_SEC & 0xFF00u) << 8) |
                            ((DHCPS_LEASE_SEC >> 8) & 0xFF00u) |
                            ((DHCPS_LEASE_SEC >> 24) & 0xFFu);
        s_dhcps_pkt[o++] = 51;
        s_dhcps_pkt[o++] = 4;
        memcpy(&s_dhcps_pkt[o], &lease_be, 4);
        o += 4;

        s_dhcps_pkt[o++] = 1;
        s_dhcps_pkt[o++] = 4;
        memcpy(&s_dhcps_pkt[o], &s_dhcps_netmask, 4);
        o += 4;

        s_dhcps_pkt[o++] = 3;
        s_dhcps_pkt[o++] = 4;
        memcpy(&s_dhcps_pkt[o], &s_dhcps_server_ip, 4);
        o += 4;

        uint32_t dns1 = 0, dns2 = 0;
        wifi_resolve_ap_dns(&dns1, &dns2);
        s_dhcps_pkt[o++] = 6;
        s_dhcps_pkt[o++] = 8;
        memcpy(&s_dhcps_pkt[o], &dns1, 4);
        o += 4;
        memcpy(&s_dhcps_pkt[o], &dns2, 4);
        o += 4;

        uint32_t bcast = (s_dhcps_server_ip & s_dhcps_netmask) | (~s_dhcps_netmask);
        s_dhcps_pkt[o++] = 28;
        s_dhcps_pkt[o++] = 4;
        memcpy(&s_dhcps_pkt[o], &bcast, 4);
        o += 4;
    }
    s_dhcps_pkt[o++] = 255;

    if (pbuf_take(resp, s_dhcps_pkt, 300) == ERR_OK) {
        (void)udp_sendto_if(pcb, resp, IP_ADDR_BROADCAST, DHCPS_CLIENT_PORT, &netif_git[SOFTAP_IF]);
    }
    pbuf_free(resp);
}

static void on_dhcps_recv(
    void *arg,
    struct udp_pcb *pcb,
    struct pbuf *p,
    const ip_addr_t *addr,
    u16_t port
) {
    (void)arg;
    (void)addr;
    (void)port;
    if (p == NULL) {
        return;
    }
    if (ip_current_input_netif() != &netif_git[SOFTAP_IF] || p->tot_len < 240) {
        pbuf_free(p);
        return;
    }
    uint16_t len = p->tot_len < sizeof(s_dhcps_pkt) ? p->tot_len : (uint16_t)sizeof(s_dhcps_pkt);
    uint16_t copied = pbuf_copy_partial(p, s_dhcps_pkt, len, 0);
    pbuf_free(p);
    if (copied < 240 ||
        s_dhcps_pkt[0] != DHCP_OP_BOOTREQUEST ||
        s_dhcps_pkt[2] != DHCP_HLEN_ETH ||
        s_dhcps_pkt[236] != 0x63 ||
        s_dhcps_pkt[237] != 0x82 ||
        s_dhcps_pkt[238] != 0x53 ||
        s_dhcps_pkt[239] != 0x63) {
        return;
    }

    uint8_t xid[4], flags[2], chaddr[6];
    uint32_t ciaddr = 0, req_ip = 0, server_id = 0;
    uint8_t msg_type = 0;
    memcpy(xid, &s_dhcps_pkt[4], 4);
    memcpy(flags, &s_dhcps_pkt[10], 2);
    memcpy(&ciaddr, &s_dhcps_pkt[12], 4);
    memcpy(chaddr, &s_dhcps_pkt[28], 6);

    size_t pos = 240;
    while (pos < copied) {
        uint8_t opt = s_dhcps_pkt[pos++];
        if (opt == 0) {
            continue;
        }
        if (opt == 255 || pos >= copied) {
            break;
        }
        uint8_t olen = s_dhcps_pkt[pos++];
        if (pos + olen > copied) {
            break;
        }
        if (opt == 53 && olen == 1) {
            msg_type = s_dhcps_pkt[pos];
        } else if (opt == 50 && olen == 4) {
            memcpy(&req_ip, &s_dhcps_pkt[pos], 4);
        } else if (opt == 54 && olen == 4) {
            memcpy(&server_id, &s_dhcps_pkt[pos], 4);
        }
        pos += olen;
    }

    uint32_t now_ms = (uint32_t)millis();
    if (msg_type == DHCP_MSG_DISCOVER) {
        uint32_t yiaddr = dhcps_assign_ip(chaddr, req_ip, now_ms);
        dhcps_send_reply(pcb, xid, flags, chaddr, yiaddr, DHCP_MSG_OFFER);
    } else if (msg_type == DHCP_MSG_REQUEST) {
        if (server_id != 0 && server_id != s_dhcps_server_ip) {
            return;
        }
        uint32_t want = req_ip != 0 ? req_ip : ciaddr;
        uint32_t yiaddr = dhcps_assign_ip(chaddr, want, now_ms);
        if (want != 0 && want != yiaddr) {
            dhcps_send_reply(pcb, xid, flags, chaddr, 0, DHCP_MSG_NAK);
            return;
        }
        dhcps_send_reply(pcb, xid, flags, chaddr, yiaddr, DHCP_MSG_ACK);
        struct ipv4_addr client_ip;
        client_ip.addr = yiaddr;
        wifi_softap_set_station_info(chaddr, &client_ip);
    } else if (msg_type == DHCP_MSG_RELEASE || msg_type == DHCP_MSG_DECLINE) {
        dhcps_release_mac(chaddr);
    }
}

void dhcps_start_LWIP2(struct ip_info *info) {
    if (info != NULL && info->ip.addr != 0) {
        s_dhcps_server_ip = info->ip.addr;
        s_dhcps_netmask = info->netmask.addr != 0 ? info->netmask.addr : PORTAL_NETMASK;
    } else {
        s_dhcps_server_ip = s_desired_ap_ip;
        s_dhcps_netmask = PORTAL_NETMASK;
    }
    if (s_dhcps_pcb != NULL) {
        udp_disconnect(s_dhcps_pcb);
        udp_remove(s_dhcps_pcb);
        s_dhcps_pcb = NULL;
    }
    s_dhcps_pcb = udp_new();
    if (s_dhcps_pcb == NULL) {
        return;
    }
    ip_set_option(s_dhcps_pcb, SOF_BROADCAST);
    if (udp_bind(s_dhcps_pcb, IP_ADDR_ANY, DHCPS_SERVER_PORT) != ERR_OK) {
        udp_remove(s_dhcps_pcb);
        s_dhcps_pcb = NULL;
        return;
    }
    udp_recv(s_dhcps_pcb, on_dhcps_recv, NULL);
    netif_git[SOFTAP_IF].flags |= NETIF_FLAG_UP | NETIF_FLAG_LINK_UP;
}

void dhcps_stop(void) {
    if (s_dhcps_pcb != NULL) {
        udp_disconnect(s_dhcps_pcb);
        udp_remove(s_dhcps_pcb);
        s_dhcps_pcb = NULL;
    }
    memset(s_dhcps_leases, 0, sizeof(s_dhcps_leases));
}

static bool wifi_napt_sync(bool enable) {
#if IP_FORWARD && IP_NAPT
    if (enable) {
        if (!s_napt_inited) {
            if (ip_napt_init(GIENAH_NAPT_MAX, GIENAH_PORTMAP_MAX) != ERR_OK) {
                s_napt_active = false;
                return false;
            }
            s_napt_inited = true;
        }
        if (ip_napt_enable_no(SOFTAP_IF, 1) != ERR_OK) {
            s_napt_active = false;
            return false;
        }
        s_napt_active = true;
        return true;
    }
    if (s_napt_inited) {
        (void)ip_napt_enable_no(SOFTAP_IF, 0);
    }
    s_napt_active = false;
    return true;
#else
    (void)enable;
    return false;
#endif
}

static bool wifi_napt_is_active(void) {
    return s_napt_active;
}

static bool wifi_setup_portal_address(void);

static void wifi_ensure_sta_default_route(void) {
    struct netif *sta = &netif_git[STATION_IF];
    if ((sta->flags & NETIF_FLAG_UP) && !ip_addr_isany(&sta->ip_addr) && !ip_addr_isany(&sta->gw)) {
        if (netif_default != sta) {
            netif_set_default(sta);
        }
        uint32_t sta_sub = ip_2_ip4(&sta->ip_addr)->addr & PORTAL_NETMASK;
        uint32_t target_ip = (sta_sub == (PORTAL_PRIMARY_IP & PORTAL_NETMASK))
                                 ? PORTAL_ALT_IP
                                 : PORTAL_PRIMARY_IP;
        if (target_ip != s_desired_ap_ip) {
            s_desired_ap_ip = target_ip;
            if (wifi_get_opmode() & SOFTAP_MODE) {
                (void)wifi_setup_portal_address();
            }
        }
    }
}

void netif_status_changed(struct netif *netif) {
    (void)netif;
    wifi_ensure_sta_default_route();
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

typedef struct {
    uint8_t relay_enabled;
    uint8_t ap_active;
    uint8_t napt_active;
    uint8_t connected_stations;
    uint8_t dhcp_leases;
    uint8_t ap_ip[4];
    uint8_t dns_ip[4];
    uint8_t ap_ssid[32];
    uint8_t ap_ssid_len;
} CRelayInfo;

#define MAX_CACHED_APS 16
static CScanApItem s_scan_cache[MAX_CACHED_APS];
static size_t s_scan_cached_n = 0;
static size_t s_scan_total_n = 0;
/* Only one SDK scan can be in flight. A result (including zero APs)
 * must be consumed once before a future request may start a new scan. */
enum scan_phase { SCAN_IDLE, SCAN_PENDING, SCAN_READY, SCAN_FAILED };
static enum scan_phase s_scan_phase = SCAN_IDLE;
static uint32_t s_scan_started;

static void on_wifi_scan_done(void *arg, STATUS status) {
    if (s_scan_phase != SCAN_PENDING) {
        return;
    }
    if (status != OK) {
        s_scan_phase = SCAN_FAILED;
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
    s_scan_phase = SCAN_READY;
}

/* GienahOS owns durable credentials in its A/B Flash record. The SDK's
 * current station/AP configuration is only a hardware-side cache. Never
 * expose an association inherited from the SDK's factory/default settings
 * as a connection requested by the product. */
static bool s_station_requested = false;
static bool s_relay_enabled = true;
static bool s_ap_configured = false;
static uint8_t s_ap_ssid[32] = "ESP8266-IoT-Setup";
static uint8_t s_ap_ssid_len = 17;
static uint8_t s_ap_pass[64] = "esp82661234";
static uint8_t s_ap_pass_len = 11;

enum wifi_bridge_result {
    WIFI_BRIDGE_INVALID = -1,
    WIFI_BRIDGE_CONFIG_FAILED = -2,
    WIFI_BRIDGE_CONNECT_FAILED = -3,
    WIFI_BRIDGE_MODE_FAILED = -4,
    WIFI_BRIDGE_POLICY_FAILED = -5,
    WIFI_BRIDGE_DISCONNECT_FAILED = -6,
    WIFI_BRIDGE_IP_FAILED = -7,
};

static bool wifi_credentials_valid(
    const uint8_t *ssid, size_t ssid_len,
    const uint8_t *pass, size_t pass_len
) {
    if (ssid == NULL || ssid_len == 0 || ssid_len > 32 || pass_len > 64) {
        return false;
    }
    for (size_t i = 0; i < ssid_len; i++) {
        /* The SDK and product's persisted configuration use NUL padding. */
        if (ssid[i] == 0) {
            return false;
        }
    }
    if (pass_len == 0) {
        return true;  /* Explicitly requested open network. */
    }
    if (pass == NULL || pass_len < 8) {
        return false;
    }
    for (size_t i = 0; i < pass_len; i++) {
        uint8_t c = pass[i];
        if (pass_len == 64) {
            /* A 64-character WPA PSK is raw hexadecimal, without NUL. */
            if (!((c >= '0' && c <= '9') ||
                  (c >= 'a' && c <= 'f') ||
                  (c >= 'A' && c <= 'F'))) {
                return false;
            }
        } else if (c < 0x20 || c > 0x7e) {
            /* WPA passphrase: 8..63 printable ASCII characters. */
            return false;
        }
    }
    return true;
}

static bool wifi_change_mode(uint8_t mode) {
    return wifi_get_opmode() == mode || wifi_set_opmode_current(mode);
}

static bool wifi_disable_default_auto_connect(void) {
    /* This flag controls power-on association, not runtime reconnection.
     * NONOSSDK22x rejects its setter in NULL_MODE and SOFTAP_MODE.
     * Defer it until STA is enabled, and avoid redundant Flash writes. */
    return !(wifi_get_opmode() & STATION_MODE) ||
           wifi_station_get_auto_connect() == 0 || wifi_station_set_auto_connect(0);
}

static int32_t wifi_enable_station_without_defaults(void) {
    if (!(wifi_get_opmode() & STATION_MODE) && !wifi_change_mode(STATION_MODE)) {
        return WIFI_BRIDGE_MODE_FAILED;
    }
    if (!wifi_disable_default_auto_connect()) {
        /* Do not leave a cached/default association running if the SDK
         * refused to disable its own automatic startup credentials. */
        s_station_requested = false;
        return wifi_change_mode(NULL_MODE) ? WIFI_BRIDGE_POLICY_FAILED : WIFI_BRIDGE_MODE_FAILED;
    }
    return 0;
}

static bool wifi_reconnect_policy(bool enabled) {
    return wifi_station_get_reconnect_policy() == enabled ||
           wifi_station_set_reconnect_policy(enabled);
}

/* Call before handing control to the product, first in user_init and
 * again after SDK initialization. No saved credentials are written to
 * the SDK's default Flash configuration. */
static bool wifi_prepare_product_boot(void) {
    s_station_requested = false;
    s_ap_configured = false;
    bool auto_ok = wifi_disable_default_auto_connect();
    bool policy_ok = !(wifi_get_opmode() & STATION_MODE) || wifi_reconnect_policy(false);
    bool mode_ok = wifi_change_mode(NULL_MODE);
    return auto_ok && policy_ok && mode_ok;
}

static bool wifi_station_active(void) {
    station_status_t state = wifi_station_get_connect_status();
    return state == STATION_CONNECTING || state == STATION_GOT_IP;
}

/* Stop current/queued association without erasing credentials. A vendor
 * disconnect can report false for an idle station; only an active link
 * or connection attempt requires a successful disconnect. */
static int32_t wifi_stop_station(void) {
    if (!(wifi_get_opmode() & STATION_MODE)) {
        s_station_requested = false;
        return 0;
    }
    if (!wifi_reconnect_policy(false)) {
        return WIFI_BRIDGE_POLICY_FAILED;
    }
    bool active = wifi_station_active();
    if ((active || s_station_requested) &&
        !wifi_station_disconnect() && (active || wifi_station_active())) {
        return WIFI_BRIDGE_DISCONNECT_FAILED;
    }
    s_station_requested = false;
    return 0;
}

void gienah_sdk_wifi_status(CStationInfo *out) {
    if (out == NULL) {
        return;
    }
    memset(out, 0, sizeof(*out));
    out->rssi = -100;

    if (!s_station_requested || !(wifi_get_opmode() & STATION_MODE)) {
        return;
    }
    uint8_t st = wifi_station_get_connect_status();
    struct ip_info ipi;
    memset(&ipi, 0, sizeof(ipi));
    if (st == STATION_GOT_IP && wifi_get_ip_info(STATION_IF, &ipi) && ipi.ip.addr != 0) {
        wifi_ensure_sta_default_route();
        out->connected = 1;
        uint32_t a = ipi.ip.addr;
        out->ip[0] = (uint8_t)(a & 0xFFu);
        out->ip[1] = (uint8_t)((a >> 8) & 0xFFu);
        out->ip[2] = (uint8_t)((a >> 16) & 0xFFu);
        out->ip[3] = (uint8_t)((a >> 24) & 0xFFu);
        sint8 r = wifi_station_get_rssi();
        /* SDK uses 31 as the invalid-RSSI sentinel. Keep the default
         * unknown value instead of inventing a measured signal strength. */
        if (r >= -127 && r <= 10) {
            out->rssi = (int8_t)r;
        }
        out->channel = wifi_get_channel();

        struct station_config cfg;
        memset(&cfg, 0, sizeof(cfg));
        if (wifi_station_get_config(&cfg)) {
            /* A legal 32-byte SSID has no NUL terminator inside ssid[]. */
            size_t sl = 0;
            while (sl < sizeof(cfg.ssid) && cfg.ssid[sl] != 0) {
                sl++;
            }
            memcpy(out->ssid, cfg.ssid, sl);
            out->ssid_len = (uint8_t)sl;
        }
    }
}

static bool wifi_setup_portal_address(void) {
    /* Rust advertises the provisioning URL at 192.168.4.1 (or 192.168.5.1 if
     * upstream STA already occupies 192.168.4.0/24). Reconcile SDK state. */
    struct ip_info desired;
    memset(&desired, 0, sizeof(desired));
    desired.ip.addr = s_desired_ap_ip;
    desired.gw.addr = desired.ip.addr;
    desired.netmask.addr = PORTAL_NETMASK;

    struct ip_info actual;
    memset(&actual, 0, sizeof(actual));
    if (!wifi_get_ip_info(SOFTAP_IF, &actual)) {
        return false;
    }
    if (actual.ip.addr != desired.ip.addr || actual.gw.addr != desired.gw.addr ||
        actual.netmask.addr != desired.netmask.addr) {
        if (wifi_softap_dhcps_status() == DHCP_STARTED && !wifi_softap_dhcps_stop()) {
            return false;
        }
        if (!wifi_set_ip_info(SOFTAP_IF, &desired)) {
            return false;
        }
    }
    if (wifi_softap_dhcps_status() != DHCP_STARTED && !wifi_softap_dhcps_start()) {
        return false;
    }
    return wifi_get_ip_info(SOFTAP_IF, &actual) &&
           actual.ip.addr == desired.ip.addr && actual.gw.addr == desired.gw.addr &&
           actual.netmask.addr == desired.netmask.addr;
}

/* A failed AP configuration must not leave a default/open SDK hotspot.
 * Keep the station interface available for a later product retry. */
static int32_t wifi_abort_portal(int32_t reason) {
    s_ap_configured = false;
    (void)wifi_napt_sync(false);
    if (!wifi_change_mode(STATION_MODE)) {
        return WIFI_BRIDGE_MODE_FAILED;
    }
    return reason;
}

static int32_t wifi_apply_softap_current(void) {
    if (!wifi_change_mode(STATIONAP_MODE)) {
        return WIFI_BRIDGE_MODE_FAILED;
    }
    struct softap_config ap;
    memset(&ap, 0, sizeof(ap));
    memcpy(ap.ssid, s_ap_ssid, s_ap_ssid_len);
    ap.ssid_len = s_ap_ssid_len;
    uint8_t ch = wifi_get_channel();
    ap.channel = (ch >= 1 && ch <= 13) ? ch : 6;
    ap.max_connection = 4;
    ap.beacon_interval = 100;
    if (s_ap_pass_len > 0) {
        memcpy(ap.password, s_ap_pass, s_ap_pass_len);
        ap.authmode = AUTH_WPA2_PSK;
    } else {
        ap.authmode = AUTH_OPEN;
    }
    if (!wifi_softap_set_config_current(&ap)) {
        return wifi_abort_portal(WIFI_BRIDGE_CONFIG_FAILED);
    }
    if (!wifi_setup_portal_address()) {
        return wifi_abort_portal(WIFI_BRIDGE_IP_FAILED);
    }
    (void)wifi_napt_sync(s_relay_enabled);
    s_ap_configured = true;
    return 0;
}

int32_t gienah_sdk_wifi_connect(
    const uint8_t *ssid_ptr,
    size_t ssid_len,
    const uint8_t *pass_ptr,
    size_t pass_len
) {
    if (!wifi_credentials_valid(ssid_ptr, ssid_len, pass_ptr, pass_len)) {
        return WIFI_BRIDGE_INVALID;
    }
    int32_t enabled = wifi_enable_station_without_defaults();
    if (enabled != 0) {
        return enabled;
    }
    /* When AP relay is enabled, keep SoftAP + DHCP + lwIP2 NAPT active in
     * STATIONAP_MODE while connecting STA; otherwise drop back to STATION_MODE. */
    if (s_relay_enabled) {
        if (!s_ap_configured || wifi_get_opmode() != STATIONAP_MODE) {
            int32_t ap_rc = wifi_apply_softap_current();
            if (ap_rc != 0) {
                return ap_rc;
            }
        } else {
            (void)wifi_napt_sync(true);
        }
    } else {
        s_ap_configured = false;
        (void)wifi_napt_sync(false);
        if (!wifi_change_mode(STATION_MODE)) {
            return WIFI_BRIDGE_MODE_FAILED;
        }
    }
    int32_t stopped = wifi_stop_station();
    if (stopped != 0) {
        return stopped;
    }

    struct station_config cfg;
    memset(&cfg, 0, sizeof(cfg));
    memcpy(cfg.ssid, ssid_ptr, ssid_len);
    if (pass_len > 0) {
        memcpy(cfg.password, pass_ptr, pass_len);
    }
    cfg.bssid_set = 0;
    cfg.threshold.rssi = -127;
    cfg.threshold.authmode = pass_len == 0 ? AUTH_OPEN : AUTH_WPA_PSK;

    if (!wifi_station_set_config_current(&cfg)) {
        return WIFI_BRIDGE_CONFIG_FAILED;
    }
    /* The product uses DHCP. A prior SDK static-IP configuration must
     * not accidentally become the requested station's address. */
    if (wifi_station_dhcpc_status() != DHCP_STARTED && !wifi_station_dhcpc_start()) {
        return WIFI_BRIDGE_IP_FAILED;
    }
    if (!wifi_reconnect_policy(true)) {
        return WIFI_BRIDGE_POLICY_FAILED;
    }
    if (!wifi_station_connect()) {
        /* Failed requests must not leave autonomous reconnect enabled. */
        (void)wifi_reconnect_policy(false);
        return WIFI_BRIDGE_CONNECT_FAILED;
    }
    s_station_requested = true;
    /* Nonblocking API: true means association was accepted by the SDK.
     * Only wifi_status may later report STATION_GOT_IP. */
    return 0;
}

int32_t gienah_sdk_wifi_start_ap(
    const uint8_t *ssid_ptr,
    size_t ssid_len,
    const uint8_t *pass_ptr,
    size_t pass_len
) {
    if (!wifi_credentials_valid(ssid_ptr, ssid_len, pass_ptr, pass_len)) {
        return WIFI_BRIDGE_INVALID;
    }
    int32_t enabled = wifi_enable_station_without_defaults();
    if (enabled != 0) {
        return enabled;
    }
    /* Quiesce STA before enabling the recovery/setup portal so background
     * retries cannot hop channels while the user provisions Wi-Fi. */
    int32_t stopped = wifi_stop_station();
    if (stopped != 0) {
        return wifi_abort_portal(stopped);
    }
    memset(s_ap_ssid, 0, sizeof(s_ap_ssid));
    memcpy(s_ap_ssid, ssid_ptr, ssid_len);
    s_ap_ssid_len = (uint8_t)ssid_len;
    memset(s_ap_pass, 0, sizeof(s_ap_pass));
    if (pass_len > 0) {
        memcpy(s_ap_pass, pass_ptr, pass_len);
    }
    s_ap_pass_len = (uint8_t)pass_len;
    return wifi_apply_softap_current();
}

int32_t gienah_sdk_wifi_set_relay(uint8_t enabled) {
    s_relay_enabled = enabled != 0;
    if (s_relay_enabled) {
        int32_t sta_ok = wifi_enable_station_without_defaults();
        if (sta_ok != 0) {
            return sta_ok;
        }
        return wifi_apply_softap_current();
    }
    s_ap_configured = false;
    (void)wifi_napt_sync(false);
    if ((wifi_get_opmode() & SOFTAP_MODE) && !wifi_change_mode(STATION_MODE)) {
        return WIFI_BRIDGE_MODE_FAILED;
    }
    return 0;
}

int32_t gienah_sdk_wifi_set_relay_ap(
    const uint8_t *ssid_ptr,
    size_t ssid_len,
    const uint8_t *pass_ptr,
    size_t pass_len
) {
    if (!wifi_credentials_valid(ssid_ptr, ssid_len, pass_ptr, pass_len)) {
        return WIFI_BRIDGE_INVALID;
    }
    memset(s_ap_ssid, 0, sizeof(s_ap_ssid));
    memcpy(s_ap_ssid, ssid_ptr, ssid_len);
    s_ap_ssid_len = (uint8_t)ssid_len;
    memset(s_ap_pass, 0, sizeof(s_ap_pass));
    if (pass_len > 0) {
        memcpy(s_ap_pass, pass_ptr, pass_len);
    }
    s_ap_pass_len = (uint8_t)pass_len;
    s_relay_enabled = true;
    int32_t sta_ok = wifi_enable_station_without_defaults();
    if (sta_ok != 0) {
        return sta_ok;
    }
    return wifi_apply_softap_current();
}

void gienah_sdk_wifi_relay_status(CRelayInfo *out) {
    if (out == NULL) {
        return;
    }
    memset(out, 0, sizeof(*out));
    out->relay_enabled = s_relay_enabled ? 1 : 0;
    uint8_t op = wifi_get_opmode();
    if (s_ap_configured && (op & SOFTAP_MODE)) {
        struct ip_info ap_ip;
        memset(&ap_ip, 0, sizeof(ap_ip));
        if (wifi_get_ip_info(SOFTAP_IF, &ap_ip) && ap_ip.ip.addr != 0) {
            out->ap_active = 1;
            uint32_t a = ap_ip.ip.addr;
            out->ap_ip[0] = (uint8_t)(a & 0xFFu);
            out->ap_ip[1] = (uint8_t)((a >> 8) & 0xFFu);
            out->ap_ip[2] = (uint8_t)((a >> 16) & 0xFFu);
            out->ap_ip[3] = (uint8_t)((a >> 24) & 0xFFu);
        }
        out->connected_stations = wifi_softap_get_station_num();
        out->dhcp_leases = wifi_dhcps_lease_count();
    }
    out->napt_active = (out->ap_active && wifi_napt_is_active()) ? 1 : 0;
    uint32_t d1 = 0;
    wifi_resolve_ap_dns(&d1, NULL);
    out->dns_ip[0] = (uint8_t)(d1 & 0xFFu);
    out->dns_ip[1] = (uint8_t)((d1 >> 8) & 0xFFu);
    out->dns_ip[2] = (uint8_t)((d1 >> 16) & 0xFFu);
    out->dns_ip[3] = (uint8_t)((d1 >> 24) & 0xFFu);
    memcpy(out->ap_ssid, s_ap_ssid, s_ap_ssid_len);
    out->ap_ssid_len = s_ap_ssid_len;
}

int32_t gienah_sdk_wifi_disconnect(void) {
    if (!wifi_disable_default_auto_connect()) {
        return WIFI_BRIDGE_POLICY_FAILED;
    }
    return wifi_stop_station();
}

int32_t gienah_sdk_wifi_clear(void) {
    /* Current configuration requires STA mode. An existing, product-owned
     * STA+AP portal stays active while credentials are cleared. */
    int32_t enabled = wifi_enable_station_without_defaults();
    if (enabled != 0) {
        return enabled;
    }
    int32_t stopped = wifi_stop_station();
    if (stopped != 0) {
        return stopped;
    }
    struct station_config cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.threshold.rssi = -127;
    return wifi_station_set_config_current(&cfg) ? 0 : WIFI_BRIDGE_CONFIG_FAILED;
}

int32_t gienah_sdk_scan_item(size_t index, CScanApItem *out) {
    if (index >= s_scan_cached_n || out == NULL) return -1;
    *out = s_scan_cache[index];
    return 0;
}

size_t gienah_sdk_wifi_scan(size_t max_items, size_t *out_total) {
    const uint32_t now = (uint32_t)millis();
    /* Don't return a stale result after the requester's deadline. The SDK
     * cannot cancel a callback, so never overlap it with another request. */
    if (s_scan_phase != SCAN_PENDING && now - s_scan_started >= 15000U) {
        s_scan_phase = SCAN_IDLE;
    }
    if (s_scan_phase == SCAN_IDLE) {
        s_scan_started = now;
        s_scan_phase = SCAN_PENDING;
        if (!(wifi_get_opmode() & STATION_MODE) || !wifi_station_scan(NULL, on_wifi_scan_done)) {
            s_scan_phase = SCAN_FAILED;
        }
    }
    if (s_scan_phase == SCAN_PENDING) {
        return (size_t)-1;
    }
    if (s_scan_phase == SCAN_FAILED) {
        s_scan_phase = SCAN_IDLE;
        return (size_t)-2;
    }
    s_scan_phase = SCAN_IDLE;
    size_t n = s_scan_cached_n < max_items ? s_scan_cached_n : max_items;
    if (out_total != NULL) {
        *out_total = s_scan_total_n;
    }
    return n;
}

/* ============================================================================
 * 5. Bounded raw lwIP TCP multiplexer
 * ============================================================================ */

#define MAX_SOCKETS 4
#define MAX_INBOUND_SOCKETS 1
#define SOCK_TX_INFLIGHT_CAP 768u
#define SOCK_ACCEPT_TIMEOUT_US 5000000u
#define SOCK_CLOSE_TIMEOUT_US 5000000u

/* Keep the negative return values in sync with the Rust NetStack adapter. */
#define SOCK_INVALID    (-1)
#define SOCK_CLOSED     (-2)
#define SOCK_BUSY       (-3)
#define SOCK_PROTOCOL   (-4)

typedef struct {
    struct tcp_pcb *pcb;
    struct pbuf *rx;
    uint32_t since_us;
    uint16_t rx_offset;
    uint16_t tx_inflight;
    uint8_t in_use;
    uint8_t connected;
    uint8_t inbound;
    uint8_t unaccepted;
    uint8_t peer_fin;
    uint8_t closing;
} LwipSockSlot;

static LwipSockSlot s_socks[MAX_SOCKETS];
static struct tcp_pcb *s_listen_pcb = NULL;
static uint16_t s_listen_port = 0;

static void bind_pcb_callbacks(LwipSockSlot *s, struct tcp_pcb *pcb);

/*
 * When on_tcp_recv returns ERR_OK, this slot owns one pbuf chain.
 * The TCP receive window is credited when Rust consumes data or when the
 * application explicitly discards the chain during close.
 */
static void sock_release_rx(LwipSockSlot *s, bool credit) {
    if (s->rx != NULL) {
        uint16_t unread = (uint16_t)(s->rx->tot_len - s->rx_offset);
        pbuf_free(s->rx);
        s->rx = NULL;
        s->rx_offset = 0;
        if (credit && s->pcb != NULL && unread != 0) {
            tcp_recved(s->pcb, unread);
        }
    }
}

static void sock_reset_slot(LwipSockSlot *s) {
    sock_release_rx(s, false);
    memset(s, 0, sizeof(*s));
}

/* Disarm the raw callbacks before releasing the slot. A successful close can
 * free the PCB immediately, so touching it afterwards is invalid. */
static void sock_detach_callbacks(struct tcp_pcb *pcb) {
    tcp_arg(pcb, NULL);
    tcp_recv(pcb, NULL);
    tcp_sent(pcb, NULL);
    tcp_err(pcb, NULL);
    tcp_poll(pcb, NULL, 0);
}

/* Return ERR_ABRT to a raw callback only if tcp_abort actually ran. */
static err_t sock_abort(LwipSockSlot *s) {
    struct tcp_pcb *pcb = s->pcb;
    if (pcb != NULL) {
        sock_detach_callbacks(pcb);
        tcp_abort(pcb);
    }
    sock_reset_slot(s);
    return pcb != NULL ? ERR_ABRT : ERR_OK;
}

static err_t sock_try_close(LwipSockSlot *s) {
    if (s->pcb == NULL) {
        sock_reset_slot(s);
        return ERR_OK;
    }

    /* Keep the accepted bytes alive until acknowledged. This also bounds the
     * lifetime of a peer that stops reading or fails to acknowledge our data. */
    if ((uint32_t)(system_get_time() - s->since_us) >= SOCK_CLOSE_TIMEOUT_US) {
        return sock_abort(s);
    }
    if (s->tx_inflight != 0) {
        return ERR_OK;
    }

    struct tcp_pcb *pcb = s->pcb;
    sock_detach_callbacks(pcb);
    err_t err = tcp_close(pcb);
    if (err == ERR_OK) {
        sock_reset_slot(s);
        return ERR_OK;
    }
    if (err == ERR_MEM) {
        /* FIN needs memory too. Retry from tcp_poll rather than aborting a
         * completed HTTP response because the heap was briefly busy. */
        bind_pcb_callbacks(s, pcb);
        return ERR_OK;
    }
    return sock_abort(s);
}

static err_t on_tcp_sent(void *arg, struct tcp_pcb *tpcb, u16_t len) {
    LwipSockSlot *s = (LwipSockSlot *)arg;
    if (s == NULL || !s->in_use || s->pcb != tpcb) {
        return ERR_OK;
    }
    s->tx_inflight -= len > s->tx_inflight ? s->tx_inflight : len;
    return s->closing ? sock_try_close(s) : ERR_OK;
}

static err_t on_tcp_recv(void *arg, struct tcp_pcb *tpcb, struct pbuf *p, err_t err) {
    LwipSockSlot *s = (LwipSockSlot *)arg;
    if (s == NULL || !s->in_use || s->pcb != tpcb) {
        if (p != NULL) {
            uint16_t len = p->tot_len;
            pbuf_free(p);
            tcp_recved(tpcb, len);
        }
        return ERR_OK;
    }
    if (p == NULL) {
        /* FIN closes the peer's transmit half. Inbound HTTP may still send its
         * response; outbound MQTT/OTA report EOF after pending RX is drained. */
        s->peer_fin = 1;
        return ERR_OK;
    }
    if (s->closing) {
        uint16_t len = p->tot_len;
        pbuf_free(p);
        tcp_recved(tpcb, len);
        return ERR_OK;
    }
    if (err != ERR_OK || s->rx != NULL) {
        /* lwIP retains ownership for ERR_MEM and retries refused_data. Do not
         * claim or free any part of the chain, even if it exceeds a socket's
         * usual buffer size. Withhold the receive window credit. */
        return ERR_MEM;
    }
    s->rx = p;
    s->rx_offset = 0;
    return ERR_OK;
}

static void on_tcp_err(void *arg, err_t err) {
    (void)err;
    LwipSockSlot *s = (LwipSockSlot *)arg;
    if (s != NULL && s->in_use) {
        /* lwIP already freed the PCB. The application-owned RX is independent. */
        s->pcb = NULL;
        s->connected = 0;
        s->peer_fin = 1;
        s->tx_inflight = 0;
        sock_release_rx(s, false);
        if (s->closing || s->unaccepted) {
            sock_reset_slot(s);
        }
        /* Otherwise retain a tombstone: Rust still owns the old socket ID and
         * must call close before a new connection may reuse this slot. */
    }
}

static err_t on_tcp_poll(void *arg, struct tcp_pcb *tpcb) {
    LwipSockSlot *s = (LwipSockSlot *)arg;
    if (s == NULL || !s->in_use || s->pcb != tpcb) {
        return ERR_OK;
    }
    if (s->closing) {
        return sock_try_close(s);
    }
    if (s->unaccepted &&
        (uint32_t)(system_get_time() - s->since_us) >= SOCK_ACCEPT_TIMEOUT_US) {
        return sock_abort(s);
    }
    return ERR_OK;
}

static void bind_pcb_callbacks(LwipSockSlot *s, struct tcp_pcb *pcb) {
    tcp_arg(pcb, s);
    tcp_recv(pcb, on_tcp_recv);
    tcp_sent(pcb, on_tcp_sent);
    tcp_err(pcb, on_tcp_err);
    tcp_poll(pcb, on_tcp_poll, 1);
}

static int alloc_sock_slot(bool inbound) {
    if (inbound) {
        unsigned count = 0;
        for (int i = 0; i < MAX_SOCKETS; i++) {
            if (s_socks[i].in_use && s_socks[i].inbound) {
                count++;
            }
        }
        if (count >= MAX_INBOUND_SOCKETS) {
            return -1;
        }
    }
    for (int i = 0; i < MAX_SOCKETS; i++) {
        if (!s_socks[i].in_use) {
            sock_reset_slot(&s_socks[i]);
            s_socks[i].in_use = 1;
            s_socks[i].inbound = inbound ? 1 : 0;
            s_socks[i].since_us = system_get_time();
            return i;
        }
    }
    return -1;
}

static err_t on_tcp_accept(void *arg, struct tcp_pcb *newpcb, err_t err) {
    (void)arg;
    if (newpcb == NULL) {
        return ERR_VAL;
    }
    int idx = err == ERR_OK ? alloc_sock_slot(true) : -1;
    if (idx < 0) {
        tcp_abort(newpcb);
        return ERR_ABRT;
    }
    LwipSockSlot *s = &s_socks[idx];
    s->pcb = newpcb;
    s->connected = 1;
    s->unaccepted = 1;
    tcp_backlog_delayed(newpcb);
    tcp_nagle_disable(newpcb);
    bind_pcb_callbacks(s, newpcb);
    return ERR_OK;
}

int32_t gienah_sdk_tcp_listen(uint16_t port) {
    if (port == 0) {
        return SOCK_INVALID;
    }
    if (s_listen_pcb != NULL && s_listen_port == port) {
        return 0;
    }
    if (s_listen_pcb != NULL) {
        if (tcp_close(s_listen_pcb) != ERR_OK) {
            return SOCK_BUSY;
        }
        s_listen_pcb = NULL;
        s_listen_port = 0;
    }
    struct tcp_pcb *pcb = tcp_new();
    if (pcb == NULL) {
        return SOCK_BUSY;
    }
    ip_set_option(pcb, SOF_REUSEADDR);
    if (tcp_bind(pcb, IP_ADDR_ANY, port) != ERR_OK) {
        tcp_abort(pcb);
        return SOCK_PROTOCOL;
    }
    struct tcp_pcb *lpcb = tcp_listen_with_backlog(pcb, MAX_INBOUND_SOCKETS);
    if (lpcb == NULL) {
        tcp_abort(pcb);
        return SOCK_BUSY;
    }
    tcp_accept(lpcb, on_tcp_accept);
    s_listen_pcb = lpcb;
    s_listen_port = port;
    return 0;
}

int32_t gienah_sdk_tcp_accept(void) {
    for (int i = 0; i < MAX_SOCKETS; i++) {
        LwipSockSlot *s = &s_socks[i];
        if (s->in_use && s->unaccepted && !s->closing && s->pcb != NULL) {
            s->unaccepted = 0;
            tcp_backlog_accepted(s->pcb);
            return i;
        }
    }
    return -1;
}

static err_t on_tcp_connected(void *arg, struct tcp_pcb *tpcb, err_t err) {
    LwipSockSlot *s = (LwipSockSlot *)arg;
    if (s != NULL && s->in_use && s->pcb == tpcb) {
        if (err == ERR_OK) {
            s->connected = 1;
            tcp_nagle_disable(tpcb);
        }
    }
    return ERR_OK;
}

int32_t gienah_sdk_tcp_connect(const uint8_t *ip4, uint16_t port) {
    if (ip4 == NULL || port == 0) {
        return SOCK_INVALID;
    }
    int idx = alloc_sock_slot(false);
    if (idx < 0) {
        return SOCK_BUSY;
    }
    LwipSockSlot *s = &s_socks[idx];
    struct tcp_pcb *pcb = tcp_new();
    if (pcb == NULL) {
        sock_reset_slot(s);
        return SOCK_BUSY;
    }
    s->pcb = pcb;
    bind_pcb_callbacks(s, pcb);
    ip_addr_t dst;
    IP4_ADDR(&dst, ip4[0], ip4[1], ip4[2], ip4[3]);
    err_t err = tcp_connect(pcb, &dst, port, on_tcp_connected);
    if (err != ERR_OK) {
        sock_abort(s);
        return err == ERR_MEM ? SOCK_BUSY : SOCK_PROTOCOL;
    }
    return idx;
}

/* Preserve the slot tombstone on failure until its Rust owner releases it.
 * Zero means the PCB still has a pending handshake; a negative result means
 * the caller should abandon the attempt now. */
int32_t gienah_sdk_tcp_connection_status(uint8_t sock) {
    if (sock >= MAX_SOCKETS) {
        return SOCK_INVALID;
    }
    LwipSockSlot *s = &s_socks[sock];
    if (!s->in_use || s->closing || s->pcb == NULL ||
        (s->peer_fin && !s->inbound && s->rx == NULL)) {
        return SOCK_CLOSED;
    }
    return s->connected ? 1 : 0;
}

int32_t gienah_sdk_tcp_is_connected(uint8_t sock) {
    return gienah_sdk_tcp_connection_status(sock) == 1;
}

int32_t gienah_sdk_tcp_send(uint8_t sock, const uint8_t *data, size_t len) {
    if (sock >= MAX_SOCKETS || data == NULL) {
        return SOCK_INVALID;
    }
    LwipSockSlot *s = &s_socks[sock];
    if (!s->in_use || s->closing || s->pcb == NULL || (!s->inbound && s->peer_fin)) {
        return SOCK_CLOSED;
    }
    if (len == 0) {
        return 0;
    }
    if (!s->connected) {
        return SOCK_BUSY;
    }

    /* No second transmit copy or lazy 6.5 KiB allocation in the SDK heap.
     * lwIP owns at most the configured number of acknowledged-pending bytes
     * per socket, and returns ERR_MEM when its own segment pool is exhausted. */
    uint16_t room = SOCK_TX_INFLIGHT_CAP - s->tx_inflight;
    uint16_t sndbuf = tcp_sndbuf(s->pcb);
    if (room > sndbuf) {
        room = sndbuf;
    }
    if (room == 0) {
        return SOCK_BUSY;
    }
    uint16_t take = len < room ? (uint16_t)len : room;
    err_t err = tcp_write(s->pcb, data, take, TCP_WRITE_FLAG_COPY);
    if (err == ERR_MEM || err == ERR_BUF) {
        return SOCK_BUSY;
    }
    if (err != ERR_OK) {
        return SOCK_PROTOCOL;
    }
    s->tx_inflight += take;
    /* Once tcp_write succeeds lwIP owns the bytes, even if the immediate
     * output call cannot send. Returning them as accepted prevents retries
     * from duplicating data. The TCP timers retry queued segments. */
    tcp_output(s->pcb);
    return (int32_t)take;
}

int32_t gienah_sdk_tcp_recv(uint8_t sock, uint8_t *buf, size_t max_len) {
    if (sock >= MAX_SOCKETS || buf == NULL) {
        return SOCK_INVALID;
    }
    LwipSockSlot *s = &s_socks[sock];
    if (!s->in_use || s->closing || s->pcb == NULL) {
        return SOCK_CLOSED;
    }
    if (s->rx == NULL || max_len == 0) {
        return 0;
    }
    uint16_t room = (uint16_t)(s->rx->tot_len - s->rx_offset);
    uint16_t take = max_len < room ? (uint16_t)max_len : room;
    uint16_t copied = pbuf_copy_partial(s->rx, buf, take, s->rx_offset);
    if (copied != take) {
        return SOCK_PROTOCOL;
    }
    s->rx_offset += copied;
    if (s->rx_offset == s->rx->tot_len) {
        sock_release_rx(s, false);
    }
    if (copied != 0) {
        tcp_recved(s->pcb, copied);
    }
    return (int32_t)copied;
}

int32_t gienah_sdk_tcp_close(uint8_t sock) {
    if (sock >= MAX_SOCKETS) {
        return SOCK_INVALID;
    }
    LwipSockSlot *s = &s_socks[sock];
    if (!s->in_use || s->closing) {
        return 0;
    }
    s->closing = 1;
    s->unaccepted = 0;
    s->since_us = system_get_time();
    sock_release_rx(s, true);
    sock_try_close(s);
    return 0;
}

/* A failed MQTT session cannot use a graceful close waiting for ACKs that
 * may never arrive. Abort the raw PCB and release its pbuf and slot at once.
 * This function is called by the socket owner, outside lwIP callbacks. */
int32_t gienah_sdk_tcp_abort(uint8_t sock) {
    if (sock >= MAX_SOCKETS) {
        return SOCK_INVALID;
    }
    LwipSockSlot *s = &s_socks[sock];
    if (s->in_use) {
        sock_abort(s);
    }
    return 0;
}

/* ============================================================================
 * 6. Flash, Hardware RNG, Reset Reason, RTC OTA Handoff & 10 ms OS Timer
 * ============================================================================ */

int32_t gienah_sdk_flash_read(uint32_t addr, uint32_t *dst, uint32_t size) {
    system_soft_wdt_feed();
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

int32_t gienah_sdk_rtc_write(const uint32_t *words32, size_t count) {
    if (count != 32 || words32 == NULL) return -1;
    uint32_t invalid = 0;
    if (!system_rtc_mem_write(64, &invalid, 4)) return -1;
    if (!system_rtc_mem_write(65, (void *)(words32 + 1), 124)) return -1;
    return system_rtc_mem_write(64, (void *)words32, 4) ? 0 : -1;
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
    if (!wifi_prepare_product_boot()) {
        os_printf("[WiFi] SDK defaults could not be fully quiesced; product will reconfigure\n");
    }
    gienah_rust_init();

    os_timer_disarm(&s_gienah_tick_timer);
    os_timer_setfn(&s_gienah_tick_timer, (os_timer_func_t *)on_gienah_timer_tick, NULL);
    os_timer_arm(&s_gienah_tick_timer, 10, 1);
}

void user_init(void) {
    system_update_cpu_freq(160);
    uart_div_modify(0, UART_CLK_FREQ / 115200u);
    os_install_putc1((void *)0);
    system_set_os_print(0);

    memset(s_socks, 0, sizeof(s_socks));
    (void)wifi_prepare_product_boot();
    system_init_done_cb(on_sdk_init_done);
}
