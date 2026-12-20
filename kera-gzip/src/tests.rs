use crate::{crc32, deflate, gzip};

// A strict inflater, for the tests alone: it refuses whatever RFC 1951 doesn't allow, and codes that aren't complete.

struct Reader<'a> {
    data: &'a [u8],
    /// The next bit, counted from the start of the data.
    bit: usize,
}

impl<'a> Reader<'a> {
    fn bits(&mut self, count: u32) -> Result<u32, &'static str> {
        let mut value = 0;
        for i in 0..count {
            let byte = *self.data.get(self.bit / 8).ok_or("the data ends inside a block")?;
            value |= ((byte >> (self.bit % 8)) as u32 & 1) << i;
            self.bit += 1;
        }
        Ok(value)
    }

    /// Skips to the next byte; the bits skipped have to be 0, as this crate writes them.
    fn align(&mut self) -> Result<(), &'static str> {
        while self.bit % 8 != 0 {
            if self.bits(1)? != 0 {
                return Err("padding that isn't zero");
            }
        }
        Ok(())
    }
}

/// A canonical Huffman code, decoded a bit at a time.
struct Decoder {
    /// How many symbols have each length.
    counts: [u32; 16],
    /// The symbols in the order of their codes.
    symbols: Vec<usize>,
}

impl Decoder {
    fn new(lengths: &[u8], must_be_complete: bool) -> Result<Decoder, &'static str> {
        let mut counts = [0u32; 16];
        for &length in lengths {
            if length > 15 {
                return Err("a code length over 15");
            }
            counts[length as usize] += 1;
        }
        counts[0] = 0;
        let mut space = 1i64;
        for length in 1..16 {
            space = space * 2 - counts[length] as i64;
            if space < 0 {
                return Err("an over-full code");
            }
        }
        if must_be_complete && space != 0 {
            return Err("a code that isn't complete");
        }
        let mut symbols = Vec::new();
        for length in 1..16u8 {
            for (symbol, &its_length) in lengths.iter().enumerate() {
                if its_length == length {
                    symbols.push(symbol);
                }
            }
        }
        Ok(Decoder { counts, symbols })
    }

    fn symbol(&self, reader: &mut Reader) -> Result<usize, &'static str> {
        let mut code = 0u32;
        let mut first = 0u32;
        let mut index = 0u32;
        for length in 1..16 {
            code |= reader.bits(1)?;
            let count = self.counts[length];
            if code < first + count {
                return Ok(self.symbols[(index + code - first) as usize]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err("a code that no symbol has")
    }
}

const LENGTH_BASE: [usize; 29] =
    [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LENGTH_EXTRA: [u32; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DISTANCE_BASE: [usize; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145,
    8193, 12289, 16385, 24577,
];
const DISTANCE_EXTRA: [u32; 30] =
    [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];
const ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];

/// What a stream holds: its bytes, how many blocks of each type (stored, fixed, dynamic), and the longest match and
/// distance.
struct Inflated {
    bytes: Vec<u8>,
    blocks: [usize; 3],
    longest: usize,
    furthest: usize,
    /// How many bytes of the input the stream took.
    consumed: usize,
}

fn inflate(data: &[u8]) -> Result<Inflated, &'static str> {
    let mut reader = Reader { data, bit: 0 };
    let mut result = Inflated { bytes: Vec::new(), blocks: [0; 3], longest: 0, furthest: 0, consumed: 0 };
    loop {
        let last = reader.bits(1)? == 1;
        let kind = reader.bits(2)? as usize;
        match kind {
            0 => stored(&mut reader, &mut result)?,
            1 => {
                let mut lengths = vec![8u8; 288];
                for symbol in 144..256 {
                    lengths[symbol] = 9;
                }
                for symbol in 256..280 {
                    lengths[symbol] = 7;
                }
                let literals = Decoder::new(&lengths, true)?;
                let distances = Decoder::new(&[5u8; 32], true)?;
                compressed(&mut reader, &mut result, &literals, &distances)?;
            }
            2 => {
                let (literals, distances) = dynamic_codes(&mut reader)?;
                compressed(&mut reader, &mut result, &literals, &distances)?;
            }
            _ => return Err("block type 3"),
        }
        result.blocks[kind] += 1;
        if last {
            break;
        }
    }
    reader.align()?;
    result.consumed = reader.bit / 8;
    Ok(result)
}

fn stored(reader: &mut Reader, result: &mut Inflated) -> Result<(), &'static str> {
    reader.align()?;
    let length = reader.bits(16)?;
    if reader.bits(16)? != !length & 0xffff {
        return Err("a stored block whose lengths disagree");
    }
    for _ in 0..length {
        result.bytes.push(reader.bits(8)? as u8);
    }
    Ok(())
}

