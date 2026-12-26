/*
 * Host harness for the production Wi-Fi bridge. Models the NONOSSDK22x
 * station/SoftAP configuration boundaries and API return values, not RF.
 */
#include <assert.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

typedef int8_t sint8;

enum { NULL_MODE, STATION_MODE, SOFTAP_MODE, STATIONAP_MODE };
enum { STATION_IF, SOFTAP_IF };
typedef enum {
    AUTH_OPEN, AUTH_WEP, AUTH_WPA_PSK, AUTH_WPA2_PSK, AUTH_WPA_WPA2_PSK
} AUTH_MODE;
typedef enum {
    STATION_IDLE, STATION_CONNECTING, STATION_WRONG_PASSWORD,
    STATION_NO_AP_FOUND, STATION_CONNECT_FAIL, STATION_GOT_IP
} station_status_t;
enum dhcp_status { DHCP_STOPPED, DHCP_STARTED };
typedef enum { OK, FAIL } STATUS;

struct ipv4_addr { uint32_t addr; };
struct ip_info { struct ipv4_addr ip, netmask, gw; };
struct station_config {
    uint8_t ssid[32];
    uint8_t password[64];
    uint8_t bssid_set;
    uint8_t bssid[6];
    struct { int8_t rssi; AUTH_MODE authmode; } threshold;
};
struct softap_config {
    uint8_t ssid[32];
    uint8_t password[64];
    uint8_t ssid_len, channel;
    AUTH_MODE authmode;
    uint8_t ssid_hidden, max_connection;
    uint16_t beacon_interval;
};
struct bss_info {
    struct { struct bss_info *stqe_next; } next;
    uint8_t bssid[6], ssid[32], ssid_len, channel;
    sint8 rssi;
    AUTH_MODE authmode;
};
#define STAILQ_NEXT(item, field) ((item)->field.stqe_next)

enum operation {
    OP_MODE, OP_AUTO, OP_RECONNECT_ON, OP_RECONNECT_OFF, OP_DISCONNECT,
    OP_STA_CONFIG, OP_CONNECT, OP_STA_DHCP_START, OP_AP_CONFIG, OP_GET_IP,
    OP_AP_DHCP_STOP, OP_SET_IP, OP_AP_DHCP_START, OP_GET_CONFIG, OP_SCAN,
    OP_COUNT
};
static unsigned calls[OP_COUNT];
static uint32_t failure_mask;
static uint8_t fail_mode_target = 255;
static uint8_t mode, auto_connect;
static bool reconnect_policy;
static station_status_t station_status;
static enum dhcp_status station_dhcp, portal_dhcp;
static struct station_config current_station;
static struct softap_config current_ap;
static struct ip_info station_ip, portal_ip;
static sint8 signal_rssi;
static uint8_t radio_channel;
static void (*scan_callback)(void *, STATUS);
static unsigned long fake_ms;

static bool operation_ok(enum operation op) {
    calls[op]++;
    return (failure_mask & (UINT32_C(1) << op)) == 0;
}
static void fail(enum operation op) { failure_mask |= UINT32_C(1) << op; }
static void repair(enum operation op) { failure_mask &= ~(UINT32_C(1) << op); }

