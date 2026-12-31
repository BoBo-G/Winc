//! 帧和编解码：往返一致，以及对不合约定的输入的拒绝。

use super::*;

#[test]
fn malformed_frames_are_rejected() {
    // 长度小于头部、超过上限：协议错误，不按该长度分配内存。
    for len in [0u32, 4, MAX_FRAME as u32 + 1, u32::MAX] {
        let mut bytes = len.to_le_bytes().to_vec();
        bytes.extend_from_slice(&[0; 16]);
        let error = read_frame(&mut bytes.as_slice()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{len}");
    }
    // 帧未读完对方就关闭。
    let mut bytes = Vec::new();
    write_frame(&mut bytes, kind::OK, 1, b"abcdef").unwrap();
    for cut in [1, 3, 6, bytes.len() - 1] {
        let error = read_frame(&mut &bytes[..cut]).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof, "{cut}");
    }
    // 载荷超过上限时不写出。
    let mut out = Vec::new();
    let error = write_frame(&mut out, kind::OK, 1, &vec![0; MAX_FRAME]).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert!(out.is_empty());
    write_frame(&mut out, kind::OK, 1, &vec![0; MAX_READ as usize + 16]).unwrap();
}

#[test]
fn compressed_writes_preserve_the_entire_payload_or_reject_the_frame() {
    let bytes = vec![b'x'; MAX_FRAME - HEADER];
    let (code, packed) = encode(true, kind::SAVE_DATA, &bytes);
    assert_eq!(code, kind::ZLIB);
    let frame = |payload| Frame {
        kind: code,
        id: 17,
        payload,
    };
    let decoded = frame(packed.to_vec()).decode(true).unwrap();
    assert_eq!((decoded.kind, decoded.id), (kind::SAVE_DATA, 17));
    assert_eq!(decoded.payload, bytes);
    assert!(frame(packed.to_vec()).decode(false).is_err());

    for wrong in [bytes.len() - 1, bytes.len() + 1, u32::MAX as usize] {
        let mut invalid = packed.to_vec();
        invalid[1..5].copy_from_slice(&(wrong as u32).to_le_bytes());
        assert!(frame(invalid).decode(true).is_err());
    }
    let mut corrupt = packed.to_vec();
    *corrupt.last_mut().unwrap() ^= 1;
    assert!(frame(corrupt).decode(true).is_err());
    let mut extra = packed.to_vec();
    extra.push(0);
    assert!(frame(extra).decode(true).is_err());
    assert!(
        frame(packed[..packed.len() - 1].to_vec())
            .decode(true)
            .is_err()
    );
    assert_eq!(encode(true, kind::ANSWER, &bytes).0, kind::ANSWER);

    // 文本头通过采样，后续数据难以压缩。编码器已输出部分内容时也要完整回退。
    let mut bytes = vec![b'a'; 128 << 10];
    let mut state = 1u32;
    for byte in &mut bytes[MIN_BYTES..] {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *byte = (state >> 24) as u8;
    }
    let (code, data) = encode(true, kind::SAVE_DATA, &bytes);
    assert_eq!(code, kind::SAVE_DATA);
    assert_eq!(data.as_ref(), bytes);
}

#[test]
fn fields_are_read_back_in_the_order_they_were_written() {
    let payload = Writer::default()
        .u8(9)
        .u32(0xDEAD_BEEF)
        .u64(u64::MAX - 1)
        .bytes(b"/tmp/\xFFname")
        .bytes(b"")
        .finish();
    let mut input = Reader::new(&payload);
    assert_eq!(input.u8().unwrap(), 9);
    assert_eq!(input.u32().unwrap(), 0xDEAD_BEEF);
    assert_eq!(input.u64().unwrap(), u64::MAX - 1);
    assert_eq!(input.bytes().unwrap(), b"/tmp/\xFFname");
    assert_eq!(input.bytes().unwrap(), b"");
    input.finish().unwrap();

    // 字段不完整、字节串的长度超出载荷、读完后还有剩余：都是协议错误。
    assert!(Reader::new(&payload[..3]).u32().is_err());
    assert!(Reader::new(&[5, 0, 0, 0, b'a']).bytes().is_err());
    let mut input = Reader::new(&payload);
    input.u8().unwrap();
    assert!(input.finish().is_err());
}
