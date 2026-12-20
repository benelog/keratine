use crate::encode::{huffman_length, put_huffman, put_integer};
use crate::huffman;
use crate::reader::Reader;
use crate::*;

/// One header block of RFC 7541's Appendix C: its bytes, the fields it decodes to, and the dynamic table after it,
/// the newest entry first, with the table's size.
struct Example {
    block: &'static str,
    fields: &'static [(&'static str, &'static str)],
    table: &'static [(&'static str, &'static str)],
    size: usize,
}

// The examples of RFC 7541, Appendix C.2 to C.6, as the RFC prints them; a script read them from its text, and the
// hpack package for Python decodes each block to the same fields.
const EXAMPLES: [Example; 16] = [
    // RFC 7541, C.2.1.
    Example {
        block: "400a637573746f6d2d6b65790d637573746f6d2d686561646572",
        fields: &[("custom-key", "custom-header")],
        table: &[("custom-key", "custom-header")],
        size: 55,
    },
    // RFC 7541, C.2.2.
    Example {
        block: "040c2f73616d706c652f70617468",
        fields: &[(":path", "/sample/path")],
        table: &[],
        size: 0,
    },
    // RFC 7541, C.2.3.
    Example {
        block: "100870617373776f726406736563726574",
        fields: &[("password", "secret")],
        table: &[],
        size: 0,
    },
    // RFC 7541, C.2.4.
    Example {
        block: "82",
        fields: &[(":method", "GET")],
        table: &[],
        size: 0,
    },
    // RFC 7541, C.3.1.
    Example {
        block: "828684410f7777772e6578616d706c652e636f6d",
        fields: &[(":method", "GET"), (":scheme", "http"), (":path", "/"), (":authority", "www.example.com")],
        table: &[(":authority", "www.example.com")],
        size: 57,
    },
    // RFC 7541, C.3.2.
    Example {
        block: "828684be58086e6f2d6361636865",
        fields: &[(":method", "GET"), (":scheme", "http"), (":path", "/"), (":authority", "www.example.com"), ("cache-control", "no-cache")],
        table: &[("cache-control", "no-cache"), (":authority", "www.example.com")],
        size: 110,
    },
    // RFC 7541, C.3.3.
    Example {
        block: "828785bf400a637573746f6d2d6b65790c637573746f6d2d76616c7565",
        fields: &[(":method", "GET"), (":scheme", "https"), (":path", "/index.html"), (":authority", "www.example.com"), ("custom-key", "custom-value")],
        table: &[("custom-key", "custom-value"), ("cache-control", "no-cache"), (":authority", "www.example.com")],
        size: 164,
    },
    // RFC 7541, C.4.1.
    Example {
        block: "828684418cf1e3c2e5f23a6ba0ab90f4ff",
        fields: &[(":method", "GET"), (":scheme", "http"), (":path", "/"), (":authority", "www.example.com")],
        table: &[(":authority", "www.example.com")],
        size: 57,
    },
    // RFC 7541, C.4.2.
    Example {
        block: "828684be5886a8eb10649cbf",
        fields: &[(":method", "GET"), (":scheme", "http"), (":path", "/"), (":authority", "www.example.com"), ("cache-control", "no-cache")],
        table: &[("cache-control", "no-cache"), (":authority", "www.example.com")],
        size: 110,
    },
    // RFC 7541, C.4.3.
    Example {
        block: "828785bf408825a849e95ba97d7f8925a849e95bb8e8b4bf",
        fields: &[(":method", "GET"), (":scheme", "https"), (":path", "/index.html"), (":authority", "www.example.com"), ("custom-key", "custom-value")],
        table: &[("custom-key", "custom-value"), ("cache-control", "no-cache"), (":authority", "www.example.com")],
        size: 164,
    },
    // RFC 7541, C.5.1.
    Example {
        block: "4803333032580770726976617465611d4d6f6e2c203231204f637420323031332032303a31333a323120474d546e1768747470733a2f2f7777772e6578616d706c652e636f6d",
        fields: &[(":status", "302"), ("cache-control", "private"), ("date", "Mon, 21 Oct 2013 20:13:21 GMT"), ("location", "https://www.example.com")],
        table: &[("location", "https://www.example.com"), ("date", "Mon, 21 Oct 2013 20:13:21 GMT"), ("cache-control", "private"), (":status", "302")],
        size: 222,
    },
    // RFC 7541, C.5.2.
    Example {
        block: "4803333037c1c0bf",
        fields: &[(":status", "307"), ("cache-control", "private"), ("date", "Mon, 21 Oct 2013 20:13:21 GMT"), ("location", "https://www.example.com")],
        table: &[(":status", "307"), ("location", "https://www.example.com"), ("date", "Mon, 21 Oct 2013 20:13:21 GMT"), ("cache-control", "private")],
        size: 222,
    },
    // RFC 7541, C.5.3.
    Example {
        block: "88c1611d4d6f6e2c203231204f637420323031332032303a31333a323220474d54c05a04677a69707738666f6f3d4153444a4b48514b425a584f5157454f50495541585157454f49553b206d61782d6167653d333630303b2076657273696f6e3d31",
        fields: &[(":status", "200"), ("cache-control", "private"), ("date", "Mon, 21 Oct 2013 20:13:22 GMT"), ("location", "https://www.example.com"), ("content-encoding", "gzip"), ("set-cookie", "foo=ASDJKHQKBZXOQWEOPIUAXQWEOIU; max-age=3600; version=1")],
        table: &[("set-cookie", "foo=ASDJKHQKBZXOQWEOPIUAXQWEOIU; max-age=3600; version=1"), ("content-encoding", "gzip"), ("date", "Mon, 21 Oct 2013 20:13:22 GMT")],
        size: 215,
    },
    // RFC 7541, C.6.1.
    Example {
        block: "488264025885aec3771a4b6196d07abe941054d444a8200595040b8166e082a62d1bff6e919d29ad171863c78f0b97c8e9ae82ae43d3",
        fields: &[(":status", "302"), ("cache-control", "private"), ("date", "Mon, 21 Oct 2013 20:13:21 GMT"), ("location", "https://www.example.com")],
        table: &[("location", "https://www.example.com"), ("date", "Mon, 21 Oct 2013 20:13:21 GMT"), ("cache-control", "private"), (":status", "302")],
        size: 222,
    },
    // RFC 7541, C.6.2.
    Example {
        block: "4883640effc1c0bf",
        fields: &[(":status", "307"), ("cache-control", "private"), ("date", "Mon, 21 Oct 2013 20:13:21 GMT"), ("location", "https://www.example.com")],
        table: &[(":status", "307"), ("location", "https://www.example.com"), ("date", "Mon, 21 Oct 2013 20:13:21 GMT"), ("cache-control", "private")],
        size: 222,
    },
    // RFC 7541, C.6.3.
    Example {
        block: "88c16196d07abe941054d444a8200595040b8166e084a62d1bffc05a839bd9ab77ad94e7821dd7f2e6c7b335dfdfcd5b3960d5af27087f3672c1ab270fb5291f9587316065c003ed4ee5b1063d5007",
        fields: &[(":status", "200"), ("cache-control", "private"), ("date", "Mon, 21 Oct 2013 20:13:22 GMT"), ("location", "https://www.example.com"), ("content-encoding", "gzip"), ("set-cookie", "foo=ASDJKHQKBZXOQWEOPIUAXQWEOIU; max-age=3600; version=1")],
        table: &[("set-cookie", "foo=ASDJKHQKBZXOQWEOPIUAXQWEOIU; max-age=3600; version=1"), ("content-encoding", "gzip"), ("date", "Mon, 21 Oct 2013 20:13:22 GMT")],
        size: 215,
    },
];

