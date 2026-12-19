use crate::{wipe, wipe_u32, wipe_u64};

#[test]
fn wipes_every_element() {
    let mut bytes = [0xa5u8; 37];
    wipe(&mut bytes);
    assert_eq!(bytes, [0u8; 37]);
    let mut words = [u32::MAX; 9];
    wipe_u32(&mut words);
    assert_eq!(words, [0u32; 9]);
    let mut words = vec![u64::MAX; 15];
    wipe_u64(&mut words);
    assert_eq!(words, vec![0u64; 15]);
}

#[test]
fn wipes_only_what_it_is_given() {
    let mut bytes = [7u8; 16];
    wipe(&mut bytes[4..12]);
    assert_eq!(bytes, [7, 7, 7, 7, 0, 0, 0, 0, 0, 0, 0, 0, 7, 7, 7, 7]);
    let mut empty: [u8; 0] = [];
    wipe(&mut empty);
}