fn dynamic_codes(reader: &mut Reader) -> Result<(Decoder, Decoder), &'static str> {
    let literal_count = reader.bits(5)? as usize + 257;
    let distance_count = reader.bits(5)? as usize + 1;
    let length_count = reader.bits(4)? as usize + 4;
    if literal_count > 286 || distance_count > 30 {
        return Err("too many codes");
    }
    let mut length_lengths = [0u8; 19];
    for i in 0..length_count {
        length_lengths[ORDER[i]] = reader.bits(3)? as u8;
    }
    let length_code = Decoder::new(&length_lengths, true)?;
    let mut lengths: Vec<u8> = Vec::new();
    while lengths.len() < literal_count + distance_count {
        let symbol = length_code.symbol(reader)?;
        let (value, repeat) = match symbol {
            0..=15 => (symbol as u8, 1),
            16 => (*lengths.last().ok_or("a repeat with nothing before it")?, 3 + reader.bits(2)?),
            17 => (0, 3 + reader.bits(3)?),
            _ => (0, 11 + reader.bits(7)?),
        };
        for _ in 0..repeat {
            lengths.push(value);
        }
    }
    if lengths.len() != literal_count + distance_count {
        return Err("a run past the last code length");
    }
    if lengths[256] == 0 {
        return Err("no code for the end of the block");
    }
    let literals = Decoder::new(&lengths[..literal_count], true)?;
    let distances = Decoder::new(&lengths[literal_count..], true)?;
    Ok((literals, distances))
}

fn compressed(
    reader: &mut Reader,
    result: &mut Inflated,
    literals: &Decoder,
    distances: &Decoder,
) -> Result<(), &'static str> {
    loop {
        let symbol = literals.symbol(reader)?;
        if symbol < 256 {
            result.bytes.push(symbol as u8);
            continue;
        }
        if symbol == 256 {
            return Ok(());
        }
        if symbol > 285 {
            return Err("a length symbol over 285");
        }
        let length = LENGTH_BASE[symbol - 257] + reader.bits(LENGTH_EXTRA[symbol - 257])? as usize;
        let symbol = distances.symbol(reader)?;
        if symbol > 29 {
            return Err("a distance symbol over 29");
        }
        let distance = DISTANCE_BASE[symbol] + reader.bits(DISTANCE_EXTRA[symbol])? as usize;
        if distance > result.bytes.len() {
            return Err("a distance before the start");
        }
        for _ in 0..length {
            let byte = result.bytes[result.bytes.len() - distance];
            result.bytes.push(byte);
        }
        result.longest = result.longest.max(length);
        result.furthest = result.furthest.max(distance);
    }
}

