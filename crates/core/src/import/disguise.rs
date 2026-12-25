//! How putty-nd hides saved passwords: DES with a published, fixed key.
//!
//! Only for reading what putty-nd wrote. It protects nothing, and this app never stores
//! anything this way. A DES library cannot be used, because putty-nd's version numbers the
//! bits of every byte backwards and has one wrong entry in the key table.

const KEY: [u8; 8] = *b"n0o614\0A";

/// Bits numbered from the first one of the first byte.
type Bits<const N: usize> = [u8; N];

#[rustfmt::skip]
const FIRST: Bits<64> = [
    57, 49, 41, 33, 25, 17, 9, 1, 59, 51, 43, 35, 27, 19, 11, 3,
    61, 53, 45, 37, 29, 21, 13, 5, 63, 55, 47, 39, 31, 23, 15, 7,
    56, 48, 40, 32, 24, 16, 8, 0, 58, 50, 42, 34, 26, 18, 10, 2,
    60, 52, 44, 36, 28, 20, 12, 4, 62, 54, 46, 38, 30, 22, 14, 6,
];
#[rustfmt::skip]
const LAST: Bits<64> = [
    39, 7, 47, 15, 55, 23, 63, 31, 38, 6, 46, 14, 54, 22, 62, 30,
    37, 5, 45, 13, 53, 21, 61, 29, 36, 4, 44, 12, 52, 20, 60, 28,
    35, 3, 43, 11, 51, 19, 59, 27, 34, 2, 42, 10, 50, 18, 58, 26,
    33, 1, 41, 9, 49, 17, 57, 25, 32, 0, 40, 8, 48, 16, 56, 24,
];
#[rustfmt::skip]
const EXPAND: Bits<48> = [
    31, 0, 1, 2, 3, 4, 3, 4, 5, 6, 7, 8, 7, 8, 9, 10,
    11, 12, 11, 12, 13, 14, 15, 16, 15, 16, 17, 18, 19, 20, 19, 20,
    21, 22, 23, 24, 23, 24, 25, 26, 27, 28, 27, 28, 29, 30, 31, 0,
];
#[rustfmt::skip]
const SPREAD: Bits<32> = [
    15, 6, 19, 20, 28, 11, 27, 16, 0, 14, 22, 25, 4, 17, 30, 9,
    1, 7, 23, 13, 31, 26, 2, 8, 18, 12, 29, 5, 21, 10, 3, 24,
];
#[rustfmt::skip]
const KEY_BITS: Bits<56> = [
    56, 48, 40, 32, 24, 16, 8, 0, 57, 49, 41, 33, 25, 17, 9, 1,
    58, 50, 42, 34, 26, 18, 10, 2, 59, 51, 43, 35, 62, 54, 46, 38,
    30, 22, 14, 6, 61, 53, 45, 37, 29, 21, 13, 5, 60, 52, 44, 36,
    28, 20, 12, 4, 27, 19, 11, 3,
];
/// Real DES has 47 where the second 46 is.
#[rustfmt::skip]
const ROUND_KEY_BITS: Bits<48> = [
    13, 16, 10, 23, 0, 4, 2, 27, 14, 5, 20, 9, 22, 18, 11, 3,
    25, 7, 15, 6, 26, 19, 12, 1, 40, 51, 30, 36, 46, 54, 29, 39,
    50, 44, 32, 46, 43, 48, 38, 55, 33, 52, 45, 41, 49, 35, 28, 31,
];
const SHIFTS: [usize; 16] = [1, 1, 2, 2, 2, 2, 2, 2, 1, 2, 2, 2, 2, 2, 2, 1];
#[rustfmt::skip]
const SUBSTITUTE: [u8; 512] = [
    14, 4, 13, 1, 2, 15, 11, 8, 3, 10, 6, 12, 5, 9, 0, 7,
    0, 15, 7, 4, 14, 2, 13, 1, 10, 6, 12, 11, 9, 5, 3, 8,
    4, 1, 14, 8, 13, 6, 2, 11, 15, 12, 9, 7, 3, 10, 5, 0,
    15, 12, 8, 2, 4, 9, 1, 7, 5, 11, 3, 14, 10, 0, 6, 13,
    15, 1, 8, 14, 6, 11, 3, 4, 9, 7, 2, 13, 12, 0, 5, 10,
    3, 13, 4, 7, 15, 2, 8, 14, 12, 0, 1, 10, 6, 9, 11, 5,
    0, 14, 7, 11, 10, 4, 13, 1, 5, 8, 12, 6, 9, 3, 2, 15,
    13, 8, 10, 1, 3, 15, 4, 2, 11, 6, 7, 12, 0, 5, 14, 9,
    10, 0, 9, 14, 6, 3, 15, 5, 1, 13, 12, 7, 11, 4, 2, 8,
    13, 7, 0, 9, 3, 4, 6, 10, 2, 8, 5, 14, 12, 11, 15, 1,
    13, 6, 4, 9, 8, 15, 3, 0, 11, 1, 2, 12, 5, 10, 14, 7,
    1, 10, 13, 0, 6, 9, 8, 7, 4, 15, 14, 3, 11, 5, 2, 12,
    7, 13, 14, 3, 0, 6, 9, 10, 1, 2, 8, 5, 11, 12, 4, 15,
    13, 8, 11, 5, 6, 15, 0, 3, 4, 7, 2, 12, 1, 10, 14, 9,
    10, 6, 9, 0, 12, 11, 7, 13, 15, 1, 3, 14, 5, 2, 8, 4,
    3, 15, 0, 6, 10, 1, 13, 8, 9, 4, 5, 11, 12, 7, 2, 14,
    2, 12, 4, 1, 7, 10, 11, 6, 8, 5, 3, 15, 13, 0, 14, 9,
    14, 11, 2, 12, 4, 7, 13, 1, 5, 0, 15, 10, 3, 9, 8, 6,
    4, 2, 1, 11, 10, 13, 7, 8, 15, 9, 12, 5, 6, 3, 0, 14,
    11, 8, 12, 7, 1, 14, 2, 13, 6, 15, 0, 9, 10, 4, 5, 3,
    12, 1, 10, 15, 9, 2, 6, 8, 0, 13, 3, 4, 14, 7, 5, 11,
    10, 15, 4, 2, 7, 12, 9, 5, 6, 1, 13, 14, 0, 11, 3, 8,
    9, 14, 15, 5, 2, 8, 12, 3, 7, 0, 4, 10, 1, 13, 11, 6,
    4, 3, 2, 12, 9, 5, 15, 10, 11, 14, 1, 7, 6, 0, 8, 13,
    4, 11, 2, 14, 15, 0, 8, 13, 3, 12, 9, 7, 5, 10, 6, 1,
    13, 0, 11, 7, 4, 9, 1, 10, 14, 3, 5, 12, 2, 15, 8, 6,
    1, 4, 11, 13, 12, 3, 7, 14, 10, 15, 6, 8, 0, 5, 9, 2,
    6, 11, 13, 8, 1, 4, 10, 7, 9, 5, 0, 15, 14, 2, 3, 12,
    13, 2, 8, 4, 6, 15, 11, 1, 10, 9, 3, 14, 5, 0, 12, 7,
    1, 15, 13, 8, 10, 3, 7, 4, 12, 5, 6, 11, 0, 14, 9, 2,
    7, 11, 4, 1, 9, 12, 14, 2, 0, 6, 10, 13, 15, 3, 5, 8,
    2, 1, 14, 7, 4, 10, 8, 13, 15, 12, 9, 0, 3, 5, 6, 11,
];