fn hex(text: &str) -> Vec<u8> {
    let digits = text.as_bytes();
    let mut bytes = Vec::new();
    let mut i = 0;
    while i + 1 < digits.len() {
        let high = (digits[i] as char).to_digit(16).unwrap();
        let low = (digits[i + 1] as char).to_digit(16).unwrap();
        bytes.push((high * 16 + low) as u8);
        i += 2;
    }
    bytes
}

fn fields_of(pairs: &[(&str, &str)]) -> Vec<Field> {
    pairs.iter().map(|&(name, value)| Field::new(name, value)).collect()
}

fn check_table(decoder: &Decoder, example: &Example) {
    assert_eq!(decoder.table_size(), example.size);
    assert_eq!(decoder.table_len(), example.table.len());
    for (i, &(name, value)) in example.table.iter().enumerate() {
        let (entry_name, entry_value) = decoder.entry(62 + i).unwrap();
        assert_eq!(entry_name, name.as_bytes());
        assert_eq!(entry_value, value.as_bytes());
    }
}

/// Decodes `examples` in turn with one decoder, as the blocks of one connection.
fn decode_in_turn(examples: &[Example], table_size: usize) {
    let mut decoder = Decoder::with_max_table_size(table_size);
    for example in examples {
        let fields = decoder.decode(&hex(example.block)).unwrap();
        let pairs: Vec<(&[u8], &[u8])> = fields.iter().map(|field| (&field.name[..], &field.value[..])).collect();
        let expected: Vec<(&[u8], &[u8])> =
            example.fields.iter().map(|&(name, value)| (name.as_bytes(), value.as_bytes())).collect();
        assert_eq!(pairs, expected);
        check_table(&decoder, example);
    }
}