/// Unpacks a gzip member as this crate writes it, checking every field.
fn gunzip(data: &[u8]) -> Result<Inflated, &'static str> {
    if data.len() < 18 {
        return Err("too short for a gzip member");
    }
    if data[..10] != [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff] {
        return Err("another header than this crate writes");
    }
    let inflated = inflate(&data[10..])?;
    let trailer = &data[10 + inflated.consumed..];
    if trailer.len() != 8 {
        return Err("the trailer isn't eight bytes");
    }
    let crc = u32::from_le_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
    let size = u32::from_le_bytes([trailer[4], trailer[5], trailer[6], trailer[7]]);
    if crc != crc32(&inflated.bytes) {
        return Err("the CRC is another");
    }
    if size != inflated.bytes.len() as u32 {
        return Err("the size is another");
    }
    Ok(inflated)
}

/// Compresses both ways and checks that each gives the input back and the same stream; returns the gzip side.
fn round_trip(input: &[u8]) -> Inflated {
    let raw = deflate(input);
    let from_raw = inflate(&raw).unwrap();
    assert_eq!(from_raw.consumed, raw.len());
    assert!(from_raw.bytes == input);
    let packed = gzip(input);
    assert!(packed[10..packed.len() - 8] == raw[..]);
    let inflated = gunzip(&packed).unwrap();
    assert!(inflated.bytes == input);
    inflated
}

/// Xorshift: bytes that look random and are the same in every run.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn bytes(&mut self, count: usize) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(count);
        for _ in 0..count {
            bytes.push((self.next() >> 24) as u8);
        }
        bytes
    }

    fn below(&mut self, limit: usize) -> usize {
        (self.next() >> 11) as usize % limit
    }
}

const TEXT: &str = "<li class=\"entry\"><a href=\"/til/2026/rattle\">Rattle proves memory safety</a> \
    <time datetime=\"2026-12-20\">20 December 2026</time></li>\n";

fn text(count: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    for i in 0..count {
        bytes.extend_from_slice(TEXT.as_bytes());
        bytes.extend_from_slice(i.to_string().as_bytes());
    }
    bytes
}

/// The bytes of a hex string, for the vectors below.
fn hex(text: &str) -> Vec<u8> {
    let digits = text.as_bytes();
    let mut bytes = Vec::new();
    for pair in digits.chunks(2) {
        let value = |digit: u8| (digit as char).to_digit(16).unwrap() as u8;
        bytes.push(value(pair[0]) << 4 | value(pair[1]));
    }
    bytes
}

/// Streams that zlib 1.3.1 wrote, through Python's `zlib.compressobj(level, zlib.DEFLATED, -15)`, so that the
/// inflater above is checked against another writer than this crate: a fixed block at level 6, a dynamic block at
/// level 9, and a stored block at level 0.
#[test]
fn the_inflater_reads_what_zlib_wrote() {
    let fixed = inflate(&hex("cb48cdc9c9d751c840a1caf38b725200")).unwrap();
    assert!(fixed.bytes == b"hello, hello, hello, world");
    assert_eq!(fixed.blocks, [0, 1, 0]);

    let mut list = Vec::new();
    for i in 0..40 {
        list.extend_from_slice(format!("<li class=\"entry\">item {} of the list, with some text that repeats</li>\n", i).as_bytes());
    }
    assert_eq!(list.len(), 2870);
    let dynamic = inflate(&hex(concat!(
        "add64d0ac2400c86e1bda7085d0b9ac45f187b9722231d985ae904d4dbeb01dc08ef3af0ae1e3e926a916b1d5abb74f91ecbbbeb4be4",
        "49b632df24c62cb5b458cbb3c4286d9eb2447ec5f730842cf991876869534bbf4abf33ca648cc93893d931993d93393099239339319933",
        "c48f620c395608b2429215a2ac906585302ba45921ce0a7936c8b351bb0c7936c8b3419e0df26c9067833c1be4d920cf0e7976c8b3538f",
        "06e4d921cf0e7976c8b3439e1df2ecff7afe00",
    )))
    .unwrap();
    assert!(dynamic.bytes == list);
    assert_eq!(dynamic.blocks, [0, 0, 1]);
    // This crate's own stream for the same text unpacks to it as well.
    round_trip(&list);

    let stored = inflate(&hex("010600f9ff73746f726564")).unwrap();
    assert!(stored.bytes == b"stored");
    assert_eq!(stored.blocks, [1, 0, 0]);
}

