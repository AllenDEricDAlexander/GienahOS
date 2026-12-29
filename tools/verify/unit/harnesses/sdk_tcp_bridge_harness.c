/*
 * Minimal raw lwIP callback harness. The production socket section is included
 * unmodified by test_sdk_tcp_bridge.py. The stub models ownership, send-window
 * credit and the raw callback return contract; it does not emulate TCP itself.
 */
#include <assert.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef int err_t;
typedef uint16_t u16_t;
typedef uint32_t ip_addr_t;
#define ERR_OK 0
#define ERR_MEM -1
#define ERR_BUF -2
#define ERR_VAL -3
#define ERR_ABRT -4
#define ERR_RST -5
#define TCP_WRITE_FLAG_COPY 1
#define SOF_REUSEADDR 1
#define IP_ADDR_ANY NULL
#define IP4_ADDR(out,a,b,c,d) (*(out) = ((uint32_t)(a)<<24) | ((uint32_t)(b)<<16) | ((uint32_t)(c)<<8) | (uint32_t)(d))

struct pbuf {
    struct pbuf *next;
    uint8_t *payload;
    uint16_t len;
    uint16_t tot_len;
};
struct tcp_pcb;
typedef err_t (*recv_cb)(void *, struct tcp_pcb *, struct pbuf *, err_t);
typedef err_t (*sent_cb)(void *, struct tcp_pcb *, u16_t);
typedef void (*err_cb)(void *, err_t);
typedef err_t (*poll_cb)(void *, struct tcp_pcb *);
typedef err_t (*accept_cb)(void *, struct tcp_pcb *, err_t);
typedef err_t (*connect_cb)(void *, struct tcp_pcb *, err_t);

struct tcp_pcb {
    bool alive;
    void *arg;
    recv_cb recv;
    sent_cb sent;
    err_cb errfn;
    poll_cb poll;
    accept_cb accept;
    uint16_t sndbuf;
    uint32_t credit;
    size_t tx_len;
    uint8_t tx[4096];
};
static struct tcp_pcb pcbs[32];
static unsigned pcb_count, abort_count, close_count;
static unsigned pbuf_live;
static uint32_t fake_time;
static bool write_mem, output_mem, close_mem, defer_connect;

static uint32_t system_get_time(void) { return fake_time; }

static struct tcp_pcb *tcp_new(void) {
    assert(pcb_count < sizeof(pcbs) / sizeof(pcbs[0]));
    struct tcp_pcb *pcb = &pcbs[pcb_count++];
    memset(pcb, 0, sizeof(*pcb));
    pcb->alive = true;
    pcb->sndbuf = 2048;
    return pcb;
}
static void tcp_arg(struct tcp_pcb *pcb, void *arg) { assert(pcb->alive); pcb->arg = arg; }
static void tcp_recv(struct tcp_pcb *pcb, recv_cb cb) { assert(pcb->alive); pcb->recv = cb; }
static void tcp_sent(struct tcp_pcb *pcb, sent_cb cb) { assert(pcb->alive); pcb->sent = cb; }
static void tcp_err(struct tcp_pcb *pcb, err_cb cb) { assert(pcb->alive); pcb->errfn = cb; }
static void tcp_poll(struct tcp_pcb *pcb, poll_cb cb, unsigned interval) { (void)interval; assert(pcb->alive); pcb->poll = cb; }
static void tcp_accept(struct tcp_pcb *pcb, accept_cb cb) { assert(pcb->alive); pcb->accept = cb; }
static void tcp_nagle_disable(struct tcp_pcb *pcb) { assert(pcb->alive); }
static void tcp_backlog_delayed(struct tcp_pcb *pcb) { assert(pcb->alive); }
static void tcp_backlog_accepted(struct tcp_pcb *pcb) { assert(pcb->alive); }
static void ip_set_option(struct tcp_pcb *pcb, unsigned option) { (void)option; assert(pcb->alive); }