static uint8_t wifi_get_opmode(void) { return mode; }
static bool wifi_set_opmode_current(uint8_t desired) {
    if (!operation_ok(OP_MODE) || desired == fail_mode_target) return false;
    bool had_station = (mode & STATION_MODE) != 0;
    mode = desired;
    if (!(mode & STATION_MODE)) station_status = STATION_IDLE;
    if (!had_station && (mode & STATION_MODE) && auto_connect) {
        station_status = STATION_CONNECTING;
    }
    if (!(mode & SOFTAP_MODE)) portal_dhcp = DHCP_STOPPED;
    return true;
}
static uint8_t wifi_station_get_auto_connect(void) { return auto_connect; }
static bool wifi_station_set_auto_connect(uint8_t enabled) {
    /* Actual NONOSSDK22x rejects this API with STA disabled. */
    assert(enabled == 0);
    if (!operation_ok(OP_AUTO) || !(mode & STATION_MODE)) return false;
    auto_connect = enabled;
    return true;
}
static bool wifi_station_get_reconnect_policy(void) {
    assert(mode & STATION_MODE);
    return reconnect_policy;
}
static bool wifi_station_set_reconnect_policy(bool enabled) {
    assert(mode & STATION_MODE);
    if (!operation_ok(enabled ? OP_RECONNECT_ON : OP_RECONNECT_OFF)) return false;
    reconnect_policy = enabled;
    return true;
}
static station_status_t wifi_station_get_connect_status(void) {
    assert(mode & STATION_MODE);
    return station_status;
}
static bool wifi_station_disconnect(void) {
    assert(mode & STATION_MODE);
    if (!operation_ok(OP_DISCONNECT)) return false;
    /* SDK may report false for an already disconnected station. */
    if (station_status == STATION_IDLE) return false;
    station_status = STATION_IDLE;
    return true;
}
static bool wifi_station_set_config_current(struct station_config *cfg) {
    assert(mode & STATION_MODE);
    if (!operation_ok(OP_STA_CONFIG)) return false;
    memcpy(&current_station, cfg, sizeof(*cfg));
    return true;
}
static bool wifi_station_get_config(struct station_config *cfg) {
    assert(mode & STATION_MODE);
    if (!operation_ok(OP_GET_CONFIG)) return false;
    memcpy(cfg, &current_station, sizeof(*cfg));
    return true;
}
static bool wifi_station_connect(void) {
    assert((mode & STATION_MODE) != 0);
    if (!operation_ok(OP_CONNECT)) return false;
    /* Accepted asynchronously. No DHCP address is implied. */
    station_status = STATION_CONNECTING;
    return true;
}
static enum dhcp_status wifi_station_dhcpc_status(void) { return station_dhcp; }
static bool wifi_station_dhcpc_start(void) {
    assert(mode & STATION_MODE);
    assert(station_dhcp == DHCP_STOPPED);
    if (!operation_ok(OP_STA_DHCP_START)) return false;
    station_dhcp = DHCP_STARTED;
    return true;
}
static bool wifi_get_ip_info(uint8_t iface, struct ip_info *out) {
    assert(iface == STATION_IF || iface == SOFTAP_IF);
    assert(mode & (iface == STATION_IF ? STATION_MODE : SOFTAP_MODE));
    if (!operation_ok(OP_GET_IP)) return false;
    *out = iface == STATION_IF ? station_ip : portal_ip;
    return true;
}
static sint8 wifi_station_get_rssi(void) { return signal_rssi; }
static uint8_t wifi_get_channel(void) { return radio_channel; }
static bool wifi_softap_set_config_current(struct softap_config *cfg) {
    assert(mode == STATIONAP_MODE);
    if (!operation_ok(OP_AP_CONFIG)) return false;
    memcpy(&current_ap, cfg, sizeof(*cfg));
    return true;
}
static enum dhcp_status wifi_softap_dhcps_status(void) { return portal_dhcp; }
static bool wifi_softap_dhcps_stop(void) {
    assert(mode & SOFTAP_MODE);
    assert(portal_dhcp == DHCP_STARTED);
    if (!operation_ok(OP_AP_DHCP_STOP)) return false;
    portal_dhcp = DHCP_STOPPED;
    return true;
}
static bool wifi_softap_dhcps_start(void) {
    assert(mode & SOFTAP_MODE);
    assert(portal_dhcp == DHCP_STOPPED);
    if (!operation_ok(OP_AP_DHCP_START)) return false;
    portal_dhcp = DHCP_STARTED;
    return true;
}
static bool wifi_set_ip_info(uint8_t iface, struct ip_info *ip) {
    assert(iface == SOFTAP_IF && (mode & SOFTAP_MODE));
    assert(portal_dhcp == DHCP_STOPPED);
    if (!operation_ok(OP_SET_IP)) return false;
    portal_ip = *ip;
    return true;
}
static bool wifi_station_scan(void *config, void (*callback)(void *, STATUS)) {
    assert(config == NULL && (mode & STATION_MODE));
    assert(scan_callback == NULL);
    if (!operation_ok(OP_SCAN)) return false;
    scan_callback = callback;
    return true;
}
static unsigned long millis(void) { return fake_ms; }

#define PORTAL_PRIMARY_IP UINT32_C(0x0104A8C0)
#define PORTAL_NETMASK    UINT32_C(0x00FFFFFF)
static uint32_t s_desired_ap_ip = PORTAL_PRIMARY_IP;
static bool fake_napt_active = false;
static uint8_t fake_ap_clients = 0;
static uint8_t fake_dhcp_leases = 0;
static uint32_t fake_dns_ip = UINT32_C(0x0109A8C0);