/// The values of the CRC-32 that gzip uses (RFC 1952, section 8): `123456789` gives the check value of CRC-32/ISO-HDLC
/// in Greg Cook's catalogue of parametrised CRC algorithms, and the others are what zlib's `crc32` gives.
#[test]
fn crc32_of_known_inputs() {
    assert_eq!(crc32(b""), 0);
    assert_eq!(crc32(b"a"), 0xe8b7be43);
    assert_eq!(crc32(b"123456789"), 0xcbf43926);
    assert_eq!(crc32(b"The quick brown fox jumps over the lazy dog"), 0x414fa339);
}

#[test]
fn empty_input_is_one_empty_fixed_block() {
    assert_eq!(deflate(b""), [0x03, 0x00]);
    assert_eq!(gzip(b""), [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff, 0x03, 0x00, 0, 0, 0, 0, 0, 0, 0, 0]);
    let inflated = round_trip(b"");
    assert_eq!(inflated.blocks, [0, 1, 0]);
}

#[test]
fn the_same_input_gives_the_same_bytes() {
    let input = text(50);
    assert!(gzip(&input) == gzip(&input));
}

#[test]
fn short_inputs_round_trip() {
    round_trip(b"a");
    round_trip(b"ab");
    round_trip(b"abc");
    round_trip(b"aaa");
    round_trip(b"aaaa");
    round_trip(b"abcabcabcabc");
    round_trip(b"hello, hello, hello, world");
    for byte in 0..=255u8 {
        round_trip(&[byte]);
        round_trip(&[byte, byte]);
        round_trip(&[byte, byte, byte, byte, byte]);
    }
}

#[test]
fn every_length_up_to_600_round_trips() {
    let mut random = Random(0x9e3779b97f4a7c15);
    let noise = random.bytes(600);
    let words = text(5);
    for length in 0..600 {
        round_trip(&noise[..length]);
        round_trip(&words[..length]);
        round_trip(&vec![b'x'; length]);
    }
}

#[test]
fn text_becomes_a_dynamic_block_and_much_smaller() {
    let input = text(200);
    let inflated = round_trip(&input);
    assert_eq!(inflated.blocks, [0, 0, 1]);
    assert!(gzip(&input).len() * 10 < input.len());
}

#[test]
fn a_short_text_becomes_a_fixed_block() {
    let inflated = round_trip(b"abcabcabcabcabcabc, abcabcabcabcabcabc");
    assert_eq!(inflated.blocks, [0, 1, 0]);
}

#[test]
fn random_bytes_become_stored_blocks() {
    let mut random = Random(42);
    let input = random.bytes(1000);
    let inflated = round_trip(&input);
    assert_eq!(inflated.blocks, [1, 0, 0]);
    // The header, the trailer and five bytes of a stored block.
    assert_eq!(gzip(&input).len(), input.len() + 23);
}

#[test]
fn many_random_bytes_cost_five_bytes_a_block() {
    let mut random = Random(7);
    let input = random.bytes(200_000);
    let inflated = round_trip(&input);
    assert_eq!(inflated.blocks[1] + inflated.blocks[2], 0);
    assert!(inflated.blocks[0] >= 200_000 / 16384);
    assert!(gzip(&input).len() <= input.len() + 18 + 5 * inflated.blocks[0]);
}

