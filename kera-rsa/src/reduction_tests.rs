//! `rem` and `mod_pow` against the bit-by-bit reduction that came first, which is slow but short enough to check by
//! eye: on random operands, on operands made of the limbs where long division goes wrong, and on the edges.

use crate::BigUint;

/// xorshift64 (Marsaglia, "Xorshift RNGs", 2003), with a fixed seed so that a failure repeats.
struct Random {
    state: u64,
}

impl Random {
    fn new(seed: u64) -> Random {
        Random { state: seed }
    }

    fn next(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    fn bytes(&mut self, length: usize) -> Vec<u8> {
        (0..length).map(|_| self.next() as u8).collect()
    }

    /// A number of `least` to `least + spread - 1` random bytes.
    fn number(&mut self, least: usize, spread: usize) -> BigUint {
        let length = least + self.below(spread);
        BigUint::from_be_bytes(&self.bytes(length))
    }

    /// A number of `least` to `least + spread - 1` 32-bit limbs, each one of the values where an estimate of a
    /// quotient limb is most often wrong, or a random one, with a top limb that isn't zero.
    fn awkward(&mut self, least: usize, spread: usize) -> BigUint {
        const LIMBS: [u32; 6] = [0, 1, 0x7fff_ffff, 0x8000_0000, 0xffff_fffe, 0xffff_ffff];
        let limbs = least + self.below(spread);
        let mut bytes = Vec::new();
        for i in 0..limbs {
            let choice = self.below(LIMBS.len() + 1);
            let mut limb = if choice < LIMBS.len() { LIMBS[choice] } else { self.next() as u32 };
            if i == 0 && limb == 0 {
                limb = 0x8000_0000;
            }
            bytes.extend_from_slice(&limb.to_be_bytes());
        }
        BigUint::from_be_bytes(&bytes)
    }
}

fn hex(text: &str) -> BigUint {
    let digits = text.as_bytes();
    let mut bytes = Vec::new();
    let mut i = digits.len() % 2;
    if i == 1 {
        bytes.push(nibble(digits[0]));
    }
    while i < digits.len() {
        bytes.push(nibble(digits[i]) * 16 + nibble(digits[i + 1]));
        i += 2;
    }
    BigUint::from_be_bytes(&bytes)
}

fn nibble(digit: u8) -> u8 {
    if digit <= b'9' { digit - b'0' } else { digit - b'a' + 10 }
}

fn ones(bits: usize) -> BigUint {
    let mut bytes = vec![0xffu8; bits / 8];
    if bits % 8 != 0 {
        bytes.insert(0, ((1u32 << (bits % 8)) - 1) as u8);
    }
    BigUint::from_be_bytes(&bytes)
}

fn check_rem(dividend: &BigUint, modulus: &BigUint) {
    let expected = dividend.rem_by_bits(modulus);
    let found = dividend.rem(modulus);
    if found != expected {
        panic!("{:?} rem {:?}: {:?}, not {:?}", dividend.to_be_bytes(), modulus.to_be_bytes(), found.to_be_bytes(), expected.to_be_bytes());
    }
}

fn check_mod_pow(base: &BigUint, exponent: &BigUint, modulus: &BigUint) {
    let expected = base.mod_pow_by_bits(exponent, modulus);
    let found = base.mod_pow(exponent, modulus);
    if found != expected {
        panic!("{:?} ^ {:?} mod {:?}: {:?}, not {:?}", base.to_be_bytes(), exponent.to_be_bytes(), modulus.to_be_bytes(), found.to_be_bytes(), expected.to_be_bytes());
    }
}

#[test]
fn rem_matches_the_bit_by_bit_reduction_on_random_operands() {
    let mut random = Random::new(0x5eed_0047_0000_0001);
    for _ in 0..400 {
        let modulus = random.number(1, 160);
        if modulus.is_zero() {
            continue;
        }
        let dividend = random.number(0, 330);
        check_rem(&dividend, &modulus);
        check_rem(&dividend.mul(&modulus), &modulus);
    }
}

#[test]
fn rem_matches_the_bit_by_bit_reduction_on_awkward_limbs() {
    let mut random = Random::new(0x5eed_0047_0000_0002);
    for _ in 0..3000 {
        let modulus = random.awkward(1, 5);
        let dividend = random.awkward(1, 9);
        check_rem(&dividend, &modulus);
    }
}

#[test]
fn rem_adds_back_when_the_estimate_is_one_too_large() {
    // Found by a search, with a model of algorithm D in Python, for operands whose estimate of a quotient limb
    // survives both corrections of step D3 and is one too large, so that step D6 runs; Python's `%` gave the remainders.
    let cases = [
        ("7fffffff800000007fffffffffffffff7fffffff7fffffff", "fffffffffffffffeffffffff00000001", "fffffffffffffffe7fffffffffffffff"),
        ("1ffffffff00000000800000007fffffff", "8000000080000000ffffffff", "800000000000000b7ffffff8"),
        ("7fffffff8000000000000000fffffffe", "1fffffffe00000001", "1bffffffeffffffff"),
    ];
    for (dividend, modulus, remainder) in cases {
        let (dividend, modulus) = (hex(dividend), hex(modulus));
        assert!(dividend.rem(&modulus) == hex(remainder));
        check_rem(&dividend, &modulus);
    }
}

#[test]
fn rem_on_the_edges() {
    let mut random = Random::new(0x5eed_0047_0000_0003);
    let mut moduli = vec![
        BigUint::from_u64(1),
        BigUint::from_u64(2),
        BigUint::from_u64(3),
        BigUint::from_u64(0x8000_0000),
        BigUint::from_u64(0xffff_ffff),
        BigUint::from_u64(0x1_0000_0000),
        BigUint::from_u64(0x1_0000_0001),
        BigUint::from_u64(u64::MAX),
        ones(2048),
        ones(2047),
        ones(4096),
    ];
    for bytes in [4, 5, 8, 9, 128, 256, 512] {
        let mut odd = random.bytes(bytes);
        odd[0] |= 0x80;
        moduli.push(BigUint::from_be_bytes(&odd));
        let mut low_top = random.bytes(bytes);
        low_top[0] = 1;
        moduli.push(BigUint::from_be_bytes(&low_top));
    }
    for modulus in &moduli {
        let one = BigUint::from_u64(1);
        let shorter = BigUint::from_be_bytes(&random.bytes((modulus.bits() / 8).saturating_sub(1)));
        let below = modulus.to_be_bytes();
        check_rem(&BigUint::zero(), modulus);
        check_rem(&one, modulus);
        check_rem(&shorter, modulus);
        check_rem(modulus, modulus);
        check_rem(&modulus.mul(&BigUint::from_u64(2)), modulus);
        check_rem(&modulus.mul(modulus), modulus);
        check_rem(&BigUint::from_be_bytes(&below).mul(&BigUint::from_u64(0xffff_ffff)), modulus);
        for bits in [32, 64, modulus.bits(), modulus.bits() + 1, 2 * modulus.bits(), 2 * modulus.bits() + 31] {
            check_rem(&ones(bits), modulus);
        }
        assert!(modulus.rem(modulus).is_zero());
        assert!(shorter.rem(modulus) == shorter);
    }
}

#[test]
fn mod_pow_matches_the_bit_by_bit_reduction() {
    let mut random = Random::new(0x5eed_0047_0000_0004);
    for _ in 0..60 {
        // Odd moduli go through Montgomery form, and even ones through `rem`.
        let modulus = random.number(1, 40);
        if modulus.is_zero() {
            continue;
        }
        let base = random.number(0, 90);
        let exponent = random.number(0, 9);
        check_mod_pow(&base, &exponent, &modulus);
    }
    for modulus in [1, 2, 3, 0xffff_ffff, 0x1_0000_0001, u64::MAX] {
        let modulus = BigUint::from_u64(modulus);
        for base in [0, 1, 2, 0xffff_ffff, u64::MAX] {
            for exponent in [0, 1, 2, 3, 65537] {
                check_mod_pow(&BigUint::from_u64(base), &BigUint::from_u64(exponent), &modulus);
            }
        }
    }
}

#[test]
fn mod_pow_matches_the_bit_by_bit_reduction_at_the_sizes_of_rsa() {
    let mut random = Random::new(0x5eed_0047_0000_0005);
    let exponent = BigUint::from_u64(65537);
    for bytes in [256, 512] {
        let mut odd = random.bytes(bytes);
        odd[0] |= 0x80;
        odd[bytes - 1] |= 1;
        let modulus = BigUint::from_be_bytes(&odd);
        let base = BigUint::from_be_bytes(&random.bytes(bytes)).rem(&modulus);
        check_mod_pow(&base, &exponent, &modulus);
        check_mod_pow(&ones(8 * bytes), &exponent, &ones(8 * bytes));
        let below = modulus.rem(&ones(8 * bytes - 1));
        check_mod_pow(&below, &exponent, &modulus);
    }
}
