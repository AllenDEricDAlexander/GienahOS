use super::*;

const HELLO: [u8; 18] = [
    0x04, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x01, 0x02, 0x01, 0x01, 0x01, 0x03, 0xa9,
    0xe2, 0x00,
];

fn hello() -> Frame {
    Frame::new(1, 1, 0, 1, &[]).unwrap()
}

fn receive(decoder: &mut Decoder, wire: &[u8]) -> Result<Frame, Error> {
    let mut frame = None;
    for &byte in wire {
        if let Some(result) = decoder.push(byte) {
            assert!(frame.is_none());
            frame = Some(result);
        }
    }
    frame.expect("wire must delimit one frame")
}

#[test]
fn hello_fixed_wire_and_crc_vector() {
    assert_eq!(crc16_ccitt_false(b"123456789"), 0x29b1);
    let mut out = [0; HELLO.len()];
    assert_eq!(hello().encode(&mut out).unwrap(), HELLO.len());
    assert_eq!(out, HELLO);
    assert_eq!(receive(&mut Decoder::new(), &HELLO), Ok(hello()));
}

#[test]
fn all_payload_lengths_and_fragmented_back_to_back_frames() {
    let mut decoder = Decoder::new();
    let mut payload = [0; MAX_PAYLOAD];
    for (index, byte) in payload.iter_mut().enumerate() {
        *byte = (index * 17) as u8;
    }
    for size in 0..=MAX_PAYLOAD {
        let frame = Frame::new(255, 0x1234_5678, 0xfedc_ba98, 0x4321, &payload[..size]).unwrap();
        let mut wire = [0; MAX_WIRE];
        let len = frame.encode(&mut wire).unwrap();
        assert_eq!(len, size + HEADER_BYTES + CRC_BYTES + 2);
        assert_eq!(wire[len - 1], 0);
        assert!(wire[..len - 1].iter().all(|&byte| byte != 0));
        for chunk in wire[..len - 1].chunks(7) {
            for &byte in chunk {
                assert_eq!(decoder.push(byte), None);
            }
        }
        assert_eq!(decoder.push(wire[len - 1]), Some(Ok(frame)));
    }
    assert_eq!(receive(&mut decoder, &HELLO), Ok(hello()));
}

#[test]
fn every_byte_value_all_zero_and_no_zero_payloads() {
    for byte in 0..=u8::MAX {
        let frame = Frame::new(2, u32::MAX, u32::MAX, u16::MAX, &[byte; MAX_PAYLOAD]).unwrap();
        let mut wire = [0; MAX_WIRE];
        assert_eq!(frame.encode(&mut wire), Ok(MAX_WIRE));
        assert_eq!(receive(&mut Decoder::new(), &wire), Ok(frame));
    }
}

#[test]
fn length_limits_and_output_buffer() {
    assert_eq!(
        Frame::new(1, 1, 2, 3, &[0; MAX_PAYLOAD + 1]),
        Err(Error::PayloadTooLong)
    );
    let mut short = [0xa5; HELLO.len() - 1];
    assert_eq!(hello().encode(&mut short), Err(Error::BufferTooSmall));
    assert_eq!(short, [0xa5; HELLO.len() - 1]);
}

#[test]
fn corrupted_crc_is_reported_then_next_frame_is_accepted() {
    let mut bad = HELLO;
    bad[bad.len() - 2] ^= 1;
    let mut decoder = Decoder::new();
    assert_eq!(receive(&mut decoder, &bad), Err(Error::Crc));
    assert_eq!(receive(&mut decoder, &HELLO), Ok(hello()));
}

#[test]
fn malformed_cobs_and_short_frame_recover() {
    let mut decoder = Decoder::new();
    assert_eq!(decoder.push(0), None);
    assert_eq!(decoder.push(0), None);
    assert_eq!(receive(&mut decoder, &[6, 1, 1, 0]), Err(Error::Malformed));
    assert_eq!(receive(&mut decoder, &[1, 0]), Err(Error::Malformed));
    assert_eq!(receive(&mut decoder, &HELLO), Ok(hello()));
}

#[test]
fn unsupported_version_and_inconsistent_length_with_valid_crc_recover() {
    let mut raw = [0; HEADER_BYTES + CRC_BYTES];
    raw[0] = VERSION + 1;
    let crc = crc16_ccitt_false(&raw[..HEADER_BYTES]);
    raw[HEADER_BYTES..].copy_from_slice(&crc.to_le_bytes());
    let mut wire = [0; MAX_WIRE];
    let len = cobs_encode(&raw, &mut wire);
    let mut decoder = Decoder::new();
    assert_eq!(receive(&mut decoder, &wire[..len]), Err(Error::Version));

    raw[0] = VERSION;
    for declared in [1, (MAX_PAYLOAD + 1) as u16] {
        raw[12..14].copy_from_slice(&declared.to_le_bytes());
        let crc = crc16_ccitt_false(&raw[..HEADER_BYTES]);
        raw[HEADER_BYTES..].copy_from_slice(&crc.to_le_bytes());
        let len = cobs_encode(&raw, &mut wire);
        assert_eq!(receive(&mut decoder, &wire[..len]), Err(Error::Length));
    }
    assert_eq!(receive(&mut decoder, &HELLO), Ok(hello()));
}

#[test]
fn oversized_frame_discards_even_valid_suffix_until_delimiter() {
    let mut decoder = Decoder::new();
    for _ in 0..MAX_WIRE + 20 {
        assert_eq!(decoder.push(1), None);
    }
    assert_eq!(receive(&mut decoder, &HELLO), Err(Error::TooLong));
    assert_eq!(decoder.push(0), None);
    assert_eq!(receive(&mut decoder, &HELLO), Ok(hello()));
}