static bool wifi_napt_sync(bool enable) {
    fake_napt_active = enable;
    return true;
}
static bool wifi_napt_is_active(void) { return fake_napt_active; }
static uint8_t wifi_dhcps_lease_count(void) { return fake_dhcp_leases; }
static uint8_t wifi_softap_get_station_num(void) { return fake_ap_clients; }
static void wifi_resolve_ap_dns(uint32_t *d1, uint32_t *d2) {
    if (d1) *d1 = fake_dns_ip;
    if (d2) *d2 = UINT32_C(0x050505DF);
}
static void wifi_ensure_sta_default_route(void) {}

/* Deliberately provide only the SDK _current setters. Any accidental call
 * to the persistent Wi-Fi credential setters fails compilation. */
#include "sdk_wifi_section.inc"

static const uint8_t sample_ssid[] = "HarnessNetwork";
static const uint8_t sample_pass[] = "HarnessOnlyPass";
#define SSID_LEN (sizeof(sample_ssid) - 1)
#define PASS_LEN (sizeof(sample_pass) - 1)
#define PORTAL_IP UINT32_C(0x0104A8C0)
#define PORTAL_MASK UINT32_C(0x00FFFFFF)

static void reset_fixture(void) {
    memset(calls, 0, sizeof(calls));
    failure_mask = 0;
    fail_mode_target = 255;
    mode = NULL_MODE;
    auto_connect = 0;
    reconnect_policy = false;
    station_status = STATION_IDLE;
    station_dhcp = DHCP_STOPPED;
    portal_dhcp = DHCP_STOPPED;
    memset(&current_station, 0, sizeof(current_station));
    memset(&current_ap, 0, sizeof(current_ap));
    memset(&station_ip, 0, sizeof(station_ip));
    memset(&portal_ip, 0, sizeof(portal_ip));
    signal_rssi = -47;
    radio_channel = 6;
    scan_callback = NULL;
    fake_ms = 0;
    s_station_requested = false;
    s_relay_enabled = true;
    s_ap_configured = false;
    memcpy(s_ap_ssid, "ESP8266-IoT-Setup\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0", 32);
    s_ap_ssid_len = 17;
    memcpy(s_ap_pass, "esp82661234", 12);
    memset(s_ap_pass + 12, 0, sizeof(s_ap_pass) - 12);
    s_ap_pass_len = 11;
    s_desired_ap_ip = PORTAL_PRIMARY_IP;
    fake_napt_active = false;
    fake_ap_clients = 0;
    fake_dhcp_leases = 0;
    s_scan_phase = SCAN_IDLE;
    s_scan_cached_n = 0;
    s_scan_total_n = 0;
}

static void assert_disconnected(void) {
    CStationInfo info;
    memset(&info, 0xff, sizeof(info));
    gienah_sdk_wifi_status(&info);
    assert(info.connected == 0 && info.ssid_len == 0);
    assert(info.rssi == -100 && info.channel == 0);
    for (size_t i = 0; i < sizeof(info.ip); i++) assert(info.ip[i] == 0);
    for (size_t i = 0; i < sizeof(info.ssid); i++) assert(info.ssid[i] == 0);
}