#[test]
fn stored_blocks_split_at_65535_bytes() {
    use crate::bits::BitWriter;
    use crate::block::{stored_cost, write_stored};
    let mut random = Random(11);
    let noise = random.bytes(65535 * 3 + 2);
    for length in [0, 1, 65534, 65535, 65536, 65535 * 2 - 1, 65535 * 2, 65535 * 2 + 1, 65535 * 3 + 2] {
        // After 0 to 3 empty fixed blocks of 10 bits, so that the padding differs.
        for before in 0..4 {
            let mut writer = BitWriter::new(Vec::new());
            for _ in 0..before {
                writer.put(2, 10);
            }
            write_stored(&mut writer, &noise[..length], true);
            let stream = writer.finish();
            let inflated = inflate(&stream).unwrap();
            assert_eq!(inflated.consumed, stream.len());
            assert!(inflated.bytes == noise[..length]);
            assert_eq!(inflated.blocks, [((length + 65534) / 65535).max(1), before, 0]);
        }
        // What the choice of a block's form takes a stored block to cost is what it costs.
        for used in 0..8 {
            let mut writer = BitWriter::new(Vec::new());
            writer.put(0, used);
            let cost = stored_cost(&noise[..length], writer.bits_in_last_byte());
            write_stored(&mut writer, &noise[..length], false);
            assert_eq!(writer.finish().len() as u64 * 8, used as u64 + cost);
        }
    }
}

#[test]
fn a_stored_block_after_any_number_of_bits() {
    // Text of varying length ends its block at varying bits of a byte, and the noise after it is stored.
    let mut random = Random(19);
    let noise = random.bytes(70_000);
    let mut stored = 0;
    for count in 1..17 {
        let mut input = text(300 + count);
        input.truncate(input.len() - count % 7);
        input.extend_from_slice(&noise);
        input.extend_from_slice(&text(300));
        let inflated = round_trip(&input);
        assert!(inflated.blocks[2] >= 2);
        stored += inflated.blocks[0];
    }
    assert!(stored >= 16);
}

#[test]
fn all_the_same_byte() {
    for length in [1, 2, 3, 4, 257, 258, 259, 260, 261, 1000, 32768, 32769, 65536, 70_000, 300_000] {
        let inflated = round_trip(&vec![0u8; length]);
        if length >= 260 {
            assert_eq!(inflated.longest, 258);
            assert_eq!(inflated.furthest, 1);
        }
    }
    // A megabyte of one byte takes about a kilobyte.
    assert!(gzip(&vec![b'z'; 1 << 20]).len() < 1200);
}

#[test]
fn a_pattern_of_two_bytes() {
    let mut input = Vec::new();
    for _ in 0..100_000 {
        input.extend_from_slice(b"ab");
    }
    let inflated = round_trip(&input);
    assert_eq!(inflated.longest, 258);
    assert_eq!(inflated.furthest, 2);
    assert!(gzip(&input).len() < 600);
}

#[test]
fn matches_at_the_full_distance() {
    let mut random = Random(3);
    let phrase = random.bytes(300);
    for gap in [32768 - 300 - 2, 32768 - 300 - 1, 32768 - 300, 32768 - 300 + 1, 32768 - 300 + 2] {
        // The phrase, then noise that doesn't hold it, then the phrase again: its second copy starts `300 + gap`
        // after its first.
        let mut input = phrase.clone();
        input.extend_from_slice(&random.bytes(gap));
        input.extend_from_slice(&phrase);
        let inflated = round_trip(&input);
        let distance = 300 + gap;
        if distance <= 32768 {
            assert_eq!(inflated.furthest, distance);
            assert_eq!(inflated.longest, 258);
        } else {
            assert!(inflated.furthest <= 32768);
        }
    }
}

#[test]
fn a_window_that_slides_far() {
    // Phrases repeat at many distances, some past the window, over more than ten windows.
    let mut random = Random(5);
    let mut phrases = Vec::new();
    for _ in 0..64 {
        let length = 4 + random.below(400);
        phrases.push(random.bytes(length));
    }
    let mut input = Vec::new();
    while input.len() < 400_000 {
        if random.below(8) == 0 {
            let length = random.below(5000);
            input.extend_from_slice(&random.bytes(length));
        } else {
            input.extend_from_slice(&phrases[random.below(64)]);
        }
    }
    let inflated = round_trip(&input);
    assert!(inflated.furthest > 30_000);
    assert!(inflated.blocks[2] > 1);
}

