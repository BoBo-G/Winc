//! 编码识别与解码的测试：BOM、不带 BOM 的 UTF-16、合法与损坏的 UTF-8、按地区猜测旧编码、无法
//! 表示的字符。

use super::*;

/// 不带 BOM 的 UTF-16 按 NUL 的位置认出字节序，可以夹着中文。解码后不是文字的不认。
#[test]
fn utf16_without_a_bom_is_recognized_by_its_nuls() {
    let unmarked = |text: &str, encoding| encode(text, encoding).unwrap()[2..].to_vec();
    for encoding in [Encoding::Utf16Le, Encoding::Utf16Be] {
        for text in ["plain ok\n", "12:00 一处错误 [E] failed\n"] {
            let bytes = unmarked(text, encoding);
            assert_eq!(utf16_unmarked(&bytes), Some(encoding));
            assert!(utf16_text(&bytes) && !crate::looks_binary(&bytes));
            let decoded = decode(&bytes);
            assert_eq!((decoded.encoding, decoded.text.as_ref()), (encoding, text));
        }
    }
    assert_eq!(utf16_unmarked(b"\x01\0\x02\0\x03\0"), None);
    assert_eq!(utf16_unmarked(b"abc"), None);
    assert_eq!(utf16_unmarked(&[1, 0, 2]), None);
    assert_eq!(utf16_unmarked(b"MZ\x90\x00\x03\x00\x00\x00"), None);
    assert!(crate::looks_binary(b"MZ\x90\x00\x03\x00\x00\x00"));
    // 夹着成段 NUL 的日志是文字，以 NUL 分隔的列表不是。
    assert!(!crate::looks_binary(&[b"start\n", &[0; 64][..]].concat()));
    assert!(crate::looks_binary(b"a.txt\0b.txt\0c\n"));
}

/// 编码时保留相同显示行各自不同的 Unicode 转义写法。
#[test]
fn unicode_escape_saving_preserves_duplicate_line_spellings() {
    let original = "greeting=\\u4F60\ngreeting=\\u4f60\n";
    let (shown, encoding, origin) = unicode_escapes_view(original, Encoding::Utf8, None).unwrap();
    assert_eq!(
        encode_with(&shown, encoding, Some(&origin)).unwrap(),
        original.as_bytes()
    );
}

#[test]
fn legacy_encodings_are_guessed_and_written_back() {
    let samples = [
        (
            "你好，世界。这是一段用来猜编码的中文，里面有足够多的汉字。\n",
            encoding_rs::GBK,
        ),
        (
            "這是一段繁體中文的文字，用來測試編碼的猜測是否正確。\n",
            encoding_rs::BIG5,
        ),
        (
            "これは日本語の文章です。エンコーディングを推測します。\n",
            encoding_rs::SHIFT_JIS,
        ),
        (
            "Ceci est un texte français avec des accents : é, è, à, ç.\n",
            encoding_rs::WINDOWS_1252,
        ),
    ];
    for (text, codec) in samples {
        let (bytes, _, errors) = codec.encode(text);
        assert!(!errors);
        let decoded = decode(&bytes);
        let Encoding::Legacy(guess) = decoded.encoding else {
            panic!("{text} 没认出来：{:?}", decoded.encoding);
        };
        assert_eq!(decoded.text, text, "{}", guess.name());
        // 写回后与原字节完全一致。
        assert_eq!(
            encode(&decoded.text, decoded.encoding).unwrap(),
            bytes.as_ref()
        );
    }
}