static void test_boot_and_credentials(void) {
    reset_fixture();
    mode = STATIONAP_MODE;
    auto_connect = 1;
    reconnect_policy = true;
    station_status = STATION_GOT_IP;
    station_ip.ip.addr = UINT32_C(0x0A01A8C0);
    memset(&current_station, 0xaa, sizeof(current_station));
    assert_disconnected();  /* Inherited vendor association is not trusted. */
    gienah_sdk_wifi_status(NULL);
    assert(wifi_prepare_product_boot());
    assert(mode == NULL_MODE && auto_connect == 0 && !reconnect_policy);
    assert(calls[OP_AUTO] == 1 && calls[OP_STA_CONFIG] == 0 && calls[OP_AP_CONFIG] == 0);
    assert(wifi_prepare_product_boot());  /* Repeated after SDK init is idempotent. */
    assert(calls[OP_AUTO] == 1 && calls[OP_MODE] == 1);

    reset_fixture();
    mode = STATIONAP_MODE;
    auto_connect = 1;
    reconnect_policy = true;
    fail(OP_AUTO);
    assert(!wifi_prepare_product_boot());
    assert(mode == NULL_MODE && !reconnect_policy);
    assert_disconnected();

    /* A vendor default may already be in NULL_MODE with auto-connect set.
     * Boot must not call its unsupported setter until STA is enabled. */
    reset_fixture();
    auto_connect = 1;
    assert(wifi_prepare_product_boot() && calls[OP_AUTO] == 0);
    assert(gienah_sdk_wifi_disconnect() == 0 && calls[OP_AUTO] == 0);
    assert(gienah_sdk_wifi_connect(sample_ssid, SSID_LEN, sample_pass, PASS_LEN) == 0);
    assert(auto_connect == 0 && calls[OP_AUTO] == 1);
    assert(gienah_sdk_wifi_disconnect() == 0);
    reset_fixture();

    uint8_t full_ssid[32], hex_psk[64], bad_psk[64], nul_ssid[32], bad_pass[8];
    memset(full_ssid, 'S', sizeof(full_ssid));
    memset(hex_psk, 'a', sizeof(hex_psk));
    memcpy(bad_psk, hex_psk, sizeof(bad_psk));
    bad_psk[63] = 'G';
    memcpy(nul_ssid, full_ssid, sizeof(nul_ssid));
    nul_ssid[6] = 0;
    memset(bad_pass, 'x', sizeof(bad_pass));
    bad_pass[7] = 0x1f;

    const struct {
        const uint8_t *ssid;
        size_t ssid_len;
        const uint8_t *pass;
        size_t pass_len;
    } invalid[] = {
        { NULL, 1, sample_pass, PASS_LEN },
        { full_ssid, 0, sample_pass, PASS_LEN },
        { full_ssid, 33, sample_pass, PASS_LEN },
        { nul_ssid, sizeof(nul_ssid), sample_pass, PASS_LEN },
        { full_ssid, sizeof(full_ssid), NULL, 8 },
        { full_ssid, sizeof(full_ssid), sample_pass, 1 },
        { full_ssid, sizeof(full_ssid), sample_pass, 7 },
        { full_ssid, sizeof(full_ssid), hex_psk, 65 },
        { full_ssid, sizeof(full_ssid), bad_psk, sizeof(bad_psk) },
        { full_ssid, sizeof(full_ssid), bad_pass, sizeof(bad_pass) }
    };
    unsigned before[OP_COUNT];
    memcpy(before, calls, sizeof(before));
    for (size_t i = 0; i < sizeof(invalid) / sizeof(invalid[0]); i++) {
        assert(gienah_sdk_wifi_connect(invalid[i].ssid, invalid[i].ssid_len,
                                       invalid[i].pass, invalid[i].pass_len) == WIFI_BRIDGE_INVALID);
        assert(gienah_sdk_wifi_start_ap(invalid[i].ssid, invalid[i].ssid_len,
                                        invalid[i].pass, invalid[i].pass_len) == WIFI_BRIDGE_INVALID);
    }
    assert(memcmp(before, calls, sizeof(before)) == 0);
    assert(mode == NULL_MODE);

    assert(gienah_sdk_wifi_connect(full_ssid, sizeof(full_ssid), hex_psk, sizeof(hex_psk)) == 0);
    assert(mode == STATIONAP_MODE && reconnect_policy && auto_connect == 0);
    assert(fake_napt_active && portal_dhcp == DHCP_STARTED && portal_ip.ip.addr == PORTAL_IP);
    assert(calls[OP_CONNECT] == 1 && calls[OP_STA_DHCP_START] == 1);
    assert(station_status == STATION_CONNECTING);
    assert_disconnected();  /* Request acceptance is not DHCP completion. */
    assert(memcmp(current_station.ssid, full_ssid, sizeof(full_ssid)) == 0);
    assert(memcmp(current_station.password, hex_psk, sizeof(hex_psk)) == 0);
    assert(current_station.bssid_set == 0);
    assert(current_station.threshold.rssi == -127 && current_station.threshold.authmode == AUTH_WPA_PSK);

    /* A fully occupied structure without NUL catches the old strlen
     * over-read under ASan and verifies legitimate 32-byte SSID output. */
    memset(&current_station, 'A', sizeof(current_station));
    memcpy(current_station.ssid, full_ssid, sizeof(full_ssid));
    station_status = STATION_GOT_IP;
    station_ip.ip.addr = UINT32_C(0x0A01A8C0);
    CStationInfo info;
    gienah_sdk_wifi_status(&info);
    assert(info.connected == 1 && info.ssid_len == sizeof(full_ssid));
    assert(memcmp(info.ssid, full_ssid, sizeof(full_ssid)) == 0);
    assert(info.ip[0] == 192 && info.ip[1] == 168 && info.ip[2] == 1 && info.ip[3] == 10);
    assert(info.rssi == -47 && info.channel == 6);
    signal_rssi = 31;
    gienah_sdk_wifi_status(&info);
    assert(info.connected == 1 && info.rssi == -100);
    fail(OP_GET_CONFIG);
    gienah_sdk_wifi_status(&info);
    assert(info.connected == 1 && info.ssid_len == 0);
    repair(OP_GET_CONFIG);
    fail(OP_GET_IP);
    assert_disconnected();
    repair(OP_GET_IP);
    station_ip.ip.addr = 0;
    assert_disconnected();

    /* Disconnect preserves the current credentials and is idempotent. */
    struct station_config stored = current_station;
    assert(gienah_sdk_wifi_disconnect() == 0 && !reconnect_policy);
    assert(memcmp(&stored, &current_station, sizeof(stored)) == 0);
    assert(gienah_sdk_wifi_disconnect() == 0);
    assert_disconnected();
    uint8_t long_pass[63];
    memset(long_pass, 'Q', sizeof(long_pass));
    assert(gienah_sdk_wifi_connect(sample_ssid, SSID_LEN, long_pass, sizeof(long_pass)) == 0);
    assert(memcmp(current_station.password, long_pass, 63) == 0 && current_station.password[63] == 0);
    assert(gienah_sdk_wifi_disconnect() == 0);

    /* Open networks are explicit; zero padding respects field boundaries. */
    fail(OP_STA_DHCP_START);  /* Already started: no duplicate start. */
    assert(gienah_sdk_wifi_connect(sample_ssid, SSID_LEN, NULL, 0) == 0);
    assert(current_station.ssid[SSID_LEN] == 0 && current_station.password[0] == 0);
    assert(current_station.threshold.authmode == AUTH_OPEN);
    assert(calls[OP_STA_DHCP_START] == 1);
    station_status = STATION_GOT_IP;
    station_ip.ip.addr = UINT32_C(0x0A01A8C0);
    gienah_sdk_wifi_status(&info);
    assert(info.ssid_len == SSID_LEN && info.connected == 1);
    assert(gienah_sdk_wifi_clear() == 0);
    assert(current_station.ssid[0] == 0 && current_station.password[0] == 0);
    assert_disconnected();
    assert(gienah_sdk_wifi_clear() == 0);
}