#[test]
fn every_match_length() {
    // For each length, a phrase of that length twice, with a byte between that the phrase lacks.
    let mut random = Random(9);
    for length in 3..=300 {
        let mut phrase = random.bytes(length);
        for byte in phrase.iter_mut() {
            *byte |= 1;
        }
        let mut input = phrase.clone();
        input.push(0);
        input.extend_from_slice(&phrase);
        input.push(2);
        let inflated = round_trip(&input);
        assert_eq!(inflated.longest, length.min(258));
    }
}

#[test]
fn skewed_frequencies_need_the_length_limit() {
    // Frequencies that grow like Fibonacci numbers give a Huffman tree as deep as it has symbols.
    let mut input = Vec::new();
    let (mut a, mut b) = (1usize, 1usize);
    for symbol in 0..24u8 {
        for _ in 0..a {
            input.push(symbol.wrapping_mul(37));
        }
        let next = a + b;
        a = b;
        b = next;
    }
    // Shuffle, so that matches don't replace the literals.
    let mut random = Random(13);
    for i in (1..input.len()).rev() {
        let j = random.below(i + 1);
        input.swap(i, j);
    }
    let inflated = round_trip(&input);
    assert!(inflated.blocks[2] >= 1);
}

#[test]
fn code_lengths_are_complete_and_limited() {
    use crate::huffman::{code_lengths, is_complete};
    let mut random = Random(17);
    for round in 0..2000 {
        let (symbols, limit) = match round % 3 {
            0 => (286, 15),
            1 => (30, 15),
            _ => (19, 7),
        };
        let mut frequencies = vec![0u32; symbols];
        let used = random.below(symbols + 1);
        for _ in 0..used {
            // Some rounds have frequencies that differ by many orders of magnitude.
            let shift = if round % 2 == 0 { random.below(30) } else { random.below(4) };
            frequencies[random.below(symbols)] = 1 + (random.below(8) << shift) as u32;
        }
        let lengths = code_lengths(&frequencies, limit);
        assert_eq!(lengths.len(), symbols);
        assert!(is_complete(&lengths, limit));
        for symbol in 0..symbols {
            if frequencies[symbol] > 0 {
                assert!(lengths[symbol] > 0);
            }
        }
    }
    // The worst case for depth: Fibonacci frequencies.
    let mut frequencies = vec![0u32; 286];
    let (mut a, mut b) = (1u32, 1u32);
    for symbol in 0..40 {
        frequencies[symbol] = a;
        let next = a + b;
        a = b;
        b = next;
    }
    assert!(is_complete(&code_lengths(&frequencies, 15), 15));
    assert!(is_complete(&code_lengths(&frequencies[..19], 7), 7));
    // And the most there can be.
    assert!(is_complete(&code_lengths(&vec![u32::MAX; 286], 15), 15));
    assert!(is_complete(&code_lengths(&vec![1; 128], 7), 7));
}

#[test]
fn symbols_match_the_tables_of_the_rfc() {
    use crate::symbols::{distance_symbol, length_symbol};
    for length in 3..=258 {
        let coded = length_symbol(length);
        let index = coded.symbol - 257;
        assert_eq!(coded.extra_bits, LENGTH_EXTRA[index]);
        assert_eq!(LENGTH_BASE[index] + coded.extra as usize, length);
        assert!(coded.extra < 1 << coded.extra_bits);
    }
    for distance in 1..=32768 {
        let coded = distance_symbol(distance);
        assert_eq!(coded.extra_bits, DISTANCE_EXTRA[coded.symbol]);
        assert_eq!(DISTANCE_BASE[coded.symbol] + coded.extra as usize, distance);
        assert!(coded.extra < 1 << coded.extra_bits);
    }
    // Out of range is taken as the nearest in range.
    assert_eq!(length_symbol(0).symbol, 257);
    assert_eq!(length_symbol(usize::MAX).symbol, 285);
    assert_eq!(distance_symbol(0).symbol, 0);
    assert_eq!(distance_symbol(usize::MAX).symbol, 29);
}

