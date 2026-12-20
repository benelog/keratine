//! Huffman codes with a limit on their length, in DEFLATE's canonical form.

/// No code of DEFLATE is longer than this.
const MAX_BITS: usize = 15;

/// The code lengths of a prefix code for these frequencies, none above `limit`, which is 1 to 15.
///
/// A symbol that doesn't occur gets length 0, but at least two symbols get a code, so the code is complete: an
/// inflater may refuse one that isn't. `frequencies` has 2 to 2^limit entries; outside that, every length is 0.
pub fn code_lengths(frequencies: &[u32], limit: usize) -> Vec<u8> {
    let mut lengths = vec![0u8; frequencies.len()];
    let limit = limit.clamp(1, MAX_BITS);
    if frequencies.len() < 2 || frequencies.len() > (1usize << limit) {
        return lengths;
    }
    let leaves = sorted_leaves(frequencies);
    let depths = leaf_depths(&leaves);
    let counts = limited_counts(&depths, limit);
    // The rarest symbols get the longest codes. The counts add up to the number of leaves.
    let mut next = 0;
    let mut length = limit;
    while length >= 1 {
        for _ in 0..counts[length] {
            if let Some(leaf) = leaves.get(next) {
                if let Some(slot) = lengths.get_mut((leaf & 0xffff) as usize) {
                    *slot = length as u8;
                }
            }
            next += 1;
        }
        length -= 1;
    }
    lengths
}

/// The symbols that occur, each as `frequency << 16 | symbol`, rarest first. If fewer than two occur, the first
/// symbols that don't are added with frequency 1. There are fewer than 65536 symbols.
fn sorted_leaves(frequencies: &[u32]) -> Vec<u64> {
    let mut leaves = Vec::with_capacity(frequencies.len());
    for (symbol, &frequency) in frequencies.iter().enumerate() {
        if frequency > 0 {
            leaves.push((frequency as u64) << 16 | symbol as u64);
        }
    }
    let mut symbol = 0;
    while leaves.len() < 2 && symbol < frequencies.len() {
        if frequencies[symbol] == 0 {
            leaves.push(1u64 << 16 | symbol as u64);
        }
        symbol += 1;
    }
    leaves.sort_unstable();
    leaves
}

/// The depth of each leaf in a Huffman tree over the leaves, which are sorted and at least two.
fn leaf_depths(leaves: &[u64]) -> Vec<u32> {
    let n = leaves.len();
    if n < 2 {
        return vec![1; n];
    }
    // Nodes 0..n are the leaves and n..2n-1 the inner nodes in the order they are made, which is also the order of
    // their weights. So the two lightest nodes are always at the front of one of the two runs.
    let total = 2 * n - 1;
    let mut weights = vec![0u64; total];
    let mut parents = vec![0usize; total];
    for i in 0..n {
        weights[i] = leaves[i] >> 16;
    }
    let mut leaf = 0;
    let mut inner = n;
    for made in n..total {
        let mut weight = 0u64;
        for _ in 0..2 {
            // `made - n` merges have left `n - (made - n)` nodes, at least two, so one of the runs has a node. A
            // weight is read at `leaf` only below n, and at `inner` only below `made`.
            let take_leaf = leaf < n && (inner >= made || weights[leaf] <= weights[inner]);
            let node = if take_leaf { leaf } else { inner };
            if node >= made {
                // Neither run has a node, which the count above rules out.
                continue;
            }
            if take_leaf {
                leaf += 1;
            } else {
                inner += 1;
            }
            // `node` is below `made`, which is below `total`.
            weight = weight.wrapping_add(weights[node]);
            parents[node] = made;
        }
        weights[made] = weight;
    }
    // A parent is made after its children, so walking down from the root meets each parent first.
    let mut depths = vec![0u32; total];
    let mut node = total - 1;
    while node > 0 {
        node -= 1;
        // parents[node] is below `total`, as set above.
        depths[node] = depths[parents[node]] + 1;
    }
    depths.truncate(n);
    depths
}

/// How many leaves get each code length, once no length is above `limit`. Index 0 is unused.
///
/// This is zlib's way: the leaves that are too deep come up to the limit, which makes the code over-full, and then for
/// each unit of excess one leaf above the limit moves a level down and takes one of the limit's leaves as its sibling.
fn limited_counts(depths: &[u32], limit: usize) -> [u32; MAX_BITS + 1] {
    let mut counts = [0u32; MAX_BITS + 1];
    let limit = limit.clamp(1, MAX_BITS);
    for &depth in depths {
        let depth = (depth as usize).clamp(1, limit);
        counts[depth] += 1;
    }
    // The Kraft sum in units of 2^-limit: a complete code has exactly 2^limit.
    let mut sum = 0u64;
    for length in 1..=limit {
        sum += (counts[length] as u64) << (limit - length);
    }
    let full = 1u64 << limit;
    while sum > full {
        let mut bits = limit - 1;
        while bits > 0 && counts[bits] == 0 {
            bits -= 1;
        }
        // Both hold while the code is over-full, given at most 2^limit leaves that came from a tree. Stopping here
        // would leave the code over-full, which the caller checks for.
        if bits == 0 || counts[limit] == 0 {
            break;
        }
        counts[bits] -= 1;
        counts[bits + 1] += 2;
        counts[limit] -= 1;
        sum -= 1;
    }
    counts
}

/// Whether the lengths are those of a complete prefix code with no length above `limit`.
pub fn is_complete(lengths: &[u8], limit: usize) -> bool {
    let limit = limit.clamp(1, MAX_BITS);
    let mut sum = 0u64;
    for &length in lengths {
        let length = length as usize;
        if length > limit {
            return false;
        }
        if length > 0 {
            sum += 1u64 << (limit - length);
        }
    }
    sum == 1u64 << limit
}

/// The canonical code of each symbol (RFC 1951, 3.2.2), with its bits reversed: DEFLATE sends a Huffman code from its
/// most significant bit, and the writer sends the lowest bit first. Lengths are at most 15.
pub fn canonical_codes(lengths: &[u8]) -> Vec<u16> {
    let mut counts = [0u32; MAX_BITS + 1];
    for &length in lengths {
        counts[length_index(length)] += 1;
    }
    counts[0] = 0;
    let mut next = [0u32; MAX_BITS + 1];
    let mut code = 0u32;
    for bits in 1..=MAX_BITS {
        // At most 2^16 lengths, doubled 15 times, stay inside a u32 even for lengths that are no code.
        code = (code + counts[bits - 1]) << 1;
        next[bits] = code;
    }
    let mut codes = Vec::with_capacity(lengths.len());
    for &length in lengths {
        let bits = length_index(length);
        if bits == 0 {
            codes.push(0);
        } else {
            let code = next[bits];
            next[bits] = code.wrapping_add(1);
            // bits is 1..=15, so the shift is 1..=15.
            codes.push((code as u16).reverse_bits() >> (16 - bits));
        }
    }
    codes
}

fn length_index(length: u8) -> usize {
    (length as usize).min(MAX_BITS)
}