#[test]
fn streaming_detection_matches_whole_file_at_character_boundaries() {
    use std::io::{Read, Seek, Write};

    let mut file = winc_backend::local::scratch_file(&std::env::temp_dir()).unwrap();
    let mut unmarked = Encoding::Utf16Be
        .encode(&"ASCII heading\r\n".repeat(100))
        .unwrap();
    unmarked.drain(..2);
    let mut broken_wide = Encoding::Utf16Le.encode("好😀").unwrap();
    broken_wide.pop();
    let mut utf8 = vec![b'a'; DETECT_SAMPLE - 1];
    utf8.extend_from_slice("😀终".as_bytes());
    let mut damaged = UTF8_BOM.to_vec();
    damaged.extend_from_slice(b"a\xffb");
    let mut mostly = vec![0xff; 16];
    mostly.extend_from_slice("中".repeat(DETECT_SAMPLE).as_bytes());
    // 最后 8 个双字节字符恰好达到只读阈值，第一个字符跨块。
    let mut boundary = vec![b'a'; DETECT_SAMPLE - 2];
    boundary.push(0x80);
    boundary.extend_from_slice("é".repeat(8).as_bytes());
    assert!(decode(&boundary).lossy());
    for bytes in [unmarked, broken_wide, utf8, damaged, mostly, boundary] {
        file.set_len(0).unwrap();
        file.rewind().unwrap();
        file.write_all(&bytes).unwrap();
        let expected = decode(&bytes);
        let handle = file.try_clone().unwrap().into();
        let dir = std::env::temp_dir();
        let result =
            decode_file(&handle, bytes.len() as u64, None, false, &dir, &|| Ok(())).unwrap();
        assert_eq!(result.encoding, expected.encoding);
        let text = match result.copy {
            Some(mut copy) => {
                let mut text = String::new();
                copy.read_to_string(&mut text).unwrap();
                text.strip_prefix('\u{feff}').unwrap().to_owned()
            }
            None => String::from_utf8_lossy(bytes.strip_prefix(&UTF8_BOM).unwrap_or(&bytes))
                .into_owned(),
        };
        assert_eq!(text, expected.text);
    }
}

#[test]
fn fallback_encodings_prevent_short_legacy_misdetection_and_keep_utf8_priority() {
    let (gbk_bytes, _, _) = encoding_rs::GBK.encode("你好");
    let decoded = decode_with_fallbacks(&gbk_bytes, None, &[encoding_rs::GB18030]);
    assert_eq!(decoded.encoding, Encoding::Legacy(encoding_rs::GB18030));
    assert_eq!(decoded.text, "你好");

    // 首个候选解码失败时顺延尝试下一个候选编码（Shift_JIS 无法无损解出 GB18030 字节）。
    let (gb_only, _, _) = encoding_rs::GB18030.encode("𠀀中文");
    let ordered = decode_with_fallbacks(
        &gb_only,
        None,
        &[encoding_rs::SHIFT_JIS, encoding_rs::GB18030],
    );
    assert_eq!(ordered.encoding, Encoding::Legacy(encoding_rs::GB18030));
    assert_eq!(ordered.text, "𠀀中文");

    // 合法 UTF-8 始终优先于回退编码。
    let utf8 = "你好".as_bytes();
    let decoded_utf8 = decode_with_fallbacks(utf8, None, &[encoding_rs::GB18030]);
    assert_eq!(decoded_utf8.encoding, Encoding::Utf8);
    assert_eq!(decoded_utf8.text, "你好");
}

#[test]
fn gbk_fallback_keeps_four_byte_characters_writable() {
    use std::io::Read;

    let fallbacks = [encoding_rs::GBK, encoding_rs::GB18030];
    for (text, codec) in [
        ("你好1€2", encoding_rs::GBK),
        ("中文𠀀\r\n", encoding_rs::GB18030),
        ("中文☃", encoding_rs::GB18030),
    ] {
        let bytes = Encoding::Legacy(codec).encode(text).unwrap();
        let decoded = decode_with_fallbacks(&bytes, None, &fallbacks);
        assert_eq!(decoded.text, text);
        assert_eq!(decoded.encoding.encode(&decoded.text).unwrap(), bytes);
        assert_eq!(decoded.encoding, Encoding::Legacy(codec));

        // 每块一个字节，首字节和后面的数字总在不同块里。
        let read = |at: u64, buf: &mut [u8]| (&bytes[at as usize..]).read(buf);
        let streamed =
            large::stream_fallback(encoding_rs::GBK, bytes.len() as u64, &mut [0], &read).unwrap();
        assert_eq!(streamed, Some(decoded.encoding));
    }
}
