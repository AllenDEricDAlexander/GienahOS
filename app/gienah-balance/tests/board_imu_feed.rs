// Same handoff used by the STM32 producer and the ARM replay transport.
#[path = "../../../boards/stm32-yb-bst01/src/imu_feed.rs"]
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
        let (p, live) = stream.take(if failed { 6 } else { 5 + imu_feed::TIMEOUT_MS + 5 }, 6, 1);
        assert!(p.is_none() && !live);
    }
}
