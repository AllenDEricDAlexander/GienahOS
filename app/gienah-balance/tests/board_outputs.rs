// Import the same pure mapping that MotorPair::apply and its hardware
// readback checks use. There is no host substitute for the wiring logic.
#[path = "../../../boards/stm32-yb-bst01/src/motor_output.rs"]
mod board_output;

use board_output::{
    MotorOutput, DIRECTION_GPIO_CONFIG, DIRECTION_MASK, ENCODER_CCER, ENCODER_CCMR1, M1_CCR,
    M1_PWM_PAD, M2_CCR, M2_PWM_PAD, PWM_ARR, PWM_ENABLE, PWM_GPIO_CONFIG, PWM_MASK, PWM_PERIOD,
};

#[test]
fn official_0327_channels_and_observed_wheel_mapping() {
    assert_eq!((PWM_ARR, PWM_PERIOD), (999, 1000));
    assert_eq!((M1_CCR, M2_CCR), (0x40, 0x3c)); // TIM2 CH4, CH3
    assert_eq!((M1_PWM_PAD, M2_PWM_PAD), (1 << 3, 1 << 2)); // PA3, PA2
    assert_eq!(PWM_ENABLE, 0x1100);
    assert_eq!(PWM_GPIO_CONFIG, 0xbb00); // PA2/3 AF push-pull, 50 MHz
    assert_eq!(DIRECTION_GPIO_CONFIG, 0x3333_0000); // PB12..15 push-pull, 50 MHz

    // M1 is the right wheel with the harness used by working 0327.
    for (command, pins) in [(240, 1 << 12), (-240, 1 << 13)] {
        let p = MotorOutput::from_request([command, 0]);
        assert_eq!((p.ccr4, p.ccr3), (240, 0));
        assert_eq!(p.direction_high, pins);
        assert_eq!(p.pwm_readback_masks(), (M1_PWM_PAD, M1_PWM_PAD));
    }
    // M2 is the left wheel, bridge A.
    for (command, pins) in [(180, 1 << 15), (-180, 1 << 14)] {
        let p = MotorOutput::from_request([0, command]);
        assert_eq!((p.ccr4, p.ccr3), (0, 180));
        assert_eq!(p.direction_high, pins);
        assert_eq!(p.pwm_readback_masks(), (M2_PWM_PAD, M2_PWM_PAD));
    }
}

#[test]
fn official_encoder_inputs_match_the_final_channel_one_reconfiguration() {
    assert_eq!(ENCODER_CCER, 0x0021);
    assert_eq!(ENCODER_CCMR1, 0x0161);
    assert_eq!(ENCODER_CCER & (1 << 1), 0);
    assert_ne!(ENCODER_CCER & (1 << 5), 0);
}

#[test]
fn direct_0327_forward_output_matches_c_after_swapping_the_two_plugs() {
    let fwd = MotorOutput::from_request([240, 180]);
    assert_eq!(fwd.signs, [1, 1]);
    assert_eq!((fwd.ccr4, fwd.ccr3), (240, 180));
    assert_eq!(fwd.direction_bsrr(), 0x6000_9000);
    let rev = MotorOutput::from_request([-240, -180]);
    assert_eq!(rev.direction_bsrr(), 0x9000_6000);
}

#[test]
fn previous_0x4b_harness_used_the_opposite_electrical_signs() {
    // Historical regression case from BEFORE the user swapped the connectors:
    // M1 left/M2 right, and a negative electrical pulse moves the tire top
    // toward the vehicle front for both. Flags 0x4B invert motor bits 0/1.
    let forward_request = [-240, -240];
    let p = MotorOutput::from_request(forward_request);
    assert_eq!(p.signs, [-1, -1]);
    assert_eq!((p.ccr4, p.ccr3), (240, 240));
    assert_eq!(p.direction_high, (1 << 13) | (1 << 14));
    assert_eq!(p.direction_bsrr(), 0x9000_6000);
    assert_eq!(p.pwm_readback_masks(), (PWM_MASK, PWM_MASK));

    let reverse = MotorOutput::from_request(forward_request.map(|duty| -duty));
    assert_eq!(reverse.signs, [1, 1]);
    assert_eq!(reverse.direction_high, (1 << 12) | (1 << 15));
    assert_eq!(reverse.direction_bsrr(), 0x6000_9000);
    assert_eq!(reverse.changed_from(p.signs), [true, true]);
}

#[test]
fn compare_saturates_safely_at_arr_plus_one_without_signed_overflow() {
    let p = MotorOutput::from_request([i16::MIN, i16::MAX]);
    assert_eq!(p.signs, [-1, 1]);
    assert_eq!(p.ccr4, PWM_PERIOD);
    assert_eq!(p.ccr3, (PWM_ARR + 1) as u16);
    assert_eq!(p.direction_high, (1 << 13) | (1 << 15));
    let p = MotorOutput::from_request([999, -1000]);
    assert_eq!((p.ccr4, p.ccr3), (999, 1000));
}