#[test]
fn mixed_inputs_round_trip() {
    let mut random = Random(23);
    for _ in 0..60 {
        let mut input = Vec::new();
        let target = random.below(20_000);
        while input.len() < target {
            match random.below(5) {
                0 => {
                    let length = random.below(300);
                    input.extend_from_slice(&random.bytes(length));
                }
                1 => {
                    let length = random.below(700);
                    let byte = random.below(256) as u8;
                    input.extend_from_slice(&vec![byte; length]);
                }
                2 => input.extend_from_slice(&text(1 + random.below(3))),
                3 => {
                    // A copy of something earlier.
                    if !input.is_empty() {
                        let from = random.below(input.len());
                        let length = random.below(input.len() - from).min(600);
                        let copy = input[from..from + length].to_vec();
                        input.extend_from_slice(&copy);
                    }
                }
                _ => {
                    // Few distinct bytes, so that codes are short and matches many.
                    let length = random.below(500);
                    for _ in 0..length {
                        input.push(b"ab\n"[random.below(3)]);
                    }
                }
            }
        }
        round_trip(&input);
    }
}

#[test]
fn many_blocks_of_text() {
    // Enough tokens for several blocks, with a block type that changes on the way.
    let mut random = Random(29);
    let mut input = text(3000);
    input.extend_from_slice(&random.bytes(100_000));
    input.extend_from_slice(&text(3000));
    let inflated = round_trip(&input);
    assert!(inflated.blocks[0] >= 1);
    assert!(inflated.blocks[2] >= 2);
}

#[test]
fn several_megabytes() {
    let mut random = Random(31);
    let mut input = Vec::with_capacity(3 << 20);
    while input.len() < 3 << 20 {
        match random.below(3) {
            0 => input.extend_from_slice(&random.bytes(30_000)),
            1 => input.extend_from_slice(&text(400)),
            _ => input.extend_from_slice(&vec![0u8; 100_000]),
        }
    }
    round_trip(&input);
}

/// A fixed block with the literal `a` and then a match of length 3 at this distance, which is 1 to 4.
fn fixed_block_with_distance(distance: u32) -> Vec<u8> {
    let mut writer = crate::bits::BitWriter::new(Vec::new());
    writer.put(3, 3);
    // Codes go out from their highest bit: `a` is 0x30 + 0x61 in 8 bits, length 3 is 1 in 7 bits, a distance below 5
    // is itself less one in 5 bits, and the end of the block is 0 in 7 bits.
    writer.put((0x91u32 as u8).reverse_bits() as u32, 8);
    writer.put((1u8.reverse_bits() >> 1) as u32, 7);
    writer.put((((distance - 1) as u8).reverse_bits() >> 3) as u32, 5);
    writer.put(0, 7);
    writer.finish()
}

#[test]
fn the_inflater_refuses_bad_streams() {
    // Block type 3, a stored block whose lengths disagree, a distance before the start, and a cut stream.
    assert!(inflate(&[0x07]).is_err());
    assert!(inflate(&[0x01, 0x01, 0x00, 0x00, 0x00, 0x41]).is_err());
    assert!(inflate(&fixed_block_with_distance(1)).is_ok());
    assert!(inflate(&fixed_block_with_distance(2)).is_err());
    let stream = deflate(&text(10));
    assert!(inflate(&stream[..stream.len() - 1]).is_err());
    assert!(inflate(&stream).is_ok());
    let mut packed = gzip(&text(10));
    let last = packed.len() - 1;
    packed[last] ^= 1;
    assert!(gunzip(&packed).is_err());
    packed[last] ^= 1;
    packed[last - 5] ^= 0x80;
    assert!(gunzip(&packed).is_err());
}