static err_t tcp_bind(struct tcp_pcb *pcb, const ip_addr_t *ip, uint16_t port) {
    (void)ip;
    assert(pcb->alive && port);
    return ERR_OK;
}
static struct tcp_pcb *tcp_listen_with_backlog(struct tcp_pcb *pcb, unsigned backlog) {
    assert(pcb->alive && backlog > 0);
    return pcb;
}
static err_t tcp_connect(struct tcp_pcb *pcb, const ip_addr_t *ip, uint16_t port, connect_cb cb) {
    assert(pcb->alive && ip && port && cb);
    return defer_connect ? ERR_OK : cb(pcb->arg, pcb, ERR_OK);
}
static err_t tcp_close(struct tcp_pcb *pcb) {
    assert(pcb->alive);
    if (close_mem) {
        close_mem = false;
        return ERR_MEM;
    }
    pcb->alive = false;
    close_count++;
    return ERR_OK;
}
static void tcp_abort(struct tcp_pcb *pcb) {
    assert(pcb->alive);
    void *arg = pcb->arg;
    err_cb fn = pcb->errfn;
    pcb->alive = false;
    abort_count++;
    if (fn) fn(arg, ERR_ABRT);
}
static uint16_t tcp_sndbuf(struct tcp_pcb *pcb) { assert(pcb->alive); return pcb->sndbuf; }
static err_t tcp_write(struct tcp_pcb *pcb, const void *data, uint16_t len, unsigned flags) {
    assert(pcb->alive && flags == TCP_WRITE_FLAG_COPY);
    if (write_mem) {
        write_mem = false;
        return ERR_MEM;
    }
    assert(len <= pcb->sndbuf && pcb->tx_len + len <= sizeof(pcb->tx));
    memcpy(pcb->tx + pcb->tx_len, data, len);
    pcb->tx_len += len;
    pcb->sndbuf -= len;
    return ERR_OK;
}
static err_t tcp_output(struct tcp_pcb *pcb) {
    assert(pcb->alive);
    return output_mem ? ERR_MEM : ERR_OK;
}
static void tcp_recved(struct tcp_pcb *pcb, uint16_t len) {
    assert(pcb->alive);
    pcb->credit += len;
}
static uint16_t pbuf_copy_partial(const struct pbuf *p, void *out, uint16_t len, uint16_t off) {
    uint16_t got = 0;
    uint8_t *dst = out;
    while (p && off >= p->len) {
        off -= p->len;
        p = p->next;
    }
    while (p && got < len) {
        uint16_t n = p->len - off;
        if (n > len - got) n = len - got;
        memcpy(dst + got, p->payload + off, n);
        got += n;
        off = 0;
        p = p->next;
    }
    return got;
}
static unsigned pbuf_free(struct pbuf *p) {
    unsigned freed = 0;
    while (p) {
        struct pbuf *next = p->next;
        free(p->payload);
        free(p);
        p = next;
        assert(pbuf_live > 0);
        pbuf_live--;
        freed++;
    }
    return freed;
}

#include "sdk_socket_section.inc"

static struct pbuf *chain(const uint8_t *data, unsigned len, unsigned part) {
    struct pbuf *head = NULL;
    struct pbuf **tail = &head;
    unsigned offset = 0;
    while (offset < len) {
        unsigned n = len - offset < part ? len - offset : part;
        struct pbuf *p = calloc(1, sizeof(*p));
        assert(p);
        p->payload = malloc(n);
        assert(p->payload);
        memcpy(p->payload, data + offset, n);
        p->len = (uint16_t)n;
        p->tot_len = (uint16_t)(len - offset);
        *tail = p;
        tail = &p->next;
        offset += n;
        pbuf_live++;
    }
    return head;
}

static err_t acknowledge(struct tcp_pcb *pcb, uint16_t len) {
    assert(pcb->alive && pcb->sent != NULL);
    pcb->sndbuf += len;
    return pcb->sent(pcb->arg, pcb, len);
}

static struct tcp_pcb *incoming(void) {
    struct tcp_pcb *pcb = tcp_new();
    assert(s_listen_pcb->accept(s_listen_pcb->arg, pcb, ERR_OK) == ERR_OK);
    return pcb;
}