#[test]
fn zero_and_partial_sign_changes_only_switch_the_expected_bridges() {
    let old = MotorOutput::from_request([-240, 120]);
    let flip_m1 = MotorOutput::from_request([80, 100]);
    assert_eq!(flip_m1.changed_from(old.signs), [true, false]);
    assert_eq!((flip_m1.ccr4, flip_m1.ccr3), (80, 100));
    let stop_m2 = MotorOutput::from_request([80, 0]);
    assert_eq!(stop_m2.changed_from(flip_m1.signs), [false, true]);
    assert_eq!(stop_m2.direction_high, 1 << 12);
    assert_eq!(stop_m2.ccr3, 0);

    let zero = MotorOutput::from_request([0, 0]);
    assert_eq!(zero.signs, [0, 0]);
    assert_eq!((zero.ccr4, zero.ccr3), (0, 0));
    assert_eq!(zero.direction_high, 0);
    assert_eq!(zero.direction_bsrr(), 0xf000_0000);
    assert_eq!(zero.changed_from(stop_m2.signs), [true, false]);
    assert_eq!(zero.changed_from(zero.signs), [false, false]);
    assert_eq!(zero.pwm_readback_masks(), (0, 0));
}

#[test]
fn direction_write_sets_exactly_one_input_per_active_bridge() {
    for m1 in [-1, 0, 1] {
        for m2 in [-1, 0, 1] {
            let p = MotorOutput::from_request([m1, m2]);
            let set = p.direction_bsrr() & 0xffff;
            let reset = p.direction_bsrr() >> 16;
            assert_eq!(set & reset, 0);
            assert_eq!(set | reset, DIRECTION_MASK);
            assert_eq!((set & 0x3000).count_ones(), u32::from(m1 != 0));
            assert_eq!((set & 0xc000).count_ones(), u32::from(m2 != 0));
        }
    }
}

#[test]
fn very_short_pwm_pulses_have_the_existing_readback_exception() {
    let p = MotorOutput::from_request([39, -40]);
    assert_eq!(p.pwm_readback_masks(), (PWM_MASK, M2_PWM_PAD));
    let p = MotorOutput::from_request([40, -39]);
    assert_eq!(p.pwm_readback_masks(), (PWM_MASK, M1_PWM_PAD));
}

#[test]
fn closed_loop_zero_uses_the_factory_brake_without_pwm() {
    let brake = MotorOutput::for_balance([0, 0]);
    assert_eq!(brake.signs, [1, 1]);
    assert_eq!((brake.ccr4, brake.ccr3), (0, 0));
    assert_eq!(brake.direction_high, 0x9000);
    assert_eq!(brake.direction_bsrr(), 0x6000_9000);
    assert_eq!(brake.pwm_readback_masks(), (0, 0));
    assert!(!brake.has_duty());

    let stop = MotorOutput::from_request([0, 0]);
    assert_eq!(stop.signs, [0, 0]);
    assert_eq!(stop.direction_high, 0);
    assert_eq!(stop.direction_bsrr(), 0xf000_0000);
    assert!(!stop.has_duty());
    assert_eq!(stop.changed_from(brake.signs), [true, true]);
}

#[test]
fn closed_loop_nonzero_outputs_and_compare_limits_match_the_bench_mapping() {
    let samples = [
        i16::MIN,
        -1000,
        -999,
        -40,
        -1,
        0,
        1,
        40,
        999,
        1000,
        i16::MAX,
    ];
    for m1 in samples {
        for m2 in samples {
            let input = [m1, m2];
            let bench = MotorOutput::from_request(input);
            let balance = MotorOutput::for_balance(input);
            assert_eq!((balance.ccr4, balance.ccr3), (bench.ccr4, bench.ccr3));
            assert_eq!(balance.has_duty(), m1 != 0 || m2 != 0);
            assert_eq!(balance.pwm_readback_masks(), bench.pwm_readback_masks());
            let direction = bench.direction_high
                | if m1 == 0 { 1 << 12 } else { 0 }
                | if m2 == 0 { 1 << 15 } else { 0 };
            assert_eq!(balance.direction_high, direction);
            if m1 != 0 && m2 != 0 {
                assert_eq!(bench, balance);
            }
        }
    }
}

#[test]
fn balance_transition_only_blanks_bridges_whose_direction_changes() {
    let brake = MotorOutput::for_balance([0, 0]);
    let forward = MotorOutput::for_balance([120, 0]);
    assert!(forward.has_duty());
    assert_eq!(forward.changed_from(brake.signs), [false, false]);
    assert_eq!(brake.changed_from(forward.signs), [false, false]);
    let reverse = MotorOutput::for_balance([-120, 0]);
    assert!(reverse.has_duty());
    assert_eq!(reverse.changed_from(forward.signs), [true, false]);
    assert_eq!(brake.changed_from(reverse.signs), [true, false]);
    assert_eq!(reverse.direction_high, (1 << 13) | (1 << 15));
    assert_eq!((reverse.ccr4, reverse.ccr3), (120, 0));
}