/// Encodes `examples` in turn with one encoder, and checks that each block is the RFC's.
fn encode_in_turn(examples: &[Example], table_size: usize, huffman: bool) {
    let mut encoder = Encoder::new().with_table_size(table_size).with_huffman(huffman);
    for example in examples {
        let mut block = Vec::new();
        encoder.encode(&fields_of(example.fields), &mut block);
        assert_eq!(block, hex(example.block));
        assert_eq!(encoder.table_size(), example.size);
    }
}

// ---- C.1: integers

#[test]
fn reads_the_integers_of_c_1() {
    // C.1.1: 10 with a 5-bit prefix, after three bits of flags.
    let mut reader = Reader::new(&[]);
    assert_eq!(reader.integer(0xea, 0x1f), Ok(10));
    // C.1.2: 1337 with a 5-bit prefix.
    let bytes = hex("9a0a");
    let mut reader = Reader::new(&bytes);
    assert_eq!(reader.integer(0x1f, 0x1f), Ok(1337));
    assert_eq!(reader.remaining(), 0);
    // C.1.3: 42 with an 8-bit prefix.
    let mut reader = Reader::new(&[]);
    assert_eq!(reader.integer(0x2a, 0xff), Ok(42));
}

#[test]
fn writes_the_integers_of_c_1() {
    let mut out = Vec::new();
    put_integer(&mut out, 0xe0, 0x1f, 10);
    assert_eq!(out, [0xea]);
    let mut out = Vec::new();
    put_integer(&mut out, 0x00, 0x1f, 1337);
    assert_eq!(out, hex("1f9a0a"));
    let mut out = Vec::new();
    put_integer(&mut out, 0x00, 0xff, 42);
    assert_eq!(out, [0x2a]);
}

#[test]
fn reads_back_every_integer_it_writes() {
    for max in [0x01u8, 0x0f, 0x1f, 0x3f, 0x7f, 0xff] {
        for value in [0u64, 1, 14, 15, 16, 30, 31, 127, 128, 254, 255, 256, 1337, 16383, 16384, 0xffff_ffff] {
            let mut out = Vec::new();
            put_integer(&mut out, 0, max, value);
            let mut reader = Reader::new(&out[1..]);
            assert_eq!(reader.integer(out[0], max), Ok(value));
            assert_eq!(reader.remaining(), 0);
        }
    }
}

#[test]
fn refuses_an_integer_of_more_than_five_bytes() {
    let bytes = hex("ffffffff7f");
    assert!(Reader::new(&bytes).integer(0x1f, 0x1f).is_ok());
    let bytes = hex("ffffffffff01");
    assert_eq!(Reader::new(&bytes).integer(0x1f, 0x1f), Err(HpackError::IntegerTooLong));
    let bytes = hex("ffff");
    assert_eq!(Reader::new(&bytes).integer(0x1f, 0x1f), Err(HpackError::Truncated));
}