static void test_station_failures(void) {
    enum operation operations[] = {
        OP_MODE, OP_AUTO, OP_STA_CONFIG, OP_STA_DHCP_START, OP_RECONNECT_ON, OP_CONNECT
    };
    for (size_t i = 0; i < sizeof(operations) / sizeof(operations[0]); i++) {
        reset_fixture();
        auto_connect = 1;
        fail(operations[i]);
        assert(gienah_sdk_wifi_connect(sample_ssid, SSID_LEN, sample_pass, PASS_LEN) < 0);
        assert_disconnected();
        assert(!s_station_requested);
        if (operations[i] != OP_CONNECT) assert(calls[OP_CONNECT] == 0);
        assert(!reconnect_policy);
        if (operations[i] == OP_AUTO) assert(mode == NULL_MODE);
    }

    reset_fixture();
    mode = STATION_MODE;
    station_status = STATION_GOT_IP;
    s_station_requested = true;
    reconnect_policy = true;
    fail(OP_RECONNECT_OFF);
    assert(gienah_sdk_wifi_disconnect() == WIFI_BRIDGE_POLICY_FAILED);
    assert(gienah_sdk_wifi_clear() == WIFI_BRIDGE_POLICY_FAILED);
    repair(OP_RECONNECT_OFF);
    fail(OP_DISCONNECT);
    assert(gienah_sdk_wifi_disconnect() == WIFI_BRIDGE_DISCONNECT_FAILED);
    assert(gienah_sdk_wifi_connect(sample_ssid, SSID_LEN, sample_pass, PASS_LEN) == WIFI_BRIDGE_DISCONNECT_FAILED);
    assert(calls[OP_STA_CONFIG] == 0);
    repair(OP_DISCONNECT);
    fail(OP_STA_CONFIG);
    assert(gienah_sdk_wifi_clear() == WIFI_BRIDGE_CONFIG_FAILED);
    assert_disconnected();
}