fn pick<const A: usize, const B: usize>(from: Bits<A>, order: Bits<B>) -> Bits<B> {
    order.map(|i| from[usize::from(i)])
}

fn to_bits(bytes: [u8; 8]) -> Bits<64> {
    std::array::from_fn(|i| bytes[i / 8] >> (i % 8) & 1)
}

fn round_keys() -> [Bits<48>; 16] {
    let mut key = pick(to_bits(KEY), KEY_BITS);
    SHIFTS.map(|n| {
        let (a, b) = key.split_at_mut(28);
        a.rotate_left(n);
        b.rotate_left(n);
        pick(key, ROUND_KEY_BITS)
    })
}

fn scramble(half: [u8; 32], key: Bits<48>) -> Bits<32> {
    let wide = pick(half, EXPAND);
    let mixed: Bits<32> = std::array::from_fn(|i| {
        let n = i / 4;
        let b = |k: usize| usize::from(wide[n * 6 + k] ^ key[n * 6 + k]);
        let row = b(0) * 2 + b(5);
        let column = b(1) * 8 + b(2) * 4 + b(3) * 2 + b(4);
        SUBSTITUTE[n * 64 + row * 16 + column] >> (3 - i % 4) & 1
    });
    pick(mixed, SPREAD)
}

fn run(block: [u8; 8], keys: impl Iterator<Item = Bits<48>>) -> [u8; 8] {
    let bits = pick(to_bits(block), FIRST);
    let mut left: Bits<32> = std::array::from_fn(|i| bits[i]);
    let mut right: Bits<32> = std::array::from_fn(|i| bits[32 + i]);
    for key in keys {
        let f = scramble(right, key);
        (left, right) = (right, std::array::from_fn(|i| left[i] ^ f[i]));
    }
    let bits: Bits<64> = std::array::from_fn(|i| if i < 32 { right[i] } else { left[i - 32] });
    let bits = pick(bits, LAST);
    std::array::from_fn(|i| (0..8).map(|b| bits[i * 8 + b] << b).sum())
}

pub(super) fn decode(block: [u8; 8]) -> [u8; 8] {
    run(block, round_keys().into_iter().rev())
}

#[cfg(test)]
pub(super) fn encode(block: [u8; 8]) -> [u8; 8] {
    run(block, round_keys().into_iter())
}
