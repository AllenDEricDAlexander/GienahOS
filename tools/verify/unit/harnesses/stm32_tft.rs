//! Model the retained GRAM in logical RGB565 coordinates. Use the production
//! animation, including batch boundaries, pause, retry and wraparound.
#[path = "../../../../rtos/services/interaction/tft-display/banner.rs"]
mod banner;

use banner::effects::{self, Animation, BATCHES};

fn base() -> Vec<u16> {
    let mut image = Vec::new();
    banner::paint("STM32F103ZET6", "72 MHz", "0.3.0", &mut |rgb, n| {
        image.extend(std::iter::repeat(rgb).take(n as usize));
    });
    assert_eq!(image.len(), 480 * 320);
    image
}

fn transfer(image: &mut [u16], part: u8, phase: u8, lit: bool) -> usize {
    let mut count = 0;
    effects::batch(part, phase, lit, &mut |x, y, width, pixels| {
        let (x, y, w) = (x as usize, y as usize, width as usize);
        assert!(w > 0 && !pixels.is_empty() && pixels.len() % w == 0);
        assert!(x + w <= 480 && y + pixels.len() / w <= 320);
        for (i, line) in pixels.chunks_exact(w).enumerate() {
            let offset = (y + i) * 480 + x;
            image[offset..offset + w].copy_from_slice(line);
        }
        count += pixels.len();
    });
    assert!(count > 0 && count <= 2304, "unbounded batch {part}");
    count
}

fn frame(image: &mut [u16], animation: &mut Animation) {
    let mut total = 0;
    for i in 0..BATCHES {
        let (part, phase, lit) = animation.next().unwrap();
        assert_eq!(part, i);
        total += transfer(image, part, phase, lit);
        assert_eq!(animation.complete(), i + 1 < BATCHES);
    }
    assert!(total < 480 * 320 / 7);
}

#[test]
fn every_phase_matches_a_fresh_draw_and_preserves_the_artwork() {
    let base = base();
    let mut image = base.clone();
    let mut animation = Animation::default();
    animation.enabled = true;
    for f in 0..=256 {
        let last = image.clone();
        frame(&mut image, &mut animation);
        // A fresh render has no previous dots. Comparing all 256 phases,
        // including the seam, catches one-pixel trails and overlapping stamps.
        let mut fresh = base.clone();
        for i in 0..BATCHES {
            transfer(&mut fresh, i, f as u8, true);
        }
        assert!(image == fresh, "residual pixels at frame {f}");
        let mut word = 0;
        let mut stars = 0;
        for (i, (&rgb, &prior)) in image.iter().zip(&last).enumerate() {
            let (x, y) = (i % 480, i / 480);
            if (265..279).contains(&y) || ((138..342).contains(&x) && (32..159).contains(&y)) {
                assert_eq!(rgb, base[i], "footer or symbol changed at ({x}, {y})");
            }
            if (89..392).contains(&x) && (179..228).contains(&y) {
                if base[i] == base[y * 480 + 88] {
                    assert_eq!(rgb, base[i], "letter gap at ({x}, {y})");
                }
                word += usize::from(rgb != prior);
            } else {
                stars += usize::from(rgb != prior);
            }
        }
        assert!(word > 200 && stars > 20, "stalled effect at {f}");
    }
    assert_eq!(animation.frames, 257);
    animation.enabled = false;
    frame(&mut image, &mut animation);
    assert_eq!(animation.next(), None);
    assert!(image == base);
}

#[test]
fn stopping_mid_batch_handles_retry_and_counter_wrap_without_traces() {
    let base = base();
    for stop in 1..BATCHES {
        let mut image = base.clone();
        let mut animation = Animation::default();
        animation.enabled = true;
        animation.frames = u32::MAX;
        for i in 0..BATCHES {
            if i == stop {
                animation.enabled = false;
            }
            let args = (i, 255, true);
            assert_eq!(animation.next(), Some(args));
            transfer(&mut image, args.0, args.1, args.2);
            // An aborted transaction is repeated at the same phase.
            assert_eq!(animation.next(), Some(args));
            animation.complete();
        }
        assert_eq!(animation.frames, 0);
        assert_eq!(animation.next(), Some((0, 255, false)));
        frame(&mut image, &mut animation);
        assert!(image == base);
        assert_eq!(animation.next(), None);
        animation.enabled = true;
        frame(&mut image, &mut animation);
        animation.enabled = false;
        for i in 0..BATCHES {
            if i == stop {
                animation.enabled = true;
            }
            assert_eq!(animation.next(), Some((i, 0, false)));
            transfer(&mut image, i, 0, false);
            animation.complete();
        }
        assert!(image == base);
        assert_eq!(animation.next(), Some((0, 1, true)));
        for i in 0..stop {
            transfer(&mut image, i, 1, true);
            animation.complete();
        }
        // A mode change repaints the base while the old phase is incomplete.
        image.copy_from_slice(&base);
        animation.reset();
        assert_eq!(animation.next(), Some((0, 1, true)));
        frame(&mut image, &mut animation);
        let mut fresh = base.clone();
        for i in 0..BATCHES {
            transfer(&mut fresh, i, 1, true);
        }
        assert!(image == fresh);
    }
}
