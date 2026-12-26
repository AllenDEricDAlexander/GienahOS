//! Stream one landscape frame without allocating a framebuffer or a line buffer.
#[path = "effects.rs"]
pub mod effects;
const ART: &[u8] = include_bytes!("assets/gienah.rle");
const SKY: u16 = 0x0884;
const LABEL: u16 = 0x9dba;
const ACCENT: u16 = 0x571d;

// The asset consists of (pixel count, low byte, high byte) runs. Reject an
// incomplete frame at build time instead of writing past the GRAM window.
const _: () = {
    let mut pos = 0;
    let mut pixels = 0usize;
    while pos < ART.len() {
        assert!(ART[pos] != 0);
        pixels += ART[pos] as usize;
        pos += 3;
    }
    assert!(pos == ART.len() && pixels == 480 * 256);
};

// Five columns per character. The low bit is the top row.
fn glyph(c: u8) -> [u8; 5] {
    match c {
        b'0' => [62, 81, 73, 69, 62],
        b'1' => [0, 66, 127, 64, 0],
        b'2' => [98, 81, 73, 73, 70],
        b'3' => [34, 65, 73, 73, 54],
        b'4' => [24, 20, 18, 127, 16],
        b'5' => [39, 69, 69, 69, 57],
        b'6' => [62, 73, 73, 73, 50],
        b'7' => [1, 113, 9, 5, 3],
        b'8' => [54, 73, 73, 73, 54],
        b'9' => [38, 73, 73, 73, 62],
        b'.' => [0, 96, 96, 0, 0],
        b'v' => [12, 48, 64, 48, 12],
        b'S' => [38, 73, 73, 73, 50],
        b'T' => [1, 1, 127, 1, 1],
        b'M' => [127, 2, 12, 2, 127],
        b'F' => [127, 9, 9, 9, 1],
        b'Z' => [97, 81, 73, 69, 67],
        b'E' => [127, 73, 73, 73, 65],
        b'H' => [127, 8, 8, 8, 127],
        b'z' => [68, 100, 84, 76, 68],
        b' ' => [0; 5],
        _ => [2, 1, 81, 9, 6],
    }
}

/// Emit (color, count) pairs in top-to-bottom pixel order.
pub fn paint(board: &str, clock: &str, version: &str, emit: &mut dyn FnMut(u16, u16)) {
    for run in ART.chunks_exact(3) {
        emit(u16::from_le_bytes([run[1], run[2]]), run[0].into());
    }

    // Bound all three fields so even a custom label fits the 480px footer.
    let board = board.get(..board.len().min(15)).unwrap_or("");
    let clock = clock.get(..clock.len().min(8)).unwrap_or("");
    let version = version.get(..version.len().min(10)).unwrap_or("");
    let width = (board.len() + clock.len() + 1 + version.len()) as u16 * 12 + 2 * 36;
    let margin = (480 - width) / 2;
    emit(SKY, 480 * 9);
    for y in 0..14 {
        emit(SKY, margin);
        for (i, part) in [board, clock, "v", version].iter().enumerate() {
            if i == 1 || i == 2 {
                emit(SKY, 16);
                emit(if (5..9).contains(&y) { ACCENT } else { SKY }, 4);
                emit(SKY, 16);
            }
            for c in part.bytes() {
                for bits in glyph(c) {
                    emit(
                        if bits & (1 << (y / 2)) != 0 {
                            LABEL
                        } else {
                            SKY
                        },
                        2,
                    );
                }
                emit(SKY, 2);
            }
        }
        emit(SKY, margin);
    }
    emit(SKY, 480 * 41);
}