int main(void) {
    static uint8_t input[1800], output[1800];
    for (unsigned i = 0; i < sizeof(input); i++) input[i] = (uint8_t)(31u * i + 7u);

    assert(gienah_sdk_tcp_listen(80) == 0);
    struct tcp_pcb *http = incoming();
    int h = gienah_sdk_tcp_accept();
    assert(h >= 0 && gienah_sdk_tcp_accept() == -1);
    struct tcp_pcb *extra = tcp_new();
    assert(s_listen_pcb->accept(NULL, extra, ERR_OK) == ERR_ABRT && !extra->alive);
    uint8_t ip[] = { 192, 168, 1, 10 };
    int mqtt = gienah_sdk_tcp_connect(ip, 1883);
    int ota = gienah_sdk_tcp_connect(ip, 8080);
    assert(mqtt >= 0 && ota >= 0 && mqtt != ota && mqtt != h && ota != h);

    // Oversized and chained pbufs are retained, not truncated. A second
    // callback is refused intact while the first chain is still owned.
    struct pbuf *a = chain(input, 1500, 431);
    struct pbuf *b = chain(input + 1500, 300, 171);
    assert(http->recv(http->arg, http, a, ERR_OK) == ERR_OK);
    unsigned before = pbuf_live;
    assert(http->recv(http->arg, http, b, ERR_OK) == ERR_MEM);
    assert(pbuf_live == before && http->credit == 0);
    unsigned received = 0;
    while (received < 1500) {
        int n = gienah_sdk_tcp_recv((uint8_t)h, output + received, 113);
        assert(n > 0 && n <= 113);
        received += (unsigned)n;
        assert(http->credit == received);
    }
    assert(pbuf_live == 2 && http->recv(http->arg, http, b, ERR_OK) == ERR_OK);
    while (received < sizeof(output)) {
        int n = gienah_sdk_tcp_recv((uint8_t)h, output + received, 67);
        assert(n > 0 && n <= 67);
        received += (unsigned)n;
    }
    assert(http->credit == sizeof(output) && pbuf_live == 0);
    assert(memcmp(input, output, sizeof(input)) == 0);
    assert(gienah_sdk_tcp_recv((uint8_t)h, output, 1) == 0);

    // A peer's FIN still permits an inbound HTTP response.
    assert(http->recv(http->arg, http, NULL, ERR_OK) == ERR_OK);
    assert(gienah_sdk_tcp_is_connected((uint8_t)h));
    output_mem = true;
    assert(gienah_sdk_tcp_send((uint8_t)h, input, 1000) == (int)SOCK_TX_INFLIGHT_CAP);
    output_mem = false;
    assert(gienah_sdk_tcp_send((uint8_t)h, input, 1) == SOCK_BUSY);
    assert(acknowledge(http, 400) == ERR_OK);
    write_mem = true;
    assert(gienah_sdk_tcp_send((uint8_t)h, input + SOCK_TX_INFLIGHT_CAP, 232) == SOCK_BUSY);
    assert(gienah_sdk_tcp_send((uint8_t)h, input + SOCK_TX_INFLIGHT_CAP, 232) == 232);
    assert(http->tx_len == 1000 && memcmp(http->tx, input, 1000) == 0);

    // Graceful close waits for ACK and retries a temporary FIN allocation error.
    unsigned old_closes = close_count;
    assert(gienah_sdk_tcp_close((uint8_t)h) == 0);
    assert(http->alive && s_socks[h].closing && !gienah_sdk_tcp_is_connected((uint8_t)h));
    close_mem = true;
    assert(acknowledge(http, 600) == ERR_OK && http->alive && close_count == old_closes);
    assert(http->poll(http->arg, http) == ERR_OK);
    assert(!http->alive && !s_socks[h].in_use && close_count == old_closes + 1);

    // RST frees the application's pending pbuf but protects the socket ID until
    // Rust closes it. Another outbound connection cannot reuse the tombstone.
    struct tcp_pcb *m = s_socks[mqtt].pcb;
    assert(m->recv(m->arg, m, chain(input, 21, 11), ERR_OK) == ERR_OK);
    err_cb err_fn = m->errfn;
    void *err_arg = m->arg;
    m->alive = false; // lwIP frees the PCB before invoking err_fn
    err_fn(err_arg, ERR_RST);
    assert(s_socks[mqtt].in_use && s_socks[mqtt].pcb == NULL && pbuf_live == 0);
    assert(gienah_sdk_tcp_recv((uint8_t)mqtt, output, 1) == SOCK_CLOSED);
    assert(gienah_sdk_tcp_connection_status((uint8_t)mqtt) == SOCK_CLOSED);
    int other = gienah_sdk_tcp_connect(ip, 9999);
    assert(other >= 0 && other != mqtt);
    assert(gienah_sdk_tcp_close((uint8_t)mqtt) == 0 && !s_socks[mqtt].in_use);
    assert(gienah_sdk_tcp_close((uint8_t)other) == 0);
    assert(gienah_sdk_tcp_close((uint8_t)ota) == 0);

    // A SYN handshake can still be in progress. Failure tombstones are
    // distinct from pending sockets and may be released immediately.
    defer_connect = true;
    int pending = gienah_sdk_tcp_connect(ip, 1883);
    assert(pending >= 0);
    struct tcp_pcb *p = s_socks[pending].pcb;
    assert(gienah_sdk_tcp_connection_status((uint8_t)pending) == 0);
    assert(!gienah_sdk_tcp_is_connected((uint8_t)pending));
    err_fn = p->errfn;
    err_arg = p->arg;
    p->alive = false;
    err_fn(err_arg, ERR_RST);
    assert(gienah_sdk_tcp_connection_status((uint8_t)pending) == SOCK_CLOSED);
    assert(gienah_sdk_tcp_abort((uint8_t)pending) == 0 && !s_socks[pending].in_use);
    defer_connect = false;

    // Abandon an established session with unacknowledged outgoing data and
    // buffered incoming bytes. Its next owner can reconnect without waiting
    // for the old graceful-close deadline. HTTP and OTA are unaffected.
    mqtt = gienah_sdk_tcp_connect(ip, 1883);
    ota = gienah_sdk_tcp_connect(ip, 8080);
    http = incoming();
    h = gienah_sdk_tcp_accept();
    assert(mqtt == pending && ota >= 0 && h >= 0);
    m = s_socks[mqtt].pcb;
    assert(gienah_sdk_tcp_connection_status((uint8_t)mqtt) == 1);
    assert(gienah_sdk_tcp_send((uint8_t)mqtt, input, 500) == 500);
    assert(m->recv(m->arg, m, chain(input, 21, 11), ERR_OK) == ERR_OK);
    assert(pbuf_live == 2 && s_socks[mqtt].tx_inflight == 500);
    unsigned old_aborts = abort_count;
    assert(gienah_sdk_tcp_abort((uint8_t)mqtt) == 0);
    assert(!m->alive && !s_socks[mqtt].in_use && abort_count == old_aborts + 1);
    assert(pbuf_live == 0);
    assert(gienah_sdk_tcp_connection_status((uint8_t)h) == 1);
    assert(gienah_sdk_tcp_connection_status((uint8_t)ota) == 1);
    assert(gienah_sdk_tcp_connect(ip, 1883) == mqtt);
    assert(gienah_sdk_tcp_close((uint8_t)mqtt) == 0);
    assert(gienah_sdk_tcp_close((uint8_t)h) == 0);
    assert(gienah_sdk_tcp_close((uint8_t)ota) == 0);

    // An unaccepted client cannot pin the only inbound slot indefinitely.
    struct tcp_pcb *idle = incoming();
    fake_time += SOCK_ACCEPT_TIMEOUT_US;
    assert(idle->poll(idle->arg, idle) == ERR_ABRT && !idle->alive);
    struct tcp_pcb *stalled = incoming();
    int stall_id = gienah_sdk_tcp_accept();
    assert(stall_id >= 0);
    assert(gienah_sdk_tcp_send((uint8_t)stall_id, input, 500) == 500);
    assert(gienah_sdk_tcp_close((uint8_t)stall_id) == 0);
    fake_time += SOCK_CLOSE_TIMEOUT_US;
    assert(stalled->poll(stalled->arg, stalled) == ERR_ABRT && !stalled->alive);
    assert(!s_socks[stall_id].in_use);

    // Rebinding must also retain a live listener on ERR_MEM.
    struct tcp_pcb *old_listener = s_listen_pcb;
    close_mem = true;
    assert(gienah_sdk_tcp_listen(81) == SOCK_BUSY && old_listener->alive);
    assert(gienah_sdk_tcp_listen(81) == 0 && !old_listener->alive);
    assert(tcp_close(s_listen_pcb) == ERR_OK);
    assert(pbuf_live == 0 && abort_count >= 3);
    for (unsigned i = 0; i < pcb_count; i++) assert(!pcbs[i].alive);
    puts("SDK raw TCP bridge lifecycle, retained RX, window credits, TX backpressure and close tests passed");
    return 0;
}