static void test_portal_and_failures(void) {
    reset_fixture();
    mode = STATION_MODE;
    station_status = STATION_CONNECTING;
    s_station_requested = true;
    reconnect_policy = true;
    portal_ip.ip.addr = UINT32_C(0x0163A8C0);
    portal_ip.gw.addr = portal_ip.ip.addr;
    portal_ip.netmask.addr = PORTAL_MASK;
    portal_dhcp = DHCP_STARTED;
    uint8_t full_ssid[32], hex_psk[64];
    memset(full_ssid, 'P', sizeof(full_ssid));
    memset(hex_psk, '7', sizeof(hex_psk));

    assert(gienah_sdk_wifi_start_ap(full_ssid, sizeof(full_ssid), hex_psk, sizeof(hex_psk)) == 0);
    assert(mode == STATIONAP_MODE && !reconnect_policy && station_status == STATION_IDLE);
    assert(current_ap.ssid_len == 32 && current_ap.authmode == AUTH_WPA2_PSK);
    assert(memcmp(current_ap.ssid, full_ssid, sizeof(full_ssid)) == 0);
    assert(memcmp(current_ap.password, hex_psk, sizeof(hex_psk)) == 0);
    assert(current_ap.beacon_interval == 100 && current_ap.channel == 6 && current_ap.max_connection == 4);
    assert(portal_ip.ip.addr == PORTAL_IP && portal_ip.gw.addr == PORTAL_IP);
    assert(portal_ip.netmask.addr == PORTAL_MASK && portal_dhcp == DHCP_STARTED);
    assert(calls[OP_AP_DHCP_STOP] == 1 && calls[OP_SET_IP] == 1 && calls[OP_AP_DHCP_START] == 1);
    assert_disconnected();

    /* Already configured address and started DHCP are accepted without
     * repeated stop/start, even if those SDK operations would fail. */
    fail(OP_AP_DHCP_STOP);
    fail(OP_AP_DHCP_START);
    assert(gienah_sdk_wifi_start_ap(sample_ssid, SSID_LEN, NULL, 0) == 0);
    assert(current_ap.authmode == AUTH_OPEN && current_ap.password[0] == 0);
    assert(calls[OP_AP_DHCP_STOP] == 1 && calls[OP_AP_DHCP_START] == 1);
    uint8_t passphrase[63];
    memset(passphrase, 'W', sizeof(passphrase));
    assert(gienah_sdk_wifi_start_ap(sample_ssid, SSID_LEN, passphrase, sizeof(passphrase)) == 0);
    assert(current_ap.authmode == AUTH_WPA2_PSK && current_ap.password[63] == 0);
    assert(gienah_sdk_wifi_clear() == 0 && mode == STATIONAP_MODE);
    assert(gienah_sdk_wifi_connect(sample_ssid, SSID_LEN, sample_pass, PASS_LEN) == 0);
    assert(mode == STATIONAP_MODE && fake_napt_active);  /* Relay keeps SoftAP + NAPT active during STA connect. */
    repair(OP_AP_DHCP_STOP);
    repair(OP_AP_DHCP_START);
    assert(gienah_sdk_wifi_set_relay(0) == 0);
    assert(mode == STATION_MODE && !fake_napt_active);   /* Explicit relay disable drops to STA-only mode. */
    assert(gienah_sdk_wifi_connect(sample_ssid, SSID_LEN, sample_pass, PASS_LEN) == 0);
    assert(mode == STATION_MODE && !fake_napt_active);
    fake_ap_clients = 2;
    fake_dhcp_leases = 2;
    assert(gienah_sdk_wifi_set_relay_ap((const uint8_t *)"GienahRelay", 11, (const uint8_t *)"relay1234", 9) == 0);
    assert(mode == STATIONAP_MODE && fake_napt_active);
    CRelayInfo rinfo;
    gienah_sdk_wifi_relay_status(&rinfo);
    assert(rinfo.relay_enabled == 1 && rinfo.ap_active == 1 && rinfo.napt_active == 1);
    assert(rinfo.connected_stations == 2 && rinfo.dhcp_leases == 2);
    assert(rinfo.ap_ip[0] == 192 && rinfo.ap_ip[1] == 168 && rinfo.ap_ip[2] == 4 && rinfo.ap_ip[3] == 1);
    assert(rinfo.ap_ssid_len == 11 && memcmp(rinfo.ap_ssid, "GienahRelay", 11) == 0);
    assert(gienah_sdk_wifi_disconnect() == 0);
    assert_disconnected();

    enum operation failures[] = {
        OP_AP_CONFIG, OP_GET_IP, OP_AP_DHCP_STOP, OP_SET_IP, OP_AP_DHCP_START
    };
    for (size_t i = 0; i < sizeof(failures) / sizeof(failures[0]); i++) {
        reset_fixture();
        if (failures[i] == OP_AP_DHCP_STOP) {
            mode = STATIONAP_MODE;
            portal_dhcp = DHCP_STARTED;
        }
        fail(failures[i]);
        assert(gienah_sdk_wifi_start_ap(sample_ssid, SSID_LEN, sample_pass, PASS_LEN) < 0);
        assert(mode == STATION_MODE);  /* Failed AP is disabled again. */
        assert_disconnected();
    }

    reset_fixture();
    fail(OP_MODE);
    assert(gienah_sdk_wifi_start_ap(sample_ssid, SSID_LEN, sample_pass, PASS_LEN) == WIFI_BRIDGE_MODE_FAILED);
    assert(calls[OP_AP_CONFIG] == 0);
    reset_fixture();
    mode = STATION_MODE;
    fail(OP_AP_CONFIG);
    fail_mode_target = STATION_MODE;
    assert(gienah_sdk_wifi_start_ap(sample_ssid, SSID_LEN, sample_pass, PASS_LEN) == WIFI_BRIDGE_MODE_FAILED);
    assert(calls[OP_MODE] == 2); /* Rollback attempted, SDK refused. */
}