// ---- C.2 to C.6: blocks

#[test]
fn decodes_the_fields_of_c_2() {
    for example in &EXAMPLES[0..4] {
        decode_in_turn(core::slice::from_ref(example), DEFAULT_TABLE_SIZE);
    }
    // C.2.3's field is never indexed.
    let fields = Decoder::new().decode(&hex(EXAMPLES[2].block)).unwrap();
    assert!(fields[0].sensitive);
}

#[test]
fn encodes_the_fields_of_c_2() {
    let kinds = [Indexing::Incremental, Indexing::Without, Indexing::Never, Indexing::Incremental];
    for (example, indexing) in EXAMPLES[0..4].iter().zip(kinds) {
        let mut encoder = Encoder::new().with_table_size(DEFAULT_TABLE_SIZE);
        let mut block = Vec::new();
        let (name, value) = example.fields[0];
        encoder.encode_field(name.as_bytes(), value.as_bytes(), indexing, &mut block);
        assert_eq!(block, hex(example.block));
        assert_eq!(encoder.table_size(), example.size);
    }
}

#[test]
fn decodes_the_requests_of_c_3_and_c_4() {
    decode_in_turn(&EXAMPLES[4..7], DEFAULT_TABLE_SIZE);
    decode_in_turn(&EXAMPLES[7..10], DEFAULT_TABLE_SIZE);
}

#[test]
fn encodes_the_requests_of_c_3_and_c_4() {
    encode_in_turn(&EXAMPLES[4..7], DEFAULT_TABLE_SIZE, false);
    encode_in_turn(&EXAMPLES[7..10], DEFAULT_TABLE_SIZE, true);
}

#[test]
fn decodes_the_responses_of_c_5_and_c_6() {
    decode_in_turn(&EXAMPLES[10..13], 256);
    decode_in_turn(&EXAMPLES[13..16], 256);
}

#[test]
fn encodes_the_responses_of_c_5_and_c_6() {
    encode_in_turn(&EXAMPLES[10..13], 256, false);
    encode_in_turn(&EXAMPLES[13..16], 256, true);
}

// ---- Huffman code

#[test]
fn decodes_every_byte_from_its_code() {
    let all: Vec<u8> = (0..=255u8).collect();
    let mut coded = Vec::new();
    put_huffman(&all, &mut coded);
    assert_eq!(coded.len(), huffman_length(&all));
    assert_eq!(huffman::decode(&coded), Ok(all));
    assert_eq!(huffman::decode(&[]), Ok(Vec::new()));
}

#[test]
fn refuses_bad_padding_and_eos() {
    // "a" is 00011, so 00011111 is "a" and 3 bits of padding.
    assert_eq!(huffman::decode(&[0x1f]), Ok(b"a".to_vec()));
    // Padding that isn't all ones.
    assert_eq!(huffman::decode(&[0x18]), Err(HpackError::BadHuffman));
    assert_eq!(huffman::decode(&[0x1e]), Err(HpackError::BadHuffman));
    // Padding of 8 bits or more.
    assert_eq!(huffman::decode(&[0x1f, 0xff]), Err(HpackError::BadHuffman));
    assert_eq!(huffman::decode(&[0xff]), Err(HpackError::BadHuffman));
    // EOS, 30 ones, and then 2 bits of padding.
    assert_eq!(huffman::decode(&[0xff, 0xff, 0xff, 0xff]), Err(HpackError::BadHuffman));
    // "a" and then EOS.
    assert_eq!(huffman::decode(&[0x1f, 0xff, 0xff, 0xff, 0xff]), Err(HpackError::BadHuffman));
}

// ---- What a decoder refuses

#[test]
fn refuses_an_index_past_the_table() {
    // Index 0.
    assert_eq!(Decoder::new().decode(&[0x80]), Err(HpackError::BadIndex));
    // Index 62, with an empty dynamic table.
    assert_eq!(Decoder::new().decode(&[0xbe]), Err(HpackError::BadIndex));
    // The name of index 70.
    assert_eq!(Decoder::new().decode(&hex("7f0700")), Err(HpackError::BadIndex));
    // Index 61 is the static table's last.
    assert_eq!(Decoder::new().decode(&[0xbd]).unwrap(), fields_of(&[("www-authenticate", "")]));
}

