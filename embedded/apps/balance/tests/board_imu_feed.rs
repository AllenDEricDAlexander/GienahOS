// Same handoff used by the STM32 producer and the ARM replay transport.
#[path = "../../../boards/stm32/yb-bst01/src/imu_feed.rs"]
mod imu_feed;
use gienah_balance::stock::DmpPacket;
use imu_feed::ImuFeed;

fn frame(gyro: i16) -> DmpPacket {
    DmpPacket {
        gyro: [gyro, 0, 0],
        ..DmpPacket::default()
    }
}

#[test]
fn only_the_newest_packet_is_fresh_exactly_once() {
    let mut stream = ImuFeed::new();
    assert!(!stream.take(0, 0, 1).1);
    stream.publish(4, 4, frame(5));
    stream.publish(14, 14, frame(6));
    let (p, live) = stream.take(15, 15, 1);
    assert!(live);
    assert_eq!(p.unwrap().gyro[0], 6);
    let (p, live) = stream.take(20, 20, 1);
    assert!(live && p.is_none());
}

#[test]
fn both_clocks_expire_from_acquisition_across_wrap_even_if_the_other_is_stopped() {
    const HZ: u32 = 72_000;
    const LIMIT: u32 = imu_feed::TIMEOUT_MS;
    for (dt, cycles) in [(LIMIT, 0), (0, LIMIT * HZ), (LIMIT, LIMIT * HZ)] {
        let mut stream = ImuFeed::new();
        let t = u32::MAX - 5;
        let c = u32::MAX - 5 * HZ;
        stream.publish(t, c, frame(10));
        assert!(stream
            .take(t.wrapping_add(dt / 2), c.wrapping_add(cycles / 2), HZ)
            .0
            .is_some());
        assert!(
            stream
                .take(
                    t.wrapping_add(dt.saturating_sub(1)),
                    c.wrapping_add(cycles.saturating_sub(1)),
                    HZ
                )
                .1
        );
        assert!(
            !stream
                .take(t.wrapping_add(dt), c.wrapping_add(cycles), HZ)
                .1
        );
        assert!(!stream.take(t, c, HZ).1);
        stream.publish(t.wrapping_add(1), c.wrapping_add(1), frame(30));
        assert!(!stream.take(t.wrapping_add(2), c.wrapping_add(2), HZ).1);
    }
}

#[test]
fn an_unconsumed_stale_or_corrupt_packet_cannot_power_a_boot() {
    for failed in [true, false] {
        let mut stream = ImuFeed::new();
        stream.publish(5, 5, frame(77));
        if failed {
            stream.fail();
        }
        let (p, live) = stream.take(
            if failed {
                6
            } else {
                5 + imu_feed::TIMEOUT_MS + 5
            },
            6,
            1,
        );
        assert!(p.is_none() && !live);
    }
}

#[test]
fn recoverable_stream_expires_at_35ms_and_recovers_on_subsequent_publish() {
    const HZ: u32 = 72_000;
    const LIMIT: u32 = imu_feed::HARDWARE_TIMEOUT_MS;
    assert_eq!(LIMIT, 35);

    for (dt, cycles) in [(LIMIT, 0), (0, LIMIT * HZ), (LIMIT, LIMIT * HZ)] {
        let mut stream = ImuFeed::new_recoverable(LIMIT);
        let t = u32::MAX - 5;
        let c = u32::MAX - 5 * HZ;

        stream.publish(t, c, frame(11));
        assert_eq!(stream.stale_count(), 0);
        assert_eq!(stream.recoveries(), 0);
        assert_eq!(stream.last_age_ms(), 0);

        let (p, live) = stream.take(t.wrapping_add(dt / 2), c.wrapping_add(cycles / 2), HZ);
        assert_eq!(p.unwrap().gyro[0], 11);
        assert!(live);
        assert_eq!(stream.last_age_ms(), 17);

        // Healthy refresh before timeout must not count as a recovery.
        let t_mid = t.wrapping_add(10);
        let c_mid = c.wrapping_add(10 * HZ);
        stream.publish(t_mid, c_mid, frame(12));
        assert_eq!(stream.recoveries(), 0);
        assert!(
            stream
                .take(
                    t_mid.wrapping_add(dt.saturating_sub(1)),
                    c_mid.wrapping_add(cycles.saturating_sub(1)),
                    HZ
                )
                .1
        );
        assert_eq!(stream.last_age_ms(), 34);
        assert_eq!(stream.stale_count(), 0);

        // Reaching >= 35 ms marks the stream stale without permanently failing it.
        let (p, live) = stream.take(t_mid.wrapping_add(dt), c_mid.wrapping_add(cycles), HZ);
        assert!(p.is_none() && !live);
        assert_eq!(stream.stale_count(), 1);
        assert_eq!(stream.recoveries(), 0);
        assert_eq!(stream.last_age_ms(), 35);

        // Remains offline across further polls and clock wrap until a fresh publish arrives.
        assert!(!stream.take(t_mid, c_mid, HZ).1);
        assert_eq!(stream.stale_count(), 1);

        // Subsequent publish automatically recovers the stream.
        let t_rec = t_mid.wrapping_add(30);
        let c_rec = c_mid.wrapping_add(30 * HZ);
        stream.publish(t_rec, c_rec, frame(42));
        assert_eq!(stream.stale_count(), 1);
        assert_eq!(stream.recoveries(), 1);
        assert_eq!(stream.last_age_ms(), 0);

        let (p, live) = stream.take(t_rec.wrapping_add(2), c_rec.wrapping_add(2 * HZ), HZ);
        assert!(live);
        assert_eq!(p.unwrap().gyro[0], 42);
        assert_eq!(stream.last_age_ms(), 2);

        // An unconsumed stale packet is discarded, and a second publish recovers again.
        stream.publish(t_rec.wrapping_add(5), c_rec.wrapping_add(5 * HZ), frame(88));
        let (p, live) = stream.take(
            t_rec.wrapping_add(5 + dt),
            c_rec.wrapping_add(5 * HZ + cycles),
            HZ,
        );
        assert!(p.is_none() && !live);
        assert_eq!(stream.stale_count(), 2);
        assert_eq!(stream.recoveries(), 1);

        stream.publish(
            t_rec.wrapping_add(40),
            c_rec.wrapping_add(40 * HZ),
            frame(99),
        );
        assert_eq!(stream.recoveries(), 2);
        let (p, live) = stream.take(t_rec.wrapping_add(41), c_rec.wrapping_add(41 * HZ), HZ);
        assert!(live);
        assert_eq!(p.unwrap().gyro[0], 99);
    }
}

#[test]
fn explicit_fail_permanently_blocks_recovery_in_recoverable_mode() {
    for stale_first in [false, true] {
        let mut stream = ImuFeed::new_recoverable(imu_feed::HARDWARE_TIMEOUT_MS);
        stream.publish(10, 10, frame(15));
        if stale_first {
            let (p, live) = stream.take(45, 45, 1);
            assert!(p.is_none() && !live);
            assert_eq!(stream.stale_count(), 1);
        }
        stream.fail();
        assert!(matches!(stream.take(46, 46, 1), (None, false)));

        stream.publish(50, 50, frame(50));
        assert_eq!(stream.recoveries(), 0);
        assert!(matches!(stream.take(51, 51, 1), (None, false)));
    }
}