static void test_async_scan(void) {
    reset_fixture();
    mode = STATIONAP_MODE;
    size_t total = 99;
    assert(gienah_sdk_wifi_scan(4, &total) == (size_t)-1);
    assert(gienah_sdk_wifi_scan(4, &total) == (size_t)-1 && calls[OP_SCAN] == 1);
    struct bss_info ap = {0};
    ap.ssid_len = sizeof(ap.ssid);
    memset(ap.ssid, 'X', sizeof(ap.ssid));
    ap.channel = 11;
    ap.rssi = -55;
    ap.authmode = AUTH_WPA2_PSK;
    scan_callback(&ap, OK);
    scan_callback = NULL;
    assert(gienah_sdk_wifi_scan(4, &total) == 1 && total == 1);
    CScanApItem item;
    assert(gienah_sdk_scan_item(0, &item) == 0 && item.ssid_len == 32);
    assert(memcmp(item.ssid, ap.ssid, sizeof(item.ssid)) == 0);
    assert(gienah_sdk_scan_item(1, &item) == -1);
    fail(OP_SCAN);
    assert(gienah_sdk_wifi_scan(4, &total) == (size_t)-2);
}

static void test_panel_setup_without_relay(void) {
    reset_fixture();
    assert(gienah_sdk_wifi_set_relay(0) == 0);
    assert(gienah_sdk_wifi_start_ap(sample_ssid, SSID_LEN, sample_pass, PASS_LEN) == 0);
    assert(mode == STATIONAP_MODE && portal_dhcp == DHCP_STARTED && !fake_napt_active);
    assert(current_ap.authmode == AUTH_WPA2_PSK);
    assert(gienah_sdk_wifi_connect(sample_ssid, SSID_LEN, sample_pass, PASS_LEN) == 0);
    assert(mode == STATION_MODE && !fake_napt_active);
    /* Re-open recovery after a failed join, without exposing a relay. */
    assert(gienah_sdk_wifi_start_ap(sample_ssid, SSID_LEN, sample_pass, PASS_LEN) == 0);
    assert(mode == STATIONAP_MODE && portal_dhcp == DHCP_STARTED && !fake_napt_active);
}

int main(void) {
    assert(sizeof(CStationInfo) == 40);
    assert(sizeof(CScanApItem) == 42);
    test_boot_and_credentials();
    test_station_failures();
    test_portal_and_failures();
    test_panel_setup_without_relay();
    test_async_scan();
    puts("PASS: SDK Wi-Fi bridge credential bounds, current-mode policy, async status, AP address/DHCP and failure handling");
    return 0;
}