#[test]
fn refuses_a_truncated_block() {
    // A literal whose value says 13 bytes and has 3.
    assert_eq!(Decoder::new().decode(&hex("400a637573746f6d2d6b65790d637573")), Err(HpackError::Truncated));
    // A literal with no value.
    assert_eq!(Decoder::new().decode(&hex("04")), Err(HpackError::Truncated));
}

#[test]
fn keeps_the_table_within_its_limit() {
    // An update to 256 and back to 4096 is allowed; one to 4097 isn't.
    let mut decoder = Decoder::new();
    assert_eq!(decoder.decode(&hex("3fe1013fe11f")).unwrap(), Vec::new());
    assert_eq!(Decoder::new().decode(&hex("3fe21f")), Err(HpackError::TableSizeTooLarge));
    // An update after a field.
    assert_eq!(Decoder::new().decode(&hex("823fe101")), Err(HpackError::LateSizeUpdate));
    // An entry larger than the table empties it.
    let mut decoder = Decoder::with_max_table_size(64);
    decoder.decode(&hex("410f7777772e6578616d706c652e636f6d")).unwrap();
    assert_eq!(decoder.table_size(), 57);
    // :authority and 23 bytes weigh 65.
    let fields = decoder.decode(&hex("411768747470733a2f2f7777772e6578616d706c652e636f6d")).unwrap();
    assert_eq!(fields, fields_of(&[(":authority", "https://www.example.com")]));
    assert_eq!(decoder.table_len(), 0);
}

#[test]
fn evicts_to_fit_a_smaller_table() {
    let mut decoder = Decoder::new();
    decoder.decode(&hex(EXAMPLES[4].block)).unwrap();
    decoder.decode(&hex(EXAMPLES[5].block)).unwrap();
    assert_eq!(decoder.table_size(), 110);
    // An update to 60 evicts the oldest, :authority, and leaves cache-control.
    decoder.decode(&hex("3f1d")).unwrap();
    assert_eq!(decoder.table_size(), 53);
    assert_eq!(decoder.entry(62), Some((&b"cache-control"[..], &b"no-cache"[..])));
    assert_eq!(decoder.entry(63), None);
    // And one to 0 empties the table.
    decoder.decode(&[0x20]).unwrap();
    assert_eq!(decoder.table_len(), 0);
}

#[test]
fn fills_a_table_of_64_kib_and_evicts_through_it() {
    // Each entry is the name `x` and a value of four digits, 37 bytes with its 32, so 64 KiB holds 1771 of them.
    const HELD: usize = 65536 / 37;
    const ADDED: usize = 4000;
    let mut decoder = Decoder::with_max_table_size(65536);
    let mut number = 0;
    while number < ADDED {
        // A block of 100 literals with incremental indexing and a new name (RFC 7541, 6.2.1).
        let mut block = Vec::new();
        for _ in 0..100 {
            block.extend_from_slice(&[0x40, 0x01, b'x', 0x04]);
            block.extend_from_slice(format!("{number:04}").as_bytes());
            number += 1;
        }
        assert_eq!(decoder.decode(&block).unwrap().len(), 100);
        assert_eq!(decoder.table_len(), number.min(HELD));
        assert_eq!(decoder.table_size(), 37 * number.min(HELD));
    }
    // Every entry of the first full table has been evicted, the oldest first, and index 62 + k is the k-th newest.
    for k in 0..HELD {
        let value = format!("{:04}", ADDED - 1 - k);
        assert_eq!(decoder.entry(62 + k), Some((&b"x"[..], value.as_bytes())));
    }
    assert_eq!(decoder.entry(62 + HELD), None);
    // A size update to 0 evicts all that are left.
    decoder.decode(&[0x20]).unwrap();
    assert_eq!(decoder.table_len(), 0);
    assert_eq!(decoder.table_size(), 0);
}

/// A decoder that has decoded C.3.1 and then had its limit lowered to 100.
fn lowered() -> Decoder {
    let mut decoder = Decoder::new();
    decoder.decode(&hex(EXAMPLES[4].block)).unwrap();
    decoder.set_max_table_size(100);
    decoder
}

#[test]
fn needs_an_update_after_its_limit_falls() {
    assert_eq!(lowered().table_size(), 57);
    assert_eq!(lowered().decode(&[0x82]), Err(HpackError::MissingSizeUpdate));
    assert_eq!(lowered().decode(&[]), Err(HpackError::MissingSizeUpdate));
    // An update to 120 is above the new limit.
    assert_eq!(lowered().decode(&hex("3f5982")), Err(HpackError::TableSizeTooLarge));
    let mut decoder = lowered();
    assert_eq!(decoder.decode(&hex("3f4582")).unwrap(), fields_of(&[(":method", "GET")]));
    // Later blocks need none.
    assert_eq!(decoder.decode(&[0x82]).unwrap(), fields_of(&[(":method", "GET")]));
}

#[test]
fn refuses_a_list_over_its_limit() {
    // :method GET weighs 42, so two of them are 84.
    let mut decoder = Decoder::new();
    decoder.set_max_header_list_size(84);
    assert_eq!(decoder.decode(&[0x82, 0x82]).unwrap().len(), 2);
    assert_eq!(decoder.decode(&[0x82, 0x82, 0x82]), Err(HpackError::ListTooLarge));
}

#[test]
fn refuses_every_block_after_an_error() {
    let mut decoder = Decoder::new();
    assert_eq!(decoder.decode(&[0x80]), Err(HpackError::BadIndex));
    assert_eq!(decoder.decode(&[0x82]), Err(HpackError::Failed));
}

// ---- What an encoder chooses

#[test]
fn signals_a_smaller_table_in_the_next_block() {
    let mut encoder = Encoder::new().with_table_size(4096);
    let mut decoder = Decoder::new();
    let fields = fields_of(&[("custom-key", "custom-value")]);
    let mut block = Vec::new();
    encoder.encode(&fields, &mut block);
    assert_eq!(decoder.decode(&block).unwrap(), fields);
    // The peer lowers its limit to 0 and then raises it to 4096: the block says 0, then 4096.
    encoder.set_max_table_size(0);
    decoder.set_max_table_size(0);
    encoder.set_max_table_size(4096);
    decoder.set_max_table_size(4096);
    let mut block = Vec::new();
    encoder.encode(&fields, &mut block);
    assert_eq!(&block[..4], &hex("203fe11f")[..]);
    assert_eq!(decoder.decode(&block).unwrap(), fields);
    assert_eq!(decoder.table_size(), encoder.table_size());
}

#[test]
fn sends_sensitive_fields_as_never_indexed() {
    let mut encoder = Encoder::new().with_table_size(4096);
    let fields = vec![Field::sensitive("authorization", "secret")];
    let mut block = Vec::new();
    encoder.encode(&fields, &mut block);
    assert_eq!(block[0], 0x10 | 0x0f);
    assert_eq!(encoder.table_size(), 0);
    assert_eq!(Decoder::new().decode(&block).unwrap(), fields);
}

#[test]
fn round_trips_with_no_table_and_no_huffman() {
    let fields = fields_of(&[(":method", "GET"), (":path", "/x"), ("user-agent", "kera"), ("x-a", "b")]);
    let mut encoder = Encoder::new();
    let mut decoder = Decoder::new();
    for _ in 0..3 {
        let mut block = Vec::new();
        encoder.encode(&fields, &mut block);
        assert_eq!(decoder.decode(&block).unwrap(), fields);
    }
    assert_eq!(decoder.table_size(), 0);
}

#[test]
fn a_larger_decoder_reads_a_smaller_encoders_blocks() {
    // C.5's encoder has a table of 256 bytes, and sends no size update to a decoder of 4096, which evicts later.
    for examples in [&EXAMPLES[10..13], &EXAMPLES[13..16]] {
        let mut decoder = Decoder::new();
        for example in examples {
            let fields = decoder.decode(&hex(example.block)).unwrap();
            assert_eq!(fields, fields_of(example.fields));
        }
        assert!(decoder.table_size() > examples[2].size);
    }
}
